//! Cohesive `state_and_connectors` submodule for `fileio_abi`.

use super::indexed_ops_abi::close_managed_connector;

#[cfg(not(target_family = "wasm"))]
use super::indexed_ops_abi::{acquire_os_flock, release_os_flock};

use crate::fileio_abi::EXTFH_STATE;

use crate::fileio_abi::FILEIO_STATE;

use crate::fileio_abi::TX_APPLY_SCOPE;

#[cfg(any(
    any(
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd"
    ),
    target_os = "linux"
))]
use crate::fileio_abi::posix_byte_lock;

use super::seq_rel_ops_abi::resolve_effective_io_override;

use super::tx_and_wal::{flush_connector_buffers, replay_closed_isam_wal};

#[cfg(not(target_family = "wasm"))]
use super::register_fileio_builtin_symbols;
#[cfg(windows)]
use super::win32_flock;
use super::{
    CachedConnectorEnv, CallfhCallbackFn, ConnectorEngine, ConnectorRegistryKey, ExtfhThreadState,
    FILEIO_ENV_EPOCH, FileIoThreadState, ManagedConnector, OsByteRangeLockAdapter,
    PROCESS_FILE_LOCKS, REGISTERED_CALLFH, RuntimeEnvLookup, TxApplyScopeState, TxBaselineKind,
    TxCheckpoint, WalOwnerLock, bump_fileio_env_epoch,
};

#[cfg(not(target_family = "wasm"))]
use coblang_common::CoblangError;
use coblang_common::{RecordLockSlotOffset, Result};

use coblang_fileio::{
    CloseDisposition, EnvLookup, FileLockRegistry, OpenMode, OsRecordLockPort, RecordLockAttempt,
    RecordLockKind, RelativeSlotJournal, VirtualFileRegistry, env_flag_enabled,
};

use coblang_hir::HirFileOrganization;

use coblang_isam::{
    DiskAccessPerm, DiskPageIo, InMemoryWalStorage, OsWalStorage, PageIo, VfsPageIo, WalAttachMode,
    WalStoragePort,
};

use coblang_rt_core::with_global_runtime;

use std::collections::{BTreeMap, BTreeSet};

#[cfg(not(target_family = "wasm"))]
use std::fs::{self, File, OpenOptions};

use std::path::{Path, PathBuf};

use std::sync::atomic::Ordering as AtomicOrdering;

use std::sync::Arc;
#[cfg(not(target_family = "wasm"))]
use std::sync::Mutex;

impl ConnectorRegistryKey {
    /// Formats `self` into its diagnostic string representation (`"U:<u>:<f>"` or `"<name>"`).
    #[must_use]
    pub(super) fn to_diag_string(&self) -> String {
        match self {
            Self::UnitOwned {
                owner_unit,
                owner_fc,
            } => format!("U:{owner_unit}:{owner_fc}"),
            Self::Named(s) => String::from(s.as_ref()),
        }
    }
}

impl CachedConnectorEnv {
    /// Bit `0`: `COB_TRACE_IO` / `IO_<name>=trace`.
    pub(super) const TRACE_IO_BIT: u8 = 1 << 0;
    /// Bit `1`: `COB_SYNC`.
    pub(super) const SYNC_ON_WRITE_BIT: u8 = 1 << 1;
    /// Bit `2`: `IO_<name>` `with_rollback != Some(false)`.
    pub(super) const WITH_ROLLBACK_BIT: u8 = 1 << 2;

    /// Returns `true` when `COB_TRACE_IO` / `IO_<name>=trace` is active.
    #[must_use]
    pub(super) const fn trace_io(self) -> bool {
        (self.flags_bits & Self::TRACE_IO_BIT) != 0
    }

    /// Returns `true` when `COB_SYNC` write synchronization is active.
    #[must_use]
    pub(super) const fn sync_on_write(self) -> bool {
        (self.flags_bits & Self::SYNC_ON_WRITE_BIT) != 0
    }

    /// Returns `true` when `IO_<name>` rollback snapshotting is active.
    #[must_use]
    pub(super) const fn with_rollback(self) -> bool {
        (self.flags_bits & Self::WITH_ROLLBACK_BIT) != 0
    }
}

/// Registers or clears a custom `-fcallfh=<handler>` External File Handler callback.
///
/// # Arguments
///
/// * `handler` - Optional C-ABI `int handler(unsigned char *opcode, FCD3 *fcd)` function pointer.
#[expect(
    unsafe_code,
    reason = "Exported clean-room `-fcallfh` registration C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub extern "C" fn coblang_rt_register_callfh(handler: Option<CallfhCallbackFn>) {
    *REGISTERED_CALLFH
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = handler;
}

/// Returns the active `-fcallfh` callback if one was registered via [`coblang_rt_register_callfh`].
#[must_use]
pub(super) fn active_callfh_handler() -> Option<CallfhCallbackFn> {
    *REGISTERED_CALLFH
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Returns the Linux `fcntl` non-blocking record-lock command (`F_SETLK = 6` on 64-bit,
/// `F_SETLK64 = 13` on 32-bit `ILP32` targets using 64-bit `off64_t` `struct flock64`).
///
/// # Arguments
///
/// * `ptr_width` - Target pointer byte width (`Bytes4` or `Bytes8`).
#[must_use]
pub const fn linux_fcntl_setlk_cmd(
    ptr_width: coblang_common::PointerByteWidth,
) -> core::ffi::c_int {
    match ptr_width {
        coblang_common::PointerByteWidth::Bytes4 => 13,
        coblang_common::PointerByteWidth::Bytes8 => 6,
    }
}

impl OsByteRangeLockAdapter {
    /// Constructs a new [`OsByteRangeLockAdapter`] placing sidecar `.lck` files in `lock_dir`.
    ///
    /// # Arguments
    ///
    /// * `lock_dir` - Writable temporary directory shared by concurrent processes on this host.
    #[must_use]
    pub const fn new(lock_dir: PathBuf) -> Self {
        Self {
            lock_dir,
            #[cfg(not(target_family = "wasm"))]
            sidecars: Mutex::new(BTreeMap::new()),
        }
    }

    /// Opens or retrieves the persistent sidecar lock [`File`] for `path`.
    ///
    /// # Arguments
    ///
    /// * `path` - Target COBOL data file path.
    /// * `slot` - Active slot for diagnostic reporting on error.
    ///
    /// # Errors
    ///
    /// Returns `CoblangError::OsRecordLock` (or a propagated `CoblangError`) if validation, parsing, or execution fails.
    #[cfg(not(target_family = "wasm"))]
    pub(super) fn sidecar_for(&self, path: &Path, slot: RecordLockSlotOffset) -> Result<Arc<File>> {
        let canon = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        let cached = self
            .sidecars
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&canon)
            .cloned();
        if let Some(existing) = cached {
            return Ok(existing);
        }
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        for &b in canon.as_os_str().as_encoded_bytes() {
            hash ^= u64::from(b);
            hash = hash.wrapping_mul(0x0100_0000_01b3);
        }
        let sidecar_path = self.lock_dir.join(format!("coblang-rlock-{hash:016x}.lck"));
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(&sidecar_path)
            .map_err(|e| CoblangError::OsRecordLock {
                path: path.to_path_buf(),
                offset: slot.get(),
                reason: e.to_string(),
            })?;
        let arc = Arc::new(file);
        let mut guard = self
            .sidecars
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Ok(Arc::clone(guard.entry(canon).or_insert(arc)))
    }
}

impl OsRecordLockPort for OsByteRangeLockAdapter {
    /// Acquires a non-blocking 1-byte OS record lock at `slot` for `path`.
    ///
    /// # Arguments
    ///
    /// * `path` - Target COBOL data file path.
    /// * `slot` - High-offset [`RecordLockSlotOffset`].
    /// * `kind` - Shared vs exclusive [`RecordLockKind`].
    fn try_acquire_record_lock(
        &self,
        path: &Path,
        slot: RecordLockSlotOffset,
        kind: RecordLockKind,
    ) -> Result<RecordLockAttempt> {
        let excl = kind == RecordLockKind::Exclusive;
        #[cfg(any(
            target_os = "macos",
            target_os = "ios",
            target_os = "freebsd",
            target_os = "openbsd",
            target_os = "netbsd",
            target_os = "linux"
        ))]
        {
            let sidecar = self.sidecar_for(path, slot)?;
            let granted = posix_byte_lock::try_lock(&sidecar, slot.as_posix_off_t(), excl)
                .map_err(|e| CoblangError::OsRecordLock {
                    path: path.to_path_buf(),
                    offset: slot.get(),
                    reason: e.to_string(),
                })?;
            Ok(if granted {
                RecordLockAttempt::Granted
            } else {
                RecordLockAttempt::Contended51
            })
        }
        #[cfg(windows)]
        {
            let sidecar = self.sidecar_for(path, slot)?;
            let granted =
                win32_flock::try_lock_byte_slot(&sidecar, slot.get(), excl).map_err(|e| {
                    CoblangError::OsRecordLock {
                        path: path.to_path_buf(),
                        offset: slot.get(),
                        reason: e.to_string(),
                    }
                })?;
            Ok(if granted {
                RecordLockAttempt::Granted
            } else {
                RecordLockAttempt::Contended51
            })
        }
        #[cfg(not(any(
            target_os = "macos",
            target_os = "ios",
            target_os = "freebsd",
            target_os = "openbsd",
            target_os = "netbsd",
            target_os = "linux",
            windows
        )))]
        {
            if !crate::rt_pal::has_host_filesystem() {
                return Ok(RecordLockAttempt::Granted);
            }
            let granted = crate::wasm_host_abi::try_acquire_wasm_fs_record_lock_in(
                &self.lock_dir,
                path,
                slot.get(),
                excl,
            );
            Ok(if granted {
                RecordLockAttempt::Granted
            } else {
                RecordLockAttempt::Contended51
            })
        }
    }

    /// Releases a 1-byte OS record lock at `slot` for `path`.
    ///
    /// # Arguments
    ///
    /// * `path` - Target COBOL data file path.
    /// * `slot` - High-offset [`RecordLockSlotOffset`].
    fn release_record_lock(&self, path: &Path, slot: RecordLockSlotOffset) -> Result<()> {
        #[cfg(any(
            target_os = "macos",
            target_os = "ios",
            target_os = "freebsd",
            target_os = "openbsd",
            target_os = "netbsd",
            target_os = "linux"
        ))]
        {
            let sidecar = self.sidecar_for(path, slot)?;
            posix_byte_lock::unlock(&sidecar, slot.as_posix_off_t()).map_err(|e| {
                CoblangError::OsRecordLock {
                    path: path.to_path_buf(),
                    offset: slot.get(),
                    reason: e.to_string(),
                }
            })
        }
        #[cfg(windows)]
        {
            let sidecar = self.sidecar_for(path, slot)?;
            win32_flock::unlock_byte_slot(&sidecar, slot.get()).map_err(|e| {
                CoblangError::OsRecordLock {
                    path: path.to_path_buf(),
                    offset: slot.get(),
                    reason: e.to_string(),
                }
            })
        }
        #[cfg(not(any(
            target_os = "macos",
            target_os = "ios",
            target_os = "freebsd",
            target_os = "openbsd",
            target_os = "netbsd",
            target_os = "linux",
            windows
        )))]
        {
            if crate::rt_pal::has_host_filesystem() {
                crate::wasm_host_abi::release_wasm_fs_record_lock_in(
                    &self.lock_dir,
                    path,
                    slot.get(),
                );
            }
            Ok(())
        }
    }
}

/// Constructs a [`FileLockRegistry`] backed by [`OsByteRangeLockAdapter`] in `lock_dir`.
///
/// # Arguments
///
/// * `lock_dir` - Directory storing sidecar `.lck` files.
#[must_use]
pub fn new_os_byte_range_lock_registry(lock_dir: PathBuf) -> FileLockRegistry {
    FileLockRegistry::with_os_port(Arc::new(OsByteRangeLockAdapter::new(lock_dir)))
}

impl EnvLookup for RuntimeEnvLookup {
    /// Looks up `key` against active `SET ENVIRONMENT` overrides before falling back to `std::env::var`.
    ///
    /// # Arguments
    ///
    /// * `key` - Environment variable name.
    fn get_var(&self, key: &str) -> Option<String> {
        with_global_runtime(|rt| rt.lookup_env(key))
    }
}

impl ManagedConnector {
    /// Returns current `(trace_io, sync_on_write, with_rollback)` flags, refreshing only when [`FILEIO_ENV_EPOCH`] changed.
    pub(super) fn env_flags(&self) -> CachedConnectorEnv {
        let cur_epoch = FILEIO_ENV_EPOCH.load(AtomicOrdering::Relaxed);
        let cached = self.env_cache.get();
        if cached.epoch == cur_epoch {
            return cached;
        }
        let ov = resolve_effective_io_override(&self.spec.file_name, self.active_path.as_deref());
        let trace_io = ov
            .trace_io
            .unwrap_or_else(|| env_flag_enabled(&RuntimeEnvLookup, "COB_TRACE_IO"));
        let sync_raw = RuntimeEnvLookup.get_var("COB_SYNC");
        let sync_on_write = env_flag_enabled(&RuntimeEnvLookup, "COB_SYNC")
            || sync_raw
                .as_deref()
                .is_some_and(|v| matches!(v.trim(), "P" | "p" | "S" | "s"));
        let mut flags_bits = 0_u8;
        if trace_io {
            flags_bits |= CachedConnectorEnv::TRACE_IO_BIT;
        }
        if sync_on_write {
            flags_bits |= CachedConnectorEnv::SYNC_ON_WRITE_BIT;
        }
        if ov.with_rollback != Some(false) {
            flags_bits |= CachedConnectorEnv::WITH_ROLLBACK_BIT;
        }
        let fresh = CachedConnectorEnv {
            epoch: cur_epoch,
            flags_bits,
        };
        self.env_cache.set(fresh);
        fresh
    }
}

impl ExtfhThreadState {
    /// Creates an empty [`ExtfhThreadState`] sharing [`shared_thread_file_locks`].
    pub(super) fn new() -> Self {
        #[cfg(not(target_family = "wasm"))]
        register_fileio_builtin_symbols();
        Self {
            locks: shared_thread_file_locks(),
            next_id: 0x4000_0001,
            next_extfh_handle: 0x5846_0001,
            extfh_sessions: BTreeMap::new(),
            tx_checkpoints: BTreeMap::new(),
        }
    }
}

impl FileIoThreadState {
    /// Creates an empty [`FileIoThreadState`].
    pub(super) fn new() -> Self {
        #[cfg(not(target_family = "wasm"))]
        register_fileio_builtin_symbols();
        Self {
            locks: shared_thread_file_locks(),
            next_id: 1,
            connectors: BTreeMap::new(),
            tx_checkpoints: BTreeMap::new(),
            active_declaratives: BTreeSet::new(),
            last_rec_len: -1,
            last_rel_key: -1,
            last_linage_counter: -1,
            last_fatal: None,
            suppress_exit_for_tests: false,
            vfiles: VirtualFileRegistry::new(),
            fh_regs: BTreeMap::new(),
        }
    }

    /// Clears per-statement output staging registers prior to an I/O verb.
    pub(super) const fn clear_staging(&mut self) {
        self.last_rec_len = -1;
        self.last_rel_key = -1;
        self.last_linage_counter = -1;
    }
}

impl TxApplyScopeState {
    /// Resets all `APPLY COMMIT` enrollments and status bindings on run-unit exit.
    pub(super) fn clear(&mut self) {
        self.active = false;
        self.enrolled_files.clear();
        self.enrolled_ws.clear();
        self.status_ptrs.clear();
    }
}

/// Returns `true` when `file_name` is eligible for `COMMIT`/`ROLLBACK` under the active `APPLY COMMIT` scope.
///
/// # Arguments
///
/// * `file_name` - Logical COBOL `FD` connector name.
pub(super) fn is_apply_commit_file_allowed(file_name: &str) -> bool {
    TX_APPLY_SCOPE
        .with_borrow(|sc| !sc.active || sc.enrolled_files.contains(&file_name.to_ascii_uppercase()))
}

/// Records a non-null 2-byte `FILE STATUS` storage pointer for `file_name`.
///
/// # Arguments
///
/// * `file_name` - Logical COBOL `FD` connector name.
/// * `status_ptr` - Optional 2-byte Working-Storage `FILE STATUS` buffer pointer.
pub(super) fn remember_connector_status_ptr(file_name: &str, status_ptr: *mut u8) {
    if !status_ptr.is_null() {
        TX_APPLY_SCOPE.with_borrow_mut(|sc| {
            let _ignored = sc.status_ptrs.insert(
                file_name.to_ascii_uppercase(),
                status_ptr.expose_provenance(),
            );
        });
    }
}

/// Writes `status` into the registered 2-byte `FILE STATUS` slot for `file_name` (and raises `EC-I-O-*` when non-`"00"`).
///
/// # Arguments
///
/// * `file_name` - Logical COBOL `FD` connector name.
/// * `status` - Two-byte ASCII `FILE STATUS` code (`*b"00"` or `*b"30"`).
#[expect(
    unsafe_code,
    reason = "Restores provenanced Working-Storage `FILE STATUS` pointer registered by `OPEN` or `APPLY COMMIT`."
)]
pub(super) fn propagate_tx_file_status(file_name: &str, status: [u8; 2]) {
    let addr_opt = TX_APPLY_SCOPE
        .with_borrow(|sc| sc.status_ptrs.get(&file_name.to_ascii_uppercase()).copied());
    if let Some(addr) = addr_opt {
        let ptr = core::ptr::with_exposed_provenance_mut::<[u8; 2]>(addr);
        // SAFETY: `addr` points to a live 2-byte `Working-Storage` `FILE STATUS` buffer for the active run unit.
        unsafe {
            *ptr = status;
        }
    }
    if status != *b"00" {
        crate::m13_abi::note_io_exception(status, file_name);
    }
}

/// Refreshes all `APPLY COMMIT` Working-Storage baseline snapshots from live storage during `COMMIT`.
#[expect(
    unsafe_code,
    reason = "Reads live Working-Storage bytes for `APPLY COMMIT`-enrolled `01`/`77` items."
)]
pub(super) fn commit_enrolled_ws_snapshots() {
    TX_APPLY_SCOPE.with_borrow_mut(|sc| {
        for snap in &mut sc.enrolled_ws {
            let p = core::ptr::with_exposed_provenance::<u8>(snap.ptr);
            // SAFETY: `(snap.ptr, snap.len)` spans a live Working-Storage item enrolled by `coblang_rt_tx_enroll_ws`.
            let live = unsafe { core::slice::from_raw_parts(p, snap.len) };
            snap.committed.clear();
            snap.committed.extend_from_slice(live);
        }
    });
}

/// Restores all `APPLY COMMIT` Working-Storage items from their last committed baseline during `ROLLBACK`.
#[expect(
    unsafe_code,
    reason = "Restores committed baseline bytes into live Working-Storage `01`/`77` items."
)]
pub(super) fn rollback_enrolled_ws_snapshots() {
    TX_APPLY_SCOPE.with_borrow(|sc| {
        for snap in &sc.enrolled_ws {
            let p = core::ptr::with_exposed_provenance_mut::<u8>(snap.ptr);
            // SAFETY: `(snap.ptr, snap.len)` spans a live writable Working-Storage item enrolled by `coblang_rt_tx_enroll_ws`.
            let live = unsafe { core::slice::from_raw_parts_mut(p, snap.len) };
            live.copy_from_slice(&snap.committed);
        }
    });
}

/// Unwraps an optional connector path, defaulting to an empty [`Path`] when `None`.
///
/// # Arguments
///
/// * `path_opt` - Optional active connector [`Path`].
#[doc(hidden)]
#[must_use]
pub fn active_path_or_empty(path_opt: Option<&Path>) -> &Path {
    path_opt.unwrap_or_else(|| Path::new(""))
}

/// Returns the process-shared [`FileLockRegistry`] backed by [`OsByteRangeLockAdapter`] on native OS targets.
pub(super) fn shared_thread_file_locks() -> FileLockRegistry {
    PROCESS_FILE_LOCKS
        .get_or_init(|| {
            #[cfg(target_family = "wasm")]
            {
                new_os_byte_range_lock_registry(PathBuf::from(".coblang_locks"))
            }
            #[cfg(not(target_family = "wasm"))]
            {
                new_os_byte_range_lock_registry(coblang_common::temp_dir_or_wasi_fallback())
            }
        })
        .clone()
}

/// Executes `f` with shared access to [`EXTFH_STATE`].
///
/// # Arguments
///
/// * `f` - Closure inspecting [`ExtfhThreadState`].
pub(super) fn with_extfh_state<R>(f: impl FnOnce(&ExtfhThreadState) -> R) -> R {
    EXTFH_STATE.with_borrow_mut(|opt| f(opt.get_or_insert_with(ExtfhThreadState::new)))
}

/// Executes `f` with exclusive access to [`EXTFH_STATE`].
///
/// # Arguments
///
/// * `f` - Closure mutating [`ExtfhThreadState`].
pub(super) fn with_extfh_state_mut<R>(f: impl FnOnce(&mut ExtfhThreadState) -> R) -> R {
    EXTFH_STATE.with_borrow_mut(|opt| f(opt.get_or_insert_with(ExtfhThreadState::new)))
}

/// Executes `f` with shared access to [`FILEIO_STATE`].
///
/// # Arguments
///
/// * `f` - Closure inspecting [`FileIoThreadState`].
pub(super) fn with_fileio_state<R>(f: impl FnOnce(&FileIoThreadState) -> R) -> R {
    FILEIO_STATE.with_borrow_mut(|opt| f(opt.get_or_insert_with(FileIoThreadState::new)))
}

/// Executes `f` with exclusive access to [`FILEIO_STATE`].
///
/// # Arguments
///
/// * `f` - Closure mutating [`FileIoThreadState`].
pub(super) fn with_fileio_state_mut<R>(f: impl FnOnce(&mut FileIoThreadState) -> R) -> R {
    FILEIO_STATE.with_borrow_mut(|opt| f(opt.get_or_insert_with(FileIoThreadState::new)))
}

/// Flushes buffered write slabs across all open file connectors without closing them.
pub fn flush_all_open_connector_buffers() {
    with_fileio_state_mut(|st| {
        for conn in st.connectors.values_mut() {
            let _ignored = flush_connector_buffers(&mut conn.engine);
        }
    });
}

/// Computes the companion `<path>.wal.own` advisory lock path used to distinguish live WAL writers from crashed orphans.
///
/// # Arguments
///
/// * `data_path` - Physical `COBLISAM` data file path.
#[must_use]
pub(super) fn wal_owner_lock_path(data_path: &Path) -> PathBuf {
    let mut os = data_path.as_os_str().to_os_string();
    os.push(".wal.own");
    PathBuf::from(os)
}

/// Returns `true` when cross-process filesystem advisory locks (`.coblang_locks` or OS `flock`) are active.
#[inline]
pub(super) fn has_cross_proc_lock_fs() -> bool {
    #[cfg(target_family = "wasm")]
    {
        crate::rt_pal::has_host_filesystem()
    }
    #[cfg(not(target_family = "wasm"))]
    {
        !crate::wasm_host_abi::is_memory_vfs_mode_active()
    }
}

/// Opens an existing `COBLISAM` [`PageIo`] via [`VfsPageIo`] when `MemoryVfs` mode is active or [`DiskPageIo`] otherwise.
///
/// # Arguments
///
/// * `path` - Target `COBLISAM` file path.
/// * `perm` - Read-only vs read-write permission.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if `path` cannot be opened.
pub(super) fn open_existing_page_io(path: &Path, perm: DiskAccessPerm) -> Result<Box<dyn PageIo>> {
    if crate::wasm_host_abi::is_memory_vfs_mode_active() {
        Ok(Box::new(VfsPageIo::open_existing(
            coblang_fileio::global_memory_vfs().clone(),
            path,
            perm,
        )?))
    } else {
        Ok(Box::new(DiskPageIo::open_existing(path, perm)?))
    }
}

/// Acquires a non-blocking shared or exclusive advisory lock on `<data_path>.wal.own`.
///
/// # Arguments
///
/// * `own_path` - Companion `<data_path>.wal.own` path.
/// * `exclusive` - `true` for exclusive lock (`LOCK_EX`), `false` for shared (`LOCK_SH`).
pub(super) fn try_acquire_wal_owner_flock(
    own_path: &Path,
    exclusive: bool,
) -> Option<WalOwnerLock> {
    #[cfg(target_family = "wasm")]
    {
        let lock_root = Path::new(".coblang_locks");
        let w_key = format!(
            "w:{}",
            crate::wasm_host_abi::normalize_wasm_lock_key(own_path)
        );
        let wasm_token =
            crate::wasm_host_abi::acquire_wasm_fs_flock_in(lock_root, &w_key, exclusive)?;
        Some(WalOwnerLock { wasm_token })
    }
    #[cfg(not(target_family = "wasm"))]
    {
        acquire_os_flock(own_path, exclusive)
            .ok()
            .map(|file| WalOwnerLock { file })
    }
}

/// Releases a held [`WalOwnerLock`] advisory lock guard.
///
/// # Arguments
///
/// * `guard` - Held [`WalOwnerLock`] to unlock and close.
pub(super) fn release_wal_owner_flock(guard: WalOwnerLock) {
    #[cfg(target_family = "wasm")]
    {
        let tok = guard.wasm_token;
        _ = guard;
        crate::wasm_host_abi::release_wasm_fs_flock_in(Path::new(".coblang_locks"), tok);
    }
    #[cfg(not(target_family = "wasm"))]
    {
        release_os_flock(guard.file);
    }
}

/// Acquires a shared advisory lock on `<data_path>.wal.own` marking this process as a live WAL owner.
///
/// # Arguments
///
/// * `data_path` - Physical `COBLISAM` data file path.
pub(super) fn acquire_wal_owner_lock(data_path: &Path) -> Option<WalOwnerLock> {
    if !has_cross_proc_lock_fs() {
        return None;
    }
    let own_path = wal_owner_lock_path(data_path);
    #[cfg(target_family = "wasm")]
    {
        if !crate::rt_pal::rt_fs_exists(&own_path) {
            let _ignored = crate::rt_pal::rt_fs_write(&own_path, b"");
        }
    }
    #[cfg(not(target_family = "wasm"))]
    {
        let _ignored = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(&own_path);
    }
    try_acquire_wal_owner_flock(&own_path, false)
}

/// Releases a live WAL owner lock and unlinks any checkpointed `.wal` / `.wal.own` sidecars on normal run-unit exit.
///
/// # Arguments
///
/// * `tx_checkpoints` - Checkpoints drained on `STOP RUN` / `cob_tidy`.
pub(super) fn cleanup_tx_checkpoints_on_exit(tx_checkpoints: &mut BTreeMap<PathBuf, TxCheckpoint>) {
    let vfs_active = crate::wasm_host_abi::is_memory_vfs_mode_active();
    for (p, cp) in std::mem::take(tx_checkpoints) {
        if let TxBaselineKind::IsamWal {
            owner_lock,
            mem_wal,
        } = cp.baseline
        {
            if let Some(mw) = mem_wal {
                let _ignored = mw.clear();
            }
            if let Some(lf) = owner_lock {
                release_wal_owner_flock(lf);
            }
            if !vfs_active {
                let own_p = wal_owner_lock_path(&p);
                if crate::rt_pal::rt_fs_exists(&own_p) {
                    if let Some(excl) = try_acquire_wal_owner_flock(&own_p, true) {
                        let _ignored = OsWalStorage::for_data_path(&p).clear();
                        let _ignored = crate::rt_pal::rt_fs_remove_file(&own_p);
                        release_wal_owner_flock(excl);
                    }
                } else {
                    let _ignored = OsWalStorage::for_data_path(&p).clear();
                }
            }
        }
    }
}

/// Probes `<data_path>.wal` before `OPEN` and performs automatic crash recovery if an unowned `.wal` was left by a dead process.
///
/// # Arguments
///
/// * `data_path` - Physical `COBLISAM` data file path.
pub(super) fn maybe_recover_orphaned_isam_wal(data_path: &Path) {
    let wal_store = OsWalStorage::for_data_path(data_path);
    if !wal_store.exists().unwrap_or(false) {
        return;
    }
    let own_path = wal_owner_lock_path(data_path);
    if crate::rt_pal::rt_fs_exists(&own_path) {
        let Some(excl_guard) = try_acquire_wal_owner_flock(&own_path, true) else {
            return;
        };
        let _ignored = replay_closed_isam_wal(data_path, None);
        let _ignored = crate::rt_pal::rt_fs_remove_file(&own_path);
        release_wal_owner_flock(excl_guard);
    } else {
        let _ignored = replay_closed_isam_wal(data_path, None);
    }
}

/// Flushes, closes, and clears all open file connectors on `STOP RUN` or `cob_tidy`.
pub fn close_all_open_connectors() {
    bump_fileio_env_epoch();
    FILEIO_STATE.with_borrow_mut(|opt| {
        if let Some(st) = opt.as_mut() {
            for conn in st.connectors.values_mut() {
                if conn.active_mode.is_some() {
                    let _ignored =
                        close_managed_connector(conn, CloseDisposition::Normal, &st.locks);
                }
            }
            st.connectors.clear();
            st.fh_regs.clear();
            st.vfiles = VirtualFileRegistry::new();
            cleanup_tx_checkpoints_on_exit(&mut st.tx_checkpoints);
            st.active_declaratives.clear();
            st.clear_staging();
        }
    });
    EXTFH_STATE.with_borrow_mut(|opt| {
        if let Some(est) = opt.as_mut() {
            for conn in est.extfh_sessions.values_mut() {
                let _ignored = close_managed_connector(conn, CloseDisposition::Normal, &est.locks);
            }
            est.extfh_sessions.clear();
            cleanup_tx_checkpoints_on_exit(&mut est.tx_checkpoints);
        }
    });
    TX_APPLY_SCOPE.with_borrow_mut(TxApplyScopeState::clear);
    #[cfg(not(target_family = "wasm"))]
    register_fileio_builtin_symbols();
}

/// Records an initial transactional baseline on `OPEN` and binds `WalJournal` / `RelativeSlotJournal` to `engine`.
///
/// # Arguments
///
/// * `tx_checkpoints` - Thread checkpoint map.
/// * `engine` - Newly opened [`ConnectorEngine`].
/// * `file_name` - Logical connector name.
/// * `org` - Connector [`HirFileOrganization`].
/// * `path` - Physical file path.
/// * `mode` - Opened [`OpenMode`].
/// * `existed_before` - Whether `path` existed on disk before `OPEN`.
pub(super) fn record_tx_open_baseline(
    tx_checkpoints: &mut BTreeMap<PathBuf, TxCheckpoint>,
    engine: &mut ConnectorEngine,
    file_name: &str,
    org: HirFileOrganization,
    path: &Path,
    mode: OpenMode,
    existed_before: bool,
) {
    if mode == OpenMode::Input || !is_apply_commit_file_allowed(file_name) {
        return;
    }
    if resolve_effective_io_override(file_name, Some(path)).with_rollback == Some(false) {
        return;
    }
    let vfs_active = crate::wasm_host_abi::is_memory_vfs_mode_active();
    if let Some(existing) = tx_checkpoints.get_mut(path) {
        if mode == OpenMode::Output {
            existing.dirty = true;
            existing.dirty_file_name = Some(String::from(file_name));
            existing.dirty_mode = mode;
        } else if mode == OpenMode::Io
            && matches!(existing.baseline, TxBaselineKind::TruncateToByteLen(_))
        {
            existing.baseline = crate::rt_pal::rt_fs_read(path).ok().map_or(
                TxBaselineKind::AbsentBeforeOpen,
                TxBaselineKind::FullSnapshot,
            );
        }
        bind_active_engine_tx_journal(engine, &existing.baseline, path);
        return;
    }
    let baseline = if !existed_before {
        TxBaselineKind::AbsentBeforeOpen
    } else if org == HirFileOrganization::Indexed && mode != OpenMode::Output {
        TxBaselineKind::IsamWal {
            owner_lock: acquire_wal_owner_lock(path),
            mem_wal: vfs_active.then(|| InMemoryWalStorage::new(format!("{}.wal", path.display()))),
        }
    } else if org == HirFileOrganization::Relative && mode != OpenMode::Output && !vfs_active {
        TxBaselineKind::RelativeSlotDelta(RelativeSlotJournal::shared())
    } else if matches!(
        org,
        HirFileOrganization::Sequential | HirFileOrganization::LineSequential
    ) && mode == OpenMode::Extend
    {
        crate::rt_pal::rt_fs_file_len(path).map_or(
            TxBaselineKind::AbsentBeforeOpen,
            TxBaselineKind::TruncateToByteLen,
        )
    } else {
        crate::rt_pal::rt_fs_read(path).ok().map_or(
            TxBaselineKind::AbsentBeforeOpen,
            TxBaselineKind::FullSnapshot,
        )
    };
    bind_active_engine_tx_journal(engine, &baseline, path);
    tx_checkpoints.insert(
        path.to_path_buf(),
        TxCheckpoint {
            baseline,
            dirty: !existed_before && mode == OpenMode::Output,
            dirty_file_name: (!existed_before && mode == OpenMode::Output)
                .then(|| String::from(file_name)),
            dirty_mode: mode,
        },
    );
}

/// Attaches the active transactional journal (`WalJournal` or `RelativeSlotJournal`) to an opened `engine`.
///
/// # Arguments
///
/// * `engine` - Newly opened [`ConnectorEngine`].
/// * `baseline` - Active [`TxBaselineKind`] for `path`.
/// * `path` - Physical file path.
pub(super) fn bind_active_engine_tx_journal(
    engine: &mut ConnectorEngine,
    baseline: &TxBaselineKind,
    path: &Path,
) {
    match (engine, baseline) {
        (ConnectorEngine::Indexed(isam), TxBaselineKind::IsamWal { mem_wal, .. }) => {
            let port: Box<dyn WalStoragePort> = if let Some(mw) = mem_wal {
                Box::new(mw.clone())
            } else {
                Box::new(OsWalStorage::for_data_path(path))
            };
            let _ignored = isam
                .file
                .attach_wal_with_mode(port, WalAttachMode::ResumeLiveTransaction);
        }
        (ConnectorEngine::Relative(rel), TxBaselineKind::RelativeSlotDelta(journal)) => {
            rel.set_undo_journal(Some(Arc::clone(journal)));
        }
        (ConnectorEngine::Relative(rel), _) => {
            rel.set_undo_journal(None);
        }
        _ => {}
    }
}

/// Preserves pre-truncation bytes when `OPEN OUTPUT` overwrites an already-committed delta/WAL/len checkpoint.
///
/// # Arguments
///
/// * `tx_checkpoints` - Thread checkpoint map.
/// * `path` - Physical file path about to be truncated by `OPEN OUTPUT`.
pub(super) fn capture_pre_truncate_checkpoint(
    tx_checkpoints: &mut BTreeMap<PathBuf, TxCheckpoint>,
    path: &Path,
) {
    if let Some(cp) = tx_checkpoints.get_mut(path)
        && matches!(
            cp.baseline,
            TxBaselineKind::IsamWal { .. }
                | TxBaselineKind::RelativeSlotDelta(_)
                | TxBaselineKind::TruncateToByteLen(_)
        )
    {
        if let TxBaselineKind::IsamWal {
            owner_lock,
            mem_wal,
        } = std::mem::replace(&mut cp.baseline, TxBaselineKind::AbsentBeforeOpen)
        {
            if let Some(mw) = mem_wal {
                let _ignored = mw.clear();
            } else {
                let _ignored = OsWalStorage::for_data_path(path).clear();
            }
            if let Some(lf) = owner_lock {
                release_wal_owner_flock(lf);
            }
        }
        cp.baseline = crate::rt_pal::rt_fs_read(path).ok().map_or(
            TxBaselineKind::AbsentBeforeOpen,
            TxBaselineKind::FullSnapshot,
        );
    }
}

/// Marks `conn.active_path` dirty in `tx_checkpoints` following a successful mutating verb.
///
/// # Arguments
///
/// * `tx_checkpoints` - Thread checkpoint map.
/// * `conn` - Connector that executed `WRITE`, `REWRITE`, or `DELETE`.
pub(super) fn mark_tx_connector_dirty(
    tx_checkpoints: &mut BTreeMap<PathBuf, TxCheckpoint>,
    conn: &ManagedConnector,
) {
    if conn.tx_marked_dirty.get()
        || conn.pipe.is_some()
        || !conn.env_flags().with_rollback()
        || !is_apply_commit_file_allowed(&conn.spec.file_name)
    {
        return;
    }
    if let Some(path) = conn.active_path.as_deref()
        && let Some(cp) = tx_checkpoints.get_mut(path)
    {
        let mode = conn.active_mode.unwrap_or(OpenMode::Io);
        if !cp.dirty
            || cp.dirty_mode != mode
            || cp.dirty_file_name.as_deref() != Some(conn.spec.file_name.as_str())
        {
            cp.dirty = true;
            cp.dirty_file_name = Some(conn.spec.file_name.clone());
            cp.dirty_mode = mode;
        }
        conn.tx_marked_dirty.set(true);
    }
}
