//! Audited clean-room C-ABI entrypoints for Milestones M14 (`SEQUENTIAL`, `LINE SEQUENTIAL`, `RELATIVE`)
//! and M15 (`INDEXED` ISAM), including `LINAGE`, `DELETE FILE`, OS `flock` sharing, shell pipes,
//! `SUPPRESS WHEN`, `FILE STATUS`, and post-I/O `DECLARATIVES` dispatch.

#[cfg(target_family = "wasm")]
use std::io;
#[cfg(target_family = "wasm")]
use std::path::Path;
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

/// Safe test-only wrappers for integration testing `fileio_abi` from crates with `unsafe_code = "forbid"`.
#[doc(hidden)]
pub mod test_support;

/// Submodule `state_and_connectors` of `fileio_abi`.
mod state_and_connectors;

/// Submodule `tx_and_wal` of `fileio_abi`.
mod tx_and_wal;

/// Submodule `assign_resolver` of `fileio_abi`.
mod assign_resolver;

/// Submodule `open_close_abi` of `fileio_abi`.
mod open_close_abi;

/// Submodule `seq_rel_ops_abi` of `fileio_abi`.
mod seq_rel_ops_abi;

/// Submodule `indexed_ops_abi` of `fileio_abi`.
mod indexed_ops_abi;

/// Submodule `fh_registers_abi` of `fileio_abi`.
mod fh_registers_abi;

/// Submodule `extfh_bridge` of `fileio_abi`.
mod extfh_bridge;

/// Submodule `sort_file_abi` of `fileio_abi`.
mod sort_file_abi;

/// Submodule `sort_file_abi_part2` of `fileio_abi`.
mod sort_file_abi_part2;

use std::cell::{Cell, RefCell};

use std::collections::{BTreeMap, BTreeSet};

#[cfg(not(target_family = "wasm"))]
use std::fs::File;

#[cfg(not(target_family = "wasm"))]
use std::io::BufReader;

use std::io::Write as _;

#[cfg(windows)]
use std::path::Path;
use std::path::PathBuf;

#[cfg(not(target_family = "wasm"))]
use std::process::{Child, ChildStdout};

use std::rc::Rc;

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering as AtomicOrdering};

use std::sync::{Arc, Mutex, OnceLock, RwLock};

use crate::cob_lifecycle_abi::HostStderrWriter;

use coblang_common::{FileConnectorId, FileLockBatchHint, FileStatusCode};

use coblang_fileio::{
    CloseDisposition, FileLockRegistry, FileOptionality, IoFileFormatOverride,
    LineSequentialFileEngine, LockMode, LockSharingMode, OpenMode, ReadLockPolicy, RecordLayout,
    RelativeFileEngine, RelativeSlotJournal, SequentialFileEngine, StandardDevice,
    VirtualFileRegistry,
};

use coblang_hir::{
    HirFileLockMode, HirFileOptionality, HirFileSharingMode, HirKeySegment, HirRecordFormat,
};

use coblang_isam::{
    DuplicateStatusPolicy, FileOptionality as IsamFileOptionality, InMemoryWalStorage,
    IsamAccessMode, IsamFile, IsamSchema,
};

use coblang_rt_core::fileio_wire::{
    FileConnectorWireExt, FileConnectorWireSpec, POST_IO_CONTINUE, POST_IO_FATAL_ABORT,
    WireAssignKind,
};

pub use self::state_and_connectors::{
    active_path_or_empty, close_all_open_connectors, coblang_rt_register_callfh,
    flush_all_open_connector_buffers, linux_fcntl_setlk_cmd, new_os_byte_range_lock_registry,
};

pub use self::tx_and_wal::{
    CBL_OC_COMMIT, CBL_OC_ROLLBACK, coblang_rt_decl_enter, coblang_rt_decl_leave,
    coblang_rt_file_fatal_abort, coblang_rt_file_last_linage_counter, coblang_rt_file_last_rec_len,
    coblang_rt_file_last_rel_key, coblang_rt_file_open, coblang_rt_file_set_linage,
    coblang_rt_tx_begin_apply_scope, coblang_rt_tx_enroll_file, coblang_rt_tx_enroll_ws,
    set_suppress_fatal_exit_for_tests,
};

pub use self::assign_resolver::{
    coblang_rt_file_close, coblang_rt_file_delete, coblang_rt_file_delete_physical,
    coblang_rt_file_fh_fcd_ptr, coblang_rt_file_read, coblang_rt_file_rewrite,
    coblang_rt_file_start, coblang_rt_file_unlock, coblang_rt_file_write,
};

pub use self::open_close_abi::coblang_rt_file_fh_keydef_ptr;

#[cfg(not(target_family = "wasm"))]
pub use self::seq_rel_ops_abi::build_pipe_shell_command;
pub use self::seq_rel_ops_abi::{
    is_missing_local_command_with_probe, normalize_windows_pipe_command_with_probe,
};

pub use self::indexed_ops_abi::has_file_ancestor;

pub use self::extfh_bridge::{
    CBL_CLOSE_VFILE, CBL_GC_READ_VFILE64, CBL_GC_WRITE_VFILE64, CBL_OPEN_VFILE, CBL_READ_VFILE,
    CBL_WRITE_VFILE, try_dispatch_vfile_from_call_invoke,
};

pub use self::sort_file_abi::{EXTFH, register_fileio_builtin_symbols};

use self::state_and_connectors::{active_callfh_handler, with_fileio_state_mut};

use self::assign_resolver::ensure_connector_registered;

use self::open_close_abi::{dispatch_callfh_read, ensure_connector_fh_reg};

use self::seq_rel_ops_abi::finalize_open_attempt;

use self::indexed_ops_abi::{close_managed_connector, execute_read_on_connector};

use self::fh_registers_abi::{
    execute_write_on_connector, finalize_post_io, is_status_success, store_status_if_present,
};

use self::extfh_bridge::maybe_trace_read;

#[cfg(not(target_family = "wasm"))]
use self::sort_file_abi::init_fileio_builtin_symbols;

use self::sort_file_abi_part2::drain_single_record_into_connector;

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

/// Epoch-stamped per-connector cache of `COB_TRACE_IO`, `COB_SYNC`, and `IO_<name>` rollback flags.
#[derive(Debug, Clone, Copy, Default)]
struct CachedConnectorEnv {
    /// [`FILEIO_ENV_EPOCH`] value when this cache entry was computed (`0` = stale).
    epoch: u64,
    /// Bitmask of cached flags (`bit 0 = trace_io`, `bit 1 = sync_on_write`, `bit 2 = with_rollback`).
    flags_bits: u8,
}

/// Custom `-fcallfh=<handler>` C-ABI callback signature `(opcode_ptr, fcd_ptr) -> rc`.
pub type CallfhCallbackFn = unsafe extern "C" fn(*const u8, *mut u8) -> i32;

/// Process-wide `-fcallfh` callback slot preserving full function-pointer provenance without integer transmutation.
static REGISTERED_CALLFH: RwLock<Option<CallfhCallbackFn>> = RwLock::new(None);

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

/// Environment lookup adapter consulting `coblang-rt-core` `SET ENVIRONMENT` overrides before `std::env`.
struct RuntimeEnvLookup;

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

/// Heap-pinned `FCD3`, `KDB`, and initial filename buffers backing `ADDRESS OF FH--FCD` / `FH--KEYDEF`.
struct ConnectorFhRegState {
    /// 216-byte `FCD3` register block.
    fcd_buf: Box<[u8; coblang_fileio::FCD3_BYTE_LEN]>,
    /// Encoded `KDB` key-definition block (`>= 14` bytes).
    keydef_block: Box<[u8]>,
    /// Initial `ASSIGN` filename bytes referenced by `FCD-FILENAME-ADDRESS`.
    pinned_filename: Box<[u8]>,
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

/// Per-statement `OPEN` parameters passed into `execute_open_on_connector`.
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

/// Environment lookup wrapper masking `COB_FILE_PATH` so multi-directory probing runs once.
struct EnvWithoutCobFilePath;

/// Bundled lock, sharing, and batching hints passed to `open_isam_adapter`.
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

/// RAII guard temporarily setting POSIX `SIGPIPE` (`13`) to `SIG_IGN` (`1`) while writing to
/// a spawned pipe subprocess's `stdin`, restoring the prior disposition on drop.
#[cfg(unix)]
struct ScopedIgnoreSigpipe {
    /// Previous `SIGPIPE` disposition returned by `signal(13, 1)`.
    prev_handler: usize,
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

/// Resolved `INDEXED` key layout `(primary_segments, alternate_keys, primary_col, alt_cols)` for `EXTFH`.
type ExtfhResolvedKeys = (
    Vec<HirKeySegment>,
    Vec<coblang_rt_core::fileio_wire::WireAltKey>,
    bool,
    Vec<bool>,
);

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
