//! Cohesive `indexed_ops_abi` submodule for `fileio_abi`.

use super::extfh_bridge::resolve_isam_key_id;

#[cfg(unix)]
use crate::fileio_abi::flock;

use super::fh_registers_abi::{build_full_isam_key, copy_record_into_fd, is_status_success};

#[cfg(not(target_family = "wasm"))]
use super::seq_rel_ops_abi::build_pipe_shell_command;

use super::seq_rel_ops_abi::{map_lock_mode, resolve_effective_io_override};

use super::{
    ConnectorEngine, ConnectorReadOutputs, ConnectorReadParams, HeldOsLocks, IsamOpenPolicy,
    IsamRuntimeAdapter, ManagedConnector, NEXT_PIPE_NONCE, PipeAttachment, RuntimeEnvLookup,
    WriteGateMode, active_path_or_empty, is_missing_local_command_with_probe,
};

#[cfg(unix)]
use super::{FLOCK_EX_NB, FLOCK_SH_NB, FLOCK_UN, ScopedIgnoreSigpipe};

#[cfg(windows)]
use super::win32_flock;

use crate::cob_lifecycle_abi::{HostStderrWriter, HostStdoutWriter};

use coblang_common::{
    CleanPagePoolCapacity, CoblangError, FileConnectorId, FileLockBatchHint, FileStatusCode,
    FileStatusKind,
};

use coblang_fileio::{
    CloseDisposition, FileLockRegistry, LockMode, OpenMode, ReadDirection, ReadLockPolicy,
    StandardDevice, env_flag_disabled,
};

use coblang_hir::{HirFileLockMode, HirFileSharingMode};

use coblang_isam::{
    CleanPageCacheCapacity, CloseDisposition as IsamCloseDisposition, IsamFile, IsamOpenMode,
    PageWritePolicy, SharedCacheCoherency,
};

#[cfg(not(target_family = "wasm"))]
use std::fs::{self, File, OpenOptions};

#[cfg(not(target_family = "wasm"))]
use std::io::BufReader;

use std::io::{self, Write as _};

#[cfg(unix)]
use std::os::fd::AsRawFd as _;

use std::path::{Path, PathBuf};

#[cfg(not(target_family = "wasm"))]
use std::process::{Child, Stdio};

use std::sync::atomic::Ordering as AtomicOrdering;

/// Wraps a spawned bidirectional pipe child process into a [`PipeAttachment::BidirectionalCommand`].
///
/// # Arguments
///
/// * `child` - Spawned child process whose stdout must be piped.
///
/// # Errors
///
/// Returns `Err(Option<PipeAttachment>), FileStatusCode)` when validation, decoding, or execution fails.
#[cfg(not(target_family = "wasm"))]
pub(super) fn finish_bidi_pipe_open(
    mut child: Child,
) -> Result<(PathBuf, Option<PipeAttachment>), FileStatusCode> {
    let Some(cout) = child.stdout.take() else {
        let _ignored = child.wait();
        return Err(FileStatusKind::PermanentError30.code());
    };
    let tmp = make_temp_pipe_path("bidi");
    fs::write(&tmp, b"").map_err(|_err| FileStatusKind::PermanentError30.code())?;
    Ok((
        tmp.clone(),
        Some(PipeAttachment::BidirectionalCommand {
            temp_path: tmp,
            child,
            reader: BufReader::new(cout),
            forwarded_bytes: 0,
        }),
    ))
}

/// Spawns a write-direction shell pipe child process and creates its staging temp file.
///
/// # Arguments
///
/// * `cmd` - Shell command string to execute via `sh -c`.
///
/// # Errors
///
/// Returns `Err(Option<PipeAttachment>), FileStatusCode)` when validation, decoding, or execution fails.
#[cfg(not(target_family = "wasm"))]
pub(super) fn spawn_output_pipe_attachment(
    cmd: &str,
) -> Result<(PathBuf, Option<PipeAttachment>), FileStatusCode> {
    if is_missing_local_command(cmd) {
        return Err(FileStatusKind::OpenPermissionDenied37.code());
    }
    let _ignored = io::stdout().flush();
    let child = build_pipe_shell_command(cmd)
        .stdin(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_err| FileStatusKind::OpenPermissionDenied37.code())?;
    let tmp = make_temp_pipe_path("out");
    fs::write(&tmp, b"").map_err(|_err| FileStatusKind::PermanentError30.code())?;
    Ok((
        tmp.clone(),
        Some(PipeAttachment::OutputCommand {
            temp_path: tmp,
            child,
            forwarded_bytes: 0,
        }),
    ))
}

/// Checks whether the leading program token in `cmd` specifies an explicit path that does not exist.
///
/// # Arguments
///
/// * `cmd` - Trimmed command string.
pub(super) fn is_missing_local_command(cmd: &str) -> bool {
    is_missing_local_command_with_probe(cmd, &crate::rt_pal::rt_fs_exists)
}

/// Generates a unique temporary file path for shell-pipe staging.
///
/// # Arguments
///
/// * `tag` - Direction tag (`"in"`, `"out"`, `"bidi"`, `"std"`, or `"concat"`).
pub(super) fn make_temp_pipe_path(tag: &str) -> PathBuf {
    let n = NEXT_PIPE_NONCE.fetch_add(1, AtomicOrdering::Relaxed);
    coblang_common::temp_dir_or_wasi_fallback().join(format!(
        "coblang-pipe-{tag}-{}-{n}.tmp",
        coblang_common::current_process_id_or_sandbox()
    ))
}

/// Acquires both primary and optional companion write-gate POSIX advisory `flock`s for `path`.
///
/// # Arguments
///
/// * `path` - Existing target filesystem path.
/// * `wants_exclusive` - `true` for `LOCK_EX` on `path` itself.
/// * `gate_mode` - Companion [`WriteGateMode`] for writer/read-only-sharing coordination.
///
/// # Errors
///
/// Returns `Err(FileStatusCode)` when validation, decoding, or execution fails.
pub(super) fn acquire_os_locks_for_path(
    path: &Path,
    wants_exclusive: bool,
    gate_mode: WriteGateMode,
) -> Result<HeldOsLocks, FileStatusCode> {
    #[cfg(target_family = "wasm")]
    {
        let lock_root = Path::new(".coblang_locks");
        let p_key = format!("p:{}", crate::wasm_host_abi::normalize_wasm_lock_key(path));
        let Some(p_tok) =
            crate::wasm_host_abi::acquire_wasm_fs_flock_in(lock_root, &p_key, wants_exclusive)
        else {
            return Err(FileStatusKind::FileSharingConflict61.code());
        };
        let wg_tok = match gate_mode {
            WriteGateMode::Bypass => None,
            WriteGateMode::Shared | WriteGateMode::Exclusive => {
                let g_excl = gate_mode == WriteGateMode::Exclusive;
                let g_key = format!("g:{}", crate::wasm_host_abi::normalize_wasm_lock_key(path));
                if let Some(gt) =
                    crate::wasm_host_abi::acquire_wasm_fs_flock_in(lock_root, &g_key, g_excl)
                {
                    Some(gt)
                } else {
                    crate::wasm_host_abi::release_wasm_fs_flock_in(lock_root, p_tok);
                    return Err(FileStatusKind::FileSharingConflict61.code());
                }
            }
        };
        Ok(HeldOsLocks {
            wasm_tokens: (p_tok, wg_tok),
        })
    }
    #[cfg(not(target_family = "wasm"))]
    {
        let primary = acquire_os_flock(path, wants_exclusive)?;
        let write_gate = match gate_mode {
            WriteGateMode::Bypass => None,
            WriteGateMode::Shared | WriteGateMode::Exclusive => {
                let gate_excl = gate_mode == WriteGateMode::Exclusive;
                match acquire_write_gate_flock_in(
                    &coblang_common::temp_dir_or_wasi_fallback(),
                    path,
                    gate_excl,
                ) {
                    Ok(gf) => Some(gf),
                    Err(conflict) => {
                        release_os_flock(primary);
                        return Err(conflict);
                    }
                }
            }
        };
        Ok(HeldOsLocks {
            primary,
            write_gate,
        })
    }
}

/// Acquires a non-blocking OS file lock on the companion write-gate file in `gate_dir` for `path`.
///
/// # Arguments
///
/// * `gate_dir` - Directory storing companion `.lck` files (`std::env::temp_dir()`).
/// * `path` - Target data file path (canonicalized before hashing).
/// * `exclusive` - `true` for exclusive lock, `false` for shared lock.
///
/// # Errors
///
/// Returns `Err(FileStatusCode)` when validation, decoding, or execution fails.
#[cfg(not(target_family = "wasm"))]
pub(super) fn acquire_write_gate_flock_in(
    gate_dir: &Path,
    path: &Path,
    exclusive: bool,
) -> Result<File, FileStatusCode> {
    let canon = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in canon.as_os_str().as_encoded_bytes() {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    let gate_path = gate_dir.join(format!("coblang-wgate-{hash:016x}.lck"));
    let Ok(gf) = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(&gate_path)
    else {
        return Err(FileStatusKind::OpenPermissionDenied37.code());
    };
    #[cfg(unix)]
    {
        let op = if exclusive { FLOCK_EX_NB } else { FLOCK_SH_NB };
        #[expect(
            unsafe_code,
            reason = "Audited POSIX flock call on owned companion write-gate File descriptor."
        )]
        // SAFETY: `gf.as_raw_fd()` is a valid open file descriptor owned by `gf`.
        let rc = unsafe { flock(gf.as_raw_fd(), op) };
        if rc != 0 {
            return Err(FileStatusKind::FileSharingConflict61.code());
        }
    }
    #[cfg(windows)]
    {
        if !win32_flock::try_lock_file(&gf, exclusive) {
            return Err(FileStatusKind::FileSharingConflict61.code());
        }
    }
    #[cfg(not(any(unix, windows)))]
    {
        _ = exclusive;
    }
    Ok(gf)
}

/// Releases both primary and optional write-gate advisory `flock` descriptors in `locks`.
///
/// # Arguments
///
/// * `locks` - Held lock descriptors to unlock and close.
pub(super) fn release_held_os_locks(locks: HeldOsLocks) {
    #[cfg(target_family = "wasm")]
    {
        let (primary_tok, gate_tok) = locks.wasm_tokens;
        _ = locks;
        let lock_root = Path::new(".coblang_locks");
        if let Some(gt) = gate_tok {
            crate::wasm_host_abi::release_wasm_fs_flock_in(lock_root, gt);
        }
        crate::wasm_host_abi::release_wasm_fs_flock_in(lock_root, primary_tok);
    }
    #[cfg(not(target_family = "wasm"))]
    {
        if let Some(wg) = locks.write_gate {
            release_os_flock(wg);
        }
        release_os_flock(locks.primary);
    }
}

/// Acquires a non-blocking OS file lock (`EX` or `SH`) on `path`, returning `"61"` on contention.
///
/// # Arguments
///
/// * `path` - Target filesystem path.
/// * `exclusive` - `true` for exclusive lock, `false` for shared lock.
///
/// # Errors
///
/// Returns `Err(FileStatusCode)` when validation, decoding, or execution fails.
#[cfg(not(target_family = "wasm"))]
pub(super) fn acquire_os_flock(path: &Path, exclusive: bool) -> Result<File, FileStatusCode> {
    let Ok(f) = OpenOptions::new().read(true).open(path) else {
        return Err(FileStatusKind::OpenPermissionDenied37.code());
    };
    #[cfg(unix)]
    {
        let op = if exclusive { FLOCK_EX_NB } else { FLOCK_SH_NB };
        #[expect(
            unsafe_code,
            reason = "Audited POSIX flock call on owned open File descriptor."
        )]
        // SAFETY: `f.as_raw_fd()` is a valid open file descriptor owned by `f`.
        let rc = unsafe { flock(f.as_raw_fd(), op) };
        if rc != 0 {
            return Err(FileStatusKind::FileSharingConflict61.code());
        }
    }
    #[cfg(windows)]
    {
        if !win32_flock::try_lock_file(&f, exclusive) {
            return Err(FileStatusKind::FileSharingConflict61.code());
        }
    }
    #[cfg(not(any(unix, windows)))]
    {
        _ = exclusive;
    }
    Ok(f)
}

/// Releases an OS file lock and closes `file`.
///
/// # Arguments
///
/// * `file` - Held lock [`File`].
#[cfg(not(target_family = "wasm"))]
pub(super) fn release_os_flock(file: File) {
    #[cfg(unix)]
    {
        #[expect(
            unsafe_code,
            reason = "Audited POSIX flock unlock call on owned open File descriptor."
        )]
        // SAFETY: `file.as_raw_fd()` is a valid open file descriptor.
        let _ignored = unsafe { flock(file.as_raw_fd(), FLOCK_UN) };
    }
    #[cfg(windows)]
    {
        win32_flock::unlock_file(&file);
    }
    #[cfg(any(unix, windows))]
    drop(file);
    #[cfg(not(any(unix, windows)))]
    drop(Box::new(file));
}

/// Computes `(CleanPageCacheCapacity, SharedCacheCoherency, PageWritePolicy)` from [`IsamOpenPolicy`].
///
/// # Arguments
///
/// * `pol` - Bundled [`IsamOpenPolicy`].
pub(super) fn resolve_isam_tuning_policies(
    pol: IsamOpenPolicy,
) -> (
    CleanPageCacheCapacity,
    SharedCacheCoherency,
    PageWritePolicy,
) {
    #[cfg(target_family = "wasm")]
    {
        let wasm_coalesce = pol.lock_mode == HirFileLockMode::Default
            && pol.sharing_mode.is_none()
            && !pol.exclusive;
        let pool_cap = if wasm_coalesce
            || matches!(
                pol.batch_hint,
                FileLockBatchHint::MassUpdate | FileLockBatchHint::BulkAddition
            ) {
            CleanPageCacheCapacity::from_pool_capacity(CleanPagePoolCapacity::DEFAULT_MASS_UPDATE)
        } else {
            CleanPageCacheCapacity::COMPACT
        };
        let is_shared = !wasm_coalesce
            && !pol.exclusive
            && pol.batch_hint == FileLockBatchHint::None
            && (pol.sharing_mode == Some(HirFileSharingMode::AllOther)
                || matches!(
                    pol.lock_mode,
                    HirFileLockMode::Automatic | HirFileLockMode::Manual
                ));
        let coherency = if is_shared {
            SharedCacheCoherency::CrossProcessGeneration
        } else {
            SharedCacheCoherency::LocalConnectorOnly
        };
        let write_policy = if pol.batch_hint == FileLockBatchHint::BulkAddition || wasm_coalesce {
            PageWritePolicy::CoalesceDirtyPages
        } else {
            PageWritePolicy::WriteThrough
        };
        (pool_cap, coherency, write_policy)
    }
    #[cfg(not(target_family = "wasm"))]
    {
        let pool_cap = if matches!(
            pol.batch_hint,
            FileLockBatchHint::MassUpdate | FileLockBatchHint::BulkAddition
        ) {
            CleanPageCacheCapacity::from_pool_capacity(CleanPagePoolCapacity::DEFAULT_MASS_UPDATE)
        } else {
            CleanPageCacheCapacity::COMPACT
        };
        let is_shared = !pol.exclusive
            && pol.batch_hint == FileLockBatchHint::None
            && (pol.sharing_mode == Some(HirFileSharingMode::AllOther)
                || matches!(
                    pol.lock_mode,
                    HirFileLockMode::Automatic | HirFileLockMode::Manual
                ));
        let coherency = if is_shared {
            SharedCacheCoherency::CrossProcessGeneration
        } else {
            SharedCacheCoherency::LocalConnectorOnly
        };
        let write_policy = if pol.batch_hint == FileLockBatchHint::BulkAddition {
            PageWritePolicy::CoalesceDirtyPages
        } else {
            PageWritePolicy::WriteThrough
        };
        (pool_cap, coherency, write_policy)
    }
}

/// Opens an [`IsamRuntimeAdapter`], configuring cache capacity, cross-process coherency, record locks, and `WalJournal`.
///
/// # Arguments
///
/// * `isam` - Mutable ISAM adapter.
/// * `path` - Resolved target path.
/// * `mode` - Requested [`OpenMode`].
/// * `locks` - Process-shared [`FileLockRegistry`].
/// * `lock_id` - Connector handle.
/// * `pol` - Bundled [`IsamOpenPolicy`].
pub(super) fn open_isam_adapter(
    isam: &mut IsamRuntimeAdapter,
    path: &Path,
    mode: OpenMode,
    locks: &FileLockRegistry,
    lock_id: FileConnectorId,
    pol: IsamOpenPolicy,
) -> FileStatusCode {
    let vfs_active = crate::wasm_host_abi::is_memory_vfs_mode_active();
    path.clone_into(&mut isam.bound_path);
    isam.file = if vfs_active {
        IsamFile::new_vfs(
            coblang_fileio::global_memory_vfs().clone(),
            &isam.bound_path,
            isam.schema.clone(),
            isam.access_mode,
            isam.optionality,
        )
    } else {
        IsamFile::new_disk(
            &isam.bound_path,
            isam.schema.clone(),
            isam.access_mode,
            isam.optionality,
        )
    };
    isam.file.set_duplicate_status_policy(isam.dup_policy);
    let (pool_cap, coherency, write_policy) = resolve_isam_tuning_policies(pol);
    isam.file.set_clean_page_cache_capacity(pool_cap);
    isam.file.set_shared_coherency(coherency);
    isam.file.set_write_policy(write_policy);
    let io_ovr = resolve_effective_io_override(&isam.file_name, Some(path));
    let strict_kc = io_ovr
        .keycheck
        .unwrap_or_else(|| !env_flag_disabled(&RuntimeEnvLookup, "COB_KEYCHECK"));
    isam.file.set_strict_keycheck(strict_kc);
    let mapped_lmode = map_lock_mode(pol.lock_mode, pol.sharing_mode);
    isam.file
        .bind_record_locks(locks.clone(), path, lock_id, mapped_lmode);
    let reg_mode = if pol.exclusive {
        LockMode::Exclusive
    } else {
        mapped_lmode
    };
    if let coblang_fileio::LockOutcome::Denied(kind) = locks.register_open(path, lock_id, reg_mode)
    {
        return kind.code();
    }

    let isam_mode = match mode {
        OpenMode::Input => IsamOpenMode::Input,
        OpenMode::Output => IsamOpenMode::Output,
        OpenMode::Io => IsamOpenMode::Io,
        OpenMode::Extend => IsamOpenMode::Extend,
    };
    match isam.file.open(isam_mode) {
        Ok(kind) => {
            let code = kind.code();
            if is_status_success(code) {
                isam.open_mode = Some(mode);
                isam.active_kor = 0;
            } else {
                locks.unregister_close(path, lock_id);
            }
            isam.last_status = code;
            code
        }
        Err(err) => {
            locks.unregister_close(path, lock_id);
            let kind = classify_isam_open_error(
                &err,
                crate::rt_pal::rt_fs_is_dir(path) || has_file_ancestor(path),
            );
            let code = kind.code();
            isam.last_status = code;
            code
        }
    }
}

/// Returns `true` if any parent/ancestor component of `path` is an existing regular file (`ENOTDIR`).
///
/// # Arguments
///
/// * `path` - Target ISAM file path.
#[must_use]
pub fn has_file_ancestor(path: &Path) -> bool {
    path.ancestors().skip(1).any(crate::rt_pal::rt_fs_is_file)
}

/// Maps an ISAM connector open failure into its COBOL `FILE STATUS` category.
///
/// # Arguments
///
/// * `err` - Underlying open error.
/// * `is_dir` - Whether the target path is an existing directory (`"30"` on both Unix and Windows).
#[must_use]
pub(super) fn classify_isam_open_error(err: &CoblangError, is_dir: bool) -> FileStatusKind {
    if is_dir {
        return FileStatusKind::PermanentError30;
    }
    match err {
        CoblangError::Io(io_err) if io_err.kind() == io::ErrorKind::NotFound => {
            FileStatusKind::FileNotFound35
        }
        CoblangError::Io(io_err) if io_err.kind() == io::ErrorKind::PermissionDenied => {
            FileStatusKind::OpenPermissionDenied37
        }
        _ => FileStatusKind::PermanentError30,
    }
}

/// Closes `conn`, flushing output pipes and releasing OS and intra-process locks.
///
/// # Arguments
///
/// * `conn` - Target connector.
/// * `disp` - Requested [`CloseDisposition`].
/// * `locks` - Shared [`FileLockRegistry`].
pub(super) fn close_managed_connector(
    conn: &mut ManagedConnector,
    disp: CloseDisposition,
    locks: &FileLockRegistry,
) -> FileStatusCode {
    if conn.active_mode.is_none() {
        return FileStatusKind::NotOpenOnClose42.code();
    }
    let code = match &mut conn.engine {
        ConnectorEngine::Sequential(seq) => seq.close(disp),
        ConnectorEngine::LineSequential(ls) => ls.close(disp),
        ConnectorEngine::Relative(rel) => rel.close(disp),
        ConnectorEngine::Indexed(isam) => {
            if disp == CloseDisposition::ReelUnit {
                return FileStatusKind::SuccessNonReel07.code();
            }
            let isam_disp = if disp == CloseDisposition::WithLock {
                isam.closed_with_lock = true;
                IsamCloseDisposition::WithLock
            } else {
                IsamCloseDisposition::Normal
            };
            let kind = isam.file.close(isam_disp);
            isam.open_mode = None;
            let p = active_path_or_empty(conn.active_path.as_deref());
            locks.unregister_close(p, conn.lock_id);
            if disp == CloseDisposition::NoRewind {
                FileStatusKind::SuccessNonReel07.code()
            } else {
                kind.code()
            }
        }
    };
    if disp != CloseDisposition::ReelUnit {
        if disp == CloseDisposition::WithLock {
            conn.closed_with_lock = true;
        }
        conn.active_mode = None;
        conn.active_path = None;
        if let Some(hl) = conn.os_locks.take() {
            release_held_os_locks(hl);
        }
        if let Some(pipe) = conn.pipe.take() {
            finish_pipe_attachment(pipe);
        }
    }
    code
}

/// Closes only the underlying engine when rolling back a conflicting `OPEN`.
///
/// # Arguments
///
/// * `engine` - Engine to close.
/// * `disp` - Close disposition.
pub(super) fn close_engine_only(
    engine: &mut ConnectorEngine,
    disp: CloseDisposition,
) -> FileStatusCode {
    match engine {
        ConnectorEngine::Sequential(s) => s.close(disp),
        ConnectorEngine::LineSequential(ls) => ls.close(disp),
        ConnectorEngine::Relative(r) => r.close(disp),
        ConnectorEngine::Indexed(i) => i.file.close(IsamCloseDisposition::Normal).code(),
    }
}

#[cfg(unix)]
impl ScopedIgnoreSigpipe {
    /// Installs `SIG_IGN` for `SIGPIPE` and returns a guard that restores the prior disposition.
    #[expect(
        unsafe_code,
        reason = "Audited POSIX `signal(SIGPIPE, SIG_IGN)` guard around pipe-child stdin writes."
    )]
    pub(super) fn enter() -> Self {
        unsafe extern "C" {
            /// Installs a POSIX signal disposition for `sig`, returning the previous handler word.
            ///
            /// # Arguments
            ///
            /// * `sig` - POSIX signal number.
            /// * `handler` - Handler address or `SIG_DFL` (`0`) / `SIG_IGN` (`1`).
            pub(super) fn signal(sig: core::ffi::c_int, handler: usize) -> usize;
        }
        // SAFETY: `13` is POSIX `SIGPIPE` and `1` is `SIG_IGN`; prior disposition is saved for `Drop`.
        let prev_handler = unsafe { signal(13, 1) };
        Self { prev_handler }
    }
}

#[cfg(unix)]
impl Drop for ScopedIgnoreSigpipe {
    /// Restores the saved `SIGPIPE` disposition captured in [`Self::enter`].
    #[expect(
        unsafe_code,
        reason = "Audited restoration of the prior POSIX `SIGPIPE` disposition."
    )]
    fn drop(&mut self) {
        unsafe extern "C" {
            /// Installs a POSIX signal disposition for `sig`, returning the previous handler word.
            ///
            /// # Arguments
            ///
            /// * `sig` - POSIX signal number.
            /// * `handler` - Saved signal handler word.
            fn signal(sig: core::ffi::c_int, handler: usize) -> usize;
        }
        // SAFETY: `self.prev_handler` was returned by `signal(13, 1)` in `enter()`.
        unsafe {
            let _ignored = signal(13, self.prev_handler);
        }
    }
}

/// Streams any newly written bytes in `pipe`'s staging file to the live subprocess or standard stream.
///
/// # Arguments
///
/// * `pipe` - Active [`PipeAttachment`].
pub(super) fn sync_pipe_attachment(pipe: &mut PipeAttachment) {
    match pipe {
        PipeAttachment::InputTemp {
            temp_path,
            concat_parts,
        } => {
            if !concat_parts.is_empty()
                && let Ok(bytes) = crate::rt_pal::rt_fs_read(temp_path)
            {
                let mut cursor = 0_usize;
                let last_idx = concat_parts.len().saturating_sub(1);
                for (idx, (comp_path, comp_len)) in concat_parts.iter().enumerate() {
                    let slice = if idx == last_idx {
                        bytes.get(cursor..).unwrap_or(&[])
                    } else {
                        let end = cursor.saturating_add(*comp_len).min(bytes.len());
                        bytes.get(cursor..end).unwrap_or(&[])
                    };
                    let _ignored = crate::rt_pal::rt_fs_write(comp_path, slice);
                    cursor = cursor.saturating_add(*comp_len);
                }
            }
        }
        PipeAttachment::StandardStream {
            device: StandardDevice::KeyboardStdin,
            ..
        } => {}
        #[cfg(not(target_family = "wasm"))]
        PipeAttachment::OutputCommand {
            temp_path,
            child,
            forwarded_bytes,
        }
        | PipeAttachment::BidirectionalCommand {
            temp_path,
            child,
            forwarded_bytes,
            ..
        } => {
            let bytes = crate::rt_pal::rt_fs_read(temp_path).unwrap_or_default();
            let delta: Vec<u8> = bytes.iter().skip(*forwarded_bytes).copied().collect();
            if !delta.is_empty() {
                if let Some(sin) = child.stdin.as_mut() {
                    #[cfg(unix)]
                    let _sigpipe_guard = ScopedIgnoreSigpipe::enter();
                    let _ignored = sin.write_all(&delta);
                    let _ignored = sin.flush();
                }
                *forwarded_bytes = bytes.len();
            }
        }
        PipeAttachment::StandardStream {
            temp_path,
            device,
            forwarded_bytes,
        } => {
            let bytes = crate::rt_pal::rt_fs_read(temp_path).unwrap_or_default();
            let delta: Vec<u8> = bytes.iter().skip(*forwarded_bytes).copied().collect();
            if !delta.is_empty() {
                if *device == StandardDevice::DisplayStdout {
                    let _ignored = HostStdoutWriter.write_all(&delta);
                    let _ignored = HostStdoutWriter.flush();
                } else {
                    let _ignored = HostStderrWriter.write_all(&delta);
                    let _ignored = HostStderrWriter.flush();
                }
                *forwarded_bytes = bytes.len();
            }
        }
        #[cfg(target_family = "wasm")]
        PipeAttachment::WasmHostRpcPipe { .. } => {}
    }
}

/// Flushes an output shell pipe (`> cmd`) or standard stream and removes temporary staging files.
///
/// # Arguments
///
/// * `pipe` - Completed [`PipeAttachment`].
pub(super) fn finish_pipe_attachment(mut pipe: PipeAttachment) {
    sync_pipe_attachment(&mut pipe);
    match pipe {
        PipeAttachment::InputTemp { temp_path, .. }
        | PipeAttachment::StandardStream { temp_path, .. } => {
            let _ignored = crate::rt_pal::rt_fs_remove_file(&temp_path);
        }
        #[cfg(not(target_family = "wasm"))]
        PipeAttachment::OutputCommand {
            temp_path,
            mut child,
            ..
        }
        | PipeAttachment::BidirectionalCommand {
            temp_path,
            mut child,
            ..
        } => {
            child.stdin = None;
            let _ignored = child.wait();
            let _ignored = crate::rt_pal::rt_fs_remove_file(&temp_path);
        }
        #[cfg(target_family = "wasm")]
        PipeAttachment::WasmHostRpcPipe {
            temp_path,
            command,
            is_bidi,
            ..
        } => {
            if !is_bidi {
                let bytes = crate::rt_pal::rt_fs_read(&temp_path).unwrap_or_default();
                let _ignored =
                    crate::wasm_host_abi::try_wasm_host_rpc_exec(&command, Some(&bytes), false);
            }
            let _ignored = crate::rt_pal::rt_fs_remove_file(&temp_path);
        }
    }
}

/// Executes `READ` against `conn`, populating `rec_buf` and staging `outs.rec_len` / `outs.rel_key`.
///
/// # Arguments
///
/// * `conn` - Target connector.
/// * `rec_buf` - Destination `FD` record buffer.
/// * `params` - [`ConnectorReadParams`] specifying read mode, key index, explicit key, and `RELATIVE KEY`.
/// * `lock_pol` - Record lock policy.
/// * `outs` - [`ConnectorReadOutputs`] receiving actual record byte length and updated `RELATIVE KEY`.
pub(super) fn execute_read_on_connector(
    conn: &mut ManagedConnector,
    rec_buf: &mut [u8],
    params: ConnectorReadParams<'_>,
    lock_pol: ReadLockPolicy,
    outs: &mut ConnectorReadOutputs<'_>,
) -> FileStatusCode {
    let pad = conn.spec.padding_byte;
    if let Some(pipe_code) =
        try_read_special_pipe(conn, rec_buf, pad, params.read_kind, outs.rec_len)
    {
        return pipe_code;
    }
    match &mut conn.engine {
        ConnectorEngine::Sequential(seq) => {
            if params.read_kind != 0 {
                return FileStatusKind::ReadWrongOpenMode47.code();
            }
            let res = seq.read_next();
            if let Some(bytes) = &res.record {
                copy_record_into_fd(rec_buf, bytes, pad);
                *outs.rec_len = i64::try_from(res.actual_len.unwrap_or(bytes.len())).unwrap_or(0);
            }
            res.status
        }
        ConnectorEngine::LineSequential(ls) => {
            if params.read_kind != 0 {
                return FileStatusKind::ReadWrongOpenMode47.code();
            }
            let res = ls.read_next_into(rec_buf);
            if let Some(len) = res.actual_len {
                *outs.rec_len = i64::try_from(len).unwrap_or(0);
            }
            res.status
        }
        ConnectorEngine::Relative(rel) => {
            let res = if params.read_kind == 2 {
                let raw_slot = u64::try_from(params.rel_key_in).unwrap_or(0);
                rel.read_random(raw_slot, lock_pol)
            } else {
                let dir = if params.read_kind == 1 {
                    ReadDirection::Previous
                } else {
                    ReadDirection::Next
                };
                rel.read_sequential(dir, lock_pol)
            };
            if let Some(bytes) = &res.record {
                copy_record_into_fd(rec_buf, bytes, pad);
                *outs.rec_len = i64::try_from(res.actual_len.unwrap_or(bytes.len())).unwrap_or(0);
            }
            if params.read_kind != 2
                && let Some(sk) = res.slot_key
            {
                *outs.rel_key = i64::try_from(sk.get()).unwrap_or(-1);
            }
            res.status
        }
        ConnectorEngine::Indexed(isam) => {
            execute_isam_read(isam, rec_buf, pad, params, lock_pol, outs.rec_len)
        }
    }
}

/// Reads one line directly from `BidirectionalCommand` or `KeyboardStdin` when attached.
///
/// # Arguments
///
/// * `conn` - Target connector.
/// * `rec_buf` - Destination `FD` record buffer.
/// * `pad` - Trailing pad byte.
/// * `read_kind` - `0 = Next`.
/// * `out_len` - Output actual record length.
pub(super) fn try_read_special_pipe(
    conn: &mut ManagedConnector,
    rec_buf: &mut [u8],
    pad: u8,
    read_kind: i32,
    out_len: &mut i64,
) -> Option<FileStatusCode> {
    match &mut conn.pipe {
        #[cfg(not(target_family = "wasm"))]
        Some(PipeAttachment::BidirectionalCommand { child, reader, .. }) => {
            child.stdin = None;
            Some(read_pipe_line_into_fd(
                reader, rec_buf, pad, read_kind, out_len,
            ))
        }
        #[cfg(target_family = "wasm")]
        Some(PipeAttachment::WasmHostRpcPipe {
            command,
            is_bidi: true,
            stdin_buf,
            stdout_reader,
            ..
        }) => {
            if stdout_reader.is_none() {
                let out_bytes =
                    crate::wasm_host_abi::try_wasm_host_rpc_exec(command, Some(stdin_buf), true)
                        .map_or_else(Vec::new, |(_, b)| b);
                *stdout_reader = Some(io::Cursor::new(out_bytes));
            }
            stdout_reader
                .as_mut()
                .map(|cur| read_pipe_line_into_fd(cur, rec_buf, pad, read_kind, out_len))
        }
        Some(PipeAttachment::StandardStream {
            device: StandardDevice::KeyboardStdin,
            ..
        }) => {
            #[cfg(all(target_family = "wasm", target_os = "unknown"))]
            {
                let mut cur = io::Cursor::new(crate::rt_pal::read_rt_stdin_line());
                Some(read_pipe_line_into_fd(
                    &mut cur, rec_buf, pad, read_kind, out_len,
                ))
            }
            #[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
            {
                let stdin = io::stdin();
                let mut guard = stdin.lock();
                Some(read_pipe_line_into_fd(
                    &mut guard, rec_buf, pad, read_kind, out_len,
                ))
            }
        }
        _ => None,
    }
}

/// Reads a single `\n`-delimited line from `reader` into `rec_buf` for pipe or `STDIN` connectors.
///
/// # Arguments
///
/// * `reader` - Buffered line source.
/// * `rec_buf` - Destination `FD` record buffer.
/// * `pad` - Trailing pad byte.
/// * `read_kind` - `0 = Next`.
/// * `out_len` - Output actual record length.
pub(super) fn read_pipe_line_into_fd(
    reader: &mut dyn io::BufRead,
    rec_buf: &mut [u8],
    pad: u8,
    read_kind: i32,
    out_len: &mut i64,
) -> FileStatusCode {
    if read_kind != 0 {
        return FileStatusKind::ReadWrongOpenMode47.code();
    }
    let mut raw = Vec::new();
    let Ok(n) = reader.read_until(b'\n', &mut raw) else {
        return FileStatusKind::PermanentError30.code();
    };
    if n == 0 {
        return FileStatusKind::AtEnd10.code();
    }
    let payload = strip_line_ending(&raw);
    copy_record_into_fd(rec_buf, payload, pad);
    *out_len = i64::try_from(payload.len().min(rec_buf.len())).unwrap_or(0);
    FileStatusKind::Success00.code()
}

/// Strips a trailing `\r\n` or `\n` from `raw`.
///
/// # Arguments
///
/// * `raw` - Raw line bytes.
pub(super) fn strip_line_ending(raw: &[u8]) -> &[u8] {
    let s = raw.strip_suffix(b"\n").unwrap_or(raw);
    s.strip_suffix(b"\r").unwrap_or(s)
}

/// Executes sequential or keyed `READ` on an [`IsamRuntimeAdapter`] honoring `lock_pol`.
///
/// # Arguments
///
/// * `isam` - Mutable ISAM adapter.
/// * `rec_buf` - Destination `FD` record buffer.
/// * `pad` - Trailing pad byte.
/// * `params` - [`ConnectorReadParams`] specifying read mode, key index, and optional explicit `KEY IS` slice.
/// * `lock_pol` - Per-statement [`ReadLockPolicy`].
/// * `out_len` - Output actual record length.
pub(super) fn execute_isam_read(
    isam: &mut IsamRuntimeAdapter,
    rec_buf: &mut [u8],
    pad: u8,
    params: ConnectorReadParams<'_>,
    lock_pol: ReadLockPolicy,
    out_len: &mut i64,
) -> FileStatusCode {
    if params.read_kind == 2 {
        let key_handle = resolve_isam_key_id(params.key_idx);
        let Ok(kspec) = isam.schema.key_spec(key_handle) else {
            return FileStatusKind::RecordNotFound23.code();
        };
        let full_len = kspec.total_byte_len();
        let raw_key = build_full_isam_key(kspec, rec_buf, params.explicit_key, full_len);
        match isam
            .file
            .read_by_key_with_lock(key_handle, &raw_key, lock_pol)
        {
            Ok((kind, rec_opt)) => {
                if kind.code().is_success() {
                    isam.active_kor = params.key_idx;
                }
                if let Some(bytes) = &rec_opt {
                    copy_record_into_fd(rec_buf, bytes, pad);
                    *out_len = i64::try_from(bytes.len()).unwrap_or(0);
                }
                kind.code()
            }
            Err(_) => FileStatusKind::PermanentError30.code(),
        }
    } else {
        let step = if params.read_kind == 1 {
            isam.file.read_previous_with_lock(lock_pol)
        } else {
            isam.file.read_next_with_lock(lock_pol)
        };
        match step {
            Ok((kind, Some(bytes))) => {
                copy_record_into_fd(rec_buf, &bytes, pad);
                *out_len = i64::try_from(bytes.len()).unwrap_or(0);
                kind.code()
            }
            Ok((kind, None)) => kind.code(),
            Err(_) => FileStatusKind::PermanentError30.code(),
        }
    }
}
