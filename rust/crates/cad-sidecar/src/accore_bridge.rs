//! Safe headless host bridge for Windows `.arx / .dbx / .dll / .vlx / .fas / .lsp` plugins.
//!
//! Copies the input `.dwg` into an isolated temporary sandbox directory (never mutating the
//! original drawing), validates plugin paths and escapes them safely into an AutoCAD headless
//! `.scr` script (`SECURELOAD`, `(arxload ...)`, `NETLOAD`, `(load ...)`, `PROXYGRAPHICS 1`,
//! `QSAVE`, `QUIT`), produces deterministic argv for `accoreconsole.exe` or `ZWCAD.exe`, and
//! executes with strict timeout process-kill protection and JSON dump parsing.

use std::fmt;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

/// Supported headless CAD host engines.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum HostKind {
    /// Autodesk AutoCAD Core Console (`accoreconsole.exe /i <dwg> /s <scr> /l <locale>`).
    AutoCadCoreConsole,
    /// ZWCAD headless batch mode (`ZWCAD.exe /b <scr> <dwg>`).
    ZwcadBatch,
}

/// Validated CAD plugin binary/script kind.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PluginKind {
    ObjectArx,
    ObjectDbx,
    DotNetDll,
    CompiledLispVlx,
    CompiledLispFas,
    AutoLispSource,
}

/// Configuration for building and running a headless CAD plugin invocation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AccoreBridgeConfig {
    pub host_kind: HostKind,
    pub host_binary: PathBuf,
    pub locale: String,
    pub timeout_secs: u64,
    /// Emit `SECURELOAD 0` only when explicitly authorized; defaults to `false` (`SECURELOAD 1`).
    pub disable_secureload: bool,
    /// Emit `PROXYGRAPHICS 1` before `QSAVE` so downstream pure-Rust parsing can read proxy wireframes.
    pub proxy_graphics: bool,
    /// Emit `QSAVE` on the isolated sandbox copy before `QUIT`.
    pub save_sandbox_copy: bool,
    /// Expected JSON dump filename inside `sandbox_dir`.
    pub output_json_name: String,
}

impl Default for AccoreBridgeConfig {
    fn default() -> Self {
        Self {
            host_kind: HostKind::AutoCadCoreConsole,
            host_binary: PathBuf::from("accoreconsole.exe"),
            locale: "en-US".to_string(),
            timeout_secs: 60,
            disable_secureload: false,
            proxy_graphics: true,
            save_sandbox_copy: true,
            output_json_name: "accore_dump.json".to_string(),
        }
    }
}

impl AccoreBridgeConfig {
    /// Convenience constructor for ZWCAD batch mode (`ZWCAD.exe /b`).
    pub fn zwcad(binary: impl Into<PathBuf>) -> Self {
        Self {
            host_kind: HostKind::ZwcadBatch,
            host_binary: binary.into(),
            ..Self::default()
        }
    }
}

/// Deterministic invocation plan materialized in an isolated sandbox directory.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AccoreInvocation {
    pub host_kind: HostKind,
    pub program: PathBuf,
    pub args: Vec<String>,
    pub source_dwg: PathBuf,
    pub sandbox_dwg: PathBuf,
    pub script_path: PathBuf,
    pub script_contents: String,
    pub expected_output_json: PathBuf,
}

/// Execution outcome returned by [`execute_accore_invocation`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AccoreExecutionResult {
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    pub stdout: String,
    pub stderr: String,
    pub sandbox_dwg: PathBuf,
    pub dump_json: Option<serde_json::Value>,
}

/// Errors produced while validating, staging, or running headless host bridge invocations.
#[derive(Debug)]
pub enum AccoreBridgeError {
    Io(std::io::Error),
    InvalidDwg(String),
    InvalidPlugin { path: PathBuf, reason: String },
    UnsafeInput(String),
    Timeout(Duration),
    JsonParse(String),
}

impl fmt::Display for AccoreBridgeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(e) => write!(f, "accore bridge I/O error: {e}"),
            Self::InvalidDwg(msg) => write!(f, "invalid source DWG: {msg}"),
            Self::InvalidPlugin { path, reason } => {
                write!(f, "invalid plugin '{}': {reason}", path.display())
            }
            Self::UnsafeInput(msg) => write!(f, "unsafe script/path input rejected: {msg}"),
            Self::Timeout(d) => write!(f, "headless CAD host timed out after {:?}", d),
            Self::JsonParse(msg) => write!(f, "failed to parse host dump JSON: {msg}"),
        }
    }
}

impl std::error::Error for AccoreBridgeError {}

impl From<std::io::Error> for AccoreBridgeError {
    fn from(value: std::io::Error) -> Self {
        Self::Io(value)
    }
}

/// Validate that a plugin path has an allowed extension and contains no script-injection characters.
pub fn validate_plugin_path(path: &Path) -> Result<PluginKind, AccoreBridgeError> {
    let raw = path.to_str().ok_or_else(|| AccoreBridgeError::InvalidPlugin {
        path: path.to_path_buf(),
        reason: "plugin path must be valid UTF-8".to_string(),
    })?;
    if raw.trim().is_empty() {
        return Err(AccoreBridgeError::InvalidPlugin {
            path: path.to_path_buf(),
            reason: "empty plugin path".to_string(),
        });
    }
    validate_safe_scr_string(raw, "plugin path")?;

    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .ok_or_else(|| AccoreBridgeError::InvalidPlugin {
            path: path.to_path_buf(),
            reason: "missing plugin file extension".to_string(),
        })?;

    match ext.as_str() {
        "arx" => Ok(PluginKind::ObjectArx),
        "dbx" => Ok(PluginKind::ObjectDbx),
        "dll" => Ok(PluginKind::DotNetDll),
        "vlx" => Ok(PluginKind::CompiledLispVlx),
        "fas" => Ok(PluginKind::CompiledLispFas),
        "lsp" => Ok(PluginKind::AutoLispSource),
        other => Err(AccoreBridgeError::InvalidPlugin {
            path: path.to_path_buf(),
            reason: format!(
                "unsupported plugin extension '.{other}' (allowed: .arx, .dbx, .dll, .vlx, .fas, .lsp)"
            ),
        }),
    }
}

fn validate_safe_scr_string(s: &str, label: &str) -> Result<(), AccoreBridgeError> {
    for ch in s.chars() {
        if matches!(ch, '\0' | '\r' | '\n' | '"' | ';' | '`') {
            return Err(AccoreBridgeError::UnsafeInput(format!(
                "{label} contains forbidden character {:?}",
                ch
            )));
        }
    }
    Ok(())
}

fn escape_for_lisp_string(path: &Path) -> Result<String, AccoreBridgeError> {
    let raw = path
        .to_str()
        .ok_or_else(|| AccoreBridgeError::UnsafeInput("non-UTF-8 path".to_string()))?;
    validate_safe_scr_string(raw, "path")?;
    // Forward slashes are accepted natively by AutoLISP/AutoCAD on Windows and eliminate backslash escaping issues.
    Ok(raw.replace('\\', "/"))
}

/// Stage an isolated sandbox copy of `dwg_path`, generate a safe headless `.scr` script, and return
/// a deterministic [`AccoreInvocation`]. Never mutates the original `dwg_path`.
pub fn build_accore_invocation(
    config: &AccoreBridgeConfig,
    dwg_path: &Path,
    plugins: &[PathBuf],
    commands: &[String],
    sandbox_dir: &Path,
) -> Result<AccoreInvocation, AccoreBridgeError> {
    if !dwg_path.is_file() {
        return Err(AccoreBridgeError::InvalidDwg(format!(
            "file does not exist: {}",
            dwg_path.display()
        )));
    }
    if let Ok(meta) = std::fs::symlink_metadata(sandbox_dir) {
        if meta.file_type().is_symlink() {
            return Err(AccoreBridgeError::UnsafeInput(format!(
                "sandbox_dir '{}' must not be a symlink",
                sandbox_dir.display()
            )));
        }
    }
    {
        let mut builder = std::fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(sandbox_dir)?;
    }

    let stem = dwg_path
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("drawing");
    let ext = dwg_path
        .extension()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("dwg");

    let trimmed_out_name = config.output_json_name.trim();
    if trimmed_out_name.is_empty()
        || trimmed_out_name == "."
        || config.output_json_name.contains('/')
        || config.output_json_name.contains('\\')
        || config.output_json_name.contains("..")
        || config.output_json_name.contains('\0')
    {
        return Err(AccoreBridgeError::UnsafeInput(format!(
            "unsafe output_json_name '{}': must be a plain filename without '/', '\\', '..', or NUL",
            config.output_json_name
        )));
    }

    let sandbox_dwg = sandbox_dir.join(format!("{stem}_sandbox.{ext}"));
    let canon_src = dwg_path.canonicalize().unwrap_or_else(|_| dwg_path.to_path_buf());
    let canon_sandbox_dir = sandbox_dir
        .canonicalize()
        .unwrap_or_else(|_| sandbox_dir.to_path_buf());
    let canon_dst = canon_sandbox_dir.join(format!("{stem}_sandbox.{ext}"));
    if sandbox_dwg == canon_src || canon_src == canon_dst {
        return Err(AccoreBridgeError::InvalidDwg(
            "sandbox copy path must not overwrite original DWG".to_string(),
        ));
    }

    // Remove any pre-existing file or symlink at sandbox_dwg so copy never writes through a symlink.
    if std::fs::symlink_metadata(&sandbox_dwg).is_ok() {
        std::fs::remove_file(&sandbox_dwg)?;
    }

    // Copy original drawing into isolated sandbox — original file is strictly read-only.
    std::fs::copy(dwg_path, &sandbox_dwg)?;

    let expected_output_json = sandbox_dir.join(&config.output_json_name);
    let escaped_out_json = escape_for_lisp_string(&expected_output_json)?;

    // Build deterministic AutoCAD / ZWCAD headless script (.scr).
    let mut lines: Vec<String> = Vec::new();
    lines.push("CMDECHO 0".to_string());
    lines.push("FILEDIA 0".to_string());
    lines.push(if config.disable_secureload {
        "SECURELOAD 0".to_string()
    } else {
        "SECURELOAD 1".to_string()
    });

    for plugin in plugins {
        let kind = validate_plugin_path(plugin)?;
        let escaped = escape_for_lisp_string(plugin)?;
        match kind {
            PluginKind::ObjectArx | PluginKind::ObjectDbx => {
                lines.push(format!("(arxload \"{escaped}\")"));
            }
            PluginKind::DotNetDll => {
                lines.push("NETLOAD".to_string());
                lines.push(format!("\"{escaped}\""));
            }
            PluginKind::CompiledLispVlx
            | PluginKind::CompiledLispFas
            | PluginKind::AutoLispSource => {
                lines.push(format!("(load \"{escaped}\")"));
            }
        }
    }

    for cmd in commands {
        let trimmed = cmd.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.contains('\0') || trimmed.contains('\r') || trimmed.contains('\n') {
            return Err(AccoreBridgeError::UnsafeInput(
                "command contains NUL or embedded newline".to_string(),
            ));
        }
        lines.push(trimmed.replace("{{OUTPUT_JSON}}", &escaped_out_json));
    }

    if config.proxy_graphics {
        lines.push("PROXYGRAPHICS 1".to_string());
    }
    if config.save_sandbox_copy {
        lines.push("QSAVE".to_string());
        lines.push("QUIT".to_string());
    } else {
        // When a drawing is modified without saving, AutoCAD prompts
        // "Really want to discard all changes? <N>" on QUIT; feed "Y" to avoid hanging.
        lines.push("QUIT".to_string());
        lines.push("Y".to_string());
    }

    let script_contents = format!("{}\n", lines.join("\n"));
    let script_path = sandbox_dir.join("run.scr");
    if let Ok(meta) = std::fs::symlink_metadata(&script_path) {
        if meta.file_type().is_symlink() {
            return Err(AccoreBridgeError::UnsafeInput(format!(
                "refusing to write script through symlink '{}'",
                script_path.display()
            )));
        }
        std::fs::remove_file(&script_path)?;
    }
    {
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut f = opts.open(&script_path)?;
        f.write_all(script_contents.as_bytes())?;
    }

    let dwg_arg = sandbox_dwg.to_string_lossy().into_owned();
    let scr_arg = script_path.to_string_lossy().into_owned();
    let args = match config.host_kind {
        HostKind::AutoCadCoreConsole => vec![
            "/i".to_string(),
            dwg_arg,
            "/s".to_string(),
            scr_arg,
            "/l".to_string(),
            config.locale.clone(),
        ],
        HostKind::ZwcadBatch => vec!["/b".to_string(), scr_arg, dwg_arg],
    };

    Ok(AccoreInvocation {
        host_kind: config.host_kind,
        program: config.host_binary.clone(),
        args,
        source_dwg: dwg_path.to_path_buf(),
        sandbox_dwg,
        script_path,
        script_contents,
        expected_output_json,
    })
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

struct AccoreChildGuard(Option<std::process::Child>);

impl AccoreChildGuard {
    fn new(child: std::process::Child) -> Self {
        Self(Some(child))
    }

    fn inner_mut(&mut self) -> &mut std::process::Child {
        self.0.as_mut().expect("child guard already consumed")
    }

    fn try_wait(&mut self) -> std::io::Result<Option<std::process::ExitStatus>> {
        self.inner_mut().try_wait()
    }

    fn kill_and_wait(&mut self) -> std::io::Result<std::process::ExitStatus> {
        let mut child = self.0.take().expect("child guard already consumed");
        #[cfg(unix)]
        kill_process_group(child.id());
        let _ = child.kill();
        child.wait()
    }

    fn disarm_on_exit(&mut self) {
        self.0 = None;
    }
}

impl Drop for AccoreChildGuard {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            #[cfg(unix)]
            kill_process_group(child.id());
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

/// Execute a staged [`AccoreInvocation`] with strict timeout & kill-on-timeout protection,
/// then parse the resulting JSON dump (from `expected_output_json` or stdout JSON fallback).
pub fn execute_accore_invocation(
    invocation: &AccoreInvocation,
    timeout: Duration,
) -> Result<AccoreExecutionResult, AccoreBridgeError> {
    let mut cmd = Command::new(&invocation.program);
    cmd.args(&invocation.args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let mut child = AccoreChildGuard::new(cmd.spawn()?);

    let stdout_pipe = child.inner_mut().stdout.take();
    let stderr_pipe = child.inner_mut().stderr.take();

    const MAX_CHILD_OUTPUT_BYTES: u64 = 16 * 1024 * 1024;
    let (tx_out, rx_out) = std::sync::mpsc::channel();
    let _out_thread = thread::spawn(move || {
        let mut s = String::new();
        if let Some(p) = stdout_pipe {
            let _ = p.take(MAX_CHILD_OUTPUT_BYTES).read_to_string(&mut s);
        }
        let _ = tx_out.send(s);
    });
    let (tx_err, rx_err) = std::sync::mpsc::channel();
    let _err_thread = thread::spawn(move || {
        let mut s = String::new();
        if let Some(p) = stderr_pipe {
            let _ = p.take(MAX_CHILD_OUTPUT_BYTES).read_to_string(&mut s);
        }
        let _ = tx_err.send(s);
    });

    let deadline = Instant::now() + timeout;
    let mut timed_out = false;
    let exit_status = loop {
        if let Some(status) = child.try_wait()? {
            child.disarm_on_exit();
            break status;
        }
        if Instant::now() >= deadline {
            timed_out = true;
            break child.kill_and_wait()?;
        }
        thread::sleep(Duration::from_millis(10));
    };

    if timed_out {
        // Bounded drain: never hang indefinitely on `.join()` if a grandchild inherited a pipe.
        let _ = rx_out.recv_timeout(Duration::from_millis(50));
        let _ = rx_err.recv_timeout(Duration::from_millis(50));
        return Err(AccoreBridgeError::Timeout(timeout));
    }

    let stdout = rx_out
        .recv_timeout(Duration::from_millis(500))
        .unwrap_or_default();
    let stderr = rx_err
        .recv_timeout(Duration::from_millis(500))
        .unwrap_or_default();

    let dump_json = if invocation.expected_output_json.is_file() {
        let raw = std::fs::read_to_string(&invocation.expected_output_json)?;
        let val: serde_json::Value = serde_json::from_str(raw.trim())
            .map_err(|e| AccoreBridgeError::JsonParse(e.to_string()))?;
        Some(val)
    } else {
        extract_json_from_stdout(&stdout)
    };

    Ok(AccoreExecutionResult {
        exit_code: exit_status.code(),
        timed_out: false,
        stdout,
        stderr,
        sandbox_dwg: invocation.sandbox_dwg.clone(),
        dump_json,
    })
}

fn extract_json_from_stdout(stdout: &str) -> Option<serde_json::Value> {
    for line in stdout.lines().rev() {
        let trimmed = line.trim();
        if (trimmed.starts_with('{') && trimmed.ends_with('}'))
            || (trimmed.starts_with('[') && trimmed.ends_with(']'))
        {
            if let Ok(val) = serde_json::from_str::<serde_json::Value>(trimmed) {
                return Some(val);
            }
        }
    }
    None
}
