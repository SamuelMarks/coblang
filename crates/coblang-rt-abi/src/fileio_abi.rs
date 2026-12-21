//! Audited clean-room C-ABI entrypoints for Milestones M14 (`SEQUENTIAL`, `LINE SEQUENTIAL`, `RELATIVE`)
//! and M15 (`INDEXED` ISAM), including `LINAGE`, `DELETE FILE`, OS `flock` sharing, shell pipes,
//! `SUPPRESS WHEN`, `FILE STATUS`, and post-I/O `DECLARATIVES` dispatch.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
#[cfg(not(target_family = "wasm"))]
use std::fs::{self, File, OpenOptions};
#[cfg(not(target_family = "wasm"))]
use std::io::BufReader;
use std::io::{self, Write as _};
#[cfg(unix)]
use std::os::fd::AsRawFd as _;
use std::path::{Path, PathBuf};
#[cfg(not(target_family = "wasm"))]
use std::process::{Child, ChildStdout, Command, Stdio};
use std::rc::Rc;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering as AtomicOrdering};
use std::sync::{Arc, Mutex, OnceLock, RwLock};

use crate::cob_lifecycle_abi::{HostStderrWriter, HostStdoutWriter};
use coblang_common::{
    CleanPagePoolCapacity, CoblangError, DigitCount, FileConnectorId, FileLockBatchHint,
    FileStatusCode, FileStatusKind, RecordLockSlotOffset, Result,
};
use coblang_fileio::{
    AccessMode, AdvancingPhase, AdvancingSpec, AssignResolutionConfig, AssignResolutionOrigin,
    AssignSource, CloseDisposition, DeclarativePresence, DecodedFcd, DeleteFileMissingPolicy,
    EnvLookup, ExtfhOp, FileLockRegistry, FileOptionality, FileOrganization, InlineClausePresence,
    IoFileFormatOverride, IoTraceEvent, IoTraceKeyInfo, KdbComponent, KdbKeyEntry, LinageParams,
    LineSequentialConfig, LineSequentialEnvOptions, LineSequentialFileEngine,
    LineSequentialIoPolicy, LineSplitPolicy, LiteralEnvPolicy, LockMode, LockSharingMode,
    MAX_VFILE_HEAPS, OpenMode, OsRecordLockPort, PageOverflowOutcome, PipeDirection,
    PostIoDispatch, ReadDirection, ReadLockPolicy, RecordByteLen, RecordLayout, RecordLockAttempt,
    RecordLockKind, RelativeFileConfig, RelativeFileEngine, RelativeSlotJournal,
    ResolvedAssignTarget, SequentialAdvancingMode, SequentialFileConfig, SequentialFileEngine,
    StandardDevice, StartRelation, StatusClausePresence, VFILE_HEAP_OUT_OF_BOUNDS,
    VaryingHeaderFormat, VerbHandlerConfig, VirtualFileRegistry, encode_kdb_block,
    env_flag_disabled, env_flag_enabled, format_io_trace_entry, make_status_code,
    parse_io_file_override, parse_io_file_override_str, parse_kdb_block, resolve_assign_target,
    resolve_cob_file_path_with_probe, resolve_post_io_action, split_concatenated_paths,
    write_status_bytes,
};
use coblang_hir::{
    HirAltKeySuppression, HirDuplicateKeyPolicy, HirFileAccessMode, HirFileLockMode,
    HirFileOptionality, HirFileOrganization, HirFileSharingMode, HirKeySegment,
    HirPrintAdvancingMode, HirRecordFormat,
};
use coblang_isam::{
    CleanPageCacheCapacity, CloseDisposition as IsamCloseDisposition, CollatingId,
    CollatingSequence, DiskAccessPerm, DiskPageIo, DuplicateKeyPolicy, DuplicateStatusPolicy,
    FileOptionality as IsamFileOptionality, InMemoryWalStorage, IsamAccessMode, IsamFile,
    IsamOpenMode, IsamSchema, KeyIndexId, KeyNumericOrdering, KeySegmentSpec, KeySpec,
    KeySuppression, OsWalStorage, PageIo, PageWritePolicy, Pager, RecordBounds,
    SharedCacheCoherency, StartRelation as IsamStartRelation, VfsPageIo, WalAttachMode, WalJournal,
    WalStoragePort,
};
use coblang_rt_core::{
    fileio_wire::{
        DECL_MASK_EXTEND, DECL_MASK_FILE, DECL_MASK_INPUT, DECL_MASK_IO, DECL_MASK_OUTPUT,
        DynamicAssignStorageKind, FileConnectorWireExt, FileConnectorWireSpec, FileDialectProfile,
        POST_IO_CONTINUE, POST_IO_FATAL_ABORT, POST_IO_FIRE_AT_END, POST_IO_FIRE_AT_EOP,
        POST_IO_FIRE_INVALID_KEY, POST_IO_FIRE_NOT_AT_END, POST_IO_FIRE_NOT_AT_EOP,
        POST_IO_FIRE_NOT_INVALID_KEY, POST_IO_INVOKE_DECL_EXTEND, POST_IO_INVOKE_DECL_FILE,
        POST_IO_INVOKE_DECL_INPUT, POST_IO_INVOKE_DECL_IO, POST_IO_INVOKE_DECL_OUTPUT,
        WireAssignKind, WireConnectorIdentity, WireKeyCollationOverride,
        decode_file_connector_spec, decode_file_connector_spec_with_key_col,
        decode_wire_lock_batch_hint,
    },
    with_global_runtime,
};

use crate::field_abi::read_raw_slice;

/// Bit `0` of `inline_flags`: statement has an inline `ON` (`AT END` / `INVALID KEY` / `AT EOP` / `ON EXCEPTION`) body.
pub const INLINE_FLAG_HAS_ON: i32 = 1 << 0;
/// Bit `1` of `inline_flags`: statement has an inline `NOT ON` body.
pub const INLINE_FLAG_HAS_NOT_ON: i32 = 1 << 1;

/// Monotonic nonce for temporary pipe staging files and synthetic connector handles.
static NEXT_PIPE_NONCE: AtomicU64 = AtomicU64::new(1);

/// Monotonic epoch bumped whenever runtime environment variables (`COB_SYNC`, `COB_TRACE_IO`, `IO_*`) change.
static FILEIO_ENV_EPOCH: AtomicU64 = AtomicU64::new(1);

/// Increments [`FILEIO_ENV_EPOCH`] to invalidate per-connector cached `COB_SYNC` / `COB_TRACE_IO` / `IO_*` flags.
pub(crate) fn bump_fileio_env_epoch() {
    let _ignored = FILEIO_ENV_EPOCH.fetch_add(1, AtomicOrdering::Relaxed);
}

/// Zero-allocation (for `UnitOwned`) map key identifying a registered COBOL file connector.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum ConnectorRegistryKey {
    /// Unit-scoped connector `(owner_unit, owner_fc)` (`Copy`-cheap, zero heap allocation).
    UnitOwned {
        /// Defining compilation unit index.
        owner_unit: u32,
        /// Defining connector index within `owner_unit`.
        owner_fc: u32,
    },
    /// Run-unit-wide `FD ... IS EXTERNAL` connector or synthetic diagnostic key.
    Named(Rc<str>),
}

impl ConnectorRegistryKey {
    /// Formats `self` into its diagnostic string representation (`"U:<u>:<f>"` or `"<name>"`).
    #[must_use]
    fn to_diag_string(&self) -> String {
        match self {
            Self::UnitOwned {
                owner_unit,
                owner_fc,
            } => format!("U:{owner_unit}:{owner_fc}"),
            Self::Named(s) => String::from(s.as_ref()),
        }
    }
}

/// Epoch-stamped per-connector cache of `COB_TRACE_IO`, `COB_SYNC`, and `IO_<name>` rollback flags.
#[derive(Debug, Clone, Copy, Default)]
struct CachedConnectorEnv {
    /// [`FILEIO_ENV_EPOCH`] value when this cache entry was computed (`0` = stale).
    epoch: u64,
    /// Bitmask of cached flags (`bit 0 = trace_io`, `bit 1 = sync_on_write`, `bit 2 = with_rollback`).
    flags_bits: u8,
}

impl CachedConnectorEnv {
    /// Bit `0`: `COB_TRACE_IO` / `IO_<name>=trace`.
    const TRACE_IO_BIT: u8 = 1 << 0;
    /// Bit `1`: `COB_SYNC`.
    const SYNC_ON_WRITE_BIT: u8 = 1 << 1;
    /// Bit `2`: `IO_<name>` `with_rollback != Some(false)`.
    const WITH_ROLLBACK_BIT: u8 = 1 << 2;

    /// Returns `true` when `COB_TRACE_IO` / `IO_<name>=trace` is active.
    #[must_use]
    const fn trace_io(self) -> bool {
        (self.flags_bits & Self::TRACE_IO_BIT) != 0
    }

    /// Returns `true` when `COB_SYNC` write synchronization is active.
    #[must_use]
    const fn sync_on_write(self) -> bool {
        (self.flags_bits & Self::SYNC_ON_WRITE_BIT) != 0
    }

    /// Returns `true` when `IO_<name>` rollback snapshotting is active.
    #[must_use]
    const fn with_rollback(self) -> bool {
        (self.flags_bits & Self::WITH_ROLLBACK_BIT) != 0
    }
}

/// Custom `-fcallfh=<handler>` C-ABI callback signature `(opcode_ptr, fcd_ptr) -> rc`.
pub type CallfhCallbackFn = unsafe extern "C" fn(*const u8, *mut u8) -> i32;

/// Process-wide `-fcallfh` callback slot preserving full function-pointer provenance without integer transmutation.
static REGISTERED_CALLFH: RwLock<Option<CallfhCallbackFn>> = RwLock::new(None);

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
fn active_callfh_handler() -> Option<CallfhCallbackFn> {
    *REGISTERED_CALLFH
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[cfg(unix)]
#[expect(
    unsafe_code,
    reason = "Audited POSIX flock binding from system libc for cross-process file sharing (status 61)."
)]
unsafe extern "C" {
    /// Applies or removes an advisory lock on open file descriptor `fd`.
    ///
    /// # Arguments
    ///
    /// * `fd` - Open POSIX file descriptor.
    /// * `operation` - `LOCK_SH`, `LOCK_EX`, `LOCK_UN`, optionally OR'd with `LOCK_NB`.
    fn flock(fd: core::ffi::c_int, operation: core::ffi::c_int) -> core::ffi::c_int;
}

/// POSIX `flock` shared lock constant (`1`).
#[cfg(unix)]
const FLOCK_SH_NB: core::ffi::c_int = 1 | 4;
/// POSIX `flock` exclusive lock constant (`2 | 4`).
#[cfg(unix)]
const FLOCK_EX_NB: core::ffi::c_int = 2 | 4;
/// POSIX `flock` unlock constant (`8`).
#[cfg(unix)]
const FLOCK_UN: core::ffi::c_int = 8;

#[cfg(windows)]
/// Audited Win32 `LockFileEx` / `UnlockFileEx` bindings on a high non-data sentinel offset (`0x7FFF_0000_0000_0000`).
mod win32_flock {
    use core::ffi::c_void;
    use std::fs::File;
    use std::os::windows::io::AsRawHandle as _;

    /// `LOCKFILE_FAIL_IMMEDIATELY` (`0x0000_0001`).
    const LOCKFILE_FAIL_IMMEDIATELY: u32 = 0x0000_0001;
    /// `LOCKFILE_EXCLUSIVE_LOCK` (`0x0000_0002`).
    const LOCKFILE_EXCLUSIVE_LOCK: u32 = 0x0000_0002;
    /// High sentinel offset upper 32 bits (`0x7FFF_0000`, `~128 PiB`) avoiding data-region collisions.
    const SENTINEL_OFFSET_HIGH: u32 = 0x7FFF_0000;

    /// Minimal `OVERLAPPED` layout (`32` bytes on 64-bit Windows).
    #[repr(C)]
    struct Win32Overlapped {
        /// Internal OS status word.
        internal: usize,
        /// Internal OS byte-count word.
        internal_high: usize,
        /// Lower 32 bits of lock byte offset.
        offset: u32,
        /// Upper 32 bits of lock byte offset.
        offset_high: u32,
        /// Event handle (`null`).
        h_event: *mut c_void,
    }

    #[expect(
        unsafe_code,
        reason = "Audited `kernel32!LockFileEx` and `UnlockFileEx` declarations for cross-handle file locking."
    )]
    #[link(name = "kernel32")]
    unsafe extern "system" {
        /// Acquires a shared or exclusive byte-range lock on `hFile`.
        ///
        /// # Arguments
        ///
        /// * `hFile` - Open Win32 file handle.
        /// * `dwFlags` - `LOCKFILE_*` flags.
        /// * `dwReserved` - Reserved (`0`).
        /// * `nNumberOfBytesToLockLow` - Lower 32 bits of byte length.
        /// * `nNumberOfBytesToLockHigh` - Upper 32 bits of byte length.
        /// * `lpOverlapped` - `OVERLAPPED` structure specifying starting offset.
        fn LockFileEx(
            hFile: *mut c_void,
            dwFlags: u32,
            dwReserved: u32,
            nNumberOfBytesToLockLow: u32,
            nNumberOfBytesToLockHigh: u32,
            lpOverlapped: *mut Win32Overlapped,
        ) -> i32;
        /// Releases a byte-range lock previously acquired on `hFile`.
        ///
        /// # Arguments
        ///
        /// * `hFile` - Open Win32 file handle.
        /// * `dwReserved` - Reserved (`0`).
        /// * `nNumberOfBytesToUnlockLow` - Lower 32 bits of byte length.
        /// * `nNumberOfBytesToUnlockHigh` - Upper 32 bits of byte length.
        /// * `lpOverlapped` - `OVERLAPPED` structure specifying starting offset.
        fn UnlockFileEx(
            hFile: *mut c_void,
            dwReserved: u32,
            nNumberOfBytesToUnlockLow: u32,
            nNumberOfBytesToUnlockHigh: u32,
            lpOverlapped: *mut Win32Overlapped,
        ) -> i32;
    }

    /// Acquires a non-blocking Win32 sentinel-offset lock on `file` (`true` on success).
    ///
    /// # Arguments
    ///
    /// * `file` - Open [`File`] handle.
    /// * `exclusive` - `true` for exclusive lock, `false` for shared lock.
    pub(super) fn try_lock_file(file: &File, exclusive: bool) -> bool {
        let flags = if exclusive {
            LOCKFILE_FAIL_IMMEDIATELY | LOCKFILE_EXCLUSIVE_LOCK
        } else {
            LOCKFILE_FAIL_IMMEDIATELY
        };
        let mut ov = Win32Overlapped {
            internal: 0,
            internal_high: 0,
            offset: 0,
            offset_high: SENTINEL_OFFSET_HIGH,
            h_event: core::ptr::null_mut(),
        };
        #[expect(
            unsafe_code,
            reason = "Audited `LockFileEx` call on valid `file.as_raw_handle()` and stack `OVERLAPPED`."
        )]
        // SAFETY: `file` owns a live Win32 `HANDLE` and `ov` is stack-allocated.
        unsafe {
            LockFileEx(file.as_raw_handle(), flags, 0, 1, 0, &raw mut ov) != 0
        }
    }

    /// Releases the Win32 sentinel-offset lock on `file`.
    ///
    /// # Arguments
    ///
    /// * `file` - Open [`File`] handle.
    pub(super) fn unlock_file(file: &File) {
        let mut ov = Win32Overlapped {
            internal: 0,
            internal_high: 0,
            offset: 0,
            offset_high: SENTINEL_OFFSET_HIGH,
            h_event: core::ptr::null_mut(),
        };
        #[expect(
            unsafe_code,
            reason = "Audited `UnlockFileEx` call on valid `file.as_raw_handle()` and stack `OVERLAPPED`."
        )]
        // SAFETY: `file` owns a live Win32 `HANDLE` and `ov` is stack-allocated.
        unsafe {
            let _ignored = UnlockFileEx(file.as_raw_handle(), 0, 1, 0, &raw mut ov);
        }
    }

    /// Acquires a non-blocking 1-byte Win32 record lock at 64-bit `offset` on `file`.
    ///
    /// # Arguments
    ///
    /// * `file` - Open sidecar lock [`File`].
    /// * `offset` - 64-bit [`coblang_common::RecordLockSlotOffset`] byte position.
    /// * `exclusive` - `true` for `LOCKFILE_EXCLUSIVE_LOCK`, `false` for shared lock.
    ///
    /// # Errors
    ///
    /// Returns [`std::io::Error`] if `LockFileEx` fails for a reason other than lock contention.
    pub(super) fn try_lock_byte_slot(
        file: &File,
        offset: u64,
        exclusive: bool,
    ) -> std::io::Result<bool> {
        let flags = if exclusive {
            LOCKFILE_FAIL_IMMEDIATELY | LOCKFILE_EXCLUSIVE_LOCK
        } else {
            LOCKFILE_FAIL_IMMEDIATELY
        };
        let mut ov = Win32Overlapped {
            internal: 0,
            internal_high: 0,
            offset: u32::try_from(offset & 0xFFFF_FFFF).unwrap_or(0),
            offset_high: u32::try_from(offset >> 32).unwrap_or(0),
            h_event: core::ptr::null_mut(),
        };
        #[expect(
            unsafe_code,
            reason = "Audited `LockFileEx` 1-byte slot lock on valid `file.as_raw_handle()`."
        )]
        // SAFETY: `file` owns a valid Win32 `HANDLE` and `ov` is stack-allocated.
        let ok = unsafe { LockFileEx(file.as_raw_handle(), flags, 0, 1, 0, &raw mut ov) != 0 };
        if ok {
            return Ok(true);
        }
        let err = std::io::Error::last_os_error();
        if matches!(err.raw_os_error(), Some(33 | 5)) {
            Ok(false)
        } else {
            Err(err)
        }
    }

    /// Releases a 1-byte Win32 record lock at 64-bit `offset` on `file`.
    ///
    /// # Arguments
    ///
    /// * `file` - Open sidecar lock [`File`].
    /// * `offset` - 64-bit [`coblang_common::RecordLockSlotOffset`] byte position.
    ///
    /// # Errors
    ///
    /// Returns [`std::io::Error`] if `UnlockFileEx` fails for a reason other than `ERROR_NOT_LOCKED`.
    pub(super) fn unlock_byte_slot(file: &File, offset: u64) -> std::io::Result<()> {
        let mut ov = Win32Overlapped {
            internal: 0,
            internal_high: 0,
            offset: u32::try_from(offset & 0xFFFF_FFFF).unwrap_or(0),
            offset_high: u32::try_from(offset >> 32).unwrap_or(0),
            h_event: core::ptr::null_mut(),
        };
        #[expect(
            unsafe_code,
            reason = "Audited `UnlockFileEx` 1-byte slot unlock on valid `file.as_raw_handle()`."
        )]
        // SAFETY: `file` owns a valid Win32 `HANDLE` and `ov` is stack-allocated.
        let ok = unsafe { UnlockFileEx(file.as_raw_handle(), 0, 1, 0, &raw mut ov) != 0 };
        if ok {
            Ok(())
        } else {
            let err = std::io::Error::last_os_error();
            if err.raw_os_error() == Some(158) {
                Ok(())
            } else {
                Err(err)
            }
        }
    }
}

#[cfg(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd"
))]
/// Audited Darwin/BSD `fcntl(F_SETLK)` 1-byte advisory record-lock bindings (`Phase G2`).
mod posix_byte_lock {
    use std::fs::File;
    use std::os::fd::AsRawFd as _;

    /// BSD/macOS `struct flock` (`l_start`, `l_len`, `l_pid`, `l_type`, `l_whence`).
    #[repr(C)]
    struct PosixFlock {
        /// Starting byte offset.
        start: i64,
        /// Locked byte length (`1`).
        len: i64,
        /// Owner PID (`0` on input).
        pid: i32,
        /// Lock type (`F_RDLCK = 1`, `F_UNLCK = 2`, `F_WRLCK = 3`).
        kind: i16,
        /// Offset base (`SEEK_SET = 0`).
        whence: i16,
    }

    /// BSD/macOS `F_SETLK` (`8`).
    const F_SETLK: core::ffi::c_int = 8;
    /// BSD/macOS `F_RDLCK` (`1`).
    const F_RDLCK: i16 = 1;
    /// BSD/macOS `F_UNLCK` (`2`).
    const F_UNLCK: i16 = 2;
    /// BSD/macOS `F_WRLCK` (`3`).
    const F_WRLCK: i16 = 3;

    #[expect(
        unsafe_code,
        reason = "Audited variadic POSIX `fcntl` declaration matching Darwin/BSD ARM64/x86_64 C ABI."
    )]
    unsafe extern "C" {
        /// Variadic POSIX `fcntl` system call.
        ///
        /// # Arguments
        ///
        /// * `fd` - Open file descriptor.
        /// * `cmd` - Control command (`F_SETLK`).
        fn fcntl(fd: core::ffi::c_int, cmd: core::ffi::c_int, ...) -> core::ffi::c_int;
    }

    /// Attempts to acquire a non-blocking 1-byte `F_SETLK` lock at `off` (`Ok(false)` on `EAGAIN`/`EACCES`).
    ///
    /// # Arguments
    ///
    /// * `file` - Open sidecar lock [`File`].
    /// * `off` - Non-negative `off_t` byte offset.
    /// * `exclusive` - `true` for `F_WRLCK`, `false` for `F_RDLCK`.
    ///
    /// # Errors
    ///
    /// Returns `io::Error` if an underlying filesystem or I/O stream operation fails.
    pub(super) fn try_lock(file: &File, off: i64, exclusive: bool) -> std::io::Result<bool> {
        let fl = PosixFlock {
            start: off,
            len: 1,
            pid: 0,
            kind: if exclusive { F_WRLCK } else { F_RDLCK },
            whence: 0,
        };
        #[expect(
            unsafe_code,
            reason = "Audited `fcntl(fd, F_SETLK, &fl)` call on owned `File` and stack `PosixFlock`."
        )]
        // SAFETY: `file.as_raw_fd()` is a live open descriptor and `&raw const fl` points to a valid `struct flock`.
        let rc = unsafe { fcntl(file.as_raw_fd(), F_SETLK, &raw const fl) };
        if rc == 0 {
            return Ok(true);
        }
        let err = std::io::Error::last_os_error();
        if matches!(
            err.kind(),
            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::PermissionDenied
        ) {
            Ok(false)
        } else {
            Err(err)
        }
    }

    /// Releases a 1-byte `F_SETLK` (`F_UNLCK`) lock at `off`.
    ///
    /// # Arguments
    ///
    /// * `file` - Open sidecar lock [`File`].
    /// * `off` - Non-negative `off_t` byte offset.
    ///
    /// # Errors
    ///
    /// Returns `io::Error` if an underlying filesystem or I/O stream operation fails.
    pub(super) fn unlock(file: &File, off: i64) -> std::io::Result<()> {
        let fl = PosixFlock {
            start: off,
            len: 1,
            pid: 0,
            kind: F_UNLCK,
            whence: 0,
        };
        #[expect(
            unsafe_code,
            reason = "Audited `fcntl(fd, F_SETLK, &fl)` unlock call on owned `File`."
        )]
        // SAFETY: `file.as_raw_fd()` is a live open descriptor and `&raw const fl` points to a valid `struct flock`.
        let rc = unsafe { fcntl(file.as_raw_fd(), F_SETLK, &raw const fl) };
        if rc == 0 {
            Ok(())
        } else {
            Err(std::io::Error::last_os_error())
        }
    }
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

#[cfg(target_os = "linux")]
/// Audited Linux `fcntl(F_SETLK)` 64-bit 1-byte advisory record-lock bindings (`Phase G2`).
mod posix_byte_lock {
    use super::linux_fcntl_setlk_cmd;
    use std::fs::File;
    use std::os::fd::AsRawFd as _;

    /// Linux 64-bit `struct flock` / `struct flock64` (`l_type`, `l_whence`, `l_start`, `l_len`, `l_pid`).
    #[repr(C)]
    struct PosixFlock {
        /// Lock type (`F_RDLCK = 0`, `F_WRLCK = 1`, `F_UNLCK = 2`).
        kind: i16,
        /// Offset base (`SEEK_SET = 0`).
        whence: i16,
        /// Starting 64-bit byte offset.
        start: i64,
        /// Locked byte length (`1`).
        len: i64,
        /// Owner PID (`0` on input).
        pid: i32,
    }

    /// Linux `F_RDLCK` (`0`).
    const F_RDLCK: i16 = 0;
    /// Linux `F_WRLCK` (`1`).
    const F_WRLCK: i16 = 1;
    /// Linux `F_UNLCK` (`2`).
    const F_UNLCK: i16 = 2;

    #[expect(unsafe_code, reason = "Audited variadic Linux `fcntl` declaration.")]
    unsafe extern "C" {
        /// Variadic POSIX `fcntl` system call.
        ///
        /// # Arguments
        ///
        /// * `fd` - Open file descriptor.
        /// * `cmd` - Control command (`F_SETLK` / `F_SETLK64`).
        fn fcntl(fd: core::ffi::c_int, cmd: core::ffi::c_int, ...) -> core::ffi::c_int;
    }

    /// Attempts to acquire a non-blocking 1-byte `F_SETLK` lock at `off`.
    ///
    /// # Arguments
    ///
    /// * `file` - Open sidecar lock [`File`].
    /// * `off` - Non-negative `off64_t` byte offset.
    /// * `exclusive` - `true` for `F_WRLCK`, `false` for `F_RDLCK`.
    ///
    /// # Errors
    ///
    /// Returns [`std::io::Error`] if an underlying `fcntl(F_SETLK)` operation fails for a non-contention reason.
    pub(super) fn try_lock(file: &File, off: i64, exclusive: bool) -> std::io::Result<bool> {
        let fl = PosixFlock {
            kind: if exclusive { F_WRLCK } else { F_RDLCK },
            whence: 0,
            start: off,
            len: 1,
            pid: 0,
        };
        let cmd = linux_fcntl_setlk_cmd(coblang_common::PointerByteWidth::default());
        #[expect(
            unsafe_code,
            reason = "Audited `fcntl(fd, F_SETLK, &fl)` call on owned `File`."
        )]
        // SAFETY: `file.as_raw_fd()` is a live open descriptor and `&raw const fl` is valid.
        let rc = unsafe { fcntl(file.as_raw_fd(), cmd, &raw const fl) };
        if rc == 0 {
            return Ok(true);
        }
        let err = std::io::Error::last_os_error();
        if matches!(
            err.kind(),
            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::PermissionDenied
        ) {
            Ok(false)
        } else {
            Err(err)
        }
    }

    /// Releases a 1-byte `F_SETLK` (`F_UNLCK`) lock at `off`.
    ///
    /// # Arguments
    ///
    /// * `file` - Open sidecar lock [`File`].
    /// * `off` - Non-negative `off64_t` byte offset.
    ///
    /// # Errors
    ///
    /// Returns [`std::io::Error`] if the underlying `fcntl(F_SETLK)` unlock call fails.
    pub(super) fn unlock(file: &File, off: i64) -> std::io::Result<()> {
        let fl = PosixFlock {
            kind: F_UNLCK,
            whence: 0,
            start: off,
            len: 1,
            pid: 0,
        };
        let cmd = linux_fcntl_setlk_cmd(coblang_common::PointerByteWidth::default());
        #[expect(
            unsafe_code,
            reason = "Audited `fcntl(fd, F_SETLK, &fl)` unlock call on owned `File`."
        )]
        // SAFETY: `file.as_raw_fd()` is a live open descriptor and `&raw const fl` is valid.
        let rc = unsafe { fcntl(file.as_raw_fd(), cmd, &raw const fl) };
        if rc == 0 {
            Ok(())
        } else {
            Err(std::io::Error::last_os_error())
        }
    }
}

/// Cross-process OS byte-range record-lock adapter (`fcntl(F_SETLK)` on Unix, `LockFileEx` on Windows).
///
/// Retains one persistent sidecar `.rlck` file descriptor per canonical data path so closing unrelated
/// data descriptors in the same process never drops POSIX `F_SETLK` `(pid, inode)` record locks.
#[derive(Debug)]
pub struct OsByteRangeLockAdapter {
    /// Directory housing `coblang-rlock-<hash>.lck` companion files (or `.coblang_locks` on WASM).
    lock_dir: PathBuf,
    /// Persistent open sidecar descriptors keyed by canonicalized data path on native OS targets.
    #[cfg(not(target_family = "wasm"))]
    sidecars: Mutex<BTreeMap<PathBuf, Arc<File>>>,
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
    fn sidecar_for(&self, path: &Path, slot: RecordLockSlotOffset) -> Result<Arc<File>> {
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
                path: path.display().to_string(),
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
                    path: path.display().to_string(),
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
                        path: path.display().to_string(),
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
                    path: path.display().to_string(),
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
                    path: path.display().to_string(),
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

/// Environment lookup adapter consulting `coblang-rt-core` `SET ENVIRONMENT` overrides before `std::env`.
struct RuntimeEnvLookup;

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

/// Pending pipe or standard-stream attachment associated with a sequential connector.
#[derive(Debug)]
enum PipeAttachment {
    /// Input pipe materialized into `temp_path` (removed on `CLOSE`; `concat_parts` non-empty for `OPEN I-O` write-back).
    InputTemp {
        /// Temporary file holding captured command stdout or concatenated input files.
        temp_path: PathBuf,
        /// Optional `(component_path, byte_len)` slices written back on `CLOSE` for `OPEN I-O` concatenated files.
        concat_parts: Vec<(PathBuf, usize)>,
    },
    /// Live output pipe streaming newly written bytes from `temp_path` into `child`'s stdin.
    #[cfg(not(target_family = "wasm"))]
    OutputCommand {
        /// Temporary file holding written lines.
        temp_path: PathBuf,
        /// Live spawned subprocess (`sh -c command`).
        child: Child,
        /// Byte offset in `temp_path` already forwarded to `child.stdin`.
        forwarded_bytes: usize,
    },
    /// Live bidirectional pipe (`| cmd` with `OPEN I-O`) streaming writes to `child.stdin` and reading lines from `reader`.
    #[cfg(not(target_family = "wasm"))]
    BidirectionalCommand {
        /// Temporary file holding written lines.
        temp_path: PathBuf,
        /// Live spawned subprocess (`sh -c command`).
        child: Child,
        /// Buffered reader over `child`'s stdout.
        reader: BufReader<ChildStdout>,
        /// Byte offset in `temp_path` already forwarded to `child.stdin`.
        forwarded_bytes: usize,
    },
    /// Standard stream (`DISPLAY`/`STDOUT`, `SYSERR`/`STDERR`, or `KEYBOARD`/`STDIN`).
    StandardStream {
        /// Temporary staging file formatted by `Sequential` / `LineSequential` engine.
        temp_path: PathBuf,
        /// Target standard stream (`DisplayStdout`, `SyserrStderr`, or `KeyboardStdin`).
        device: StandardDevice,
        /// Byte offset in `temp_path` already written to the standard stream.
        forwarded_bytes: usize,
    },
    /// WebAssembly host-RPC output or bidirectional pipe (`> cmd` or `| cmd`).
    #[cfg(target_family = "wasm")]
    WasmHostRpcPipe {
        /// Temporary file holding written lines for `> cmd`.
        temp_path: PathBuf,
        /// Shell command string executed via `COBLANG_WASM_HOST_RPC_DIR`.
        command: String,
        /// `true` for bidirectional `OPEN I-O` (`| cmd`), `false` for write-only `> cmd`.
        is_bidi: bool,
        /// Buffered lines written prior to the first `READ` on a bidirectional pipe.
        stdin_buf: Vec<u8>,
        /// Lazily materialized stdout cursor populated on the first `READ` of a bidirectional pipe.
        stdout_reader: Option<io::Cursor<Vec<u8>>>,
    },
}

/// Underlying engine variant for a runtime file connector.
enum ConnectorEngine {
    /// `ORGANIZATION IS SEQUENTIAL`.
    Sequential(SequentialFileEngine),
    /// `ORGANIZATION IS LINE SEQUENTIAL`.
    LineSequential(LineSequentialFileEngine),
    /// `ORGANIZATION IS RELATIVE`.
    Relative(RelativeFileEngine),
    /// `ORGANIZATION IS INDEXED` (`coblang-isam` B+Tree).
    Indexed(Box<IsamRuntimeAdapter>),
}

/// Wrapper around [`IsamFile`] adding dynamic path re-binding and open-mode tracking.
struct IsamRuntimeAdapter {
    /// Logical COBOL connector name (`SELECT <file-name>`).
    file_name: String,
    /// Parsed `IsamSchema` including per-key collation and sparse `SUPPRESS WHEN` rules.
    schema: IsamSchema,
    /// Declared [`IsamAccessMode`].
    access_mode: IsamAccessMode,
    /// Declared [`IsamFileOptionality`].
    optionality: IsamFileOptionality,
    /// Dialect duplicate-key `"02"` status reporting policy (`Iso85` vs `GnuBdb`).
    dup_policy: DuplicateStatusPolicy,
    /// Whether `-ffile-format=gc` clamps `START ... KEY <` before begin-of-index to the first entry.
    is_gc_isam: bool,
    /// Active [`IsamFile`] instance (bound to `bound_path`).
    file: IsamFile,
    /// Path bound to `self.file`.
    bound_path: PathBuf,
    /// Currently open [`OpenMode`] (`None` when closed).
    open_mode: Option<OpenMode>,
    /// Whether `CLOSE ... WITH LOCK` has permanently locked this connector (`"38"`).
    closed_with_lock: bool,
    /// Active Key of Reference (`0` = primary, `1..` = alternate).
    active_kor: u16,
    /// Last recorded [`FileStatusCode`].
    last_status: FileStatusCode,
}

/// Companion OS write-gate advisory lock mode accompanying [`HeldOsLocks`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WriteGateMode {
    /// Plain `OPEN INPUT` without `SHARING WITH READ ONLY`: does not acquire the write gate.
    Bypass,
    /// Shared write gate (`LOCK_SH`): held by `OPEN INPUT SHARING WITH READ ONLY` and explicit `LOCK MODE AUTOMATIC`/`MANUAL` or `SHARING ALL OTHER` writers.
    Shared,
    /// Exclusive write gate (`LOCK_EX`): held by default writers (`HirFileLockMode::Default` with no `SHARING` clause) and writers with `SHARING WITH READ ONLY`.
    Exclusive,
}

/// Held OS advisory locks (`primary` + optional `write_gate`) for an open file connector.
#[cfg_attr(target_family = "wasm", derive(Clone, Copy))]
struct HeldOsLocks {
    /// Primary advisory `flock` on the target data file on native OS targets.
    #[cfg(not(target_family = "wasm"))]
    primary: File,
    /// Optional companion write-gate advisory `flock` on native OS targets.
    #[cfg(not(target_family = "wasm"))]
    write_gate: Option<File>,
    /// WebAssembly `.coblang_locks` tokens `(primary_tok, write_gate_tok)` released on `CLOSE`.
    #[cfg(target_family = "wasm")]
    wasm_tokens: (u64, Option<u64>),
}

/// Complete live runtime state of one COBOL file connector.
struct ManagedConnector {
    /// Monotonic connector handle used by [`FileLockRegistry`].
    lock_id: FileConnectorId,
    /// Decoded wire schema.
    spec: FileConnectorWireSpec,
    /// Extended dialect/key/dynamic-assign metadata.
    ext: FileConnectorWireExt,
    /// Concrete storage engine.
    engine: ConnectorEngine,
    /// Currently active [`OpenMode`] (`None` when closed).
    active_mode: Option<OpenMode>,
    /// Last resolved filesystem path (for `UNLOCK` / lock cleanup).
    active_path: Option<PathBuf>,
    /// Unquoted resolved `ASSIGN` filename for `implicit CLOSE` warnings.
    last_assign_label: String,
    /// Quoted `ASSIGN` display expression (`'path'` or `'var' => mapped`) for fatal error lines.
    last_assign_display: String,
    /// Optional pre-fatal `libcob` warning/error prefix line.
    pending_diag_note: Option<String>,
    /// Held advisory OS lock file handles (released on `CLOSE`).
    os_locks: Option<HeldOsLocks>,
    /// Optional shell-pipe or standard-stream attachment.
    pipe: Option<PipeAttachment>,
    /// Whether `CLOSE ... WITH LOCK` has permanently locked this connector (`"38"`).
    closed_with_lock: bool,
    /// Most recent 2-byte [`FileStatusCode`] produced on this connector.
    last_code: FileStatusCode,
    /// Epoch-stamped cache of `COB_TRACE_IO`, `COB_SYNC`, and `with_rollback` flags.
    env_cache: Cell<CachedConnectorEnv>,
    /// Fast latch avoiding repeated `tx_checkpoints` `PathBuf` lookups once marked dirty for the current open session.
    tx_marked_dirty: Cell<bool>,
    /// Optional `LOCK MODE ... WITH MASS-UPDATE` or `WITH BULK-ADDITION` hint.
    batch_hint: FileLockBatchHint,
}

impl ManagedConnector {
    /// Returns current `(trace_io, sync_on_write, with_rollback)` flags, refreshing only when [`FILEIO_ENV_EPOCH`] changed.
    fn env_flags(&self) -> CachedConnectorEnv {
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

/// Detailed fatal file error payload captured for [`coblang_rt_file_fatal_abort`].
struct FatalFileError {
    /// Logical COBOL file connector name.
    file_name: String,
    /// 2-byte [`FileStatusCode`].
    code: FileStatusCode,
    /// Resolved or attempted `ASSIGN` target label (`""`, `"unset"`, or path).
    assign_label: String,
    /// Active COBOL verb (`"OPEN"`, `"READ"`, etc.) when runtime location tracking is enabled.
    verb_name: String,
    /// Optional extra diagnostic line emitted prior to the fatal file error line.
    extra_line: Option<String>,
    /// Whether `-debug` / `>>TURN` / `DECLARATIVES` source location tracking was enabled on the unit.
    has_source_location: bool,
}

/// Guard holding a shared or exclusive advisory lock on `<path>.wal.own`.
#[cfg_attr(target_family = "wasm", derive(Clone, Copy))]
struct WalOwnerLock {
    /// Held OS file descriptor on `<path>.wal.own` on native OS targets.
    #[cfg(not(target_family = "wasm"))]
    file: File,
    /// Cross-process `.coblang_locks` advisory token on WebAssembly targets.
    #[cfg(target_family = "wasm")]
    wasm_token: u64,
}

/// Strongly-typed `O(dirty)` transactional rollback baseline (`Phase G2`).
enum TxBaselineKind {
    /// File did not exist before `OPEN OUTPUT` (`ROLLBACK` unlinks the file in `O(1)`).
    AbsentBeforeOpen,
    /// `COBLISAM` indexed file backed by page-level `<path>.wal` (`COBLWAL1`, `O(dirty_pages)`).
    IsamWal {
        /// Shared advisory lock held on `<path>.wal.own` while this process owns the active transaction.
        owner_lock: Option<WalOwnerLock>,
        /// Shared in-memory `.wal` journal used when `MemoryVfs` mode is active.
        mem_wal: Option<InMemoryWalStorage>,
    },
    /// `ORGANIZATION IS RELATIVE` file backed by a slot-level delta undo log (`O(dirty_slots)`).
    RelativeSlotDelta(Arc<Mutex<RelativeSlotJournal>>),
    /// Append-only `Sequential` / `LineSequential` file (`EXTEND` or committed `OUTPUT`, `O(1)` `set_len`).
    TruncateToByteLen(u64),
    /// Pre-truncation byte snapshot (used when `OPEN OUTPUT` truncates an already-existing file).
    FullSnapshot(Vec<u8>),
}

/// Committed transactional checkpoint for `COMMIT` / `ROLLBACK`.
struct TxCheckpoint {
    /// Strongly-typed rollback baseline (`IsamWal`, `RelativeSlotDelta`, `TruncateToByteLen`, `AbsentBeforeOpen`, or `FullSnapshot`).
    baseline: TxBaselineKind,
    /// Whether uncommitted mutations have occurred on this path since the last `COMMIT`/`ROLLBACK`.
    dirty: bool,
    /// Logical connector `file_name` that most recently dirtied this path.
    dirty_file_name: Option<String>,
    /// Open mode under which this path was most recently dirtied.
    dirty_mode: OpenMode,
}

/// Per-thread File I/O runtime table, staging registers, and declarative re-entrancy set.
struct FileIoThreadState {
    /// Shared intra-process lock registry.
    locks: FileLockRegistry,
    /// Next monotonic `FileConnectorId` assigned to newly registered connectors.
    next_id: u32,
    /// Registered connectors keyed by [`ConnectorRegistryKey`].
    connectors: BTreeMap<ConnectorRegistryKey, ManagedConnector>,
    /// Transactional checkpoints keyed by physical path for `COMMIT` and `ROLLBACK`.
    tx_checkpoints: BTreeMap<PathBuf, TxCheckpoint>,
    /// Active `(owner_unit, proc_start)` declarative frames preventing recursive self-invocation.
    active_declaratives: BTreeSet<(u32, u32)>,
    /// Staged actual record byte length from the last `READ` (`-1` when none).
    last_rec_len: i64,
    /// Staged 1-based `RELATIVE KEY` from the last sequential `READ`/`WRITE` (`-1` when none).
    last_rel_key: i64,
    /// Staged 1-based `LINAGE-COUNTER` from the last `OPEN`/`WRITE` (`-1` when none).
    last_linage_counter: i64,
    /// Last fatal file error context for [`coblang_rt_file_fatal_abort`].
    last_fatal: Option<FatalFileError>,
    /// Test-only flag suppressing `std::process::exit(1)` inside [`coblang_rt_file_fatal_abort`].
    suppress_exit_for_tests: bool,
    /// Virtual-memory heap file registry (`CBL_*_VFILE*`).
    vfiles: VirtualFileRegistry,
    /// Lazily materialized `FH--FCD` / `FH--KEYDEF` buffers keyed by connector registry key (`$SET FCDREG`).
    fh_regs: BTreeMap<ConnectorRegistryKey, ConnectorFhRegState>,
}

/// Separate thread-local `EXTFH` session state so `-fcallfh` callbacks invoking `EXTFH`
/// never re-entrantly borrow [`FILEIO_STATE`].
struct ExtfhThreadState {
    /// Intra-process lock registry shared with [`FileIoThreadState`].
    locks: FileLockRegistry,
    /// Next monotonic `FileConnectorId` (`>= 0x4000_0001`) for `EXTFH` sessions.
    next_id: u32,
    /// Next synthetic non-zero `FCD-HANDLE` token assigned on `EXTFH` `OPEN`.
    next_extfh_handle: u64,
    /// Active `EXTFH` sessions keyed by `FCD-HANDLE`.
    extfh_sessions: BTreeMap<u64, ManagedConnector>,
    /// Transactional checkpoints dirtied by `EXTFH` sessions.
    tx_checkpoints: BTreeMap<PathBuf, TxCheckpoint>,
}

impl ExtfhThreadState {
    /// Creates an empty [`ExtfhThreadState`] sharing [`shared_thread_file_locks`].
    fn new() -> Self {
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

/// Heap-pinned `FCD3`, `KDB`, and initial filename buffers backing `ADDRESS OF FH--FCD` / `FH--KEYDEF`.
#[expect(
    clippy::struct_field_names,
    reason = "Explicitly distinguishes FCD3, KDB, and filename backing buffers."
)]
struct ConnectorFhRegState {
    /// 216-byte `FCD3` register block.
    fcd_buf: Box<[u8; coblang_fileio::FCD3_BYTE_LEN]>,
    /// Encoded `KDB` key-definition block (`>= 14` bytes).
    kdb_buf: Box<[u8]>,
    /// Initial `ASSIGN` filename bytes referenced by `FCD-FILENAME-ADDRESS`.
    name_buf: Box<[u8]>,
}

impl FileIoThreadState {
    /// Creates an empty [`FileIoThreadState`].
    fn new() -> Self {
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
    const fn clear_staging(&mut self) {
        self.last_rec_len = -1;
        self.last_rel_key = -1;
        self.last_linage_counter = -1;
    }
}

/// Process-wide `FileLockRegistry` shared across OS threads and `EXTFH` sessions.
static PROCESS_FILE_LOCKS: OnceLock<FileLockRegistry> = OnceLock::new();

/// Process-wide monotonic `FileConnectorId` allocator preventing cross-thread ID collisions.
static NEXT_PROCESS_CONNECTOR_ID: AtomicU32 = AtomicU32::new(1);

thread_local! {
    /// Thread-local COBOL File I/O connector registry.
    static FILEIO_STATE: RefCell<Option<FileIoThreadState>> = const { RefCell::new(None) };
    /// Thread-local `EXTFH` session registry (disjoint borrow from [`FILEIO_STATE`]).
    static EXTFH_STATE: RefCell<Option<ExtfhThreadState>> = const { RefCell::new(None) };
    /// Thread-local ISO/IEC 1989:2023 `APPLY COMMIT` scope and Working-Storage snapshot state.
    static TX_APPLY_SCOPE: RefCell<TxApplyScopeState> = const {
        RefCell::new(TxApplyScopeState {
            active: false,
            enrolled_files: BTreeSet::new(),
            enrolled_ws: Vec::new(),
            status_ptrs: BTreeMap::new(),
        })
    };
}

/// Captured baseline snapshot for a Working-Storage `01`/`77` item enrolled via `APPLY COMMIT`.
struct EnrolledWsSnapshot {
    /// Raw live Working-Storage pointer address.
    ptr: usize,
    /// Fixed byte length of the Working-Storage item.
    len: usize,
    /// Last committed baseline bytes restored on `ROLLBACK`.
    committed: Vec<u8>,
}

/// Per-thread ISO/IEC 1989:2023 `APPLY COMMIT` enrollment registry.
struct TxApplyScopeState {
    /// `true` when at least one `I-O-CONTROL. APPLY COMMIT` clause executed in the run unit.
    active: bool,
    /// Uppercase logical `FD` file connector names enrolled under `APPLY COMMIT`.
    enrolled_files: BTreeSet<String>,
    /// Enrolled Working-Storage items snapshotted on `COMMIT` and restored on `ROLLBACK`.
    enrolled_ws: Vec<EnrolledWsSnapshot>,
    /// Known 2-byte `FILE STATUS` Working-Storage addresses keyed by uppercase logical `file_name`.
    status_ptrs: BTreeMap<String, usize>,
}

impl TxApplyScopeState {
    /// Resets all `APPLY COMMIT` enrollments and status bindings on run-unit exit.
    fn clear(&mut self) {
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
fn is_apply_commit_file_allowed(file_name: &str) -> bool {
    TX_APPLY_SCOPE.with_borrow(|sc| {
        if sc.active {
            sc.enrolled_files.contains(&file_name.to_ascii_uppercase())
        } else {
            true
        }
    })
}

/// Records a non-null 2-byte `FILE STATUS` storage pointer for `file_name`.
///
/// # Arguments
///
/// * `file_name` - Logical COBOL `FD` connector name.
/// * `status_ptr` - Optional 2-byte Working-Storage `FILE STATUS` buffer pointer.
fn remember_connector_status_ptr(file_name: &str, status_ptr: *mut u8) {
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
fn propagate_tx_file_status(file_name: &str, status: [u8; 2]) {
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
fn commit_enrolled_ws_snapshots() {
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
fn rollback_enrolled_ws_snapshots() {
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
fn shared_thread_file_locks() -> FileLockRegistry {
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
fn with_extfh_state<R>(f: impl FnOnce(&ExtfhThreadState) -> R) -> R {
    EXTFH_STATE.with_borrow_mut(|opt| f(opt.get_or_insert_with(ExtfhThreadState::new)))
}

/// Executes `f` with exclusive access to [`EXTFH_STATE`].
///
/// # Arguments
///
/// * `f` - Closure mutating [`ExtfhThreadState`].
fn with_extfh_state_mut<R>(f: impl FnOnce(&mut ExtfhThreadState) -> R) -> R {
    EXTFH_STATE.with_borrow_mut(|opt| f(opt.get_or_insert_with(ExtfhThreadState::new)))
}

/// Executes `f` with shared access to [`FILEIO_STATE`].
///
/// # Arguments
///
/// * `f` - Closure inspecting [`FileIoThreadState`].
fn with_fileio_state<R>(f: impl FnOnce(&FileIoThreadState) -> R) -> R {
    FILEIO_STATE.with_borrow_mut(|opt| f(opt.get_or_insert_with(FileIoThreadState::new)))
}

/// Executes `f` with exclusive access to [`FILEIO_STATE`].
///
/// # Arguments
///
/// * `f` - Closure mutating [`FileIoThreadState`].
fn with_fileio_state_mut<R>(f: impl FnOnce(&mut FileIoThreadState) -> R) -> R {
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

/// Inspects [`FILEIO_STATE`] on Windows for an active `LINE SEQUENTIAL` connector matching `target_path`,
/// returning `(encoded_connector_token, reopen_mode, stream_offset)`.
///
/// # Arguments
///
/// * `target_path` - Resolved filesystem path of the target connector.
#[cfg(not(unix))]
#[must_use]
pub(crate) fn inspect_open_x91_connector(target_path: &Path) -> Option<(i32, i32, i64)> {
    let want_canon = crate::rt_pal::rt_fs_canonicalize_or_normalize(target_path);
    with_fileio_state_mut(|st| {
        for conn in st.connectors.values_mut() {
            let ConnectorEngine::LineSequential(ls) = &mut conn.engine else {
                continue;
            };
            let Some((mode, ap)) = conn.active_mode.zip(conn.active_path.as_deref()) else {
                continue;
            };
            let have_canon = crate::rt_pal::rt_fs_canonicalize_or_normalize(ap);
            if have_canon != want_canon {
                continue;
            }
            let cur_off = i64::try_from(ls.current_stream_offset()).unwrap_or(0);
            let mode_code = if mode == OpenMode::Input {
                0
            } else if cur_off > 0 {
                3
            } else {
                1
            };
            let token = i32::try_from(conn.lock_id.as_u32())
                .unwrap_or(1)
                .saturating_neg()
                .saturating_sub(1);
            return Some((token, mode_code, cur_off));
        }
        None
    })
}

/// Queries (and optionally repositions) the open `LINE SEQUENTIAL` connector identified by `token` on Windows.
///
/// # Arguments
///
/// * `token` - Negative connector token (`<= -2`) returned by [`inspect_open_x91_connector`].
/// * `seek_to` - Optional byte offset from start of file to seek to before returning the offset.
#[cfg(not(unix))]
#[must_use]
pub(crate) fn access_open_x91_connector(token: i32, seek_to: Option<u64>) -> i64 {
    let want_id = u32::try_from(token.saturating_neg().saturating_sub(1)).unwrap_or(0);
    with_fileio_state_mut(|st| {
        for conn in st.connectors.values_mut() {
            let ConnectorEngine::LineSequential(ls) = &mut conn.engine else {
                continue;
            };
            if conn.active_mode.is_none() || conn.lock_id.as_u32() != want_id {
                continue;
            }
            if let Some(off) = seek_to {
                ls.seek_stream_offset(off);
            }
            return i64::try_from(ls.current_stream_offset()).unwrap_or(0);
        }
        -1
    })
}

/// Computes the companion `<path>.wal.own` advisory lock path used to distinguish live WAL writers from crashed orphans.
///
/// # Arguments
///
/// * `data_path` - Physical `COBLISAM` data file path.
#[must_use]
fn wal_owner_lock_path(data_path: &Path) -> PathBuf {
    let mut os = data_path.as_os_str().to_os_string();
    os.push(".wal.own");
    PathBuf::from(os)
}

/// Returns `true` when cross-process filesystem advisory locks (`.coblang_locks` or OS `flock`) are active.
#[inline]
fn has_cross_proc_lock_fs() -> bool {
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
/// Returns [`CoblangError`] if `path` cannot be opened.
fn open_existing_page_io(path: &Path, perm: DiskAccessPerm) -> Result<Box<dyn PageIo>> {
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
fn try_acquire_wal_owner_flock(own_path: &Path, exclusive: bool) -> Option<WalOwnerLock> {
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
fn release_wal_owner_flock(guard: WalOwnerLock) {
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
fn acquire_wal_owner_lock(data_path: &Path) -> Option<WalOwnerLock> {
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
fn cleanup_tx_checkpoints_on_exit(tx_checkpoints: &mut BTreeMap<PathBuf, TxCheckpoint>) {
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
fn maybe_recover_orphaned_isam_wal(data_path: &Path) {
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
fn record_tx_open_baseline(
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
fn bind_active_engine_tx_journal(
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
fn capture_pre_truncate_checkpoint(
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
fn mark_tx_connector_dirty(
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

/// Checkpoints a single [`TxCheckpoint`] entry during `COMMIT` without whole-file `fs::read` on WAL/Relative/append files.
///
/// # Arguments
///
/// * `path` - Physical file path.
/// * `cp` - Mutable [`TxCheckpoint`] to advance to the newly committed state.
/// * `org_hint` - Optional [`HirFileOrganization`] observed from active/registered connectors on `path`.
/// * `vfs_active` - Whether `MemoryVfs` mode is active.
fn advance_checkpoint_on_commit(
    path: &Path,
    cp: &mut TxCheckpoint,
    org_hint: Option<(HirFileOrganization, Option<OpenMode>)>,
    vfs_active: bool,
) {
    let org = org_hint.map(|(o, _)| o);
    let mode = org_hint.and_then(|(_, m)| m);
    match &mut cp.baseline {
        TxBaselineKind::IsamWal { mem_wal, .. } => {
            if let Some(mw) = mem_wal {
                let _ignored = WalJournal::new(mw.clone()).commit_checkpoint();
            } else {
                let _ignored =
                    WalJournal::new(OsWalStorage::for_data_path(path)).commit_checkpoint();
            }
        }
        TxBaselineKind::RelativeSlotDelta(journal) => {
            journal
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .commit_checkpoint();
        }
        TxBaselineKind::TruncateToByteLen(len_slot) => {
            if mode == Some(OpenMode::Io) {
                cp.baseline = crate::rt_pal::rt_fs_read(path).ok().map_or(
                    TxBaselineKind::AbsentBeforeOpen,
                    TxBaselineKind::FullSnapshot,
                );
            } else if let Some(len) = crate::rt_pal::rt_fs_file_len(path) {
                *len_slot = len;
            }
        }
        TxBaselineKind::AbsentBeforeOpen | TxBaselineKind::FullSnapshot(_) => {
            let file_present = crate::rt_pal::rt_fs_is_file(path);
            if org == Some(HirFileOrganization::Indexed) && (vfs_active || file_present) {
                if !vfs_active {
                    let _ignored =
                        WalJournal::new(OsWalStorage::for_data_path(path)).commit_checkpoint();
                }
                cp.baseline = TxBaselineKind::IsamWal {
                    owner_lock: acquire_wal_owner_lock(path),
                    mem_wal: vfs_active
                        .then(|| InMemoryWalStorage::new(format!("{}.wal", path.display()))),
                };
            } else if !vfs_active && org == Some(HirFileOrganization::Relative) && file_present {
                cp.baseline = TxBaselineKind::RelativeSlotDelta(RelativeSlotJournal::shared());
            } else if matches!(
                org,
                Some(HirFileOrganization::Sequential | HirFileOrganization::LineSequential)
            ) && matches!(mode, Some(OpenMode::Extend | OpenMode::Output))
            {
                cp.baseline = crate::rt_pal::rt_fs_file_len(path).map_or(
                    TxBaselineKind::AbsentBeforeOpen,
                    TxBaselineKind::TruncateToByteLen,
                );
            } else {
                cp.baseline = crate::rt_pal::rt_fs_read(path).ok().map_or(
                    TxBaselineKind::AbsentBeforeOpen,
                    TxBaselineKind::FullSnapshot,
                );
            }
        }
    }
    cp.dirty = false;
    cp.dirty_file_name = None;
}

/// Flushes open buffers, checkpoints `COBLWAL1` & `RelativeSlotJournal` logs (`O(dirty)`), and releases all active record locks.
fn commit_all_active_connectors() -> i32 {
    commit_enrolled_ws_snapshots();
    let mut first_err_file: Option<String> = None;
    let mut touched_enrolled: Vec<String> = Vec::new();
    with_fileio_state_mut(|st| {
        let vfs_active = crate::wasm_host_abi::is_memory_vfs_mode_active();
        let locks = st.locks.clone();
        let mut path_orgs: BTreeMap<PathBuf, (HirFileOrganization, Option<OpenMode>)> =
            BTreeMap::new();
        for conn in st.connectors.values_mut() {
            if !is_apply_commit_file_allowed(&conn.spec.file_name) {
                continue;
            }
            conn.tx_marked_dirty.set(false);
            let flush_ok = flush_connector_buffers(&mut conn.engine);
            let wal_ok = if let ConnectorEngine::Indexed(isam) = &mut conn.engine {
                isam.file.commit_wal_transaction().is_ok()
            } else {
                true
            };
            if conn.active_mode.is_some() {
                if !flush_ok || !wal_ok {
                    conn.last_code = FileStatusCode::from_kind(FileStatusKind::PermanentError30);
                    if first_err_file.is_none() {
                        first_err_file = Some(conn.spec.file_name.clone());
                    }
                } else {
                    touched_enrolled.push(conn.spec.file_name.clone());
                }
            }
            if conn.pipe.is_none()
                && let Some(p) = &conn.active_path
            {
                locks.release_all_record_locks(p, conn.lock_id);
                path_orgs.insert(p.clone(), (conn.spec.organization, conn.active_mode));
                if resolve_effective_io_override(&conn.spec.file_name, Some(p)).with_rollback
                    != Some(false)
                {
                    st.tx_checkpoints
                        .entry(p.clone())
                        .or_insert_with(|| TxCheckpoint {
                            baseline: TxBaselineKind::AbsentBeforeOpen,
                            dirty: false,
                            dirty_file_name: None,
                            dirty_mode: OpenMode::Io,
                        });
                }
            }
            if let ConnectorEngine::Relative(rel) = &mut conn.engine {
                let _ignored = rel.unlock_records();
            }
        }
        for (p, cp) in &mut st.tx_checkpoints {
            let org_hint = path_orgs.get(p).copied();
            advance_checkpoint_on_commit(p, cp, org_hint, vfs_active);
        }
        for conn in st.connectors.values_mut() {
            if is_apply_commit_file_allowed(&conn.spec.file_name)
                && conn.pipe.is_none()
                && conn.active_mode != Some(OpenMode::Input)
                && let Some(p) = conn.active_path.as_deref()
                && let Some(cp) = st.tx_checkpoints.get(p)
            {
                bind_active_engine_tx_journal(&mut conn.engine, &cp.baseline, p);
            }
        }
    });
    for fname in touched_enrolled {
        propagate_tx_file_status(&fname, *b"00");
    }
    first_err_file.map_or(0, |bad_fname| {
        propagate_tx_file_status(&bad_fname, *b"30");
        30
    })
}

/// Replays `<path>.wal` (or `mem_wal` under `MemoryVfs`) directly onto a closed `COBLISAM` file in `O(dirty_pages)`.
///
/// # Arguments
///
/// * `path` - Physical path of the closed `COBLISAM` file.
/// * `mem_wal` - Optional in-memory WAL storage when freestanding `MemoryVfs` is active.
fn replay_closed_isam_wal(path: &Path, mem_wal: Option<&InMemoryWalStorage>) -> bool {
    let Ok(io) = open_existing_page_io(path, DiskAccessPerm::ReadWrite) else {
        return false;
    };
    let Ok(mut pager) = Pager::open_existing(io) else {
        return false;
    };
    if let Some(mw) = mem_wal {
        let mut wal = WalJournal::new(mw.clone());
        wal.rollback(&mut pager).ok().flatten().is_some()
    } else {
        let mut wal = WalJournal::new(OsWalStorage::for_data_path(path));
        wal.rollback(&mut pager).ok().flatten().is_some()
    }
}

/// Snapshot of a dirty checkpoint's rollback action extracted before mutating `connectors`.
enum RollbackAction {
    /// Unlink newly created file (`OPEN OUTPUT`).
    RemoveNewFile,
    /// Replay `COBLWAL1` undo frames (`O(dirty_pages)`), carrying optional `MemoryVfs` `InMemoryWalStorage`.
    ReplayIsamWal(Option<InMemoryWalStorage>),
    /// Replay `RelativeSlotJournal` slot deltas (`O(dirty_slots)`).
    ReplayRelativeDelta(Arc<Mutex<RelativeSlotJournal>>),
    /// Truncate append-only file back to `len` (`O(1)`).
    TruncateToLen(u64),
    /// Restore pre-truncation full-file byte snapshot.
    RestoreBytes(Vec<u8>),
}

/// Dirty transactional checkpoint entry queued for `ROLLBACK` restoration.
type DirtyRollbackEntry = (PathBuf, RollbackAction, String, OpenMode);

/// Restores a single dirty checkpoint entry, returning `Some(dirty_fname)` if an I/O failure occurred.
///
/// # Arguments
///
/// * `connectors` - Thread connector registry.
/// * `entry` - Dirty checkpoint entry to roll back.
fn apply_single_dirty_rollback(
    connectors: &mut BTreeMap<ConnectorRegistryKey, ManagedConnector>,
    entry: DirtyRollbackEntry,
) -> Option<String> {
    let (path, action, dirty_fname, dirty_mode) = entry;
    let close_active_on_path = |conns: &mut BTreeMap<ConnectorRegistryKey, ManagedConnector>| {
        let mut open_keys: Vec<(ConnectorRegistryKey, OpenMode)> = Vec::new();
        for (k, conn) in conns {
            if let Some(m) = conn.active_mode
                && conn.pipe.is_none()
                && conn.active_path.as_deref() == Some(path.as_path())
            {
                let _ignored = close_engine_only(&mut conn.engine, CloseDisposition::Normal);
                open_keys.push((k.clone(), m));
            }
        }
        open_keys
    };
    let (open_keys, has_restored_file, io_ok) = match action {
        RollbackAction::ReplayIsamWal(mem_wal) => {
            let mut rolled_in_place = false;
            let mut ok = true;
            for conn in connectors.values_mut() {
                if conn.active_mode.is_some()
                    && conn.pipe.is_none()
                    && conn.active_path.as_deref() == Some(path.as_path())
                    && let ConnectorEngine::Indexed(isam) = &mut conn.engine
                {
                    ok &= isam.file.rollback_wal_transaction().is_ok();
                    rolled_in_place = true;
                }
            }
            if !rolled_in_place {
                let _ignored = replay_closed_isam_wal(&path, mem_wal.as_ref());
                if let Some((_, conn)) = connectors
                    .iter_mut()
                    .find(|(_, c)| c.pipe.is_none() && c.spec.file_name == dirty_fname)
                {
                    reopen_engine_after_rollback(&mut conn.engine, &path, dirty_mode);
                    isam_reattach_after_rollback(&mut conn.engine, &path, mem_wal);
                    conn.active_mode = Some(dirty_mode);
                    conn.active_path = Some(path);
                }
            }
            return (!ok).then_some(dirty_fname);
        }
        RollbackAction::RemoveNewFile => {
            let keys = close_active_on_path(connectors);
            let rm_ok = !crate::rt_pal::rt_fs_exists(&path)
                || crate::rt_pal::rt_fs_remove_file(&path).is_ok();
            if !crate::wasm_host_abi::is_memory_vfs_mode_active() {
                let _ignored = OsWalStorage::for_data_path(&path).clear();
            }
            (keys, false, rm_ok)
        }
        RollbackAction::ReplayRelativeDelta(journal) => {
            let keys = close_active_on_path(connectors);
            let rel_ok = journal
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .rollback_on_path(&path)
                .is_ok();
            (keys, crate::rt_pal::rt_fs_is_file(&path), rel_ok)
        }
        RollbackAction::TruncateToLen(len) => {
            let keys = close_active_on_path(connectors);
            let tr_ok = crate::rt_pal::rt_fs_set_len(&path, len).is_ok();
            (keys, true, tr_ok)
        }
        RollbackAction::RestoreBytes(bytes) => {
            let keys = close_active_on_path(connectors);
            let wr_ok = crate::rt_pal::rt_fs_write(&path, &bytes).is_ok();
            (keys, true, wr_ok)
        }
    };
    reopen_connectors_after_non_wal_rollback(
        connectors,
        &path,
        &open_keys,
        has_restored_file,
        &dirty_fname,
        dirty_mode,
    );
    (!io_ok).then_some(dirty_fname)
}

/// Re-attaches live `OsWalStorage` or `InMemoryWalStorage` when a closed `Indexed` connector is reopened by `ROLLBACK`.
///
/// # Arguments
///
/// * `engine` - Reopened [`ConnectorEngine`].
/// * `path` - Physical `COBLISAM` path.
/// * `mem_wal` - Optional in-memory WAL storage when freestanding `MemoryVfs` is active.
fn isam_reattach_after_rollback(
    engine: &mut ConnectorEngine,
    path: &Path,
    mem_wal: Option<InMemoryWalStorage>,
) {
    if let ConnectorEngine::Indexed(isam) = engine {
        let port: Box<dyn WalStoragePort> = if let Some(mw) = mem_wal {
            Box::new(mw)
        } else {
            Box::new(OsWalStorage::for_data_path(path))
        };
        let _ignored = isam
            .file
            .attach_wal_with_mode(port, WalAttachMode::ResumeLiveTransaction);
    }
}

/// Reopens active or dirty-closed non-WAL connectors following `ROLLBACK` restoration.
///
/// # Arguments
///
/// * `connectors` - Thread connector registry.
/// * `path` - Restored file path.
/// * `open_keys` - Connectors that were actively open on `path` prior to rollback.
/// * `has_restored_file` - Whether `path` still exists after rollback.
/// * `dirty_fname` - Logical `file_name` of the connector that dirtied `path`.
/// * `dirty_mode` - [`OpenMode`] under which `path` was dirtied.
fn reopen_connectors_after_non_wal_rollback(
    connectors: &mut BTreeMap<ConnectorRegistryKey, ManagedConnector>,
    path: &Path,
    open_keys: &[(ConnectorRegistryKey, OpenMode)],
    has_restored_file: bool,
    dirty_fname: &str,
    dirty_mode: OpenMode,
) {
    if open_keys.is_empty() {
        if has_restored_file
            && let Some((_, conn)) = connectors
                .iter_mut()
                .find(|(_, c)| c.pipe.is_none() && c.spec.file_name == dirty_fname)
        {
            reopen_engine_after_rollback(&mut conn.engine, path, dirty_mode);
            let reopened_m = if dirty_mode == OpenMode::Output {
                OpenMode::Extend
            } else {
                dirty_mode
            };
            conn.active_mode = Some(reopened_m);
            conn.active_path = Some(path.to_path_buf());
        }
    } else {
        for (k, m) in open_keys {
            let _ignored = connectors
                .get_mut(k)
                .map(|conn| reopen_engine_after_rollback(&mut conn.engine, path, *m));
        }
    }
}

/// Restores dirty transactional files via `COBLWAL1` (`O(dirty_pages)`), `RelativeSlotJournal` (`O(dirty_slots)`), `set_len`, or snapshot.
fn rollback_all_active_connectors() -> i32 {
    rollback_enrolled_ws_snapshots();
    let mut first_err_file: Option<String> = None;
    let mut rolled_ok_files: Vec<String> = Vec::new();
    with_fileio_state_mut(|st| {
        for conn in st.connectors.values() {
            if is_apply_commit_file_allowed(&conn.spec.file_name) {
                conn.tx_marked_dirty.set(false);
            }
        }
        let dirty_paths: Vec<DirtyRollbackEntry> = st
            .tx_checkpoints
            .iter_mut()
            .filter(|(_, cp)| {
                cp.dirty
                    && cp
                        .dirty_file_name
                        .as_deref()
                        .is_none_or(is_apply_commit_file_allowed)
            })
            .map(|(p, cp)| {
                cp.dirty = false;
                let df = cp.dirty_file_name.take().unwrap_or_default();
                let action = match &cp.baseline {
                    TxBaselineKind::AbsentBeforeOpen => RollbackAction::RemoveNewFile,
                    TxBaselineKind::IsamWal { mem_wal, .. } => {
                        RollbackAction::ReplayIsamWal(mem_wal.clone())
                    }
                    TxBaselineKind::RelativeSlotDelta(j) => {
                        RollbackAction::ReplayRelativeDelta(Arc::clone(j))
                    }
                    TxBaselineKind::TruncateToByteLen(len) => RollbackAction::TruncateToLen(*len),
                    TxBaselineKind::FullSnapshot(bytes) => {
                        RollbackAction::RestoreBytes(bytes.clone())
                    }
                };
                (p.clone(), action, df, cp.dirty_mode)
            })
            .collect();

        for entry in dirty_paths {
            let fname_copy = entry.2.clone();
            if let Some(bad_f) = apply_single_dirty_rollback(&mut st.connectors, entry) {
                if first_err_file.is_none() {
                    first_err_file = Some(bad_f);
                }
            } else {
                rolled_ok_files.push(fname_copy);
            }
        }

        let locks = st.locks.clone();
        for conn in st.connectors.values_mut() {
            if !is_apply_commit_file_allowed(&conn.spec.file_name) {
                continue;
            }
            if let Some(p) = &conn.active_path {
                locks.release_all_record_locks(p, conn.lock_id);
                if conn.active_mode != Some(OpenMode::Input)
                    && conn.pipe.is_none()
                    && let Some(cp) = st.tx_checkpoints.get(p)
                {
                    bind_active_engine_tx_journal(&mut conn.engine, &cp.baseline, p);
                }
            }
            match &mut conn.engine {
                ConnectorEngine::Relative(rel) => {
                    let _ignored = rel.unlock_records();
                }
                ConnectorEngine::Indexed(isam) => {
                    isam.file.unlock_records();
                }
                ConnectorEngine::Sequential(_) | ConnectorEngine::LineSequential(_) => {}
            }
        }
    });
    for fname in rolled_ok_files {
        propagate_tx_file_status(&fname, *b"00");
    }
    first_err_file.map_or(0, |bad_fname| {
        propagate_tx_file_status(&bad_fname, *b"30");
        30
    })
}

/// Flushes buffered writes to the OS file descriptor for `engine`, returning `true` on clean flush.
///
/// # Arguments
///
/// * `engine` - Open connector engine.
fn flush_connector_buffers(engine: &mut ConnectorEngine) -> bool {
    match engine {
        ConnectorEngine::Sequential(seq) => seq.sync_flush().is_success(),
        ConnectorEngine::LineSequential(ls) => ls.sync_flush().is_success(),
        ConnectorEngine::Relative(rel) => rel.sync_flush().is_success(),
        ConnectorEngine::Indexed(isam) => isam.file.sync_flush().is_ok(),
    }
}

/// Reopens `engine` on `path` in non-truncating mode matching `mode` after `ROLLBACK` restores disk bytes.
///
/// # Arguments
///
/// * `engine` - Engine closed prior to restoring `path`.
/// * `path` - Restored physical path.
/// * `mode` - Logical [`OpenMode`] active before `ROLLBACK`.
fn reopen_engine_after_rollback(engine: &mut ConnectorEngine, path: &Path, mode: OpenMode) {
    match engine {
        ConnectorEngine::Indexed(isam) => {
            let isam_mode = match mode {
                OpenMode::Input => IsamOpenMode::Input,
                OpenMode::Output => IsamOpenMode::Output,
                OpenMode::Io => IsamOpenMode::Io,
                OpenMode::Extend => IsamOpenMode::Extend,
            };
            let _ignored = isam.file.reopen_after_rollback(isam_mode);
            isam.active_kor = 0;
        }
        ConnectorEngine::Sequential(seq) => {
            let reopen_m = if mode == OpenMode::Output {
                OpenMode::Extend
            } else {
                mode
            };
            let _ignored = seq.open(path, reopen_m);
        }
        ConnectorEngine::LineSequential(ls) => {
            let reopen_m = if mode == OpenMode::Output {
                OpenMode::Extend
            } else {
                mode
            };
            let _ignored = ls.open(path, reopen_m);
        }
        ConnectorEngine::Relative(rel) => {
            let reopen_m = if mode == OpenMode::Output {
                OpenMode::Io
            } else {
                mode
            };
            let _ignored = rel.open(path, reopen_m);
        }
    }
}

/// Executes COBOL `COMMIT`, flushing transactional snapshots and releasing all held record locks.
#[expect(
    unsafe_code,
    reason = "Exported clean-room `COMMIT` (`CBL_OC_COMMIT`) C-ABI runtime entrypoint."
)]
#[unsafe(no_mangle)]
pub extern "C" fn CBL_OC_COMMIT() -> i32 {
    commit_all_active_connectors()
}

/// Executes COBOL `ROLLBACK`, restoring uncommitted transactional writes and releasing all held record locks.
#[expect(
    unsafe_code,
    reason = "Exported clean-room `ROLLBACK` (`CBL_OC_ROLLBACK`) C-ABI runtime entrypoint."
)]
#[unsafe(no_mangle)]
pub extern "C" fn CBL_OC_ROLLBACK() -> i32 {
    rollback_all_active_connectors()
}

/// Activates strict ISO/IEC 1989:2023 `APPLY COMMIT` transactional scoping for the active run unit.
#[expect(
    unsafe_code,
    reason = "Exported clean-room `coblang_rt_tx_begin_apply_scope` C-ABI runtime entrypoint."
)]
#[unsafe(no_mangle)]
pub extern "C" fn coblang_rt_tx_begin_apply_scope() {
    TX_APPLY_SCOPE.with_borrow_mut(|sc| {
        sc.active = true;
    });
}

/// Enrolls a file connector (and optional 2-byte `FILE STATUS` buffer) into the active `APPLY COMMIT` scope.
///
/// # Arguments
///
/// * `name_ptr` - Logical `FD` connector name bytes.
/// * `name_len` - Byte length of `name_ptr`.
/// * `status_ptr` - Optional 2-byte Working-Storage `FILE STATUS` pointer (or null).
///
/// # Safety
///
/// Non-empty `(name_ptr, name_len)` must reference readable bytes; non-null `status_ptr` must reference 2 writable bytes.
#[expect(
    unsafe_code,
    reason = "Exported clean-room `coblang_rt_tx_enroll_file` C-ABI runtime entrypoint."
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_tx_enroll_file(
    name_ptr: *const u8,
    name_len: usize,
    status_ptr: *mut u8,
) {
    // SAFETY: Validated via `read_raw_slice`.
    let Ok(bytes) =
        (unsafe { read_raw_slice(name_ptr, name_len, "coblang_rt_tx_enroll_file", "name_ptr") })
    else {
        return;
    };
    let upper = String::from_utf8_lossy(bytes).trim().to_ascii_uppercase();
    if upper.is_empty() {
        return;
    }
    TX_APPLY_SCOPE.with_borrow_mut(|sc| {
        sc.active = true;
        let _ignored = sc.enrolled_files.insert(upper.clone());
        if !status_ptr.is_null() {
            let _ignored = sc.status_ptrs.insert(upper, status_ptr.expose_provenance());
        }
    });
}

/// Enrolls a level-`01`/`77` Working-Storage data item into `APPLY COMMIT` transactional snapshotting.
///
/// # Arguments
///
/// * `data_ptr` - Live Working-Storage byte pointer.
/// * `byte_len` - Storage byte length of the Working-Storage item.
///
/// # Safety
///
/// When `byte_len > 0` and `data_ptr` is non-null, `(data_ptr, byte_len)` must remain readable and writable for the run unit.
#[expect(
    unsafe_code,
    reason = "Exported clean-room `coblang_rt_tx_enroll_ws` C-ABI runtime entrypoint."
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_tx_enroll_ws(data_ptr: *mut u8, byte_len: usize) {
    if data_ptr.is_null() || byte_len == 0 {
        return;
    }
    let addr = data_ptr.expose_provenance();
    // SAFETY: Caller guarantees `(data_ptr, byte_len)` spans a live Working-Storage item.
    let initial = unsafe { core::slice::from_raw_parts(data_ptr.cast_const(), byte_len) }.to_vec();
    TX_APPLY_SCOPE.with_borrow_mut(|sc| {
        sc.active = true;
        if let Some(existing) = sc.enrolled_ws.iter_mut().find(|e| e.ptr == addr) {
            existing.len = byte_len;
            existing.committed = initial;
        } else {
            sc.enrolled_ws.push(EnrolledWsSnapshot {
                ptr: addr,
                len: byte_len,
                committed: initial,
            });
        }
    });
}

/// Writes a single rendered `REPORT SECTION` line to open file connector `file_name`.
///
/// # Arguments
///
/// * `file_name` - COBOL `FD` connector name.
/// * `line_bytes` - Formatted report line bytes (including any `CODE` prefix, without trailing `\n`).
/// * `adv_kind` - Advancing mode (`2` = `AFTER n LINES`, `4` = `AFTER PAGE`).
/// * `adv_count` - Line advance count when `adv_kind == 2`.
pub(crate) fn write_report_line_to_open_file(
    file_name: &str,
    line_bytes: &[u8],
    adv_kind: u32,
    adv_count: i64,
) {
    with_fileio_state_mut(|st| {
        let Some(conn) = st
            .connectors
            .values_mut()
            .find(|c| c.active_mode.is_some() && c.spec.file_name.eq_ignore_ascii_case(file_name))
        else {
            return;
        };
        let mut payload = line_bytes.to_vec();
        match conn.spec.record_format {
            HirRecordFormat::Fixed => {
                let rec_len = conn.spec.max_record_bytes.max(1) as usize;
                payload.resize(rec_len, b' ');
            }
            HirRecordFormat::Varying => {
                let min_len = conn.spec.min_record_bytes as usize;
                let max_len = conn.spec.max_record_bytes.max(1) as usize;
                if payload.len() < min_len {
                    payload.resize(min_len, b' ');
                } else if payload.len() > max_len {
                    payload.truncate(max_len);
                }
            }
        }
        let eff_adv_kind = if matches!(conn.engine, ConnectorEngine::LineSequential(_))
            && adv_kind == 2
            && adv_count == 1
        {
            0
        } else {
            i32::try_from(adv_kind).unwrap_or(2)
        };
        let mut dummy_rel = -1_i64;
        let mut dummy_lc = -1_i64;
        let mut dummy_eop = false;
        let code = execute_write_on_connector(
            conn,
            &payload,
            ConnectorWriteParams {
                adv_kind: eff_adv_kind,
                adv_count,
                rel_key_in: 0,
            },
            &mut ConnectorWriteOutputs {
                rel_key: &mut dummy_rel,
                linage_counter: &mut dummy_lc,
                end_of_page: &mut dummy_eop,
            },
        );
        conn.last_code = code;
    });
}

/// Emits `libcob: <site>: warning: implicit CLOSE of <file> ('<assign>')` for all open connectors,
/// closes them, and returns `true` unless fatal process exit is suppressed for unit tests.
///
/// # Arguments
///
/// * `site_label` - Source `<file>:<line>` site string.
pub(crate) fn implicit_close_open_files_with_warning(site_label: &str) -> bool {
    with_fileio_state_mut(|st| {
        for conn in st.connectors.values_mut() {
            if conn.active_mode.is_some() {
                let assign_lbl = match &conn.spec.assign {
                    WireAssignKind::Literal(s)
                    | WireAssignKind::ExternalEnv(s)
                    | WireAssignKind::EnvOrLiteral(s) => s.as_str(),
                    WireAssignKind::DynamicBuffer => conn.last_assign_label.as_str(),
                    WireAssignKind::DisplayDevice | WireAssignKind::KeyboardDevice => {
                        conn.spec.file_name.as_str()
                    }
                };
                let prefix = if site_label.is_empty() {
                    String::new()
                } else {
                    format!("{site_label}: ")
                };
                let _ignored = writeln!(
                    HostStderrWriter,
                    "libcob: {prefix}warning: implicit CLOSE of {} ('{assign_lbl}')",
                    conn.spec.file_name
                );
                let _ignored = close_managed_connector(conn, CloseDisposition::Normal, &st.locks);
            }
        }
        let _ignored = HostStderrWriter.flush();
        st.connectors.clear();
        st.active_declaratives.clear();
        st.clear_staging();
        !st.suppress_exit_for_tests
    })
}

/// Returns the actual record byte length staged by the most recent `READ` (`-1` if none).
#[expect(
    unsafe_code,
    reason = "Audited `#[unsafe(no_mangle)]` C-ABI staging getter."
)]
#[unsafe(no_mangle)]
pub extern "C" fn coblang_rt_file_last_rec_len() -> i64 {
    with_fileio_state(|st| st.last_rec_len)
}

/// Returns the 1-based `RELATIVE KEY` staged by the most recent `RELATIVE` `READ`/`WRITE` (`-1` if none).
#[expect(
    unsafe_code,
    reason = "Audited `#[unsafe(no_mangle)]` C-ABI staging getter."
)]
#[unsafe(no_mangle)]
pub extern "C" fn coblang_rt_file_last_rel_key() -> i64 {
    with_fileio_state(|st| st.last_rel_key)
}

/// Returns the 1-based `LINAGE-COUNTER` staged by the most recent `OPEN`/`WRITE` (`-1` if none).
#[expect(
    unsafe_code,
    reason = "Audited `#[unsafe(no_mangle)]` C-ABI staging getter."
)]
#[unsafe(no_mangle)]
pub extern "C" fn coblang_rt_file_last_linage_counter() -> i64 {
    with_fileio_state(|st| st.last_linage_counter)
}

/// Marks declarative `(owner_unit, proc_start)` active; returns `1` if entered or `0` if already active.
///
/// # Arguments
///
/// * `owner_unit` - Defining unit ID of the declarative section.
/// * `proc_start` - Entry `ProcedureId` of the declarative section.
#[expect(
    unsafe_code,
    reason = "Audited `#[unsafe(no_mangle)]` C-ABI declarative guard."
)]
#[unsafe(no_mangle)]
pub extern "C" fn coblang_rt_decl_enter(owner_unit: u32, proc_start: u32) -> i32 {
    with_fileio_state_mut(|st| i32::from(st.active_declaratives.insert((owner_unit, proc_start))))
}

/// Releases the active re-entrancy guard for declarative `(owner_unit, proc_start)`.
///
/// # Arguments
///
/// * `owner_unit` - Defining unit ID of the declarative section.
/// * `proc_start` - Entry `ProcedureId` of the declarative section.
#[expect(
    unsafe_code,
    reason = "Audited `#[unsafe(no_mangle)]` C-ABI declarative guard."
)]
#[unsafe(no_mangle)]
pub extern "C" fn coblang_rt_decl_leave(owner_unit: u32, proc_start: u32) -> i32 {
    with_fileio_state_mut(|st| {
        let _ignored = st.active_declaratives.remove(&(owner_unit, proc_start));
        0
    })
}

/// Configures whether [`coblang_rt_file_fatal_abort`] returns `1` instead of exiting the process (for unit tests).
///
/// # Arguments
///
/// * `suppress` - `true` to return `1` in-process during unit tests; `false` for normal process exit.
pub fn set_suppress_fatal_exit_for_tests(suppress: bool) {
    with_fileio_state_mut(|st| st.suppress_exit_for_tests = suppress);
}

/// Prints a clean fatal unhandled file I/O diagnostic to `stderr` and terminates the run unit (`1`).
///
/// # Arguments
///
/// * `spec_ptr` - Connector wire spec pointer (used as fallback label if `last_fatal` is empty).
/// * `spec_len` - Byte length of `spec_ptr`.
///
/// # Safety
///
/// When `spec_len > 0` and `!spec_ptr.is_null()`, `spec_ptr` must point to `spec_len` readable bytes.
#[expect(unsafe_code, reason = "Audited C-ABI fatal file I/O reporter.")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_file_fatal_abort(spec_ptr: *const u8, spec_len: usize) -> i32 {
    let fallback_name = {
        // SAFETY: Caller guarantees `spec_ptr` is valid for `spec_len` bytes when non-null.
        unsafe {
            read_raw_slice(
                spec_ptr,
                spec_len,
                "coblang_rt_file_fatal_abort",
                "spec_ptr",
            )
        }
    }
    .ok()
    .and_then(|b| decode_file_connector_spec(b).ok())
    .map_or_else(|| String::from("FILE"), |s| s.file_name);

    let (fatal, suppress) = with_fileio_state_mut(|st| {
        let f = st.last_fatal.take().unwrap_or_else(|| FatalFileError {
            file_name: fallback_name,
            code: FileStatusKind::PermanentError30.code(),
            assign_label: String::from("''"),
            verb_name: String::new(),
            extra_line: None,
            has_source_location: false,
        });
        (f, st.suppress_exit_for_tests)
    });
    let _ignored = HostStdoutWriter.flush();
    if let Some(extra) = &fatal.extra_line {
        let _ignored = writeln!(HostStderrWriter, "{extra}");
    }
    let site_opt = if fatal.has_source_location {
        current_armed_io_site()
    } else {
        None
    };
    let loc_prefix = site_opt
        .as_deref()
        .map_or_else(String::new, |s| format!("{s}: "));
    let verb_suffix = if site_opt.is_some() && !fatal.verb_name.is_empty() {
        format!(" on {}", fatal.verb_name)
    } else {
        String::new()
    };
    let desc = fatal_file_status_description(fatal.code);
    let _ignored = writeln!(
        HostStderrWriter,
        "libcob: {loc_prefix}error: {desc} (status = {}{}) for file {} ({}){verb_suffix}",
        char::from(fatal.code.as_bytes().first().copied().unwrap_or(b'3')),
        char::from(fatal.code.as_bytes().get(1).copied().unwrap_or(b'0')),
        fatal.file_name,
        fatal.assign_label,
    );
    let _ignored = implicit_close_open_files_with_warning(site_opt.as_deref().unwrap_or(""));
    let _ignored = HostStderrWriter.flush();
    crate::coblang_rt_prepare_stop_run(1);
    if !suppress {
        crate::exit_process_flushing_coverage(1);
    }
    1
}

/// Formats the active `"<file>:<line>"` from `m13_abi` or `rt.exceptions().exception_location()` when armed.
fn current_armed_io_site() -> Option<String> {
    if let Some(armed) = crate::m13_abi::current_armed_source_and_line() {
        return Some(armed);
    }
    let (m12_src, _) = crate::m12_abi::current_module_source_and_id();
    let src_trim = m12_src.trim();
    let last_loc = with_global_runtime(|rt| rt.exceptions().exception_location().to_owned());
    let line_part = last_loc.rsplit(';').next().unwrap_or("");
    if !last_loc.is_empty()
        && let Ok(line_no) = line_part.trim().parse::<u32>()
        && line_no > 0
        && !src_trim.is_empty()
    {
        return Some(format!("{src_trim}:{line_no}"));
    }
    None
}

/// Maps a 2-byte [`FileStatusCode`] to its standard `GnuCOBOL` runtime error description.
///
/// # Arguments
///
/// * `code` - 2-byte [`FileStatusCode`].
const fn fatal_file_status_description(code: FileStatusCode) -> &'static str {
    match code.as_bytes() {
        b"10" => "end of file",
        b"14" => "relative key out of bounds",
        b"21" => "key out of sequence",
        b"22" => "attempt to write duplicate key",
        b"23" => "record key does not exist",
        b"24" => "key boundary violation",
        b"30" => "permanent file error",
        b"31" => "inconsistent file name",
        b"34" => "boundary violation",
        b"35" => "file does not exist",
        b"37" => "permission denied",
        b"38" => "file is closed with lock",
        b"41" => "file already open",
        b"42" => "file not open",
        b"43" => "read must be executed first",
        b"44" => "record overflow",
        b"46" => "failed to read",
        b"47" => "read/start not allowed",
        b"48" => "write not allowed",
        b"49" => "delete/rewrite not allowed",
        b"61" => "file sharing conflict",
        b"91" => "runtime subsystem unavailable",
        _ => "unknown file error",
    }
}

/// Updates dynamic `LINAGE` parameters on a sequential connector prior to `WRITE` (`SQ208M`).
///
/// # Arguments
///
/// * `spec_ptr` - Serialized [`FileConnectorWireSpec`] pointer.
/// * `spec_len` - Byte length of `spec_ptr`.
/// * `lin_body` - `LINAGE` body line count (`> 0`).
/// * `lin_footing` - `LINAGE` footing line (`<= 0` when omitted).
/// * `lin_top` - `LINAGE` top margin (`>= 0`).
/// * `lin_bottom` - `LINAGE` bottom margin (`>= 0`).
///
/// # Safety
///
/// When `spec_len > 0` and `!spec_ptr.is_null()`, `spec_ptr` must point to `spec_len` readable bytes.
#[expect(
    unsafe_code,
    reason = "Audited C-ABI entrypoint updating dynamic `LINAGE` parameters."
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_file_set_linage(
    spec_ptr: *const u8,
    spec_len: usize,
    lin_body: i64,
    lin_footing: i64,
    lin_top: i64,
    lin_bottom: i64,
) -> i32 {
    if lin_body <= 0 {
        return 0;
    }
    // SAFETY: Validated slice bounds.
    let Ok(spec_bytes) =
        (unsafe { read_raw_slice(spec_ptr, spec_len, "coblang_rt_file_set_linage", "spec_ptr") })
    else {
        return 0;
    };
    with_fileio_state_mut(|st| {
        let Ok((_key, conn)) =
            ensure_connector_registered(&mut st.connectors, &mut st.next_id, &st.locks, spec_bytes)
        else {
            return 0;
        };
        if let ConnectorEngine::Sequential(seq) = &mut conn.engine {
            let body = usize::try_from(lin_body).unwrap_or(1);
            let foot = (lin_footing > 0).then(|| usize::try_from(lin_footing).unwrap_or(1));
            let top = usize::try_from(lin_top.max(0)).unwrap_or(0);
            let bot = usize::try_from(lin_bottom.max(0)).unwrap_or(0);
            if let Ok(params) = LinageParams::try_new(body, foot, top, bot) {
                seq.set_next_linage_params(params);
            }
        }
        0
    })
}

/// Executes COBOL `OPEN` on a file connector and returns a `POST_IO_*` dispatch code.
///
/// # Arguments
///
/// * `spec_ptr` - Serialized [`FileConnectorWireSpec`] pointer.
/// * `spec_len` - Byte length of `spec_ptr`.
/// * `dyn_path_ptr` - Dynamic `ASSIGN TO` variable bytes (ignored unless `WireAssignKind::DynamicBuffer`).
/// * `dyn_path_len` - Byte length of `dyn_path_ptr`.
/// * `mode_code` - `OpenMode` (`0=Input`, `1=Output`, `2=Io`, `3=Extend`).
/// * `opt_code` - `HirOpenOption` (`0=Standard`, `1=NoRewind`, `2=Reversed`, `3=WithLock`, `4=ShareAll`, `5=ShareNo`, `6=ShareRead`).
/// * `lin_body` - `LINAGE` body lines (`<= 0` when no `LINAGE`).
/// * `lin_footing` - `LINAGE` footing (`<= 0` when omitted).
/// * `lin_top` - `LINAGE` top margin (`>= 0`).
/// * `lin_bottom` - `LINAGE` bottom margin (`>= 0`).
/// * `status_ptr` - Optional 2-byte `FILE STATUS` buffer pointer (or null).
/// * `decl_mask` - 5-bit `DECL_MASK_*` bitmask.
///
/// # Safety
///
/// Slice pointers must be valid for their given lengths; non-null `status_ptr` must point to 2 writable bytes.
#[expect(unsafe_code, reason = "Audited C-ABI entrypoint for COBOL `OPEN`.")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_file_open(
    spec_ptr: *const u8,
    spec_len: usize,
    dyn_path_ptr: *const u8,
    dyn_path_len: usize,
    mode_code: i32,
    opt_code: i32,
    lin_body: i64,
    lin_footing: i64,
    lin_top: i64,
    lin_bottom: i64,
    status_ptr: *mut u8,
    decl_mask: i32,
) -> i32 {
    // SAFETY: Validated slice bounds.
    let Ok(spec_bytes) =
        (unsafe { read_raw_slice(spec_ptr, spec_len, "coblang_rt_file_open", "spec_ptr") })
    else {
        return POST_IO_FATAL_ABORT;
    };
    let dyn_opt = if dyn_path_ptr.is_null() {
        None
    } else if dyn_path_len == 0 {
        Some(&[][..])
    } else {
        // SAFETY: Validated non-null `dyn_path_ptr` with `dyn_path_len > 0`.
        Some(unsafe { core::slice::from_raw_parts(dyn_path_ptr, dyn_path_len) })
    };

    let mode = decode_open_mode(mode_code);
    let base_opt = opt_code & 0xFF;
    let retry = coblang_hir::HirFileRetrySpec::decode_abi_bits(opt_code);
    with_fileio_state_mut(|st| {
        st.clear_staging();
        let locks = st.locks.clone();
        let mut out_lc: Option<i64> = None;
        let (key, raw_mf_status, status_code) = {
            let Ok((key, conn)) = ensure_connector_registered(
                &mut st.connectors,
                &mut st.next_id,
                &locks,
                spec_bytes,
            ) else {
                return POST_IO_FATAL_ABORT;
            };
            remember_connector_status_ptr(&conn.spec.file_name, status_ptr);
            if let Some(callfh) = active_callfh_handler() {
                let fh_reg = ensure_connector_fh_reg(&mut st.fh_regs, &key, conn, 0);
                // SAFETY: `fh_reg.fcd_buf` is a pinned 216-byte `FCD3` block and `dyn_opt` spans valid caller bytes.
                let code =
                    unsafe { dispatch_callfh_open(callfh, conn, fh_reg, dyn_opt, mode, base_opt) };
                conn.tx_marked_dirty.set(false);
                conn.last_code = code;
                maybe_trace_open(conn, mode, code);
                (key, None, code)
            } else {
                if let Some(fh_reg) = st.fh_regs.get(&key) {
                    // SAFETY: `fh_reg` holds valid `FCD3` and `KDB` buffers; any modified `FCD-FILENAME-ADDRESS` was set by COBOL `SET ... TO ADDRESS OF ...`.
                    unsafe { sync_fh_reg_before_open(conn, fh_reg) };
                }
                let code = run_with_lock_retry(retry, || {
                    execute_open_on_connector(
                        conn,
                        ConnectorOpenRequest {
                            dyn_opt,
                            mode,
                            opt_code: base_opt,
                            lin_vals: (lin_body, lin_footing, lin_top, lin_bottom),
                        },
                        &locks,
                        &mut st.tx_checkpoints,
                        &mut out_lc,
                    )
                });
                conn.tx_marked_dirty.set(false);
                conn.last_code = code;
                maybe_trace_open(conn, mode, code);
                let raw_mf = if conn.ext.dialect == FileDialectProfile::MicroFocus
                    && !is_status_success(code)
                    && conn.pipe.is_none()
                {
                    mf_open_extended_status(Path::new(&conn.last_assign_label))
                } else {
                    None
                };
                (key, raw_mf, code)
            }
        };
        if let Some(lc) = out_lc {
            st.last_linage_counter = lc;
        }
        if let Some(raw_bytes) = raw_mf_status {
            if !status_ptr.is_null() {
                // SAFETY: Caller guarantees non-null `status_ptr` points to 2 writable bytes.
                let slot: &mut [u8; 2] = unsafe { &mut *status_ptr.cast::<[u8; 2]>() };
                *slot = raw_bytes;
            }
        } else {
            // SAFETY: Caller guarantees non-null `status_ptr` points to 2 writable bytes.
            unsafe { store_status_if_present(status_ptr, status_code) };
        }
        if base_opt == 7 && !is_status_success(status_code) {
            let fname = st
                .connectors
                .get(&key)
                .map_or("", |c| c.spec.file_name.as_str());
            crate::m13_abi::note_io_exception(*status_code.as_bytes(), fname);
            return select_matching_declarative_rc(decl_mask, Some(mode))
                .unwrap_or(POST_IO_FIRE_AT_END);
        }
        finalize_post_io(
            st,
            &key,
            status_code,
            Some(mode),
            PostIoDispatchSpec::plain(status_ptr, decl_mask),
        )
    })
}

/// Executes COBOL `CLOSE` on a file connector and returns a `POST_IO_*` dispatch code.
///
/// # Arguments
///
/// * `spec_ptr` - Serialized [`FileConnectorWireSpec`] pointer.
/// * `spec_len` - Byte length of `spec_ptr`.
/// * `disp_code` - `HirCloseDisposition` (`0=Standard`, `1=WithLock`, `2=WithNoRewind`, `3=ReelUnit`, `4=ReelUnitForRemoval`).
/// * `status_ptr` - Optional 2-byte `FILE STATUS` buffer pointer (or null).
/// * `decl_mask` - 5-bit `DECL_MASK_*` bitmask.
///
/// # Safety
///
/// `spec_ptr` must point to `spec_len` readable bytes; non-null `status_ptr` must point to 2 writable bytes.
#[expect(unsafe_code, reason = "Audited C-ABI entrypoint for COBOL `CLOSE`.")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_file_close(
    spec_ptr: *const u8,
    spec_len: usize,
    disp_code: i32,
    status_ptr: *mut u8,
    decl_mask: i32,
) -> i32 {
    // SAFETY: Validated slice bounds.
    let Ok(spec_bytes) =
        (unsafe { read_raw_slice(spec_ptr, spec_len, "coblang_rt_file_close", "spec_ptr") })
    else {
        return POST_IO_FATAL_ABORT;
    };
    let disp = decode_close_disp(disp_code);

    with_fileio_state_mut(|st| {
        st.clear_staging();
        let locks = st.locks.clone();
        let (key, prior_mode, status_code) = {
            let Ok((key, conn)) = ensure_connector_registered(
                &mut st.connectors,
                &mut st.next_id,
                &locks,
                spec_bytes,
            ) else {
                return POST_IO_FATAL_ABORT;
            };
            remember_connector_status_ptr(&conn.spec.file_name, status_ptr);
            let pm = conn.active_mode;
            let trace_on = is_connector_trace_enabled(conn);
            let code = if let Some(callfh) = active_callfh_handler() {
                let fh_reg = ensure_connector_fh_reg(&mut st.fh_regs, &key, conn, 0);
                // SAFETY: `fh_reg.fcd_buf` is a pinned 216-byte `FCD3` block.
                unsafe { dispatch_callfh_close(callfh, conn, fh_reg, disp, disp_code) }
            } else {
                close_managed_connector(conn, disp, &locks)
            };
            conn.last_code = code;
            if trace_on && (pm.is_some() || active_callfh_handler().is_none()) {
                emit_io_trace(&IoTraceEvent {
                    op_label: "CLOSE",
                    file_name: &conn.spec.file_name,
                    open_target: None,
                    status: code,
                    record: None,
                    key_info: IoTraceKeyInfo::None,
                });
            }
            (key, pm, code)
        };
        // SAFETY: Caller guarantees non-null `status_ptr` points to 2 writable bytes.
        unsafe { store_status_if_present(status_ptr, status_code) };
        finalize_post_io(
            st,
            &key,
            status_code,
            prior_mode,
            PostIoDispatchSpec::plain(status_ptr, decl_mask),
        )
    })
}

/// Executes COBOL `READ` (sequential `NEXT`/`PREVIOUS` or random by key) and returns a `POST_IO_*` dispatch code.
///
/// # Arguments
///
/// * `spec_ptr` - Serialized [`FileConnectorWireSpec`] pointer.
/// * `spec_len` - Byte length of `spec_ptr`.
/// * `rec_ptr` - Mutable `FD` record area pointer.
/// * `rec_max_len` - Byte size of `rec_ptr`.
/// * `read_kind` - `0 = SequentialNext`, `1 = SequentialPrevious`, `2 = Random`.
/// * `key_idx` - Key index (`0 = primary/relative`, `1.. = alternate`).
/// * `key_ptr` - Optional explicit key bytes pointer (or null to extract key from `rec_ptr`).
/// * `key_len` - Byte length of `key_ptr`.
/// * `rel_key_in` - Current 1-based `RELATIVE KEY` value (used for random relative `READ`).
/// * `lock_code` - `HirReadLockPolicy` (`0=Default`, `1=WithLock`, `2=WithKeptLock`, `3=WithNoLock`, `4=IgnoreLock`).
/// * `inline_flags` - Bitmask of [`INLINE_FLAG_HAS_ON`] and [`INLINE_FLAG_HAS_NOT_ON`].
/// * `status_ptr` - Optional 2-byte `FILE STATUS` buffer pointer (or null).
/// * `decl_mask` - 5-bit `DECL_MASK_*` bitmask.
///
/// # Safety
///
/// Non-null pointers must be valid for their corresponding byte lengths.
#[expect(unsafe_code, reason = "Audited C-ABI entrypoint for COBOL `READ`.")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_file_read(
    spec_ptr: *const u8,
    spec_len: usize,
    rec_ptr: *mut u8,
    rec_max_len: usize,
    read_kind: i32,
    key_idx: i32,
    key_ptr: *const u8,
    key_len: usize,
    rel_key_in: i64,
    lock_code: i32,
    inline_flags: i32,
    status_ptr: *mut u8,
    decl_mask: i32,
) -> i32 {
    if rec_max_len > 0 && rec_ptr.is_null() {
        return POST_IO_FATAL_ABORT;
    }
    // SAFETY: Validated slice bounds.
    let Ok(spec_bytes) =
        (unsafe { read_raw_slice(spec_ptr, spec_len, "coblang_rt_file_read", "spec_ptr") })
    else {
        return POST_IO_FATAL_ABORT;
    };
    let explicit_key = if !key_ptr.is_null() && key_len > 0 {
        // SAFETY: Validated non-null `key_ptr` with `key_len > 0`.
        Some(unsafe { core::slice::from_raw_parts(key_ptr, key_len) }.to_vec())
    } else {
        None
    };
    let rec_buf = if rec_max_len > 0 {
        // SAFETY: Validated non-null `rec_ptr` for `rec_max_len` writable bytes above.
        unsafe { core::slice::from_raw_parts_mut(rec_ptr, rec_max_len) }
    } else {
        &mut []
    };

    let raw_lock = lock_code & 0xFF;
    let retry = coblang_hir::HirFileRetrySpec::decode_abi_bits(lock_code);
    with_fileio_state_mut(|st| {
        st.clear_staging();
        let locks = st.locks.clone();
        let mut staged_len = -1_i64;
        let mut staged_rel = -1_i64;
        let (key, cur_mode, status_code) = {
            let Ok((key, conn)) = ensure_connector_registered(
                &mut st.connectors,
                &mut st.next_id,
                &locks,
                spec_bytes,
            ) else {
                return POST_IO_FATAL_ABORT;
            };
            remember_connector_status_ptr(&conn.spec.file_name, status_ptr);
            let resolved_kidx = u16::try_from(key_idx.max(0)).unwrap_or(0);
            let code = if let Some(callfh) = active_callfh_handler() {
                let fh_reg = ensure_connector_fh_reg(
                    &mut st.fh_regs,
                    &key,
                    conn,
                    rec_buf.as_mut_ptr() as usize as u64,
                );
                // SAFETY: `fh_reg.fcd_buf` is a pinned `FCD3` block and `rec_buf` is valid for `rec_max_len` bytes.
                unsafe {
                    dispatch_callfh_read(
                        callfh,
                        conn,
                        fh_reg,
                        rec_buf,
                        ConnectorReadParams {
                            read_kind,
                            key_idx: resolved_kidx,
                            explicit_key: explicit_key.as_deref(),
                            rel_key_in,
                        },
                        &mut ConnectorReadOutputs {
                            rec_len: &mut staged_len,
                            rel_key: &mut staged_rel,
                        },
                    )
                }
            } else {
                dispatch_native_connector_read(
                    conn,
                    &locks,
                    rec_buf,
                    (read_kind, resolved_kidx, raw_lock, retry),
                    (explicit_key.as_deref(), rel_key_in),
                    (&mut staged_len, &mut staged_rel),
                )
            };
            conn.last_code = code;
            maybe_trace_read(
                conn,
                read_kind,
                resolved_kidx,
                explicit_key.as_deref(),
                rec_buf,
                (staged_len, rel_key_in, staged_rel),
                code,
            );
            (key, conn.active_mode, code)
        };
        st.last_rec_len = staged_len;
        st.last_rel_key = staged_rel;
        // SAFETY: Caller guarantees non-null `status_ptr` points to 2 writable bytes.
        unsafe { store_status_if_present(status_ptr, status_code) };
        let verb_flavor = if read_kind == 2 { 2 } else { 1 };
        finalize_post_io(
            st,
            &key,
            status_code,
            cur_mode,
            PostIoDispatchSpec::with_handlers(verb_flavor, inline_flags, status_ptr, decl_mask),
        )
    })
}

/// Dispatches a non-EXTFH `READ` (including `ADVANCING ON LOCK` and `RETRY`) on `conn`.
///
/// # Arguments
///
/// * `conn` - Active [`ManagedConnector`].
/// * `locks` - Shared [`FileLockRegistry`].
/// * `rec_buf` - Destination record buffer.
/// * `mode_args` - Tuple `(read_kind, resolved_kidx, raw_lock, retry)`.
/// * `key_args` - Tuple `(explicit_key, rel_key_in)`.
/// * `staged_outs` - Mutable output pair `(staged_len, staged_rel)`.
fn dispatch_native_connector_read(
    conn: &mut ManagedConnector,
    locks: &FileLockRegistry,
    rec_buf: &mut [u8],
    mode_args: (i32, u16, i32, coblang_hir::HirFileRetrySpec),
    key_args: (Option<&[u8]>, i64),
    staged_outs: (&mut i64, &mut i64),
) -> FileStatusCode {
    let (read_kind, resolved_kidx, raw_lock, retry) = mode_args;
    let (explicit_key, rel_key_in) = key_args;
    let (staged_len, staged_rel) = staged_outs;
    if raw_lock == 5 && read_kind != 2 {
        return execute_advancing_on_lock_read(
            conn, locks, rec_buf, read_kind, staged_len, staged_rel,
        );
    }
    let eff_lock = if raw_lock == 0
        && matches!(conn.engine, ConnectorEngine::Relative(_))
        && conn.spec.lock_mode != HirFileLockMode::Automatic
    {
        ReadLockPolicy::WithNoLock
    } else {
        decode_read_lock(raw_lock)
    };
    run_with_lock_retry(retry, || {
        execute_read_on_connector(
            conn,
            rec_buf,
            ConnectorReadParams {
                read_kind,
                key_idx: resolved_kidx,
                explicit_key,
                rel_key_in,
            },
            eff_lock,
            &mut ConnectorReadOutputs {
                rec_len: staged_len,
                rel_key: staged_rel,
            },
        )
    })
}

/// Executes COBOL `WRITE` and returns a `POST_IO_*` dispatch code.
///
/// # Arguments
///
/// * `spec_ptr` - Serialized [`FileConnectorWireSpec`] pointer.
/// * `spec_len` - Byte length of `spec_ptr`.
/// * `rec_ptr` - Source `FD` record buffer pointer.
/// * `rec_len` - Active record byte length to write.
/// * `adv_kind` - `0=Default`, `1=BeforeLines`, `2=AfterLines`, `3=BeforePage`, `4=AfterPage`.
/// * `adv_count` - Line count when `adv_kind` is `1` or `2`.
/// * `rel_key_in` - Current 1-based `RELATIVE KEY` value (for random/dynamic relative `WRITE`).
/// * `handler_kind` - `0=None`, `1=EndOfPage`, `2=InvalidKey`.
/// * `inline_flags` - Bitmask of [`INLINE_FLAG_HAS_ON`] and [`INLINE_FLAG_HAS_NOT_ON`].
/// * `status_ptr` - Optional 2-byte `FILE STATUS` buffer pointer (or null).
/// * `decl_mask` - 5-bit `DECL_MASK_*` bitmask.
///
/// # Safety
///
/// Non-null pointers must be valid for their corresponding byte lengths.
#[expect(unsafe_code, reason = "Audited C-ABI entrypoint for COBOL `WRITE`.")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_file_write(
    spec_ptr: *const u8,
    spec_len: usize,
    rec_ptr: *const u8,
    rec_len: usize,
    adv_kind: i32,
    adv_count: i64,
    rel_key_in: i64,
    handler_kind: i32,
    inline_flags: i32,
    status_ptr: *mut u8,
    decl_mask: i32,
) -> i32 {
    // SAFETY: Validated slice bounds.
    let Ok(spec_bytes) =
        (unsafe { read_raw_slice(spec_ptr, spec_len, "coblang_rt_file_write", "spec_ptr") })
    else {
        return POST_IO_FATAL_ABORT;
    };
    // SAFETY: Validated slice bounds.
    let Ok(rec_slice) =
        (unsafe { read_raw_slice(rec_ptr, rec_len, "coblang_rt_file_write", "rec_ptr") })
    else {
        return POST_IO_FATAL_ABORT;
    };

    with_fileio_state_mut(|st| {
        st.clear_staging();
        let mut staged_rel = -1_i64;
        let mut staged_lc = -1_i64;
        let mut reached_eop = false;
        let (key, cur_mode, status_code) = {
            let Ok((key, conn)) = ensure_connector_registered(
                &mut st.connectors,
                &mut st.next_id,
                &st.locks,
                spec_bytes,
            ) else {
                return POST_IO_FATAL_ABORT;
            };
            let code = if let Some(callfh) = active_callfh_handler() {
                let fh_reg = ensure_connector_fh_reg(
                    &mut st.fh_regs,
                    &key,
                    conn,
                    rec_slice.as_ptr() as usize as u64,
                );
                // SAFETY: `fh_reg.fcd_buf` is a pinned `FCD3` block and `rec_slice` is valid for `rec_len` bytes.
                unsafe {
                    dispatch_callfh_write(
                        callfh,
                        conn,
                        fh_reg,
                        rec_slice,
                        ConnectorWriteParams {
                            adv_kind,
                            adv_count,
                            rel_key_in,
                        },
                        &mut staged_rel,
                    )
                }
            } else {
                execute_write_on_connector(
                    conn,
                    rec_slice,
                    ConnectorWriteParams {
                        adv_kind,
                        adv_count,
                        rel_key_in,
                    },
                    &mut ConnectorWriteOutputs {
                        rel_key: &mut staged_rel,
                        linage_counter: &mut staged_lc,
                        end_of_page: &mut reached_eop,
                    },
                )
            };
            conn.last_code = code;
            maybe_trace_write(conn, rec_slice, rel_key_in, staged_rel, code);
            if is_status_success(code) {
                mark_tx_connector_dirty(&mut st.tx_checkpoints, conn);
            }
            (key, conn.active_mode, code)
        };
        st.last_rel_key = staged_rel;
        st.last_linage_counter = staged_lc;
        // SAFETY: Caller guarantees non-null `status_ptr` points to 2 writable bytes.
        unsafe { store_status_if_present(status_ptr, status_code) };
        let verb_flavor = match handler_kind {
            1 => 3,
            2 => 2,
            _ => 0,
        };
        finalize_post_io(
            st,
            &key,
            status_code,
            cur_mode,
            PostIoDispatchSpec {
                reached_eop,
                ..PostIoDispatchSpec::with_handlers(
                    verb_flavor,
                    inline_flags,
                    status_ptr,
                    decl_mask,
                )
            },
        )
    })
}

/// Executes COBOL `REWRITE` and returns a `POST_IO_*` dispatch code.
///
/// # Arguments
///
/// * `spec_ptr` - Serialized [`FileConnectorWireSpec`] pointer.
/// * `spec_len` - Byte length of `spec_ptr`.
/// * `rec_ptr` - Replacement `FD` record buffer pointer.
/// * `rec_len` - Active record byte length.
/// * `rel_key_in` - Current 1-based `RELATIVE KEY` value (for random/dynamic relative `REWRITE`).
/// * `inline_flags` - Bitmask of [`INLINE_FLAG_HAS_ON`] and [`INLINE_FLAG_HAS_NOT_ON`].
/// * `status_ptr` - Optional 2-byte `FILE STATUS` buffer pointer (or null).
/// * `decl_mask` - 5-bit `DECL_MASK_*` bitmask.
///
/// # Safety
///
/// Non-null pointers must be valid for their corresponding byte lengths.
#[expect(unsafe_code, reason = "Audited C-ABI entrypoint for COBOL `REWRITE`.")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_file_rewrite(
    spec_ptr: *const u8,
    spec_len: usize,
    rec_ptr: *const u8,
    rec_len: usize,
    rel_key_in: i64,
    inline_flags: i32,
    status_ptr: *mut u8,
    decl_mask: i32,
) -> i32 {
    // SAFETY: Validated slice bounds.
    let Ok(spec_bytes) =
        (unsafe { read_raw_slice(spec_ptr, spec_len, "coblang_rt_file_rewrite", "spec_ptr") })
    else {
        return POST_IO_FATAL_ABORT;
    };
    // SAFETY: Validated slice bounds.
    let Ok(rec_slice) =
        (unsafe { read_raw_slice(rec_ptr, rec_len, "coblang_rt_file_rewrite", "rec_ptr") })
    else {
        return POST_IO_FATAL_ABORT;
    };

    let base_inl = inline_flags & 0x3;
    let rw_with_no_lock = (inline_flags & 0x4) != 0;
    let retry = coblang_hir::HirFileRetrySpec::decode_abi_bits(inline_flags);
    with_fileio_state_mut(|st| {
        st.clear_staging();
        let locks = st.locks.clone();
        let (key, cur_mode, status_code) = {
            let Ok((key, conn)) = ensure_connector_registered(
                &mut st.connectors,
                &mut st.next_id,
                &locks,
                spec_bytes,
            ) else {
                return POST_IO_FATAL_ABORT;
            };
            remember_connector_status_ptr(&conn.spec.file_name, status_ptr);
            let code = if let Some(callfh) = active_callfh_handler() {
                let fh_reg = ensure_connector_fh_reg(
                    &mut st.fh_regs,
                    &key,
                    conn,
                    rec_slice.as_ptr() as usize as u64,
                );
                // SAFETY: `fh_reg.fcd_buf` is a pinned `FCD3` block and `rec_slice` is valid.
                unsafe { dispatch_callfh_rewrite(callfh, fh_reg, rec_slice, rel_key_in) }
            } else {
                let c = run_with_lock_retry(retry, || {
                    execute_rewrite_on_connector(conn, rec_slice, rel_key_in)
                });
                if rw_with_no_lock && is_status_success(c) {
                    release_rewrite_record_lock(conn, &locks, rec_slice, rel_key_in);
                }
                c
            };
            conn.last_code = code;
            maybe_trace_rewrite(conn, rec_slice, rel_key_in, code);
            if is_status_success(code) {
                mark_tx_connector_dirty(&mut st.tx_checkpoints, conn);
            }
            (key, conn.active_mode, code)
        };
        // SAFETY: Caller guarantees non-null `status_ptr` points to 2 writable bytes.
        unsafe { store_status_if_present(status_ptr, status_code) };
        finalize_post_io(
            st,
            &key,
            status_code,
            cur_mode,
            PostIoDispatchSpec::with_handlers(2, base_inl, status_ptr, decl_mask),
        )
    })
}

/// Executes COBOL `DELETE file [RECORD]` and returns a `POST_IO_*` dispatch code.
///
/// # Arguments
///
/// * `spec_ptr` - Serialized [`FileConnectorWireSpec`] pointer.
/// * `spec_len` - Byte length of `spec_ptr`.
/// * `rec_ptr` - Current `FD` record buffer pointer (carries primary key for random ISAM `DELETE`).
/// * `rec_max_len` - Byte length of `rec_ptr`.
/// * `rel_key_in` - Current 1-based `RELATIVE KEY` value.
/// * `inline_flags` - Bitmask of [`INLINE_FLAG_HAS_ON`] and [`INLINE_FLAG_HAS_NOT_ON`].
/// * `status_ptr` - Optional 2-byte `FILE STATUS` buffer pointer (or null).
/// * `decl_mask` - 5-bit `DECL_MASK_*` bitmask.
///
/// # Safety
///
/// Non-null pointers must be valid for their corresponding byte lengths.
#[expect(unsafe_code, reason = "Audited C-ABI entrypoint for COBOL `DELETE`.")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_file_delete(
    spec_ptr: *const u8,
    spec_len: usize,
    rec_ptr: *const u8,
    rec_max_len: usize,
    rel_key_in: i64,
    inline_flags: i32,
    status_ptr: *mut u8,
    decl_mask: i32,
) -> i32 {
    // SAFETY: Validated slice bounds.
    let Ok(spec_bytes) =
        (unsafe { read_raw_slice(spec_ptr, spec_len, "coblang_rt_file_delete", "spec_ptr") })
    else {
        return POST_IO_FATAL_ABORT;
    };
    // SAFETY: Validated slice bounds.
    let rec_slice =
        (unsafe { read_raw_slice(rec_ptr, rec_max_len, "coblang_rt_file_delete", "rec_ptr") })
            .unwrap_or(&[]);

    with_fileio_state_mut(|st| {
        st.clear_staging();
        let (key, cur_mode, status_code) = {
            let Ok((key, conn)) = ensure_connector_registered(
                &mut st.connectors,
                &mut st.next_id,
                &st.locks,
                spec_bytes,
            ) else {
                return POST_IO_FATAL_ABORT;
            };
            let code = if let Some(callfh) = active_callfh_handler() {
                let fh_reg = ensure_connector_fh_reg(
                    &mut st.fh_regs,
                    &key,
                    conn,
                    rec_slice.as_ptr() as usize as u64,
                );
                // SAFETY: `fh_reg.fcd_buf` is a pinned `FCD3` block and `rec_slice` is valid.
                unsafe { dispatch_callfh_delete(callfh, fh_reg, rec_slice, rel_key_in) }
            } else {
                execute_delete_on_connector(conn, rec_slice, rel_key_in)
            };
            conn.last_code = code;
            maybe_trace_delete(conn, rec_slice, rel_key_in, code);
            if is_status_success(code) {
                mark_tx_connector_dirty(&mut st.tx_checkpoints, conn);
            }
            (key, conn.active_mode, code)
        };
        // SAFETY: Caller guarantees non-null `status_ptr` points to 2 writable bytes.
        unsafe { store_status_if_present(status_ptr, status_code) };
        finalize_post_io(
            st,
            &key,
            status_code,
            cur_mode,
            PostIoDispatchSpec::with_handlers(2, inline_flags, status_ptr, decl_mask),
        )
    })
}

/// Executes ISO 2023 / `GnuCOBOL` `DELETE FILE file` physical deletion and returns a `POST_IO_*` dispatch code.
///
/// # Arguments
///
/// * `spec_ptr` - Serialized [`FileConnectorWireSpec`] pointer.
/// * `spec_len` - Byte length of `spec_ptr`.
/// * `dyn_path_ptr` - Optional dynamic `ASSIGN TO` variable bytes.
/// * `dyn_path_len` - Byte length of `dyn_path_ptr`.
/// * `inline_flags` - Bitmask of [`INLINE_FLAG_HAS_ON`] and [`INLINE_FLAG_HAS_NOT_ON`].
/// * `status_ptr` - Optional 2-byte `FILE STATUS` buffer pointer (or null).
/// * `decl_mask` - 5-bit `DECL_MASK_*` bitmask.
///
/// # Safety
///
/// Non-null pointers must be valid for their corresponding byte lengths.
#[expect(
    unsafe_code,
    reason = "Audited C-ABI entrypoint for COBOL `DELETE FILE`."
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_file_delete_physical(
    spec_ptr: *const u8,
    spec_len: usize,
    dyn_path_ptr: *const u8,
    dyn_path_len: usize,
    inline_flags: i32,
    status_ptr: *mut u8,
    decl_mask: i32,
) -> i32 {
    // SAFETY: Validated slice bounds.
    let Ok(spec_bytes) = (unsafe {
        read_raw_slice(
            spec_ptr,
            spec_len,
            "coblang_rt_file_delete_physical",
            "spec_ptr",
        )
    }) else {
        return POST_IO_FATAL_ABORT;
    };
    let dyn_opt = if dyn_path_ptr.is_null() {
        None
    } else if dyn_path_len == 0 {
        Some(&[][..])
    } else {
        // SAFETY: Validated non-null `dyn_path_ptr` with `dyn_path_len > 0`.
        Some(unsafe { core::slice::from_raw_parts(dyn_path_ptr, dyn_path_len) })
    };

    with_fileio_state_mut(|st| {
        st.clear_staging();
        let locks = st.locks.clone();
        let (key, cur_mode, raw_status_bytes, status_code) = {
            let Ok((key, conn)) = ensure_connector_registered(
                &mut st.connectors,
                &mut st.next_id,
                &locks,
                spec_bytes,
            ) else {
                return POST_IO_FATAL_ABORT;
            };
            remember_connector_status_ptr(&conn.spec.file_name, status_ptr);
            let (raw_bytes, code) = if let Some(callfh) = active_callfh_handler() {
                let fh_reg = ensure_connector_fh_reg(&mut st.fh_regs, &key, conn, 0);
                // SAFETY: `fh_reg.fcd_buf` is a pinned `FCD3` block and `dyn_opt` spans valid caller bytes.
                unsafe { dispatch_callfh_delete_file(callfh, conn, fh_reg, dyn_opt) }
            } else {
                execute_delete_physical(conn, dyn_opt, &locks, &st.tx_checkpoints)
            };
            conn.last_code = code;
            (key, conn.active_mode, raw_bytes, code)
        };
        if !status_ptr.is_null() {
            // SAFETY: Caller guarantees non-null `status_ptr` points to 2 writable bytes.
            let slot: &mut [u8; 2] = unsafe { &mut *status_ptr.cast::<[u8; 2]>() };
            *slot = raw_status_bytes;
        }
        let verb_flavor = if (inline_flags & INLINE_FLAG_HAS_ON) != 0 {
            4
        } else {
            2
        };
        finalize_post_io(
            st,
            &key,
            status_code,
            cur_mode,
            PostIoDispatchSpec::with_handlers(verb_flavor, inline_flags, status_ptr, decl_mask),
        )
    })
}

/// Executes COBOL `START` (`FIRST`, `LAST`, or `KEY IS rel_op key`) and returns a `POST_IO_*` dispatch code.
///
/// # Arguments
///
/// * `spec_ptr` - Serialized [`FileConnectorWireSpec`] pointer.
/// * `spec_len` - Byte length of `spec_ptr`.
/// * `rec_ptr` - `FD` record buffer pointer (fallback key extraction source).
/// * `rec_max_len` - Byte length of `rec_ptr`.
/// * `start_kind` - `0=Equal`, `1=Greater`, `2=GreaterOrEqual`, `3=Less`, `4=LessOrEqual`, `5=First`, `6=Last`.
/// * `key_idx` - Key index (`0=primary/relative`, `1..=alternate`).
/// * `key_ptr` - Optional explicit key prefix pointer (or null).
/// * `key_len` - Byte length of `key_ptr` (partial key prefix length).
/// * `rel_key_in` - Current 1-based `RELATIVE KEY` value.
/// * `inline_flags` - Bitmask of [`INLINE_FLAG_HAS_ON`] and [`INLINE_FLAG_HAS_NOT_ON`].
/// * `status_ptr` - Optional 2-byte `FILE STATUS` buffer pointer (or null).
/// * `decl_mask` - 5-bit `DECL_MASK_*` bitmask.
///
/// # Safety
///
/// Non-null pointers must be valid for their corresponding byte lengths.
#[expect(unsafe_code, reason = "Audited C-ABI entrypoint for COBOL `START`.")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_file_start(
    spec_ptr: *const u8,
    spec_len: usize,
    rec_ptr: *const u8,
    rec_max_len: usize,
    start_kind: i32,
    key_idx: i32,
    key_ptr: *const u8,
    key_len: usize,
    rel_key_in: i64,
    inline_flags: i32,
    status_ptr: *mut u8,
    decl_mask: i32,
) -> i32 {
    // SAFETY: Validated slice bounds.
    let Ok(spec_bytes) =
        (unsafe { read_raw_slice(spec_ptr, spec_len, "coblang_rt_file_start", "spec_ptr") })
    else {
        return POST_IO_FATAL_ABORT;
    };
    // SAFETY: Validated slice bounds.
    let rec_slice =
        (unsafe { read_raw_slice(rec_ptr, rec_max_len, "coblang_rt_file_start", "rec_ptr") })
            .unwrap_or(&[]);
    let explicit_key = if !key_ptr.is_null() && key_len > 0 {
        // SAFETY: Validated non-null `key_ptr`.
        Some(unsafe { core::slice::from_raw_parts(key_ptr, key_len) })
    } else {
        None
    };

    with_fileio_state_mut(|st| {
        st.clear_staging();
        let mut staged_rel = -1_i64;
        let (key, cur_mode, status_code) = {
            let Ok((key, conn)) = ensure_connector_registered(
                &mut st.connectors,
                &mut st.next_id,
                &st.locks,
                spec_bytes,
            ) else {
                return POST_IO_FATAL_ABORT;
            };
            let resolved_kidx = u16::try_from(key_idx.max(0)).unwrap_or(0);
            let code = if let Some(callfh) = active_callfh_handler() {
                let fh_reg = ensure_connector_fh_reg(
                    &mut st.fh_regs,
                    &key,
                    conn,
                    rec_slice.as_ptr() as usize as u64,
                );
                // SAFETY: `fh_reg.fcd_buf` is a pinned `FCD3` block and `rec_slice` / `explicit_key` are valid.
                unsafe {
                    dispatch_callfh_start(
                        callfh,
                        conn,
                        fh_reg,
                        rec_slice,
                        CallfhStartParams {
                            start_kind,
                            key_idx: resolved_kidx,
                            explicit_key,
                            key_len,
                            rel_key_in,
                        },
                        &mut staged_rel,
                    )
                }
            } else {
                let c = execute_start_on_connector(
                    conn,
                    rec_slice,
                    start_kind,
                    resolved_kidx,
                    explicit_key,
                    key_len,
                    rel_key_in,
                );
                if is_status_success(c)
                    && let ConnectorEngine::Relative(rel) = &conn.engine
                {
                    let pos_slot = rel.positioned_slot().unwrap_or(0);
                    staged_rel = i64::try_from(pos_slot).unwrap_or(-1);
                }
                c
            };
            conn.last_code = code;
            maybe_trace_start(
                conn,
                resolved_kidx,
                explicit_key,
                key_len,
                rec_slice,
                rel_key_in,
                code,
            );
            (key, conn.active_mode, code)
        };
        st.last_rel_key = staged_rel;
        // SAFETY: Caller guarantees non-null `status_ptr` points to 2 writable bytes.
        unsafe { store_status_if_present(status_ptr, status_code) };
        finalize_post_io(
            st,
            &key,
            status_code,
            cur_mode,
            PostIoDispatchSpec::with_handlers(2, inline_flags, status_ptr, decl_mask),
        )
    })
}

/// Executes COBOL `UNLOCK file` and returns a `POST_IO_*` dispatch code.
///
/// # Arguments
///
/// * `spec_ptr` - Serialized [`FileConnectorWireSpec`] pointer.
/// * `spec_len` - Byte length of `spec_ptr`.
/// * `status_ptr` - Optional 2-byte `FILE STATUS` buffer pointer (or null).
/// * `decl_mask` - 5-bit `DECL_MASK_*` bitmask.
///
/// # Safety
///
/// `spec_ptr` must point to `spec_len` readable bytes; non-null `status_ptr` must point to 2 writable bytes.
#[expect(unsafe_code, reason = "Audited C-ABI entrypoint for COBOL `UNLOCK`.")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_file_unlock(
    spec_ptr: *const u8,
    spec_len: usize,
    status_ptr: *mut u8,
    decl_mask: i32,
) -> i32 {
    // SAFETY: Validated slice bounds.
    let Ok(spec_bytes) =
        (unsafe { read_raw_slice(spec_ptr, spec_len, "coblang_rt_file_unlock", "spec_ptr") })
    else {
        return POST_IO_FATAL_ABORT;
    };

    with_fileio_state_mut(|st| {
        st.clear_staging();
        let locks = st.locks.clone();
        let (key, cur_mode, status_code) = {
            let Ok((key, conn)) = ensure_connector_registered(
                &mut st.connectors,
                &mut st.next_id,
                &locks,
                spec_bytes,
            ) else {
                return POST_IO_FATAL_ABORT;
            };
            remember_connector_status_ptr(&conn.spec.file_name, status_ptr);
            let code = if let Some(callfh) = active_callfh_handler() {
                let fh_reg = ensure_connector_fh_reg(&mut st.fh_regs, &key, conn, 0);
                // SAFETY: `fh_reg.fcd_buf` is a pinned `FCD3` block.
                unsafe { dispatch_callfh_unlock(callfh, fh_reg) }
            } else if conn.active_mode.is_none() {
                FileStatusKind::Success00.code()
            } else {
                let p = active_path_or_empty(conn.active_path.as_deref());
                locks.release_all_record_locks(p, conn.lock_id);
                match &mut conn.engine {
                    ConnectorEngine::Relative(rel) => rel.unlock_records(),
                    ConnectorEngine::Indexed(isam) => {
                        isam.file.unlock_records();
                        FileStatusKind::Success00.code()
                    }
                    _ => FileStatusKind::Success00.code(),
                }
            };
            conn.last_code = code;
            (key, conn.active_mode, code)
        };
        // SAFETY: Caller guarantees non-null `status_ptr` points to 2 writable bytes.
        unsafe { store_status_if_present(status_ptr, status_code) };
        finalize_post_io(
            st,
            &key,
            status_code,
            cur_mode,
            PostIoDispatchSpec::plain(status_ptr, decl_mask),
        )
    })
}

/// Parses the [`ConnectorRegistryKey`] header (`"CBFC"` + identity tag) from `spec_bytes` without decoding the full wire spec.
///
/// # Arguments
///
/// * `spec_bytes` - Raw `FileConnectorWireSpec` byte slice.
///
/// # Errors
///
/// Returns `CoblangError::InvalidDomainValue` (or a propagated `CoblangError`) if validation, parsing, or execution fails.
fn peek_wire_registry_key(spec_bytes: &[u8]) -> Result<ConnectorRegistryKey> {
    if spec_bytes.get(..4) != Some(b"CBFC") {
        return Err(CoblangError::InvalidDomainValue {
            domain_type: "FileConnectorWireSpec",
            value: spec_bytes.len().to_string(),
            reason: String::from("missing CBFC wire header"),
        });
    }
    let invalid = || CoblangError::InvalidDomainValue {
        domain_type: "FileConnectorWireSpec",
        value: spec_bytes.len().to_string(),
        reason: String::from("truncated or invalid connector identity header"),
    };
    match spec_bytes.get(4).copied().ok_or_else(invalid)? {
        0 => {
            let u_bytes: [u8; 4] = spec_bytes
                .get(5..9)
                .and_then(|s| s.try_into().ok())
                .ok_or_else(invalid)?;
            let f_bytes: [u8; 4] = spec_bytes
                .get(9..13)
                .and_then(|s| s.try_into().ok())
                .ok_or_else(invalid)?;
            Ok(ConnectorRegistryKey::UnitOwned {
                owner_unit: u32::from_le_bytes(u_bytes),
                owner_fc: u32::from_le_bytes(f_bytes),
            })
        }
        1 => {
            let len_bytes: [u8; 2] = spec_bytes
                .get(5..7)
                .and_then(|s| s.try_into().ok())
                .ok_or_else(invalid)?;
            let nlen = usize::from(u16::from_le_bytes(len_bytes));
            let end = 7 + nlen;
            let raw_name = spec_bytes.get(7..end).ok_or_else(invalid)?;
            let name_str = core::str::from_utf8(raw_name).map_err(|_err| invalid())?;
            Ok(ConnectorRegistryKey::Named(Rc::from(format!(
                "E:{name_str}"
            ))))
        }
        _ => Err(invalid()),
    }
}

/// Lazily registers a [`ManagedConnector`] in `connectors` if not already present, returning its key and mutable reference.
///
/// # Arguments
///
/// * `connectors` - Thread connector registry map.
/// * `next_id` - Mutable monotonic `FileConnectorId` counter.
/// * `locks` - Shared intra-process [`FileLockRegistry`].
/// * `spec_bytes` - Serialized [`FileConnectorWireSpec`].
///
/// # Errors
///
/// Returns `Err(&'a mut ManagedConnector))` when validation, decoding, or execution fails.
fn ensure_connector_registered<'a>(
    connectors: &'a mut BTreeMap<ConnectorRegistryKey, ManagedConnector>,
    next_id: &mut u32,
    locks: &FileLockRegistry,
    spec_bytes: &[u8],
) -> Result<(ConnectorRegistryKey, &'a mut ManagedConnector)> {
    let key = peek_wire_registry_key(spec_bytes)?;
    let conn = match connectors.entry(key.clone()) {
        std::collections::btree_map::Entry::Occupied(o) => o.into_mut(),
        std::collections::btree_map::Entry::Vacant(v) => {
            let (spec, ext, pk_ovr, alt_ovrs) =
                decode_file_connector_spec_with_key_col(spec_bytes)?;
            let batch_hint = decode_wire_lock_batch_hint(spec_bytes);
            let proc_id = NEXT_PROCESS_CONNECTOR_ID.fetch_add(1, AtomicOrdering::Relaxed);
            *next_id = next_id.saturating_add(1);
            let lock_id = FileConnectorId::new(proc_id);
            let engine = if spec.organization == HirFileOrganization::Indexed {
                build_indexed_adapter_with_key_col(&spec, &ext, &pk_ovr, &alt_ovrs)?
            } else {
                build_connector_engine(&spec, &ext, lock_id, locks.clone())?
            };
            v.insert(ManagedConnector {
                lock_id,
                spec,
                ext,
                engine,
                active_mode: None,
                active_path: None,
                last_assign_label: String::new(),
                last_assign_display: String::from("''"),
                pending_diag_note: None,
                os_locks: None,
                pipe: None,
                closed_with_lock: false,
                last_code: FileStatusKind::Success00.code(),
                env_cache: Cell::new(CachedConnectorEnv::default()),
                tx_marked_dirty: Cell::new(false),
                batch_hint,
            })
        }
    };
    Ok((key, conn))
}

/// Returns the heap-pinned 216-byte `FCD3` register pointer for `ADDRESS OF FH--FCD OF <file>`.
///
/// # Arguments
///
/// * `spec_ptr` - Serialized [`FileConnectorWireSpec`] pointer.
/// * `spec_len` - Byte length of `spec_ptr`.
/// * `rec_ptr` - Connector `01` record buffer pointer (`FCD-RECORD-ADDRESS`).
///
/// # Safety
///
/// `spec_ptr` must point to `spec_len` readable bytes.
#[expect(
    unsafe_code,
    reason = "Audited C-ABI entrypoint for `$SET FCDREG` `ADDRESS OF FH--FCD`."
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_file_fh_fcd_ptr(
    spec_ptr: *const u8,
    spec_len: usize,
    rec_ptr: *mut u8,
) -> *mut u8 {
    // SAFETY: Validated slice bounds.
    let Ok(spec_bytes) =
        (unsafe { read_raw_slice(spec_ptr, spec_len, "coblang_rt_file_fh_fcd_ptr", "spec_ptr") })
    else {
        return core::ptr::null_mut();
    };
    with_fileio_state_mut(|st| {
        let locks = st.locks.clone();
        let Ok((key, conn)) =
            ensure_connector_registered(&mut st.connectors, &mut st.next_id, &locks, spec_bytes)
        else {
            return core::ptr::null_mut();
        };
        let state = st
            .fh_regs
            .entry(key)
            .or_insert_with(|| build_initial_fh_reg_state(conn, rec_ptr as usize as u64));
        state.fcd_buf.as_mut_ptr()
    })
}

/// Returns the heap-pinned `KDB` key-definition block pointer for `ADDRESS OF FH--KEYDEF OF <file>`.
///
/// # Arguments
///
/// * `spec_ptr` - Serialized [`FileConnectorWireSpec`] pointer.
/// * `spec_len` - Byte length of `spec_ptr`.
/// * `rec_ptr` - Connector `01` record buffer pointer (`FCD-RECORD-ADDRESS`).
///
/// # Safety
///
/// `spec_ptr` must point to `spec_len` readable bytes.
#[expect(
    unsafe_code,
    reason = "Audited C-ABI entrypoint for `$SET FCDREG` `ADDRESS OF FH--KEYDEF`."
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_file_fh_keydef_ptr(
    spec_ptr: *const u8,
    spec_len: usize,
    rec_ptr: *mut u8,
) -> *mut u8 {
    // SAFETY: Validated slice bounds.
    let Ok(spec_bytes) = (unsafe {
        read_raw_slice(
            spec_ptr,
            spec_len,
            "coblang_rt_file_fh_keydef_ptr",
            "spec_ptr",
        )
    }) else {
        return core::ptr::null_mut();
    };
    with_fileio_state_mut(|st| {
        let locks = st.locks.clone();
        let Ok((key, conn)) =
            ensure_connector_registered(&mut st.connectors, &mut st.next_id, &locks, spec_bytes)
        else {
            return core::ptr::null_mut();
        };
        let state = st
            .fh_regs
            .entry(key)
            .or_insert_with(|| build_initial_fh_reg_state(conn, rec_ptr as usize as u64));
        state.kdb_buf.as_mut_ptr()
    })
}

/// Allocates and initializes [`ConnectorFhRegState`] (`FCD3` + `KDB` + filename buffer) from `conn`.
///
/// # Arguments
///
/// * `conn` - Registered connector providing initial `ASSIGN`, organization, record bounds, and keys.
/// * `rec_addr` - Record area base address (`FCD-RECORD-ADDRESS`).
fn build_initial_fh_reg_state(conn: &ManagedConnector, rec_addr: u64) -> ConnectorFhRegState {
    let init_name = match &conn.spec.assign {
        WireAssignKind::Literal(s)
        | WireAssignKind::EnvOrLiteral(s)
        | WireAssignKind::ExternalEnv(s) => s.clone(),
        WireAssignKind::DynamicBuffer
        | WireAssignKind::DisplayDevice
        | WireAssignKind::KeyboardDevice => conn.spec.file_name.clone(),
    };
    let name_buf: Box<[u8]> = init_name.into_bytes().into_boxed_slice();
    let name_len = u16::try_from(name_buf.len()).unwrap_or(u16::MAX);
    let name_addr = name_buf.as_ptr() as usize as u64;

    let mut kdb_entries = Vec::new();
    if conn.spec.organization == HirFileOrganization::Indexed {
        kdb_entries.push(KdbKeyEntry {
            allow_duplicates: false,
            suppress_char: None,
            is_numeric: !conn.ext.primary_apply_collation,
            components: conn
                .spec
                .primary_key_segments
                .iter()
                .map(|s| KdbComponent {
                    offset: s.offset,
                    length: s.length,
                })
                .collect(),
        });
        for (idx, ak) in conn.spec.alternate_keys.iter().enumerate() {
            let apply_col = conn
                .ext
                .alt_apply_collation
                .get(idx)
                .copied()
                .unwrap_or(true);
            let suppress_char = match &ak.suppression {
                None => None,
                Some(HirAltKeySuppression::WhenAllByte(b)) => Some(*b),
                Some(HirAltKeySuppression::WhenExactBytes(bs)) => bs.first().copied(),
            };
            kdb_entries.push(KdbKeyEntry {
                allow_duplicates: ak.duplicates == HirDuplicateKeyPolicy::WithDuplicates,
                suppress_char,
                is_numeric: !apply_col,
                components: ak
                    .segments
                    .iter()
                    .map(|s| KdbComponent {
                        offset: s.offset,
                        length: s.length,
                    })
                    .collect(),
            });
        }
    }
    let total_comps: usize = kdb_entries.iter().map(|k| k.components.len()).sum();
    let kdb_len = (14 + kdb_entries.len() * 16 + total_comps * 10).max(14);
    let mut kdb_vec = vec![0_u8; kdb_len];
    if !kdb_entries.is_empty() {
        let _ignored = encode_kdb_block(&kdb_entries, &mut kdb_vec);
    }
    let kdb_buf = kdb_vec.into_boxed_slice();
    let kdb_addr = kdb_buf.as_ptr() as usize as u64;

    let host_ptr_width = coblang_common::PointerByteWidth::default();
    let fcd3_len = coblang_fileio::active_target_fcd3_byte_len(host_ptr_width);
    let mut fcd_buf = Box::new([0_u8; coblang_fileio::FCD3_BYTE_LEN]);
    fcd_put_bytes(&mut fcd_buf, 0, b"00");
    let len_be = u16::try_from(fcd3_len).unwrap_or(216).to_be_bytes();
    fcd_put_bytes(&mut fcd_buf, 2, &len_be);
    let org_b = match conn.spec.organization {
        HirFileOrganization::LineSequential => 0,
        HirFileOrganization::Sequential => 1,
        HirFileOrganization::Indexed => 2,
        HirFileOrganization::Relative => 3,
    };
    let acc_b = match conn.spec.access_mode {
        HirFileAccessMode::Sequential => 0,
        HirFileAccessMode::Random => 4,
        HirFileAccessMode::Dynamic => 8,
    };
    let rec_fmt_b = u8::from(conn.spec.record_format == HirRecordFormat::Varying);
    fcd_put_bytes(&mut fcd_buf, 4, &[1, org_b, acc_b, 128, rec_fmt_b]);
    let mut opt_b = match conn.spec.optionality {
        HirFileOptionality::Required => 0x20,
        HirFileOptionality::Optional => 0x80,
    };
    if matches!(conn.spec.assign, WireAssignKind::ExternalEnv(_)) {
        opt_b |= coblang_fileio::FCD_OTHER_EXTERNAL_NAME;
    }
    fcd_put_bytes(&mut fcd_buf, 22, &[opt_b]);
    fcd_put_bytes(&mut fcd_buf, 54, &name_len.to_be_bytes());
    fcd_put_bytes(&mut fcd_buf, 92, &conn.spec.min_record_bytes.to_be_bytes());
    fcd_put_bytes(&mut fcd_buf, 96, &conn.spec.max_record_bytes.to_be_bytes());
    coblang_fileio::write_fcd3_pointer_slot(&mut *fcd_buf, 1, rec_addr, host_ptr_width);
    coblang_fileio::write_fcd3_pointer_slot(&mut *fcd_buf, 2, name_addr, host_ptr_width);
    coblang_fileio::write_fcd3_pointer_slot(&mut *fcd_buf, 4, kdb_addr, host_ptr_width);

    ConnectorFhRegState {
        fcd_buf,
        kdb_buf,
        name_buf,
    }
}

/// Ensures `fh_regs` contains a [`ConnectorFhRegState`] for `key`, updating `recPtr` when `rec_addr != 0`.
///
/// # Arguments
///
/// * `fh_regs` - Connector `FCD3` register map.
/// * `key` - Connector registry key.
/// * `conn` - Registered connector.
/// * `rec_addr` - Optional caller record buffer address (`0` to leave unchanged).
fn ensure_connector_fh_reg<'a>(
    fh_regs: &'a mut BTreeMap<ConnectorRegistryKey, ConnectorFhRegState>,
    key: &ConnectorRegistryKey,
    conn: &ManagedConnector,
    rec_addr: u64,
) -> &'a mut ConnectorFhRegState {
    let state = fh_regs
        .entry(key.clone())
        .or_insert_with(|| build_initial_fh_reg_state(conn, rec_addr));
    if rec_addr != 0 {
        coblang_fileio::write_fcd3_pointer_slot(
            &mut *state.fcd_buf,
            1,
            rec_addr,
            coblang_common::PointerByteWidth::default(),
        );
    }
    state
}

/// Writes `src` into `fcd_buf[off..off + src.len()]`.
///
/// # Arguments
///
/// * `fcd_buf` - Mutable 216-byte `FCD3` buffer.
/// * `off` - Starting byte offset.
/// * `src` - Slice to copy.
fn fcd_put_bytes(fcd_buf: &mut [u8; coblang_fileio::FCD3_BYTE_LEN], off: usize, src: &[u8]) {
    for (dst, &b) in fcd_buf.iter_mut().skip(off).zip(src.iter()) {
        *dst = b;
    }
}

/// Reads a big-endian `u32` from `fcd_buf[off..off + 4]`.
///
/// # Arguments
///
/// * `fcd_buf` - 216-byte `FCD3` buffer.
/// * `off` - Starting byte offset.
fn fcd_read_be_u32(fcd_buf: &[u8; coblang_fileio::FCD3_BYTE_LEN], off: usize) -> u32 {
    u32::from_be_bytes(core::array::from_fn(|i| {
        fcd_buf.get(off + i).copied().unwrap_or(0)
    }))
}

/// Reads a big-endian `u64` from `fcd_buf[off..off + 8]`.
///
/// # Arguments
///
/// * `fcd_buf` - 216-byte `FCD3` buffer.
/// * `off` - Starting byte offset.
fn fcd_read_be_u64(fcd_buf: &[u8; coblang_fileio::FCD3_BYTE_LEN], off: usize) -> u64 {
    u64::from_be_bytes(core::array::from_fn(|i| {
        fcd_buf.get(off + i).copied().unwrap_or(0)
    }))
}

/// Reads the 2-byte status code from `fcd_buf[0..2]`.
///
/// # Arguments
///
/// * `fcd_buf` - `FCD3` buffer.
fn fcd_read_status(fcd_buf: &[u8; coblang_fileio::FCD3_BYTE_LEN]) -> FileStatusCode {
    let [b0, b1, ..] = *fcd_buf;
    make_status_code([b0, b1])
}

/// Updates `fh_reg`'s filename buffer when `conn` uses dynamic `ASSIGN` and `dyn_opt` is present.
///
/// # Arguments
///
/// * `conn` - Target connector.
/// * `fh_reg` - Connector `FCD3` state.
/// * `dyn_opt` - Optional dynamic `ASSIGN` bytes.
fn refresh_callfh_filename(
    conn: &mut ManagedConnector,
    fh_reg: &mut ConnectorFhRegState,
    dyn_opt: Option<&[u8]>,
) {
    let _ignored = build_assign_source_and_labels(conn, dyn_opt);
    if conn.spec.assign == WireAssignKind::DynamicBuffer
        && let Some(dyn_bytes) = dyn_opt
    {
        fh_reg.name_buf = dyn_bytes.to_vec().into_boxed_slice();
        let name_len = u16::try_from(fh_reg.name_buf.len()).unwrap_or(u16::MAX);
        let name_addr = fh_reg.name_buf.as_ptr() as usize as u64;
        fcd_put_bytes(&mut fh_reg.fcd_buf, 54, &name_len.to_be_bytes());
        coblang_fileio::write_fcd3_pointer_slot(
            &mut *fh_reg.fcd_buf,
            2,
            name_addr,
            coblang_common::PointerByteWidth::default(),
        );
    }
}

/// Routes `OPEN` through a registered `-fcallfh` callback.
///
/// # Arguments
///
/// * `callfh` - Registered C-ABI `callfh` function.
/// * `conn` - Target connector.
/// * `fh_reg` - Connector `FCD3` state.
/// * `dyn_opt` - Optional dynamic `ASSIGN` bytes.
/// * `mode` - Requested [`OpenMode`].
/// * `opt_code` - `HirOpenOption` code.
///
/// # Safety
///
/// `fh_reg.fcd_buf` and its embedded pointers must be valid for the duration of `callfh`.
#[expect(
    unsafe_code,
    reason = "Invokes registered C-ABI `-fcallfh` callback on `OPEN`."
)]
unsafe fn dispatch_callfh_open(
    callfh: CallfhCallbackFn,
    conn: &mut ManagedConnector,
    fh_reg: &mut ConnectorFhRegState,
    dyn_opt: Option<&[u8]>,
    mode: OpenMode,
    opt_code: i32,
) -> FileStatusCode {
    refresh_callfh_filename(conn, fh_reg, dyn_opt);
    let op_bytes = match (opt_code, mode) {
        (1, OpenMode::Input) => [0xFA, 0x04],
        (1, OpenMode::Output) => [0xFA, 0x05],
        (2, OpenMode::Input) => [0xFA, 0x08],
        _ => ExtfhOp::Open(mode).encode(),
    };
    fcd_put_bytes(&mut fh_reg.fcd_buf, 0, b"00");
    // SAFETY: `op_bytes` is 2 stack bytes and `fh_reg.fcd_buf` is a valid 216-byte `FCD3`.
    let _ignored = unsafe { callfh(op_bytes.as_ptr(), fh_reg.fcd_buf.as_mut_ptr()) };
    let is_open = fh_reg
        .fcd_buf
        .get(7)
        .copied()
        .is_some_and(|b| (b & coblang_fileio::FCD_OPEN_CLOSED) == 0);
    conn.active_mode = is_open.then_some(mode);
    fcd_read_status(&fh_reg.fcd_buf)
}

/// Routes `CLOSE` through a registered `-fcallfh` callback.
///
/// # Arguments
///
/// * `callfh` - Registered C-ABI `callfh` function.
/// * `conn` - Target connector.
/// * `fh_reg` - Connector `FCD3` state.
/// * `disp` - Decoded [`CloseDisposition`].
/// * `disp_code` - Raw close disposition code (`4` = `FOR REMOVAL`).
///
/// # Safety
///
/// `fh_reg.fcd_buf` must be a valid 216-byte `FCD3`.
#[expect(
    unsafe_code,
    reason = "Invokes registered C-ABI `-fcallfh` callback on `CLOSE`."
)]
unsafe fn dispatch_callfh_close(
    callfh: CallfhCallbackFn,
    conn: &mut ManagedConnector,
    fh_reg: &mut ConnectorFhRegState,
    disp: CloseDisposition,
    disp_code: i32,
) -> FileStatusCode {
    let op_bytes = if disp_code == 4 {
        [0xFA, 0x85]
    } else {
        ExtfhOp::Close(disp).encode()
    };
    let was_closed = fh_reg
        .fcd_buf
        .get(7)
        .copied()
        .is_none_or(|b| (b & coblang_fileio::FCD_OPEN_CLOSED) != 0);
    fcd_put_bytes(
        &mut fh_reg.fcd_buf,
        0,
        if was_closed { b"42" } else { b"00" },
    );
    // SAFETY: `op_bytes` is 2 stack bytes and `fh_reg.fcd_buf` is a valid 216-byte `FCD3`.
    let _ignored = unsafe { callfh(op_bytes.as_ptr(), fh_reg.fcd_buf.as_mut_ptr()) };
    let now_closed = fh_reg
        .fcd_buf
        .get(7)
        .copied()
        .is_none_or(|b| (b & coblang_fileio::FCD_OPEN_CLOSED) != 0);
    if now_closed {
        conn.active_mode = None;
    }
    fcd_read_status(&fh_reg.fcd_buf)
}

/// Keyed and sequential `READ` addressing parameters shared across native, ISAM, and `-fcallfh` dispatchers.
#[derive(Debug, Clone, Copy)]
struct ConnectorReadParams<'a> {
    /// Read mode selector (`0 = Next`, `1 = Previous`, `2 = Random`).
    read_kind: i32,
    /// 0-based key index (`0 = primary`, `1.. = alternate`).
    key_idx: u16,
    /// Optional explicit `KEY IS` lookup bytes.
    explicit_key: Option<&'a [u8]>,
    /// Current 1-based `RELATIVE KEY` input slot.
    rel_key_in: i64,
}

/// Mutable staging slots populated by `READ` operations (`last_rec_len` and `last_rel_key`).
#[derive(Debug)]
struct ConnectorReadOutputs<'a> {
    /// Output actual record byte length (`-1` when unset).
    rec_len: &'a mut i64,
    /// Output 1-based `RELATIVE KEY` (`-1` when unset).
    rel_key: &'a mut i64,
}

/// Routes `READ` through a registered `-fcallfh` callback.
///
/// # Arguments
///
/// * `callfh` - Registered C-ABI `callfh` function.
/// * `conn` - Target connector.
/// * `fh_reg` - Connector `FCD3` state.
/// * `rec_buf` - Destination `FD` record buffer.
/// * `params` - [`ConnectorReadParams`] specifying direction, key index, explicit key, and `RELATIVE KEY`.
/// * `outs` - [`ConnectorReadOutputs`] receiving actual record byte length and updated `RELATIVE KEY`.
///
/// # Safety
///
/// `fh_reg.fcd_buf` and `rec_buf` must remain valid across `callfh`.
#[expect(
    unsafe_code,
    reason = "Invokes registered C-ABI `-fcallfh` callback on `READ`."
)]
unsafe fn dispatch_callfh_read(
    callfh: CallfhCallbackFn,
    conn: &ManagedConnector,
    fh_reg: &mut ConnectorFhRegState,
    rec_buf: &mut [u8],
    params: ConnectorReadParams<'_>,
    outs: &mut ConnectorReadOutputs<'_>,
) -> FileStatusCode {
    if params.read_kind == 2
        && let Some(ek) = params.explicit_key
        && let Some(seg) = (if params.key_idx == 0 {
            conn.spec.primary_key_segments.first()
        } else {
            conn.spec
                .alternate_keys
                .get(usize::from(params.key_idx - 1))
                .and_then(|ak| ak.segments.first())
        })
    {
        let start = usize::try_from(seg.offset).unwrap_or(0);
        let len = usize::try_from(seg.length).unwrap_or(0).min(ek.len());
        for (dst, &b) in rec_buf.iter_mut().skip(start).take(len).zip(ek.iter()) {
            *dst = b;
        }
    }
    let eff_klen = params
        .explicit_key
        .and_then(|k| u16::try_from(k.len()).ok())
        .unwrap_or(0);
    let rel_u64 = u64::try_from(params.rel_key_in.max(0)).unwrap_or(0);
    fcd_put_bytes(&mut fh_reg.fcd_buf, 0, b"00");
    fcd_put_bytes(&mut fh_reg.fcd_buf, 60, &params.key_idx.to_be_bytes());
    fcd_put_bytes(&mut fh_reg.fcd_buf, 66, &eff_klen.to_be_bytes());
    fcd_put_bytes(&mut fh_reg.fcd_buf, 136, &rel_u64.to_be_bytes());
    let op_bytes = match params.read_kind {
        0 => [0xFA, 0xF5],
        1 => [0xFA, 0xF9],
        _ => [0xFA, 0xF6],
    };
    // SAFETY: `op_bytes` and `fh_reg.fcd_buf` (referencing `rec_buf`) are valid for `callfh`.
    let _ignored = unsafe { callfh(op_bytes.as_ptr(), fh_reg.fcd_buf.as_mut_ptr()) };
    let code = fcd_read_status(&fh_reg.fcd_buf);
    if is_status_success(code) {
        *outs.rec_len = i64::from(fcd_read_be_u32(&fh_reg.fcd_buf, 88));
        if conn.spec.organization == HirFileOrganization::Relative && params.read_kind != 2 {
            *outs.rel_key = i64::try_from(fcd_read_be_u64(&fh_reg.fcd_buf, 136)).unwrap_or(-1);
        }
    }
    code
}

/// Advancing and relative-slot addressing parameters for `WRITE` operations.
#[derive(Debug, Clone, Copy)]
struct ConnectorWriteParams {
    /// Advancing selector (`0=Default`, `1=BeforeLines`, `2=AfterLines`, `3=BeforePage`, `4=AfterPage`).
    adv_kind: i32,
    /// Advancing line count when `adv_kind` is `1` or `2`.
    adv_count: i64,
    /// 1-based `RELATIVE KEY` input slot.
    rel_key_in: i64,
}

/// Mutable staging outputs populated by native `WRITE` operations.
#[derive(Debug)]
struct ConnectorWriteOutputs<'a> {
    /// Output updated 1-based `RELATIVE KEY`.
    rel_key: &'a mut i64,
    /// Output updated `LINAGE-COUNTER`.
    linage_counter: &'a mut i64,
    /// Output `AT END-OF-PAGE` indicator flag.
    end_of_page: &'a mut bool,
}

/// Routes `WRITE` through a registered `-fcallfh` callback.
///
/// # Arguments
///
/// * `callfh` - Registered C-ABI `callfh` function.
/// * `conn` - Target connector.
/// * `fh_reg` - Connector `FCD3` state.
/// * `rec_slice` - Record payload.
/// * `params` - [`ConnectorWriteParams`] specifying advancing and `RELATIVE KEY` inputs.
/// * `staged_rel` - Output updated `RELATIVE KEY`.
///
/// # Safety
///
/// `fh_reg.fcd_buf` and `rec_slice` must remain valid across `callfh`.
#[expect(
    unsafe_code,
    reason = "Invokes registered C-ABI `-fcallfh` callback on `WRITE`."
)]
unsafe fn dispatch_callfh_write(
    callfh: CallfhCallbackFn,
    conn: &ManagedConnector,
    fh_reg: &mut ConnectorFhRegState,
    rec_slice: &[u8],
    params: ConnectorWriteParams,
    staged_rel: &mut i64,
) -> FileStatusCode {
    let cur_len = u32::try_from(rec_slice.len()).unwrap_or(0);
    let lc16 = u16::try_from(params.adv_count.max(0)).unwrap_or(0);
    let rel_u64 = u64::try_from(params.rel_key_in.max(0)).unwrap_or(0);
    fcd_put_bytes(&mut fh_reg.fcd_buf, 0, b"00");
    fcd_put_bytes(&mut fh_reg.fcd_buf, 62, &lc16.to_be_bytes());
    fcd_put_bytes(&mut fh_reg.fcd_buf, 88, &cur_len.to_be_bytes());
    fcd_put_bytes(&mut fh_reg.fcd_buf, 136, &rel_u64.to_be_bytes());
    let op_bytes = match params.adv_kind {
        1 => [0xFA, 0xE1],
        2 => [0xFA, 0xE2],
        3 => [0xFA, 0xE5],
        4 => [0xFA, 0xE6],
        _ => [0xFA, 0xF3],
    };
    // SAFETY: `op_bytes` and `fh_reg.fcd_buf` (referencing `rec_slice`) are valid for `callfh`.
    let _ignored = unsafe { callfh(op_bytes.as_ptr(), fh_reg.fcd_buf.as_mut_ptr()) };
    let code = fcd_read_status(&fh_reg.fcd_buf);
    if is_status_success(code)
        && conn.spec.organization == HirFileOrganization::Relative
        && conn.spec.access_mode == HirFileAccessMode::Sequential
    {
        *staged_rel = i64::try_from(fcd_read_be_u64(&fh_reg.fcd_buf, 136)).unwrap_or(-1);
    }
    code
}

/// Routes `REWRITE` through a registered `-fcallfh` callback.
///
/// # Arguments
///
/// * `callfh` - Registered C-ABI `callfh` function.
/// * `fh_reg` - Connector `FCD3` state.
/// * `rec_slice` - Replacement record payload.
/// * `rel_key_in` - 1-based `RELATIVE KEY`.
///
/// # Safety
///
/// `fh_reg.fcd_buf` and `rec_slice` must remain valid across `callfh`.
#[expect(
    unsafe_code,
    reason = "Invokes registered C-ABI `-fcallfh` callback on `REWRITE`."
)]
unsafe fn dispatch_callfh_rewrite(
    callfh: CallfhCallbackFn,
    fh_reg: &mut ConnectorFhRegState,
    rec_slice: &[u8],
    rel_key_in: i64,
) -> FileStatusCode {
    let cur_len = u32::try_from(rec_slice.len()).unwrap_or(0);
    let rel_u64 = u64::try_from(rel_key_in.max(0)).unwrap_or(0);
    fcd_put_bytes(&mut fh_reg.fcd_buf, 0, b"00");
    fcd_put_bytes(&mut fh_reg.fcd_buf, 88, &cur_len.to_be_bytes());
    fcd_put_bytes(&mut fh_reg.fcd_buf, 136, &rel_u64.to_be_bytes());
    let op_bytes = [0xFA, 0xF4];
    // SAFETY: `op_bytes` and `fh_reg.fcd_buf` are valid for `callfh`.
    let _ignored = unsafe { callfh(op_bytes.as_ptr(), fh_reg.fcd_buf.as_mut_ptr()) };
    fcd_read_status(&fh_reg.fcd_buf)
}

/// Routes `DELETE` record through a registered `-fcallfh` callback.
///
/// # Arguments
///
/// * `callfh` - Registered C-ABI `callfh` function.
/// * `fh_reg` - Connector `FCD3` state.
/// * `rec_slice` - Current `FD` record buffer.
/// * `rel_key_in` - 1-based `RELATIVE KEY`.
///
/// # Safety
///
/// `fh_reg.fcd_buf` and `rec_slice` must remain valid across `callfh`.
#[expect(
    unsafe_code,
    reason = "Invokes registered C-ABI `-fcallfh` callback on `DELETE`."
)]
unsafe fn dispatch_callfh_delete(
    callfh: CallfhCallbackFn,
    fh_reg: &mut ConnectorFhRegState,
    rec_slice: &[u8],
    rel_key_in: i64,
) -> FileStatusCode {
    let cur_len = u32::try_from(rec_slice.len()).unwrap_or(0);
    let rel_u64 = u64::try_from(rel_key_in.max(0)).unwrap_or(0);
    fcd_put_bytes(&mut fh_reg.fcd_buf, 0, b"00");
    fcd_put_bytes(&mut fh_reg.fcd_buf, 88, &cur_len.to_be_bytes());
    fcd_put_bytes(&mut fh_reg.fcd_buf, 136, &rel_u64.to_be_bytes());
    let op_bytes = [0xFA, 0xF7];
    // SAFETY: `op_bytes` and `fh_reg.fcd_buf` are valid for `callfh`.
    let _ignored = unsafe { callfh(op_bytes.as_ptr(), fh_reg.fcd_buf.as_mut_ptr()) };
    fcd_read_status(&fh_reg.fcd_buf)
}

/// Routes `DELETE FILE` through a registered `-fcallfh` callback.
///
/// # Arguments
///
/// * `callfh` - Registered C-ABI `callfh` function.
/// * `conn` - Target connector.
/// * `fh_reg` - Connector `FCD3` state.
/// * `dyn_opt` - Optional dynamic `ASSIGN` bytes.
///
/// # Safety
///
/// `fh_reg.fcd_buf` must remain valid across `callfh`.
#[expect(
    unsafe_code,
    reason = "Invokes registered C-ABI `-fcallfh` callback on `DELETE FILE`."
)]
unsafe fn dispatch_callfh_delete_file(
    callfh: CallfhCallbackFn,
    conn: &mut ManagedConnector,
    fh_reg: &mut ConnectorFhRegState,
    dyn_opt: Option<&[u8]>,
) -> ([u8; 2], FileStatusCode) {
    refresh_callfh_filename(conn, fh_reg, dyn_opt);
    fcd_put_bytes(&mut fh_reg.fcd_buf, 0, b"00");
    let op_bytes = [0xFA, 0xF8];
    // SAFETY: `op_bytes` and `fh_reg.fcd_buf` are valid for `callfh`.
    let _ignored = unsafe { callfh(op_bytes.as_ptr(), fh_reg.fcd_buf.as_mut_ptr()) };
    let [b0, b1, ..] = *fh_reg.fcd_buf;
    let raw = [b0, b1];
    (raw, make_status_code(raw))
}

/// Keyed and relative positioning inputs for `-fcallfh` `START` dispatch.
#[derive(Debug, Clone, Copy)]
struct CallfhStartParams<'a> {
    /// Comparison relation (`0=Equal`, `1=Greater`, `2=GreaterOrEqual`, `3=Less`, `4=LessOrEqual`, `5=First`, `6=Last`).
    start_kind: i32,
    /// 0-based key index.
    key_idx: u16,
    /// Optional explicit key prefix bytes.
    explicit_key: Option<&'a [u8]>,
    /// Explicit key prefix byte length (`0` = full key).
    key_len: usize,
    /// 1-based `RELATIVE KEY` input slot.
    rel_key_in: i64,
}

/// Routes `START` through a registered `-fcallfh` callback.
///
/// # Arguments
///
/// * `callfh` - Registered C-ABI `callfh` function.
/// * `conn` - Target connector.
/// * `fh_reg` - Connector `FCD3` state.
/// * `rec_slice` - `FD` record buffer.
/// * `params` - [`CallfhStartParams`] specifying comparison relation, key index, prefix, and `RELATIVE KEY`.
/// * `staged_rel` - Output positioned `RELATIVE KEY`.
///
/// # Safety
///
/// `fh_reg.fcd_buf`, `rec_slice`, and `params.explicit_key` must remain valid across `callfh`.
#[expect(
    unsafe_code,
    reason = "Invokes registered C-ABI `-fcallfh` callback on `START`."
)]
unsafe fn dispatch_callfh_start(
    callfh: CallfhCallbackFn,
    conn: &ManagedConnector,
    fh_reg: &mut ConnectorFhRegState,
    rec_slice: &[u8],
    params: CallfhStartParams<'_>,
    staged_rel: &mut i64,
) -> FileStatusCode {
    let rec_copy: Option<Vec<u8>> = if let Some(ek) = params.explicit_key
        && let Some(seg) = (if params.key_idx == 0 {
            conn.spec.primary_key_segments.first()
        } else {
            conn.spec
                .alternate_keys
                .get(usize::from(params.key_idx - 1))
                .and_then(|ak| ak.segments.first())
        }) {
        let mut owned = rec_slice.to_vec();
        let start = usize::try_from(seg.offset).unwrap_or(0);
        let need = start.saturating_add(ek.len());
        if owned.len() < need {
            owned.resize(need, b' ');
        }
        for (dst, &b) in owned.iter_mut().skip(start).zip(ek.iter()) {
            *dst = b;
        }
        let temp_addr = owned.as_ptr() as usize as u64;
        coblang_fileio::write_fcd3_pointer_slot(
            &mut *fh_reg.fcd_buf,
            1,
            temp_addr,
            coblang_common::PointerByteWidth::default(),
        );
        Some(owned)
    } else {
        None
    };
    let eff_klen = u16::try_from(params.key_len).unwrap_or(0);
    let rel_u64 = u64::try_from(params.rel_key_in.max(0)).unwrap_or(0);
    fcd_put_bytes(&mut fh_reg.fcd_buf, 0, b"00");
    fcd_put_bytes(&mut fh_reg.fcd_buf, 60, &params.key_idx.to_be_bytes());
    fcd_put_bytes(&mut fh_reg.fcd_buf, 66, &eff_klen.to_be_bytes());
    fcd_put_bytes(&mut fh_reg.fcd_buf, 136, &rel_u64.to_be_bytes());
    let op_bytes = match params.start_kind {
        0 => [0xFA, 0xE9],
        1 => [0xFA, 0xEA],
        2 | 5 => [0xFA, 0xEB],
        3 => [0xFA, 0xFE],
        _ => [0xFA, 0xFF],
    };
    // SAFETY: `op_bytes` and `fh_reg.fcd_buf` (referencing `rec_slice` or `rec_copy`) are valid for `callfh`.
    let _ignored = unsafe { callfh(op_bytes.as_ptr(), fh_reg.fcd_buf.as_mut_ptr()) };
    if rec_copy.is_some() {
        let orig_addr = rec_slice.as_ptr() as usize as u64;
        coblang_fileio::write_fcd3_pointer_slot(
            &mut *fh_reg.fcd_buf,
            1,
            orig_addr,
            coblang_common::PointerByteWidth::default(),
        );
    }
    let code = fcd_read_status(&fh_reg.fcd_buf);
    if is_status_success(code) && conn.spec.organization == HirFileOrganization::Relative {
        *staged_rel = i64::try_from(fcd_read_be_u64(&fh_reg.fcd_buf, 136)).unwrap_or(-1);
    }
    code
}

/// Routes `UNLOCK` through a registered `-fcallfh` callback.
///
/// # Arguments
///
/// * `callfh` - Registered C-ABI `callfh` function.
/// * `fh_reg` - Connector `FCD3` state.
///
/// # Safety
///
/// `fh_reg.fcd_buf` must remain valid across `callfh`.
#[expect(
    unsafe_code,
    reason = "Invokes registered C-ABI `-fcallfh` callback on `UNLOCK`."
)]
unsafe fn dispatch_callfh_unlock(
    callfh: CallfhCallbackFn,
    fh_reg: &mut ConnectorFhRegState,
) -> FileStatusCode {
    fcd_put_bytes(&mut fh_reg.fcd_buf, 0, b"00");
    let op_bytes = [0xFA, 0x0E];
    // SAFETY: `op_bytes` and `fh_reg.fcd_buf` are valid for `callfh`.
    let _ignored = unsafe { callfh(op_bytes.as_ptr(), fh_reg.fcd_buf.as_mut_ptr()) };
    fcd_read_status(&fh_reg.fcd_buf)
}

/// Synchronizes caller mutations in `FH--FCD` (`FCD-FILENAME-ADDRESS` / `FCD-NAME-LENGTH`) and
/// `FH--KEYDEF` (`KEY-FLAGS` / `KEY-SPARSE` / segments) onto `conn` immediately prior to `OPEN`.
///
/// # Arguments
///
/// * `conn` - Target connector being opened.
/// * `fh_reg` - Live `FH--FCD` / `FH--KEYDEF` buffers.
///
/// # Safety
///
/// Non-zero `FCD-FILENAME-ADDRESS` must point to at least `FCD-NAME-LENGTH` readable bytes.
#[expect(
    unsafe_code,
    reason = "Reads caller-updated `FCD-FILENAME-ADDRESS` buffer before `OPEN`."
)]
unsafe fn sync_fh_reg_before_open(conn: &mut ManagedConnector, fh_reg: &ConnectorFhRegState) {
    if conn.active_mode.is_some() {
        return;
    }
    if let Some(new_name) = DecodedFcd::decode(fh_reg.fcd_buf.as_slice())
        .ok()
        .and_then(|fcd| {
            // SAFETY: Validated non-zero caller filename buffer pointer.
            unsafe { read_extfh_filename(&fcd) }
        })
    {
        conn.spec.assign = WireAssignKind::Literal(new_name);
    }
    if conn.spec.organization == HirFileOrganization::Indexed
        && let Ok(kdb_entries) = parse_kdb_block(&fh_reg.kdb_buf)
        && !kdb_entries.is_empty()
    {
        let mut alt_keys = Vec::new();
        let mut alt_apply = Vec::new();
        for (idx, ke) in kdb_entries.into_iter().enumerate() {
            let segs: Vec<HirKeySegment> = ke
                .components
                .into_iter()
                .map(|c| HirKeySegment {
                    offset: c.offset,
                    length: c.length,
                })
                .collect();
            if idx == 0 {
                conn.spec.primary_key_segments = segs;
                conn.ext.primary_apply_collation = !ke.is_numeric;
            } else {
                alt_apply.push(!ke.is_numeric);
                alt_keys.push(coblang_rt_core::fileio_wire::WireAltKey {
                    segments: segs,
                    duplicates: if ke.allow_duplicates {
                        HirDuplicateKeyPolicy::WithDuplicates
                    } else {
                        HirDuplicateKeyPolicy::Unique
                    },
                    suppression: ke.suppress_char.map(HirAltKeySuppression::WhenAllByte),
                });
            }
        }
        conn.spec.alternate_keys = alt_keys;
        conn.ext.alt_apply_collation = alt_apply;
        if let Ok(rebuilt) = build_indexed_adapter(&conn.spec, &conn.ext) {
            conn.engine = rebuilt;
        }
    }
}

/// Instantiates the concrete [`ConnectorEngine`] for `spec` and `ext`.
///
/// # Arguments
///
/// * `spec` - Decoded connector wire spec.
/// * `ext` - Extended dialect, dynamic-`ASSIGN`, and collation metadata.
/// * `lock_id` - Assigned [`FileConnectorId`].
/// * `locks` - Shared [`FileLockRegistry`].
///
/// # Errors
///
/// Returns `CoblangError` if `try_new` or a downstream fallible operation fails.
fn build_connector_engine(
    spec: &FileConnectorWireSpec,
    ext: &FileConnectorWireExt,
    lock_id: FileConnectorId,
    locks: FileLockRegistry,
) -> Result<ConnectorEngine> {
    let min_b = RecordByteLen::try_new(spec.min_record_bytes as usize)?;
    let max_b = RecordByteLen::try_new(spec.max_record_bytes as usize)?;
    let rec_layout = match spec.record_format {
        HirRecordFormat::Fixed => RecordLayout::Fixed {
            record_len: max_b,
            padding_byte: spec.padding_byte,
        },
        HirRecordFormat::Varying => RecordLayout::Varying {
            min_len: min_b,
            max_len: max_b,
            header_format: VaryingHeaderFormat::FourByteBigEndian,
        },
    };
    let opt = match spec.optionality {
        HirFileOptionality::Required => FileOptionality::Required,
        HirFileOptionality::Optional => FileOptionality::Optional,
    };
    let lmode = map_lock_mode(spec.lock_mode, spec.sharing_mode);
    let io_ovr: IoFileFormatOverride = resolve_effective_io_override(&spec.file_name, None);

    match spec.organization {
        HirFileOrganization::Sequential => {
            let mut cfg = SequentialFileConfig::new(&spec.file_name, lock_id, rec_layout);
            cfg.optionality = opt;
            cfg.lock_mode = lmode;
            if io_ovr.is_mf_format.is_some() || io_ovr.is_advancing_type.is_some() {
                cfg.advancing_mode = io_ovr.resolve_advancing_mode(
                    ext.dialect == FileDialectProfile::MicroFocus,
                    coblang_fileio::AdvancingDeclaration::Unspecified,
                );
            }
            let backend: Box<dyn coblang_fileio::StorageBackend> =
                if crate::wasm_host_abi::is_memory_vfs_mode_active() {
                    Box::new(coblang_fileio::global_memory_vfs().clone())
                } else {
                    Box::new(coblang_fileio::OsFileSystem)
                };
            Ok(ConnectorEngine::Sequential(
                SequentialFileEngine::with_backend(cfg, backend, locks),
            ))
        }
        HirFileOrganization::LineSequential => {
            Ok(ConnectorEngine::LineSequential(build_line_seq_engine(
                spec,
                ext,
                &LineSeqEngineBuildSpec {
                    io_ovr,
                    lock_id,
                    rec_layout,
                    opt,
                    lmode,
                },
                locks,
            )))
        }
        HirFileOrganization::Relative => {
            let acc = match spec.access_mode {
                HirFileAccessMode::Sequential => AccessMode::Sequential,
                HirFileAccessMode::Random => AccessMode::Random,
                HirFileAccessMode::Dynamic => AccessMode::Dynamic,
            };
            let mut cfg = RelativeFileConfig::new(&spec.file_name, lock_id, acc, rec_layout);
            cfg.optionality = opt;
            cfg.lock_mode = lmode;
            if spec.relative_key_digits > 0 {
                cfg.key_digits = DigitCount::try_new(spec.relative_key_digits).ok();
            }
            let backend: Box<dyn coblang_fileio::StorageBackend> =
                if crate::wasm_host_abi::is_memory_vfs_mode_active() {
                    Box::new(coblang_fileio::global_memory_vfs().clone())
                } else {
                    Box::new(coblang_fileio::OsFileSystem)
                };
            Ok(ConnectorEngine::Relative(RelativeFileEngine::with_backend(
                cfg, backend, locks,
            )))
        }
        HirFileOrganization::Indexed => build_indexed_adapter(spec, ext),
    }
}

/// Configuration bundle used to construct a [`LineSequentialFileEngine`] for a connector.
#[derive(Debug)]
struct LineSeqEngineBuildSpec {
    /// Parsed `IO_<name>` format override.
    io_ovr: IoFileFormatOverride,
    /// Assigned [`FileConnectorId`].
    lock_id: FileConnectorId,
    /// Record layout bounds.
    rec_layout: RecordLayout,
    /// File optionality (`OPTIONAL` vs mandatory).
    opt: FileOptionality,
    /// Connector lock mode.
    lmode: LockMode,
}

/// Constructs a configured [`LineSequentialFileEngine`] honoring environment options and dialect profile.
///
/// # Arguments
///
/// * `spec` - Decoded connector wire spec.
/// * `ext` - Extended dialect metadata.
/// * `build` - [`LineSeqEngineBuildSpec`] containing format override, connector ID, layout, optionality, and lock mode.
/// * `locks` - Shared [`FileLockRegistry`].
fn build_line_seq_engine(
    spec: &FileConnectorWireSpec,
    ext: &FileConnectorWireExt,
    build: &LineSeqEngineBuildSpec,
    locks: FileLockRegistry,
) -> LineSequentialFileEngine {
    let env_opts = LineSequentialEnvOptions::from_env(&RuntimeEnvLookup);
    let is_mf = build
        .io_ovr
        .is_mf_format
        .unwrap_or(ext.dialect == FileDialectProfile::MicroFocus);
    let mut cfg = LineSequentialConfig::new(&spec.file_name, build.lock_id, build.rec_layout);
    cfg.optionality = build.opt;
    cfg.trailing_spaces = env_opts.trailing_spaces;
    cfg.null_escapes = if RuntimeEnvLookup.get_var("COB_LS_NULLS").is_some() {
        env_opts.null_escapes
    } else if is_mf {
        coblang_fileio::NullEscapePolicy::NullPrefixControlBytes
    } else {
        env_opts.null_escapes
    };
    cfg.io_policy = LineSequentialIoPolicy::AllowInPlaceRewrite;
    cfg.split_policy = if RuntimeEnvLookup.get_var("COB_LS_SPLIT").is_some()
        || RuntimeEnvLookup.get_var("COB_LS_TRUNCATE").is_some()
    {
        env_opts.split_policy
    } else if is_mf {
        LineSplitPolicy::SplitWithStatus00
    } else {
        env_opts.split_policy
    };
    cfg.tab_policy = env_opts.tab_policy;
    cfg.control_validation = env_opts.control_validation;
    cfg.mf_line_advancing = is_mf && spec.print_mode == HirPrintAdvancingMode::LineAdvancing;
    cfg.lock_mode = build.lmode;
    let backend: Box<dyn coblang_fileio::StorageBackend> =
        if crate::wasm_host_abi::is_memory_vfs_mode_active() {
            Box::new(coblang_fileio::global_memory_vfs().clone())
        } else {
            Box::new(coblang_fileio::OsFileSystem)
        };
    LineSequentialFileEngine::with_backend(cfg, backend, locks)
}

/// Builds a boxed [`IsamRuntimeAdapter`] for an `ORGANIZATION IS INDEXED` connector.
///
/// # Arguments
///
/// * `spec` - Decoded connector wire spec.
/// * `ext` - Extended per-key collation metadata.
///
/// # Errors
///
/// Returns `CoblangError` if an input constraint, I/O operation, or lowering invariant fails.
fn build_indexed_adapter(
    spec: &FileConnectorWireSpec,
    ext: &FileConnectorWireExt,
) -> Result<ConnectorEngine> {
    build_indexed_adapter_with_key_col(spec, ext, &WireKeyCollationOverride::InheritFile, &[])
}

/// Applies an optional [`WireKeyCollationOverride`] onto `kspec`.
///
/// # Arguments
///
/// * `kspec` - Base [`KeySpec`].
/// * `apply_col` - Whether collation applies to this key.
/// * `ovr` - Per-key [`WireKeyCollationOverride`].
const fn apply_wire_key_col_override(
    kspec: KeySpec,
    apply_col: bool,
    ovr: &WireKeyCollationOverride,
) -> KeySpec {
    match ovr {
        WireKeyCollationOverride::BinaryUnsignedLe => {
            kspec.with_numeric_ordering(KeyNumericOrdering::UnsignedLittleEndian)
        }
        WireKeyCollationOverride::BinarySignedLe => {
            kspec.with_numeric_ordering(KeyNumericOrdering::SignedLittleEndian)
        }
        WireKeyCollationOverride::BinarySignedBe => {
            kspec.with_numeric_ordering(KeyNumericOrdering::SignedBigEndian)
        }
        WireKeyCollationOverride::NativeAscii if apply_col => {
            kspec.with_collating_override(CollatingSequence::native())
        }
        WireKeyCollationOverride::CustomRanks(ranks) if apply_col => {
            kspec.with_collating_override(CollatingSequence::custom(CollatingId::new(3), *ranks))
        }
        WireKeyCollationOverride::InheritFile
        | WireKeyCollationOverride::NativeAscii
        | WireKeyCollationOverride::CustomRanks(_) => kspec,
    }
}

/// Builds a boxed [`IsamRuntimeAdapter`] with optional per-key [`WireKeyCollationOverride`]s.
///
/// # Arguments
///
/// * `spec` - Decoded connector wire spec.
/// * `ext` - Extended per-key collation metadata.
/// * `pk_ovr` - Primary key collation override.
/// * `alt_ovrs` - Per-alternate-key collation overrides.
///
/// # Errors
///
/// Returns `CoblangError` if `fixed`, `varying` or a downstream fallible operation fails.
fn build_indexed_adapter_with_key_col(
    spec: &FileConnectorWireSpec,
    ext: &FileConnectorWireExt,
    pk_ovr: &WireKeyCollationOverride,
    alt_ovrs: &[WireKeyCollationOverride],
) -> Result<ConnectorEngine> {
    let bounds = match spec.record_format {
        HirRecordFormat::Fixed => RecordBounds::fixed(spec.max_record_bytes)?,
        HirRecordFormat::Varying => {
            RecordBounds::varying(spec.min_record_bytes, spec.max_record_bytes)?
        }
    };
    let pk_segs = convert_isam_segments(&spec.primary_key_segments)?;
    let pk_spec = apply_wire_key_col_override(
        KeySpec::try_new(pk_segs, DuplicateKeyPolicy::Unique)?
            .with_collation(ext.primary_apply_collation),
        ext.primary_apply_collation,
        pk_ovr,
    );
    let mut alt_specs = Vec::with_capacity(spec.alternate_keys.len());
    for (idx, ak) in spec.alternate_keys.iter().enumerate() {
        let segs = convert_isam_segments(&ak.segments)?;
        let dup_pol = if ak.duplicates == HirDuplicateKeyPolicy::WithDuplicates {
            DuplicateKeyPolicy::AllowedFifo
        } else {
            DuplicateKeyPolicy::Unique
        };
        let apply_col = ext.alt_apply_collation.get(idx).copied().unwrap_or(true);
        let kspec = apply_wire_key_col_override(
            KeySpec::try_new(segs, dup_pol)?.with_collation(apply_col),
            apply_col,
            alt_ovrs
                .get(idx)
                .unwrap_or(&WireKeyCollationOverride::InheritFile),
        );
        let kspec = attach_key_suppression(kspec, ak.suppression.as_ref());
        alt_specs.push(kspec);
    }
    let collating = spec
        .collating_ranks
        .map_or_else(CollatingSequence::native, |ranks| {
            CollatingSequence::custom(CollatingId::new(2), ranks)
        });
    let schema = IsamSchema::try_new(bounds, pk_spec, alt_specs, collating)?;
    let isam_acc = match spec.access_mode {
        HirFileAccessMode::Sequential => IsamAccessMode::Sequential,
        HirFileAccessMode::Random => IsamAccessMode::Random,
        HirFileAccessMode::Dynamic => IsamAccessMode::Dynamic,
    };
    let isam_opt = match spec.optionality {
        HirFileOptionality::Required => IsamFileOptionality::Required,
        HirFileOptionality::Optional => IsamFileOptionality::Optional,
    };
    let dup_policy = if matches!(
        ext.dialect,
        FileDialectProfile::GnuStandard | FileDialectProfile::GcIsam
    ) {
        DuplicateStatusPolicy::GnuBdb
    } else {
        DuplicateStatusPolicy::Iso85
    };
    let placeholder_path = PathBuf::from(&spec.file_name);
    let mut file = if crate::wasm_host_abi::is_memory_vfs_mode_active() {
        IsamFile::new_vfs(
            coblang_fileio::global_memory_vfs().clone(),
            &placeholder_path,
            schema.clone(),
            isam_acc,
            isam_opt,
        )
    } else {
        IsamFile::new_disk(&placeholder_path, schema.clone(), isam_acc, isam_opt)
    };
    file.set_duplicate_status_policy(dup_policy);
    Ok(ConnectorEngine::Indexed(Box::new(IsamRuntimeAdapter {
        file_name: spec.file_name.clone(),
        schema,
        access_mode: isam_acc,
        optionality: isam_opt,
        dup_policy,
        is_gc_isam: ext.dialect == FileDialectProfile::GcIsam,
        file,
        bound_path: placeholder_path,
        open_mode: None,
        closed_with_lock: false,
        active_kor: 0,
        last_status: FileStatusKind::Success00.code(),
    })))
}

/// Resolves merged [`IoFileFormatOverride`] from `IX_OPTIONS`, `IO_<path_stem>`, and `IO_<file_name>`.
///
/// # Arguments
///
/// * `file_name` - Logical COBOL connector name.
/// * `resolved_path` - Optional resolved physical path whose stem may carry `IO_<STEM>`.
fn resolve_effective_io_override(
    file_name: &str,
    resolved_path: Option<&Path>,
) -> IoFileFormatOverride {
    let mut merged = RuntimeEnvLookup
        .get_var("IX_OPTIONS")
        .map_or_else(IoFileFormatOverride::default, |val| {
            parse_io_file_override_str(&val)
        });
    if let Some(p) = resolved_path
        && let Some(stem) = p.file_name().and_then(|s| s.to_str())
    {
        merged.merge_from(parse_io_file_override(stem, &RuntimeEnvLookup));
    }
    merged.merge_from(parse_io_file_override(file_name, &RuntimeEnvLookup));
    merged
}

/// Attaches a sparse [`KeySuppression`] rule to `kspec` when `suppression` is present.
///
/// # Arguments
///
/// * `kspec` - Base [`KeySpec`].
/// * `suppression` - Optional HIR `SUPPRESS WHEN` specification.
fn attach_key_suppression(kspec: KeySpec, suppression: Option<&HirAltKeySuppression>) -> KeySpec {
    let full_len = kspec.total_byte_len();
    match suppression {
        None => kspec,
        Some(HirAltKeySuppression::WhenAllByte(b)) => {
            kspec.with_suppression(KeySuppression::WhenAllByte(*b))
        }
        Some(HirAltKeySuppression::WhenExactBytes(bs)) => {
            let prefix: Vec<u8> = bs.iter().copied().take(full_len).collect();
            kspec.with_suppression(KeySuppression::WhenExactPadded(prefix))
        }
    }
}

/// Converts HIR key segments into validated [`KeySegmentSpec`]s.
///
/// # Arguments
///
/// * `segs` - HIR key segments.
///
/// # Errors
///
/// Returns `CoblangError` if `try_new` or a downstream fallible operation fails.
fn convert_isam_segments(segs: &[HirKeySegment]) -> Result<Vec<KeySegmentSpec>> {
    let default_seg = [HirKeySegment {
        offset: 0,
        length: 1,
    }];
    let eff_segs = if segs.is_empty() { &default_seg } else { segs };
    let mut out = Vec::with_capacity(eff_segs.len());
    for s in eff_segs {
        out.push(KeySegmentSpec::try_new(s.offset, s.length)?);
    }
    Ok(out)
}

/// Maps HIR sharing clauses and `OPEN ... SHARING` option codes to [`LockSharingMode`].
///
/// # Arguments
///
/// * `sharing` - Optional connector-level `SHARING WITH` mode.
/// * `opt_code` - `HirOpenOption` integer code (`4` = `AllOther`, `5` = `NoOther`, `6` = `ReadOnly`).
const fn map_sharing_mode(
    sharing: Option<HirFileSharingMode>,
    opt_code: i32,
) -> Option<LockSharingMode> {
    match opt_code {
        4 => Some(LockSharingMode::AllOther),
        5 => Some(LockSharingMode::NoOther),
        6 => Some(LockSharingMode::ReadOnly),
        _ => match sharing {
            Some(HirFileSharingMode::AllOther) => Some(LockSharingMode::AllOther),
            Some(HirFileSharingMode::NoOther) => Some(LockSharingMode::NoOther),
            Some(HirFileSharingMode::ReadOnly) => Some(LockSharingMode::ReadOnly),
            None => None,
        },
    }
}

/// Maps HIR lock and sharing modes to `coblang-fileio` [`LockMode`].
///
/// # Arguments
///
/// * `lock` - Declared `LOCK MODE`.
/// * `sharing` - Optional `SHARING WITH` mode.
const fn map_lock_mode(lock: HirFileLockMode, sharing: Option<HirFileSharingMode>) -> LockMode {
    let eff_sharing = map_sharing_mode(sharing, 0);
    let is_excl_sharing = match eff_sharing {
        Some(sh) => sh.is_exclusive(),
        None => false,
    };
    if matches!(lock, HirFileLockMode::Exclusive) || is_excl_sharing {
        LockMode::Exclusive
    } else if matches!(lock, HirFileLockMode::Manual) {
        LockMode::Manual
    } else {
        LockMode::Automatic
    }
}

/// Computes the [`WriteGateMode`] required for `(mode, lock_mode, eff_sharing)`.
///
/// # Arguments
///
/// * `mode` - Requested [`OpenMode`].
/// * `lock_mode` - Declared [`HirFileLockMode`].
/// * `eff_sharing` - Effective [`LockSharingMode`] combining `SELECT` and `OPEN` clauses.
#[must_use]
const fn resolve_write_gate_mode(
    mode: OpenMode,
    lock_mode: HirFileLockMode,
    eff_sharing: Option<LockSharingMode>,
) -> WriteGateMode {
    match mode {
        OpenMode::Input => match eff_sharing {
            Some(LockSharingMode::ReadOnly) => WriteGateMode::Shared,
            _ => WriteGateMode::Bypass,
        },
        OpenMode::Output | OpenMode::Io | OpenMode::Extend => match eff_sharing {
            Some(LockSharingMode::ReadOnly) => WriteGateMode::Exclusive,
            None if matches!(lock_mode, HirFileLockMode::Default) => WriteGateMode::Exclusive,
            _ => WriteGateMode::Shared,
        },
    }
}

/// Rebuilds sequential engines for path-specific format overrides and configures `LINAGE` prior to `OPEN`.
///
/// # Arguments
///
/// * `conn` - Target managed connector.
/// * `resolved_path` - Resolved physical path.
/// * `lin_vals` - `(body, footing, top, bottom)` `LINAGE` values.
/// * `locks` - Shared [`FileLockRegistry`].
///
/// # Errors
///
/// Returns `Err(FileStatusCode)` when validation, decoding, or execution fails.
fn prepare_sequential_and_linage_open(
    conn: &mut ManagedConnector,
    resolved_path: &Path,
    lin_vals: (i64, i64, i64, i64),
    locks: &FileLockRegistry,
) -> core::result::Result<(), FileStatusCode> {
    if matches!(
        conn.spec.organization,
        HirFileOrganization::LineSequential | HirFileOrganization::Sequential
    ) {
        let _ignored = build_connector_engine(&conn.spec, &conn.ext, conn.lock_id, locks.clone())
            .map(|fresh| {
                conn.engine = fresh;
                if let ConnectorEngine::Sequential(seq) = &mut conn.engine {
                    let path_ovr =
                        resolve_effective_io_override(&conn.spec.file_name, Some(resolved_path));
                    if path_ovr.is_mf_format.is_some() || path_ovr.is_advancing_type.is_some() {
                        seq.config_mut().advancing_mode = path_ovr.resolve_advancing_mode(
                            conn.ext.dialect == FileDialectProfile::MicroFocus,
                            coblang_fileio::AdvancingDeclaration::Unspecified,
                        );
                    }
                }
            });
    }

    if lin_vals.0 > 0
        && let ConnectorEngine::Sequential(seq) = &mut conn.engine
    {
        let body = usize::try_from(lin_vals.0).unwrap_or(1);
        let foot = (lin_vals.1 > 0).then(|| usize::try_from(lin_vals.1).unwrap_or(1));
        let top = usize::try_from(lin_vals.2.max(0)).unwrap_or(0);
        let bot = usize::try_from(lin_vals.3.max(0)).unwrap_or(0);
        let Ok(params) = LinageParams::try_new(body, foot, top, bot) else {
            return Err(FileStatusKind::PermanentError30.code());
        };
        seq.set_next_linage_params(params);
    }
    Ok(())
}

/// Maps an effective [`LockSharingMode`] override back to [`HirFileSharingMode`].
///
/// # Arguments
///
/// * `decl_sharing` - File-level declared [`HirFileSharingMode`].
/// * `eff_sharing` - Effective [`LockSharingMode`] after `OPEN ... SHARING` statement overrides.
#[must_use]
const fn resolve_effective_hir_sharing_mode(
    decl_sharing: Option<HirFileSharingMode>,
    eff_sharing: Option<LockSharingMode>,
) -> Option<HirFileSharingMode> {
    match eff_sharing {
        Some(LockSharingMode::AllOther) => Some(HirFileSharingMode::AllOther),
        Some(LockSharingMode::NoOther) => Some(HirFileSharingMode::NoOther),
        Some(LockSharingMode::ReadOnly) => Some(HirFileSharingMode::ReadOnly),
        None => decl_sharing,
    }
}

/// Per-statement `OPEN` parameters passed into [`execute_open_on_connector`].
#[derive(Debug, Clone, Copy)]
struct ConnectorOpenRequest<'a> {
    /// Dynamic `ASSIGN` variable slice (`None` when pointer is `NULL`).
    dyn_opt: Option<&'a [u8]>,
    /// Requested [`OpenMode`].
    mode: OpenMode,
    /// `HirOpenOption` integer code.
    opt_code: i32,
    /// `(body, footing, top, bottom)` `LINAGE` clause values.
    lin_vals: (i64, i64, i64, i64),
}

/// Executes `OPEN` against `conn`, handling path resolution, pipes, OS `flock`, WAL baseline, and `LINAGE`.
///
/// # Arguments
///
/// * `conn` - Target managed connector.
/// * `req` - [`ConnectorOpenRequest`] carrying dynamic `ASSIGN`, mode, option code, and `LINAGE` bounds.
/// * `locks` - Shared [`FileLockRegistry`].
/// * `tx_checkpoints` - Thread transactional checkpoint map.
/// * `out_lc` - Output `LINAGE-COUNTER` value when `LINAGE` is active.
fn execute_open_on_connector(
    conn: &mut ManagedConnector,
    req: ConnectorOpenRequest<'_>,
    locks: &FileLockRegistry,
    tx_checkpoints: &mut BTreeMap<PathBuf, TxCheckpoint>,
    out_lc: &mut Option<i64>,
) -> FileStatusCode {
    if conn.active_mode.is_some() {
        return FileStatusKind::AlreadyOpen41.code();
    }
    if conn.closed_with_lock {
        return FileStatusKind::ClosedWithLock38.code();
    }
    let (resolved_path, pipe_opt) = match resolve_connector_open_path(conn, req.dyn_opt, req.mode) {
        Ok(pair) => pair,
        Err(code) => return code,
    };
    if let Err(code) = prepare_sequential_and_linage_open(conn, &resolved_path, req.lin_vals, locks)
    {
        return code;
    }

    let eff_sharing = map_sharing_mode(conn.spec.sharing_mode, req.opt_code);
    let wants_exclusive = conn.spec.lock_mode == HirFileLockMode::Exclusive
        || conn.batch_hint == FileLockBatchHint::MassUpdate
        || req.opt_code == 3
        || eff_sharing.is_some_and(LockSharingMode::is_exclusive);
    let gate_mode = resolve_write_gate_mode(req.mode, conn.spec.lock_mode, eff_sharing);

    if req.opt_code == 6 && req.mode != OpenMode::Input {
        return FileStatusKind::OpenPermissionDenied37.code();
    }

    let vfs_active = crate::wasm_host_abi::is_memory_vfs_mode_active();
    let existed_before = pipe_opt.is_none() && crate::rt_pal::rt_fs_is_file(&resolved_path);
    if req.mode == OpenMode::Output && existed_before {
        capture_pre_truncate_checkpoint(tx_checkpoints, &resolved_path);
    } else if !vfs_active
        && existed_before
        && conn.spec.organization == HirFileOrganization::Indexed
        && !tx_checkpoints.contains_key(&resolved_path)
        && resolve_effective_io_override(&conn.spec.file_name, Some(&resolved_path)).with_rollback
            != Some(false)
    {
        maybe_recover_orphaned_isam_wal(&resolved_path);
    }
    let already_open_in_proc = pipe_opt.is_none() && locks.has_open_connectors(&resolved_path);
    let pre_locks = if has_cross_proc_lock_fs() && existed_before && !already_open_in_proc {
        match acquire_os_locks_for_path(&resolved_path, wants_exclusive, gate_mode) {
            Ok(hl) => Some(hl),
            Err(code) => return code,
        }
    } else {
        None
    };

    let isam_opts = IsamOpenPolicy {
        lock_mode: conn.spec.lock_mode,
        sharing_mode: resolve_effective_hir_sharing_mode(conn.spec.sharing_mode, eff_sharing),
        batch_hint: conn.batch_hint,
        exclusive: wants_exclusive,
    };
    let code = match &mut conn.engine {
        ConnectorEngine::Sequential(seq) => seq.open(&resolved_path, req.mode),
        ConnectorEngine::LineSequential(ls) => ls.open(&resolved_path, req.mode),
        ConnectorEngine::Relative(rel) => rel.open(&resolved_path, req.mode),
        ConnectorEngine::Indexed(isam) => open_isam_adapter(
            isam,
            &resolved_path,
            req.mode,
            locks,
            conn.lock_id,
            isam_opts,
        ),
    };

    let final_code = finalize_open_attempt(
        conn,
        code,
        OpenAttemptCommit {
            mode: req.mode,
            opt_code: req.opt_code,
            existed_before,
            wants_exclusive,
            gate_mode,
            in_proc_share: if already_open_in_proc {
                InProcessPathShare::AlreadyOpenInProcess
            } else {
                InProcessPathShare::FirstOpenInProcess
            },
            resolved_path,
            pipe_opt,
            pre_locks,
        },
        out_lc,
    );
    if conn.pipe.is_none() && is_status_success(final_code) {
        let p = active_path_or_empty(conn.active_path.as_deref());
        record_tx_open_baseline(
            tx_checkpoints,
            &mut conn.engine,
            &conn.spec.file_name,
            conn.spec.organization,
            p,
            req.mode,
            existed_before,
        );
    }
    final_code
}

/// Whether another connector in the current process already holds the target path open.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InProcessPathShare {
    /// No other connector in this process currently holds `resolved_path` open.
    FirstOpenInProcess,
    /// Another connector in this process already holds `resolved_path` open.
    AlreadyOpenInProcess,
}

/// Staged open-attempt resources and advisory-lock parameters committed by [`finalize_open_attempt`].
struct OpenAttemptCommit {
    /// Requested [`OpenMode`].
    mode: OpenMode,
    /// `HirOpenOption` integer code.
    opt_code: i32,
    /// Whether `resolved_path` existed prior to `open`.
    existed_before: bool,
    /// Whether an exclusive OS file lock is required.
    wants_exclusive: bool,
    /// Advisory [`WriteGateMode`] required on the file.
    gate_mode: WriteGateMode,
    /// Whether another connector in this process already holds `resolved_path` open.
    in_proc_share: InProcessPathShare,
    /// Resolved physical path.
    resolved_path: PathBuf,
    /// Optional pipe/stream attachment.
    pipe_opt: Option<PipeAttachment>,
    /// Pre-acquired OS advisory locks.
    pre_locks: Option<HeldOsLocks>,
}

impl OpenAttemptCommit {
    /// Constructs a synthetic [`OpenAttemptCommit`] for internal fallback branch tests.
    ///
    /// # Arguments
    ///
    /// * `mode` - Requested [`OpenMode`].
    /// * `wants_exclusive` - Whether an exclusive OS file lock is required.
    /// * `gate_mode` - Advisory [`WriteGateMode`].
    /// * `resolved_path` - Resolved physical path.
    /// * `pipe_opt` - Optional [`PipeAttachment`].
    #[must_use]
    const fn synthetic_test(
        mode: OpenMode,
        wants_exclusive: bool,
        gate_mode: WriteGateMode,
        resolved_path: PathBuf,
        pipe_opt: Option<PipeAttachment>,
    ) -> Self {
        Self {
            mode,
            opt_code: 0,
            existed_before: false,
            wants_exclusive,
            gate_mode,
            in_proc_share: InProcessPathShare::FirstOpenInProcess,
            resolved_path,
            pipe_opt,
            pre_locks: None,
        }
    }
}

/// Finalizes connector state and OS advisory locks following an engine `open` attempt.
///
/// # Arguments
///
/// * `conn` - Target connector.
/// * `code` - Raw engine status code.
/// * `commit` - Staged [`OpenAttemptCommit`] path, lock, and pipe state.
/// * `out_lc` - Output `LINAGE-COUNTER`.
fn finalize_open_attempt(
    conn: &mut ManagedConnector,
    mut code: FileStatusCode,
    commit: OpenAttemptCommit,
    out_lc: &mut Option<i64>,
) -> FileStatusCode {
    let OpenAttemptCommit {
        mode,
        opt_code,
        existed_before,
        wants_exclusive,
        gate_mode,
        in_proc_share,
        resolved_path,
        pipe_opt,
        pre_locks,
    } = commit;
    if is_status_success(code) {
        if !existed_before
            && pipe_opt.is_none()
            && conn.spec.optionality == HirFileOptionality::Optional
            && matches!(mode, OpenMode::Input | OpenMode::Io | OpenMode::Extend)
            && code == FileStatusKind::Success00.code()
        {
            code = FileStatusKind::SuccessOptionalFile05.code();
        }
        if matches!(opt_code, 1 | 2) {
            code = FileStatusKind::SuccessNonReel07.code();
        }
        let held_locks = if pre_locks.is_some() {
            pre_locks
        } else if has_cross_proc_lock_fs()
            && pipe_opt.is_none()
            && in_proc_share == InProcessPathShare::FirstOpenInProcess
            && crate::rt_pal::rt_fs_exists(&resolved_path)
        {
            match acquire_os_locks_for_path(&resolved_path, wants_exclusive, gate_mode) {
                Ok(hl) => Some(hl),
                Err(conflict) => {
                    let _ignored = close_engine_only(&mut conn.engine, CloseDisposition::Normal);
                    return conflict;
                }
            }
        } else {
            None
        };
        conn.active_mode = Some(mode);
        conn.active_path = Some(resolved_path);
        conn.os_locks = held_locks;
        conn.pipe = pipe_opt;
        conn.env_cache.set(CachedConnectorEnv::default());
        if let ConnectorEngine::Sequential(seq) = &conn.engine
            && let Some(lc) = seq.linage_counter()
        {
            *out_lc = i64::try_from(lc).ok();
        }
    } else if let Some(hl) = pre_locks {
        release_held_os_locks(hl);
    } else if let Some(pipe) = pipe_opt {
        finish_pipe_attachment(pipe);
    }
    code
}

/// Environment lookup wrapper masking `COB_FILE_PATH` so multi-directory probing runs once.
struct EnvWithoutCobFilePath;

impl EnvLookup for EnvWithoutCobFilePath {
    /// Delegates all variables except `COB_FILE_PATH` to [`RuntimeEnvLookup`].
    ///
    /// # Arguments
    ///
    /// * `name` - Environment variable name.
    fn get_var(&self, name: &str) -> Option<String> {
        if name == "COB_FILE_PATH" {
            None
        } else {
            RuntimeEnvLookup.get_var(name)
        }
    }
}

/// Resolves a connector's `ASSIGN TO` path (and optional pipe / standard stream / concatenation) at `OPEN`.
///
/// # Arguments
///
/// * `conn` - Target connector (updates `last_assign_label` and `last_assign_display`).
/// * `dyn_opt` - Dynamic `ASSIGN` variable bytes (`None` when pointer is `NULL`).
/// * `mode` - Requested [`OpenMode`].
///
/// # Errors
///
/// Returns `Err(Option<PipeAttachment>), FileStatusCode)` when validation, decoding, or execution fails.
fn resolve_connector_open_path(
    conn: &mut ManagedConnector,
    dyn_opt: Option<&[u8]>,
    mode: OpenMode,
) -> core::result::Result<(PathBuf, Option<PipeAttachment>), FileStatusCode> {
    let assign_src = build_assign_source_and_labels(conn, dyn_opt)?;
    let orig_name = if conn.ext.dyn_storage == DynamicAssignStorageKind::UnsetImplicit {
        conn.ext
            .dyn_var_name
            .clone()
            .unwrap_or_else(|| conn.last_assign_label.clone())
    } else {
        conn.last_assign_label.clone()
    };
    let mut cfg = AssignResolutionConfig::default();
    if env_flag_disabled(&RuntimeEnvLookup, "COB_FILE_MAPPING")
        || conn.ext.dyn_storage == DynamicAssignStorageKind::UnsetImplicit
    {
        cfg.literal_env_policy = LiteralEnvPolicy::LiteralOnly;
    }

    let resolved = resolve_assign_target(
        &conn.spec.file_name,
        &assign_src,
        cfg,
        &EnvWithoutCobFilePath,
    )
    .map_err(|_err| make_status_code(*b"31"))?;

    match resolved.target {
        ResolvedAssignTarget::FilesystemPath(p) => {
            let p_str = p.to_string_lossy().into_owned();
            if matches!(mode, OpenMode::Input | OpenMode::Io)
                && matches!(
                    conn.spec.organization,
                    HirFileOrganization::Sequential | HirFileOrganization::LineSequential
                )
                && let Some(parts) = split_concatenated_paths(&p_str, &RuntimeEnvLookup)
            {
                conn.last_assign_label.clone_from(&p_str);
                conn.last_assign_display = if p_str != orig_name && !orig_name.is_empty() {
                    format!("'{orig_name}' => {p_str}")
                } else {
                    format!("'{p_str}'")
                };
                return build_concatenated_input_temp(conn, &parts, mode == OpenMode::Io);
            }
            let prefer_existing = matches!(mode, OpenMode::Input | OpenMode::Io);
            let final_path =
                resolve_cob_file_path_with_probe(&p, &RuntimeEnvLookup, true, |cand| {
                    if prefer_existing {
                        crate::rt_pal::rt_fs_exists(cand)
                    } else {
                        crate::rt_pal::rt_fs_exists(cand)
                            || cand.parent().is_some_and(crate::rt_pal::rt_fs_is_dir)
                    }
                });
            let final_str = final_path.to_string_lossy().into_owned();
            let was_mapped = matches!(
                resolved.origin,
                AssignResolutionOrigin::DdUpperEnv
                    | AssignResolutionOrigin::DdLowerEnv
                    | AssignResolutionOrigin::DirectEnv
            ) || final_str != p_str
                || (conn.ext.dyn_storage == DynamicAssignStorageKind::UnsetImplicit
                    && final_str != orig_name);
            conn.last_assign_label.clone_from(&final_str);
            conn.last_assign_display =
                if was_mapped && final_str != orig_name && !orig_name.is_empty() {
                    format!("'{orig_name}' => {final_str}")
                } else {
                    format!("'{final_str}'")
                };
            Ok((final_path, None))
        }
        ResolvedAssignTarget::StandardDevice(dev) => open_standard_stream_target(conn, dev, mode),
        ResolvedAssignTarget::Pipe { direction, command } => {
            open_pipe_command_target(conn, direction, &command, mode)
        }
    }
}

/// Validates dynamic/static `ASSIGN` inputs and populates initial `last_assign_label` / `last_assign_display`.
///
/// # Arguments
///
/// * `conn` - Target connector.
/// * `dyn_opt` - Dynamic `ASSIGN` variable bytes (`None` if pointer is `NULL`).
///
/// # Errors
///
/// Returns `Err(FileStatusCode)` when validation, decoding, or execution fails.
fn build_assign_source_and_labels(
    conn: &mut ManagedConnector,
    dyn_opt: Option<&[u8]>,
) -> core::result::Result<AssignSource, FileStatusCode> {
    match &conn.spec.assign {
        WireAssignKind::Literal(s) => {
            conn.last_assign_label.clone_from(s);
            conn.last_assign_display = format!("'{s}'");
            Ok(AssignSource::Literal(s.clone()))
        }
        WireAssignKind::ExternalEnv(s) | WireAssignKind::EnvOrLiteral(s) => {
            conn.last_assign_label.clone_from(s);
            conn.last_assign_display = format!("'{s}'");
            Ok(AssignSource::ExternalName(s.clone()))
        }
        WireAssignKind::DisplayDevice => {
            conn.last_assign_label = String::from("DISPLAY");
            conn.last_assign_display = String::from("'DISPLAY'");
            Ok(AssignSource::Device(StandardDevice::DisplayStdout))
        }
        WireAssignKind::KeyboardDevice => {
            conn.last_assign_label = String::from("KEYBOARD");
            conn.last_assign_display = String::from("'KEYBOARD'");
            Ok(AssignSource::Device(StandardDevice::KeyboardStdin))
        }
        WireAssignKind::DynamicBuffer => {
            if conn.ext.dyn_storage == DynamicAssignStorageKind::UnsetImplicit {
                let var = conn
                    .ext
                    .dyn_var_name
                    .clone()
                    .unwrap_or_else(|| conn.spec.file_name.clone());
                let sanitized: String = var
                    .chars()
                    .map(|c| {
                        if c.is_ascii_alphanumeric() || c == '_' {
                            c
                        } else {
                            '_'
                        }
                    })
                    .collect();
                for cand in [
                    format!("DD_{sanitized}"),
                    format!("dd_{sanitized}"),
                    sanitized,
                    var.clone(),
                ] {
                    if let Some(val) = RuntimeEnvLookup.get_var(&cand) {
                        let trimmed = val.trim_matches(|c: char| c == ' ' || c == '\0');
                        if !trimmed.is_empty() {
                            conn.last_assign_label = String::from(trimmed);
                            conn.last_assign_display = if trimmed == var {
                                format!("'{var}'")
                            } else {
                                format!("'{var}' => {trimmed}")
                            };
                            return Ok(AssignSource::Literal(String::from(trimmed)));
                        }
                    }
                }
                conn.last_assign_label.clone_from(&var);
                conn.last_assign_display = format!("'{var}'");
                return Ok(AssignSource::Literal(var));
            }
            let Some(dyn_bytes) = dyn_opt else {
                conn.last_assign_label = String::from("field with NULL address");
                conn.last_assign_display = String::from("'field with NULL address'");
                return Err(make_status_code(*b"31"));
            };
            let nul_cut = dyn_bytes
                .iter()
                .position(|&b| b == 0)
                .and_then(|i| dyn_bytes.get(..i))
                .unwrap_or(dyn_bytes);
            if nul_cut.is_empty() {
                conn.last_assign_label.clear();
                conn.last_assign_display = String::from("''");
                return Err(make_status_code(*b"31"));
            }
            if nul_cut.iter().all(|&b| b == b' ') {
                conn.last_assign_label = String::from(" ");
                conn.last_assign_display = String::from("' '");
                return Err(make_status_code(*b"31"));
            }
            Ok(AssignSource::DynamicVariable(dyn_bytes.to_vec()))
        }
    }
}

/// Concatenates `parts` into a temporary staging file for `COB_SEQ_CONCAT_NAME` `OPEN INPUT` / `OPEN I-O`.
///
/// # Arguments
///
/// * `conn` - Target connector.
/// * `parts` - Component file path strings.
/// * `write_back` - `true` when `OPEN I-O` should write modified slices back to `parts` on `CLOSE`.
///
/// # Errors
///
/// Returns `Err(Option<PipeAttachment>), FileStatusCode)` when validation, decoding, or execution fails.
fn build_concatenated_input_temp(
    conn: &ManagedConnector,
    parts: &[String],
    write_back: bool,
) -> core::result::Result<(PathBuf, Option<PipeAttachment>), FileStatusCode> {
    let mut combined = Vec::new();
    let mut spans = Vec::new();
    for part in parts {
        let resolved =
            resolve_cob_file_path_with_probe(Path::new(part), &RuntimeEnvLookup, true, |c| {
                crate::rt_pal::rt_fs_exists(c)
            });
        match crate::rt_pal::rt_fs_read(&resolved) {
            Ok(bytes) => {
                if write_back {
                    spans.push((resolved, bytes.len()));
                }
                combined.extend_from_slice(&bytes);
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                if conn.spec.optionality == HirFileOptionality::Required {
                    return Err(FileStatusKind::FileNotFound35.code());
                }
                if write_back {
                    spans.push((resolved, 0));
                }
            }
            Err(_) => return Err(FileStatusKind::PermanentError30.code()),
        }
    }
    let tmp = make_temp_pipe_path("concat");
    crate::rt_pal::rt_fs_write(&tmp, &combined)
        .map_err(|_err| FileStatusKind::PermanentError30.code())?;
    Ok((
        tmp.clone(),
        Some(PipeAttachment::InputTemp {
            temp_path: tmp,
            concat_parts: spans,
        }),
    ))
}

/// Prepares a [`PipeAttachment::StandardStream`] for `STDOUT`, `STDERR`, or `STDIN`.
///
/// # Arguments
///
/// * `conn` - Target connector.
/// * `dev` - Resolved [`StandardDevice`].
/// * `mode` - Requested [`OpenMode`].
///
/// # Errors
///
/// Returns `Err(Option<PipeAttachment>), FileStatusCode)` when validation, decoding, or execution fails.
fn open_standard_stream_target(
    conn: &ManagedConnector,
    dev: StandardDevice,
    mode: OpenMode,
) -> core::result::Result<(PathBuf, Option<PipeAttachment>), FileStatusCode> {
    if !matches!(
        conn.spec.organization,
        HirFileOrganization::LineSequential | HirFileOrganization::Sequential
    ) {
        return Err(FileStatusKind::OpenPermissionDenied37.code());
    }
    match dev {
        StandardDevice::DisplayStdout | StandardDevice::SyserrStderr => {
            if !matches!(mode, OpenMode::Output | OpenMode::Extend) {
                return Err(FileStatusKind::OpenPermissionDenied37.code());
            }
            let tmp = make_temp_pipe_path("std");
            crate::rt_pal::rt_fs_write(&tmp, b"")
                .map_err(|_err| FileStatusKind::PermanentError30.code())?;
            Ok((
                tmp.clone(),
                Some(PipeAttachment::StandardStream {
                    temp_path: tmp,
                    device: dev,
                    forwarded_bytes: 0,
                }),
            ))
        }
        StandardDevice::KeyboardStdin => {
            if mode != OpenMode::Input {
                return Err(FileStatusKind::OpenPermissionDenied37.code());
            }
            let tmp = make_temp_pipe_path("stdin");
            crate::rt_pal::rt_fs_write(&tmp, b"")
                .map_err(|_err| FileStatusKind::PermanentError30.code())?;
            Ok((
                tmp.clone(),
                Some(PipeAttachment::StandardStream {
                    temp_path: tmp,
                    device: dev,
                    forwarded_bytes: 0,
                }),
            ))
        }
    }
}

/// Normalizes a leading path-qualified program token (`./prog    HELLO` -> `.\prog.exe    HELLO`)
/// for Windows `cmd.exe /D /S /C` pipe execution while leaving arguments and bare commands (`sh ./p`) untouched.
///
/// # Arguments
///
/// * `command` - Pipe shell command string following `<`, `>`, or `|`.
/// * `is_file_fn` - Predicate testing whether a candidate path exists as a regular file.
#[must_use]
pub fn normalize_windows_pipe_command_with_probe(
    command: &str,
    is_file_fn: &dyn Fn(&Path) -> bool,
) -> String {
    let trimmed = command.trim_start();
    let split_idx = trimmed.find(char::is_whitespace).unwrap_or(trimmed.len());
    let (first, rest) = trimmed.split_at(split_idx);
    if !first.contains(['/', '\\']) {
        return String::from(trimmed);
    }
    let mut win_prog = first.replace('/', "\\");
    if !is_file_fn(Path::new(&win_prog)) {
        let exe_cand = format!("{win_prog}.exe");
        if is_file_fn(Path::new(&exe_cand)) {
            win_prog = exe_cand;
        }
    }
    format!("{win_prog}{rest}")
}

/// Checks whether the leading program token in `cmd` specifies an explicit relative/absolute path
/// where neither `<first>` nor `<first>.exe` exists.
///
/// # Arguments
///
/// * `cmd` - Trimmed command string.
/// * `exists_fn` - Predicate testing whether a candidate path exists.
#[must_use]
pub fn is_missing_local_command_with_probe(cmd: &str, exists_fn: &dyn Fn(&Path) -> bool) -> bool {
    let Some(first) = cmd.split_whitespace().next() else {
        return true;
    };
    if !first.contains(['/', '\\']) {
        return false;
    }
    !exists_fn(Path::new(first))
        && !exists_fn(Path::new(&format!("{first}.exe")))
        && !exists_fn(Path::new(&format!("{first}.wasm")))
}

/// Builds a cross-platform shell `Command` (`cmd.exe /D /S /C "<command>"` on Windows, `sh -c` on Unix) for pipe `ASSIGN`s.
///
/// # Arguments
///
/// * `command` - Shell command string following `<`, `>`, or `|`.
#[cfg(not(target_family = "wasm"))]
fn build_pipe_shell_command(command: &str) -> Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;

        let norm = normalize_windows_pipe_command_with_probe(command, &Path::is_file);
        let mut cmd = Command::new("cmd");
        cmd.args(["/D", "/S", "/C"]).raw_arg(format!("\"{norm}\""));
        cmd
    }
    #[cfg(not(windows))]
    {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", command]);
        cmd
    }
}

/// Spawns or stages a `< cmd`, `> cmd`, or `| cmd` shell pipe for `OPEN`.
///
/// # Arguments
///
/// * `conn` - Target connector.
/// * `direction` - Parsed [`PipeDirection`].
/// * `command` - Shell command string.
/// * `mode` - Requested [`OpenMode`].
///
/// # Errors
///
/// Returns `Err(Option<PipeAttachment>), FileStatusCode)` when validation, decoding, or execution fails.
fn open_pipe_command_target(
    conn: &ManagedConnector,
    direction: PipeDirection,
    command: &str,
    mode: OpenMode,
) -> core::result::Result<(PathBuf, Option<PipeAttachment>), FileStatusCode> {
    if !matches!(
        conn.spec.organization,
        HirFileOrganization::LineSequential | HirFileOrganization::Sequential
    ) {
        return Err(FileStatusKind::OpenPermissionDenied37.code());
    }
    #[cfg(target_family = "wasm")]
    {
        open_wasm_rpc_pipe_command_target(direction, command, mode)
    }
    #[cfg(not(target_family = "wasm"))]
    match direction {
        PipeDirection::ReadFromCommand => {
            if mode != OpenMode::Input {
                return Err(FileStatusKind::OpenPermissionDenied37.code());
            }
            let out = build_pipe_shell_command(command)
                .stderr(Stdio::null())
                .output()
                .map_err(|_err| FileStatusKind::OpenPermissionDenied37.code())?;
            let tmp = make_temp_pipe_path("in");
            fs::write(&tmp, &out.stdout).map_err(|_err| FileStatusKind::PermanentError30.code())?;
            Ok((
                tmp.clone(),
                Some(PipeAttachment::InputTemp {
                    temp_path: tmp,
                    concat_parts: Vec::new(),
                }),
            ))
        }
        PipeDirection::WriteToCommand => {
            if !matches!(mode, OpenMode::Output | OpenMode::Extend) {
                return Err(FileStatusKind::OpenPermissionDenied37.code());
            }
            let cmd = command.trim_start_matches('>').trim();
            spawn_output_pipe_attachment(cmd)
        }
        PipeDirection::BidirectionalCommand => {
            if mode == OpenMode::Input {
                let out = build_pipe_shell_command(command)
                    .stderr(Stdio::null())
                    .output()
                    .map_err(|_err| FileStatusKind::OpenPermissionDenied37.code())?;
                let tmp = make_temp_pipe_path("in");
                fs::write(&tmp, &out.stdout)
                    .map_err(|_err| FileStatusKind::PermanentError30.code())?;
                return Ok((
                    tmp.clone(),
                    Some(PipeAttachment::InputTemp {
                        temp_path: tmp,
                        concat_parts: Vec::new(),
                    }),
                ));
            }
            if mode == OpenMode::Io {
                let child = build_pipe_shell_command(command)
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::null())
                    .spawn()
                    .map_err(|_err| FileStatusKind::OpenPermissionDenied37.code())?;
                return finish_bidi_pipe_open(child);
            }
            spawn_output_pipe_attachment(command)
        }
    }
}

/// Stages `< cmd`, `> cmd`, or `| cmd` shell pipes on WebAssembly via `COBLANG_WASM_HOST_RPC_DIR`.
///
/// # Arguments
///
/// * `direction` - Parsed [`PipeDirection`].
/// * `command` - Shell command string.
/// * `mode` - Requested [`OpenMode`].
///
/// # Errors
///
/// Returns `Err(Option<PipeAttachment>), FileStatusCode)` when validation, decoding, or execution fails.
#[cfg(target_family = "wasm")]
fn open_wasm_rpc_pipe_command_target(
    direction: PipeDirection,
    command: &str,
    mode: OpenMode,
) -> core::result::Result<(PathBuf, Option<PipeAttachment>), FileStatusCode> {
    match direction {
        PipeDirection::ReadFromCommand => {
            if mode != OpenMode::Input {
                return Err(FileStatusKind::OpenPermissionDenied37.code());
            }
            let Some((_, stdout)) =
                crate::wasm_host_abi::try_wasm_host_rpc_exec(command, Some(&[]), true)
            else {
                return Err(FileStatusKind::OpenPermissionDenied37.code());
            };
            let tmp = make_temp_pipe_path("in");
            crate::rt_pal::rt_fs_write(&tmp, &stdout)
                .map_err(|_err| FileStatusKind::PermanentError30.code())?;
            Ok((
                tmp.clone(),
                Some(PipeAttachment::InputTemp {
                    temp_path: tmp,
                    concat_parts: Vec::new(),
                }),
            ))
        }
        PipeDirection::WriteToCommand => {
            if !matches!(mode, OpenMode::Output | OpenMode::Extend) {
                return Err(FileStatusKind::OpenPermissionDenied37.code());
            }
            let cmd = command.trim_start_matches('>').trim();
            if is_missing_local_command(cmd) {
                return Err(FileStatusKind::OpenPermissionDenied37.code());
            }
            let _ignored = HostStdoutWriter.flush();
            let tmp = make_temp_pipe_path("out");
            crate::rt_pal::rt_fs_write(&tmp, b"")
                .map_err(|_err| FileStatusKind::PermanentError30.code())?;
            Ok((
                tmp.clone(),
                Some(PipeAttachment::WasmHostRpcPipe {
                    temp_path: tmp,
                    command: String::from(cmd),
                    is_bidi: false,
                    stdin_buf: Vec::new(),
                    stdout_reader: None,
                }),
            ))
        }
        PipeDirection::BidirectionalCommand => {
            if mode == OpenMode::Input {
                let Some((_, stdout)) =
                    crate::wasm_host_abi::try_wasm_host_rpc_exec(command, Some(&[]), true)
                else {
                    return Err(FileStatusKind::OpenPermissionDenied37.code());
                };
                let tmp = make_temp_pipe_path("in");
                crate::rt_pal::rt_fs_write(&tmp, &stdout)
                    .map_err(|_err| FileStatusKind::PermanentError30.code())?;
                return Ok((
                    tmp.clone(),
                    Some(PipeAttachment::InputTemp {
                        temp_path: tmp,
                        concat_parts: Vec::new(),
                    }),
                ));
            }
            let _ignored = HostStdoutWriter.flush();
            let tmp = make_temp_pipe_path("bidi");
            crate::rt_pal::rt_fs_write(&tmp, b"")
                .map_err(|_err| FileStatusKind::PermanentError30.code())?;
            Ok((
                tmp.clone(),
                Some(PipeAttachment::WasmHostRpcPipe {
                    temp_path: tmp,
                    command: String::from(command),
                    is_bidi: mode == OpenMode::Io,
                    stdin_buf: Vec::new(),
                    stdout_reader: None,
                }),
            ))
        }
    }
}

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
fn finish_bidi_pipe_open(
    mut child: Child,
) -> core::result::Result<(PathBuf, Option<PipeAttachment>), FileStatusCode> {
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
fn spawn_output_pipe_attachment(
    cmd: &str,
) -> core::result::Result<(PathBuf, Option<PipeAttachment>), FileStatusCode> {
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
fn is_missing_local_command(cmd: &str) -> bool {
    is_missing_local_command_with_probe(cmd, &crate::rt_pal::rt_fs_exists)
}

/// Generates a unique temporary file path for shell-pipe staging.
///
/// # Arguments
///
/// * `tag` - Direction tag (`"in"`, `"out"`, `"bidi"`, `"std"`, or `"concat"`).
fn make_temp_pipe_path(tag: &str) -> PathBuf {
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
fn acquire_os_locks_for_path(
    path: &Path,
    wants_exclusive: bool,
    gate_mode: WriteGateMode,
) -> core::result::Result<HeldOsLocks, FileStatusCode> {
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
fn acquire_write_gate_flock_in(
    gate_dir: &Path,
    path: &Path,
    exclusive: bool,
) -> core::result::Result<File, FileStatusCode> {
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
fn release_held_os_locks(locks: HeldOsLocks) {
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
fn acquire_os_flock(path: &Path, exclusive: bool) -> core::result::Result<File, FileStatusCode> {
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
fn release_os_flock(file: File) {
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

/// Bundled lock, sharing, and batching hints passed to [`open_isam_adapter`].
#[derive(Debug, Clone, Copy)]
struct IsamOpenPolicy {
    /// Declared connector [`HirFileLockMode`].
    lock_mode: HirFileLockMode,
    /// Optional declared [`HirFileSharingMode`].
    sharing_mode: Option<HirFileSharingMode>,
    /// Declared [`FileLockBatchHint`] (`MassUpdate` / `BulkAddition`).
    batch_hint: FileLockBatchHint,
    /// Whether an exclusive OS file lock is active on this open.
    exclusive: bool,
}

/// Computes `(CleanPageCacheCapacity, SharedCacheCoherency, PageWritePolicy)` from [`IsamOpenPolicy`].
///
/// # Arguments
///
/// * `pol` - Bundled [`IsamOpenPolicy`].
fn resolve_isam_tuning_policies(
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
fn open_isam_adapter(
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
fn classify_isam_open_error(err: &CoblangError, is_dir: bool) -> FileStatusKind {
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
fn close_managed_connector(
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
fn close_engine_only(engine: &mut ConnectorEngine, disp: CloseDisposition) -> FileStatusCode {
    match engine {
        ConnectorEngine::Sequential(s) => s.close(disp),
        ConnectorEngine::LineSequential(ls) => ls.close(disp),
        ConnectorEngine::Relative(r) => r.close(disp),
        ConnectorEngine::Indexed(i) => i.file.close(IsamCloseDisposition::Normal).code(),
    }
}

/// RAII guard temporarily setting POSIX `SIGPIPE` (`13`) to `SIG_IGN` (`1`) while writing to
/// a spawned pipe subprocess's `stdin`, restoring the prior disposition on drop.
#[cfg(unix)]
struct ScopedIgnoreSigpipe {
    /// Previous `SIGPIPE` disposition returned by `signal(13, 1)`.
    prev_handler: usize,
}

#[cfg(unix)]
impl ScopedIgnoreSigpipe {
    /// Installs `SIG_IGN` for `SIGPIPE` and returns a guard that restores the prior disposition.
    #[expect(
        unsafe_code,
        reason = "Audited POSIX `signal(SIGPIPE, SIG_IGN)` guard around pipe-child stdin writes."
    )]
    fn enter() -> Self {
        unsafe extern "C" {
            /// Installs a POSIX signal disposition for `sig`, returning the previous handler word.
            ///
            /// # Arguments
            ///
            /// * `sig` - POSIX signal number.
            /// * `handler` - Handler address or `SIG_DFL` (`0`) / `SIG_IGN` (`1`).
            fn signal(sig: core::ffi::c_int, handler: usize) -> usize;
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
fn sync_pipe_attachment(pipe: &mut PipeAttachment) {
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
fn finish_pipe_attachment(mut pipe: PipeAttachment) {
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
fn execute_read_on_connector(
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
fn try_read_special_pipe(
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
fn read_pipe_line_into_fd(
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
fn strip_line_ending(raw: &[u8]) -> &[u8] {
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
fn execute_isam_read(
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

/// Executes `WRITE` against `conn`.
///
/// # Arguments
///
/// * `conn` - Target connector.
/// * `rec_slice` - Record payload to write.
/// * `params` - [`ConnectorWriteParams`] specifying advancing and `RELATIVE KEY` inputs.
/// * `outs` - [`ConnectorWriteOutputs`] receiving updated `RELATIVE KEY`, `LINAGE-COUNTER`, and `AT END-OF-PAGE`.
fn execute_write_on_connector(
    conn: &mut ManagedConnector,
    rec_slice: &[u8],
    params: ConnectorWriteParams,
    outs: &mut ConnectorWriteOutputs<'_>,
) -> FileStatusCode {
    #[cfg(not(target_family = "wasm"))]
    if let Some(PipeAttachment::BidirectionalCommand { child, .. }) = &mut conn.pipe {
        let trimmed_end = rec_slice
            .iter()
            .rposition(|&b| b != b' ')
            .map_or(0, |i| i + 1);
        if let Some(sin) = child.stdin.as_mut() {
            #[cfg(unix)]
            let _sigpipe_guard = ScopedIgnoreSigpipe::enter();
            let line_bytes: Vec<u8> = rec_slice.iter().take(trimmed_end).copied().collect();
            let _ignored = sin.write_all(&line_bytes);
            let _ignored = sin.write_all(b"\n");
            let _ignored = sin.flush();
        }
        return FileStatusKind::Success00.code();
    }
    #[cfg(target_family = "wasm")]
    if let Some(PipeAttachment::WasmHostRpcPipe {
        is_bidi: true,
        stdin_buf,
        ..
    }) = &mut conn.pipe
    {
        let trimmed_end = rec_slice
            .iter()
            .rposition(|&b| b != b' ')
            .map_or(0, |i| i + 1);
        stdin_buf.extend(rec_slice.iter().take(trimmed_end).copied());
        stdin_buf.push(b'\n');
        return FileStatusKind::Success00.code();
    }
    let adv_spec = decode_advancing_spec(params.adv_kind, params.adv_count, conn.spec.print_mode);
    let status = match &mut conn.engine {
        ConnectorEngine::Sequential(seq) => {
            let seq_adv = if params.adv_kind == 0
                && seq.config_mut().linage.is_none()
                && seq.config_mut().advancing_mode != SequentialAdvancingMode::LineFeedPrinter
            {
                AdvancingSpec::NoneRaw
            } else {
                adv_spec
            };
            let res = seq.write_record(rec_slice, seq_adv);
            *outs.end_of_page = res.page_overflow == PageOverflowOutcome::EndOfPageReached;
            if let Some(lc) = res.linage_counter {
                *outs.linage_counter = i64::try_from(lc).unwrap_or(-1);
            }
            res.status
        }
        ConnectorEngine::LineSequential(ls) => {
            let ls_adv = if params.adv_kind == 0 {
                AdvancingSpec::DefaultSingleLine
            } else {
                adv_spec
            };
            ls.write_record(rec_slice, ls_adv)
        }
        ConnectorEngine::Relative(rel) => {
            if conn.spec.access_mode == HirFileAccessMode::Sequential {
                let res = rel.write_sequential(rec_slice);
                if let Some(sk) = res.slot_key {
                    *outs.rel_key = i64::try_from(sk.get()).unwrap_or(-1);
                }
                res.status
            } else {
                let raw_slot = u64::try_from(params.rel_key_in).unwrap_or(0);
                rel.write_keyed(raw_slot, rec_slice).status
            }
        }
        ConnectorEngine::Indexed(isam) => execute_isam_write(isam, rec_slice),
    };
    if is_status_success(status) {
        if conn.pipe.is_some() || conn.spec.sharing_mode.is_some() {
            flush_connector_buffers(&mut conn.engine);
        }
        if let Some(pipe) = &mut conn.pipe {
            sync_pipe_attachment(pipe);
        }
        maybe_sync_connector(conn);
    }
    status
}

/// Flushes buffered data to OS storage when `COB_SYNC` is enabled.
///
/// # Arguments
///
/// * `conn` - Active [`ManagedConnector`].
fn maybe_sync_connector(conn: &mut ManagedConnector) {
    if !conn.env_flags().sync_on_write() {
        return;
    }
    flush_connector_buffers(&mut conn.engine);
}

/// Executes `WRITE` on an [`IsamRuntimeAdapter`].
///
/// # Arguments
///
/// * `isam` - Mutable ISAM adapter.
/// * `rec_slice` - Record payload.
fn execute_isam_write(isam: &mut IsamRuntimeAdapter, rec_slice: &[u8]) -> FileStatusCode {
    isam.file.write(rec_slice).map_or_else(
        |_| FileStatusKind::PermanentError30.code(),
        FileStatusKind::code,
    )
}

/// Executes `REWRITE` against `conn`.
///
/// # Arguments
///
/// * `conn` - Target connector.
/// * `rec_slice` - Replacement record payload.
/// * `rel_key_in` - 1-based `RELATIVE KEY`.
fn execute_rewrite_on_connector(
    conn: &mut ManagedConnector,
    rec_slice: &[u8],
    rel_key_in: i64,
) -> FileStatusCode {
    let status = match &mut conn.engine {
        ConnectorEngine::Sequential(seq) => seq.rewrite_record(rec_slice),
        ConnectorEngine::LineSequential(ls) => ls.rewrite_record(rec_slice),
        ConnectorEngine::Relative(rel) => {
            let rk = (conn.spec.access_mode != HirFileAccessMode::Sequential)
                .then(|| u64::try_from(rel_key_in).unwrap_or(0));
            rel.rewrite_record(rk, rec_slice)
        }
        ConnectorEngine::Indexed(isam) => match isam.file.rewrite(rec_slice) {
            Ok(FileStatusKind::RecordNotFound23)
                if conn.ext.dialect == FileDialectProfile::MicroFocus
                    && conn.spec.lock_mode == HirFileLockMode::Manual =>
            {
                FileStatusKind::InvalidKeySequence21.code()
            }
            Ok(kind) => kind.code(),
            Err(_) => FileStatusKind::PermanentError30.code(),
        },
    };
    if is_status_success(status) {
        maybe_sync_connector(conn);
    }
    status
}

/// Executes `DELETE` against `conn`.
///
/// # Arguments
///
/// * `conn` - Target connector.
/// * `rec_slice` - Current `FD` record bytes.
/// * `rel_key_in` - 1-based `RELATIVE KEY`.
fn execute_delete_on_connector(
    conn: &mut ManagedConnector,
    rec_slice: &[u8],
    rel_key_in: i64,
) -> FileStatusCode {
    let status = match &mut conn.engine {
        ConnectorEngine::Sequential(_) | ConnectorEngine::LineSequential(_) => {
            FileStatusKind::RewriteDeleteWrongOpenMode49.code()
        }
        ConnectorEngine::Relative(rel) => {
            let rk = (conn.spec.access_mode != HirFileAccessMode::Sequential)
                .then(|| u64::try_from(rel_key_in).unwrap_or(0));
            rel.delete_record(rk)
        }
        ConnectorEngine::Indexed(isam) => {
            let pk_spec = isam.schema.primary_key();
            let pk_bytes = build_full_isam_key(pk_spec, rec_slice, None, pk_spec.total_byte_len());
            let res = if isam.access_mode == IsamAccessMode::Sequential {
                isam.file.delete_sequential()
            } else {
                isam.file.delete_by_primary_key(&pk_bytes)
            };
            res.map_or_else(
                |_| FileStatusKind::PermanentError30.code(),
                FileStatusKind::code,
            )
        }
    };
    if is_status_success(status) {
        maybe_sync_connector(conn);
    }
    status
}

/// Computes Micro Focus extended `[b'9', n]` status bytes on `OPEN` path errors (`9/009` bad directory, `9/021` `EISDIR`).
///
/// # Arguments
///
/// * `path` - Resolved physical path attempted by `OPEN`.
#[must_use]
fn mf_open_extended_status(path: &Path) -> Option<[u8; 2]> {
    if path.as_os_str().is_empty() {
        return None;
    }
    if crate::rt_pal::rt_fs_is_dir(path) {
        Some([b'9', 21])
    } else if path
        .parent()
        .is_some_and(|par| !par.as_os_str().is_empty() && !crate::rt_pal::rt_fs_is_dir(par))
    {
        Some([b'9', 9])
    } else {
        None
    }
}

/// Executes physical `DELETE FILE` on `conn`, returning both raw 2-byte status (`'05'` or `[b'9', 13]`) and logical [`FileStatusCode`].
///
/// # Arguments
///
/// * `conn` - Target connector.
/// * `dyn_opt` - Optional dynamic `ASSIGN` bytes.
/// * `locks` - Intra-process [`FileLockRegistry`].
/// * `tx_checkpoints` - Active transactional checkpoints (rejects uncommitted dirty files with `"37"`).
fn execute_delete_physical(
    conn: &mut ManagedConnector,
    dyn_opt: Option<&[u8]>,
    locks: &FileLockRegistry,
    tx_checkpoints: &BTreeMap<PathBuf, TxCheckpoint>,
) -> ([u8; 2], FileStatusCode) {
    if conn.active_mode.is_some() {
        let code = FileStatusKind::AlreadyOpen41.code();
        return (*code.as_bytes(), code);
    }
    if conn.closed_with_lock {
        let code = FileStatusKind::ClosedWithLock38.code();
        return (*code.as_bytes(), code);
    }
    let (path, pipe_opt) = match resolve_connector_open_path(conn, dyn_opt, OpenMode::Output) {
        Ok(pair) => pair,
        Err(code) => return (*code.as_bytes(), code),
    };
    if let Some(pipe) = pipe_opt {
        finish_pipe_attachment(pipe);
        let code = FileStatusKind::OpenPermissionDenied37.code();
        return (*code.as_bytes(), code);
    }
    if tx_checkpoints.get(&path).is_some_and(|cp| cp.dirty)
        && conn.spec.lock_mode == HirFileLockMode::Manual
        && conn.ext.dialect == FileDialectProfile::MicroFocus
    {
        let code = FileStatusKind::OpenPermissionDenied37.code();
        return (*code.as_bytes(), code);
    }
    if let coblang_fileio::LockOutcome::Denied(kind) =
        locks.register_open(&path, conn.lock_id, LockMode::Exclusive)
    {
        let code = kind.code();
        return (*code.as_bytes(), code);
    }
    locks.unregister_close(&path, conn.lock_id);

    let ov = resolve_effective_io_override(&conn.spec.file_name, Some(&path));
    let is_mf = ov
        .is_mf_format
        .unwrap_or(conn.ext.dialect == FileDialectProfile::MicroFocus);
    let missing_policy = if is_mf {
        DeleteFileMissingPolicy::MfExtended9_013
    } else {
        DeleteFileMissingPolicy::Status05
    };
    let target_exists = crate::rt_pal::rt_fs_exists(&path);
    if !target_exists {
        if !is_mf
            && conn.ext.dialect == FileDialectProfile::IsoStandard
            && conn.spec.optionality == HirFileOptionality::Required
        {
            let code = FileStatusKind::FileNotFound35.code();
            return (*code.as_bytes(), code);
        }
        return match missing_policy {
            DeleteFileMissingPolicy::Status05 => {
                let code = FileStatusKind::SuccessOptionalFile05.code();
                (*code.as_bytes(), code)
            }
            DeleteFileMissingPolicy::MfExtended9_013 => (
                missing_policy.missing_status_bytes(),
                FileStatusKind::FileNotFound35.code(),
            ),
        };
    }
    if has_cross_proc_lock_fs() && !crate::rt_pal::rt_fs_is_dir(&path) {
        let Ok(lf) = acquire_os_locks_for_path(&path, true, WriteGateMode::Bypass) else {
            let code = FileStatusKind::FileSharingConflict61.code();
            return (*code.as_bytes(), code);
        };
        release_held_os_locks(lf);
    }
    let code = if crate::rt_pal::rt_fs_remove_file(&path).is_ok() {
        FileStatusKind::Success00.code()
    } else {
        FileStatusKind::OpenPermissionDenied37.code()
    };
    (*code.as_bytes(), code)
}

/// Executes `START` (`FIRST`, `LAST`, or relational key positioning) on `conn`.
///
/// # Arguments
///
/// * `conn` - Target connector.
/// * `rec_slice` - `FD` record buffer.
/// * `start_kind` - `0..=4` relation, `5 = First`, `6 = Last`.
/// * `key_idx` - Key index (`0 = primary/relative`, `1.. = alternate`).
/// * `explicit_key` - Optional explicit key prefix bytes.
/// * `req_key_len` - Requested partial key byte length (`0` = full key).
/// * `rel_key_in` - 1-based `RELATIVE KEY`.
fn execute_start_on_connector(
    conn: &mut ManagedConnector,
    rec_slice: &[u8],
    start_kind: i32,
    key_idx: u16,
    explicit_key: Option<&[u8]>,
    req_key_len: usize,
    rel_key_in: i64,
) -> FileStatusCode {
    match &mut conn.engine {
        ConnectorEngine::Sequential(_) | ConnectorEngine::LineSequential(_) => {
            FileStatusKind::ReadWrongOpenMode47.code()
        }
        ConnectorEngine::Relative(rel) => match start_kind {
            5 => rel.start(StartRelation::GreaterOrEqual, 1),
            6 => rel.start(StartRelation::LessOrEqual, u64::MAX / 4),
            _ => {
                let raw_slot = u64::try_from(rel_key_in).unwrap_or(0);
                rel.start(decode_rel_start_relation(start_kind), raw_slot)
            }
        },
        ConnectorEngine::Indexed(isam) => execute_isam_start(
            isam,
            rec_slice,
            start_kind,
            key_idx,
            explicit_key,
            req_key_len,
        ),
    }
}

/// Executes `START` on an [`IsamRuntimeAdapter`].
///
/// # Arguments
///
/// * `isam` - Mutable ISAM adapter.
/// * `rec_slice` - `FD` record buffer.
/// * `start_kind` - `0..=4` relation, `5 = First`, `6 = Last`.
/// * `key_idx` - Key index (`0 = primary`, `1.. = alternate`).
/// * `explicit_key` - Optional explicit key slice.
/// * `req_key_len` - Optional partial key prefix length.
fn execute_isam_start(
    isam: &mut IsamRuntimeAdapter,
    rec_slice: &[u8],
    start_kind: i32,
    key_idx: u16,
    explicit_key: Option<&[u8]>,
    req_key_len: usize,
) -> FileStatusCode {
    if start_kind == 5 || start_kind == 6 {
        let use_col = isam.schema.primary_key().applies_collation();
        let extreme_byte = if use_col {
            find_collation_extreme_byte(isam.schema.collating(), start_kind == 6)
        } else if start_kind == 6 {
            u8::MAX
        } else {
            0
        };
        let rel = if start_kind == 5 {
            IsamStartRelation::GreaterOrEqual
        } else {
            IsamStartRelation::LessOrEqual
        };
        return match isam.file.start(KeyIndexId::PRIMARY, rel, &[extreme_byte]) {
            Ok(kind) => {
                if kind.code().is_success() {
                    isam.active_kor = 0;
                }
                kind.code()
            }
            Err(_) => FileStatusKind::PermanentError30.code(),
        };
    }

    let kid = resolve_isam_key_id(key_idx);
    let Ok(kspec) = isam.schema.key_spec(kid) else {
        return FileStatusKind::RecordNotFound23.code();
    };
    let full_len = kspec.total_byte_len();
    if req_key_len > full_len {
        return FileStatusKind::RecordNotFound23.code();
    }
    let eff_len = if req_key_len > 0 {
        req_key_len
    } else {
        explicit_key.map_or(full_len, |k| k.len().clamp(1, full_len))
    };
    let full_raw = build_full_isam_key(kspec, rec_slice, explicit_key, full_len);
    let prefix = full_raw.get(..eff_len).unwrap_or(&full_raw);
    let rel = decode_isam_start_relation(start_kind);

    match isam.file.start(kid, rel, prefix) {
        Ok(FileStatusKind::RecordNotFound23)
            if isam.is_gc_isam && rel == IsamStartRelation::Less =>
        {
            let use_col = kspec.applies_collation();
            let lo_byte = if use_col {
                find_collation_extreme_byte(isam.schema.collating(), false)
            } else {
                0
            };
            let st_kind = isam
                .file
                .start(kid, IsamStartRelation::GreaterOrEqual, &[lo_byte])
                .unwrap_or(FileStatusKind::PermanentError30);
            if st_kind.code().is_success() {
                isam.active_kor = key_idx;
            }
            st_kind.code()
        }
        Ok(st_kind) => {
            if st_kind.code().is_success() {
                isam.active_kor = key_idx;
            }
            st_kind.code()
        }
        Err(_) => FileStatusKind::PermanentError30.code(),
    }
}

/// Finds the raw byte (`0x00..=0xFF`) with minimum (`want_max == false`) or maximum (`want_max == true`) weight.
///
/// # Arguments
///
/// * `collating` - ISAM [`CollatingSequence`].
/// * `want_max` - `false` for lowest-collating byte, `true` for highest-collating byte.
fn find_collation_extreme_byte(collating: &CollatingSequence, want_max: bool) -> u8 {
    let mut best_byte = 0_u8;
    let mut best_weight = collating.encode_key(&[0_u8]).first().copied().unwrap_or(0);
    for b in 1_u8..=u8::MAX {
        let w = collating.encode_key(&[b]).first().copied().unwrap_or(b);
        if (want_max && w > best_weight) || (!want_max && w < best_weight) {
            best_weight = w;
            best_byte = b;
        }
    }
    best_byte
}

/// Assembles a full-width raw key for `kspec` from `explicit_key` or `rec_buf` segments.
///
/// # Arguments
///
/// * `kspec` - ISAM [`KeySpec`].
/// * `rec_buf` - `FD` record buffer.
/// * `explicit_key` - Optional explicit `KEY IS` slice.
/// * `full_len` - Expected full key length.
fn build_full_isam_key(
    kspec: &KeySpec,
    rec_buf: &[u8],
    explicit_key: Option<&[u8]>,
    full_len: usize,
) -> Vec<u8> {
    if let Some(ek) = explicit_key
        && kspec.segments().len() == 1
    {
        let mut out = vec![b' '; full_len];
        for (d, &s) in out.iter_mut().zip(ek.iter().take(full_len)) {
            *d = s;
        }
        return out;
    }
    extract_segments_from_record(kspec, rec_buf)
}

/// Extracts and concatenates all byte segments of `kspec` from `record` (space-padding if short).
///
/// # Arguments
///
/// * `kspec` - ISAM [`KeySpec`].
/// * `record` - Record bytes.
fn extract_segments_from_record(kspec: &KeySpec, record: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(kspec.total_byte_len());
    for seg in kspec.segments() {
        let start = seg.offset() as usize;
        let len = seg.length() as usize;
        for idx in 0..len {
            let b = record
                .get(start.saturating_add(idx))
                .copied()
                .unwrap_or(b' ');
            out.push(b);
        }
    }
    out
}

/// Copies `src` into `dst`, padding any remaining trailing bytes of `dst` with `pad_byte`.
///
/// # Arguments
///
/// * `dst` - Mutable `FD` record buffer.
/// * `src` - Read record bytes.
/// * `pad_byte` - Pad byte (`b' '` by default).
fn copy_record_into_fd(dst: &mut [u8], src: &[u8], pad_byte: u8) {
    let n = src.len().min(dst.len());
    let _ignored = dst
        .get_mut(..n)
        .zip(src.get(..n))
        .map(|(d, s)| d.copy_from_slice(s));
    let _ignored = dst.get_mut(n..).map(|tail| tail.fill(pad_byte));
}

/// Writes 2 ASCII status bytes into `status_ptr` when non-null.
///
/// # Arguments
///
/// * `status_ptr` - Optional 2-byte status destination pointer.
/// * `code` - [`FileStatusCode`] to store.
///
/// # Safety
///
/// When non-null, `status_ptr` must point to at least 2 writable bytes.
#[expect(
    unsafe_code,
    reason = "Audited 2-byte `FILE STATUS` store when non-null."
)]
unsafe fn store_status_if_present(status_ptr: *mut u8, code: FileStatusCode) {
    if !status_ptr.is_null() {
        // SAFETY: Caller guarantees non-null `status_ptr` points to 2 writable bytes.
        let slot: &mut [u8; 2] = unsafe { &mut *status_ptr.cast::<[u8; 2]>() };
        write_status_bytes(code, slot);
    }
}

/// Captures a [`FatalFileError`] from `conn_key` into `st.last_fatal`.
///
/// # Arguments
///
/// * `st` - Thread file state.
/// * `conn_key` - Connector registry key.
/// * `code` - Fatal [`FileStatusCode`].
fn record_fatal_error(
    st: &mut FileIoThreadState,
    conn_key: &ConnectorRegistryKey,
    code: FileStatusCode,
) {
    let verb_name = with_global_runtime(|rt| {
        let raw = rt.exceptions().exception_statement_31();
        String::from(String::from_utf8_lossy(&raw).trim())
    });
    let (file_name, assign_label, extra_line, has_source_location) =
        if let Some(conn) = st.connectors.get_mut(conn_key) {
            (
                conn.spec.file_name.clone(),
                conn.last_assign_display.clone(),
                conn.pending_diag_note.take(),
                conn.ext.has_source_location,
            )
        } else {
            (conn_key.to_diag_string(), String::from("''"), None, false)
        };
    st.last_fatal = Some(FatalFileError {
        file_name,
        code,
        assign_label,
        verb_name,
        extra_line,
        has_source_location,
    });
}

/// Bundled inline-clause, `DECLARATIVES`, `FILE STATUS`, and `LINAGE` `END-OF-PAGE` inputs for [`finalize_post_io`].
#[derive(Debug, Clone, Copy)]
struct PostIoDispatchSpec {
    /// `0=plain`, `1=AT END`, `2=INVALID KEY`, `3=WRITE EOP`, `4=DELETE FILE ON EXCEPTION`.
    verb_flavor: i32,
    /// Bitmask of `INLINE_FLAG_HAS_ON` and `INLINE_FLAG_HAS_NOT_ON`.
    inline_flags: i32,
    /// Optional 2-byte `FILE STATUS` destination pointer (null when undeclared).
    status_ptr: *mut u8,
    /// 5-bit `DECL_MASK_*` bitmask.
    decl_mask: i32,
    /// Whether `WRITE` reached `LINAGE` `END-OF-PAGE`.
    reached_eop: bool,
}

impl PostIoDispatchSpec {
    /// Constructs a plain (no inline `AT END` / `INVALID KEY` / `EOP`) [`PostIoDispatchSpec`].
    ///
    /// # Arguments
    ///
    /// * `status_ptr` - Optional `FILE STATUS` 2-byte target pointer.
    /// * `decl_mask` - 5-bit `DECL_MASK_*` bitmask.
    #[must_use]
    const fn plain(status_ptr: *mut u8, decl_mask: i32) -> Self {
        Self::with_handlers(0, 0, status_ptr, decl_mask)
    }

    /// Constructs a [`PostIoDispatchSpec`] with explicit `verb_flavor` and `inline_flags`.
    ///
    /// # Arguments
    ///
    /// * `verb_flavor` - `0=plain`, `1=AT END`, `2=INVALID KEY`, `3=WRITE EOP`, `4=DELETE FILE ON EXCEPTION`.
    /// * `inline_flags` - Bitmask of `INLINE_FLAG_HAS_ON` and `INLINE_FLAG_HAS_NOT_ON`.
    /// * `status_ptr` - Optional `FILE STATUS` 2-byte target pointer.
    /// * `decl_mask` - 5-bit `DECL_MASK_*` bitmask.
    #[must_use]
    const fn with_handlers(
        verb_flavor: i32,
        inline_flags: i32,
        status_ptr: *mut u8,
        decl_mask: i32,
    ) -> Self {
        Self {
            verb_flavor,
            inline_flags,
            status_ptr,
            decl_mask,
            reached_eop: false,
        }
    }
}

/// Computes the final `POST_IO_*` return code for MLIR structured control-flow dispatch.
///
/// # Arguments
///
/// * `st` - Thread file state (records `last_fatal` on `POST_IO_FATAL_ABORT`).
/// * `conn_key` - Connector registry key.
/// * `code` - Completed [`FileStatusCode`].
/// * `effective_mode` - Active or attempted [`OpenMode`].
/// * `spec` - Bundled [`PostIoDispatchSpec`] handler and status metadata.
#[expect(
    unsafe_code,
    reason = "Updates non-null 2-byte `FILE STATUS` buffer when ANS X3.23-1974 (`Cobol74`) status mapping applies."
)]
fn finalize_post_io(
    st: &mut FileIoThreadState,
    conn_key: &ConnectorRegistryKey,
    code: FileStatusCode,
    effective_mode: Option<OpenMode>,
    spec: PostIoDispatchSpec,
) -> i32 {
    let verb_flavor = spec.verb_flavor;
    let has_on = (spec.inline_flags & INLINE_FLAG_HAS_ON) != 0;
    let has_not_on = (spec.inline_flags & INLINE_FLAG_HAS_NOT_ON) != 0;
    let has_status_item = !spec.status_ptr.is_null();
    if has_status_item
        && st
            .connectors
            .get(conn_key)
            .is_some_and(|c| c.ext.dialect == FileDialectProfile::Cobol74)
    {
        let c74 = coblang_fileio::map_cobol74_file_status(code);
        // SAFETY: Caller already validated non-null `spec.status_ptr` points to 2 writable bytes.
        unsafe { store_status_if_present(spec.status_ptr, c74) };
    }
    let decl_mask = spec.decl_mask;
    let reached_eop = spec.reached_eop;
    let non_zero_name = (*code.as_bytes() != *b"00").then(|| {
        let fname = st
            .connectors
            .get(conn_key)
            .map_or_else(|| conn_key.to_diag_string(), |c| c.spec.file_name.clone());
        crate::m13_abi::record_io_exception_status(*code.as_bytes(), &fname, !has_status_item);
        fname
    });
    let file_name_ref = non_zero_name.as_deref().unwrap_or("");

    if verb_flavor == 4 {
        return if code == FileStatusKind::Success00.code() {
            if has_not_on {
                POST_IO_FIRE_NOT_INVALID_KEY
            } else {
                POST_IO_CONTINUE
            }
        } else {
            POST_IO_FIRE_INVALID_KEY
        };
    }

    let matched_decl = select_matching_declarative_rc(decl_mask, effective_mode);
    let kind = status_code_to_kind(code);
    let handlers = VerbHandlerConfig {
        at_end_clause: if verb_flavor == 1 && has_on {
            InlineClausePresence::Present
        } else {
            InlineClausePresence::Absent
        },
        invalid_key_clause: if verb_flavor == 2 && has_on {
            InlineClausePresence::Present
        } else {
            InlineClausePresence::Absent
        },
        declarative: if matched_decl.is_some() {
            DeclarativePresence::MatchingUseProcedure
        } else {
            DeclarativePresence::None
        },
        file_status_item: if has_status_item {
            StatusClausePresence::Declared
        } else {
            StatusClausePresence::Undeclared
        },
    };

    match resolve_post_io_action(file_name_ref, kind, handlers) {
        Ok(PostIoDispatch::NormalCompletion) => match verb_flavor {
            1 if has_not_on => POST_IO_FIRE_NOT_AT_END,
            2 if has_not_on => POST_IO_FIRE_NOT_INVALID_KEY,
            3 if reached_eop && has_on => POST_IO_FIRE_AT_EOP,
            3 if !reached_eop && has_not_on => POST_IO_FIRE_NOT_AT_EOP,
            _ => POST_IO_CONTINUE,
        },
        Ok(PostIoDispatch::FireAtEnd) => POST_IO_FIRE_AT_END,
        Ok(PostIoDispatch::FireInvalidKey) => POST_IO_FIRE_INVALID_KEY,
        Ok(PostIoDispatch::InvokeDeclarative) => matched_decl.unwrap_or(POST_IO_CONTINUE),
        Ok(PostIoDispatch::AbsorbViaFileStatus) => POST_IO_CONTINUE,
        Err(_) => {
            record_fatal_error(st, conn_key, code);
            POST_IO_FATAL_ABORT
        }
    }
}

/// Selects the matching `POST_IO_INVOKE_DECL_*` return code from `decl_mask` and `mode`.
///
/// # Arguments
///
/// * `decl_mask` - 5-bit `DECL_MASK_*` bitmask.
/// * `mode` - Active or attempted [`OpenMode`].
const fn select_matching_declarative_rc(decl_mask: i32, mode: Option<OpenMode>) -> Option<i32> {
    if (decl_mask & DECL_MASK_FILE) != 0 {
        return Some(POST_IO_INVOKE_DECL_FILE);
    }
    match mode {
        Some(OpenMode::Input) if (decl_mask & DECL_MASK_INPUT) != 0 => {
            Some(POST_IO_INVOKE_DECL_INPUT)
        }
        Some(OpenMode::Output) if (decl_mask & DECL_MASK_OUTPUT) != 0 => {
            Some(POST_IO_INVOKE_DECL_OUTPUT)
        }
        Some(OpenMode::Io) if (decl_mask & DECL_MASK_IO) != 0 => Some(POST_IO_INVOKE_DECL_IO),
        Some(OpenMode::Extend) if (decl_mask & DECL_MASK_EXTEND) != 0 => {
            Some(POST_IO_INVOKE_DECL_EXTEND)
        }
        _ => None,
    }
}

/// Returns `true` when `code` is in class `0x` (`'0'` leading status character).
///
/// # Arguments
///
/// * `code` - [`FileStatusCode`] to inspect.
fn is_status_success(code: FileStatusCode) -> bool {
    code.as_bytes().first().copied() == Some(b'0')
}

/// Maps a 2-byte [`FileStatusCode`] back to its [`FileStatusKind`] variant.
///
/// # Arguments
///
/// * `code` - 2-byte [`FileStatusCode`].
fn status_code_to_kind(code: FileStatusCode) -> FileStatusKind {
    FileStatusKind::ALL
        .iter()
        .copied()
        .find(|k| k.code() == code)
        .unwrap_or(FileStatusKind::PermanentError30)
}

/// Maps `0..=3` to [`OpenMode`].
///
/// # Arguments
///
/// * `code` - ABI integer code.
const fn decode_open_mode(code: i32) -> OpenMode {
    match code {
        1 => OpenMode::Output,
        2 => OpenMode::Io,
        3 => OpenMode::Extend,
        _ => OpenMode::Input,
    }
}

/// Maps `0..=4` to [`CloseDisposition`].
///
/// # Arguments
///
/// * `code` - ABI integer code.
const fn decode_close_disp(code: i32) -> CloseDisposition {
    match code {
        1 => CloseDisposition::WithLock,
        2 => CloseDisposition::NoRewind,
        3 | 4 => CloseDisposition::ReelUnit,
        _ => CloseDisposition::Normal,
    }
}

/// Polls `op` on `"51"` (`RecordLocked51`) or `"61"` (`FileSharingConflict61`) according to `retry`.
///
/// # Arguments
///
/// * `retry` - Decoded [`coblang_hir::HirFileRetrySpec`].
/// * `op` - File operation closure returning [`FileStatusCode`].
fn run_with_lock_retry<F: FnMut() -> FileStatusCode>(
    retry: coblang_hir::HirFileRetrySpec,
    mut op: F,
) -> FileStatusCode {
    let mut code = op();
    let is_contended = |c: FileStatusCode| {
        c == FileStatusKind::FileSharingConflict61.code()
            || c == FileStatusKind::RecordLocked51.code()
    };
    if !is_contended(code) {
        return code;
    }
    let sec_unit = crate::cob_builtins_abi::cobol_sleep_second_duration();
    let poll_step_ms = u64::try_from((sec_unit.as_millis() / 12).clamp(2, 20)).unwrap_or(10);
    let poll_step = std::time::Duration::from_millis(poll_step_ms);
    let sec_unit_ms = u64::try_from(sec_unit.as_millis()).unwrap_or(1_000);
    match retry {
        coblang_hir::HirFileRetrySpec::None
        | coblang_hir::HirFileRetrySpec::Seconds(0)
        | coblang_hir::HirFileRetrySpec::Times(0) => code,
        coblang_hir::HirFileRetrySpec::Times(times) => {
            for _ in 0..times {
                crate::rt_pal::rt_sleep(poll_step);
                code = op();
                if !is_contended(code) {
                    break;
                }
            }
            code
        }
        coblang_hir::HirFileRetrySpec::Seconds(secs) => {
            let budget_ms = sec_unit_ms.saturating_mul(u64::from(secs));
            let deadline_ms = crate::rt_pal::rt_monotonic_ms().saturating_add(budget_ms);
            while is_contended(code) {
                let now_ms = crate::rt_pal::rt_monotonic_ms();
                if now_ms >= deadline_ms {
                    break;
                }
                let sleep_ms = poll_step_ms.min(deadline_ms.saturating_sub(now_ms));
                crate::rt_pal::rt_sleep_ms(sleep_ms);
                code = op();
            }
            code
        }
        coblang_hir::HirFileRetrySpec::Forever => {
            let safety_deadline_ms =
                crate::rt_pal::rt_monotonic_ms().saturating_add(sec_unit_ms.saturating_mul(30));
            while is_contended(code) && crate::rt_pal::rt_monotonic_ms() < safety_deadline_ms {
                crate::rt_pal::rt_sleep(poll_step);
                code = op();
            }
            code
        }
    }
}

/// Executes sequential `READ NEXT/PREVIOUS ... ADVANCING ON LOCK`, skipping records locked by other connectors/processes.
///
/// # Arguments
///
/// * `conn` - Target connector.
/// * `locks` - Shared [`FileLockRegistry`].
/// * `rec_buf` - Destination `FD` record buffer.
/// * `read_kind` - `0 = Next`, `1 = Previous`.
/// * `out_len` - Output actual record byte length.
/// * `out_rel` - Output 1-based `RELATIVE KEY`.
fn execute_advancing_on_lock_read(
    conn: &mut ManagedConnector,
    locks: &FileLockRegistry,
    rec_buf: &mut [u8],
    read_kind: i32,
    out_len: &mut i64,
    out_rel: &mut i64,
) -> FileStatusCode {
    let pad = conn.spec.padding_byte;
    let active_path = conn.active_path.clone();
    match &mut conn.engine {
        ConnectorEngine::Relative(rel) => {
            let dir = if read_kind == 1 {
                ReadDirection::Previous
            } else {
                ReadDirection::Next
            };
            let p = active_path_or_empty(active_path.as_deref());
            loop {
                let res = rel.read_sequential(dir, ReadLockPolicy::WithNoLock);
                if let Some(sk) = res.slot_key
                    && matches!(
                        locks.check_not_locked_by_other(p, conn.lock_id, sk.get()),
                        coblang_fileio::LockOutcome::Denied(_)
                    )
                {
                    continue;
                }
                if let Some(bytes) = &res.record {
                    copy_record_into_fd(rec_buf, bytes, pad);
                    *out_len = i64::try_from(res.actual_len.unwrap_or(bytes.len())).unwrap_or(0);
                }
                if let Some(sk) = res.slot_key {
                    *out_rel = i64::try_from(sk.get()).unwrap_or(-1);
                }
                return res.status;
            }
        }
        ConnectorEngine::Indexed(isam) => {
            let p = active_path_or_empty(active_path.as_deref());
            loop {
                let step = if read_kind == 1 {
                    isam.file
                        .read_previous_with_lock(ReadLockPolicy::WithNoLock)
                } else {
                    isam.file.read_next_with_lock(ReadLockPolicy::WithNoLock)
                };
                match step {
                    Ok((kind, Some(bytes))) => {
                        let pk_spec = isam.schema.primary_key();
                        let pk_raw =
                            build_full_isam_key(pk_spec, &bytes, None, pk_spec.total_byte_len());
                        let slot = RecordLockSlotOffset::from_key_bytes(&pk_raw);
                        if matches!(
                            locks.check_slot_not_locked_by_other(p, conn.lock_id, slot),
                            coblang_fileio::LockOutcome::Denied(_)
                        ) {
                            continue;
                        }
                        copy_record_into_fd(rec_buf, &bytes, pad);
                        *out_len = i64::try_from(bytes.len()).unwrap_or(0);
                        return kind.code();
                    }
                    Ok((kind, None)) => return kind.code(),
                    Err(_) => return FileStatusKind::PermanentError30.code(),
                }
            }
        }
        _ => execute_read_on_connector(
            conn,
            rec_buf,
            ConnectorReadParams {
                read_kind,
                key_idx: 0,
                explicit_key: None,
                rel_key_in: -1,
            },
            ReadLockPolicy::WithNoLock,
            &mut ConnectorReadOutputs {
                rec_len: out_len,
                rel_key: out_rel,
            },
        ),
    }
}

/// Releases any held single-record lock on the record rewritten by `REWRITE ... WITH NO LOCK`.
///
/// # Arguments
///
/// * `conn` - Target connector.
/// * `locks` - Shared [`FileLockRegistry`].
/// * `rec_slice` - Rewritten record bytes.
/// * `rel_key_in` - 1-based `RELATIVE KEY`.
fn release_rewrite_record_lock(
    conn: &ManagedConnector,
    locks: &FileLockRegistry,
    rec_slice: &[u8],
    rel_key_in: i64,
) {
    let path = active_path_or_empty(conn.active_path.as_deref());
    match &conn.engine {
        ConnectorEngine::Relative(_) => {
            if let Ok(slot_num) = u64::try_from(rel_key_in)
                && slot_num > 0
            {
                locks.release_single_lock(path, conn.lock_id, slot_num);
            }
        }
        ConnectorEngine::Indexed(isam) => {
            let pk_spec = isam.schema.primary_key();
            let pk_raw = build_full_isam_key(pk_spec, rec_slice, None, pk_spec.total_byte_len());
            let slot = RecordLockSlotOffset::from_key_bytes(&pk_raw);
            locks.release_single_lock_slot(path, conn.lock_id, slot);
        }
        _ => {}
    }
}

/// Maps `0..=4` to [`ReadLockPolicy`].
///
/// # Arguments
///
/// * `code` - ABI integer code.
const fn decode_read_lock(code: i32) -> ReadLockPolicy {
    match code {
        1 => ReadLockPolicy::WithLock,
        2 => ReadLockPolicy::WithKeptLock,
        3 | 4 => ReadLockPolicy::WithNoLock,
        _ => ReadLockPolicy::DefaultLock,
    }
}

/// Maps `adv_kind` (`0..=4`), `adv_count`, and connector `print_mode` to [`AdvancingSpec`].
///
/// # Arguments
///
/// * `adv_kind` - ABI advancing code.
/// * `adv_count` - Line count.
/// * `print_mode` - Connector print framing mode.
fn decode_advancing_spec(
    adv_kind: i32,
    adv_count: i64,
    print_mode: HirPrintAdvancingMode,
) -> AdvancingSpec {
    let lines = usize::try_from(adv_count.max(0)).unwrap_or(0);
    match adv_kind {
        1 => AdvancingSpec::Lines {
            phase: AdvancingPhase::Before,
            count: lines,
        },
        2 => AdvancingSpec::Lines {
            phase: AdvancingPhase::After,
            count: lines,
        },
        3 => AdvancingSpec::Page {
            phase: AdvancingPhase::Before,
        },
        4 => AdvancingSpec::Page {
            phase: AdvancingPhase::After,
        },
        _ => match print_mode {
            HirPrintAdvancingMode::RawBinary => AdvancingSpec::NoneRaw,
            HirPrintAdvancingMode::LineAdvancing => AdvancingSpec::DefaultSingleLine,
        },
    }
}

/// Maps `0..=4` to `coblang-fileio` [`StartRelation`].
///
/// # Arguments
///
/// * `code` - ABI relation code.
const fn decode_rel_start_relation(code: i32) -> StartRelation {
    match code {
        1 => StartRelation::Greater,
        2 => StartRelation::GreaterOrEqual,
        3 => StartRelation::Less,
        4 => StartRelation::LessOrEqual,
        _ => StartRelation::Equal,
    }
}

/// Maps `0..=4` to `coblang-isam` [`IsamStartRelation`].
///
/// # Arguments
///
/// * `code` - ABI relation code.
const fn decode_isam_start_relation(code: i32) -> IsamStartRelation {
    match code {
        1 => IsamStartRelation::Greater,
        2 => IsamStartRelation::GreaterOrEqual,
        3 => IsamStartRelation::Less,
        4 => IsamStartRelation::LessOrEqual,
        _ => IsamStartRelation::Equal,
    }
}

/// Resolves `0` -> `KeyIndexId::PRIMARY` and `1..` -> `KeyIndexId::alternate(k - 1)`.
///
/// # Arguments
///
/// * `key_idx` - 0-based key slot (`0 = primary`, `1.. = alternate`).
fn resolve_isam_key_id(key_idx: u16) -> KeyIndexId {
    if key_idx == 0 {
        KeyIndexId::PRIMARY
    } else {
        KeyIndexId::alternate(key_idx - 1).unwrap_or(KeyIndexId::PRIMARY)
    }
}

/// Emits a GnuCOBOL-compatible `libcob: [<site>: ]warning: <msg>` runtime diagnostic to `stderr`.
///
/// # Arguments
///
/// * `msg` - Warning text following `warning: `.
fn emit_libcob_runtime_warning(msg: &str) {
    let prefix = current_armed_io_site()
        .or_else(crate::cob_lifecycle_abi::current_runtime_file_line)
        .map_or_else(String::new, |s| format!("{s}: "));
    let _ignored = writeln!(HostStderrWriter, "libcob: {prefix}warning: {msg}");
    let _ignored = HostStderrWriter.flush();
}

/// Emits `libcob: [<site>: ]warning: heap out of bounds <heap_id>` when `heap_id` is outside `1..=512`.
///
/// # Arguments
///
/// * `heap_id` - Candidate 1-based virtual file heap ID.
fn check_vfile_heap_bounds(heap_id: u32) -> bool {
    let max_id = u32::try_from(MAX_VFILE_HEAPS).unwrap_or(512);
    if heap_id == 0 || heap_id > max_id {
        emit_libcob_runtime_warning(&format!("heap out of bounds {heap_id}"));
        false
    } else {
        true
    }
}

/// Opens a virtual-memory heap file (`CBL_OPEN_VFILE`), writing the 1-based `u16` heap ID and 2-byte status.
///
/// # Arguments
///
/// * `heap_id_ptr` - Output pointer to a 2-byte native `u16` (`PIC 9(4) COMP-5`).
/// * `status_ptr` - Output pointer to a 2-byte `PIC X(2)` status buffer (`"00"` or `"99"`).
///
/// # Safety
///
/// `heap_id_ptr` (when non-null) must be writable for 2 bytes, and `status_ptr` (when non-null)
/// must be writable for 2 bytes.
#[expect(
    unsafe_code,
    reason = "Audited `#[unsafe(no_mangle)]` `CBL_OPEN_VFILE` C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn CBL_OPEN_VFILE(heap_id_ptr: *mut u16, status_ptr: *mut u8) -> i32 {
    if heap_id_ptr.is_null() || status_ptr.is_null() {
        return -1;
    }
    let res = with_fileio_state_mut(|st| st.vfiles.open_vfile());
    // SAFETY: Caller guarantees `heap_id_ptr` and `status_ptr` are writable for 2 bytes each.
    unsafe {
        heap_id_ptr.write_unaligned(res.heap_id);
        std::ptr::copy_nonoverlapping(res.status_bytes.as_ptr(), status_ptr, 2);
    }
    res.return_code
}

/// Writes `length` bytes from `buf_ptr` at 64-bit `rel_addr` inside virtual heap `heap_id` (`CBL_GC_WRITE_VFILE64`).
///
/// # Arguments
///
/// * `heap_id` - 1-based virtual file heap identifier (`1..=512`).
/// * `rel_addr` - 0-based 64-bit byte offset within the virtual file.
/// * `length` - Number of bytes to write.
/// * `buf_ptr` - Source record buffer pointer.
///
/// # Safety
///
/// When `length > 0` and `!buf_ptr.is_null()`, `buf_ptr` must be readable for `length` bytes.
#[expect(
    unsafe_code,
    reason = "Audited `#[unsafe(no_mangle)]` `CBL_GC_WRITE_VFILE64` C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn CBL_GC_WRITE_VFILE64(
    heap_id: u32,
    rel_addr: u64,
    length: u32,
    buf_ptr: *const u8,
) -> i32 {
    if !check_vfile_heap_bounds(heap_id) {
        return VFILE_HEAP_OUT_OF_BOUNDS;
    }
    let len = usize::try_from(length).unwrap_or(0);
    if len > 0 && buf_ptr.is_null() {
        return -1;
    }
    let slice: &[u8] = if len == 0 {
        &[]
    } else {
        // SAFETY: `len > 0` and `buf_ptr` was checked non-null; caller guarantees readability.
        unsafe { std::slice::from_raw_parts(buf_ptr, len) }
    };
    with_fileio_state_mut(|st| st.vfiles.write_vfile(heap_id, rel_addr, slice))
}

/// Writes `length` bytes from `buf_ptr` at 32-bit `rel_addr` inside virtual heap `heap_id` (`CBL_WRITE_VFILE`).
///
/// # Arguments
///
/// * `heap_id` - 1-based virtual file heap identifier (`1..=512`).
/// * `rel_addr` - 0-based 32-bit byte offset within the virtual file.
/// * `length` - Number of bytes to write.
/// * `buf_ptr` - Source record buffer pointer.
///
/// # Safety
///
/// When `length > 0` and `!buf_ptr.is_null()`, `buf_ptr` must be readable for `length` bytes.
#[expect(
    unsafe_code,
    reason = "Audited `#[unsafe(no_mangle)]` `CBL_WRITE_VFILE` C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn CBL_WRITE_VFILE(
    heap_id: u32,
    rel_addr: u32,
    length: u32,
    buf_ptr: *const u8,
) -> i32 {
    // SAFETY: Forwards exact validated pointer/length contract to `CBL_GC_WRITE_VFILE64`.
    unsafe { CBL_GC_WRITE_VFILE64(heap_id, u64::from(rel_addr), length, buf_ptr) }
}

/// Reads `length` bytes into `buf_ptr` from 64-bit `rel_addr` inside virtual heap `heap_id` (`CBL_GC_READ_VFILE64`).
///
/// # Arguments
///
/// * `heap_id` - 1-based virtual file heap identifier (`1..=512`).
/// * `rel_addr` - 0-based 64-bit byte offset within the virtual file.
/// * `length` - Number of bytes to read.
/// * `buf_ptr` - Destination record buffer pointer.
///
/// # Safety
///
/// When `length > 0` and `!buf_ptr.is_null()`, `buf_ptr` must be writable for `length` bytes.
#[expect(
    unsafe_code,
    reason = "Audited `#[unsafe(no_mangle)]` `CBL_GC_READ_VFILE64` C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn CBL_GC_READ_VFILE64(
    heap_id: u32,
    rel_addr: u64,
    length: u32,
    buf_ptr: *mut u8,
) -> i32 {
    if !check_vfile_heap_bounds(heap_id) {
        return VFILE_HEAP_OUT_OF_BOUNDS;
    }
    let len = usize::try_from(length).unwrap_or(0);
    if len > 0 && buf_ptr.is_null() {
        return -1;
    }
    let mut empty = [];
    let slice: &mut [u8] = if len == 0 {
        &mut empty
    } else {
        // SAFETY: `len > 0` and `buf_ptr` was checked non-null; caller guarantees writability.
        unsafe { std::slice::from_raw_parts_mut(buf_ptr, len) }
    };
    with_fileio_state_mut(|st| st.vfiles.read_vfile(heap_id, rel_addr, slice))
}

/// Reads `length` bytes into `buf_ptr` from 32-bit `rel_addr` inside virtual heap `heap_id` (`CBL_READ_VFILE`).
///
/// # Arguments
///
/// * `heap_id` - 1-based virtual file heap identifier (`1..=512`).
/// * `rel_addr` - 0-based 32-bit byte offset within the virtual file.
/// * `length` - Number of bytes to read.
/// * `buf_ptr` - Destination record buffer pointer.
///
/// # Safety
///
/// When `length > 0` and `!buf_ptr.is_null()`, `buf_ptr` must be writable for `length` bytes.
#[expect(
    unsafe_code,
    reason = "Audited `#[unsafe(no_mangle)]` `CBL_READ_VFILE` C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn CBL_READ_VFILE(
    heap_id: u32,
    rel_addr: u32,
    length: u32,
    buf_ptr: *mut u8,
) -> i32 {
    // SAFETY: Forwards exact validated pointer/length contract to `CBL_GC_READ_VFILE64`.
    unsafe { CBL_GC_READ_VFILE64(heap_id, u64::from(rel_addr), length, buf_ptr) }
}

/// Closes virtual heap `heap_id` (`CBL_CLOSE_VFILE`), freeing its backing buffer.
///
/// # Arguments
///
/// * `heap_id` - 1-based virtual file heap identifier (`1..=512`).
#[expect(
    unsafe_code,
    reason = "Audited `#[unsafe(no_mangle)]` `CBL_CLOSE_VFILE` C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub extern "C" fn CBL_CLOSE_VFILE(heap_id: u32) -> i32 {
    if !check_vfile_heap_bounds(heap_id) {
        return VFILE_HEAP_OUT_OF_BOUNDS;
    }
    with_fileio_state_mut(|st| st.vfiles.close_vfile(heap_id))
}

/// Returns `true` when `COB_TRACE_IO` or per-file `IO_<NAME>=trace` is active for `conn`.
///
/// # Arguments
///
/// * `conn` - Active or opening [`ManagedConnector`].
fn is_connector_trace_enabled(conn: &ManagedConnector) -> bool {
    conn.env_flags().trace_io()
}

/// Appends formatted `COB_TRACE_IO` text to `COB_TRACE_FILE` (or `stderr` when unset).
///
/// # Arguments
///
/// * `ev` - Structured [`IoTraceEvent`] to format and emit.
fn emit_io_trace(ev: &IoTraceEvent<'_>) {
    let text = format_io_trace_entry(ev);
    if let Some(trace_path) = RuntimeEnvLookup
        .get_var("COB_TRACE_FILE")
        .map(|s| String::from(s.trim()))
        .filter(|s| !s.is_empty())
        && crate::rt_pal::rt_fs_append(Path::new(&trace_path), text.as_bytes()).is_ok()
    {
        return;
    }
    let _ignored = HostStderrWriter.write_all(text.as_bytes());
    let _ignored = HostStderrWriter.flush();
}

/// Returns whether key `key_idx` (`0 = primary`, `1.. = alternate`) uses alphanumeric collation.
///
/// # Arguments
///
/// * `conn` - Active [`ManagedConnector`].
/// * `key_idx` - 0-based key slot.
fn key_applies_collation(conn: &ManagedConnector, key_idx: u16) -> bool {
    if key_idx == 0 {
        conn.ext.primary_apply_collation
    } else {
        conn.ext
            .alt_apply_collation
            .get(usize::from(key_idx - 1))
            .copied()
            .unwrap_or(true)
    }
}

/// Emits a `COB_TRACE_IO` `OPEN` line when tracing is active on `conn`.
///
/// # Arguments
///
/// * `conn` - Connector that just processed `OPEN`.
/// * `mode` - Requested [`OpenMode`].
/// * `code` - Resulting [`FileStatusCode`].
fn maybe_trace_open(conn: &ManagedConnector, mode: OpenMode, code: FileStatusCode) {
    if !is_connector_trace_enabled(conn) {
        return;
    }
    let op_label = match mode {
        OpenMode::Input => "OPEN INPUT",
        OpenMode::Output => "OPEN OUTPUT",
        OpenMode::Io => "OPEN I_O",
        OpenMode::Extend => "OPEN EXTEND",
    };
    emit_io_trace(&IoTraceEvent {
        op_label,
        file_name: &conn.spec.file_name,
        open_target: Some(conn.last_assign_label.as_str()),
        status: code,
        record: None,
        key_info: IoTraceKeyInfo::None,
    });
}

/// Emits a `COB_TRACE_IO` `READ` line (with record and key/slot details) when tracing is active.
///
/// # Arguments
///
/// * `conn` - Active [`ManagedConnector`].
/// * `read_kind` - `0 = Next`, `1 = Previous`, `2 = Random`.
/// * `key_idx` - 0-based key index.
/// * `explicit_key` - Optional explicit key slice.
/// * `rec_buf` - Destination record buffer.
/// * `rel_info` - `(staged_len, rel_key_in, staged_rel)` tuple.
/// * `code` - Resulting [`FileStatusCode`].
fn maybe_trace_read(
    conn: &ManagedConnector,
    read_kind: i32,
    key_idx: u16,
    explicit_key: Option<&[u8]>,
    rec_buf: &[u8],
    rel_info: (i64, i64, i64),
    code: FileStatusCode,
) {
    if !is_connector_trace_enabled(conn) {
        return;
    }
    let (staged_len, rel_key_in, staged_rel) = rel_info;
    let op_label = if read_kind == 2 {
        "READ"
    } else {
        "READ Sequential"
    };
    let record = if is_status_success(code) {
        let len = usize::try_from(staged_len)
            .unwrap_or(rec_buf.len())
            .min(rec_buf.len());
        rec_buf.get(..len)
    } else {
        None
    };
    let extracted_key;
    let key_info = match conn.spec.organization {
        HirFileOrganization::Relative if read_kind == 2 || is_status_success(code) => {
            let slot_val = if staged_rel > 0 {
                staged_rel
            } else {
                rel_key_in.max(0)
            };
            IoTraceKeyInfo::RelativeSlot {
                slot: u64::try_from(slot_val).unwrap_or(0),
                digits: conn.spec.relative_key_digits,
            }
        }
        HirFileOrganization::Indexed if read_kind == 2 => {
            extracted_key = explicit_key
                .map(<[u8]>::to_vec)
                .or_else(|| extract_extfh_key_from_record(conn, key_idx, 0, rec_buf))
                .unwrap_or_default();
            IoTraceKeyInfo::IndexedKey {
                raw: &extracted_key,
                is_numeric: !key_applies_collation(conn, key_idx),
            }
        }
        _ => IoTraceKeyInfo::None,
    };
    emit_io_trace(&IoTraceEvent {
        op_label,
        file_name: &conn.spec.file_name,
        open_target: None,
        status: code,
        record,
        key_info,
    });
}

/// Emits a `COB_TRACE_IO` `WRITE` line when tracing is active on `conn`.
///
/// # Arguments
///
/// * `conn` - Active [`ManagedConnector`].
/// * `rec_slice` - Written record payload.
/// * `rel_key_in` - Input `RELATIVE KEY` value.
/// * `staged_rel` - Output `RELATIVE KEY` value.
/// * `code` - Resulting [`FileStatusCode`].
fn maybe_trace_write(
    conn: &ManagedConnector,
    rec_slice: &[u8],
    rel_key_in: i64,
    staged_rel: i64,
    code: FileStatusCode,
) {
    if !is_connector_trace_enabled(conn) {
        return;
    }
    let key_info = if conn.spec.organization == HirFileOrganization::Relative {
        let slot_val = if staged_rel > 0 {
            staged_rel
        } else {
            rel_key_in.max(0)
        };
        IoTraceKeyInfo::RelativeSlot {
            slot: u64::try_from(slot_val).unwrap_or(0),
            digits: conn.spec.relative_key_digits,
        }
    } else {
        IoTraceKeyInfo::None
    };
    emit_io_trace(&IoTraceEvent {
        op_label: "WRITE",
        file_name: &conn.spec.file_name,
        open_target: None,
        status: code,
        record: Some(rec_slice),
        key_info,
    });
}

/// Emits a `COB_TRACE_IO` `REWRITE` line when tracing is active on `conn`.
///
/// # Arguments
///
/// * `conn` - Active [`ManagedConnector`].
/// * `rec_slice` - Replacement record payload.
/// * `rel_key_in` - Input `RELATIVE KEY` value.
/// * `code` - Resulting [`FileStatusCode`].
fn maybe_trace_rewrite(
    conn: &ManagedConnector,
    rec_slice: &[u8],
    rel_key_in: i64,
    code: FileStatusCode,
) {
    if !is_connector_trace_enabled(conn) {
        return;
    }
    let key_info = if conn.spec.organization == HirFileOrganization::Relative
        && conn.spec.access_mode != HirFileAccessMode::Sequential
    {
        IoTraceKeyInfo::RelativeSlot {
            slot: u64::try_from(rel_key_in.max(0)).unwrap_or(0),
            digits: conn.spec.relative_key_digits,
        }
    } else {
        IoTraceKeyInfo::None
    };
    emit_io_trace(&IoTraceEvent {
        op_label: "REWRITE",
        file_name: &conn.spec.file_name,
        open_target: None,
        status: code,
        record: Some(rec_slice),
        key_info,
    });
}

/// Emits a `COB_TRACE_IO` `DELETE` line when tracing is active on `conn`.
///
/// # Arguments
///
/// * `conn` - Active [`ManagedConnector`].
/// * `rec_slice` - Current `FD` record buffer.
/// * `rel_key_in` - Input `RELATIVE KEY` value.
/// * `code` - Resulting [`FileStatusCode`].
fn maybe_trace_delete(
    conn: &ManagedConnector,
    rec_slice: &[u8],
    rel_key_in: i64,
    code: FileStatusCode,
) {
    if !is_connector_trace_enabled(conn) {
        return;
    }
    let extracted_key;
    let key_info = if conn.spec.organization == HirFileOrganization::Relative
        && conn.spec.access_mode != HirFileAccessMode::Sequential
    {
        IoTraceKeyInfo::RelativeSlot {
            slot: u64::try_from(rel_key_in.max(0)).unwrap_or(0),
            digits: conn.spec.relative_key_digits,
        }
    } else if conn.spec.organization == HirFileOrganization::Indexed
        && conn.spec.access_mode != HirFileAccessMode::Sequential
    {
        extracted_key = extract_extfh_key_from_record(conn, 0, 0, rec_slice).unwrap_or_default();
        IoTraceKeyInfo::IndexedKey {
            raw: &extracted_key,
            is_numeric: !key_applies_collation(conn, 0),
        }
    } else {
        IoTraceKeyInfo::None
    };
    emit_io_trace(&IoTraceEvent {
        op_label: "DELETE",
        file_name: &conn.spec.file_name,
        open_target: None,
        status: code,
        record: None,
        key_info,
    });
}

/// Emits a `COB_TRACE_IO` `START` line when tracing is active on `conn`.
///
/// # Arguments
///
/// * `conn` - Active [`ManagedConnector`].
/// * `key_idx` - 0-based key index.
/// * `explicit_key` - Optional explicit key prefix.
/// * `key_len` - Explicit key byte length (`0` when full key).
/// * `rec_slice` - Current `FD` record buffer.
/// * `rel_key_in` - Input `RELATIVE KEY` value.
/// * `code` - Resulting [`FileStatusCode`].
fn maybe_trace_start(
    conn: &ManagedConnector,
    key_idx: u16,
    explicit_key: Option<&[u8]>,
    key_len: usize,
    rec_slice: &[u8],
    rel_key_in: i64,
    code: FileStatusCode,
) {
    if !is_connector_trace_enabled(conn) {
        return;
    }
    let extracted_key;
    let key_info = match conn.spec.organization {
        HirFileOrganization::Relative => IoTraceKeyInfo::RelativeSlot {
            slot: u64::try_from(rel_key_in.max(0)).unwrap_or(0),
            digits: conn.spec.relative_key_digits,
        },
        HirFileOrganization::Indexed => {
            extracted_key = explicit_key
                .map(<[u8]>::to_vec)
                .or_else(|| {
                    extract_extfh_key_from_record(
                        conn,
                        key_idx,
                        u16::try_from(key_len).unwrap_or(0),
                        rec_slice,
                    )
                })
                .unwrap_or_default();
            IoTraceKeyInfo::IndexedKey {
                raw: &extracted_key,
                is_numeric: !key_applies_collation(conn, key_idx),
            }
        }
        _ => IoTraceKeyInfo::None,
    };
    emit_io_trace(&IoTraceEvent {
        op_label: "START",
        file_name: &conn.spec.file_name,
        open_target: None,
        status: code,
        record: None,
        key_info,
    });
}

/// Reads argument `idx` from a `(argc, argv)` dynamic `CALL` thunk frame, returning `0` when absent.
///
/// # Arguments
///
/// * `param_count` - Argument count.
/// * `param_words` - Unpacked `u64` argument word buffer.
/// * `idx` - 0-based argument slot.
///
/// # Safety
///
/// When `param_words` is non-null and `param_count > 0`, `param_words` must be readable for `param_count` `u64` words.
#[expect(
    unsafe_code,
    reason = "Reads bounds-checked `u64` argument word from `CobolThunkFn` frame."
)]
unsafe fn thunk_arg_word(param_count: i32, param_words: *const u64, idx: usize) -> u64 {
    let count = usize::try_from(param_count).unwrap_or(0);
    if param_words.is_null() || idx >= count {
        0
    } else {
        // SAFETY: `idx < count` and caller guarantees `param_words` spans `count` words.
        unsafe { *param_words.add(idx) }
    }
}

/// Converts a 64-bit thunk word into a target-width `usize` address (`0` on out-of-range overflow).
///
/// # Arguments
///
/// * `word` - 64-bit `CobolThunkFn` argument word.
#[must_use]
fn thunk_word_to_addr(word: u64) -> usize {
    usize::try_from(word).unwrap_or(0)
}

/// Zero-arg fallback C function pointer for [`coblang_dynload::ResolvedEntrySymbol::from_thunk`].
const extern "C" fn zero_arg_noop() -> i32 {
    0
}

/// Dynamic `CALL "CBL_OC_COMMIT"` thunk.
///
/// # Arguments
///
/// * `_param_count` - Unused parameter count.
/// * `_param_words` - Unused parameter array.
///
/// # Safety
///
/// Conforms to `CobolThunkFn`; ignores `_param_words`.
#[expect(unsafe_code, reason = "Conforms to `CobolThunkFn` signature.")]
unsafe extern "C" fn thunk_cbl_oc_commit(_param_count: i32, _param_words: *const u64) -> i64 {
    i64::from(CBL_OC_COMMIT())
}

/// Dynamic `CALL "CBL_OC_ROLLBACK"` thunk.
///
/// # Arguments
///
/// * `_param_count` - Unused parameter count.
/// * `_param_words` - Unused parameter array.
///
/// # Safety
///
/// Conforms to `CobolThunkFn`; ignores `_param_words`.
#[expect(unsafe_code, reason = "Conforms to `CobolThunkFn` signature.")]
unsafe extern "C" fn thunk_cbl_oc_rollback(_param_count: i32, _param_words: *const u64) -> i64 {
    i64::from(CBL_OC_ROLLBACK())
}

/// Dynamic `CALL "EXTFH"` thunk forwarding `(opcode_ptr, fcd_ptr)` to [`EXTFH`].
///
/// # Arguments
///
/// * `param_count` - Argument count.
/// * `param_words` - Argument pointer words.
///
/// # Safety
///
/// When `param_count > 0` and `!param_words.is_null()`, `param_words` must reference `param_count`
/// `u64` words carrying valid `EXTFH` `(opcode_ptr, fcd_ptr)` addresses.
#[expect(
    unsafe_code,
    reason = "Forwards dynamic `CALL \"EXTFH\"` pointers to `EXTFH`."
)]
unsafe extern "C" fn thunk_extfh(param_count: i32, param_words: *const u64) -> i64 {
    // SAFETY: `param_words` is unpacked by `coblang_rt_call_invoke` from caller `USING` descriptors.
    unsafe {
        let op_ptr = core::ptr::with_exposed_provenance::<u8>(thunk_word_to_addr(thunk_arg_word(
            param_count,
            param_words,
            0,
        )));
        let fcd_ptr = core::ptr::with_exposed_provenance_mut::<u8>(thunk_word_to_addr(
            thunk_arg_word(param_count, param_words, 1),
        ));
        i64::from(EXTFH(op_ptr, fcd_ptr))
    }
}

/// Dynamic `CALL "CBL_OPEN_VFILE"` thunk.
///
/// # Arguments
///
/// * `param_count` - Argument count.
/// * `param_words` - Argument pointer words.
///
/// # Safety
///
/// `param_words` must reference `param_count` `u64` words compatible with [`CBL_OPEN_VFILE`].
#[expect(
    unsafe_code,
    reason = "Forwards dynamic `CALL \"CBL_OPEN_VFILE\"` pointers."
)]
unsafe extern "C" fn thunk_cbl_open_vfile(param_count: i32, param_words: *const u64) -> i64 {
    // SAFETY: `param_words` holds caller `BY REFERENCE` pointers.
    unsafe {
        let hid_ptr = core::ptr::with_exposed_provenance_mut::<u16>(thunk_word_to_addr(
            thunk_arg_word(param_count, param_words, 0),
        ));
        let st_ptr = core::ptr::with_exposed_provenance_mut::<u8>(thunk_word_to_addr(
            thunk_arg_word(param_count, param_words, 1),
        ));
        i64::from(CBL_OPEN_VFILE(hid_ptr, st_ptr))
    }
}

/// Dynamic `CALL "CBL_WRITE_VFILE"` thunk.
///
/// # Arguments
///
/// * `param_count` - Argument count.
/// * `param_words` - Argument words (`heap_id`, `rel_addr`, `length`, `buf_ptr`).
///
/// # Safety
///
/// `param_words` must reference `param_count` `u64` words compatible with [`CBL_WRITE_VFILE`].
#[expect(
    unsafe_code,
    reason = "Forwards dynamic `CALL \"CBL_WRITE_VFILE\"` arguments."
)]
unsafe extern "C" fn thunk_cbl_write_vfile(param_count: i32, param_words: *const u64) -> i64 {
    // SAFETY: `param_words` holds `BY VALUE` scalars and `BY REFERENCE` buffer pointer.
    unsafe {
        #[expect(
            clippy::cast_possible_truncation,
            reason = "32-bit VFILE ABI scalar parameter."
        )]
        let hid = thunk_arg_word(param_count, param_words, 0) as u32;
        #[expect(
            clippy::cast_possible_truncation,
            reason = "32-bit VFILE ABI offset parameter."
        )]
        let rel = thunk_arg_word(param_count, param_words, 1) as u32;
        #[expect(
            clippy::cast_possible_truncation,
            reason = "32-bit VFILE ABI length parameter."
        )]
        let len = thunk_arg_word(param_count, param_words, 2) as u32;
        let buf = core::ptr::with_exposed_provenance::<u8>(thunk_word_to_addr(thunk_arg_word(
            param_count,
            param_words,
            3,
        )));
        i64::from(CBL_WRITE_VFILE(hid, rel, len, buf))
    }
}

/// Dynamic `CALL "CBL_READ_VFILE"` thunk.
///
/// # Arguments
///
/// * `param_count` - Argument count.
/// * `param_words` - Argument words (`heap_id`, `rel_addr`, `length`, `buf_ptr`).
///
/// # Safety
///
/// `param_words` must reference `param_count` `u64` words compatible with [`CBL_READ_VFILE`].
#[expect(
    unsafe_code,
    reason = "Forwards dynamic `CALL \"CBL_READ_VFILE\"` arguments."
)]
unsafe extern "C" fn thunk_cbl_read_vfile(param_count: i32, param_words: *const u64) -> i64 {
    // SAFETY: `param_words` holds `BY VALUE` scalars and `BY REFERENCE` buffer pointer.
    unsafe {
        #[expect(
            clippy::cast_possible_truncation,
            reason = "32-bit VFILE ABI scalar parameter."
        )]
        let hid = thunk_arg_word(param_count, param_words, 0) as u32;
        #[expect(
            clippy::cast_possible_truncation,
            reason = "32-bit VFILE ABI offset parameter."
        )]
        let rel = thunk_arg_word(param_count, param_words, 1) as u32;
        #[expect(
            clippy::cast_possible_truncation,
            reason = "32-bit VFILE ABI length parameter."
        )]
        let len = thunk_arg_word(param_count, param_words, 2) as u32;
        let buf = core::ptr::with_exposed_provenance_mut::<u8>(thunk_word_to_addr(thunk_arg_word(
            param_count,
            param_words,
            3,
        )));
        i64::from(CBL_READ_VFILE(hid, rel, len, buf))
    }
}

/// Dynamic `CALL "CBL_CLOSE_VFILE"` thunk.
///
/// # Arguments
///
/// * `param_count` - Argument count.
/// * `param_words` - Argument words (`heap_id`).
///
/// # Safety
///
/// `param_words` must reference `param_count` `u64` words compatible with [`CBL_CLOSE_VFILE`].
#[expect(
    unsafe_code,
    reason = "Reads `heap_id` word for `CALL \"CBL_CLOSE_VFILE\"`."
)]
unsafe extern "C" fn thunk_cbl_close_vfile(param_count: i32, param_words: *const u64) -> i64 {
    // SAFETY: `param_words` holds `BY VALUE` scalar `heap_id`.
    let word = unsafe { thunk_arg_word(param_count, param_words, 0) };
    #[expect(
        clippy::cast_possible_truncation,
        reason = "32-bit VFILE ABI scalar parameter."
    )]
    let hid = word as u32;
    i64::from(CBL_CLOSE_VFILE(hid))
}

/// Dynamic `CALL "CBL_GC_WRITE_VFILE64"` thunk.
///
/// # Arguments
///
/// * `param_count` - Argument count.
/// * `param_words` - Argument words (`heap_id`, `rel_addr`, `length`, `buf_ptr`).
///
/// # Safety
///
/// `param_words` must reference `param_count` `u64` words compatible with [`CBL_GC_WRITE_VFILE64`].
#[expect(
    unsafe_code,
    reason = "Forwards dynamic `CALL \"CBL_GC_WRITE_VFILE64\"` arguments."
)]
unsafe extern "C" fn thunk_cbl_gc_write_vfile64(param_count: i32, param_words: *const u64) -> i64 {
    // SAFETY: `param_words` holds `BY VALUE` scalars and `BY REFERENCE` buffer pointer.
    unsafe {
        #[expect(
            clippy::cast_possible_truncation,
            reason = "32-bit VFILE ABI scalar parameter."
        )]
        let hid = thunk_arg_word(param_count, param_words, 0) as u32;
        let rel = thunk_arg_word(param_count, param_words, 1);
        #[expect(
            clippy::cast_possible_truncation,
            reason = "32-bit VFILE ABI length parameter."
        )]
        let len = thunk_arg_word(param_count, param_words, 2) as u32;
        let buf = core::ptr::with_exposed_provenance::<u8>(thunk_word_to_addr(thunk_arg_word(
            param_count,
            param_words,
            3,
        )));
        i64::from(CBL_GC_WRITE_VFILE64(hid, rel, len, buf))
    }
}

/// Dynamic `CALL "CBL_GC_READ_VFILE64"` thunk.
///
/// # Arguments
///
/// * `param_count` - Argument count.
/// * `param_words` - Argument words (`heap_id`, `rel_addr`, `length`, `buf_ptr`).
///
/// # Safety
///
/// `param_words` must reference `param_count` `u64` words compatible with [`CBL_GC_READ_VFILE64`].
#[expect(
    unsafe_code,
    reason = "Forwards dynamic `CALL \"CBL_GC_READ_VFILE64\"` arguments."
)]
unsafe extern "C" fn thunk_cbl_gc_read_vfile64(param_count: i32, param_words: *const u64) -> i64 {
    // SAFETY: `param_words` holds `BY VALUE` scalars and `BY REFERENCE` buffer pointer.
    unsafe {
        #[expect(
            clippy::cast_possible_truncation,
            reason = "32-bit VFILE ABI scalar parameter."
        )]
        let hid = thunk_arg_word(param_count, param_words, 0) as u32;
        let rel = thunk_arg_word(param_count, param_words, 1);
        #[expect(
            clippy::cast_possible_truncation,
            reason = "32-bit VFILE ABI length parameter."
        )]
        let len = thunk_arg_word(param_count, param_words, 2) as u32;
        let buf = core::ptr::with_exposed_provenance_mut::<u8>(thunk_word_to_addr(thunk_arg_word(
            param_count,
            param_words,
            3,
        )));
        i64::from(CBL_GC_READ_VFILE64(hid, rel, len, buf))
    }
}

/// Fast-path zero-allocation dispatcher for `CBL_*_VFILE*` virtual-memory heap file built-ins
/// invoked from `coblang_rt_call_invoke`, preserving 64-bit `u64` offsets on 32-bit targets.
///
/// # Arguments
///
/// * `name` - Trimmed COBOL `CALL` target identifier.
/// * `c_arg_words` - Unpacked `u64` scalar/pointer call words.
#[must_use]
#[expect(
    unsafe_code,
    reason = "Forwards unpacked `coblang_rt_call_invoke` `u64` slice to VFILE `CobolThunkFn` entrypoints."
)]
pub fn try_dispatch_vfile_from_call_invoke(name: &str, c_arg_words: &[u64]) -> Option<i32> {
    let argc = i32::try_from(c_arg_words.len()).unwrap_or(0);
    let words_ptr = c_arg_words.as_ptr();
    // SAFETY: `words_ptr` spans `argc` words unpacked from caller `USING` descriptors.
    let rc64 = unsafe {
        if name.eq_ignore_ascii_case("CBL_WRITE_VFILE") {
            thunk_cbl_write_vfile(argc, words_ptr)
        } else if name.eq_ignore_ascii_case("CBL_READ_VFILE") {
            thunk_cbl_read_vfile(argc, words_ptr)
        } else if name.eq_ignore_ascii_case("CBL_GC_WRITE_VFILE64") {
            thunk_cbl_gc_write_vfile64(argc, words_ptr)
        } else if name.eq_ignore_ascii_case("CBL_GC_READ_VFILE64") {
            thunk_cbl_gc_read_vfile64(argc, words_ptr)
        } else if name.eq_ignore_ascii_case("CBL_OPEN_VFILE") {
            thunk_cbl_open_vfile(argc, words_ptr)
        } else if name.eq_ignore_ascii_case("CBL_CLOSE_VFILE") {
            thunk_cbl_close_vfile(argc, words_ptr)
        } else {
            return None;
        }
    };
    let [b0, b1, b2, b3, ..] = rc64.to_le_bytes();
    Some(i32::from_le_bytes([b0, b1, b2, b3]))
}

/// Registers `CBL_OC_COMMIT`, `CBL_OC_ROLLBACK`, `EXTFH`, and `CBL_*_VFILE*` built-in symbols.
///
/// Populates [`coblang_dynload::register_in_binary_module`] so dynamic `CALL` resolution succeeds even when
/// static archive dead-stripping elides unreferenced C symbols.
pub fn register_fileio_builtin_symbols() {
    use coblang_dynload::{CobolThunkFn, ResolvedEntrySymbol, register_in_binary_module};
    let table: &[(&str, extern "C" fn() -> i32, CobolThunkFn)] = &[
        ("CBL_OC_COMMIT", CBL_OC_COMMIT, thunk_cbl_oc_commit),
        ("CBL_OC_ROLLBACK", CBL_OC_ROLLBACK, thunk_cbl_oc_rollback),
        ("EXTFH", zero_arg_noop, thunk_extfh),
        ("COB_EXTFH", zero_arg_noop, thunk_extfh),
        ("CBL_OPEN_VFILE", zero_arg_noop, thunk_cbl_open_vfile),
        ("CBL_WRITE_VFILE", zero_arg_noop, thunk_cbl_write_vfile),
        ("CBL_READ_VFILE", zero_arg_noop, thunk_cbl_read_vfile),
        ("CBL_CLOSE_VFILE", zero_arg_noop, thunk_cbl_close_vfile),
        (
            "CBL_GC_WRITE_VFILE64",
            zero_arg_noop,
            thunk_cbl_gc_write_vfile64,
        ),
        (
            "CBL_GC_READ_VFILE64",
            zero_arg_noop,
            thunk_cbl_gc_read_vfile64,
        ),
    ];
    for &(name, entry_fn, thunk) in table {
        register_in_binary_module(name, ResolvedEntrySymbol::from_thunk(entry_fn, thunk, None));
    }
}

/// Process-startup initializer invoked automatically via `__DATA,__mod_init_func` / `.init_array`.
#[cfg(not(target_family = "wasm"))]
extern "C" fn init_fileio_builtin_symbols() {
    register_fileio_builtin_symbols();
}

/// Linker-retained constructor pointer ensuring [`init_fileio_builtin_symbols`] runs before `main()`.
#[cfg(not(target_family = "wasm"))]
#[used]
#[cfg_attr(target_os = "macos", unsafe(link_section = "__DATA,__mod_init_func"))]
#[cfg_attr(target_os = "linux", unsafe(link_section = ".init_array"))]
#[cfg_attr(windows, unsafe(link_section = ".CRT$XCU"))]
#[expect(
    unsafe_code,
    reason = "Standard Mach-O `__DATA,__mod_init_func` / ELF `.init_array` / PE `.CRT$XCU` initializer pointer."
)]
static FILEIO_BUILTIN_INIT: extern "C" fn() = init_fileio_builtin_symbols;

/// Callable External File Handler (`EXTFH`) C-ABI entrypoint supporting `FCD2` (`100`/`124` bytes)
/// and `FCD3` (`216` bytes) control blocks across `LINE SEQUENTIAL`, `SEQUENTIAL`, `RELATIVE`,
/// and `INDEXED` organizations.
///
/// # Arguments
///
/// * `opcode_ptr` - Pointer to a 2-byte `[hi, lo]` operation code (`0xFAxx` or `0x0006`/`0x0007`).
/// * `fcd_ptr` - Pointer to a mutable `FCD2` or `FCD3` control block.
///
/// # Safety
///
/// When non-null, `opcode_ptr` must be readable for 2 bytes and `fcd_ptr` must be readable and
/// writable for the byte length of its declared FCD version (`>= 100` for `FCD2`, `>= 216` for `FCD3`),
/// with any non-null embedded `record_addr`, `filename_addr`, `key_def_addr`, and `col_seq_addr`
/// pointers valid for their declared byte spans.
#[expect(
    unsafe_code,
    reason = "Audited `#[unsafe(no_mangle)]` `EXTFH` C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn EXTFH(opcode_ptr: *const u8, fcd_ptr: *mut u8) -> i32 {
    if opcode_ptr.is_null() || fcd_ptr.is_null() {
        return -1;
    }
    let op_bytes = {
        // SAFETY: `opcode_ptr` was checked non-null and points to 2 opcode bytes per EXTFH ABI.
        let s = unsafe { std::slice::from_raw_parts(opcode_ptr, 2) };
        [
            s.first().copied().unwrap_or(0),
            s.get(1).copied().unwrap_or(0),
        ]
    };
    let header_slice = {
        // SAFETY: `fcd_ptr` is non-null; leading 6 bytes hold status, length, and version.
        unsafe { std::slice::from_raw_parts(fcd_ptr, 6) }
    };
    let fcd_len = DecodedFcd::required_byte_len(header_slice).unwrap_or(216);
    // SAFETY: Caller guarantees `fcd_ptr` spans at least `fcd_len` bytes for its version.
    let fcd_raw = unsafe { std::slice::from_raw_parts_mut(fcd_ptr, fcd_len) };
    // SAFETY: `fcd_raw` spans `fcd_len` writable bytes and `op_bytes` is copied by value.
    unsafe { dispatch_raw_extfh_slice(op_bytes, fcd_raw) }
}

/// Decodes `fcd_raw` and `op_bytes`, executes the operation, and writes status/lengths back into `fcd_raw`.
///
/// # Arguments
///
/// * `op_bytes` - 2-byte `[hi, lo]` `EXTFH` operation code.
/// * `fcd_raw` - Mutable `FCD2`/`FCD3` byte slice.
///
/// # Safety
///
/// Any non-zero pointer addresses inside `fcd_raw` must be valid for their declared lengths.
#[expect(
    unsafe_code,
    reason = "Forwards decoded FCD containing caller pointer words to `dispatch_extfh_op`."
)]
unsafe fn dispatch_raw_extfh_slice(op_bytes: [u8; 2], fcd_raw: &mut [u8]) -> i32 {
    let Ok(mut fcd) = DecodedFcd::decode(fcd_raw) else {
        return -1;
    };
    let Ok(op) = ExtfhOp::decode(op_bytes) else {
        fcd.status = *b"30";
        let _ignored = fcd.write_back(fcd_raw);
        return 0;
    };

    // SAFETY: Embedded pointers inside `fcd` are validated against declared lengths inside `dispatch_extfh_op`.
    unsafe { dispatch_extfh_op(op, &mut fcd) };
    let _ignored = fcd.write_back(fcd_raw);
    0
}

/// Dispatches a decoded [`ExtfhOp`] against `fcd`, updating `fcd`'s output fields in place.
///
/// # Arguments
///
/// * `op` - Decoded [`ExtfhOp`].
/// * `fcd` - Decoded [`DecodedFcd`] snapshot updated with status, lengths, keys, and handle.
///
/// # Safety
///
/// Non-zero pointer addresses inside `fcd` must be valid for their declared lengths.
#[expect(
    unsafe_code,
    reason = "Dereferences caller-supplied FCD filename, record, KDB, and collating pointers."
)]
unsafe fn dispatch_extfh_op(op: ExtfhOp, fcd: &mut DecodedFcd) {
    match op {
        ExtfhOp::Commit => {
            let _ignored = CBL_OC_COMMIT();
            fcd.status = *b"00";
        }
        ExtfhOp::Rollback => {
            let _ignored = CBL_OC_ROLLBACK();
            fcd.status = *b"00";
        }
        ExtfhOp::GetInfo => {
            // SAFETY: Reads filename and writes KDB buffer according to `fcd` addresses/lengths.
            unsafe { extfh_query_file_info(fcd) };
        }
        ExtfhOp::DeleteFile => {
            // SAFETY: Reads `fcd.filename_addr` when non-zero.
            let Some(raw_name) = (unsafe { read_extfh_filename(fcd) }) else {
                emit_libcob_runtime_warning("ERROR: EXTFH called with no filename pointer");
                fcd.status = [b'9', 141];
                return;
            };
            let path = resolve_extfh_filesystem_path(&raw_name, true);
            fcd.status = if crate::rt_pal::rt_fs_exists(&path) {
                if crate::rt_pal::rt_fs_remove_file(&path).is_ok() {
                    *b"00"
                } else {
                    *b"30"
                }
            } else {
                *b"00"
            };
        }
        ExtfhOp::Open(mode) => {
            // SAFETY: Reads filename, KDB, and collating pointers from `fcd`.
            unsafe { extfh_open_session(mode, fcd) };
        }
        ExtfhOp::Close(disp) => {
            // SAFETY: Reads `fcd.filename_addr` when non-zero.
            unsafe { extfh_close_session(disp, fcd) };
        }
        ExtfhOp::Flush | ExtfhOp::Unlock => {
            with_extfh_state_mut(|st| {
                let locks = st.locks.clone();
                let Some(conn) = st.extfh_sessions.get_mut(&fcd.handle_addr) else {
                    fcd.status = *b"42";
                    return;
                };
                flush_connector_buffers(&mut conn.engine);
                if op == ExtfhOp::Unlock {
                    let p = active_path_or_empty(conn.active_path.as_deref());
                    locks.release_all_record_locks(p, conn.lock_id);
                    match &mut conn.engine {
                        ConnectorEngine::Relative(rel) => {
                            let _ignored = rel.unlock_records();
                        }
                        ConnectorEngine::Indexed(isam) => {
                            isam.file.unlock_records();
                        }
                        ConnectorEngine::Sequential(_) | ConnectorEngine::LineSequential(_) => {}
                    }
                }
                fcd.status = *b"00";
            });
        }
        ExtfhOp::ReadNext | ExtfhOp::ReadPrevious | ExtfhOp::ReadRandom => {
            // SAFETY: Writes into `fcd.record_addr` up to `max_rec_len`.
            unsafe { extfh_read_session(op, fcd) };
        }
        ExtfhOp::Write => {
            // SAFETY: Reads from `fcd.record_addr` up to `write_len`.
            unsafe { extfh_write_session(fcd) };
        }
        ExtfhOp::Rewrite => {
            // SAFETY: Reads from `fcd.record_addr` up to `write_len`.
            unsafe { extfh_rewrite_session(fcd) };
        }
        ExtfhOp::Delete => {
            // SAFETY: Reads from `fcd.record_addr` when random delete requires primary key.
            unsafe { extfh_delete_session(fcd) };
        }
        ExtfhOp::Start(rel) => {
            // SAFETY: Reads key bytes from `fcd.record_addr`.
            unsafe { extfh_start_session(rel, fcd) };
        }
    }
}

/// Closes an active `EXTFH` session matching `fcd.handle_addr` or `fcd.filename_addr`.
///
/// # Arguments
///
/// * `disp` - Requested [`CloseDisposition`].
/// * `fcd` - Decoded mutable [`DecodedFcd`].
///
/// # Safety
///
/// `fcd.filename_addr` must be null/zero or point to `fcd.filename_len` readable bytes.
#[expect(
    unsafe_code,
    reason = "Reads `fcd.filename_addr` via `read_extfh_filename`."
)]
unsafe fn extfh_close_session(disp: CloseDisposition, fcd: &mut DecodedFcd) {
    // SAFETY: Caller guarantees `fcd.filename_addr` validity.
    let raw_name = unsafe { read_extfh_filename(fcd) };
    with_extfh_state_mut(|st| {
        if fcd.open_mode.is_none() {
            fcd.status = *b"42";
            return;
        }
        let matched_handle = raw_name
            .as_deref()
            .filter(|n| !n.is_empty())
            .and_then(|name| {
                if st
                    .extfh_sessions
                    .get(&fcd.handle_addr)
                    .is_some_and(|c| c.spec.file_name == name)
                {
                    Some(fcd.handle_addr)
                } else {
                    st.extfh_sessions
                        .iter()
                        .find(|(_, c)| c.spec.file_name == name)
                        .map(|(&h, _)| h)
                }
            })
            .unwrap_or(fcd.handle_addr);
        let Some(mut conn) = st.extfh_sessions.remove(&matched_handle) else {
            fcd.status = *b"42";
            return;
        };
        let code = close_managed_connector(&mut conn, disp, &st.locks);
        fcd.status = *code.as_bytes();
        if matched_handle == fcd.handle_addr || !st.extfh_sessions.contains_key(&fcd.handle_addr) {
            fcd.open_mode = None;
            fcd.handle_addr = 0;
        }
    });
}

/// Converts an `FCD` 64-bit address word into a read-only `*const u8` via exposed provenance.
///
/// # Arguments
///
/// * `addr` - 64-bit pointer word decoded from an `FCD2`/`FCD3` block.
fn fcd_const_ptr(addr: u64) -> *const u8 {
    core::ptr::with_exposed_provenance(usize::try_from(addr).unwrap_or(0))
}

/// Converts an `FCD` 64-bit address word into a mutable `*mut u8` via exposed provenance.
///
/// # Arguments
///
/// * `addr` - 64-bit pointer word decoded from an `FCD2`/`FCD3` block.
fn fcd_mut_ptr(addr: u64) -> *mut u8 {
    core::ptr::with_exposed_provenance_mut(usize::try_from(addr).unwrap_or(0))
}

/// Reads and trims the filename string pointed to by `fcd.filename_addr` (`None` if pointer is `0`).
///
/// # Arguments
///
/// * `fcd` - Decoded [`DecodedFcd`].
///
/// # Safety
///
/// When `fcd.filename_addr != 0`, it must be readable for `fcd.filename_len` bytes (or up to 256 bytes if `0`).
#[expect(
    unsafe_code,
    reason = "Reads caller-supplied filename buffer from `fcd.filename_addr`."
)]
unsafe fn read_extfh_filename(fcd: &DecodedFcd) -> Option<String> {
    if fcd.filename_addr == 0 {
        return None;
    }
    let ptr = fcd_const_ptr(fcd.filename_addr);
    let cap = if fcd.filename_len > 0 {
        usize::from(fcd.filename_len)
    } else {
        256
    };
    // SAFETY: Caller guarantees `ptr` is readable for `cap` bytes.
    let raw = unsafe { std::slice::from_raw_parts(ptr, cap) };
    let nul_cut = raw
        .iter()
        .position(|&b| b == 0)
        .and_then(|i| raw.get(..i))
        .unwrap_or(raw);
    let text = String::from_utf8_lossy(nul_cut);
    Some(String::from(text.trim()))
}

/// Resolves an `EXTFH` filename through `DD_<NAME>` / `COB_FILE_PATH` environment mapping.
///
/// # Arguments
///
/// * `raw_name` - Trimmed filename extracted from `fcd-filename-address`.
/// * `prefer_existing` - Whether `COB_FILE_PATH` probes existing files (`INPUT`/`I-O`/`GETINFO`).
fn resolve_extfh_filesystem_path(raw_name: &str, prefer_existing: bool) -> PathBuf {
    let cfg = AssignResolutionConfig {
        prefix_policy: coblang_fileio::AssignPrefixPolicy::StripMainframePrefix,
        literal_env_policy: LiteralEnvPolicy::CheckEnvWhenBareName,
    };
    let src = AssignSource::ExternalName(String::from(raw_name));
    match resolve_assign_target("EXTFH", &src, cfg, &EnvWithoutCobFilePath) {
        Ok(res) => match res.target {
            ResolvedAssignTarget::FilesystemPath(p) => {
                resolve_cob_file_path_with_probe(&p, &RuntimeEnvLookup, prefer_existing, |c| {
                    crate::rt_pal::rt_fs_exists(c)
                })
            }
            ResolvedAssignTarget::Pipe { command, .. } => PathBuf::from(command),
            ResolvedAssignTarget::StandardDevice(_) => PathBuf::from(raw_name),
        },
        Err(_) => PathBuf::from(raw_name),
    }
}

/// Handles `0x0006` (`ExtfhOp::GetInfo` / `OP-QUERY-FILE`) by inspecting an existing ISAM header.
///
/// # Arguments
///
/// * `fcd` - Decoded [`DecodedFcd`] populated with record lengths, organization, and KDB keys.
///
/// # Safety
///
/// `fcd.filename_addr` and `fcd.key_def_addr` (when non-zero) must point to valid caller buffers.
#[expect(
    unsafe_code,
    reason = "Populates caller KDB buffer at `fcd.key_def_addr`."
)]
unsafe fn extfh_query_file_info(fcd: &mut DecodedFcd) {
    // SAFETY: Validated non-zero filename pointer read.
    let Some(raw_name) = (unsafe { read_extfh_filename(fcd) }) else {
        emit_libcob_runtime_warning("ERROR: EXTFH called with no filename pointer");
        fcd.status = [b'9', 141];
        return;
    };
    let path = resolve_extfh_filesystem_path(&raw_name, true);
    if !crate::rt_pal::rt_fs_exists(&path) {
        fcd.status = *b"35";
        return;
    }
    let Ok(io) = open_existing_page_io(&path, DiskAccessPerm::ReadOnly) else {
        fcd.status = *b"30";
        return;
    };
    let Ok(pager) = Pager::open_existing(io) else {
        fcd.status = *b"30";
        return;
    };
    let schema = pager.header().schema.clone();
    fcd.organization = FileOrganization::Indexed;
    fcd.min_rec_len = schema.record_bounds().min_bytes();
    fcd.max_rec_len = schema.record_bounds().max_bytes();
    if fcd.key_def_addr != 0 {
        let kdb_ptr = fcd_mut_ptr(fcd.key_def_addr);
        // SAFETY: Leading 2 bytes of KDB hold `KDB-LEN` in big-endian `COMP-X`.
        let hdr = unsafe { std::slice::from_raw_parts(kdb_ptr, 2) };
        let declared_len = usize::from(u16::from_be_bytes([
            hdr.first().copied().unwrap_or(0),
            hdr.get(1).copied().unwrap_or(0),
        ]));
        let mut entries = Vec::with_capacity(1 + schema.alternate_keys().len());
        entries.push(isam_key_to_kdb(schema.primary_key(), false));
        for alt in schema.alternate_keys() {
            entries.push(isam_key_to_kdb(alt, true));
        }
        let needed: usize = 14
            + entries.len() * 16
            + entries
                .iter()
                .map(|e| e.components.len() * 10)
                .sum::<usize>();
        let cap = declared_len.max(needed);
        // SAFETY: Caller allocated KDB block of `cap` bytes at `kdb_ptr`.
        let kdb_slice = unsafe { std::slice::from_raw_parts_mut(kdb_ptr, cap) };
        let _ignored = encode_kdb_block(&entries, kdb_slice);
    }
    fcd.status = *b"00";
}

/// Converts a persisted [`KeySpec`] into a [`KdbKeyEntry`] for `OP-QUERY-FILE` (`0x0006`).
///
/// # Arguments
///
/// * `ks` - Persisted ISAM [`KeySpec`].
/// * `is_alt` - `true` for alternate keys (`allow_duplicates` propagated).
fn isam_key_to_kdb(ks: &KeySpec, is_alt: bool) -> KdbKeyEntry {
    let suppress_char = match ks.suppression() {
        KeySuppression::None => None,
        KeySuppression::WhenAllByte(ch) => Some(*ch),
        KeySuppression::WhenExactPadded(b) => b.first().copied(),
    };
    KdbKeyEntry {
        allow_duplicates: is_alt && ks.duplicates() == DuplicateKeyPolicy::AllowedFifo,
        suppress_char,
        is_numeric: !ks.applies_collation(),
        components: ks
            .segments()
            .iter()
            .map(|seg| KdbComponent {
                offset: seg.offset(),
                length: seg.length(),
            })
            .collect(),
    }
}

/// Resolved `INDEXED` key layout `(primary_segments, alternate_keys, primary_col, alt_cols)` for `EXTFH`.
type ExtfhResolvedKeys = (
    Vec<HirKeySegment>,
    Vec<coblang_rt_core::fileio_wire::WireAltKey>,
    bool,
    Vec<bool>,
);

/// Reads an on-disk `COBLISAM` header at `resolved_path` to populate missing key and record metadata.
///
/// # Arguments
///
/// * `resolved_path` - Existing ISAM file path on disk.
/// * `min_rec` - Mutable minimum record length updated when `0`.
/// * `max_rec` - Mutable maximum record length updated when `0`.
fn load_extfh_keys_from_existing_isam(
    resolved_path: &Path,
    min_rec: &mut u32,
    max_rec: &mut u32,
) -> Option<ExtfhResolvedKeys> {
    if !crate::rt_pal::rt_fs_exists(resolved_path) {
        return None;
    }
    let io = open_existing_page_io(resolved_path, DiskAccessPerm::ReadOnly).ok()?;
    let pager = Pager::open_existing(io).ok()?;
    let schema = pager.header().schema.clone();
    if *max_rec == 0 {
        *max_rec = schema.record_bounds().max_bytes();
    }
    if *min_rec == 0 {
        *min_rec = schema.record_bounds().min_bytes();
    }
    let primary_apply_col = schema.primary_key().applies_collation();
    let primary_segs = schema
        .primary_key()
        .segments()
        .iter()
        .map(|s| HirKeySegment {
            offset: s.offset(),
            length: s.length(),
        })
        .collect();
    let mut alt_keys = Vec::new();
    let mut alt_apply_col = Vec::new();
    for ak in schema.alternate_keys() {
        alt_apply_col.push(ak.applies_collation());
        alt_keys.push(coblang_rt_core::fileio_wire::WireAltKey {
            segments: ak
                .segments()
                .iter()
                .map(|s| HirKeySegment {
                    offset: s.offset(),
                    length: s.length(),
                })
                .collect(),
            duplicates: if ak.duplicates() == DuplicateKeyPolicy::AllowedFifo {
                HirDuplicateKeyPolicy::WithDuplicates
            } else {
                HirDuplicateKeyPolicy::Unique
            },
            suppression: match ak.suppression() {
                KeySuppression::None => None,
                KeySuppression::WhenAllByte(ch) => Some(HirAltKeySuppression::WhenAllByte(*ch)),
                KeySuppression::WhenExactPadded(b) => {
                    Some(HirAltKeySuppression::WhenExactBytes(b.clone()))
                }
            },
        });
    }
    Some((primary_segs, alt_keys, primary_apply_col, alt_apply_col))
}

/// Resolves primary and alternate key specifications from `fcd.key_def_addr` or existing ISAM header.
///
/// # Arguments
///
/// * `fcd` - Decoded [`DecodedFcd`].
/// * `resolved_path` - Resolved physical path on disk.
/// * `min_rec` - Mutable minimum record length updated from header when `0`.
/// * `max_rec` - Mutable maximum record length updated from header when `0`.
///
/// # Safety
///
/// When `fcd.key_def_addr != 0`, it must point to a valid caller KDB buffer.
#[expect(
    unsafe_code,
    reason = "Reads caller-supplied KDB block at `fcd.key_def_addr` during EXTFH OPEN."
)]
unsafe fn resolve_extfh_indexed_keys(
    fcd: &DecodedFcd,
    resolved_path: &Path,
    min_rec: &mut u32,
    max_rec: &mut u32,
) -> ExtfhResolvedKeys {
    let mut primary_segs = Vec::new();
    let mut alt_keys = Vec::new();
    let mut primary_apply_col = true;
    let mut alt_apply_col = Vec::new();

    if fcd.key_def_addr != 0 {
        let kdb_ptr = fcd_const_ptr(fcd.key_def_addr);
        // SAFETY: Read KDB header (14 bytes) first to compute exact KDB span.
        let hdr = unsafe { std::slice::from_raw_parts(kdb_ptr, 14) };
        let declared_len = usize::from(u16::from_be_bytes([
            hdr.first().copied().unwrap_or(0),
            hdr.get(1).copied().unwrap_or(0),
        ]));
        let nkeys = usize::from(u16::from_be_bytes([
            hdr.get(6).copied().unwrap_or(0),
            hdr.get(7).copied().unwrap_or(0),
        ]));
        let span = declared_len.max(14 + nkeys * 64).min(8192);
        // SAFETY: Caller supplies KDB block at `kdb_ptr`.
        let kdb_bytes = unsafe { std::slice::from_raw_parts(kdb_ptr, span) };
        if let Ok(kdb_entries) = parse_kdb_block(kdb_bytes) {
            for (idx, ke) in kdb_entries.into_iter().enumerate() {
                let segs: Vec<HirKeySegment> = ke
                    .components
                    .into_iter()
                    .map(|c| HirKeySegment {
                        offset: c.offset,
                        length: c.length,
                    })
                    .collect();
                if idx == 0 {
                    primary_apply_col = !ke.is_numeric;
                    primary_segs = segs;
                } else {
                    alt_apply_col.push(!ke.is_numeric);
                    alt_keys.push(coblang_rt_core::fileio_wire::WireAltKey {
                        segments: segs,
                        duplicates: if ke.allow_duplicates {
                            HirDuplicateKeyPolicy::WithDuplicates
                        } else {
                            HirDuplicateKeyPolicy::Unique
                        },
                        suppression: ke.suppress_char.map(HirAltKeySuppression::WhenAllByte),
                    });
                }
            }
        }
    }
    if primary_segs.is_empty()
        && let Some(loaded) = load_extfh_keys_from_existing_isam(resolved_path, min_rec, max_rec)
    {
        return loaded;
    }
    if primary_segs.is_empty() {
        let key_len = u32::from(fcd.effective_key_len).max(1);
        primary_segs.push(HirKeySegment {
            offset: 0,
            length: key_len,
        });
    }
    (primary_segs, alt_keys, primary_apply_col, alt_apply_col)
}

/// Builds `(FileConnectorWireSpec, FileConnectorWireExt)` for an `EXTFH` `OPEN` request.
///
/// # Arguments
///
/// * `fcd` - Decoded [`DecodedFcd`].
/// * `raw_name` - Trimmed logical/physical filename.
/// * `bounds` - `(rec_fmt, min_rec, max_rec)`.
/// * `collating_ranks` - Optional 256-byte collating rank table.
/// * `keys` - Resolved [`ExtfhResolvedKeys`].
fn build_extfh_wire_specs(
    fcd: &DecodedFcd,
    raw_name: String,
    bounds: (HirRecordFormat, u32, u32),
    collating_ranks: Option<&[u8; 256]>,
    keys: ExtfhResolvedKeys,
) -> (FileConnectorWireSpec, FileConnectorWireExt) {
    let (rec_fmt, min_rec, max_rec) = bounds;
    let (primary_segs, alt_keys, primary_apply_col, alt_apply_col) = keys;
    let wire_spec = FileConnectorWireSpec {
        identity: WireConnectorIdentity::External(format!("EXTFH:{raw_name}")),
        file_name: raw_name.clone(),
        organization: match fcd.organization {
            FileOrganization::Sequential => HirFileOrganization::Sequential,
            FileOrganization::LineSequential => HirFileOrganization::LineSequential,
            FileOrganization::Relative => HirFileOrganization::Relative,
            FileOrganization::Indexed => HirFileOrganization::Indexed,
        },
        access_mode: match fcd.organization {
            FileOrganization::Sequential | FileOrganization::LineSequential => {
                HirFileAccessMode::Sequential
            }
            FileOrganization::Relative | FileOrganization::Indexed => match fcd.access_mode {
                AccessMode::Sequential => HirFileAccessMode::Sequential,
                AccessMode::Random => HirFileAccessMode::Random,
                AccessMode::Dynamic => HirFileAccessMode::Dynamic,
            },
        },
        optionality: match fcd.optionality {
            FileOptionality::Required => HirFileOptionality::Required,
            FileOptionality::Optional => HirFileOptionality::Optional,
        },
        assign: WireAssignKind::EnvOrLiteral(raw_name),
        record_format: rec_fmt,
        min_record_bytes: min_rec,
        max_record_bytes: max_rec,
        relative_key_digits: 9,
        lock_mode: HirFileLockMode::Manual,
        sharing_mode: None,
        padding_byte: b' ',
        print_mode: HirPrintAdvancingMode::RawBinary,
        collating_ranks: collating_ranks.copied(),
        primary_key_segments: primary_segs,
        alternate_keys: alt_keys,
    };
    let wire_ext = FileConnectorWireExt {
        dialect: FileDialectProfile::GnuStandard,
        dyn_storage: DynamicAssignStorageKind::None,
        dyn_var_name: None,
        primary_apply_collation: primary_apply_col,
        alt_apply_collation: alt_apply_col,
        has_source_location: false,
    };
    (wire_spec, wire_ext)
}

/// Opens a new `EXTFH` session for `mode` and registers its opaque handle in `extfh_sessions`.
///
/// # Arguments
///
/// * `mode` - Requested [`OpenMode`].
/// * `fcd` - Decoded [`DecodedFcd`].
///
/// # Safety
///
/// Non-zero pointers in `fcd` (`filename_addr`, `key_def_addr`, `col_seq_addr`) must be valid.
#[expect(
    unsafe_code,
    reason = "Reads caller-supplied filename, KDB, and collating buffers during EXTFH OPEN."
)]
unsafe fn extfh_open_session(mode: OpenMode, fcd: &mut DecodedFcd) {
    if fcd.open_mode.is_some()
        && fcd.handle_addr != 0
        && with_extfh_state(|st| st.extfh_sessions.contains_key(&fcd.handle_addr))
    {
        fcd.status = *b"41";
        return;
    }
    // SAFETY: Validated non-zero filename pointer read.
    let Some(raw_name) = (unsafe { read_extfh_filename(fcd) }) else {
        emit_libcob_runtime_warning("ERROR: EXTFH called with no filename pointer");
        fcd.status = [b'9', 141];
        return;
    };
    if raw_name.is_empty() {
        fcd.status = *b"31";
        return;
    }

    let prefer_existing = matches!(mode, OpenMode::Input | OpenMode::Io);
    let resolved_path = resolve_extfh_filesystem_path(&raw_name, prefer_existing);
    let mut max_rec = if fcd.max_rec_len == 0 {
        fcd.current_rec_len
    } else {
        fcd.max_rec_len
    };
    let mut min_rec = fcd.min_rec_len;
    let keys = if fcd.organization == FileOrganization::Indexed {
        // SAFETY: Caller guarantees non-zero `fcd.key_def_addr` points to a valid KDB buffer.
        unsafe { resolve_extfh_indexed_keys(fcd, &resolved_path, &mut min_rec, &mut max_rec) }
    } else {
        (Vec::new(), Vec::new(), true, Vec::new())
    };

    max_rec = max_rec.max(1);
    let rec_fmt = if fcd.is_fixed {
        min_rec = max_rec;
        HirRecordFormat::Fixed
    } else {
        if min_rec == 0 || min_rec > max_rec {
            min_rec = 1;
        }
        HirRecordFormat::Varying
    };
    let collating_ranks = (fcd.col_seq_addr != 0).then(|| {
        let cptr = fcd_const_ptr(fcd.col_seq_addr);
        // SAFETY: Non-zero `col_seq_addr` points to a 256-byte collating rank table.
        let s = unsafe { std::slice::from_raw_parts(cptr, 256) };
        let mut arr = [0_u8; 256];
        arr.copy_from_slice(s);
        arr
    });
    let (wire_spec, wire_ext) = build_extfh_wire_specs(
        fcd,
        raw_name,
        (rec_fmt, min_rec, max_rec),
        collating_ranks.as_ref(),
        keys,
    );
    finish_extfh_open_session(mode, fcd, wire_spec, wire_ext, min_rec, max_rec);
}

/// Allocates, opens, and registers an `EXTFH` [`ManagedConnector`] inside `extfh_sessions`.
///
/// # Arguments
///
/// * `mode` - Requested [`OpenMode`].
/// * `fcd` - Decoded [`DecodedFcd`] updated in place.
/// * `wire_spec` - Synthesized [`FileConnectorWireSpec`].
/// * `wire_ext` - Synthesized [`FileConnectorWireExt`].
/// * `min_rec` - Effective minimum record byte length.
/// * `max_rec` - Effective maximum record byte length.
fn finish_extfh_open_session(
    mode: OpenMode,
    fcd: &mut DecodedFcd,
    wire_spec: FileConnectorWireSpec,
    wire_ext: FileConnectorWireExt,
    min_rec: u32,
    max_rec: u32,
) {
    with_extfh_state_mut(|st| {
        let cid = FileConnectorId::new(st.next_id);
        st.next_id = st.next_id.saturating_add(1);
        let Ok(engine) = build_connector_engine(&wire_spec, &wire_ext, cid, st.locks.clone())
        else {
            fcd.status = *b"30";
            return;
        };
        let mut conn = ManagedConnector {
            lock_id: cid,
            spec: wire_spec,
            ext: wire_ext,
            engine,
            active_mode: None,
            active_path: None,
            last_assign_label: String::new(),
            last_assign_display: String::from("''"),
            pending_diag_note: None,
            os_locks: None,
            pipe: None,
            closed_with_lock: false,
            last_code: FileStatusKind::Success00.code(),
            env_cache: Cell::new(CachedConnectorEnv::default()),
            tx_marked_dirty: Cell::new(false),
            batch_hint: FileLockBatchHint::None,
        };
        let mut dummy_lc = None;
        let code = execute_open_on_connector(
            &mut conn,
            ConnectorOpenRequest {
                dyn_opt: None,
                mode,
                opt_code: 0,
                lin_vals: (0, 0, 0, 0),
            },
            &st.locks,
            &mut st.tx_checkpoints,
            &mut dummy_lc,
        );
        fcd.status = *code.as_bytes();
        if is_status_success(code) {
            let handle = st.next_extfh_handle;
            st.next_extfh_handle = st.next_extfh_handle.saturating_add(1);
            fcd.open_mode = Some(mode);
            fcd.handle_addr = handle;
            fcd.max_rec_len = max_rec;
            if fcd.is_fixed {
                fcd.min_rec_len = min_rec;
                fcd.current_rec_len = max_rec;
            }
            st.extfh_sessions.insert(handle, conn);
        }
    });
}

/// Executes `READ` (`Next`, `Previous`, or `Random`) on an open `EXTFH` session.
///
/// # Arguments
///
/// * `op` - Read [`ExtfhOp`] variant.
/// * `fcd` - Decoded [`DecodedFcd`].
///
/// # Safety
///
/// `fcd.record_addr` (when non-zero) must be writable for `max_rec_len` bytes.
#[expect(
    unsafe_code,
    reason = "Populates caller record buffer at `fcd.record_addr` during EXTFH READ."
)]
unsafe fn extfh_read_session(op: ExtfhOp, fcd: &mut DecodedFcd) {
    with_extfh_state_mut(|st| {
        let Some(conn) = st.extfh_sessions.get_mut(&fcd.handle_addr) else {
            fcd.status = *b"47";
            return;
        };
        let cap =
            usize::try_from(fcd.max_rec_len.max(conn.spec.max_record_bytes).max(1)).unwrap_or(1);
        if fcd.record_addr == 0 {
            fcd.status = *b"30";
            return;
        }
        let rec_ptr = fcd_mut_ptr(fcd.record_addr);
        // SAFETY: Caller guarantees `rec_ptr` spans at least `cap` bytes.
        let rec_slice = unsafe { std::slice::from_raw_parts_mut(rec_ptr, cap) };
        let read_kind = match op {
            ExtfhOp::ReadNext => 0,
            ExtfhOp::ReadPrevious => 1,
            _ => 2,
        };
        let mut staged_len = -1_i64;
        let mut staged_rel = -1_i64;
        let rel_in = i64::try_from(fcd.relative_key).unwrap_or(0);
        let key_slice_vec = if read_kind == 2 && fcd.effective_key_len > 0 {
            extract_extfh_key_from_record(conn, fcd.key_id, fcd.effective_key_len, rec_slice)
        } else {
            None
        };
        let code = execute_read_on_connector(
            conn,
            rec_slice,
            ConnectorReadParams {
                read_kind,
                key_idx: fcd.key_id,
                explicit_key: key_slice_vec.as_deref(),
                rel_key_in: rel_in,
            },
            ReadLockPolicy::DefaultLock,
            &mut ConnectorReadOutputs {
                rec_len: &mut staged_len,
                rel_key: &mut staged_rel,
            },
        );
        fcd.status = *code.as_bytes();
        if is_status_success(code) {
            fcd.current_rec_len = u32::try_from(staged_len).unwrap_or(fcd.current_rec_len);
            if let Ok(rk) = u64::try_from(staged_rel) {
                fcd.relative_key = rk;
            }
        }
    });
}

/// Executes `WRITE` on an open `EXTFH` session.
///
/// # Arguments
///
/// * `fcd` - Decoded [`DecodedFcd`].
///
/// # Safety
///
/// `fcd.record_addr` (when non-zero) must be readable for the record write length.
#[expect(
    unsafe_code,
    reason = "Reads caller record buffer at `fcd.record_addr` during EXTFH WRITE."
)]
unsafe fn extfh_write_session(fcd: &mut DecodedFcd) {
    with_extfh_state_mut(|st| {
        let Some(conn) = st.extfh_sessions.get_mut(&fcd.handle_addr) else {
            fcd.status = *b"48";
            return;
        };
        if fcd.record_addr == 0 {
            fcd.status = *b"30";
            return;
        }
        let write_len = compute_extfh_write_len(conn, fcd);
        let rec_ptr = fcd_const_ptr(fcd.record_addr);
        // SAFETY: Caller guarantees `rec_ptr` is readable for `write_len` bytes.
        let rec_slice = unsafe { std::slice::from_raw_parts(rec_ptr, write_len) };
        let rel_in = i64::try_from(fcd.relative_key).unwrap_or(0);
        let mut staged_rel = -1_i64;
        let mut staged_lc = -1_i64;
        let mut dummy_eop = false;
        let code = execute_write_on_connector(
            conn,
            rec_slice,
            ConnectorWriteParams {
                adv_kind: 0,
                adv_count: i64::from(fcd.line_count),
                rel_key_in: rel_in,
            },
            &mut ConnectorWriteOutputs {
                rel_key: &mut staged_rel,
                linage_counter: &mut staged_lc,
                end_of_page: &mut dummy_eop,
            },
        );
        fcd.status = *code.as_bytes();
        if is_status_success(code) {
            mark_tx_connector_dirty(&mut st.tx_checkpoints, conn);
            if let Ok(rk) = u64::try_from(staged_rel) {
                fcd.relative_key = rk;
            }
        }
    });
}

/// Executes `REWRITE` on an open `EXTFH` session.
///
/// # Arguments
///
/// * `fcd` - Decoded [`DecodedFcd`].
///
/// # Safety
///
/// `fcd.record_addr` (when non-zero) must be readable for the record write length.
#[expect(
    unsafe_code,
    reason = "Reads caller record buffer at `fcd.record_addr` during EXTFH REWRITE."
)]
unsafe fn extfh_rewrite_session(fcd: &mut DecodedFcd) {
    with_extfh_state_mut(|st| {
        let Some(conn) = st.extfh_sessions.get_mut(&fcd.handle_addr) else {
            fcd.status = *b"49";
            return;
        };
        if fcd.record_addr == 0 {
            fcd.status = *b"30";
            return;
        }
        let write_len = compute_extfh_write_len(conn, fcd);
        let rec_ptr = fcd_const_ptr(fcd.record_addr);
        // SAFETY: Caller guarantees `rec_ptr` is readable for `write_len` bytes.
        let rec_slice = unsafe { std::slice::from_raw_parts(rec_ptr, write_len) };
        let rel_in = i64::try_from(fcd.relative_key).unwrap_or(0);
        let code = execute_rewrite_on_connector(conn, rec_slice, rel_in);
        fcd.status = *code.as_bytes();
        if is_status_success(code) {
            mark_tx_connector_dirty(&mut st.tx_checkpoints, conn);
        }
    });
}

/// Executes `DELETE` record on an open `EXTFH` session.
///
/// # Arguments
///
/// * `fcd` - Decoded [`DecodedFcd`].
///
/// # Safety
///
/// `fcd.record_addr` (when non-zero) must be readable for `max_rec_len` bytes.
#[expect(
    unsafe_code,
    reason = "Reads primary key from `fcd.record_addr` during random EXTFH DELETE."
)]
unsafe fn extfh_delete_session(fcd: &mut DecodedFcd) {
    with_extfh_state_mut(|st| {
        let Some(conn) = st.extfh_sessions.get_mut(&fcd.handle_addr) else {
            fcd.status = *b"49";
            return;
        };
        let cap =
            usize::try_from(fcd.max_rec_len.max(conn.spec.max_record_bytes).max(1)).unwrap_or(1);
        let rec_opt: Option<&[u8]> = if fcd.record_addr == 0 {
            None
        } else {
            let rec_ptr = fcd_const_ptr(fcd.record_addr);
            // SAFETY: Caller guarantees `rec_ptr` spans at least `cap` bytes.
            Some(unsafe { std::slice::from_raw_parts(rec_ptr, cap) })
        };
        let rel_in = i64::try_from(fcd.relative_key).unwrap_or(0);
        let code = execute_delete_on_connector(conn, rec_opt.unwrap_or(&[]), rel_in);
        fcd.status = *code.as_bytes();
        if is_status_success(code) {
            mark_tx_connector_dirty(&mut st.tx_checkpoints, conn);
        }
    });
}

/// Executes `START` on an open `EXTFH` session.
///
/// # Arguments
///
/// * `rel` - Relational operator (`=`, `>`, `>=`, `<`, `<=`).
/// * `fcd` - Decoded [`DecodedFcd`].
///
/// # Safety
///
/// `fcd.record_addr` (when non-zero) must be readable for `max_rec_len` bytes.
#[expect(
    unsafe_code,
    reason = "Reads key bytes from `fcd.record_addr` during EXTFH START."
)]
unsafe fn extfh_start_session(rel: StartRelation, fcd: &mut DecodedFcd) {
    with_extfh_state_mut(|st| {
        let Some(conn) = st.extfh_sessions.get_mut(&fcd.handle_addr) else {
            fcd.status = *b"47";
            return;
        };
        let cap =
            usize::try_from(fcd.max_rec_len.max(conn.spec.max_record_bytes).max(1)).unwrap_or(1);
        let rec_slice: &[u8] = if fcd.record_addr == 0 {
            &[]
        } else {
            let rec_ptr = fcd_const_ptr(fcd.record_addr);
            // SAFETY: Caller guarantees `rec_ptr` spans at least `cap` bytes.
            unsafe { std::slice::from_raw_parts(rec_ptr, cap) }
        };
        let rel_code = match rel {
            StartRelation::Equal => 0,
            StartRelation::Greater => 1,
            StartRelation::GreaterOrEqual => 2,
            StartRelation::Less => 3,
            StartRelation::LessOrEqual => 4,
        };
        let key_vec =
            extract_extfh_key_from_record(conn, fcd.key_id, fcd.effective_key_len, rec_slice);
        let req_len = if fcd.effective_key_len > 0 {
            key_vec
                .as_ref()
                .map_or_else(|| usize::from(fcd.effective_key_len), Vec::len)
        } else {
            0
        };
        let rel_in = i64::try_from(fcd.relative_key).unwrap_or(0);
        let code = execute_start_on_connector(
            conn,
            rec_slice,
            rel_code,
            fcd.key_id,
            key_vec.as_deref(),
            req_len,
            rel_in,
        );
        fcd.status = *code.as_bytes();
    });
}

/// Computes the byte length to write/rewrite for an `EXTFH` operation.
///
/// # Arguments
///
/// * `conn` - Active [`ManagedConnector`].
/// * `fcd` - Decoded [`DecodedFcd`].
fn compute_extfh_write_len(conn: &ManagedConnector, fcd: &DecodedFcd) -> usize {
    let len32 = if fcd.is_fixed && conn.spec.record_format == HirRecordFormat::Fixed {
        fcd.max_rec_len.max(conn.spec.max_record_bytes)
    } else if fcd.current_rec_len > 0 {
        fcd.current_rec_len
    } else {
        fcd.max_rec_len.max(conn.spec.max_record_bytes)
    };
    usize::try_from(len32.max(1)).unwrap_or(1)
}

/// Concatenates the key segments for `key_id` out of `rec_slice` (truncating to `eff_len` when `> 0`).
///
/// # Arguments
///
/// * `conn` - Active [`ManagedConnector`].
/// * `key_id` - Key index (`0 = primary`, `1.. = alternate`).
/// * `eff_len` - Partial key byte length (`0` = full key).
/// * `rec_slice` - Caller record buffer.
fn extract_extfh_key_from_record(
    conn: &ManagedConnector,
    key_id: u16,
    eff_len: u16,
    rec_slice: &[u8],
) -> Option<Vec<u8>> {
    let segs: &[HirKeySegment] = if key_id == 0 {
        &conn.spec.primary_key_segments
    } else {
        conn.spec
            .alternate_keys
            .get(usize::from(key_id - 1))
            .map_or(&[], |ak| ak.segments.as_slice())
    };
    if segs.is_empty() {
        return None;
    }
    let mut out = Vec::new();
    for seg in segs {
        let start = usize::try_from(seg.offset).unwrap_or(0);
        let end = start.saturating_add(usize::try_from(seg.length).unwrap_or(0));
        if let Some(part) = rec_slice.get(start..end) {
            out.extend_from_slice(part);
        }
    }
    if eff_len > 0 {
        out.truncate(usize::from(eff_len));
    }
    Some(out)
}

/// Pumps all sequential records from an already-open `USING` connector directly into `sess`.
///
/// Returns `0` at normal `AT END` / absorbed status, `16` on `SORT-RETURN` session failure,
/// or `-1` when an unhandled file error requires [`coblang_rt_file_fatal_abort`].
///
/// # Arguments
///
/// * `spec_bytes` - Validated `FileConnectorWireSpec` bytes for the open `USING` connector.
/// * `rec_buf` - Mutable `FD` record buffer receiving each read record.
/// * `status_ptr` - Optional 2-byte `FILE STATUS` destination pointer.
/// * `sess` - Active `SORT` or `MERGE` session receiving each record.
///
/// # Safety
///
/// When non-null, `status_ptr` must point to 2 writable bytes.
#[expect(
    unsafe_code,
    reason = "Forwards validated `status_ptr` and `-fcallfh` buffers during bulk `USING` pump."
)]
pub(crate) unsafe fn pump_open_connector_into_sort(
    spec_bytes: &[u8],
    rec_buf: &mut [u8],
    status_ptr: *mut u8,
    sess: &mut coblang_sort::SortSession,
) -> i32 {
    with_fileio_state_mut(|st| {
        let mut checked_reserve = false;
        loop {
            st.clear_staging();
            let mut staged_len = -1_i64;
            let mut staged_rel = -1_i64;
            let (key, cur_mode, status_code) = {
                let Ok((key, conn)) = ensure_connector_registered(
                    &mut st.connectors,
                    &mut st.next_id,
                    &st.locks,
                    spec_bytes,
                ) else {
                    return -1;
                };
                if !checked_reserve {
                    checked_reserve = true;
                    if sess.can_reserve_input()
                        && let Some(path) = conn.active_path.as_deref()
                        && let Some(len) = crate::rt_pal::rt_fs_file_len(path)
                    {
                        sess.reserve_for_input_bytes(len);
                    }
                }
                let code = if let Some(callfh) = active_callfh_handler() {
                    let fh_reg = ensure_connector_fh_reg(
                        &mut st.fh_regs,
                        &key,
                        conn,
                        rec_buf.as_mut_ptr() as usize as u64,
                    );
                    // SAFETY: `fh_reg.fcd_buf` is a pinned `FCD3` block and `rec_buf` is valid.
                    unsafe {
                        dispatch_callfh_read(
                            callfh,
                            conn,
                            fh_reg,
                            rec_buf,
                            ConnectorReadParams {
                                read_kind: 0,
                                key_idx: 0,
                                explicit_key: None,
                                rel_key_in: 0,
                            },
                            &mut ConnectorReadOutputs {
                                rec_len: &mut staged_len,
                                rel_key: &mut staged_rel,
                            },
                        )
                    }
                } else {
                    execute_read_on_connector(
                        conn,
                        rec_buf,
                        ConnectorReadParams {
                            read_kind: 0,
                            key_idx: 0,
                            explicit_key: None,
                            rel_key_in: 0,
                        },
                        ReadLockPolicy::DefaultLock,
                        &mut ConnectorReadOutputs {
                            rec_len: &mut staged_len,
                            rel_key: &mut staged_rel,
                        },
                    )
                };
                conn.last_code = code;
                maybe_trace_read(conn, 0, 0, None, rec_buf, (staged_len, 0, staged_rel), code);
                (key, conn.active_mode, code)
            };
            st.last_rec_len = staged_len;
            st.last_rel_key = staged_rel;
            // SAFETY: Caller guarantees non-null `status_ptr` points to 2 writable bytes.
            unsafe { store_status_if_present(status_ptr, status_code) };
            let post_rc = finalize_post_io(
                st,
                &key,
                status_code,
                cur_mode,
                PostIoDispatchSpec::with_handlers(1, INLINE_FLAG_HAS_ON, status_ptr, 0),
            );
            if post_rc == POST_IO_FATAL_ABORT {
                return -1;
            }
            if post_rc != POST_IO_CONTINUE || !is_status_success(status_code) {
                return 0;
            }
            let actual = usize::try_from(staged_len.max(0))
                .unwrap_or(0)
                .min(rec_buf.len());
            let raw_rec = rec_buf.get(..actual).unwrap_or(&[]);
            if crate::sort_abi::release_slice_into_session(sess, raw_rec) != 0 {
                return 16;
            }
        }
    })
}

/// Parameters describing the `SD` and `FD` record buffers during [`drain_sort_into_open_connector`].
pub(crate) struct BulkGivingDrainSpec {
    /// Mutable `SD` record area pointer (may alias `fd_ptr` under `SAME RECORD AREA`).
    pub(crate) sd_ptr: *mut u8,
    /// `SD` record area byte capacity.
    pub(crate) sd_max_len: usize,
    /// `SD` pad byte.
    pub(crate) sd_pad_byte: u8,
    /// Mutable `FD` record area pointer.
    pub(crate) fd_ptr: *mut u8,
    /// Minimum `FD` record byte length (`>= 1`).
    pub(crate) fd_min_len: usize,
    /// Maximum `FD` record byte length (`>= fd_min_len`).
    pub(crate) fd_max_len: usize,
    /// Whether the target `GIVING` file uses `RECORD IS VARYING`.
    pub(crate) is_varying: bool,
    /// Optional 2-byte `FILE STATUS` destination pointer.
    pub(crate) status_ptr: *mut u8,
}

/// Writes one returned `SORT`/`MERGE` record `rec` into the open `GIVING` connector `spec_bytes`.
///
/// # Arguments
///
/// * `st` - Mutable thread-local [`FileIoThreadState`].
/// * `spec_bytes` - Validated `FileConnectorWireSpec` bytes for the open `GIVING` connector.
/// * `drain` - [`BulkGivingDrainSpec`] buffer pointers and bounds.
/// * `rec` - Returned record slice from `SortSession`.
///
/// # Safety
///
/// Non-null `sd_ptr`, `fd_ptr`, and `status_ptr` in `drain` must be writable for `sd_max_len`, `fd_max_len`, and `2` bytes respectively.
#[expect(
    unsafe_code,
    reason = "Copies returned record into disjointly scoped `sd_ptr`/`fd_ptr` buffers and updates `status_ptr`."
)]
unsafe fn drain_single_record_into_connector(
    st: &mut FileIoThreadState,
    spec_bytes: &[u8],
    drain: &BulkGivingDrainSpec,
    rec: &[u8],
) -> i32 {
    if drain.sd_max_len > 0 {
        // SAFETY: Validated non-null `sd_ptr` for `sd_max_len` bytes; borrow ends immediately.
        let sd_buf = unsafe { core::slice::from_raw_parts_mut(drain.sd_ptr, drain.sd_max_len) };
        copy_record_into_fd(sd_buf, rec, drain.sd_pad_byte);
    }
    st.clear_staging();
    let mut staged_rel = -1_i64;
    let mut staged_lc = -1_i64;
    let mut reached_eop = false;
    let (key, cur_mode, status_code) = {
        let Ok((key, conn)) =
            ensure_connector_registered(&mut st.connectors, &mut st.next_id, &st.locks, spec_bytes)
        else {
            return -1;
        };
        let fd_pad = conn.spec.padding_byte;
        let write_len = if drain.is_varying {
            rec.len().clamp(drain.fd_min_len, drain.fd_max_len)
        } else {
            drain.fd_max_len
        }
        .min(drain.fd_max_len);
        // SAFETY: Validated non-null `fd_ptr` for `fd_max_len >= 1` bytes; disjoint scope from `sd_buf`.
        let fd_buf = unsafe { core::slice::from_raw_parts_mut(drain.fd_ptr, drain.fd_max_len) };
        copy_record_into_fd(fd_buf, rec, fd_pad);
        let write_slice: &[u8] = fd_buf.get(..write_len).unwrap_or(&[]);
        let code = if let Some(callfh) = active_callfh_handler() {
            let fh_reg = ensure_connector_fh_reg(
                &mut st.fh_regs,
                &key,
                conn,
                write_slice.as_ptr() as usize as u64,
            );
            // SAFETY: `fh_reg.fcd_buf` is a pinned `FCD3` block and `write_slice` is valid.
            unsafe {
                dispatch_callfh_write(
                    callfh,
                    conn,
                    fh_reg,
                    write_slice,
                    ConnectorWriteParams {
                        adv_kind: 0,
                        adv_count: 0,
                        rel_key_in: 0,
                    },
                    &mut staged_rel,
                )
            }
        } else {
            execute_write_on_connector(
                conn,
                write_slice,
                ConnectorWriteParams {
                    adv_kind: 0,
                    adv_count: 0,
                    rel_key_in: 0,
                },
                &mut ConnectorWriteOutputs {
                    rel_key: &mut staged_rel,
                    linage_counter: &mut staged_lc,
                    end_of_page: &mut reached_eop,
                },
            )
        };
        conn.last_code = code;
        maybe_trace_write(conn, write_slice, 0, staged_rel, code);
        if is_status_success(code) {
            mark_tx_connector_dirty(&mut st.tx_checkpoints, conn);
        }
        (key, conn.active_mode, code)
    };
    st.last_rel_key = staged_rel;
    st.last_linage_counter = staged_lc;
    // SAFETY: Caller guarantees non-null `status_ptr` points to 2 writable bytes.
    unsafe { store_status_if_present(drain.status_ptr, status_code) };
    let post_rc = finalize_post_io(
        st,
        &key,
        status_code,
        cur_mode,
        PostIoDispatchSpec {
            reached_eop,
            ..PostIoDispatchSpec::plain(drain.status_ptr, 0)
        },
    );
    if post_rc == POST_IO_FATAL_ABORT {
        -1
    } else {
        0
    }
}

/// Drains all sorted/merged records from `sess` directly into an already-open `GIVING` connector.
///
/// Returns `0` when all records are written, `16` on `SORT-RETURN` session failure,
/// or `-1` when an unhandled file error requires [`coblang_rt_file_fatal_abort`].
///
/// # Arguments
///
/// * `spec_bytes` - Validated `FileConnectorWireSpec` bytes for the open `GIVING` connector.
/// * `drain` - [`BulkGivingDrainSpec`] buffer pointers and bounds.
/// * `sess` - Active `SORT` or `MERGE` session in `ReturningOutput` state.
///
/// # Safety
///
/// Non-null `sd_ptr`, `fd_ptr`, and `status_ptr` must be writable for `sd_max_len`, `fd_max_len`, and `2` bytes respectively.
#[expect(
    unsafe_code,
    reason = "Delegates per-record buffer writes to audited `drain_single_record_into_connector`."
)]
pub(crate) unsafe fn drain_sort_into_open_connector(
    spec_bytes: &[u8],
    drain: &BulkGivingDrainSpec,
    sess: &mut coblang_sort::SortSession,
) -> i32 {
    with_fileio_state_mut(|st| {
        loop {
            let mut step_rc = 0_i32;
            let next_res = sess.return_next_with(|rec| {
                // SAFETY: Caller upholds `sd_ptr`, `fd_ptr`, and `status_ptr` validity across the drain loop.
                step_rc = unsafe { drain_single_record_into_connector(st, spec_bytes, drain, rec) };
            });
            match next_res {
                Ok(Some(())) => {
                    if step_rc != 0 {
                        return step_rc;
                    }
                }
                Ok(None) => return 0,
                Err(_) => {
                    sess.abort();
                    return 16;
                }
            }
        }
    })
}

/// Safe test-only wrappers for integration testing `fileio_abi` from crates with `unsafe_code = "forbid"`.
#[doc(hidden)]
pub mod test_support {
    #[cfg(any(unix, windows))]
    use core::ffi::c_int;
    #[cfg(unix)]
    use core::ffi::c_void;
    use core::ptr;
    #[cfg(not(target_family = "wasm"))]
    use std::fs::File;
    use std::io;
    use std::path::Path;
    #[cfg(windows)]
    use std::process::Command;
    #[cfg(not(target_family = "wasm"))]
    use std::process::Stdio;

    use coblang_common::{FileStatusCode, FileStatusKind};
    use coblang_rt_core::exceptions::{ExceptionCode, ExceptionRecord};
    use coblang_rt_core::with_global_runtime;

    #[cfg(unix)]
    #[expect(
        unsafe_code,
        reason = "POSIX `fork`/`waitpid`/`pipe`/`dup`/`dup2`/`close`/`write` bindings for testing file-I/O."
    )]
    unsafe extern "C" {
        /// Forks a child process so `std::process::exit(1)` flushes coverage counters cleanly.
        fn fork() -> c_int;

        /// Waits for child `pid` to terminate.
        ///
        /// # Arguments
        ///
        /// * `pid` - Child process identifier.
        /// * `status` - Output wait-status pointer.
        /// * `options` - `waitpid` option flags.
        fn waitpid(pid: c_int, status: *mut c_int, options: c_int) -> c_int;

        /// Creates a unidirectional POSIX pipe `[read_fd, write_fd]`.
        ///
        /// # Arguments
        ///
        /// * `fds` - Two-element `[read_fd, write_fd]` output pointer.
        fn pipe(fds: *mut c_int) -> c_int;

        /// Duplicates file descriptor `oldfd`.
        ///
        /// # Arguments
        ///
        /// * `oldfd` - Source file descriptor.
        fn dup(oldfd: c_int) -> c_int;

        /// Duplicates `oldfd` onto `newfd`.
        ///
        /// # Arguments
        ///
        /// * `oldfd` - Source file descriptor.
        /// * `newfd` - Destination file descriptor.
        fn dup2(oldfd: c_int, newfd: c_int) -> c_int;

        /// Closes file descriptor `fd`.
        ///
        /// # Arguments
        ///
        /// * `fd` - File descriptor to close.
        fn close(fd: c_int) -> c_int;

        /// Writes `count` bytes from `buf` to `fd`.
        ///
        /// # Arguments
        ///
        /// * `fd` - Destination file descriptor.
        /// * `buf` - Source byte buffer pointer.
        /// * `count` - Number of bytes to write.
        fn write(fd: c_int, buf: *const c_void, count: usize) -> isize;
    }

    /// Reader stub whose `read` and `fill_buf` methods deterministically fail with an I/O error.
    struct FailingPipeReader;

    impl io::Read for FailingPipeReader {
        /// Deterministically returns an injected pipe `read` error.
        ///
        /// # Arguments
        ///
        /// * `_buf` - Ignored destination byte buffer.
        fn read(&mut self, _buf: &mut [u8]) -> io::Result<usize> {
            Err(io::Error::other("injected pipe read failure"))
        }
    }

    impl io::BufRead for FailingPipeReader {
        /// Deterministically returns an injected pipe `fill_buf` error.
        fn fill_buf(&mut self) -> io::Result<&[u8]> {
            Err(io::Error::other("injected pipe fill_buf failure"))
        }

        /// No-op buffer consumption on [`FailingPipeReader`].
        ///
        /// # Arguments
        ///
        /// * `_amt` - Ignored byte count.
        fn consume(&mut self, _amt: usize) {}
    }

    /// Converts `Option<&[u8]>` into `(*const u8, usize)`, using `(null, null_len)` for `None`.
    ///
    /// # Arguments
    ///
    /// * `opt` - Optional byte slice.
    /// * `null_len` - Length passed alongside a null pointer when `opt` is `None`.
    const fn raw_in_ptr_len(opt: Option<&[u8]>, null_len: usize) -> (*const u8, usize) {
        match opt {
            Some(s) => (s.as_ptr(), s.len()),
            None => (ptr::null(), null_len),
        }
    }

    /// Converts `Option<&mut [u8; 2]>` into a nullable status buffer pointer.
    ///
    /// # Arguments
    ///
    /// * `opt` - Optional 2-byte status buffer.
    const fn status_mut_ptr(opt: Option<&mut [u8; 2]>) -> *mut u8 {
        match opt {
            Some(s) => s.as_mut_ptr(),
            None => ptr::null_mut(),
        }
    }

    /// Safe wrapper around [`super::coblang_rt_file_set_linage`].
    ///
    /// # Arguments
    ///
    /// * `spec` - Optional serialized wire spec (`None` passes `(null, 4)`).
    /// * `lin` - `(body, footing, top, bottom)` `LINAGE` parameters.
    #[must_use]
    #[expect(
        unsafe_code,
        reason = "Forwards slice or null test pointers to C-ABI entrypoint."
    )]
    pub fn file_set_linage(spec: Option<&[u8]>, lin: (i64, i64, i64, i64)) -> i32 {
        let (sp, sl) = raw_in_ptr_len(spec, 4);
        // SAFETY: `sp` is either derived from `spec` with exact `sl` or null (handled by `read_raw_slice`).
        unsafe { super::coblang_rt_file_set_linage(sp, sl, lin.0, lin.1, lin.2, lin.3) }
    }

    /// Safe wrapper around [`super::coblang_rt_file_open`].
    ///
    /// # Arguments
    ///
    /// * `spec` - Optional serialized wire spec (`None` passes `(null, 4)`).
    /// * `dyn_path` - Optional dynamic `ASSIGN` buffer (`None` passes `(null, 0)`).
    /// * `mode_opt` - `(mode_code, opt_code)` pair.
    /// * `lin` - `(body, footing, top, bottom)` `LINAGE` values.
    /// * `status` - Optional 2-byte `FILE STATUS` output buffer.
    /// * `decl_mask` - `DECL_MASK_*` bitmask.
    #[must_use]
    #[expect(
        unsafe_code,
        reason = "Forwards slice or null test pointers to C-ABI entrypoint."
    )]
    pub fn file_open(
        spec: Option<&[u8]>,
        dyn_path: Option<&[u8]>,
        mode_opt: (i32, i32),
        lin: (i64, i64, i64, i64),
        status: Option<&mut [u8; 2]>,
        decl_mask: i32,
    ) -> i32 {
        let (sp, sl) = raw_in_ptr_len(spec, 4);
        let (dp, dl) = raw_in_ptr_len(dyn_path, 0);
        let st_ptr = status_mut_ptr(status);
        // SAFETY: All non-null pointers span their exact slice lengths; null pointers test guard paths.
        unsafe {
            super::coblang_rt_file_open(
                sp, sl, dp, dl, mode_opt.0, mode_opt.1, lin.0, lin.1, lin.2, lin.3, st_ptr,
                decl_mask,
            )
        }
    }

    /// Safe wrapper around [`super::coblang_rt_file_close`].
    ///
    /// # Arguments
    ///
    /// * `spec` - Optional serialized wire spec (`None` passes `(null, 4)`).
    /// * `disp_code` - Close disposition code (`0..=4`).
    /// * `status` - Optional 2-byte `FILE STATUS` output buffer.
    /// * `decl_mask` - `DECL_MASK_*` bitmask.
    #[must_use]
    #[expect(
        unsafe_code,
        reason = "Forwards slice or null test pointers to C-ABI entrypoint."
    )]
    pub fn file_close(
        spec: Option<&[u8]>,
        disp_code: i32,
        status: Option<&mut [u8; 2]>,
        decl_mask: i32,
    ) -> i32 {
        let (sp, sl) = raw_in_ptr_len(spec, 4);
        let st_ptr = status_mut_ptr(status);
        // SAFETY: Validated slice or null guard pointers.
        unsafe { super::coblang_rt_file_close(sp, sl, disp_code, st_ptr, decl_mask) }
    }

    /// Safe wrapper around [`super::coblang_rt_file_read`].
    ///
    /// # Arguments
    ///
    /// * `spec` - Optional serialized wire spec (`None` passes `(null, 4)`).
    /// * `rec` - Optional destination record buffer (`None` passes `(null, null_rec_len)`).
    /// * `null_rec_len` - Byte length passed when `rec` is `None`.
    /// * `kind_key_rel` - `(read_kind, key_idx, rel_key_in)` tuple.
    /// * `key` - Optional explicit `KEY IS` slice.
    /// * `lock_flags` - `(lock_code, inline_flags, decl_mask)` tuple.
    /// * `status` - Optional 2-byte `FILE STATUS` output buffer.
    #[must_use]
    #[expect(
        unsafe_code,
        reason = "Forwards slice or null test pointers to C-ABI entrypoint."
    )]
    pub fn file_read(
        spec: Option<&[u8]>,
        rec: Option<&mut [u8]>,
        null_rec_len: usize,
        kind_key_rel: (i32, i32, i64),
        key: Option<&[u8]>,
        lock_flags: (i32, i32, i32),
        status: Option<&mut [u8; 2]>,
    ) -> i32 {
        let (sp, sl) = raw_in_ptr_len(spec, 4);
        let (rp, rl) = rec.map_or((ptr::null_mut(), null_rec_len), |b| {
            (b.as_mut_ptr(), b.len())
        });
        let (kp, kl) = raw_in_ptr_len(key, 0);
        let st_ptr = status_mut_ptr(status);
        // SAFETY: Validated slice or null guard pointers.
        unsafe {
            super::coblang_rt_file_read(
                sp,
                sl,
                rp,
                rl,
                kind_key_rel.0,
                kind_key_rel.1,
                kp,
                kl,
                kind_key_rel.2,
                lock_flags.0,
                lock_flags.1,
                st_ptr,
                lock_flags.2,
            )
        }
    }

    /// Safe wrapper around [`super::coblang_rt_file_write`].
    ///
    /// # Arguments
    ///
    /// * `spec` - Optional serialized wire spec (`None` passes `(null, 4)`).
    /// * `rec` - Optional source record slice (`None` passes `(null, 4)`).
    /// * `adv` - `(adv_kind, adv_count)` pair.
    /// * `rel_handler_flags` - `(rel_key_in, handler_kind, inline_flags)` tuple.
    /// * `status` - Optional 2-byte `FILE STATUS` output buffer.
    /// * `decl_mask` - `DECL_MASK_*` bitmask.
    #[must_use]
    #[expect(
        unsafe_code,
        reason = "Forwards slice or null test pointers to C-ABI entrypoint."
    )]
    pub fn file_write(
        spec: Option<&[u8]>,
        rec: Option<&[u8]>,
        adv: (i32, i64),
        rel_handler_flags: (i64, i32, i32),
        status: Option<&mut [u8; 2]>,
        decl_mask: i32,
    ) -> i32 {
        let (sp, sl) = raw_in_ptr_len(spec, 4);
        let (rp, rl) = raw_in_ptr_len(rec, 4);
        let st_ptr = status_mut_ptr(status);
        // SAFETY: Validated slice or null guard pointers.
        unsafe {
            super::coblang_rt_file_write(
                sp,
                sl,
                rp,
                rl,
                adv.0,
                adv.1,
                rel_handler_flags.0,
                rel_handler_flags.1,
                rel_handler_flags.2,
                st_ptr,
                decl_mask,
            )
        }
    }

    /// Safe wrapper around [`super::coblang_rt_file_rewrite`].
    ///
    /// # Arguments
    ///
    /// * `spec` - Optional serialized wire spec (`None` passes `(null, 4)`).
    /// * `rec` - Optional replacement record slice (`None` passes `(null, 4)`).
    /// * `rel_key_in` - 1-based `RELATIVE KEY`.
    /// * `inline_flags` - Inline clause bitmask.
    /// * `status` - Optional 2-byte `FILE STATUS` output buffer.
    /// * `decl_mask` - `DECL_MASK_*` bitmask.
    #[must_use]
    #[expect(
        unsafe_code,
        reason = "Forwards slice or null test pointers to C-ABI entrypoint."
    )]
    pub fn file_rewrite(
        spec: Option<&[u8]>,
        rec: Option<&[u8]>,
        rel_key_in: i64,
        inline_flags: i32,
        status: Option<&mut [u8; 2]>,
        decl_mask: i32,
    ) -> i32 {
        let (sp, sl) = raw_in_ptr_len(spec, 4);
        let (rp, rl) = raw_in_ptr_len(rec, 4);
        let st_ptr = status_mut_ptr(status);
        // SAFETY: Validated slice or null guard pointers.
        unsafe {
            super::coblang_rt_file_rewrite(
                sp,
                sl,
                rp,
                rl,
                rel_key_in,
                inline_flags,
                st_ptr,
                decl_mask,
            )
        }
    }

    /// Safe wrapper around [`super::coblang_rt_file_delete`].
    ///
    /// # Arguments
    ///
    /// * `spec` - Optional serialized wire spec (`None` passes `(null, 4)`).
    /// * `rec` - Optional current record slice (`None` passes `(null, 4)`).
    /// * `rel_key_in` - 1-based `RELATIVE KEY`.
    /// * `inline_flags` - Inline clause bitmask.
    /// * `status` - Optional 2-byte `FILE STATUS` output buffer.
    /// * `decl_mask` - `DECL_MASK_*` bitmask.
    #[must_use]
    #[expect(
        unsafe_code,
        reason = "Forwards slice or null test pointers to C-ABI entrypoint."
    )]
    pub fn file_delete(
        spec: Option<&[u8]>,
        rec: Option<&[u8]>,
        rel_key_in: i64,
        inline_flags: i32,
        status: Option<&mut [u8; 2]>,
        decl_mask: i32,
    ) -> i32 {
        let (sp, sl) = raw_in_ptr_len(spec, 4);
        let (rp, rl) = raw_in_ptr_len(rec, 4);
        let st_ptr = status_mut_ptr(status);
        // SAFETY: Validated slice or null guard pointers.
        unsafe {
            super::coblang_rt_file_delete(
                sp,
                sl,
                rp,
                rl,
                rel_key_in,
                inline_flags,
                st_ptr,
                decl_mask,
            )
        }
    }

    /// Safe wrapper around [`super::coblang_rt_file_delete_physical`].
    ///
    /// # Arguments
    ///
    /// * `spec` - Optional serialized wire spec (`None` passes `(null, 4)`).
    /// * `dyn_path` - Optional dynamic `ASSIGN` buffer (`None` passes `(null, 0)`).
    /// * `inline_flags` - Inline clause bitmask.
    /// * `status` - Optional 2-byte `FILE STATUS` output buffer.
    /// * `decl_mask` - `DECL_MASK_*` bitmask.
    #[must_use]
    #[expect(
        unsafe_code,
        reason = "Forwards slice or null test pointers to C-ABI entrypoint."
    )]
    pub fn file_delete_physical(
        spec: Option<&[u8]>,
        dyn_path: Option<&[u8]>,
        inline_flags: i32,
        status: Option<&mut [u8; 2]>,
        decl_mask: i32,
    ) -> i32 {
        let (sp, sl) = raw_in_ptr_len(spec, 4);
        let (dp, dl) = raw_in_ptr_len(dyn_path, 0);
        let st_ptr = status_mut_ptr(status);
        // SAFETY: Validated slice or null guard pointers.
        unsafe {
            super::coblang_rt_file_delete_physical(sp, sl, dp, dl, inline_flags, st_ptr, decl_mask)
        }
    }

    /// Safe wrapper around [`super::coblang_rt_file_start`].
    ///
    /// # Arguments
    ///
    /// * `spec` - Optional serialized wire spec (`None` passes `(null, 4)`).
    /// * `rec` - Optional record buffer (`None` passes `(null, 4)`).
    /// * `start_key_rel` - `(start_kind, key_idx, rel_key_in)` tuple.
    /// * `key` - Optional explicit key prefix (`None` passes `(null, req_key_len)`).
    /// * `req_key_len` - Explicit key length passed when `key` is `None`.
    /// * `flags_decl` - `(inline_flags, decl_mask)` pair.
    /// * `status` - Optional 2-byte `FILE STATUS` output buffer.
    #[must_use]
    #[expect(
        unsafe_code,
        reason = "Forwards slice or null test pointers to C-ABI entrypoint."
    )]
    pub fn file_start(
        spec: Option<&[u8]>,
        rec: Option<&[u8]>,
        start_key_rel: (i32, i32, i64),
        key: Option<&[u8]>,
        req_key_len: usize,
        flags_decl: (i32, i32),
        status: Option<&mut [u8; 2]>,
    ) -> i32 {
        let (sp, sl) = raw_in_ptr_len(spec, 4);
        let (rp, rl) = raw_in_ptr_len(rec, 4);
        let (kp, kl) = raw_in_ptr_len(key, req_key_len);
        let st_ptr = status_mut_ptr(status);
        // SAFETY: Validated slice or null guard pointers.
        unsafe {
            super::coblang_rt_file_start(
                sp,
                sl,
                rp,
                rl,
                start_key_rel.0,
                start_key_rel.1,
                kp,
                kl,
                start_key_rel.2,
                flags_decl.0,
                st_ptr,
                flags_decl.1,
            )
        }
    }

    /// Safe wrapper around [`super::coblang_rt_file_unlock`].
    ///
    /// # Arguments
    ///
    /// * `spec` - Optional serialized wire spec (`None` passes `(null, 4)`).
    /// * `status` - Optional 2-byte `FILE STATUS` output buffer.
    /// * `decl_mask` - `DECL_MASK_*` bitmask.
    #[must_use]
    #[expect(
        unsafe_code,
        reason = "Forwards slice or null test pointers to C-ABI entrypoint."
    )]
    pub fn file_unlock(spec: Option<&[u8]>, status: Option<&mut [u8; 2]>, decl_mask: i32) -> i32 {
        let (sp, sl) = raw_in_ptr_len(spec, 4);
        let st_ptr = status_mut_ptr(status);
        // SAFETY: Validated slice or null guard pointers.
        unsafe { super::coblang_rt_file_unlock(sp, sl, st_ptr, decl_mask) }
    }

    /// Safe wrapper around [`super::coblang_rt_file_fatal_abort`] when process exit is suppressed.
    ///
    /// # Arguments
    ///
    /// * `spec` - Optional fallback wire spec (`None` passes `(null, 4)`).
    #[must_use]
    #[expect(
        unsafe_code,
        reason = "Forwards slice or null test pointers to C-ABI entrypoint."
    )]
    pub fn file_fatal_abort(spec: Option<&[u8]>) -> i32 {
        let (sp, sl) = raw_in_ptr_len(spec, 4);
        // SAFETY: Validated slice or null guard pointers with `suppress_exit_for_tests` set by caller.
        unsafe { super::coblang_rt_file_fatal_abort(sp, sl) }
    }

    /// Redirects POSIX `STDIN_FILENO` (`0`) to a pipe containing `input` for the duration of `f`.
    ///
    /// # Arguments
    ///
    /// * `input` - Bytes written to the pipe before calling `f`.
    /// * `f` - Callback reading from standard input.
    #[cfg(unix)]
    #[expect(
        unsafe_code,
        reason = "Audited POSIX `pipe`/`dup`/`dup2` redirection under test lock."
    )]
    pub fn with_stdin_bytes(input: &[u8], f: impl FnOnce()) {
        let mut fds: [c_int; 2] = [0; 2];
        // SAFETY: `fds` is a 2-element stack array; caller holds `FILEIO_ABI_LOCK`.
        unsafe {
            let _ignored = pipe(fds.as_mut_ptr());
            let [rfd, wfd] = fds;
            let _ignored = write(wfd, input.as_ptr().cast::<c_void>(), input.len());
            let _ignored = close(wfd);
            let saved = dup(0);
            let _ignored = dup2(rfd, 0);
            let _ignored = close(rfd);
            f();
            let _ignored = dup2(saved, 0);
            let _ignored = close(saved);
        }
    }

    /// Forks a child process that runs [`super::coblang_rt_file_fatal_abort`] with `suppress = false`,
    /// returning the `waitpid` status word.
    ///
    /// # Arguments
    ///
    /// * `spec` - Fallback wire spec slice.
    #[cfg(unix)]
    #[must_use]
    #[expect(
        unsafe_code,
        reason = "Audited POSIX `fork`/`waitpid` around fatal exit path."
    )]
    pub fn run_forked_fatal_abort(spec: &[u8]) -> i32 {
        // SAFETY: Standard POSIX `fork` in single-threaded test lock scope.
        let pid = unsafe { fork() };
        if pid == 0 {
            super::set_suppress_fatal_exit_for_tests(false);
            // SAFETY: `spec` is a valid slice; child terminates via `std::process::exit(1)`.
            unsafe { super::coblang_rt_file_fatal_abort(spec.as_ptr(), spec.len()) }
        } else {
            let mut wstatus: c_int = 0;
            // SAFETY: `pid` is the positive child PID and `wstatus` is a valid stack `c_int`.
            let _ignored = unsafe { waitpid(pid, &raw mut wstatus, 0) };
            wstatus
        }
    }

    /// Redirects Windows UCRT `stdin` (`fd 0`) to a pipe containing `input` for the duration of `f`.
    ///
    /// # Arguments
    ///
    /// * `input` - Bytes written to the pipe before calling `f`.
    /// * `f` - Callback reading from standard input.
    #[cfg(windows)]
    #[expect(
        unsafe_code,
        reason = "Audited UCRT `_open_osfhandle`/`_dup`/`_dup2`/`_close` stdin redirection under test lock."
    )]
    pub fn with_stdin_bytes(input: &[u8], f: impl FnOnce()) {
        use std::io::Write as _;
        use std::os::windows::io::IntoRawHandle as _;

        unsafe extern "C" {
            /// Associates a UCRT descriptor with a Win32 OS `HANDLE`.
            ///
            /// # Arguments
            ///
            /// * `osfhandle` - Raw Win32 handle.
            /// * `flags` - UCRT open flags (`0`).
            fn _open_osfhandle(osfhandle: isize, flags: c_int) -> c_int;
            /// Duplicates open UCRT descriptor `oldfd`.
            ///
            /// # Arguments
            ///
            /// * `oldfd` - Source descriptor.
            fn _dup(oldfd: c_int) -> c_int;
            /// Duplicates `oldfd` onto target descriptor `newfd`.
            ///
            /// # Arguments
            ///
            /// * `oldfd` - Source descriptor.
            /// * `newfd` - Target descriptor.
            fn _dup2(oldfd: c_int, newfd: c_int) -> c_int;
            /// Closes UCRT descriptor `fd`.
            ///
            /// # Arguments
            ///
            /// * `fd` - Descriptor to close.
            fn _close(fd: c_int) -> c_int;
        }

        let _ignored = io::pipe().ok().map(|(reader, mut writer)| {
            let _ignored = writer.write_all(input);
            drop(writer);
            // SAFETY: Transfers `reader` exclusively to UCRT `_open_osfhandle` and restores fd `0` around `f()`.
            crate::cob_gcobol_posix_abi::with_suppressed_ucrt_invalid_param(|| unsafe {
                let rfd = _open_osfhandle(reader.into_raw_handle() as isize, 0);
                let saved = _dup(0);
                let _ignored = _dup2(rfd, 0);
                let _ignored = _close(rfd);
                f();
                let _ignored = _dup2(saved, 0);
                let _ignored = _close(saved);
            });
        });
    }

    /// Spawns an isolated single-threaded child worker on Windows that runs
    /// [`super::coblang_rt_file_fatal_abort`] with `suppress = false`, returning its non-zero exit code.
    ///
    /// # Arguments
    ///
    /// * `spec` - Fallback wire spec slice.
    #[cfg(windows)]
    #[must_use]
    pub fn run_forked_fatal_abort(spec: &[u8]) -> i32 {
        let _ignored = core::hint::black_box(&(spec));
        std::env::current_exe()
            .ok()
            .and_then(|exe| {
                Command::new(exe)
                    .args([
                        "--test-threads=1",
                        "--ignored",
                        "--exact",
                        "isolated_windows_fatal_abort_worker",
                        "--nocapture",
                    ])
                    .status()
                    .ok()
            })
            .and_then(|st| st.code())
            .unwrap_or(1)
    }

    /// Exposes `super::write_report_line_to_open_file` for integration tests.
    ///
    /// # Arguments
    ///
    /// * `file_name` - Logical COBOL `FD` name.
    /// * `line_bytes` - Formatted report line bytes.
    /// * `adv_kind` - Advancing mode (`2` = lines, `4` = page).
    /// * `adv_count` - Line advance count.
    pub fn write_report_line(file_name: &str, line_bytes: &[u8], adv_kind: u32, adv_count: i64) {
        super::write_report_line_to_open_file(file_name, line_bytes, adv_kind, adv_count);
    }

    /// Exposes `super::implicit_close_open_files_with_warning` for integration tests.
    ///
    /// # Arguments
    ///
    /// * `site_label` - Source `<file>:<line>` site string.
    #[must_use]
    pub fn implicit_close_warning(site_label: &str) -> bool {
        super::implicit_close_open_files_with_warning(site_label)
    }

    /// Exposes `super::fatal_file_status_description` for integration tests.
    ///
    /// # Arguments
    ///
    /// * `code` - 2-byte [`FileStatusCode`].
    #[must_use]
    pub const fn status_description(code: FileStatusCode) -> &'static str {
        super::fatal_file_status_description(code)
    }

    /// Safe wrapper around [`super::EXTFH`].
    ///
    /// # Arguments
    ///
    /// * `opcode` - Optional 2-byte `[hi, lo]` opcode (`None` passes null).
    /// * `fcd` - Optional mutable FCD byte buffer (`None` passes null).
    #[must_use]
    #[expect(
        unsafe_code,
        reason = "Forwards validated FCD and opcode buffers to `EXTFH`."
    )]
    pub fn extfh_call(opcode: Option<&[u8; 2]>, fcd: Option<&mut [u8]>) -> i32 {
        let op_ptr = opcode.map_or(ptr::null(), |op| op.as_ptr());
        let fcd_ptr = fcd.map_or(ptr::null_mut(), <[u8]>::as_mut_ptr);
        // SAFETY: Caller supplies full `FCD2`/`FCD3` buffers with exposed-provenance stack addresses, or null for guard checks.
        unsafe { super::EXTFH(op_ptr, fcd_ptr) }
    }

    /// Installs or clears [`super::EXTFH`] as the active `-fcallfh` callback for integration tests.
    ///
    /// # Arguments
    ///
    /// * `enable` - `true` to route file verbs through `EXTFH`, `false` to clear `callfh`.
    pub fn set_callfh_to_extfh(enable: bool) {
        let cb: Option<super::CallfhCallbackFn> = if enable { Some(super::EXTFH) } else { None };
        super::coblang_rt_register_callfh(cb);
    }

    /// Safe wrapper around [`super::CBL_OPEN_VFILE`].
    ///
    /// # Arguments
    ///
    /// * `hid` - Optional output `u16` heap handle.
    /// * `status` - Optional 2-byte status buffer.
    #[must_use]
    #[expect(
        unsafe_code,
        reason = "Forwards stack or null pointers to `CBL_OPEN_VFILE`."
    )]
    pub fn vfile_open(hid: Option<&mut u16>, status: Option<&mut [u8; 2]>) -> i32 {
        let hp = hid.map_or(ptr::null_mut(), ptr::from_mut::<u16>);
        let sp = status_mut_ptr(status);
        // SAFETY: Valid stack pointers or null guard pointers.
        unsafe { super::CBL_OPEN_VFILE(hp, sp) }
    }

    /// Safe wrapper around [`super::CBL_WRITE_VFILE`] and [`super::CBL_GC_WRITE_VFILE64`].
    ///
    /// # Arguments
    ///
    /// * `is_64` - `true` for `CBL_GC_WRITE_VFILE64`, `false` for `CBL_WRITE_VFILE`.
    /// * `hid` - 1-based heap ID.
    /// * `off` - Byte offset.
    /// * `buf` - Optional source payload (`None` passes `(null, null_len)`).
    /// * `null_len` - Length passed when `buf` is `None`.
    #[must_use]
    #[expect(
        unsafe_code,
        reason = "Forwards slice or null pointers to VFILE write entrypoints."
    )]
    pub fn vfile_write(is_64: bool, hid: u32, off: u64, buf: Option<&[u8]>, null_len: u32) -> i32 {
        let (bp, bl) = buf.map_or((ptr::null(), null_len), |b| {
            (b.as_ptr(), u32::try_from(b.len()).unwrap_or(0))
        });
        // SAFETY: `bp` spans `bl` readable bytes when non-null.
        unsafe {
            if is_64 {
                super::CBL_GC_WRITE_VFILE64(hid, off, bl, bp)
            } else {
                super::CBL_WRITE_VFILE(hid, u32::try_from(off).unwrap_or(0), bl, bp)
            }
        }
    }

    /// Safe wrapper around [`super::CBL_READ_VFILE`] and [`super::CBL_GC_READ_VFILE64`].
    ///
    /// # Arguments
    ///
    /// * `is_64` - `true` for `CBL_GC_READ_VFILE64`, `false` for `CBL_READ_VFILE`.
    /// * `hid` - 1-based heap ID.
    /// * `off` - Byte offset.
    /// * `buf` - Optional destination buffer (`None` passes `(null, null_len)`).
    /// * `null_len` - Length passed when `buf` is `None`.
    #[must_use]
    #[expect(
        unsafe_code,
        reason = "Forwards slice or null pointers to VFILE read entrypoints."
    )]
    pub fn vfile_read(
        is_64: bool,
        hid: u32,
        off: u64,
        buf: Option<&mut [u8]>,
        null_len: u32,
    ) -> i32 {
        let (bp, bl) = buf.map_or((ptr::null_mut(), null_len), |b| {
            (b.as_mut_ptr(), u32::try_from(b.len()).unwrap_or(0))
        });
        // SAFETY: `bp` spans `bl` writable bytes when non-null.
        unsafe {
            if is_64 {
                super::CBL_GC_READ_VFILE64(hid, off, bl, bp)
            } else {
                super::CBL_READ_VFILE(hid, u32::try_from(off).unwrap_or(0), bl, bp)
            }
        }
    }

    /// Exercises `init_fileio_builtin_symbols`, `zero_arg_noop`, `thunk_arg_word`, and all dynamic `CALL` thunks.
    #[expect(
        unsafe_code,
        reason = "Exercises `CobolThunkFn` VFILE/EXTFH/COMMIT/ROLLBACK adapters on stack-backed slices."
    )]
    pub fn exercise_builtin_thunks() {
        #[cfg(not(target_family = "wasm"))]
        super::init_fileio_builtin_symbols();
        #[cfg(target_family = "wasm")]
        super::register_fileio_builtin_symbols();
        let _ignored = super::zero_arg_noop();
        let mut hid: u16 = 0;
        let mut vst = [0_u8; 2];
        let open_w = [
            (&raw mut hid).expose_provenance() as u64,
            vst.as_mut_ptr().expose_provenance() as u64,
        ];
        // SAFETY: All `*_w` arrays reference valid live stack buffers with matching `param_count`.
        unsafe {
            let _ignored = super::thunk_cbl_oc_commit(0, ptr::null());
            let _ignored = super::thunk_cbl_oc_rollback(0, ptr::null());
            let _ignored = super::thunk_extfh(0, ptr::null());
            let _ignored = super::thunk_cbl_open_vfile(2, open_w.as_ptr());
        }
        let payload = *b"THUNK64!";
        let write_w = [
            u64::from(hid),
            8,
            8,
            payload.as_ptr().expose_provenance() as u64,
        ];
        let mut rbuf = [0_u8; 8];
        let read_w = [
            u64::from(hid),
            8,
            8,
            rbuf.as_mut_ptr().expose_provenance() as u64,
        ];
        let close_w = [u64::from(hid)];
        // SAFETY: `write_w`, `read_w`, and `close_w` reference valid live stack buffers.
        unsafe {
            let _ignored = super::thunk_cbl_write_vfile(4, write_w.as_ptr());
            let _ignored = super::thunk_cbl_gc_write_vfile64(4, write_w.as_ptr());
            let _ignored = super::thunk_cbl_read_vfile(4, read_w.as_ptr());
            let _ignored = super::thunk_cbl_gc_read_vfile64(4, read_w.as_ptr());
            let _ignored = super::thunk_cbl_close_vfile(1, close_w.as_ptr());
            let _ignored = super::thunk_cbl_close_vfile(0, close_w.as_ptr());
        }
    }

    /// Sets OS environment variable `key = val` under the serialized File I/O test mutex.
    ///
    /// # Arguments
    ///
    /// * `key` - Environment variable name.
    /// * `val` - Value string.
    #[expect(unsafe_code, reason = "Serialized test-only OS environment setter.")]
    pub fn set_os_env(key: &str, val: &str) {
        // SAFETY: Caller holds the global File I/O test mutex serializing environment access.
        unsafe { std::env::set_var(key, val) };
        super::bump_fileio_env_epoch();
    }

    /// Removes OS environment variable `key` under the serialized File I/O test mutex.
    ///
    /// # Arguments
    ///
    /// * `key` - Environment variable name.
    #[expect(unsafe_code, reason = "Serialized test-only OS environment remover.")]
    pub fn unset_os_env(key: &str) {
        // SAFETY: Caller holds the global File I/O test mutex serializing environment access.
        unsafe { std::env::remove_var(key) };
        super::bump_fileio_env_epoch();
    }

    /// Temporarily sets OS environment variable `key = val` while running `f`, then restores the prior value.
    ///
    /// # Arguments
    ///
    /// * `key` - Environment variable name (`"TMPDIR"`, `"PATH"`, etc.).
    /// * `val` - Temporary value.
    /// * `f` - Callback executed while `key` is overridden.
    #[expect(
        unsafe_code,
        reason = "Serialized test-only OS environment override for `std::env::temp_dir` / `Command`."
    )]
    pub fn with_os_env_override(key: &str, val: &str, f: &mut dyn FnMut()) {
        let prev = std::env::var_os(key);
        // SAFETY: Caller holds the global File I/O test mutex serializing environment access.
        unsafe { std::env::set_var(key, val) };
        super::bump_fileio_env_epoch();
        f();
        match prev {
            Some(old) => {
                // SAFETY: Restores previous variable under the serialized test mutex.
                unsafe { std::env::set_var(key, old) };
            }
            None => {
                // SAFETY: Removes temporary variable under the serialized test mutex.
                unsafe { std::env::remove_var(key) };
            }
        }
        super::bump_fileio_env_epoch();
    }

    /// Pushes a module frame and arms an `EC-I-O` location/statement record for diagnostic tests.
    ///
    /// # Arguments
    ///
    /// * `mod_name` - Module identifier.
    /// * `src_file` - Source filename (`"t.cob"` or `""`).
    /// * `location` - Exception location (`"MAIN;42"`, `"MAIN;0"`, `"MAIN;bad"`, or `""`).
    /// * `statement` - Active statement verb (`"OPEN"`, `""`, etc.).
    #[expect(
        unsafe_code,
        reason = "Pushes test module frame via `coblang_rt_m12_enter_module`."
    )]
    pub fn enter_module_and_arm_io_site(
        mod_name: &str,
        src_file: &str,
        location: &str,
        statement: &str,
    ) {
        // SAFETY: Valid UTF-8 string slice pointers and byte lengths.
        let _ignored = unsafe {
            crate::m12_abi::coblang_rt_m12_enter_module(
                mod_name.as_ptr(),
                mod_name.len(),
                src_file.as_ptr(),
                src_file.len(),
            )
        };
        with_global_runtime(|rt| {
            rt.exceptions_mut().raise_io_verbatim(
                *b"30",
                ExceptionRecord {
                    code: ExceptionCode::EcIoPermanentError,
                    statement: String::from(statement),
                    location: String::from(location),
                    file_name: String::from("F"),
                },
            );
        });
    }

    /// Pops the module frame pushed by [`enter_module_and_arm_io_site`] and clears exception state.
    pub fn leave_module_and_clear_io_site() {
        let _ignored = crate::m12_abi::coblang_rt_m12_leave_module();
        with_global_runtime(|rt| rt.exceptions_mut().clear_last_exception());
    }

    /// Exercises short-FCD, pipe-attachment, and failing-reader synthetic fallback paths.
    #[expect(
        unsafe_code,
        reason = "Exercises short-slice guard of `dispatch_raw_extfh_slice`."
    )]
    fn exercise_pipe_and_reader_fallbacks() {
        #[cfg(unix)]
        with_stdin_bytes(b"", || {});
        let mut short_fcd = [0_u8; 8];
        // SAFETY: `short_fcd` has no embedded non-zero pointers; tests `DecodedFcd::decode` `Err` path.
        let _ignored = unsafe { super::dispatch_raw_extfh_slice([0xFA, 0x00], &mut short_fcd) };
        let _ignored = super::classify_isam_open_error(
            &coblang_common::CoblangError::Io(io::Error::other("x")),
            false,
        );
        #[cfg(not(target_family = "wasm"))]
        {
            let _ignored = super::build_pipe_shell_command("exit 0")
                .stdout(Stdio::null())
                .spawn()
                .map(super::finish_bidi_pipe_open);
            let _ignored = super::build_pipe_shell_command("exit 0")
                .stdin(Stdio::null())
                .spawn()
                .map(|child| {
                    let otmp = super::make_temp_pipe_path("onull");
                    let _ignored = std::fs::write(&otmp, b"x");
                    super::finish_pipe_attachment(super::PipeAttachment::OutputCommand {
                        temp_path: otmp,
                        child,
                        forwarded_bytes: 0,
                    });
                });
        }
        super::finish_pipe_attachment(super::PipeAttachment::InputTemp {
            temp_path: std::path::PathBuf::from("/nonexistent-coblang-concat-tmp"),
            concat_parts: vec![(
                std::path::PathBuf::from("/nonexistent-coblang-concat-part"),
                1,
            )],
        });

        let mut fail_r = FailingPipeReader;
        let mut buf = [0_u8; 8];
        let mut out_len = -1_i64;
        let _ignored = io::Read::read(&mut fail_r, &mut buf);
        let _ignored = super::read_pipe_line_into_fd(&mut fail_r, &mut buf, b' ', 0, &mut out_len);
        io::BufRead::consume(&mut fail_r, 0);
    }

    /// Exercises write-gate mode resolution and directory/contention fallbacks.
    fn exercise_write_gate_fallbacks() {
        for (mode, lmode, sh) in [
            (
                super::OpenMode::Input,
                super::HirFileLockMode::Default,
                Some(super::LockSharingMode::ReadOnly),
            ),
            (
                super::OpenMode::Input,
                super::HirFileLockMode::Default,
                None,
            ),
            (
                super::OpenMode::Io,
                super::HirFileLockMode::Default,
                Some(super::LockSharingMode::ReadOnly),
            ),
            (super::OpenMode::Io, super::HirFileLockMode::Default, None),
            (super::OpenMode::Io, super::HirFileLockMode::Manual, None),
        ] {
            let _ignored = super::resolve_write_gate_mode(mode, lmode, sh);
        }
        #[cfg(not(target_family = "wasm"))]
        let _ignored = super::acquire_write_gate_flock_in(
            Path::new("/nonexistent-coblang-wgate-dir"),
            Path::new("/nonexistent-coblang-wgate-file"),
            false,
        );
        let wg_p = super::make_temp_pipe_path("wgate");
        let _ignored = std::fs::write(&wg_p, b"x");
        let _ignored = super::acquire_os_locks_for_path(
            &wg_p,
            false,
            super::WriteGateMode::Exclusive,
        )
        .map(|held_wg| {
            let _ignored =
                super::acquire_os_locks_for_path(&wg_p, false, super::WriteGateMode::Shared);
            super::release_held_os_locks(held_wg);
        });
        let _ignored = std::fs::remove_file(&wg_p);
    }

    /// Exercises orphan transaction-checkpoint rollback cleanup.
    fn exercise_orphan_tx_rollback_fallback() {
        let orphan_tx = super::make_temp_pipe_path("orphan-tx");
        let orphan_wal = super::make_temp_pipe_path("orphan-wal");
        super::with_fileio_state_mut(|st| {
            st.tx_checkpoints.insert(
                orphan_tx.clone(),
                super::TxCheckpoint {
                    baseline: super::TxBaselineKind::FullSnapshot(b"restored".to_vec()),
                    dirty: true,
                    dirty_file_name: Some(String::from("__ORPHAN_TX_FILE__")),
                    dirty_mode: super::OpenMode::Io,
                },
            );
            st.tx_checkpoints.insert(
                orphan_wal.clone(),
                super::TxCheckpoint {
                    baseline: super::TxBaselineKind::IsamWal {
                        owner_lock: None,
                        mem_wal: None,
                    },
                    dirty: true,
                    dirty_file_name: Some(String::from("__ORPHAN_ISAM_WAL_FILE__")),
                    dirty_mode: super::OpenMode::Io,
                },
            );
        });
        let _ignored = super::rollback_all_active_connectors();
        let _ignored = std::fs::remove_file(&orphan_tx);
        let _ignored = std::fs::remove_file(&orphan_wal);
    }

    /// Exercises internal pipe/reader/fatal-note fallback paths that require synthetic fault injection.
    ///
    /// # Arguments
    ///
    /// * `note_conn_key` - Registered connector key (`"U:0:0"`) on which to stage `pending_diag_note`.
    pub fn exercise_internal_fallbacks(note_conn_key: &str) {
        exercise_pipe_and_reader_fallbacks();
        exercise_write_gate_fallbacks();

        super::with_fileio_state_mut(|st| {
            if note_conn_key.is_empty() {
                let unmapped =
                    super::ConnectorRegistryKey::Named(std::rc::Rc::from("__UNMAPPED__"));
                let _ignored = super::finalize_post_io(
                    st,
                    &unmapped,
                    FileStatusKind::PermanentError30.code(),
                    None,
                    super::PostIoDispatchSpec::plain(ptr::null_mut(), 0),
                );
                return;
            }
            let parsed_key = note_conn_key
                .strip_prefix("U:")
                .and_then(|rest| rest.split_once(':'))
                .and_then(|(u_str, f_str)| {
                    Some(super::ConnectorRegistryKey::UnitOwned {
                        owner_unit: u_str.parse().ok()?,
                        owner_fc: f_str.parse().ok()?,
                    })
                })
                .unwrap_or_else(|| {
                    super::ConnectorRegistryKey::Named(std::rc::Rc::from(note_conn_key))
                });
            let _ignored = st.connectors.get_mut(&parsed_key).map(|conn| {
                let orig_opt = conn.spec.optionality;
                conn.spec.optionality = super::HirFileOptionality::Optional;
                let mut dummy_lc = None;
                let _ignored = super::finalize_open_attempt(
                    conn,
                    FileStatusKind::Success00.code(),
                    super::OpenAttemptCommit::synthetic_test(
                        super::OpenMode::Input,
                        false,
                        super::WriteGateMode::Bypass,
                        std::path::PathBuf::new(),
                        None,
                    ),
                    &mut dummy_lc,
                );
                conn.active_mode = None;
                conn.active_path = None;

                #[cfg(not(target_family = "wasm"))]
                {
                    let flk_p = super::make_temp_pipe_path("flk");
                    let _ignored = std::fs::write(&flk_p, b"x");
                    let _ignored = super::acquire_os_flock(&flk_p, true).map(|held| {
                        let _ignored = super::finalize_open_attempt(
                            conn,
                            FileStatusKind::Success00.code(),
                            super::OpenAttemptCommit::synthetic_test(
                                super::OpenMode::Output,
                                true,
                                super::WriteGateMode::Exclusive,
                                flk_p.clone(),
                                None,
                            ),
                            &mut dummy_lc,
                        );
                        super::release_os_flock(held);
                    });
                    let _ignored = std::fs::remove_file(&flk_p);
                }

                let ptmp = super::make_temp_pipe_path("pfail");
                let _ignored = std::fs::write(&ptmp, b"");
                let _ignored = super::finalize_open_attempt(
                    conn,
                    FileStatusKind::PermanentError30.code(),
                    super::OpenAttemptCommit::synthetic_test(
                        super::OpenMode::Input,
                        false,
                        super::WriteGateMode::Bypass,
                        ptmp.clone(),
                        Some(super::PipeAttachment::InputTemp {
                            temp_path: ptmp,
                            concat_parts: Vec::new(),
                        }),
                    ),
                    &mut dummy_lc,
                );
                conn.spec.optionality = orig_opt;
                conn.pending_diag_note = Some(String::from("libcob: synthetic pre-fatal note"));
            });
            super::record_fatal_error(st, &parsed_key, FileStatusKind::PermanentError30.code());
        });

        exercise_orphan_tx_rollback_fallback();
    }

    /// Acquires an OS advisory `flock` on `path` from an independent file description to test `"61"` contention.
    ///
    /// # Arguments
    ///
    /// * `path` - Existing file path to lock.
    /// * `exclusive` - `true` for `LOCK_EX | LOCK_NB`.
    #[cfg(not(target_family = "wasm"))]
    #[must_use]
    pub fn acquire_flock_for_test(path: &Path, exclusive: bool) -> Option<File> {
        super::acquire_os_flock(path, exclusive).ok()
    }

    /// Releases an OS advisory `flock` acquired by [`acquire_flock_for_test`].
    ///
    /// # Arguments
    ///
    /// * `file` - Held lock [`File`].
    #[cfg(not(target_family = "wasm"))]
    pub fn release_flock_for_test(file: File) {
        super::release_os_flock(file);
    }

    /// Registers an caller-supplied non-lockable `sidecar` descriptor for `path`
    /// on `adapter` so tests can verify `fcntl(F_SETLK)` / `LockFileEx` kernel error propagation.
    ///
    /// # Arguments
    ///
    /// * `adapter` - Target [`super::OsByteRangeLockAdapter`].
    /// * `path` - Logical data path to map to `sidecar`.
    /// * `sidecar` - Non-lockable [`File`] (such as an anonymous pipe endpoint).
    #[cfg(not(target_family = "wasm"))]
    pub fn inject_pipe_sidecar_for_lock_error_test(
        adapter: &super::OsByteRangeLockAdapter,
        path: &Path,
        sidecar: File,
    ) {
        let canon = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        let mut guard = adapter
            .sidecars
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.insert(canon, std::sync::Arc::new(sidecar));
    }

    /// Exposes `replay_closed_isam_wal` for missing/corrupt file error-branch testing.
    ///
    /// # Arguments
    ///
    /// * `path` - Candidate `COBLISAM` data file path.
    #[must_use]
    pub fn replay_closed_isam_wal_for_test(path: &Path) -> bool {
        super::replay_closed_isam_wal(path, None)
    }
}
