//! Working directory management and stale PID cleanup (`web/server/documents/workDir.ts`).

use crate::backend::WebError;
use std::fs;
use std::path::{Path, PathBuf};

const WORK_DIR_PREFIX: &str = "maiyulao-web-";

/// Parse the creator PID from `maiyulao-web-<pid>-<suffix>`.
pub fn parse_work_dir_pid(name: &str) -> Option<u32> {
    let rest = name.strip_prefix(WORK_DIR_PREFIX)?;
    let pid_str = rest.split('-').next()?;
    let pid = pid_str.parse::<u32>().ok()?;
    (pid > 0).then_some(pid)
}

/// Remove stale `maiyulao-web-<pid>-*` directories whose creator process is no longer alive.
pub fn remove_leftovers(parent: &Path) {
    let Ok(entries) = fs::read_dir(parent) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        let Some(pid) = parse_work_dir_pid(&name_str) else {
            continue;
        };
        if pid == std::process::id() || is_pid_running(pid) {
            continue;
        }
        if let Err(_err) = fs::remove_dir_all(entry.path()) {
            // Another user's folder or locked file on a shared machine; ignore safely.
        }
    }
}

/// Create a fresh temporary working directory `maiyulao-web-<pid>-<rand>` under `parent`.
pub fn open_work_dir(parent: &Path) -> Result<PathBuf, WebError> {
    remove_leftovers(parent);
    let prefix = format!("{WORK_DIR_PREFIX}{}-", std::process::id());
    let dir = tempfile::Builder::new()
        .prefix(&prefix)
        .tempdir_in(parent)
        .map_err(|err| WebError::internal(format!("Failed creating temporary work directory: {err}")))?;
    Ok(dir.keep())
}

/// Check whether `pid` currently exists on this machine without unsafe FFI.
pub fn is_pid_running(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    if pid == std::process::id() {
        return true;
    }
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        if Path::new("/proc/self").exists() {
            return Path::new("/proc").join(pid.to_string()).exists();
        }
        true
    }
    #[cfg(all(unix, not(any(target_os = "linux", target_os = "android"))))]
    {
        match std::process::Command::new("kill")
            .args(["-0", &pid.to_string()])
            .output()
        {
            Ok(out) => {
                if out.status.success() {
                    return true;
                }
                let stderr = String::from_utf8_lossy(&out.stderr).to_ascii_lowercase();
                stderr.contains("permitted")
            }
            Err(_) => true,
        }
    }
    #[cfg(windows)]
    {
        match std::process::Command::new("tasklist")
            .args(["/FI", &format!("PID eq {pid}"), "/NH"])
            .output()
        {
            Ok(out) => {
                let stdout = String::from_utf8_lossy(&out.stdout);
                stdout.contains(&pid.to_string())
            }
            Err(_) => true,
        }
    }
    #[cfg(not(any(unix, windows)))]
    {
        drop(pid);
        true
    }
}
