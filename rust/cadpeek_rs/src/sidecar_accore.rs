//! Headless AutoCAD/ZWCAD (`accoreconsole`) plugin bridge staging & execution.
//!
//! Extracted from `v7_bridge.rs` to keep process/sandbox plugin orchestration cleanly
//! isolated from document enrichment and rule-pack resolution.

use std::path::{Path, PathBuf};

use cad_sidecar::{
    build_accore_invocation, execute_accore_invocation, validate_plugin_path, AccoreBridgeConfig,
};
use serde_json::{json, Value};

/// Validate and stage (or execute when `MAIYULAO_ACCORE_BIN` is configured and `execute == true`)
/// an AutoCAD/ZWCAD headless plugin bridge invocation (`.arx`/`.dbx`/`.dll`/`.vlx`/`.fas`/`.lsp`).
pub fn stage_or_run_accore_plugin(
    dwg_path: &Path,
    plugin_paths: &[PathBuf],
    commands: &[String],
    execute_if_available: bool,
) -> Result<Value, String> {
    let mut kinds = Vec::with_capacity(plugin_paths.len());
    for p in plugin_paths {
        let k = validate_plugin_path(p)
            .map_err(|e| format!("Invalid plugin '{}': {e}", p.display()))?;
        kinds.push(format!("{k:?}"));
    }
    let host_bin = std::env::var("MAIYULAO_ACCORE_BIN")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    let mut cfg = AccoreBridgeConfig::default();
    if let Some(ref bin) = host_bin {
        cfg.host_binary = bin.clone();
    }
    let safe_stem: String = dwg_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("dwg")
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .take(32)
        .collect();
    let sandbox_temp = tempfile::Builder::new()
        .prefix(&format!("maiyulao_accore_{safe_stem}_"))
        .tempdir()
        .map_err(|e| format!("Failed creating exclusive accore sandbox dir: {e}"))?;
    let sandbox_dir = sandbox_temp.path().to_path_buf();
    let inv = build_accore_invocation(&cfg, dwg_path, plugin_paths, commands, &sandbox_dir)
        .map_err(|e| format!("Failed staging accore invocation: {e}"))?;
    if execute_if_available && cfg.host_binary.is_file() {
        let exec = execute_accore_invocation(
            &inv,
            std::time::Duration::from_secs(cfg.timeout_secs),
        )
        .map_err(|e| format!("accore execution failed: {e}"))?;
        let out = json!({
            "mode": "executed",
            "plugin_kinds": kinds,
            "commands": commands,
            "exit_code": exec.exit_code,
            "timed_out": exec.timed_out,
            "stdout": exec.stdout,
            "stderr": exec.stderr,
            "dump_json": exec.dump_json,
        });
        drop(sandbox_temp);
        return Ok(out);
    }
    let keep_sandbox = std::env::var("MAIYULAO_KEEP_ACCORE_SANDBOX")
        .map(|v| matches!(v.trim(), "1" | "true" | "TRUE" | "yes"))
        .unwrap_or(false);
    let sandbox_dir_str = if keep_sandbox {
        sandbox_temp.keep().display().to_string()
    } else {
        let p = sandbox_temp.path().display().to_string();
        drop(sandbox_temp);
        p
    };
    let staged = json!({
        "mode": "staged_dry_run",
        "plugin_kinds": kinds,
        "commands": commands,
        "sandbox_dir": sandbox_dir_str,
        "sandbox_retained": keep_sandbox,
        "script_path": inv.script_path.display().to_string(),
        "sandbox_dwg": inv.sandbox_dwg.display().to_string(),
        "script_preview": inv.script_contents,
        "host_binary_configured": host_bin.is_some(),
        "hint": "Set MAIYULAO_ACCORE_BIN=/path/to/accoreconsole.exe (and optional MAIYULAO_ACCORE_COMMANDS) to execute Windows .arx/.dll plugins headlessly; set MAIYULAO_KEEP_ACCORE_SANDBOX=1 to retain dry-run sandbox files on disk",
    });
    Ok(staged)
}
