//! Audited cross-platform subprocess tree isolation (`process_group` + `kill(-pgid)` on Unix, Win32 `JobObject` on Windows).

use std::io::ErrorKind;
use std::process::{Child, Command};
use std::time::Duration;

/// Maximum retry attempts when `execve` transiently reports `ErrorKind::ExecutableFileBusy` (`ETXTBSY`).
pub const ETXTBSY_MAX_RETRIES: u32 = 50;

/// Backoff sleep duration in milliseconds between `ErrorKind::ExecutableFileBusy` (`ETXTBSY`) spawn retries.
pub const ETXTBSY_BACKOFF_MS: u64 = 2;

/// Invokes `spawn_fn`, retrying boundedly on [`ErrorKind::ExecutableFileBusy`] (`ETXTBSY`, errno 26).
///
/// On Linux, when one thread closes a newly written executable file at the exact instant a sibling thread
/// invokes `fork()` or `clone(CLONE_VFORK)`, the child momentarily inherits a duplicated `O_CLOEXEC`
/// file descriptor until its own `execve()` (or `_exit()` on failed `execve()`) releases `files_struct`.
/// Retrying after a brief backoff allows `inode->i_writecount` to drop back to zero deterministically.
///
/// # Arguments
///
/// * `max_retries` - Maximum retry attempts after the initial call (`0` disables retries).
/// * `backoff` - Sleep duration between retries.
/// * `spawn_fn` - Dynamic callback performing the underlying `Command::spawn` operation.
///
/// # Errors
///
/// Propagates the [`std::io::Error`] immediately if its kind is not [`ErrorKind::ExecutableFileBusy`],
/// or once `max_retries` retry attempts have been exhausted.
pub fn retry_spawn_on_executable_busy(
    max_retries: u32,
    backoff: Duration,
    spawn_fn: &mut dyn FnMut() -> std::io::Result<Child>,
) -> std::io::Result<Child> {
    let mut attempts_remaining = max_retries;
    loop {
        match spawn_fn() {
            Ok(child) => break Ok(child),
            Err(err) => {
                if err.kind() != ErrorKind::ExecutableFileBusy || attempts_remaining == 0 {
                    break Err(err);
                }
                attempts_remaining -= 1;
                std::thread::sleep(backoff);
            }
        }
    }
}

/// Spawns `cmd` while boundedly retrying transient Linux [`ErrorKind::ExecutableFileBusy`] (`ETXTBSY`) races.
///
/// # Arguments
///
/// * `cmd` - Configured `std::process::Command` ready to spawn.
///
/// # Errors
///
/// Returns [`std::io::Error`] if spawning fails with a non-busy error or after [`ETXTBSY_MAX_RETRIES`] retries.
pub fn spawn_command_retrying_busy(cmd: &mut Command) -> std::io::Result<Child> {
    retry_spawn_on_executable_busy(
        ETXTBSY_MAX_RETRIES,
        Duration::from_millis(ETXTBSY_BACKOFF_MS),
        &mut || cmd.spawn(),
    )
}

/// Configures `cmd` before spawning so the child and its descendants form an isolated killable group.
///
/// # Arguments
///
/// * `cmd` - Mutable `std::process::Command` to configure prior to `.spawn()`.
#[cfg_attr(
    target_family = "wasm",
    expect(
        clippy::missing_const_for_fn,
        reason = "OS process-group syscalls on Unix and Windows prevent `const fn`."
    )
)]
pub fn configure_isolated_command(cmd: &mut Command) {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        let _ignored = cmd.process_group(0);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        /// `CREATE_NEW_PROCESS_GROUP` (`0x0000_0200`).
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        let _ignored = cmd.creation_flags(CREATE_NEW_PROCESS_GROUP);
    }
    #[cfg(target_family = "wasm")]
    {
        _ = cmd;
    }
}

#[cfg(unix)]
#[expect(
    unsafe_code,
    reason = "Audited POSIX `kill(pid, sig)` C-ABI declaration for process-group termination."
)]
unsafe extern "C" {
    /// Sends signal `sig` to process or process group `pid`.
    ///
    /// # Arguments
    ///
    /// * `pid` - Target PID (`> 0`) or negated process-group ID (`< -1`).
    /// * `sig` - Signal number (`9` for `SIGKILL`).
    fn kill(pid: i32, sig: i32) -> i32;
}

#[cfg(windows)]
/// Audited Win32 `kernel32` declarations for `JobObject` process-tree containment.
mod win32_job {
    use core::ffi::c_void;

    /// `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` (`0x0000_2000`).
    pub(super) const JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE: u32 = 0x0000_2000;
    /// `JobObjectExtendedLimitInformation` info class (`9`).
    pub(super) const JOB_OBJECT_EXTENDED_LIMIT_INFO_CLASS: i32 = 9;
    /// `PROCESS_SET_QUOTA | PROCESS_TERMINATE` (`0x0100 | 0x0001`).
    pub(super) const PROCESS_JOB_ACCESS: u32 = 0x0101;

    /// Win32 `JOBOBJECT_BASIC_LIMIT_INFORMATION` layout (`x64` / `ARM64`).
    #[repr(C)]
    #[derive(Clone, Copy)]
    pub(super) struct JobObjectBasicLimitInfo {
        /// Per-process user-mode time limit.
        pub(super) per_process_user_time_limit: i64,
        /// Per-job user-mode time limit.
        pub(super) per_job_user_time_limit: i64,
        /// Active `JOB_OBJECT_LIMIT_*` flags.
        pub(super) limit_flags: u32,
        /// Minimum working set bytes.
        pub(super) minimum_working_set_size: usize,
        /// Maximum working set bytes.
        pub(super) maximum_working_set_size: usize,
        /// Active process count limit.
        pub(super) active_process_limit: u32,
        /// Processor affinity mask.
        pub(super) affinity: usize,
        /// Priority class.
        pub(super) priority_class: u32,
        /// Scheduling class.
        pub(super) scheduling_class: u32,
    }

    /// Win32 `IO_COUNTERS` layout.
    #[repr(C)]
    #[derive(Clone, Copy)]
    pub(super) struct IoCounters {
        /// Read operation counter.
        pub(super) read_ops: u64,
        /// Write operation counter.
        pub(super) write_ops: u64,
        /// Other operation counter.
        pub(super) other_ops: u64,
        /// Read byte total.
        pub(super) read_bytes: u64,
        /// Write byte total.
        pub(super) write_bytes: u64,
        /// Other byte total.
        pub(super) other_bytes: u64,
    }

    /// Win32 `JOBOBJECT_EXTENDED_LIMIT_INFORMATION` layout.
    #[repr(C)]
    #[derive(Clone, Copy)]
    pub(super) struct JobObjectExtendedLimitInfo {
        /// Embedded basic limit fields.
        pub(super) basic_limit_information: JobObjectBasicLimitInfo,
        /// I/O accounting counters.
        pub(super) io_info: IoCounters,
        /// Per-process committed memory limit.
        pub(super) process_memory_limit: usize,
        /// Per-job committed memory limit.
        pub(super) job_memory_limit: usize,
        /// Peak per-process memory used.
        pub(super) peak_process_memory_used: usize,
        /// Peak per-job memory used.
        pub(super) peak_job_memory_used: usize,
    }

    #[expect(
        unsafe_code,
        reason = "Audited `kernel32` declarations for Win32 `JobObject` lifecycle management."
    )]
    #[link(name = "kernel32")]
    unsafe extern "system" {
        /// Creates or opens an unnamed Win32 Job Object.
        ///
        /// # Arguments
        ///
        /// * `lpJobAttributes` - Optional `SECURITY_ATTRIBUTES` (`null`).
        /// * `lpName` - Optional UTF-16 job object name (`null` for anonymous).
        pub(super) fn CreateJobObjectW(
            lpJobAttributes: *mut c_void,
            lpName: *const u16,
        ) -> *mut c_void;
        /// Configures limits (`JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`) on `hJob`.
        ///
        /// # Arguments
        ///
        /// * `hJob` - Open Job Object handle.
        /// * `JobObjectInformationClass` - Info class (`9` for extended limits).
        /// * `lpJobObjectInformation` - Pointer to limit descriptor struct.
        /// * `cbJobObjectInformationLength` - Byte size of `lpJobObjectInformation`.
        pub(super) fn SetInformationJobObject(
            hJob: *mut c_void,
            JobObjectInformationClass: i32,
            lpJobObjectInformation: *const c_void,
            cbJobObjectInformationLength: u32,
        ) -> i32;
        /// Opens a Win32 process handle by `dwProcessId`.
        ///
        /// # Arguments
        ///
        /// * `dwDesiredAccess` - Desired `PROCESS_*` access bitmask.
        /// * `bInheritHandle` - Non-zero to make handle inheritable.
        /// * `dwProcessId` - Target process ID.
        pub(super) fn OpenProcess(
            dwDesiredAccess: u32,
            bInheritHandle: i32,
            dwProcessId: u32,
        ) -> *mut c_void;
        /// Assigns `hProcess` to `hJob`.
        ///
        /// # Arguments
        ///
        /// * `hJob` - Open Job Object handle.
        /// * `hProcess` - Open process handle with `PROCESS_SET_QUOTA | PROCESS_TERMINATE`.
        pub(super) fn AssignProcessToJobObject(hJob: *mut c_void, hProcess: *mut c_void) -> i32;
        /// Terminates all processes currently associated with `hJob`.
        ///
        /// # Arguments
        ///
        /// * `hJob` - Open Job Object handle.
        /// * `uExitCode` - Exit status assigned to terminated processes.
        pub(super) fn TerminateJobObject(hJob: *mut c_void, uExitCode: u32) -> i32;
        /// Closes an open Win32 kernel handle.
        ///
        /// # Arguments
        ///
        /// * `hObject` - Open Win32 handle to close.
        pub(super) fn CloseHandle(hObject: *mut c_void) -> i32;
    }
}

/// RAII process-tree containment guard ensuring timed-out or dropped child trees leave zero orphan processes.
#[derive(Debug)]
pub struct ProcessTreeGuard {
    /// Child PID recorded at attachment time.
    child_pid: u32,
    #[cfg(windows)]
    /// Owned Win32 Job Object handle (`0` if unavailable).
    job_handle: usize,
}

impl ProcessTreeGuard {
    /// Attaches a freshly spawned `child` to a `KILL_ON_JOB_CLOSE` Win32 Job Object (or records its Unix PGID).
    ///
    /// # Arguments
    ///
    /// * `child` - Spawned child process configured via [`configure_isolated_command`].
    #[must_use]
    pub fn attach(child: &Child) -> Self {
        let child_pid = child.id();
        #[cfg(not(windows))]
        {
            Self { child_pid }
        }
        #[cfg(windows)]
        {
            let job_handle = attach_pid_to_win32_job(child_pid);
            Self {
                child_pid,
                job_handle,
            }
        }
    }

    /// Returns the attached child process ID.
    #[must_use]
    pub const fn child_pid(&self) -> u32 {
        self.child_pid
    }

    /// Force-terminates the entire process tree rooted at `child` (`SIGKILL` to `-pgid` on Unix, `TerminateJobObject` on Windows).
    ///
    /// # Arguments
    ///
    /// * `child` - Mutable child process handle to terminate.
    pub fn kill_tree(&self, child: &mut Child) {
        send_group_sigkill_for_pid(self.child_pid);
        #[cfg(windows)]
        if self.job_handle != 0 {
            #[expect(
                unsafe_code,
                reason = "Audited `TerminateJobObject` on valid owned Win32 Job handle."
            )]
            // SAFETY: `self.job_handle` is a live `CreateJobObjectW` handle owned by `self`.
            unsafe {
                let _ignored =
                    win32_job::TerminateJobObject(self.job_handle as *mut core::ffi::c_void, 1);
            }
        }
        let _ignored = child.kill();
    }
}

/// Sends `SIGKILL` (`9`) to process group `-pid` when `pid > 1` on Unix (no-op on Windows or `pid <= 1`).
///
/// # Arguments
///
/// * `pid` - Process group leader PID.
#[cfg_attr(
    not(unix),
    expect(
        clippy::missing_const_for_fn,
        reason = "POSIX `kill(-pgid, SIGKILL)` on Unix prevents `const fn`."
    )
)]
pub fn send_group_sigkill_for_pid(pid: u32) {
    #[cfg(unix)]
    if pid > 1
        && let Ok(pgid) = i32::try_from(pid)
    {
        #[expect(
            unsafe_code,
            reason = "Audited `kill(-pgid, SIGKILL)` targeting isolated child process group."
        )]
        // SAFETY: `pgid > 1` targets only the isolated child process group created with `process_group(0)`.
        unsafe {
            let _ignored = kill(-pgid, 9);
        }
    }
    #[cfg(not(unix))]
    {
        _ = pid;
    }
}

#[cfg(windows)]
/// Internal Win32 Job Object syscall provider enabling deterministic branch testing.
trait Win32JobBackend {
    /// Creates an unnamed Win32 Job Object (`0` on failure).
    fn create_job(&self) -> usize;
    /// Enables `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` on `job` (`true` on success).
    ///
    /// # Arguments
    ///
    /// * `job` - Non-zero Job Object handle.
    fn enable_kill_on_close(&self, job: usize) -> bool;
    /// Opens `pid` with `PROCESS_SET_QUOTA | PROCESS_TERMINATE` (`0` on failure).
    ///
    /// # Arguments
    ///
    /// * `pid` - Target Win32 process ID.
    fn open_process(&self, pid: u32) -> usize;
    /// Assigns `proc_h` to `job` (`true` on success).
    ///
    /// # Arguments
    ///
    /// * `job` - Non-zero Job Object handle.
    /// * `proc_h` - Non-zero process handle.
    fn assign_process(&self, job: usize, proc_h: usize) -> bool;
    /// Closes raw Win32 handle `handle`.
    ///
    /// # Arguments
    ///
    /// * `handle` - Non-zero Win32 handle to close.
    fn close_handle(&self, handle: usize);
}

#[cfg(windows)]
/// Production [`Win32JobBackend`] backed by `kernel32` Job Object APIs.
struct Kernel32JobBackend;

#[cfg(windows)]
impl Win32JobBackend for Kernel32JobBackend {
    /// Calls `CreateJobObjectW(null, null)`.
    fn create_job(&self) -> usize {
        #[expect(unsafe_code, reason = "Audited `CreateJobObjectW` call.")]
        // SAFETY: Null attributes and null name create a new anonymous Job Object.
        unsafe {
            win32_job::CreateJobObjectW(core::ptr::null_mut(), core::ptr::null())
                .expose_provenance()
        }
    }

    /// Calls `SetInformationJobObject` with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`.
    ///
    /// # Arguments
    ///
    /// * `job` - Non-zero Job Object handle.
    fn enable_kill_on_close(&self, job: usize) -> bool {
        use core::mem::{size_of, zeroed};
        #[expect(unsafe_code, reason = "Audited `SetInformationJobObject` call.")]
        // SAFETY: `info` is zero-initialized on the stack and passed with its exact byte length.
        unsafe {
            let mut info: win32_job::JobObjectExtendedLimitInfo = zeroed();
            info.basic_limit_information.limit_flags =
                win32_job::JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let info_len =
                u32::try_from(size_of::<win32_job::JobObjectExtendedLimitInfo>()).unwrap_or(0);
            win32_job::SetInformationJobObject(
                core::ptr::with_exposed_provenance_mut(job),
                win32_job::JOB_OBJECT_EXTENDED_LIMIT_INFO_CLASS,
                (&raw const info).cast(),
                info_len,
            ) != 0
        }
    }

    /// Calls `OpenProcess(PROCESS_JOB_ACCESS, 0, pid)`.
    ///
    /// # Arguments
    ///
    /// * `pid` - Target Win32 process ID.
    fn open_process(&self, pid: u32) -> usize {
        #[expect(unsafe_code, reason = "Audited `OpenProcess` call.")]
        // SAFETY: Queries process handle by integer PID; returns null (`0`) if inaccessible.
        unsafe {
            win32_job::OpenProcess(win32_job::PROCESS_JOB_ACCESS, 0, pid).expose_provenance()
        }
    }

    /// Calls `AssignProcessToJobObject(job, proc_h)`.
    ///
    /// # Arguments
    ///
    /// * `job` - Non-zero Job Object handle.
    /// * `proc_h` - Non-zero process handle.
    fn assign_process(&self, job: usize, proc_h: usize) -> bool {
        #[expect(unsafe_code, reason = "Audited `AssignProcessToJobObject` call.")]
        // SAFETY: `job` and `proc_h` are valid open kernel handles.
        unsafe {
            win32_job::AssignProcessToJobObject(
                core::ptr::with_exposed_provenance_mut(job),
                core::ptr::with_exposed_provenance_mut(proc_h),
            ) != 0
        }
    }

    /// Calls `CloseHandle(handle)`.
    ///
    /// # Arguments
    ///
    /// * `handle` - Non-zero Win32 handle to close.
    fn close_handle(&self, handle: usize) {
        #[expect(unsafe_code, reason = "Audited `CloseHandle` release.")]
        // SAFETY: `handle` is an owned Win32 handle.
        unsafe {
            let _ignored = win32_job::CloseHandle(core::ptr::with_exposed_provenance_mut(handle));
        }
    }
}

#[cfg(windows)]
/// Core implementation of [`attach_pid_to_win32_job`] parameterized over [`Win32JobBackend`].
///
/// # Arguments
///
/// * `pid` - Target Win32 process ID.
/// * `backend` - Win32 Job Object syscall provider.
fn attach_pid_to_win32_job_with_backend(pid: u32, backend: &dyn Win32JobBackend) -> usize {
    let job = backend.create_job();
    if job == 0 {
        return 0;
    }
    if !backend.enable_kill_on_close(job) {
        backend.close_handle(job);
        return 0;
    }
    let proc_h = backend.open_process(pid);
    if proc_h == 0 {
        backend.close_handle(job);
        return 0;
    }
    let assigned = backend.assign_process(job, proc_h);
    backend.close_handle(proc_h);
    if !assigned {
        backend.close_handle(job);
        return 0;
    }
    job
}

#[cfg(windows)]
/// Creates a `KILL_ON_JOB_CLOSE` Win32 Job Object and assigns `pid` to it, returning the raw handle (`0` on failure).
///
/// # Arguments
///
/// * `pid` - Target Win32 process ID.
fn attach_pid_to_win32_job(pid: u32) -> usize {
    attach_pid_to_win32_job_with_backend(pid, &Kernel32JobBackend)
}

#[cfg(not(windows))]
impl Drop for ProcessTreeGuard {
    /// Reaps any surviving background descendants in the isolated Unix process group `-child_pid`.
    fn drop(&mut self) {
        send_group_sigkill_for_pid(self.child_pid);
    }
}

#[cfg(windows)]
impl Drop for ProcessTreeGuard {
    /// Closes the owned Win32 Job Object handle (`KILL_ON_JOB_CLOSE` reaps any surviving child processes).
    fn drop(&mut self) {
        if self.job_handle != 0 {
            #[expect(
                unsafe_code,
                reason = "Audited RAII `CloseHandle` on owned Win32 Job Object."
            )]
            // SAFETY: `self.job_handle` was created by `CreateJobObjectW` and is closed once in `Drop`.
            unsafe {
                let _ignored = win32_job::CloseHandle(self.job_handle as *mut core::ffi::c_void);
            }
        }
    }
}

#[cfg(all(test, windows))]
/// Unit tests covering [`ProcessTreeGuard`] and every [`Win32JobBackend`] failure branch on Windows.
mod win32_job_tests {
    use super::*;

    /// Configurable mock [`Win32JobBackend`] exercising every failure and success branch.
    struct MockJobBackend {
        /// Handle returned by `create_job`.
        job: usize,
        /// Return value of `enable_kill_on_close`.
        kill_ok: bool,
        /// Handle returned by `open_process`.
        proc_h: usize,
        /// Return value of `assign_process`.
        assign_ok: bool,
    }

    impl Win32JobBackend for MockJobBackend {
        /// Returns configured `job`.
        fn create_job(&self) -> usize {
            self.job
        }

        /// Returns configured `kill_ok`.
        ///
        /// # Arguments
        ///
        /// * `_job` - Ignored Job Object handle.
        fn enable_kill_on_close(&self, _job: usize) -> bool {
            self.kill_ok
        }

        /// Returns configured `proc_h`.
        ///
        /// # Arguments
        ///
        /// * `_pid` - Ignored process ID.
        fn open_process(&self, _pid: u32) -> usize {
            self.proc_h
        }

        /// Returns configured `assign_ok`.
        ///
        /// # Arguments
        ///
        /// * `_job` - Ignored Job Object handle.
        /// * `_proc_h` - Ignored process handle.
        fn assign_process(&self, _job: usize, _proc_h: usize) -> bool {
            self.assign_ok
        }

        /// No-op handle close stub.
        ///
        /// # Arguments
        ///
        /// * `_handle` - Ignored handle.
        fn close_handle(&self, _handle: usize) {}
    }

    /// Exercises all mock branches and live `ProcessTreeGuard` (`job_handle == 0` and `!= 0`).
    ///
    /// # Panics
    ///
    /// Panics if any assertion in this test fails.
    #[test]
    fn win32_job_backend_and_guard_branches() {
        for failing in [
            MockJobBackend {
                job: 0,
                kill_ok: true,
                proc_h: 2,
                assign_ok: true,
            },
            MockJobBackend {
                job: 1,
                kill_ok: false,
                proc_h: 2,
                assign_ok: true,
            },
            MockJobBackend {
                job: 1,
                kill_ok: true,
                proc_h: 0,
                assign_ok: true,
            },
            MockJobBackend {
                job: 1,
                kill_ok: true,
                proc_h: 2,
                assign_ok: false,
            },
        ] {
            assert_eq!(attach_pid_to_win32_job_with_backend(42, &failing), 0);
        }
        assert_eq!(
            attach_pid_to_win32_job_with_backend(
                42,
                &MockJobBackend {
                    job: 99,
                    kill_ok: true,
                    proc_h: 2,
                    assign_ok: true,
                },
            ),
            99
        );
        // Also cover `Kernel32JobBackend::close_handle` via invalid PID `0` (`OpenProcess` returns `0` -> closes real job handle).
        assert_eq!(attach_pid_to_win32_job(0), 0);

        for prog in ["/missing_win32_cmd_xyz", "cmd"] {
            let mut cmd = Command::new(prog);
            cmd.args(["/C", "ping -n 5 127.0.0.1 >NUL"]);
            configure_isolated_command(&mut cmd);
            if let Ok(mut child) = cmd.spawn() {
                let zero_guard = ProcessTreeGuard {
                    child_pid: child.id(),
                    job_handle: 0,
                };
                let live_guard = ProcessTreeGuard::attach(&child);
                assert_eq!(live_guard.child_pid(), child.id());
                zero_guard.kill_tree(&mut child);
                live_guard.kill_tree(&mut child);
                let _ignored = child.wait();
            }
        }
    }
}
