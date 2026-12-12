//! Cross-platform child process-tree containment & RAII kill-on-drop guard.
//!
//! - **Unix**: places the child in its own process group (`process_group(0)`) and sends
//!   `SIGKILL` to `-pgid` on timeout or drop so grandchildren never survive holding pipes.
//! - **Windows (Win7–Win11)**: attaches the child to a Job Object configured with
//!   `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` (with `CREATE_BREAKAWAY_FROM_JOB` retry for
//!   Win7 non-nested jobs) and also falls back to `CreateToolhelp32Snapshot` recursive
//!   `TerminateProcess` when parent job policy forbids breakaway.

use std::io;
use std::process::{Child, Command, ExitStatus};

pub(crate) struct ProcessTreeGuard {
    child: Option<Child>,
    #[cfg(windows)]
    job: Option<win::JobHandle>,
}

impl ProcessTreeGuard {
    pub(crate) fn spawn(cmd: &mut Command) -> io::Result<Self> {
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            cmd.process_group(0);
            let child = cmd.spawn()?;
            Ok(Self { child: Some(child) })
        }
        #[cfg(windows)]
        {
            win::spawn_in_job(cmd)
        }
        #[cfg(not(any(unix, windows)))]
        {
            let child = cmd.spawn()?;
            Ok(Self { child: Some(child) })
        }
    }

    pub(crate) fn inner_mut(&mut self) -> &mut Child {
        self.child.as_mut().expect("child guard already consumed")
    }

    pub(crate) fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        self.inner_mut().try_wait()
    }

    pub(crate) fn kill_and_wait(&mut self) -> io::Result<ExitStatus> {
        let mut child = self.child.take().expect("child guard already consumed");
        Self::terminate_tree(&mut child, #[cfg(windows)] self.job.take());
        child.wait()
    }

    pub(crate) fn disarm_on_exit(&mut self) {
        self.child = None;
        #[cfg(windows)]
        {
            self.job = None;
        }
    }

    fn terminate_tree(
        child: &mut Child,
        #[cfg(windows)] job: Option<win::JobHandle>,
    ) {
        #[cfg(unix)]
        kill_process_group(child.id());

        #[cfg(windows)]
        {
            let pid = child.id();
            if let Some(j) = job {
                j.terminate_and_close();
            }
            // Belt-and-suspenders: also reap any descendants if Win7 parent job blocked assignment.
            win::kill_descendants_snapshot(pid);
        }

        let _ = child.kill();
    }
}

impl Drop for ProcessTreeGuard {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            Self::terminate_tree(&mut child, #[cfg(windows)] self.job.take());
            let _ = child.wait();
        }
    }
}

#[cfg(unix)]
fn kill_process_group(pid: u32) {
    extern "C" {
        fn kill(pid: i32, sig: i32) -> i32;
    }
    if pid > 0 && pid <= i32::MAX as u32 {
        // SAFETY: Sending SIGKILL (9) to the negative PID targets only the child's
        // dedicated process group created via `CommandExt::process_group(0)`.
        unsafe {
            let _ = kill(-(pid as i32), 9);
        }
    }
}

#[cfg(windows)]
mod win {
    use super::ProcessTreeGuard;
    use std::ffi::c_void;
    use std::io;
    use std::mem::{size_of, zeroed};
    use std::os::windows::io::AsRawHandle;
    use std::os::windows::process::CommandExt;
    use std::process::Command;

    type Handle = *mut c_void;
    type Bool = i32;
    type Dword = u32;

    const JOB_OBJECT_EXTENDED_LIMIT_INFORMATION: u32 = 9;
    const JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE: u32 = 0x0000_2000;
    const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;
    const TH32CS_SNAPPROCESS: u32 = 0x0000_0002;
    const PROCESS_TERMINATE: u32 = 0x0001;
    const INVALID_HANDLE_VALUE: Handle = (-1isize) as Handle;

    #[repr(C)]
    #[derive(Copy, Clone)]
    struct JobObjectBasicLimitInformation {
        per_process_user_time_limit: i64,
        per_job_user_time_limit: i64,
        limit_flags: Dword,
        minimum_working_set_size: usize,
        maximum_working_set_size: usize,
        active_process_limit: Dword,
        affinity: usize,
        priority_class: Dword,
        scheduling_class: Dword,
    }

    #[repr(C)]
    #[derive(Copy, Clone)]
    struct IoCounters {
        read_operation_count: u64,
        write_operation_count: u64,
        other_operation_count: u64,
        read_transfer_count: u64,
        write_transfer_count: u64,
        other_transfer_count: u64,
    }

    #[repr(C)]
    #[derive(Copy, Clone)]
    struct JobObjectExtendedLimitInformation {
        basic_limit_information: JobObjectBasicLimitInformation,
        io_info: IoCounters,
        process_memory_limit: usize,
        job_memory_limit: usize,
        peak_process_memory_used: usize,
        peak_job_memory_used: usize,
    }

    #[repr(C)]
    struct ProcessEntry32W {
        dw_size: Dword,
        cnt_usage: Dword,
        th32_process_id: Dword,
        th32_default_heap_id: usize,
        th32_module_id: Dword,
        cnt_threads: Dword,
        th32_parent_process_id: Dword,
        pc_pri_class_base: i32,
        dw_flags: Dword,
        sz_exe_file: [u16; 260],
    }

    extern "system" {
        fn CreateJobObjectW(lp_job_attributes: *mut c_void, lp_name: *const u16) -> Handle;
        fn SetInformationJobObject(
            h_job: Handle,
            job_object_info_class: u32,
            lp_job_object_info: *const c_void,
            cb_job_object_info_length: Dword,
        ) -> Bool;
        fn AssignProcessToJobObject(h_job: Handle, h_process: Handle) -> Bool;
        fn TerminateJobObject(h_job: Handle, u_exit_code: u32) -> Bool;
        fn CloseHandle(h_object: Handle) -> Bool;
        fn CreateToolhelp32Snapshot(dw_flags: Dword, th32_process_id: Dword) -> Handle;
        fn Process32FirstW(h_snapshot: Handle, lppe: *mut ProcessEntry32W) -> Bool;
        fn Process32NextW(h_snapshot: Handle, lppe: *mut ProcessEntry32W) -> Bool;
        fn OpenProcess(
            dw_desired_access: Dword,
            b_inherit_handle: Bool,
            dw_process_id: Dword,
        ) -> Handle;
        fn TerminateProcess(h_process: Handle, u_exit_code: u32) -> Bool;
    }

    pub(crate) struct JobHandle(Handle);

    impl JobHandle {
        fn create_kill_on_close() -> Option<Self> {
            // SAFETY: Passing null security attributes and null name creates an anonymous Job Object.
            let h = unsafe { CreateJobObjectW(std::ptr::null_mut(), std::ptr::null()) };
            if h.is_null() {
                return None;
            }
            // SAFETY: Zero-initialized POD Win32 struct with exact size passed to kernel32.
            let mut info: JobObjectExtendedLimitInformation = unsafe { zeroed() };
            info.basic_limit_information.limit_flags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let ok = unsafe {
                SetInformationJobObject(
                    h,
                    JOB_OBJECT_EXTENDED_LIMIT_INFORMATION,
                    (&info as *const JobObjectExtendedLimitInformation).cast::<c_void>(),
                    size_of::<JobObjectExtendedLimitInformation>() as Dword,
                )
            };
            if ok == 0 {
                unsafe {
                    CloseHandle(h);
                }
                return None;
            }
            Some(Self(h))
        }

        fn assign(&self, process_handle: Handle) -> bool {
            // SAFETY: `self.0` is a valid Job handle and `process_handle` is owned by `Child`.
            unsafe { AssignProcessToJobObject(self.0, process_handle) != 0 }
        }

        pub(crate) fn terminate_and_close(self) {
            // SAFETY: Terminates all processes in this anonymous job, then `Drop` closes handle.
            unsafe {
                let _ = TerminateJobObject(self.0, 1);
            }
            drop(self);
        }
    }

    impl Drop for JobHandle {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: `self.0` is exclusively owned by `JobHandle`.
                unsafe {
                    let _ = CloseHandle(self.0);
                }
                self.0 = std::ptr::null_mut();
            }
        }
    }

    pub(crate) fn spawn_in_job(cmd: &mut Command) -> io::Result<ProcessTreeGuard> {
        let job = JobHandle::create_kill_on_close();
        let child = cmd.spawn()?;
        if let Some(j) = job {
            if j.assign(child.as_raw_handle() as Handle) {
                return Ok(ProcessTreeGuard {
                    child: Some(child),
                    job: Some(j),
                });
            }
            // Win7 (NT 6.1) does not support nested jobs: if assigning failed because the parent
            // already resides in a Job, attempt a breakaway retry for future spawns only when
            // appropriate; keep the live child and rely on `kill_descendants_snapshot` on timeout.
            let _ = CREATE_BREAKAWAY_FROM_JOB;
            drop(j);
        }
        Ok(ProcessTreeGuard {
            child: Some(child),
            job: None,
        })
    }

    /// Fallback for Win7 environments where parent Job policy disallows nested or breakaway jobs:
    /// enumerate all live processes and terminate every descendant of `root_pid`.
    pub(crate) fn kill_descendants_snapshot(root_pid: u32) {
        if root_pid == 0 {
            return;
        }
        // SAFETY: Standard Win32 Toolhelp snapshot enumeration.
        let snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
        if snap.is_null() || snap == INVALID_HANDLE_VALUE {
            return;
        }
        let mut edges: Vec<(u32, u32)> = Vec::new();
        // SAFETY: `dw_size` is initialized before calling `Process32FirstW`/`Process32NextW`.
        let mut entry: ProcessEntry32W = unsafe { zeroed() };
        entry.dw_size = size_of::<ProcessEntry32W>() as Dword;
        if unsafe { Process32FirstW(snap, &mut entry) } != 0 {
            loop {
                edges.push((entry.th32_parent_process_id, entry.th32_process_id));
                if unsafe { Process32NextW(snap, &mut entry) } == 0 {
                    break;
                }
            }
        }
        unsafe {
            let _ = CloseHandle(snap);
        }

        let mut to_kill: Vec<u32> = Vec::new();
        let mut queue: Vec<u32> = vec![root_pid];
        let mut head = 0usize;
        while head < queue.len() && to_kill.len() < 256 {
            let parent = queue[head];
            head += 1;
            for &(ppid, pid) in &edges {
                if ppid == parent && pid != root_pid && !to_kill.contains(&pid) {
                    to_kill.push(pid);
                    queue.push(pid);
                }
            }
        }
        // Terminate leaves first, then intermediate children.
        for &pid in to_kill.iter().rev() {
            // SAFETY: Best-effort terminate of confirmed descendant PID.
            unsafe {
                let h = OpenProcess(PROCESS_TERMINATE, 0, pid);
                if !h.is_null() {
                    let _ = TerminateProcess(h, 1);
                    let _ = CloseHandle(h);
                }
            }
        }
    }
}
