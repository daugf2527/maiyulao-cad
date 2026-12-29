#![cfg(feature = "cli")]
//! #892: desktop launchers keep `maiyulao-cad web --open` in a visible terminal / console, so
//! the viewer's lifetime is that window's lifetime. These tests pin both halves of the contract:
//! the bare CLI still fails fast for scripts and CI, and every way a terminal ends the server
//! (`SIGHUP` when its window closes, `SIGINT`, `SIGTERM`) shuts it down gracefully, leaving no
//! process and no temporary work directory behind, while a `nohup` launch keeps running.

use std::io::Read;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const EXIT_DEADLINE: Duration = Duration::from_secs(30);
const POLL_INTERVAL: Duration = Duration::from_millis(25);

fn cli() -> Command {
    Command::new(env!("CARGO_BIN_EXE_maiyulao-cad"))
}

fn drain<R: Read + Send + 'static>(stream: Option<R>) -> JoinHandle<String> {
    std::thread::spawn(move || {
        let mut text = String::new();
        if let Some(mut s) = stream {
            s.read_to_string(&mut text).expect("read child stream");
        }
        text
    })
}

/// Wait for `child` with a hard deadline so a regression that blocks can never hang the suite.
fn wait_or_kill(child: &mut Child, what: &str) -> ExitStatus {
    let start = Instant::now();
    loop {
        if let Some(status) = child.try_wait().expect("try_wait") {
            return status;
        }
        if start.elapsed() > EXIT_DEADLINE {
            child.kill().expect("kill stuck child");
            child.wait().expect("reap stuck child");
            panic!("{what}: process still running after {EXIT_DEADLINE:?}");
        }
        std::thread::sleep(POLL_INTERVAL);
    }
}

fn assert_bare_invocation_exits_2(stdin: Stdio, what: &str) {
    let mut child = cli()
        .stdin(stdin)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn maiyulao-cad");
    let out = drain(child.stdout.take());
    let err = drain(child.stderr.take());
    let status = wait_or_kill(&mut child, what);
    let stdout = out.join().expect("stdout reader");
    let stderr = err.join().expect("stderr reader");
    assert_eq!(status.code(), Some(2), "{what}: stderr:\n{stderr}");
    assert!(stdout.is_empty(), "{what}: usage must not go to stdout: {stdout}");
    assert!(stderr.contains("Usage:"), "{what}: expected usage on stderr:\n{stderr}");
    assert!(
        !stderr.contains("listening at"),
        "{what}: a bare invocation must never start the web server:\n{stderr}"
    );
}

#[test]
fn bare_invocation_with_closed_stdin_prints_usage_and_exits_2() {
    assert_bare_invocation_exits_2(Stdio::null(), "maiyulao-cad </dev/null");
}

#[test]
fn bare_invocation_with_idle_open_pipe_still_exits_2_without_blocking() {
    // A pipe that stays open and never delivers data is the CI hazard from #892: any
    // "no TTY => start the viewer" heuristic would block here until the deadline.
    assert_bare_invocation_exits_2(Stdio::piped(), "maiyulao-cad with an idle stdin pipe");
}

#[cfg(unix)]
mod unix_lifecycle {
    use super::*;
    use std::io::{BufRead, BufReader};
    use std::os::unix::process::CommandExt as _;
    use std::path::{Path, PathBuf};

    fn fixture(rel: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/fixtures")
            .join(rel)
    }

    /// Give the viewer default `SIGHUP` / `SIGINT` dispositions regardless of how the test
    /// harness itself was started (a CI agent may run under an inherited ignore), so these
    /// tests observe the viewer's own handling rather than the harness's environment.
    fn with_default_hangup_disposition(mut cmd: Command) -> Command {
        extern "C" {
            fn signal(sig: std::ffi::c_int, handler: usize) -> usize;
        }
        const SIG_DFL: usize = 0;
        const SIGHUP: std::ffi::c_int = 1;
        const SIGINT: std::ffi::c_int = 2;
        // SAFETY: `signal` is async-signal-safe and the closure touches no other state, as
        // `pre_exec` requires between `fork` and `exec`.
        unsafe {
            cmd.pre_exec(|| {
                signal(SIGHUP, SIG_DFL);
                signal(SIGINT, SIG_DFL);
                Ok(())
            });
        }
        cmd
    }

    struct Viewer {
        child: Child,
        port: u16,
        stderr: JoinHandle<String>,
    }

    fn work_dirs(root: &Path) -> Vec<String> {
        std::fs::read_dir(root)
            .expect("read work root")
            .filter_map(Result::ok)
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|name| name.starts_with("maiyulao-web-"))
            .collect()
    }

    /// Launch the viewer the way a launcher does (`web <file>`), minus the browser, and wait
    /// for its startup line so the work directory provably exists before it is stopped.
    fn start_viewer(mut cmd: Command, work_root: &Path) -> Viewer {
        let drawing = fixture("synthetic_refactor/tiny.dxf");
        assert!(drawing.is_file(), "missing fixture: {}", drawing.display());
        let mut child = cmd
            .arg("web")
            .arg(&drawing)
            .args(["--json", "--no-open", "--host", "127.0.0.1", "--port", "0"])
            .env("MAIYULAO_WEB_WORK_DIR", work_root)
            .env_remove("MAIYULAO_WEB_PORT")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn maiyulao-cad web");
        let stderr = drain(child.stderr.take());
        let mut line = String::new();
        BufReader::new(child.stdout.take().expect("stdout"))
            .read_line(&mut line)
            .expect("read startup line");
        let banner: serde_json::Value = serde_json::from_str(line.trim())
            .unwrap_or_else(|e| panic!("startup line is not JSON ({e}): {line:?}"));
        assert_eq!(banner["ok"], true, "{banner}");
        let port = banner["port"].as_u64().and_then(|p| u16::try_from(p).ok()).expect("port");
        assert_ne!(port, 0, "{banner}");
        assert_eq!(work_dirs(work_root).len(), 1, "preloaded drawing creates one work dir");
        Viewer { child, port, stderr }
    }

    fn send_signal(child: &Child, signal: &str) {
        let status = Command::new("kill")
            .args([format!("-{signal}"), child.id().to_string()])
            .status()
            .expect("run kill");
        assert!(status.success(), "kill -{signal} failed");
    }

    fn assert_graceful_stop(mut viewer: Viewer, signal: &str, work_root: &Path) {
        send_signal(&viewer.child, signal);
        let status = wait_or_kill(&mut viewer.child, signal);
        let stderr = viewer.stderr.join().expect("stderr reader");
        // `code() == Some(0)` proves the signal was handled; a default disposition would
        // report termination by signal (`code() == None`) and skip the cleanup below.
        assert_eq!(status.code(), Some(0), "SIG{signal}: {status}; stderr:\n{stderr}");
        assert!(
            work_dirs(work_root).is_empty(),
            "SIG{signal}: temporary work dir left behind: {:?}",
            work_dirs(work_root)
        );
        assert!(
            std::net::TcpStream::connect(("127.0.0.1", viewer.port)).is_err(),
            "SIG{signal}: port {} still accepting connections",
            viewer.port
        );
    }

    #[test]
    fn closing_the_launcher_terminal_sighup_stops_the_viewer_and_cleans_up() {
        let root = tempfile::tempdir().expect("tempdir");
        let viewer = start_viewer(with_default_hangup_disposition(cli()), root.path());
        assert_graceful_stop(viewer, "HUP", root.path());
    }

    #[test]
    fn sigint_and_sigterm_stop_the_viewer_and_clean_up() {
        for signal in ["INT", "TERM"] {
            let root = tempfile::tempdir().expect("tempdir");
            let viewer = start_viewer(with_default_hangup_disposition(cli()), root.path());
            assert_graceful_stop(viewer, signal, root.path());
        }
    }

    #[test]
    fn nohup_launch_keeps_serving_after_sighup_until_sigterm() {
        if Command::new("nohup").arg("true").status().map(|s| !s.success()).unwrap_or(true) {
            eprintln!("skipping: `nohup` is not available on this host");
            return;
        }
        let root = tempfile::tempdir().expect("tempdir");
        // `nohup` sets SIGHUP to ignored and then execs the viewer: an explicit, inherited ignore.
        let mut cmd = with_default_hangup_disposition(Command::new("nohup"));
        cmd.arg(env!("CARGO_BIN_EXE_maiyulao-cad"));
        let mut viewer = start_viewer(cmd, root.path());
        send_signal(&viewer.child, "HUP");
        std::thread::sleep(Duration::from_millis(500));
        assert!(
            viewer.child.try_wait().expect("try_wait").is_none(),
            "an inherited SIGHUP ignore (nohup) must keep the viewer running"
        );
        std::net::TcpStream::connect(("127.0.0.1", viewer.port))
            .expect("viewer keeps serving after SIGHUP under nohup");
        assert_eq!(work_dirs(root.path()).len(), 1);
        assert_graceful_stop(viewer, "TERM", root.path());
    }
}
