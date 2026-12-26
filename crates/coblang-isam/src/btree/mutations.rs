//! Cohesive `mutations` submodule for `btree`.

use super::keys_and_search::{seek_lower_bound, seek_upper_bound};
use super::{
    ActiveSession, BoundInclusion, CloseDisposition, DiskIoFactory, DuplicateStatusPolicy,
    FileOptionality, FpiPosition, IsamAccessMode, IsamFile, IsamLockBinding, IsamOpenMode,
    LeafCursorHint, MemoryIoFactory, PageIoFactory, SessionState, StartRelation, VfsIoFactory,
};
use crate::page::{
    CleanPageCacheCapacity, DiskAccessPerm, DiskPageIo, IsamSchema, KeyIndexId, MAX_ALTERNATE_KEYS,
    MAX_KEY_BYTES, MemoryDisk, MemoryPageIo, PageIo, PageWritePolicy, Pager, SharedCacheCoherency,
};
use crate::wal::{WalAttachMode, WalHeader, WalStoragePort};
use coblang_common::{CoblangError, FileConnectorId, FileStatusKind, RecordLockSlotOffset, Result};
use coblang_fileio::{FileLockRegistry, LockMode, LockOutcome, ReadLockPolicy};
use std::path::{Path, PathBuf};

/// Encodes `(alt_seqs, record_bytes)` into the Primary B+Tree value format.
///
/// # Arguments
///
/// * `alt_seqs` - Per-alternate-key FIFO sequence numbers (`0..=16` entries).
/// * `record` - Logical COBOL record byte slice.
pub(super) fn encode_primary_value(alt_seqs: &[u64], record: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(1 + alt_seqs.len() * 8 + record.len());
    let count = u8::try_from(alt_seqs.len()).unwrap_or(0);
    out.push(count);
    for &seq in alt_seqs {
        out.extend_from_slice(&seq.to_le_bytes());
    }
    out.extend_from_slice(record);
    out
}

/// Decodes a Primary B+Tree value buffer back into `(alt_seqs, record_bytes)`.
///
/// # Arguments
///
/// * `raw` - Materialized primary value bytes.
/// * `expected_alt_count` - Expected `schema.alternate_keys().len()`.
/// * `path` - File path label for corruption diagnostics.
///
/// # Errors
///
/// Returns `CoblangError::IsamStorage` (or a propagated `CoblangError`) if validation, parsing, or execution fails.
pub(super) fn decode_primary_value(
    raw: &[u8],
    expected_alt_count: usize,
    path: &str,
) -> Result<(Vec<u64>, Vec<u8>)> {
    let count = usize::from(*raw.first().ok_or_else(|| CoblangError::IsamStorage {
        path: PathBuf::from(path),
        page_id: 0,
        message: String::from("corrupted empty primary record value"),
    })?);
    if count != expected_alt_count {
        return Err(CoblangError::IsamStorage {
            path: PathBuf::from(path),
            page_id: 0,
            message: format!(
                "corrupted primary value alt_seq count {count} (expected {expected_alt_count})"
            ),
        });
    }
    let header_end = 1 + count * 8;
    let seq_slice = raw
        .get(1..header_end)
        .ok_or_else(|| CoblangError::IsamStorage {
            path: PathBuf::from(path),
            page_id: 0,
            message: String::from("truncated alt_seq header in primary record value"),
        })?;
    let mut alt_seqs = Vec::with_capacity(count);
    let (chunks, _) = seq_slice.as_chunks::<8>();
    for &chunk in chunks {
        alt_seqs.push(u64::from_le_bytes(chunk));
    }
    let record = raw.get(header_end..).unwrap_or(&[]).to_vec();
    Ok((alt_seqs, record))
}

impl DiskIoFactory {
    /// Constructs a [`DiskIoFactory`] for `path`.
    ///
    /// # Arguments
    ///
    /// * `path` - Target filesystem path.
    #[must_use]
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    /// Returns the underlying filesystem [`Path`].
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl PageIoFactory for DiskIoFactory {
    /// Checks whether `self.path` exists on disk.
    fn exists(&self) -> bool {
        self.path.exists()
    }

    /// Opens `self.path` with the requested `perm` permissions.
    ///
    /// # Arguments
    ///
    /// * `perm` - Read-only vs read-write OS file descriptor flag.
    fn open_existing(&self, perm: DiskAccessPerm) -> Result<Box<dyn PageIo>> {
        Ok(Box::new(DiskPageIo::open_existing(&self.path, perm)?))
    }

    /// Creates or truncates `self.path` on disk.
    fn create_truncated(&self) -> Result<Box<dyn PageIo>> {
        Ok(Box::new(DiskPageIo::create_truncated(&self.path)?))
    }
}

impl MemoryIoFactory {
    /// Constructs a [`MemoryIoFactory`] wrapping `disk`.
    ///
    /// # Arguments
    ///
    /// * `disk` - Shared in-memory virtual file.
    #[must_use]
    pub const fn new(disk: MemoryDisk) -> Self {
        Self { disk }
    }
}

impl PageIoFactory for MemoryIoFactory {
    /// Checks whether `self.disk` has been created.
    fn exists(&self) -> bool {
        self.disk.exists()
    }

    /// Opens an existing [`MemoryPageIo`] over `self.disk`.
    ///
    /// # Arguments
    ///
    /// * `_perm` - Unused OS permission flag for in-memory handles.
    fn open_existing(&self, _perm: DiskAccessPerm) -> Result<Box<dyn PageIo>> {
        Ok(Box::new(self.disk.open_io()?))
    }

    /// Truncates or initializes `self.disk` to zero pages and returns a [`MemoryPageIo`].
    fn create_truncated(&self) -> Result<Box<dyn PageIo>> {
        self.disk.create_truncated();
        Ok(Box::new(MemoryPageIo::from_disk(self.disk.clone())))
    }
}

impl VfsIoFactory {
    /// Constructs a [`VfsIoFactory`] binding `path` inside `vfs`.
    ///
    /// # Arguments
    ///
    /// * `vfs` - Shared [`coblang_fileio::MemoryVfs`].
    /// * `path` - Virtual file path.
    #[must_use]
    pub fn new(vfs: coblang_fileio::MemoryVfs, path: &Path) -> Self {
        Self {
            vfs,
            path: path.to_path_buf(),
        }
    }
}

impl PageIoFactory for VfsIoFactory {
    /// Checks whether `self.path` exists in `self.vfs`.
    fn exists(&self) -> bool {
        use coblang_fileio::VirtualFsBackend as _;

        self.vfs.file_exists(&self.path)
    }

    /// Opens an existing [`crate::page::VfsPageIo`] with `perm` permissions.
    ///
    /// # Arguments
    ///
    /// * `perm` - Read-only vs read-write access selector.
    fn open_existing(&self, perm: DiskAccessPerm) -> Result<Box<dyn PageIo>> {
        Ok(Box::new(crate::page::VfsPageIo::open_existing(
            self.vfs.clone(),
            &self.path,
            perm,
        )?))
    }

    /// Creates or truncates `self.path` inside `self.vfs` to zero pages.
    fn create_truncated(&self) -> Result<Box<dyn PageIo>> {
        Ok(Box::new(crate::page::VfsPageIo::create_truncated(
            self.vfs.clone(),
            &self.path,
        )?))
    }
}

/// Bumps every tree epoch when `sess.pager.refresh_if_generation_changed()` detects cross-process commits.
///
/// # Arguments
///
/// * `sess` - Active open ISAM session.
///
/// # Errors
///
/// Returns `CoblangError` if `refresh_if_generation_changed` or a downstream fallible operation fails.
pub(super) fn refresh_active_session_generation(sess: &mut ActiveSession) -> Result<()> {
    if sess.pager.refresh_if_generation_changed()? {
        for ep in &mut sess.epochs {
            *ep = ep.wrapping_add(1);
        }
    }
    Ok(())
}

/// Applies record-lock contention checks (`"51"`) and updates automatic/kept locks for `slot`.
///
/// # Arguments
///
/// * `binding` - Mutable [`IsamLockBinding`].
/// * `is_io_mode` - `true` when the connector is opened in `IsamOpenMode::Io`.
/// * `policy` - Per-statement [`ReadLockPolicy`].
/// * `slot` - Primary-key [`RecordLockSlotOffset`] of the candidate record.
pub(super) fn apply_isam_read_lock(
    binding: &mut IsamLockBinding,
    is_io_mode: bool,
    policy: ReadLockPolicy,
    slot: RecordLockSlotOffset,
) -> LockOutcome {
    if policy == ReadLockPolicy::WithNoLock {
        if let Some(prev) = binding.auto_locked_slot.take() {
            binding
                .locks
                .release_single_lock_slot(&binding.path, binding.connector, prev);
        }
        return LockOutcome::Granted;
    }
    if let LockOutcome::Denied(kind) =
        binding
            .locks
            .check_slot_not_locked_by_other(&binding.path, binding.connector, slot)
    {
        return LockOutcome::Denied(kind);
    }
    if policy != ReadLockPolicy::WithKeptLock
        && let Some(prev) = binding.auto_locked_slot.take()
        && prev != slot
    {
        binding
            .locks
            .release_single_lock_slot(&binding.path, binding.connector, prev);
    }
    let explicit_lock = matches!(
        policy,
        ReadLockPolicy::WithLock | ReadLockPolicy::WithKeptLock
    );
    let should_acquire = is_io_mode && (explicit_lock || binding.lock_mode == LockMode::Automatic);
    if should_acquire {
        let out = binding
            .locks
            .acquire_record_lock_slot(&binding.path, binding.connector, slot);
        if let LockOutcome::Denied(kind) = out {
            return LockOutcome::Denied(kind);
        }
        if policy != ReadLockPolicy::WithKeptLock {
            binding.auto_locked_slot = Some(slot);
        }
    }
    LockOutcome::Granted
}

/// Verifies that `slot` is not locked by another connector or OS process before `REWRITE` / `DELETE`.
///
/// # Arguments
///
/// * `binding` - Optional [`IsamLockBinding`].
/// * `slot` - Primary-key [`RecordLockSlotOffset`].
pub(super) fn check_isam_mutation_lock(
    binding: Option<&IsamLockBinding>,
    slot: RecordLockSlotOffset,
) -> Option<FileStatusKind> {
    let b = binding?;
    match b
        .locks
        .check_slot_not_locked_by_other(&b.path, b.connector, slot)
    {
        LockOutcome::Granted => None,
        LockOutcome::Denied(kind) => Some(kind),
    }
}

/// Releases a single-record lock on `slot` following a successful `REWRITE` or `DELETE` in `Automatic` mode.
///
/// # Arguments
///
/// * `binding` - Optional mutable [`IsamLockBinding`].
/// * `slot` - Primary-key [`RecordLockSlotOffset`].
/// * `always_release` - `true` for `DELETE` (deleted records never retain a lock).
pub(super) fn release_isam_mutation_lock(
    binding: Option<&mut IsamLockBinding>,
    slot: RecordLockSlotOffset,
    always_release: bool,
) {
    let Some(b) = binding else {
        return;
    };
    if always_release || b.lock_mode == LockMode::Automatic {
        if b.auto_locked_slot == Some(slot) {
            b.auto_locked_slot = None;
        }
        b.locks.release_single_lock_slot(&b.path, b.connector, slot);
    }
}

impl IsamFile {
    /// Creates a closed [`IsamFile`] backed by an OS filesystem path.
    ///
    /// # Arguments
    ///
    /// * `path` - Filesystem path of the `COBLISAM` file.
    /// * `schema` - Validated `FD`/`SELECT` [`IsamSchema`].
    /// * `access_mode` - Declared [`IsamAccessMode`].
    /// * `optionality` - Declared [`FileOptionality`].
    #[must_use]
    pub fn new_disk(
        path: impl Into<PathBuf>,
        schema: IsamSchema,
        access_mode: IsamAccessMode,
        optionality: FileOptionality,
    ) -> Self {
        Self::new_with_factory(
            Box::new(DiskIoFactory::new(path)),
            schema,
            access_mode,
            optionality,
        )
    }

    /// Creates a closed [`IsamFile`] backed by a shared in-memory [`MemoryDisk`].
    ///
    /// # Arguments
    ///
    /// * `disk` - Shared virtual file handle.
    /// * `schema` - Validated `FD`/`SELECT` [`IsamSchema`].
    /// * `access_mode` - Declared [`IsamAccessMode`].
    /// * `optionality` - Declared [`FileOptionality`].
    #[must_use]
    pub fn new_memory(
        disk: MemoryDisk,
        schema: IsamSchema,
        access_mode: IsamAccessMode,
        optionality: FileOptionality,
    ) -> Self {
        Self::new_with_factory(
            Box::new(MemoryIoFactory::new(disk)),
            schema,
            access_mode,
            optionality,
        )
    }

    /// Creates a closed [`IsamFile`] backed by a virtual path inside [`coblang_fileio::MemoryVfs`].
    ///
    /// # Arguments
    ///
    /// * `vfs` - Shared [`coblang_fileio::MemoryVfs`].
    /// * `path` - Virtual file path.
    /// * `schema` - Validated `FD`/`SELECT` [`IsamSchema`].
    /// * `access_mode` - Declared [`IsamAccessMode`].
    /// * `optionality` - Declared [`FileOptionality`].
    #[must_use]
    pub fn new_vfs(
        vfs: coblang_fileio::MemoryVfs,
        path: &Path,
        schema: IsamSchema,
        access_mode: IsamAccessMode,
        optionality: FileOptionality,
    ) -> Self {
        Self::new_with_factory(
            Box::new(VfsIoFactory::new(vfs, path)),
            schema,
            access_mode,
            optionality,
        )
    }

    /// Creates a closed [`IsamFile`] with a custom [`PageIoFactory`].
    ///
    /// # Arguments
    ///
    /// * `factory` - Custom storage factory implementation.
    /// * `schema` - Validated `FD`/`SELECT` [`IsamSchema`].
    /// * `access_mode` - Declared [`IsamAccessMode`].
    /// * `optionality` - Declared [`FileOptionality`].
    #[must_use]
    pub fn new_with_factory(
        factory: Box<dyn PageIoFactory>,
        schema: IsamSchema,
        access_mode: IsamAccessMode,
        optionality: FileOptionality,
    ) -> Self {
        let declared_schema = schema.clone();
        Self {
            factory,
            declared_schema,
            schema,
            key_id_remap: None,
            access_mode,
            optionality,
            strict_keycheck: true,
            duplicate_status_policy: DuplicateStatusPolicy::Iso85,
            clean_page_cache_capacity: CleanPageCacheCapacity::DEFAULT,
            shared_coherency: SharedCacheCoherency::LocalConnectorOnly,
            write_policy: PageWritePolicy::WriteThrough,
            lock_binding: None,
            closed_with_lock: false,
            session: None,
        }
    }

    /// Configures cross-process `tx_generation` cache coherency on `self` and any active session.
    ///
    /// # Arguments
    ///
    /// * `policy` - [`SharedCacheCoherency`] mode for shared vs exclusive opens.
    pub fn set_shared_coherency(&mut self, policy: SharedCacheCoherency) {
        self.shared_coherency = policy;
        if let Some(SessionState::Active(sess)) = self.session.as_mut() {
            sess.pager.set_shared_coherency(policy);
        }
    }

    /// Configures dirty-page write-back coalescing (`WITH BULK-ADDITION` / WASI batching) on `self`.
    ///
    /// # Arguments
    ///
    /// * `policy` - [`PageWritePolicy`] mode for write-through vs coalesced flushing.
    pub fn set_write_policy(&mut self, policy: PageWritePolicy) {
        self.write_policy = policy;
        if let Some(SessionState::Active(sess)) = self.session.as_mut() {
            sess.pager.set_write_policy(policy);
        }
    }

    /// Binds a [`FileLockRegistry`] for cross-connector and cross-process record locking (`"51"`).
    ///
    /// # Arguments
    ///
    /// * `locks` - Shared [`FileLockRegistry`].
    /// * `path` - Physical or virtual file path.
    /// * `connector` - Owning [`FileConnectorId`].
    /// * `lock_mode` - Connector [`LockMode`].
    pub fn bind_record_locks(
        &mut self,
        locks: FileLockRegistry,
        path: impl Into<PathBuf>,
        connector: FileConnectorId,
        lock_mode: LockMode,
    ) {
        self.lock_binding = Some(IsamLockBinding {
            locks,
            path: path.into(),
            connector,
            lock_mode,
            auto_locked_slot: None,
        });
    }

    /// Releases all record locks currently held by this connector (`UNLOCK file`).
    pub fn unlock_records(&mut self) {
        if let Some(binding) = self.lock_binding.as_mut() {
            binding.auto_locked_slot = None;
            binding
                .locks
                .release_all_record_locks(&binding.path, binding.connector);
        }
    }

    /// Flushes any coalesced dirty pages (`WITH BULK-ADDITION` / WASI) and syncs underlying storage.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError`] if flushing or syncing fails.
    pub fn sync_flush(&mut self) -> Result<()> {
        if let Some(SessionState::Active(sess)) = self.session.as_mut() {
            sess.pager.sync_storage()?;
        }
        Ok(())
    }

    /// Attaches a `COBLWAL1` undo journal to the active session, replaying any uncheckpointed crash journal.
    ///
    /// # Arguments
    ///
    /// * `storage` - Boxed [`WalStoragePort`] (`OsWalStorage` or `InMemoryWalStorage`).
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError`] if crash recovery fails.
    pub fn attach_wal_to_active_session(
        &mut self,
        storage: Box<dyn WalStoragePort>,
    ) -> Result<Option<WalHeader>> {
        self.attach_wal_with_mode(storage, WalAttachMode::RecoverOrphanedCrash)
    }

    /// Attaches or resumes a `COBLWAL1` undo journal on the active session under `mode`.
    ///
    /// # Arguments
    ///
    /// * `storage` - Boxed [`WalStoragePort`] (`OsWalStorage` or `InMemoryWalStorage`).
    /// * `mode` - Crash-recovery vs live-transaction resume disposition.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError`] if crash recovery or journal frame verification fails.
    pub fn attach_wal_with_mode(
        &mut self,
        storage: Box<dyn WalStoragePort>,
        mode: WalAttachMode,
    ) -> Result<Option<WalHeader>> {
        if let Some(SessionState::Active(sess)) = self.session.as_mut() {
            let recovered = sess.pager.attach_wal_with_mode(storage, mode)?;
            if recovered.is_some() {
                for ep in &mut sess.epochs {
                    *ep = ep.wrapping_add(1);
                }
            }
            Ok(recovered)
        } else {
            Ok(None)
        }
    }

    /// Returns `true` when the active session has an uncommitted `COBLWAL1` transaction.
    #[must_use]
    pub fn has_active_wal_transaction(&self) -> bool {
        match self.session.as_ref() {
            Some(SessionState::Active(sess)) => sess.pager.has_active_wal_transaction(),
            _ => false,
        }
    }

    /// Flushes dirty pages, checkpoints the `COBLWAL1` journal, and releases held record locks (`COMMIT`).
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError`] if flushing, syncing, or clearing the `.wal` journal fails.
    pub fn commit_wal_transaction(&mut self) -> Result<()> {
        if let Some(SessionState::Active(sess)) = self.session.as_mut() {
            sess.pager.commit_wal_transaction()?;
        }
        self.unlock_records();
        Ok(())
    }

    /// Replays `COBLWAL1` undo frames in reverse order, restores `PageId::HEADER`, invalidates FPI hints,
    /// and releases held record locks (`O(dirty_pages)` `ROLLBACK`).
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError`] if journal replay or header restoration fails.
    pub fn rollback_wal_transaction(&mut self) -> Result<bool> {
        let rolled_back = if let Some(SessionState::Active(sess)) = self.session.as_mut() {
            let changed = sess.pager.rollback_wal_transaction()?;
            if changed {
                for ep in &mut sess.epochs {
                    *ep = ep.wrapping_add(1);
                }
                sess.last_read_primary_key = None;
            }
            changed
        } else {
            false
        };
        self.unlock_records();
        Ok(rolled_back)
    }

    /// Configures the bounded [`CleanPageCacheCapacity`] applied to sessions opened on `self`.
    ///
    /// # Arguments
    ///
    /// * `capacity` - Target [`CleanPageCacheCapacity`].
    pub fn set_clean_page_cache_capacity(&mut self, capacity: CleanPageCacheCapacity) {
        self.clean_page_cache_capacity = capacity;
        if let Some(SessionState::Active(sess)) = self.session.as_mut() {
            sess.pager.set_clean_page_cache_capacity(capacity);
        }
    }

    /// Configures whether `OPEN` enforces exact alternate-key declaration parity (`COB_KEYCHECK`).
    ///
    /// # Arguments
    ///
    /// * `strict` - `true` to require exact alternate-key match on `OPEN`, `false` to allow subsets.
    pub const fn set_strict_keycheck(&mut self, strict: bool) {
        self.strict_keycheck = strict;
    }

    /// Configures the [`DuplicateStatusPolicy`] (`Iso85` vs `GnuBdb`) for random `READ` and `REWRITE`.
    ///
    /// # Arguments
    ///
    /// * `policy` - Duplicate-key `"02"` reporting policy.
    pub const fn set_duplicate_status_policy(&mut self, policy: DuplicateStatusPolicy) {
        self.duplicate_status_policy = policy;
    }

    /// Returns the effective [`IsamSchema`] of this file connector.
    #[must_use]
    pub const fn schema(&self) -> &IsamSchema {
        &self.schema
    }

    /// Returns the declared [`IsamAccessMode`] of this file connector.
    #[must_use]
    pub const fn access_mode(&self) -> IsamAccessMode {
        self.access_mode
    }

    /// Returns `true` if the connector is currently open.
    #[must_use]
    pub const fn is_open(&self) -> bool {
        self.session.is_some()
    }

    /// Returns the live record count when open (`Some(0)` for optional-empty `INPUT`, `None` when closed).
    #[must_use]
    pub fn record_count(&self) -> Option<u64> {
        match self.session.as_ref()? {
            SessionState::OptionalMissingInput { .. } => Some(0),
            SessionState::Active(sess) => Some(sess.pager.header().record_count),
        }
    }

    /// Translates a caller-supplied declared [`KeyIndexId`] into the active physical [`KeyIndexId`].
    ///
    /// # Arguments
    ///
    /// * `declared` - Declared primary (`0`) or alternate (`1..=16`) key selector.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::InvalidDomainValue`] if `declared` exceeds the declared key count.
    pub(super) fn remap_declared_key_id(&self, declared: KeyIndexId) -> Result<KeyIndexId> {
        if declared == KeyIndexId::PRIMARY {
            return Ok(KeyIndexId::PRIMARY);
        }
        let Some(remap) = &self.key_id_remap else {
            return Ok(declared);
        };
        let ord = usize::from(declared.as_u16().saturating_sub(1));
        remap
            .get(ord)
            .copied()
            .ok_or_else(|| CoblangError::InvalidDomainValue {
                domain_type: "KeyIndexId",
                value: declared.as_u16().to_string(),
                reason: format!("alternate key index exceeds declared count {}", remap.len()),
            })
    }

    /// Validates `opened` against `self.declared_schema` under `self.strict_keycheck`, updating
    /// `self.schema` and `self.key_id_remap`.
    ///
    /// # Arguments
    ///
    /// * `physical` - Persisted [`IsamSchema`] decoded from `PageId::HEADER`.
    pub(super) fn apply_opened_schema_validation(&mut self, physical: &IsamSchema) -> bool {
        if self.strict_keycheck {
            if !self.declared_schema.is_compatible_with(physical) {
                return false;
            }
            self.schema = self.declared_schema.clone();
            self.key_id_remap = None;
            true
        } else if self.declared_schema.collating().id() == physical.collating().id()
            && let Some((merged, remap)) = self.declared_schema.merged_effective_schema(physical)
        {
            self.schema = merged;
            self.key_id_remap = Some(remap);
            true
        } else {
            false
        }
    }

    /// Executes COBOL `OPEN <mode>` on this indexed file connector.
    ///
    /// # Arguments
    ///
    /// * `mode` - Requested [`IsamOpenMode`] (`Input`, `Output`, `Io`, or `Extend`).
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError`] on underlying storage I/O or page-checksum corruption.
    pub fn open(&mut self, mode: IsamOpenMode) -> Result<FileStatusKind> {
        if self.closed_with_lock {
            return Ok(FileStatusKind::ClosedWithLock38);
        }
        if self.session.is_some() {
            return Ok(FileStatusKind::AlreadyOpen41);
        }
        if mode == IsamOpenMode::Extend && self.access_mode != IsamAccessMode::Sequential {
            return Ok(FileStatusKind::OpenPermissionDenied37);
        }

        match mode {
            IsamOpenMode::Output => {
                self.schema = self.declared_schema.clone();
                self.key_id_remap = None;
                let io = self.factory.create_truncated()?;
                let mut pager = Pager::create_new(io, self.schema.clone())?;
                pager.set_clean_page_cache_capacity(self.clean_page_cache_capacity);
                pager.set_shared_coherency(self.shared_coherency);
                pager.set_write_policy(self.write_policy);
                self.session = Some(SessionState::Active(Box::new(ActiveSession {
                    mode,
                    pager,
                    epochs: [0; MAX_ALTERNATE_KEYS + 1],
                    key_of_ref: KeyIndexId::PRIMARY,
                    fpi: FpiPosition::ExhaustedOrInvalid,
                    last_read_primary_key: None,
                    last_seq_written_primary_key: None,
                })));
                Ok(FileStatusKind::Success00)
            }
            IsamOpenMode::Input => self.open_input_session(),
            IsamOpenMode::Io | IsamOpenMode::Extend => self.open_read_write_session(mode),
        }
    }

    /// Opens an `INPUT` session against an existing or optional-missing `COBLISAM` backing store.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError`] on storage I/O or page-checksum corruption.
    pub(super) fn open_input_session(&mut self) -> Result<FileStatusKind> {
        if !self.factory.exists() {
            if self.optionality == FileOptionality::Optional {
                self.schema = self.declared_schema.clone();
                self.key_id_remap = None;
                self.session = Some(SessionState::OptionalMissingInput { exhausted: false });
                return Ok(FileStatusKind::SuccessOptionalFile05);
            }
            return Ok(FileStatusKind::FileNotFound35);
        }
        let io = self.factory.open_existing(DiskAccessPerm::ReadOnly)?;
        let mut pager = Pager::open_existing(io)?;
        pager.set_clean_page_cache_capacity(self.clean_page_cache_capacity);
        pager.set_shared_coherency(self.shared_coherency);
        if !self.apply_opened_schema_validation(&pager.header().schema) {
            return Ok(FileStatusKind::AttributeConflict39);
        }
        self.session = Some(SessionState::Active(Box::new(ActiveSession {
            mode: IsamOpenMode::Input,
            pager,
            epochs: [0; MAX_ALTERNATE_KEYS + 1],
            key_of_ref: KeyIndexId::PRIMARY,
            fpi: FpiPosition::BeforeFirst,
            last_read_primary_key: None,
            last_seq_written_primary_key: None,
        })));
        Ok(FileStatusKind::Success00)
    }

    /// Opens an `I-O` or `EXTEND` session against an existing or optional-created `COBLISAM` backing store.
    ///
    /// # Arguments
    ///
    /// * `mode` - `IsamOpenMode::Io` or `IsamOpenMode::Extend`.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError`] on storage I/O or page-checksum corruption.
    pub(super) fn open_read_write_session(&mut self, mode: IsamOpenMode) -> Result<FileStatusKind> {
        let (mut pager, status) = if self.factory.exists() {
            let io = self.factory.open_existing(DiskAccessPerm::ReadWrite)?;
            let opened = Pager::open_existing(io)?;
            if !self.apply_opened_schema_validation(&opened.header().schema) {
                return Ok(FileStatusKind::AttributeConflict39);
            }
            (opened, FileStatusKind::Success00)
        } else if self.optionality == FileOptionality::Optional {
            self.schema = self.declared_schema.clone();
            self.key_id_remap = None;
            let io = self.factory.create_truncated()?;
            let created = Pager::create_new(io, self.schema.clone())?;
            (created, FileStatusKind::SuccessOptionalFile05)
        } else {
            return Ok(FileStatusKind::FileNotFound35);
        };
        pager.set_clean_page_cache_capacity(self.clean_page_cache_capacity);
        pager.set_shared_coherency(self.shared_coherency);
        pager.set_write_policy(self.write_policy);

        let last_seq_written_primary_key = if mode == IsamOpenMode::Extend {
            let max_bound = vec![0xFF_u8; MAX_KEY_BYTES];
            let last = seek_upper_bound(
                &mut pager,
                KeyIndexId::PRIMARY,
                &max_bound,
                u64::MAX,
                BoundInclusion::Inclusive,
            )?;
            last.map(|loc| loc.entry.key)
        } else {
            None
        };

        self.session = Some(SessionState::Active(Box::new(ActiveSession {
            mode,
            pager,
            epochs: [0; MAX_ALTERNATE_KEYS + 1],
            key_of_ref: KeyIndexId::PRIMARY,
            fpi: if mode == IsamOpenMode::Io {
                FpiPosition::BeforeFirst
            } else {
                FpiPosition::ExhaustedOrInvalid
            },
            last_read_primary_key: None,
            last_seq_written_primary_key,
        })));
        Ok(status)
    }

    /// Reopens an existing `COBLISAM` backing store after transactional `ROLLBACK`, preserving `mode`
    /// (`Output`, `Io`, `Extend`, or `Input`) without truncating committed pages.
    ///
    /// # Arguments
    ///
    /// * `mode` - Active [`IsamOpenMode`] to restore on the reopened session.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError`] on storage I/O or page-checksum corruption.
    pub fn reopen_after_rollback(&mut self, mode: IsamOpenMode) -> Result<FileStatusKind> {
        let _ignored = self.session.take();
        if mode == IsamOpenMode::Input {
            return self.open_input_session();
        }
        let io = self.factory.open_existing(DiskAccessPerm::ReadWrite)?;
        let mut pager = Pager::open_existing(io)?;
        pager.set_clean_page_cache_capacity(self.clean_page_cache_capacity);
        pager.set_shared_coherency(self.shared_coherency);
        pager.set_write_policy(self.write_policy);
        if !self.apply_opened_schema_validation(&pager.header().schema) {
            return Ok(FileStatusKind::AttributeConflict39);
        }
        let last_seq_written_primary_key =
            if matches!(mode, IsamOpenMode::Output | IsamOpenMode::Extend)
                && self.access_mode == IsamAccessMode::Sequential
            {
                let max_bound = vec![0xFF_u8; MAX_KEY_BYTES];
                seek_upper_bound(
                    &mut pager,
                    KeyIndexId::PRIMARY,
                    &max_bound,
                    u64::MAX,
                    BoundInclusion::Inclusive,
                )?
                .map(|loc| loc.entry.key)
            } else {
                None
            };
        self.session = Some(SessionState::Active(Box::new(ActiveSession {
            mode,
            pager,
            epochs: [0; MAX_ALTERNATE_KEYS + 1],
            key_of_ref: KeyIndexId::PRIMARY,
            fpi: if mode == IsamOpenMode::Io {
                FpiPosition::BeforeFirst
            } else {
                FpiPosition::ExhaustedOrInvalid
            },
            last_read_primary_key: None,
            last_seq_written_primary_key,
        })));
        Ok(FileStatusKind::Success00)
    }

    /// Executes COBOL `CLOSE` (`Normal` or `WithLock`) on this connector.
    ///
    /// # Arguments
    ///
    /// * `disposition` - [`CloseDisposition::Normal`] or [`CloseDisposition::WithLock`].
    pub fn close(&mut self, disposition: CloseDisposition) -> FileStatusKind {
        let Some(taken) = self.session.take() else {
            return FileStatusKind::NotOpenOnClose42;
        };
        let flush_err = match taken {
            SessionState::Active(mut sess) => sess.pager.flush_coalesced().is_err(),
            SessionState::OptionalMissingInput { .. } => false,
        };
        self.unlock_records();
        if disposition == CloseDisposition::WithLock {
            self.closed_with_lock = true;
        }
        if flush_err {
            FileStatusKind::PermanentError30
        } else {
            FileStatusKind::Success00
        }
    }

    /// Executes generic/partial-key or full-key COBOL `START` (`=`, `>`, `>=`, `<`, `<=`).
    ///
    /// # Arguments
    ///
    /// * `key_id` - Primary (`KeyIndexId::PRIMARY`) or alternate (`KeyIndexId::alternate(i)`) key.
    /// * `relation` - Relational operator (`Equal`, `Greater`, `GreaterOrEqual`, `Less`, `LessOrEqual`).
    /// * `partial_raw_key` - Raw key or leading prefix bytes (`1..=key_spec.total_byte_len()`).
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::InvalidDomainValue`] if `key_id` or `partial_raw_key` length is invalid,
    /// or [`CoblangError::IsamStorage`] / [`CoblangError::Io`] on storage failure.
    pub fn start(
        &mut self,
        key_id: KeyIndexId,
        relation: StartRelation,
        partial_raw_key: &[u8],
    ) -> Result<FileStatusKind> {
        let key_id = self.remap_declared_key_id(key_id)?;
        let key_spec = self.schema.key_spec(key_id)?;
        let full_len = key_spec.total_byte_len();
        if partial_raw_key.is_empty() || partial_raw_key.len() > full_len {
            return Err(CoblangError::InvalidDomainValue {
                domain_type: "StartKeyPrefix",
                value: format!("len={}", partial_raw_key.len()),
                reason: format!("START key prefix length must be in 1..={full_len}"),
            });
        }
        let encoded_prefix = self.schema.encode_key_for_spec(key_spec, partial_raw_key);

        if self.access_mode == IsamAccessMode::Random {
            return Ok(FileStatusKind::ReadWrongOpenMode47);
        }
        let sess = match self.session.as_mut() {
            None => return Ok(FileStatusKind::ReadWrongOpenMode47),
            Some(SessionState::OptionalMissingInput { exhausted }) => {
                *exhausted = true;
                return Ok(FileStatusKind::RecordNotFound23);
            }
            Some(SessionState::Active(active)) => active.as_mut(),
        };
        if !matches!(sess.mode, IsamOpenMode::Input | IsamOpenMode::Io) {
            return Ok(FileStatusKind::ReadWrongOpenMode47);
        }
        refresh_active_session_generation(sess)?;
        sess.last_read_primary_key = None;
        if relation == StartRelation::Equal
            && partial_raw_key.len() == full_len
            && key_spec.is_suppressed(partial_raw_key)
        {
            sess.fpi = FpiPosition::ExhaustedOrInvalid;
            return Ok(FileStatusKind::RecordNotFound23);
        }

        let mut padded_max = encoded_prefix.clone();
        padded_max.resize(full_len, 0xFF);

        let candidate = match relation {
            StartRelation::Equal => {
                let loc = seek_lower_bound(
                    &mut sess.pager,
                    key_id,
                    &encoded_prefix,
                    0,
                    BoundInclusion::Inclusive,
                )?;
                loc.filter(|l| l.entry.key.starts_with(&encoded_prefix))
            }
            StartRelation::GreaterOrEqual => seek_lower_bound(
                &mut sess.pager,
                key_id,
                &encoded_prefix,
                0,
                BoundInclusion::Inclusive,
            )?,
            StartRelation::Greater => seek_lower_bound(
                &mut sess.pager,
                key_id,
                &padded_max,
                u64::MAX,
                BoundInclusion::Exclusive,
            )?,
            StartRelation::Less => seek_upper_bound(
                &mut sess.pager,
                key_id,
                &encoded_prefix,
                0,
                BoundInclusion::Exclusive,
            )?,
            StartRelation::LessOrEqual => seek_upper_bound(
                &mut sess.pager,
                key_id,
                &padded_max,
                u64::MAX,
                BoundInclusion::Inclusive,
            )?,
        };

        let Some(loc) = candidate else {
            sess.fpi = FpiPosition::ExhaustedOrInvalid;
            return Ok(FileStatusKind::RecordNotFound23);
        };

        let epoch = sess
            .epochs
            .get(usize::from(key_id.as_u16()))
            .copied()
            .unwrap_or(0);
        sess.key_of_ref = key_id;
        sess.fpi = FpiPosition::PositionedAt {
            key: loc.entry.key,
            seq: loc.entry.seq,
            hint: LeafCursorHint {
                epoch,
                leaf_id: loc.leaf_id,
                slot: loc.slot,
            },
        };
        Ok(FileStatusKind::Success00)
    }
}
