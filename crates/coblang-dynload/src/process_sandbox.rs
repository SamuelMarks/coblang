//! Audited cross-platform subprocess tree isolation (`process_group` + `kill(-pgid)` on Unix, Win32 `JobObject` on Windows).

use std::process::{Child, Command};

/// Configures `cmd` before spawning so the child and its descendants form an isolated killable group.
///
/// # Arguments
///
/// * `cmd` - Mutable `std::process::Command` to configure prior to `.spawn()`.
pub fn configure_isolated_command(cmd: &mut Command) {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        let _ = cmd.process_group(0);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        /// `CREATE_NEW_PROCESS_GROUP` (`0x0000_0200`).
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        let _ = cmd.creation_flags(CREATE_NEW_PROCESS_GROUP);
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
    pub const JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE: u32 = 0x0000_2000;
    /// `JobObjectExtendedLimitInformation` info class (`9`).
    pub const JOB_OBJECT_EXTENDED_LIMIT_INFO_CLASS: i32 = 9;
    /// `PROCESS_SET_QUOTA | PROCESS_TERMINATE` (`0x0100 | 0x0001`).
    pub const PROCESS_JOB_ACCESS: u32 = 0x0101;

    /// Win32 `JOBOBJECT_BASIC_LIMIT_INFORMATION` layout (`x64` / `ARM64`).
    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct JobObjectBasicLimitInfo {
        /// Per-process user-mode time limit.
        pub per_process_user_time_limit: i64,
        /// Per-job user-mode time limit.
        pub per_job_user_time_limit: i64,
        /// Active `JOB_OBJECT_LIMIT_*` flags.
        pub limit_flags: u32,
        /// Minimum working set bytes.
        pub minimum_working_set_size: usize,
        /// Maximum working set bytes.
        pub maximum_working_set_size: usize,
        /// Active process count limit.
        pub active_process_limit: u32,
        /// Processor affinity mask.
        pub affinity: usize,
        /// Priority class.
        pub priority_class: u32,
        /// Scheduling class.
        pub scheduling_class: u32,
    }

    /// Win32 `IO_COUNTERS` layout.
    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct IoCounters {
        /// Read operation count.
        pub read_operation_count: u64,
        /// Write operation count.
        pub write_operation_count: u64,
        /// Other operation count.
        pub other_operation_count: u64,
        /// Read byte count.
        pub read_transfer_count: u64,
        /// Write byte count.
        pub write_transfer_count: u64,
        /// Other byte count.
        pub other_transfer_count: u64,
    }

    /// Win32 `JOBOBJECT_EXTENDED_LIMIT_INFORMATION` layout.
    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct JobObjectExtendedLimitInfo {
        /// Embedded basic limit fields.
        pub basic_limit_information: JobObjectBasicLimitInfo,
        /// I/O accounting counters.
        pub io_info: IoCounters,
        /// Per-process committed memory limit.
        pub process_memory_limit: usize,
        /// Per-job committed memory limit.
        pub job_memory_limit: usize,
        /// Peak per-process memory used.
        pub peak_process_memory_used: usize,
        /// Peak per-job memory used.
        pub peak_job_memory_used: usize,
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
        pub fn CreateJobObjectW(lpJobAttributes: *mut c_void, lpName: *const u16) -> *mut c_void;
        /// Configures limits (`JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`) on `hJob`.
        ///
        /// # Arguments
        ///
        /// * `hJob` - Open Job Object handle.
        /// * `JobObjectInformationClass` - Info class (`9` for extended limits).
        /// * `lpJobObjectInformation` - Pointer to limit descriptor struct.
        /// * `cbJobObjectInformationLength` - Byte size of `lpJobObjectInformation`.
        pub fn SetInformationJobObject(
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
        pub fn OpenProcess(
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
        pub fn AssignProcessToJobObject(hJob: *mut c_void, hProcess: *mut c_void) -> i32;
        /// Terminates all processes currently associated with `hJob`.
        ///
        /// # Arguments
        ///
        /// * `hJob` - Open Job Object handle.
        /// * `uExitCode` - Exit status assigned to terminated processes.
        pub fn TerminateJobObject(hJob: *mut c_void, uExitCode: u32) -> i32;
        /// Closes an open Win32 kernel handle.
        ///
        /// # Arguments
        ///
        /// * `hObject` - Open Win32 handle to close.
        pub fn CloseHandle(hObject: *mut c_void) -> i32;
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
                let _ = win32_job::TerminateJobObject(self.job_handle as *mut core::ffi::c_void, 1);
            }
        }
        let _ = child.kill();
    }
}

/// Sends `SIGKILL` (`9`) to process group `-pid` when `pid > 1` on Unix (no-op on Windows or `pid <= 1`).
///
/// # Arguments
///
/// * `pid` - Process group leader PID.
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
            let _ = kill(-pgid, 9);
        }
    }
    #[cfg(not(unix))]
    let _ = pid;
}

#[cfg(windows)]
/// Creates a `KILL_ON_JOB_CLOSE` Win32 Job Object and assigns `pid` to it, returning the raw handle (`0` on failure).
///
/// # Arguments
///
/// * `pid` - Target Win32 process ID.
fn attach_pid_to_win32_job(pid: u32) -> usize {
    use core::mem::{size_of, zeroed};
    use core::ptr;
    use win32_job::{
        AssignProcessToJobObject, CloseHandle, CreateJobObjectW,
        JOB_OBJECT_EXTENDED_LIMIT_INFO_CLASS, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JobObjectExtendedLimitInfo, OpenProcess, PROCESS_JOB_ACCESS, SetInformationJobObject,
    };

    #[expect(
        unsafe_code,
        reason = "Audited Win32 `CreateJobObjectW` + `SetInformationJobObject` + `AssignProcessToJobObject`."
    )]
    // SAFETY: All kernel handles are checked for null and cleaned up on failure.
    unsafe {
        let job = CreateJobObjectW(ptr::null_mut(), ptr::null());
        if job.is_null() {
            return 0;
        }
        let mut info: JobObjectExtendedLimitInfo = zeroed();
        info.basic_limit_information.limit_flags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        let info_len = u32::try_from(size_of::<JobObjectExtendedLimitInfo>()).unwrap_or(0);
        if SetInformationJobObject(
            job,
            JOB_OBJECT_EXTENDED_LIMIT_INFO_CLASS,
            (&raw const info).cast(),
            info_len,
        ) == 0
        {
            let _ = CloseHandle(job);
            return 0;
        }
        let proc_h = OpenProcess(PROCESS_JOB_ACCESS, 0, pid);
        if proc_h.is_null() {
            let _ = CloseHandle(job);
            return 0;
        }
        let assigned = AssignProcessToJobObject(job, proc_h);
        let _ = CloseHandle(proc_h);
        if assigned == 0 {
            let _ = CloseHandle(job);
            return 0;
        }
        job.expose_provenance()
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
                let _ = win32_job::CloseHandle(self.job_handle as *mut core::ffi::c_void);
            }
        }
    }
}
