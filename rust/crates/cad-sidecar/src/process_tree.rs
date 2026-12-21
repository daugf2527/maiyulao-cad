//! Cross-platform child process-tree containment & RAII kill-on-drop guard.
//!
//! - **Unix**: places the child in its own process group (`process_group(0)`) and sends
//!   `SIGKILL` to `-pgid` on timeout or drop so grandchildren never survive holding pipes.
//! - **Windows (Win7–Win11)**: attaches the child to a Job Object configured with
//!   `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` and falls back to `CreateToolhelp32Snapshot` recursive
//!   `TerminateProcess` when parent job policy forbids breakaway.

use std::io::{self, Read, Write};
use std::process::{Child, Command, Output, Stdio};
use std::sync::{atomic::AtomicBool, Arc};
use std::time::{Duration, Instant};

/// Bind cancellation to a synchronous request, restoring any outer request on unwind.
pub fn with_cancellation<T>(flag: Option<Arc<AtomicBool>>, run: impl FnOnce() -> T) -> T {
    cad_kernel::request_ctx::with_request(flag, run)
}

/// Shared by spawning, all three pipes, waiting and result decoding.
#[derive(Clone, Copy)]
pub(crate) struct Deadline {
    start: Instant,
    timeout: Duration,
}

impl Deadline {
    pub(crate) fn new(timeout: Duration) -> Self {
        Self {
            start: Instant::now(),
            timeout,
        }
    }

    pub(crate) fn remaining(self) -> io::Result<Duration> {
        if cad_kernel::request_ctx::request_cancelled() {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "sidecar request cancelled",
            ));
        }
        self.timeout
            .checked_sub(self.start.elapsed())
            .filter(|left| !left.is_zero())
            .ok_or_else(|| io::Error::from(io::ErrorKind::TimedOut))
    }
}

pub(crate) fn output_limit(name: &str, limit: usize) -> io::Error {
    io::Error::new(
        io::ErrorKind::FileTooLarge,
        format!("{name} exceeds {limit} bytes"),
    )
}

pub(crate) fn run_bounded(
    cmd: &mut Command,
    input: Option<Vec<u8>>,
    limit: usize,
    deadline: Deadline,
) -> io::Result<Output> {
    deadline.remaining()?;
    cmd.stdin(if input.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    })
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());
    let mut guard = ProcessTreeGuard::spawn(cmd, deadline)?;
    let child = guard.inner_mut()?;
    // Do not reap the group leader while a descendant might still hold a pipe.
    // On Unix this also keeps the process-group ID from being recycled.
    let (stdout, stderr, write_result) = exchange(child, input, limit, deadline)?;
    let status = loop {
        let remaining = deadline.remaining()?;
        #[cfg(target_os = "linux")]
        {
            // Observe exit without releasing the leader PID. This also contains
            // descendants that closed all the pipes before their parent exited.
            use rustix::process::{waitid, Pid, WaitId, WaitIdOptions as Opt};
            let pid = Pid::from_raw(child.id() as i32).ok_or(io::ErrorKind::InvalidInput)?;
            if waitid(WaitId::Pid(pid), Opt::EXITED | Opt::NOHANG | Opt::NOWAIT)?.is_none() {
                std::thread::sleep(remaining.min(Duration::from_millis(2)));
                continue;
            }
            kill_process_group(child.id());
        }
        if let Some(status) = child.try_wait()? {
            guard.disarm_on_exit();
            break status;
        }
        std::thread::sleep(remaining.min(Duration::from_millis(2)));
    };
    deadline.remaining()?;
    if status.success() {
        write_result?;
    }
    Ok(Output {
        status,
        stdout,
        stderr,
    })
}

type Exchange = (Vec<u8>, Vec<u8>, io::Result<()>);

/// Nonblocking stdio transport for line and length-framed RPC peers. The
/// caller owns the descriptors for this interval. Flush ends a framed write.
#[cfg(unix)]
pub struct InterruptiblePipe<T: std::os::fd::AsFd, F> {
    fd: T,
    flags: rustix::fs::OFlags,
    stopped: F,
    write_timeout: Option<Duration>,
    started: Option<Instant>,
}

#[cfg(unix)]
impl<T: std::os::fd::AsFd, F: Fn() -> bool> InterruptiblePipe<T, F> {
    pub fn new(fd: T, stopped: F, write_timeout: Option<Duration>) -> io::Result<Self> {
        use rustix::fs::{fcntl_getfl, fcntl_setfl, OFlags};
        let flags = fcntl_getfl(&fd)?;
        fcntl_setfl(&fd, flags | OFlags::NONBLOCK)?;
        Ok(Self {
            fd,
            flags,
            stopped,
            write_timeout,
            started: None,
        })
    }

    fn transfer(
        &self,
        events: rustix::event::PollFlags,
        mut op: impl FnMut(&T) -> rustix::io::Result<usize>,
    ) -> io::Result<usize> {
        use rustix::event::{poll, PollFd, Timespec};
        let mut fds = [PollFd::new(&self.fd, events)];
        let timeout = Timespec {
            tv_sec: 0,
            tv_nsec: 25_000_000,
        };
        loop {
            if (self.stopped)() {
                // Read::read_exact/Write::write_all retry Interrupted forever.
                return Err(io::ErrorKind::ConnectionAborted.into());
            }
            if let (Some(start), Some(limit)) = (self.started, self.write_timeout) {
                if start.elapsed() >= limit {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "frame write timed out",
                    ));
                }
            }
            match op(&self.fd) {
                Err(rustix::io::Errno::INTR) => continue,
                Err(rustix::io::Errno::AGAIN) => (),
                other => return other.map_err(Into::into),
            }
            match poll(&mut fds, Some(&timeout)) {
                Ok(_) | Err(rustix::io::Errno::INTR) => (),
                Err(e) => return Err(e.into()),
            }
        }
    }
}

#[cfg(unix)]
impl<T: std::os::fd::AsFd, F: Fn() -> bool> Read for InterruptiblePipe<T, F> {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        self.transfer(rustix::event::PollFlags::IN, |fd| {
            rustix::io::read(fd, &mut *bytes)
        })
    }
}

#[cfg(unix)]
impl<T: std::os::fd::AsFd, F: Fn() -> bool> Write for InterruptiblePipe<T, F> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.started.get_or_insert_with(Instant::now);
        self.transfer(rustix::event::PollFlags::OUT, |fd| {
            rustix::io::write(fd, bytes)
        })
    }
    fn flush(&mut self) -> io::Result<()> {
        self.started = None;
        Ok(())
    }
}

#[cfg(unix)]
impl<T: std::os::fd::AsFd, F> Drop for InterruptiblePipe<T, F> {
    fn drop(&mut self) {
        let _ = rustix::fs::fcntl_setfl(&self.fd, self.flags);
    }
}

#[cfg(unix)]
fn exchange(
    child: &mut Child,
    input: Option<Vec<u8>>,
    limit: usize,
    deadline: Deadline,
) -> io::Result<Exchange> {
    use rustix::event::{poll, PollFd, PollFlags, Timespec};
    use rustix::fs::{fcntl_getfl, fcntl_setfl, OFlags};
    use std::os::fd::AsFd;

    fn nonblocking(fd: &impl AsFd) -> io::Result<()> {
        fcntl_setfl(fd, fcntl_getfl(fd)? | OFlags::NONBLOCK)?;
        Ok(())
    }

    fn read_chunk(
        pipe: &mut Option<impl Read>,
        data: &mut Vec<u8>,
        name: &str,
        limit: usize,
    ) -> io::Result<()> {
        let Some(reader) = pipe.as_mut() else {
            return Ok(());
        };
        let mut buf = [0_u8; 16 * 1024];
        match reader.read(&mut buf) {
            Ok(0) => *pipe = None,
            Ok(n) if n > limit - data.len() => return Err(output_limit(name, limit)),
            Ok(n) => data.extend_from_slice(&buf[..n]),
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock
                ) => {}
            Err(e) => return Err(e),
        }
        Ok(())
    }

    let mut stdin = child.stdin.take();
    let mut stdout = child.stdout.take();
    let mut stderr = child.stderr.take();
    if let Some(fd) = &stdin {
        nonblocking(fd)?;
    }
    if let Some(fd) = &stdout {
        nonblocking(fd)?;
    }
    if let Some(fd) = &stderr {
        nonblocking(fd)?;
    }
    let input = input.unwrap_or_default();
    let mut pending = input.as_slice();
    let (mut out, mut err, mut written) = (Vec::new(), Vec::new(), Ok(()));
    while stdin.is_some() || stdout.is_some() || stderr.is_some() {
        let timeout = Timespec::try_from(deadline.remaining()?.min(Duration::from_millis(25)))
            .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
        let mut fds = Vec::with_capacity(3);
        if let Some(fd) = &stdin {
            fds.push(PollFd::new(fd, PollFlags::OUT));
        }
        if let Some(fd) = &stdout {
            fds.push(PollFd::new(fd, PollFlags::IN));
        }
        if let Some(fd) = &stderr {
            fds.push(PollFd::new(fd, PollFlags::IN));
        }
        match poll(&mut fds, Some(&timeout)) {
            Err(rustix::io::Errno::INTR) | Ok(0) => continue,
            Err(e) => return Err(e.into()),
            Ok(_) => {}
        }
        // One nonblocking chunk per stream keeps a noisy producer from starving
        // the other two streams or bypassing the deadline.
        read_chunk(&mut stdout, &mut out, "stdout", limit)?;
        read_chunk(&mut stderr, &mut err, "stderr", limit)?;
        if let Some(writer) = &mut stdin {
            match writer.write(pending) {
                Ok(0) if !pending.is_empty() => written = Err(io::ErrorKind::WriteZero.into()),
                Ok(n) => pending = &pending[n..],
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock
                    ) => {}
                Err(e) => written = Err(e),
            }
            if pending.is_empty() || written.is_err() {
                stdin = None;
            }
        }
    }
    Ok((out, err, written))
}

#[cfg(not(unix))]
fn exchange(
    child: &mut Child,
    input: Option<Vec<u8>>,
    limit: usize,
    deadline: Deadline,
) -> io::Result<Exchange> {
    use std::sync::mpsc;
    use std::thread;

    enum Done {
        Out(Vec<u8>),
        Err(Vec<u8>),
        Written(io::Result<()>),
    }
    fn read(pipe: impl Read, name: &str, limit: usize) -> io::Result<Vec<u8>> {
        let mut bytes = Vec::new();
        pipe.take(limit as u64 + 1).read_to_end(&mut bytes)?;
        if bytes.len() > limit {
            return Err(output_limit(name, limit));
        }
        Ok(bytes)
    }

    let (tx, rx) = mpsc::channel();
    let mut pipes = Vec::with_capacity(3);
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| io::Error::other("missing child stdout"))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| io::Error::other("missing child stderr"))?;
    let send = tx.clone();
    pipes.push(thread::Builder::new().spawn(move || {
        let _ = send.send(read(stdout, "stdout", limit).map(Done::Out));
    })?);
    let send = tx.clone();
    pipes.push(thread::Builder::new().spawn(move || {
        let _ = send.send(read(stderr, "stderr", limit).map(Done::Err));
    })?);
    if let (Some(mut stdin), Some(bytes)) = (child.stdin.take(), input) {
        let send = tx.clone();
        pipes.push(thread::Builder::new().spawn(move || {
            let result = stdin.write_all(&bytes);
            drop(stdin);
            let _ = send.send(Ok(Done::Written(result)));
        })?);
    }
    drop(tx);
    let (mut out, mut err, mut written) = (Vec::new(), Vec::new(), Ok(()));
    for _ in 0..pipes.len() {
        let received = loop {
            let left = match deadline.remaining() {
                Ok(d) => d,
                Err(e) => break Err(e),
            };
            match rx.recv_timeout(left.min(Duration::from_millis(25))) {
                Ok(r) => break r,
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    break Err(io::Error::other("child pipe worker stopped"))
                }
            }
        };
        match received {
            Ok(Done::Out(bytes)) => out = bytes,
            Ok(Done::Err(bytes)) => err = bytes,
            Ok(Done::Written(result)) => written = result,
            Err(e) => {
                #[cfg(windows)]
                for thread in &pipes {
                    win::cancel_io(thread);
                }
                return Err(e);
            }
        }
    }
    Ok((out, err, written))
}

pub(crate) struct ProcessTreeGuard {
    child: Option<Child>,
    deadline: Deadline,
    #[cfg(windows)]
    job: Option<win::JobHandle>,
}

impl ProcessTreeGuard {
    pub(crate) fn spawn(cmd: &mut Command, deadline: Deadline) -> io::Result<Self> {
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            cmd.process_group(0);
            // Retry briefly on ETXTBSY (ExecutableFileBusy): under parallel multi-threaded
            // execution (e.g. concurrent tests or rapid script staging), a sibling thread's
            // fork() can momentarily inherit a writable fd to a freshly staged script.
            let mut attempts = 0u32;
            let child = loop {
                match cmd.spawn() {
                    Ok(c) => break c,
                    Err(e)
                        if (e.kind() == io::ErrorKind::ExecutableFileBusy
                            || e.raw_os_error() == Some(26))
                            && attempts < 10 =>
                    {
                        attempts += 1;
                        let left = deadline.remaining()?;
                        std::thread::sleep(left.min(Duration::from_millis(10)));
                    }
                    Err(e) => return Err(e),
                }
            };
            Ok(Self {
                child: Some(child),
                deadline,
            })
        }
        #[cfg(windows)]
        {
            win::spawn_in_job(cmd, deadline)
        }
        #[cfg(not(any(unix, windows)))]
        {
            let child = cmd.spawn()?;
            Ok(Self {
                child: Some(child),
                deadline,
            })
        }
    }

    pub(crate) fn inner_mut(&mut self) -> io::Result<&mut Child> {
        self.child.as_mut().ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "child guard already consumed")
        })
    }

    pub(crate) fn disarm_on_exit(&mut self) {
        self.child = None;
        #[cfg(windows)]
        {
            self.job = None;
        }
    }

    fn terminate_tree(child: &mut Child, #[cfg(windows)] job: Option<win::JobHandle>) {
        #[cfg(unix)]
        kill_process_group(child.id());

        #[cfg(windows)]
        {
            let pid = child.id();
            if let Some(j) = job {
                j.terminate_and_close();
            } else {
                win::kill_descendants_snapshot(pid);
            }
        }

        let _ = child.kill();
    }
}

impl Drop for ProcessTreeGuard {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            Self::terminate_tree(
                &mut child,
                #[cfg(windows)]
                self.job.take(),
            );
            // SIGKILL may still be pending in the kernel. Bound the caller's
            // cleanup time and retain ownership for reaping on that rare path.
            for _ in 0..25 {
                if matches!(child.try_wait(), Ok(Some(_))) {
                    return;
                }
                let Ok(left) = self.deadline.remaining() else {
                    break;
                };
                std::thread::sleep(left.min(Duration::from_millis(1)));
            }
            if std::thread::Builder::new()
                .name("cad-child-reap".into())
                .spawn(move || {
                    // Best-effort background reap after timeout kill; ignore exit status.
                    drop(child.wait());
                })
                .is_err()
            {
                // Under tight RLIMIT_AS/RLIMIT_NPROC where thread creation is denied,
                // avoid silently panicking; OS init will reap the already-killed child.
            }
        }
    }
}

#[cfg(unix)]
fn kill_process_group(pid: u32) {
    use rustix::process::{Pid, Signal};
    if let Some(group) = i32::try_from(pid).ok().and_then(Pid::from_raw) {
        let _ = rustix::process::kill_process_group(group, Signal::KILL);
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn run(script: &str, input: usize, ms: u64) -> io::Result<Output> {
        run_bounded(
            Command::new("sh").args(["-c", script]),
            Some(vec![b'x'; input]),
            4096,
            Deadline::new(Duration::from_millis(ms)),
        )
    }

    #[test]
    fn bounded_exchange_distinguishes_limits_status_and_deadline() {
        let result = run("cat; printf err >&2; exit 7", 4096, 2000).unwrap();
        assert_eq!(result.status.code(), Some(7));
        assert_eq!(result.stdout, vec![b'x'; 4096]);
        assert_eq!(result.stderr, b"err");
        for script in ["cat", "cat >&2"] {
            assert_eq!(
                run(script, 4097, 2000).unwrap_err().kind(),
                io::ErrorKind::FileTooLarge
            );
        }
        for script in [
            "exec sleep 5",
            "sleep 5 </dev/null >/dev/null & printf '[]\\n'",
            "sleep 5 </dev/null 2>/dev/null & exit 0",
            "exec 0<&- 1>&- 2>&-; exec sleep 5",
        ] {
            let start = Instant::now();
            assert_eq!(
                run(script, 1024 * 1024, 100).unwrap_err().kind(),
                io::ErrorKind::TimedOut
            );
            assert!(start.elapsed() < Duration::from_secs(2), "{script}");
        }
    }

    #[test]
    fn cancellation_interrupts_stalled_exchange() {
        let flag = Arc::new(AtomicBool::new(false));
        let signal = flag.clone();
        let cancel = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(60));
            signal.store(true, std::sync::atomic::Ordering::Release);
        });
        let start = Instant::now();
        let err = with_cancellation(Some(flag), || run("exec sleep 5", 0, 4000)).unwrap_err();
        cancel.join().unwrap();
        assert_eq!(err.kind(), io::ErrorKind::Interrupted);
        assert!(start.elapsed() < Duration::from_secs(2));
        assert!(run("exit 0", 0, 2000).unwrap().status.success());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn repeated_timeouts_release_descriptors_threads_and_children() {
        const TEST: &str =
            "process_tree::tests::repeated_timeouts_release_descriptors_threads_and_children";
        if std::env::var_os("CAD_SIDECAR_ISOLATED_TEST").is_none() {
            // Other tests may own descriptors or threads, so measure in an isolated harness.
            let status = Command::new(std::env::current_exe().unwrap())
                .args(["--exact", TEST, "--nocapture"])
                .env("CAD_SIDECAR_ISOLATED_TEST", "1")
                .status()
                .unwrap();
            assert!(status.success());
            return;
        }
        let counts = || {
            let tasks = std::fs::read_dir("/proc/self/task")
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .collect::<Vec<_>>();
            let children: usize = tasks
                .iter()
                .filter_map(|task| std::fs::read_to_string(task.join("children")).ok())
                .map(|list| list.split_whitespace().count())
                .sum();
            (
                std::fs::read_dir("/proc/self/fd").unwrap().count(),
                tasks.len(),
                children,
            )
        };
        let before = counts();
        for _ in 0..100 {
            assert_eq!(
                run("exec sleep 5", 128 * 1024, 10).unwrap_err().kind(),
                io::ErrorKind::TimedOut
            );
        }
        let start = Instant::now();
        while counts() != before && start.elapsed() < Duration::from_secs(2) {
            std::thread::sleep(Duration::from_millis(10));
        }
        eprintln!(
            "100 timeouts (fds, threads, children): {before:?} -> {:?}",
            counts()
        );
        assert_eq!(counts(), before);
    }
}

#[cfg(windows)]
mod win {
    use super::ProcessTreeGuard;
    use std::ffi::c_void;
    use std::io;
    use std::mem::{size_of, zeroed};
    use std::os::windows::io::AsRawHandle;
    use std::process::Command;

    type Handle = *mut c_void;
    type Bool = i32;
    type Dword = u32;

    const JOB_OBJECT_EXTENDED_LIMIT_INFORMATION: u32 = 9;
    const JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE: u32 = 0x0000_2000;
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

    const PROCESS_QUERY_LIMITED_INFORMATION: Dword = 0x1000;

    #[repr(C)]
    #[derive(Copy, Clone, Default)]
    struct FileTime {
        dw_low_date_time: Dword,
        dw_high_date_time: Dword,
    }

    impl FileTime {
        fn as_u64(self) -> u64 {
            ((self.dw_high_date_time as u64) << 32) | (self.dw_low_date_time as u64)
        }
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
        fn CancelSynchronousIo(h_thread: Handle) -> Bool;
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
        fn GetProcessTimes(
            h_process: Handle,
            lp_creation_time: *mut FileTime,
            lp_exit_time: *mut FileTime,
            lp_kernel_time: *mut FileTime,
            lp_user_time: *mut FileTime,
        ) -> Bool;
        fn TerminateProcess(h_process: Handle, u_exit_code: u32) -> Bool;
    }

    fn process_creation_time(pid: u32) -> Option<u64> {
        // SAFETY: Querying process creation time with limited-info access and closing handle.
        unsafe {
            let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if h.is_null() {
                return None;
            }
            let mut creation = FileTime::default();
            let mut exit = FileTime::default();
            let mut kernel = FileTime::default();
            let mut user = FileTime::default();
            let ok = GetProcessTimes(h, &mut creation, &mut exit, &mut kernel, &mut user);
            let _ = CloseHandle(h);
            if ok != 0 {
                Some(creation.as_u64())
            } else {
                None
            }
        }
    }

    pub(crate) struct JobHandle(Handle);

    pub(crate) fn cancel_io(worker: &std::thread::JoinHandle<()>) {
        // SAFETY: the worker owns this thread handle until return.
        unsafe {
            let _ = CancelSynchronousIo(worker.as_raw_handle());
        }
    }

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

    pub(crate) fn spawn_in_job(
        cmd: &mut Command,
        deadline: super::Deadline,
    ) -> io::Result<ProcessTreeGuard> {
        let job = JobHandle::create_kill_on_close();
        let child = cmd.spawn()?;
        if let Some(j) = job {
            if j.assign(child.as_raw_handle() as Handle) {
                return Ok(ProcessTreeGuard {
                    deadline,
                    child: Some(child),
                    job: Some(j),
                });
            }
            // Win7 does not support nested jobs. Keep the live child for snapshot cleanup.
            drop(j);
        }
        Ok(ProcessTreeGuard {
            deadline,
            child: Some(child),
            job: None,
        })
    }

    /// Fallback for environments where parent Job policy disallows nested jobs:
    /// enumerate all live processes and terminate every verified descendant of `root_pid`.
    /// Verifies Win32 process creation times (`child_created >= parent_created`) so PID reuse
    /// cannot misclassify an older unrelated process as a descendant (#5.27).
    pub(crate) fn kill_descendants_snapshot(root_pid: u32) {
        if root_pid == 0 {
            return;
        }
        let root_created = process_creation_time(root_pid);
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
        let mut queue: Vec<(u32, Option<u64>)> = vec![(root_pid, root_created)];
        let mut head = 0usize;
        while head < queue.len() && to_kill.len() < 256 {
            let (parent, parent_ct) = queue[head];
            head += 1;
            for &(ppid, pid) in &edges {
                if ppid == parent && pid != root_pid && !to_kill.contains(&pid) {
                    let child_ct = process_creation_time(pid);
                    // Reject recycled PPIDs: a true child cannot be created before its parent.
                    if let (Some(pct), Some(cct)) = (parent_ct, child_ct) {
                        if cct < pct {
                            continue;
                        }
                    }
                    to_kill.push(pid);
                    queue.push((pid, child_ct));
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
