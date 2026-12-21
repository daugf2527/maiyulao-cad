//! MCP security policies, output-path sandbox, XREF hard-ceiling precedence,
//! `labels_json` overwrite guard, and CLI/MCP schema contract enrichment.

use super::MAX_MCP_MESSAGE_BYTES;
use serde_json::{json, Value};
use std::fs;
use std::path::{Component, Path, PathBuf};

const MAX_SYMLINK_DEPTH: usize = 32;

pub const ALLOW_EXTERNAL_XREFS_PRECEDENCE_DESC: &str =
    "Per-call XREF sandbox control. The server startup flag --allow-external-xrefs is a hard security ceiling: when omitted or null, inherits the server setting (false by default; true when started with --allow-external-xrefs); passing false narrows external XREF resolution off for this call; passing true when the server was started without --allow-external-xrefs is rejected with INVALID_ARGS.";

/// Runtime configuration and security boundaries for an MCP stdio server instance.
#[derive(Clone, Debug)]
pub struct McpServerConfig {
    pub profile: String,
    pub workspace: Option<PathBuf>,
    pub allow_external_output: bool,
    pub allow_external_xrefs: bool,
    pub startup_cwd: PathBuf,
}

impl Default for McpServerConfig {
    fn default() -> Self {
        Self {
            profile: "compiler".to_string(),
            workspace: None,
            allow_external_output: false,
            allow_external_xrefs: crate::fidelity_ext::allow_external_xrefs_enabled(),
            startup_cwd: std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
        }
    }
}

impl McpServerConfig {
    pub fn with_profile(profile: &str) -> Self {
        Self {
            profile: profile.to_string(),
            ..Self::default()
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OutputTargetKind {
    File,
    Directory,
}

/// Resolve a path against `base_cwd`, canonicalizing existing prefixes and following
/// symlinks (including dangling symlinks via `read_link`) before applying `..` so neither
/// lexical parent-traversal nor symlink chains can escape an allowed directory root.
pub fn resolve_real_path(
    path: &Path,
    base_cwd: &Path,
    symlink_depth: usize,
) -> Result<PathBuf, String> {
    if symlink_depth > MAX_SYMLINK_DEPTH {
        return Err(format!(
            "InvalidArgs: too many symbolic link levels while resolving '{}'",
            path.display()
        ));
    }
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        base_cwd.join(path)
    };

    let mut acc = PathBuf::new();
    let mut missing_tail = false;

    for comp in abs.components() {
        match comp {
            Component::Prefix(p) => acc.push(p.as_os_str()),
            Component::RootDir => acc.push(comp.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                if !missing_tail {
                    if let Ok(canon) = fs::canonicalize(&acc) {
                        acc = canon;
                    }
                }
                acc.pop();
                missing_tail = fs::symlink_metadata(&acc).is_err();
            }
            Component::Normal(seg) => {
                let next = acc.join(seg);
                if missing_tail {
                    acc = next;
                    continue;
                }
                match fs::symlink_metadata(&next) {
                    Ok(meta) => {
                        if meta.file_type().is_symlink() {
                            match fs::canonicalize(&next) {
                                Ok(canon) => {
                                    acc = canon;
                                    missing_tail = false;
                                }
                                Err(_) => {
                                    let link_target = fs::read_link(&next).map_err(|e| {
                                        format!(
                                            "InvalidArgs: failed reading symbolic link '{}': {e}",
                                            next.display()
                                        )
                                    })?;
                                    acc = resolve_real_path(&link_target, &acc, symlink_depth + 1)?;
                                    missing_tail = fs::symlink_metadata(&acc).is_err();
                                }
                            }
                        } else if meta.is_dir() {
                            acc = fs::canonicalize(&next).unwrap_or(next);
                        } else {
                            acc = next;
                        }
                    }
                    Err(_) => {
                        acc = next;
                        missing_tail = true;
                    }
                }
            }
        }
    }

    Ok(acc)
}

/// Validate `--workspace <DIR>` passed to `maiyulao-cad mcp`.
pub fn validate_workspace_arg(raw: &str) -> Result<PathBuf, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("InvalidArgs: --workspace path cannot be empty".to_string());
    }
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let resolved = resolve_real_path(Path::new(trimmed), &cwd, 0)?;
    if let Ok(meta) = fs::metadata(&resolved) {
        if !meta.is_dir() {
            return Err(format!(
                "InvalidArgs: --workspace '{trimmed}' exists and is not a directory"
            ));
        }
    }
    Ok(resolved)
}

fn input_anchor_dir(raw_input: &str, base_cwd: &Path) -> Option<PathBuf> {
    let trimmed = raw_input.trim();
    if trimmed.is_empty() {
        return None;
    }
    let resolved = resolve_real_path(Path::new(trimmed), base_cwd, 0).ok()?;
    if fs::metadata(&resolved).is_ok_and(|m| m.is_dir()) {
        Some(resolved)
    } else {
        resolved.parent().map(Path::to_path_buf)
    }
}

/// Enforce MCP output path safety & directory sandboxing (`#25`).
///
/// Always blocks writing files onto existing directories or special device nodes / FIFOs / sockets.
/// Unless `config.allow_external_output` is `true`, restricts outputs to:
/// 1. Any input drawing's directory (or input directory) and its subdirectories,
/// 2. `config.workspace` and its subdirectories (when `--workspace` was supplied),
/// 3. `config.startup_cwd` (`$PWD` at server startup) and its subdirectories.
pub fn validate_mcp_output_path(
    raw_out: &str,
    kind: OutputTargetKind,
    input_anchors: &[&str],
    config: &McpServerConfig,
) -> Result<PathBuf, String> {
    let trimmed = raw_out.trim();
    if trimmed.is_empty() {
        return Err("InvalidArgs: output path cannot be empty".to_string());
    }
    let resolved = resolve_real_path(Path::new(trimmed), &config.startup_cwd, 0)?;

    if let Ok(meta) = fs::metadata(&resolved) {
        match kind {
            OutputTargetKind::File => {
                if meta.is_dir() {
                    return Err(format!(
                        "InvalidArgs: output path '{trimmed}' is an existing directory, expected a file path"
                    ));
                }
                if !meta.file_type().is_file() {
                    return Err(format!(
                        "InvalidArgs: output path '{trimmed}' is a device node or special non-regular file"
                    ));
                }
            }
            OutputTargetKind::Directory => {
                if !meta.is_dir() {
                    return Err(format!(
                        "InvalidArgs: output directory '{trimmed}' already exists as a non-directory file"
                    ));
                }
            }
        }
    }

    if config.allow_external_output {
        return Ok(resolved);
    }

    let mut allowed_roots: Vec<PathBuf> = Vec::with_capacity(input_anchors.len() + 2);
    for anchor in input_anchors {
        if let Some(dir) = input_anchor_dir(anchor, &config.startup_cwd) {
            if !allowed_roots.contains(&dir) {
                allowed_roots.push(dir);
            }
        }
    }
    if let Some(ref ws) = config.workspace {
        if let Ok(canon_ws) = resolve_real_path(ws, &config.startup_cwd, 0) {
            if !allowed_roots.contains(&canon_ws) {
                allowed_roots.push(canon_ws);
            }
        }
    }
    if let Ok(canon_cwd) = resolve_real_path(&config.startup_cwd, &config.startup_cwd, 0) {
        if !allowed_roots.contains(&canon_cwd) {
            allowed_roots.push(canon_cwd);
        }
    }

    let check_dir = match kind {
        OutputTargetKind::Directory => resolved.as_path(),
        OutputTargetKind::File => resolved.parent().unwrap_or(resolved.as_path()),
    };
    let permitted = allowed_roots
        .iter()
        .any(|root| resolved.starts_with(root) && check_dir.starts_with(root));

    if !permitted {
        return Err(format!(
            "InvalidArgs: SandboxViolation: output path '{trimmed}' resolves outside allowed directories (input drawing directory, --workspace, or server working directory; start `maiyulao-cad mcp` with --workspace <DIR> or --allow-external-output to permit external writes)"
        ));
    }

    Ok(resolved)
}

/// Protect existing files from accidental destruction via `cad_render` / `cad_crop` `labels_json` (`#24`).
pub fn check_labels_json_overwrite(
    raw_labels_path: &str,
    overwrite: bool,
    base_cwd: &Path,
) -> Result<(), String> {
    if overwrite {
        return Ok(());
    }
    let trimmed = raw_labels_path.trim();
    let direct = if Path::new(trimmed).is_absolute() {
        PathBuf::from(trimmed)
    } else {
        base_cwd.join(trimmed)
    };
    let resolved = resolve_real_path(Path::new(trimmed), base_cwd, 0).unwrap_or(direct.clone());
    if fs::symlink_metadata(&direct).is_ok() || fs::metadata(&resolved).is_ok() {
        return Err(format!(
            "InvalidArgs: FileExists: labels_json output target '{trimmed}' already exists; pass \"overwrite\": true to overwrite an existing file"
        ));
    }
    Ok(())
}

/// Resolve per-call `allow_external_xrefs` against the server's `--allow-external-xrefs` hard ceiling (`#31`).
pub fn resolve_effective_allow_external_xrefs(
    args: &Value,
    server_ceiling: bool,
) -> Result<bool, String> {
    match args.get("allow_external_xrefs") {
        None | Some(Value::Null) => Ok(server_ceiling),
        Some(Value::Bool(requested)) => {
            if *requested && !server_ceiling {
                return Err(
                    "InvalidArgs: PermissionDenied: per-call 'allow_external_xrefs: true' exceeds server security ceiling (start `maiyulao-cad --allow-external-xrefs mcp` to permit external XREF resolution)"
                        .to_string(),
                );
            }
            Ok(*requested && server_ceiling)
        }
        Some(other) => Err(format!(
            "InvalidArgs: argument 'allow_external_xrefs' expects bool, got {other}"
        )),
    }
}

/// Enrich MCP `tools/list` JSON definitions with `overwrite` on `cad_render`/`cad_crop`
/// and explicit hard-ceiling precedence documentation on `allow_external_xrefs`.
pub fn enrich_mcp_tools_list(mut tools_val: Value) -> Value {
    if let Some(arr) = tools_val.as_array_mut() {
        for tool in arr {
            let name = tool
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            if let Some(props) = tool
                .pointer_mut("/inputSchema/properties")
                .and_then(Value::as_object_mut)
            {
                if matches!(name.as_str(), "cad_render" | "cad_crop") {
                    props.insert(
                        "overwrite".to_string(),
                        json!({
                            "type": "boolean",
                            "default": false,
                            "description": "Allow overwriting an existing labels_json output file (default: false; existing files are rejected with INVALID_ARGS/FileExists to prevent accidental data loss)"
                        }),
                    );
                }
                if let Some(xref_prop) = props
                    .get_mut("allow_external_xrefs")
                    .and_then(Value::as_object_mut)
                {
                    xref_prop.remove("default");
                    xref_prop.insert(
                        "description".to_string(),
                        Value::String(ALLOW_EXTERNAL_XREFS_PRECEDENCE_DESC.to_string()),
                    );
                }
            }
        }
    }
    tools_val
}

/// Formal machine-readable MCP & coordinate contract embedded in `maiyulao-cad schema` (`#31`, `#33`).
pub fn build_mcp_contract_schema() -> Value {
    json!({
        "framing": {
            "modes": ["newline_jsonrpc", "content_length_lsp"],
            "utf8_bom_stripped": true,
            "max_message_bytes": MAX_MCP_MESSAGE_BYTES,
            "oversize_behavior": "Messages exceeding max_message_bytes (32 MiB) emit a JSON-RPC -32600 error response and terminate the server with a non-zero exit code (rc=1)."
        },
        "parameter_validation": {
            "null_handling": "Optional arguments set to JSON null are treated identically to omitted arguments and resolve to their documented default.",
            "type_coercion": "none (strict JSON type validation; wrong-typed values such as string \"5\" for integer/number or 1 for boolean fail with INVALID_ARGS).",
            "enum_validation": "Case-insensitive match against documented enum values (plus documented theme/unit aliases); unknown enum values never silently fall back to defaults and always fail with INVALID_ARGS."
        },
        "security_sandboxes": {
            "allow_external_xrefs_precedence": "Server flag --allow-external-xrefs is a hard security ceiling: omitted/null per-call argument inherits the server flag (false by default, true if started with --allow-external-xrefs); per-call false narrows off; per-call true when server ceiling is false fails with INVALID_ARGS.",
            "output_path_policy": "Unless started with --allow-external-output, all MCP disk output paths (out, out_dir, labels_json, csv_dir, export_dir, export_pdf, export_cad_dir, jpg, pdf) are canonicalized (resolving '..' and symlinks, rejecting device nodes and directory collisions) and restricted to the input drawing directory, --workspace <DIR>, or server startup working directory ($PWD).",
            "labels_json_overwrite": "cad_render and cad_crop refuse to overwrite an existing labels_json file unless overwrite: true is explicitly supplied (default: false)."
        },
        "tool_error_envelope": {
            "transport_wrapper": "JSON-RPC result with isError: true and result.content[0].text containing a JSON object string",
            "inner_payload_schema": {
                "type": "object",
                "required": ["ok", "error_code", "error", "message"],
                "properties": {
                    "ok": { "const": false },
                    "error_code": { "type": "string" },
                    "error": { "type": "string" },
                    "message": { "type": "string" }
                }
            }
        },
        "coordinate_precision_contract": {
            "numeric_type": "IEEE-754 finite f64",
            "cross_verb_conservation": "All world/layout coordinates, bounding boxes, lengths, and areas across inspect, query, measure, render, audit, diff, and annotate preserve full-precision finite f64 values without fixed-decimal string rounding; NaN and Infinity are rejected on input and excluded from JSON output."
        }
    })
}

fn mcp_extra_cli_flags() -> [Value; 2] {
    [
        json!({
            "name": "--workspace",
            "canonical_key": "workspace",
            "type": "path",
            "required": false,
            "description": "Optional workspace root directory permitted for MCP disk output paths (in addition to input drawing directory and server startup $PWD)"
        }),
        json!({
            "name": "--allow-external-output",
            "canonical_key": "allow_external_output",
            "type": "bool",
            "required": false,
            "default": false,
            "description": "Allow MCP tools to write output files outside input drawing directory, --workspace, and server startup working directory"
        }),
    ]
}

pub fn enrich_top_cli_schema(val: &mut Value) {
    let Some(obj) = val.as_object_mut() else {
        return;
    };
    if let Some(cmds) = obj.get_mut("commands").and_then(Value::as_array_mut) {
        for cmd in cmds {
            if cmd.get("name").and_then(Value::as_str) == Some("mcp") {
                if let Some(kf) = cmd.get_mut("key_flags").and_then(Value::as_array_mut) {
                    for extra in ["--workspace", "--allow-external-output"] {
                        if !kf.iter().any(|v| v.as_str() == Some(extra)) {
                            kf.push(Value::String(extra.to_string()));
                        }
                    }
                }
            }
        }
    }
    obj.insert("mcp_contract".to_string(), build_mcp_contract_schema());
}

pub fn enrich_command_cli_schema(cmd: &str, val: &mut Value) {
    let key = cmd.trim().to_ascii_lowercase();
    let Some(obj) = val.as_object_mut() else {
        return;
    };
    if let Some(flags) = obj.get_mut("flags").and_then(Value::as_array_mut) {
        for flg in flags.iter_mut() {
            if flg.get("name").and_then(Value::as_str) == Some("--allow-external-xrefs") {
                if let Some(fobj) = flg.as_object_mut() {
                    fobj.insert(
                        "description".to_string(),
                        Value::String(ALLOW_EXTERNAL_XREFS_PRECEDENCE_DESC.to_string()),
                    );
                }
            }
        }
        if key == "mcp" {
            for extra in mcp_extra_cli_flags() {
                let ename = extra["name"].as_str().unwrap_or_default().to_string();
                if !flags
                    .iter()
                    .any(|f| f.get("name").and_then(Value::as_str) == Some(ename.as_str()))
                {
                    flags.push(extra);
                }
            }
        }
    }
    if key == "mcp" {
        if let Some(kf) = obj.get_mut("key_flags").and_then(Value::as_array_mut) {
            for extra in ["--workspace", "--allow-external-output"] {
                if !kf.iter().any(|v| v.as_str() == Some(extra)) {
                    kf.push(Value::String(extra.to_string()));
                }
            }
        }
    }
    if matches!(key.as_str(), "render" | "cad_render" | "crop" | "cad_crop") {
        obj.insert(
            "mcp_only_properties".to_string(),
            json!({
                "return_base64": {
                    "type": "boolean",
                    "default": false,
                    "description": "Include native MCP image content block in tool response"
                },
                "overwrite": {
                    "type": "boolean",
                    "default": false,
                    "description": "Allow overwriting an existing labels_json output file (default: false)"
                }
            }),
        );
    }
    obj.insert("mcp_contract".to_string(), build_mcp_contract_schema());
}
