//! Native pure-Rust JSON-RPC 2.0 `stdio` MCP server for `maiyulao-cad`.
//!
//! Protocol contract:
//! - Supports BOTH newline-delimited JSON-RPC 2.0 AND `Content-Length: N\r\n\r\n` LSP/MCP framing on `stdin`.
//! - Writes valid JSON-RPC 2.0 responses strictly to `stdout` using the matching framing.
//! - Any diagnostics or non-protocol notices go exclusively to `stderr`.

use crate::batch_frames::{
    batch_catalog_rs, detect_frames_rs, export_frames_unified_with_cad_rs, search_catalog_rs,
    search_dir_or_catalog_rs, split_frames_export_rs, split_frames_export_with_shx_rs,
};
use crate::domains::{
    aec, attach_axis_locations_to_json, enrich_audit_json_with_domain_filtered, mcad,
};
use crate::health_annotate::{
    annotate_review_dxf_with_full_opts, compute_health_filtered_rs, compute_health_rs,
    ReviewAnnotation,
};
use crate::pdf_export::export_pdf_impl_with_layers;
use crate::render::{
    compute_robust_bbox_for_doc, render_file_with_layers,
};
use crate::scene_ir::{
    list_block_instances_rs_opts, list_block_instances_rs_paged,
    query_scene_entities_rs_with_text_paged_opts,
};
use crate::svg_labels::{export_labels_json_rs, export_svg_with_layers};
use crate::symbol_match::match_symbol_file_rs;
use crate::tiles::{generate_tiles_with_opts_and_layers_rs, parse_gcp_arg, GcpPoint};
use crate::topology::{audit_impl_opts_with_gap_tol, diff_impl_opts_with_theme};
use crate::v7_bridge;
use crate::{
    attach_frames_to_inspect_obj, format_inspect_obj_value, inspect_impl_with_opts,
    list_target_layouts_for_all_file, load_cad_doc_cached, search_file_rs,
    truncate_json_array, CORE_VERSION,
};
use cad_plugin_api::VerbKind;
use serde_json::{json, Value};
use std::collections::HashSet;
use std::fs;
use std::io::{self, BufRead, Write};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::Path;

const MCP_PROTOCOL_VERSION: &str = "2024-11-05";
const DEFAULT_INSPECT_MAX_TEXTS: usize = 80;
const DEFAULT_SEARCH_LIMIT: usize = 100;
const DEFAULT_AUDIT_MAX_ANOMALIES: usize = 150;
pub const MAX_MCP_MESSAGE_BYTES: usize = 32 * 1024 * 1024;
const MAX_MCP_HEADER_LINES: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WireFraming {
    Newline,
    ContentLength,
}

/// Encode raw bytes as standard RFC 4648 base64 (zero external dependencies).
pub fn base64_encode(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    if bytes.is_empty() {
        return String::new();
    }
    let mut out = String::with_capacity(((bytes.len() + 2) / 3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3F) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((n >> 6) & 0x3F) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(n & 0x3F) as usize] as char
        } else {
            '='
        });
    }
    out
}

#[derive(Debug, Clone)]
struct McpFrameError {
    message: String,
    framing: WireFraming,
    code: i64,
    recoverable: bool,
}

fn read_next_mcp_message_ex<R: BufRead>(
    reader: &mut R,
) -> Result<Option<(String, WireFraming)>, McpFrameError> {
    let mut first_line = String::new();
    loop {
        first_line.clear();
        let n = reader.read_line(&mut first_line).map_err(|e| McpFrameError {
            message: format!("MCP stdin read failed: {e}"),
            framing: WireFraming::Newline,
            code: -32700,
            recoverable: false,
        })?;
        if n == 0 {
            return Ok(None);
        }
        let trimmed = first_line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.starts_with('{') || trimmed.starts_with('[') {
            if trimmed.len() > MAX_MCP_MESSAGE_BYTES {
                return Err(McpFrameError {
                    message: format!(
                        "Invalid Request: message length {} exceeds maximum allowed {} bytes",
                        trimmed.len(),
                        MAX_MCP_MESSAGE_BYTES
                    ),
                    framing: WireFraming::Newline,
                    code: -32600,
                    recoverable: true,
                });
            }
            return Ok(Some((trimmed.to_string(), WireFraming::Newline)));
        }
        // Check for LSP/MCP Content-Length header framing
        let mut saw_cl_header = false;
        let mut content_length: Option<Result<usize, String>> =
            parse_content_length_header_checked(trimmed, &mut saw_cl_header);
        let mut header_line = String::new();
        let mut header_count = 1usize;
        loop {
            header_line.clear();
            let hn = reader.read_line(&mut header_line).map_err(|e| McpFrameError {
                message: format!("MCP header read failed: {e}"),
                framing: if saw_cl_header || trimmed.contains(':') {
                    WireFraming::ContentLength
                } else {
                    WireFraming::Newline
                },
                code: -32700,
                recoverable: false,
            })?;
            if hn == 0 {
                return Err(McpFrameError {
                    message: "Unexpected EOF while reading MCP headers".to_string(),
                    framing: if saw_cl_header || trimmed.contains(':') {
                        WireFraming::ContentLength
                    } else {
                        WireFraming::Newline
                    },
                    code: -32700,
                    recoverable: false,
                });
            }
            let htrim = header_line.trim();
            if htrim.is_empty() {
                break;
            }
            header_count += 1;
            if header_count > MAX_MCP_HEADER_LINES {
                return Err(McpFrameError {
                    message: format!(
                        "Invalid Request: MCP header count exceeds maximum {MAX_MCP_HEADER_LINES}"
                    ),
                    framing: WireFraming::ContentLength,
                    code: -32600,
                    recoverable: false,
                });
            }
            if content_length.is_none() {
                content_length = parse_content_length_header_checked(htrim, &mut saw_cl_header);
            }
        }
        let len = match content_length {
            None => {
                return Err(McpFrameError {
                    message: format!(
                        "Invalid MCP framing: expected JSON or Content-Length header, got '{trimmed}'"
                    ),
                    framing: WireFraming::Newline,
                    code: -32700,
                    recoverable: false,
                });
            }
            Some(Err(e)) => {
                return Err(McpFrameError {
                    message: format!("Invalid Request: {e}"),
                    framing: WireFraming::ContentLength,
                    code: -32600,
                    recoverable: false,
                });
            }
            Some(Ok(len)) => len,
        };
        if len > MAX_MCP_MESSAGE_BYTES {
            return Err(McpFrameError {
                message: format!(
                    "Invalid Request: Content-Length {len} exceeds maximum allowed {MAX_MCP_MESSAGE_BYTES} bytes"
                ),
                framing: WireFraming::ContentLength,
                code: -32600,
                recoverable: false,
            });
        }
        let mut buf = vec![0u8; len];
        reader.read_exact(&mut buf).map_err(|e| McpFrameError {
            message: format!("MCP body read_exact({len}) failed: {e}"),
            framing: WireFraming::ContentLength,
            code: -32700,
            recoverable: false,
        })?;
        let body = String::from_utf8(buf).map_err(|e| McpFrameError {
            message: format!("MCP body is not valid UTF-8: {e}"),
            framing: WireFraming::ContentLength,
            code: -32700,
            recoverable: false,
        })?;
        return Ok(Some((body, WireFraming::ContentLength)));
    }
}

/// Read the next JSON-RPC 2.0 message from `reader`, auto-detecting either
/// `Content-Length: N\r\n\r\n` framing or newline-delimited JSON lines.
pub fn read_next_mcp_message<R: BufRead>(
    reader: &mut R,
) -> Result<Option<(String, WireFraming)>, String> {
    read_next_mcp_message_ex(reader).map_err(|e| e.message)
}

fn parse_content_length_header_checked(
    line: &str,
    saw_cl_header: &mut bool,
) -> Option<Result<usize, String>> {
    let (name, val) = line.split_once(':')?;
    if name.trim().eq_ignore_ascii_case("content-length") {
        *saw_cl_header = true;
        let raw = val.trim();
        Some(
            raw.parse::<usize>()
                .map_err(|_| format!("invalid Content-Length value '{raw}'")),
        )
    } else {
        None
    }
}

/// Write a JSON-RPC 2.0 response string using the detected framing.
pub fn write_mcp_response<W: Write>(
    writer: &mut W,
    resp: &str,
    framing: WireFraming,
) -> Result<(), String> {
    match framing {
        WireFraming::Newline => {
            writer
                .write_all(resp.as_bytes())
                .map_err(|e| format!("MCP stdout write failed: {e}"))?;
            writer
                .write_all(b"\n")
                .map_err(|e| format!("MCP stdout newline failed: {e}"))?;
        }
        WireFraming::ContentLength => {
            let header = format!("Content-Length: {}\r\n\r\n", resp.len());
            writer
                .write_all(header.as_bytes())
                .map_err(|e| format!("MCP stdout header write failed: {e}"))?;
            writer
                .write_all(resp.as_bytes())
                .map_err(|e| format!("MCP stdout body write failed: {e}"))?;
        }
    }
    writer
        .flush()
        .map_err(|e| format!("MCP stdout flush failed: {e}"))
}

pub fn run_mcp_stdio_with_rw_profile<R: BufRead, W: Write>(
    reader: &mut R,
    writer: &mut W,
    profile: &str,
) -> Result<(), String> {
    loop {
        match read_next_mcp_message_ex(reader) {
            Ok(None) => break,
            Ok(Some((msg, framing))) => {
                if let Some(resp) = handle_mcp_message_with_profile(&msg, profile) {
                    write_mcp_response(writer, &resp, framing)?;
                }
            }
            Err(e) => {
                let err = jsonrpc_error(Value::Null, e.code, &e.message);
                write_mcp_response(writer, &err, e.framing)?;
                if !e.recoverable {
                    break;
                }
            }
        }
    }
    Ok(())
}

pub fn run_mcp_stdio_with_rw<R: BufRead, W: Write>(
    reader: &mut R,
    writer: &mut W,
) -> Result<(), String> {
    run_mcp_stdio_with_rw_profile(reader, writer, "core")
}

/// Run the blocking JSON-RPC 2.0 `stdio` MCP server loop with the given tool profile.
pub fn run_mcp_stdio_with_profile(profile: &str) -> Result<(), String> {
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut reader = stdin.lock();
    let mut writer = stdout.lock();
    run_mcp_stdio_with_rw_profile(&mut reader, &mut writer, profile)
}

/// Run the blocking JSON-RPC 2.0 `stdio` MCP server loop using the default `"core"` profile.
pub fn run_mcp_stdio() -> Result<(), String> {
    run_mcp_stdio_with_profile("core")
}

/// Run the blocking JSON-RPC 2.0 `stdio` MCP server loop until EOF (defaults to `"core"` profile).
pub fn run_mcp_stdio_server() -> Result<(), String> {
    run_mcp_stdio_with_profile("core")
}

/// Process a single JSON-RPC 2.0 message under the default `"core"` profile.
///
/// Notifications (missing `id` or `notifications/*` methods) return `None` per JSON-RPC 2.0.
pub fn handle_mcp_message(raw_line: &str) -> Option<String> {
    handle_mcp_message_with_profile(raw_line, "core")
}

/// Process a single JSON-RPC 2.0 message under the specified `profile` (`"core"` | `"full"` | `"aec"` | `"mcad"`).
///
/// Notifications (missing `id` or `notifications/*` methods) return `None` per JSON-RPC 2.0.
pub fn handle_mcp_message_with_profile(raw_line: &str, profile: &str) -> Option<String> {
    let req: Value = match serde_json::from_str(raw_line) {
        Ok(v) => v,
        Err(e) => {
            return Some(jsonrpc_error(
                Value::Null,
                -32700,
                &format!("Parse error: {e}"),
            ));
        }
    };

    let Some(obj) = req.as_object() else {
        return Some(jsonrpc_error(
            Value::Null,
            -32600,
            "Invalid Request: expected JSON object",
        ));
    };

    let id_opt = obj.get("id").cloned();
    let Some(method) = obj.get("method").and_then(|v| v.as_str()) else {
        return id_opt.map(|id| jsonrpc_error(id, -32600, "Invalid Request: missing 'method'"));
    };

    if method.starts_with("notifications/") || id_opt.is_none() {
        return None;
    }

    let id = id_opt.unwrap_or(Value::Null);
    let params = obj.get("params");

    match method {
        "initialize" => {
            let negotiated_ver = params
                .and_then(|p| p.get("protocolVersion"))
                .and_then(|v| v.as_str())
                .filter(|v| v.starts_with("2024-") || v.starts_with("2025-") || v.starts_with("2026-"))
                .unwrap_or(MCP_PROTOCOL_VERSION);
            Some(jsonrpc_ok(
                id,
                json!({
                    "protocolVersion": negotiated_ver,
                    "capabilities": {
                        "tools": {}
                    },
                    "serverInfo": {
                        "name": "maiyulao-cad",
                        "version": CORE_VERSION
                    }
                }),
            ))
        }
        "ping" => Some(jsonrpc_ok(id, json!({}))),
        "tools/list" => Some(jsonrpc_ok(
            id,
            json!({
                "tools": mcp_tool_definitions_for_profile(profile)
            }),
        )),
        "tools/call" => Some(handle_tools_call(id, params)),
        _ => Some(jsonrpc_error(
            id,
            -32601,
            &format!("Method not found: {method}"),
        )),
    }
}

fn jsonrpc_ok(id: Value, result: Value) -> String {
    serde_json::to_string(&json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": result
    }))
    .unwrap_or_else(|e| {
        format!(
            "{{\"jsonrpc\":\"2.0\",\"id\":null,\"error\":{{\"code\":-32603,\"message\":\"Serialize error: {e}\"}}}}"
        )
    })
}

fn jsonrpc_error(id: Value, code: i64, message: &str) -> String {
    serde_json::to_string(&json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": code,
            "message": message
        }
    }))
    .unwrap_or_else(|_| {
        "{\"jsonrpc\":\"2.0\",\"id\":null,\"error\":{\"code\":-32603,\"message\":\"Internal error\"}}"
            .to_string()
    })
}

fn handle_tools_call(id: Value, params: Option<&Value>) -> String {
    let Some(p) = params.and_then(|v| v.as_object()) else {
        return jsonrpc_error(id, -32602, "Invalid params: expected object");
    };
    let Some(tool_name) = p.get("name").and_then(|v| v.as_str()) else {
        return jsonrpc_error(id, -32602, "Invalid params: missing tool 'name'");
    };
    let empty_args = Value::Object(serde_json::Map::new());
    let args = p.get("arguments").unwrap_or(&empty_args);

    let outcome = catch_unwind(AssertUnwindSafe(|| dispatch_tool(tool_name, args)));
    let res = match outcome {
        Ok(r) => r,
        Err(payload) => {
            let msg = if let Some(s) = payload.downcast_ref::<&str>() {
                (*s).to_string()
            } else if let Some(s) = payload.downcast_ref::<String>() {
                s.clone()
            } else {
                "Unexpected internal panic during tool execution".to_string()
            };
            Err(format!("InternalPanic: {msg}"))
        }
    };

    match res {
        Ok((json_val, image_bytes)) => {
            let text_payload = serde_json::to_string(&json_val).unwrap_or_else(|e| {
                serde_json::to_string(&json!({
                    "ok": false,
                    "error_code": "SERIALIZE_ERROR",
                    "message": format!("Failed serializing tool output: {e}")
                }))
                .unwrap_or_default()
            });
            let mut content = vec![json!({
                "type": "text",
                "text": text_payload
            })];
            if let Some(bytes) = image_bytes {
                content.push(json!({
                    "type": "image",
                    "data": base64_encode(&bytes),
                    "mimeType": "image/jpeg"
                }));
            }
            jsonrpc_ok(
                id,
                json!({
                    "content": content,
                    "isError": false
                }),
            )
        }
        Err(err_msg) => {
            let error_code = classify_mcp_error(&err_msg);
            let err_payload = serde_json::to_string(&json!({
                "ok": false,
                "error_code": error_code,
                "message": err_msg
            }))
            .unwrap_or_else(|_| "{\"ok\":false,\"error_code\":\"RUNTIME_ERROR\"}".to_string());
            jsonrpc_ok(
                id,
                json!({
                    "content": [{
                        "type": "text",
                        "text": err_payload
                    }],
                    "isError": true
                }),
            )
        }
    }
}

fn dispatch_tool(name: &str, args: &Value) -> Result<(Value, Option<Vec<u8>>), String> {
    let allow_ext = opt_bool(args, "allow_external_xrefs", false);
    if allow_ext {
        crate::fidelity_ext::set_allow_external_xrefs(true);
    }
    let res = match name {
        // 7 orthogonal core tools
        "cad_inspect" => tool_cad_inspect(args).map(|v| (v, None)),
        "cad_query" => tool_cad_query(args).map(|v| (v, None)),
        "cad_match_symbol" => tool_cad_match_symbol(args).map(|v| (v, None)),
        "cad_axes" => tool_cad_axes(args).map(|v| (v, None)),
        "cad_cross_check" => tool_cad_cross_check(args).map(|v| (v, None)),
        "cad_overlay_check" => tool_cad_overlay_check(args).map(|v| (v, None)),
        "cad_pmi" => tool_cad_pmi(args).map(|v| (v, None)),
        "cad_measure" => tool_cad_measure(args).map(|v| (v, None)),
        "cad_render" => tool_cad_render(args),
        "cad_audit" => tool_cad_audit(args).map(|v| (v, None)),
        "cad_diff" => tool_cad_diff(args).map(|v| (v, None)),
        "cad_annotate" => tool_cad_annotate(args).map(|v| (v, None)),
        // Legacy aliases (always supported regardless of profile)
        "cad_search" => tool_cad_search(args).map(|v| (v, None)),
        "cad_stats" => tool_cad_stats(args).map(|v| (v, None)),
        "cad_loops" => tool_cad_loops(args).map(|v| (v, None)),
        "cad_crop" => tool_cad_crop(args),
        "cad_svg" => tool_cad_svg(args).map(|v| (v, None)),
        "cad_pdf" => tool_cad_pdf(args).map(|v| (v, None)),
        "cad_frames" => tool_cad_frames(args).map(|v| (v, None)),
        "cad_health" => tool_cad_health(args).map(|v| (v, None)),
        "cad_tile" => tool_cad_tile(args).map(|v| (v, None)),
        "cad_batch" => tool_cad_batch(args).map(|v| (v, None)),
        _ => Err(format!("UnknownTool: '{name}'")),
    };
    if allow_ext {
        crate::fidelity_ext::set_allow_external_xrefs(false);
    }
    res
}

// ---------------------------------------------------------------------------
// Argument extraction helpers
// ---------------------------------------------------------------------------

fn req_str<'a>(args: &'a Value, key: &str) -> Result<&'a str, String> {
    args.get(key)
        .and_then(|v| v.as_str())
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| format!("InvalidArgs: missing required string argument '{key}'"))
}

fn opt_str<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    args.get(key)
        .and_then(|v| v.as_str())
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
}

fn opt_bool(args: &Value, key: &str, default: bool) -> bool {
    args.get(key).and_then(|v| v.as_bool()).unwrap_or(default)
}

fn opt_u32(args: &Value, key: &str, default: u32) -> u32 {
    args.get(key)
        .and_then(|v| v.as_u64())
        .and_then(|n| u32::try_from(n).ok())
        .unwrap_or(default)
}

fn opt_usize(args: &Value, key: &str, default: usize) -> usize {
    args.get(key)
        .and_then(|v| v.as_u64())
        .map(|n| n as usize)
        .unwrap_or(default)
}

fn opt_f64(args: &Value, key: &str, default: f64) -> f64 {
    args.get(key)
        .and_then(|v| v.as_f64())
        .filter(|n| n.is_finite())
        .unwrap_or(default)
}

fn opt_string_list(args: &Value, key: &str) -> Vec<String> {
    match args.get(key) {
        Some(Value::Array(arr)) => arr
            .iter()
            .filter_map(|v| v.as_str())
            .flat_map(|s| s.split(','))
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect(),
        Some(Value::String(s)) => s
            .split(',')
            .map(|p| p.trim().to_string())
            .filter(|p| !p.is_empty())
            .collect(),
        _ => Vec::new(),
    }
}

fn parse_bbox_value(val: &Value) -> Result<(f64, f64, f64, f64), String> {
    if let Some(s) = val.as_str() {
        let parts: Vec<&str> = s.split(',').map(|x| x.trim()).collect();
        if parts.len() != 4 {
            return Err(format!(
                "InvalidBBox: expected 4 comma-separated numbers, got '{s}'"
            ));
        }
        let x0: f64 = parts[0]
            .parse()
            .map_err(|_| format!("InvalidBBox: invalid float '{}'", parts[0]))?;
        let y0: f64 = parts[1]
            .parse()
            .map_err(|_| format!("InvalidBBox: invalid float '{}'", parts[1]))?;
        let x1: f64 = parts[2]
            .parse()
            .map_err(|_| format!("InvalidBBox: invalid float '{}'", parts[2]))?;
        let y1: f64 = parts[3]
            .parse()
            .map_err(|_| format!("InvalidBBox: invalid float '{}'", parts[3]))?;
        if !(x0.is_finite() && y0.is_finite() && x1.is_finite() && y1.is_finite()) {
            return Err("InvalidBBox: coordinates must be finite".to_string());
        }
        return Ok((x0, y0, x1, y1));
    }
    if let Some(arr) = val.as_array() {
        if arr.len() != 4 {
            return Err(format!(
                "InvalidBBox: expected 4-element array, got length {}",
                arr.len()
            ));
        }
        let x0 = arr[0]
            .as_f64()
            .ok_or_else(|| "InvalidBBox: element 0 must be a number".to_string())?;
        let y0 = arr[1]
            .as_f64()
            .ok_or_else(|| "InvalidBBox: element 1 must be a number".to_string())?;
        let x1 = arr[2]
            .as_f64()
            .ok_or_else(|| "InvalidBBox: element 2 must be a number".to_string())?;
        let y1 = arr[3]
            .as_f64()
            .ok_or_else(|| "InvalidBBox: element 3 must be a number".to_string())?;
        if !(x0.is_finite() && y0.is_finite() && x1.is_finite() && y1.is_finite()) {
            return Err("InvalidBBox: coordinates must be finite".to_string());
        }
        return Ok((x0, y0, x1, y1));
    }
    Err("InvalidBBox: expected 'xmin,ymin,xmax,ymax' string or [xmin,ymin,xmax,ymax] array".to_string())
}

fn opt_bbox4(args: &Value, key: &str) -> Result<Option<(f64, f64, f64, f64)>, String> {
    match args.get(key).filter(|v| !v.is_null()) {
        Some(v) => Ok(Some(parse_bbox_value(v)?)),
        None => Ok(None),
    }
}

fn resolve_bbox_or_norm_cached(
    args: &Value,
    file: &str,
    layout: &str,
    auto_rotate: bool,
) -> Result<Option<(f64, f64, f64, f64)>, String> {
    resolve_bbox_or_norm_cached_opts(args, file, layout, auto_rotate, false)
}

fn resolve_bbox_or_norm_cached_opts(
    args: &Value,
    file: &str,
    layout: &str,
    auto_rotate: bool,
    full_norm_unbounded: bool,
) -> Result<Option<(f64, f64, f64, f64)>, String> {
    if let Some(bb) = opt_bbox4(args, "bbox")? {
        return Ok(Some(bb));
    }
    if let Some(n_val) = args.get("norm").filter(|v| !v.is_null()) {
        let (u0, v0, u1, v1) = parse_bbox_value(n_val)?;
        if !(u0.is_finite() && v0.is_finite() && u1.is_finite() && v1.is_finite())
            || !(0.0..=1.0).contains(&u0)
            || !(0.0..=1.0).contains(&v0)
            || !(0.0..=1.0).contains(&u1)
            || !(0.0..=1.0).contains(&v1)
        {
            return Err(format!(
                "InvalidBBox: --norm expects normalized [0.0..1.0] fractions, got ({u0}, {v0}, {u1}, {v1})"
            ));
        }
        if u0 == u1 || v0 == v1 {
            return Err(format!(
                "InvalidBBox: --norm expects non-degenerate [0.0..1.0] bounds with u0 != u1 and v0 != v1, got ({u0}, {v0}, {u1}, {v1})"
            ));
        }
        if full_norm_unbounded
            && u0.min(u1) <= 0.0
            && v0.min(v1) <= 0.0
            && u0.max(u1) >= 1.0
            && v0.max(v1) >= 1.0
        {
            return Ok(None);
        }
        let cached = load_cad_doc_cached(file)?;
        let (xmin, ymin, xmax, ymax) =
            compute_robust_bbox_for_doc(&cached.doc, Path::new(file), layout, auto_rotate)?;
        let w = (xmax - xmin).abs();
        let h = (ymax - ymin).abs();
        const OVERVIEW_PAD_RATIO: f64 = 0.025 / 0.95;
        let px = w * OVERVIEW_PAD_RATIO;
        let py = h * OVERVIEW_PAD_RATIO;
        let (cxmin, cymin, cxmax, cymax) = (xmin - px, ymin - py, xmax + px, ymax + py);
        let cw = cxmax - cxmin;
        let ch = cymax - cymin;
        return Ok(Some((
            cxmin + cw * u0.min(u1),
            cymax - ch * v0.max(v1),
            cxmin + cw * u0.max(u1),
            cymax - ch * v0.min(v1),
        )));
    }
    Ok(None)
}

fn classify_mcp_error(msg: &str) -> &'static str {
    let low = msg.to_ascii_lowercase();
    if msg.contains("UnknownTool:") {
        "UNKNOWN_TOOL"
    } else if msg.contains("InvalidArgs:") {
        "INVALID_ARGS"
    } else if msg.contains("FileNotFound")
        || low.contains("does not exist")
        || low.contains("no such file")
        || low.contains("not found:")
    {
        "FILE_NOT_FOUND"
    } else if msg.contains("InvalidBBox") {
        "INVALID_BBOX"
    } else if msg.contains("EmptyFile")
        || low.contains("empty drawing")
        || low.contains("no drawable bounding box")
        || low.contains("no layouts found")
    {
        "EMPTY_DRAWING"
    } else if msg.contains("Unsupported extension")
        || msg.contains("UnsupportedTileFormat")
        || msg.contains("UnsupportedEPSG")
        || low.contains("unsupported")
    {
        "UNSUPPORTED_FORMAT"
    } else if msg.contains("ExpansionBudgetExceeded") || msg.contains("ResourceLimitExceeded") {
        "RESOURCE_LIMIT"
    } else if msg.contains("acadrust panicked") {
        "UPSTREAM_PANIC"
    } else if msg.contains("DwgReadError")
        || msg.contains("DxfReadError")
        || msg.contains("Invalid regex")
        || low.contains("parse")
    {
        "PARSE_ERROR"
    } else {
        "RUNTIME_ERROR"
    }
}

// ---------------------------------------------------------------------------
// 15 Consolidated High-Cohesion MCP Tool Implementations
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
fn inspect_single_layout_mcp_value(
    file: &str,
    layout: &str,
    no_rotate: bool,
    fields: Option<&str>,
    full: bool,
    max_texts: usize,
    include_entities: bool,
    include_occluded: bool,
    budget_tokens: Option<usize>,
    source_file: Option<&Path>,
    pack: &cad_plugin_api::RulePack,
) -> Result<Value, String> {
    let res = inspect_impl_with_opts(file, layout, !no_rotate, include_occluded)?;
    let mut val = format_inspect_obj_value(&res, fields, full, max_texts, include_entities);
    let wants_frames = match fields {
        None => true,
        Some(csv) => csv.split(',').any(|s| s.trim() == "frames"),
    };
    if wants_frames && res.visible_entities > 0 {
        if let Ok(frames_out) = detect_frames_rs(file, layout, !no_rotate) {
            if let Some(obj) = val.as_object_mut() {
                attach_frames_to_inspect_obj(obj, &frames_out);
            }
        }
    }
    let fields_set = v7_bridge::parse_fields_set(fields);
    if let Ok(cached) = load_cad_doc_cached(file) {
        let snap = val.clone();
        if let Some(obj) = val.as_object_mut() {
            v7_bridge::attach_inspect_native_enrichments(
                obj,
                &cached.doc,
                res.texts.len(),
                fields_set.as_ref(),
            );
            v7_bridge::attach_elicitation_and_context(
                obj,
                VerbKind::Inspect,
                &cached.doc,
                Some(&snap),
                None,
                source_file,
                pack,
                fields_set.as_ref(),
            );
        }
    }
    if let Some(bt) = budget_tokens {
        if let Some(obj) = val.as_object_mut() {
            crate::apply_inspect_token_budget(obj, bt, file);
        }
    }
    Ok(val)
}

fn resolve_catalog_dir_for_query(dir_str: &str) -> String {
    let p = Path::new(dir_str);
    if p.join("catalog_search.jsonl").is_file() || p.join("catalog.json").is_file() {
        return dir_str.to_string();
    }
    let nested = p.join(".cadpeek_catalog");
    if nested.join("catalog_search.jsonl").is_file() || nested.join("catalog.json").is_file() {
        return nested.to_string_lossy().into_owned();
    }
    dir_str.to_string()
}

fn list_block_instances_multi_layer_paged(
    file: &str,
    layout: &str,
    auto_rotate: bool,
    block_filter: Option<&str>,
    bbox: Option<[f64; 4]>,
    layers: &[String],
    offset: usize,
    limit: usize,
) -> Result<crate::scene_ir::BlockInstancesResult, String> {
    if layers.len() <= 1 {
        return list_block_instances_rs_paged(
            file,
            layout,
            auto_rotate,
            block_filter,
            bbox,
            layers.first().map(|s| s.as_str()),
            offset,
            limit,
        );
    }
    let mut res = list_block_instances_rs_opts(file, layout, auto_rotate, block_filter, bbox, None, 0)?;
    let wanted: HashSet<String> = layers.iter().map(|s| s.to_ascii_lowercase()).collect();
    res.instances
        .retain(|inst| wanted.contains(&inst.layer.to_ascii_lowercase()));
    res.total = res.instances.len();
    let slice_start = offset.min(res.total);
    let remain = res.total - slice_start;
    let cap = if limit == 0 { remain } else { limit.min(remain) };
    res.instances = res.instances.into_iter().skip(slice_start).take(cap).collect();
    res.offset = slice_start;
    res.returned = res.instances.len();
    let has_more = slice_start + res.returned < res.total;
    res.truncated = has_more;
    res.next_offset = if has_more { Some(slice_start + res.returned) } else { None };
    Ok(res)
}

fn tool_cad_inspect(args: &Value) -> Result<Value, String> {
    let file = req_str(args, "file")?;
    let layout = opt_str(args, "layout").unwrap_or("auto");
    let no_rotate = opt_bool(args, "no_rotate", false);
    let fields = opt_str(args, "fields");
    let full = opt_bool(args, "full", false);
    let max_texts = opt_usize(args, "max_texts", DEFAULT_INSPECT_MAX_TEXTS);
    let include_entities = opt_bool(args, "include_entities", false);
    let include_occluded = opt_bool(args, "include_occluded", false);
    let budget_tokens = args
        .get("budget_tokens")
        .and_then(|v| v.as_u64())
        .map(|n| n as usize)
        .filter(|&n| n > 0);
    let context_arg = v7_bridge::extract_mcp_context_arg(args)?;
    let save_context = opt_bool(args, "save_context", false);
    let (source_file, pack) =
        v7_bridge::resolve_rule_pack(Path::new(file), context_arg.as_deref(), save_context)?;

    if v7_bridge::is_dst_path(Path::new(file)) {
        let mut val = v7_bridge::inspect_dst_path(Path::new(file))?;
        if let Some(ctx_v) = v7_bridge::build_context_applied_json(source_file.as_deref(), &pack) {
            if let Some(obj) = val.as_object_mut() {
                obj.insert("context_applied".into(), ctx_v);
            }
        }
        return Ok(val);
    }

    if Path::new(file).is_dir() {
        let default_out = Path::new(file)
            .join(".cadpeek_catalog")
            .to_string_lossy()
            .into_owned();
        let out_dir = opt_str(args, "out")
            .or_else(|| opt_str(args, "out_dir"))
            .unwrap_or(&default_out);
        let recursive = opt_bool(args, "recursive", true);
        let max_files = args
            .get("max_files")
            .and_then(|v| v.as_u64())
            .map(|n| n as usize);
        let batch_res =
            batch_catalog_rs(file, out_dir, recursive, layout, !no_rotate, max_files)?;
        let mut val = serde_json::to_value(&batch_res)
            .map_err(|e| format!("Failed serializing batch catalog result: {e}"))?;
        v7_bridge::attach_directory_project_graph(&mut val, Path::new(file));
        if let Some(ctx_v) = v7_bridge::build_context_applied_json(source_file.as_deref(), &pack) {
            if let Some(obj) = val.as_object_mut() {
                obj.insert("context_applied".into(), ctx_v);
            }
        }
        return Ok(val);
    }

    if layout.eq_ignore_ascii_case("all") {
        let layout_names = list_target_layouts_for_all_file(file)?;
        let mut layouts_inspected = Vec::with_capacity(layout_names.len());
        for lay in &layout_names {
            let v = inspect_single_layout_mcp_value(
                file,
                lay,
                no_rotate,
                fields,
                full,
                max_texts,
                include_entities,
                include_occluded,
                budget_tokens,
                source_file.as_deref(),
                &pack,
            )?;
            layouts_inspected.push(v);
        }
        return Ok(json!({
            "ok": true,
            "multi_layout": true,
            "active_layout": "all",
            "layout_count": layouts_inspected.len(),
            "layouts_inspected": layouts_inspected,
        }));
    }

    inspect_single_layout_mcp_value(
        file,
        layout,
        no_rotate,
        fields,
        full,
        max_texts,
        include_entities,
        include_occluded,
        budget_tokens,
        source_file.as_deref(),
        &pack,
    )
}

fn tool_cad_search(args: &Value) -> Result<Value, String> {
    let file = req_str(args, "file")?;
    let pattern = req_str(args, "pattern")?;
    let is_regex = opt_bool(args, "regex", false);
    let layout = opt_str(args, "layout").unwrap_or("auto");
    let no_rotate = opt_bool(args, "no_rotate", false);
    let limit = opt_usize(args, "limit", DEFAULT_SEARCH_LIMIT).max(1);

    if Path::new(file).is_dir() {
        let cat_dir = resolve_catalog_dir_for_query(file);
        let out = search_dir_or_catalog_rs(&cat_dir, pattern, is_regex, layout, !no_rotate, limit)?;
        return serde_json::to_value(&out)
            .map_err(|e| format!("Failed serializing catalog search result: {e}"));
    }

    let out = search_file_rs(file, pattern, is_regex, layout, !no_rotate, limit)?;
    serde_json::to_value(&out).map_err(|e| format!("Failed serializing search result: {e}"))
}

fn tool_cad_match_symbol(args: &Value) -> Result<Value, String> {
    let file = req_str(args, "file")?;
    let layout = opt_str(args, "layout").unwrap_or("auto");
    let no_rotate = opt_bool(args, "no_rotate", false);
    let sample_bb = opt_bbox4(args, "like_bbox")?
        .or(opt_bbox4(args, "sample_bbox")?)
        .ok_or_else(|| "InvalidArgs: missing required bbox 'like_bbox' or 'sample_bbox'".to_string())?;
    let min_score = opt_f64(args, "min_score", 0.85);
    let allow_scale = opt_bool(args, "allow_scale", false);
    let allow_mirror = opt_bool(args, "allow_mirror", false);
    let limit = opt_usize(args, "limit", 200);
    let mut layers = opt_string_list(args, "layers");
    if layers.is_empty() {
        layers = opt_string_list(args, "layer");
    }
    let res = match_symbol_file_rs(
        file,
        [sample_bb.0, sample_bb.1, sample_bb.2, sample_bb.3],
        layout,
        !no_rotate,
        min_score,
        allow_scale,
        allow_mirror,
        &layers,
        limit,
    )?;
    serde_json::to_value(&res).map_err(|e| format!("Failed serializing symbol_match result: {e}"))
}

fn tool_cad_query(args: &Value) -> Result<Value, String> {
    let with_axes = opt_bool(args, "with_axes", false);
    let file = req_str(args, "file")?;
    let layout = opt_str(args, "layout").unwrap_or("auto");
    let no_rotate = opt_bool(args, "no_rotate", false);
    let context_arg = v7_bridge::extract_mcp_context_arg(args)?;
    let save_context = opt_bool(args, "save_context", false);
    let (source_file, pack) =
        v7_bridge::resolve_rule_pack(Path::new(file), context_arg.as_deref(), save_context)?;
    let has_like = args.get("like_bbox").is_some_and(|v| !v.is_null())
        || args.get("sample_bbox").is_some_and(|v| !v.is_null());
    let has_text = opt_str(args, "text").or_else(|| opt_str(args, "pattern")).is_some();
    let has_instances = opt_bool(args, "instances", false);
    let has_block = opt_str(args, "block_name").or_else(|| opt_str(args, "block")).is_some();
    if has_like && (has_text || has_instances || has_block) {
        return Err(
            "InvalidArgs: `like_bbox` cannot be combined with `text`, `instances`, or `block`"
                .to_string(),
        );
    }
    if has_instances && has_text {
        return Err(
            "InvalidArgs: `instances=true` cannot be combined with `text`; omit `instances` to filter entities by both `block` and `text`"
                .to_string(),
        );
    }
    let mut val = if has_like {
        tool_cad_match_symbol(args)?
    } else {
        tool_cad_query_inner(args)?
    };
    if !Path::new(file).is_dir() {
        if with_axes {
            attach_axis_locations_to_json(&mut val, file, layout, !no_rotate)?;
        }
        if let Ok(cached) = load_cad_doc_cached(file) {
            let snap = val.clone();
            if let Some(obj) = val.as_object_mut() {
                if has_instances {
                    v7_bridge::attach_query_instances_dynamic_blocks(obj, &cached.doc);
                }
                v7_bridge::attach_elicitation_and_context(
                    obj,
                    VerbKind::Query,
                    &cached.doc,
                    Some(&snap),
                    None,
                    source_file.as_deref(),
                    &pack,
                    None,
                );
            }
        }
    }
    Ok(val)
}

fn tool_cad_query_inner(args: &Value) -> Result<Value, String> {
    let file = req_str(args, "file")?;
    let layout = opt_str(args, "layout").unwrap_or("auto");
    let no_rotate = opt_bool(args, "no_rotate", false);
    let offset = opt_usize(args, "offset", 0);
    let limit = opt_usize(args, "limit", 200);
    let mut layers = opt_string_list(args, "layers");
    if layers.is_empty() {
        layers = opt_string_list(args, "layer");
    }
    let block_name = opt_str(args, "block_name").or_else(|| opt_str(args, "block"));
    let mut types = opt_string_list(args, "types");
    if types.is_empty() {
        types = opt_string_list(args, "type");
    }
    if types.is_empty() {
        types = opt_string_list(args, "entity_types");
    }
    if types.is_empty() {
        types = opt_string_list(args, "entity_type");
    }
    let include_occluded = opt_bool(args, "include_occluded", false);

    if let Some(pattern) = opt_str(args, "text").or_else(|| opt_str(args, "pattern")) {
        let is_regex = opt_bool(args, "regex", false);
        let include_points = opt_bool(args, "include_points", false);
        let eff_limit = if limit == 0 { 0 } else { limit.max(1) };
        if Path::new(file).is_dir() {
            if block_name.is_some() || !layers.is_empty() || !types.is_empty() {
                return Err(
                    "InvalidArgs: directory catalog text search does not accept `block`, `layer`, or `type`"
                        .to_string(),
                );
            }
            let cat_dir = resolve_catalog_dir_for_query(file);
            let out = search_dir_or_catalog_rs(
                &cat_dir,
                pattern,
                is_regex,
                layout,
                !no_rotate,
                eff_limit.max(1),
            )?;
            return serde_json::to_value(&out)
                .map_err(|e| format!("Failed serializing catalog search result: {e}"));
        }
        // Unified NormalizedScene pipeline for ALL `cad_query(text=...)` calls (`P1-7`, `P1-10`, `BOMB-4`, `BOMB-10`):
        // identical `SceneEntityOut` element schema with or without `block`, honoring `include_occluded`.
        if layout.eq_ignore_ascii_case("all") {
            let layout_names = list_target_layouts_for_all_file(file)?;
            let mut all_items = Vec::new();
            for lay in &layout_names {
                let bbox = resolve_bbox_or_norm_cached_opts(args, file, lay, !no_rotate, true)?
                    .map(|(x0, y0, x1, y1)| [x0, y0, x1, y1]);
                let res = query_scene_entities_rs_with_text_paged_opts(
                    file,
                    lay,
                    !no_rotate,
                    bbox,
                    &layers,
                    &types,
                    block_name,
                    Some((pattern, is_regex)),
                    include_points,
                    include_occluded,
                    0,
                    0,
                )?;
                for it in &res.entities {
                    if let Ok(mut iv) = serde_json::to_value(it) {
                        if let Some(im) = iv.as_object_mut() {
                            im.insert("layout".into(), json!(res.active_layout));
                        }
                        all_items.push(iv);
                    }
                }
            }
            let total = all_items.len();
            let slice_start = offset.min(total);
            let cap = if eff_limit == 0 { total - slice_start } else { eff_limit };
            let items: Vec<Value> = all_items.into_iter().skip(slice_start).take(cap).collect();
            let returned = items.len();
            let truncated = slice_start + returned < total;
            let next_offset = if truncated { Some(slice_start + returned) } else { None };
            return Ok(json!({
                "ok": true,
                "multi_layout": true,
                "active_layout": "all",
                "layout_count": layout_names.len(),
                "query": pattern,
                "hit_count": total,
                "returned_hits": returned,
                "total": total,
                "offset": slice_start,
                "returned": returned,
                "truncated": truncated,
                "next_offset": next_offset,
                "hits": items,
                "entities": items,
            }));
        }
        let bbox = resolve_bbox_or_norm_cached_opts(args, file, layout, !no_rotate, true)?
            .map(|(x0, y0, x1, y1)| [x0, y0, x1, y1]);
        let res = query_scene_entities_rs_with_text_paged_opts(
            file,
            layout,
            !no_rotate,
            bbox,
            &layers,
            &types,
            block_name,
            Some((pattern, is_regex)),
            include_points,
            include_occluded,
            offset,
            eff_limit,
        )?;
        let mut val = serde_json::to_value(&res)
            .map_err(|e| format!("Failed serializing query result: {e}"))?;
        if let Some(obj) = val.as_object_mut() {
            obj.insert("query".into(), json!(pattern));
            obj.insert("hit_count".into(), json!(res.total));
            obj.insert("returned_hits".into(), json!(res.returned));
            let ents_clone = obj.get("entities").cloned().unwrap_or_else(|| json!([]));
            obj.insert("hits".into(), ents_clone);
        }
        return Ok(val);
    }

    let include_points = opt_bool(args, "include_points", false);
    let is_instances = opt_bool(args, "instances", false);

    if layout.eq_ignore_ascii_case("all") {
        let layout_names = list_target_layouts_for_all_file(file)?;
        let mut all_items = Vec::new();
        for lay in &layout_names {
            let bbox = resolve_bbox_or_norm_cached_opts(args, file, lay, !no_rotate, true)?
                .map(|(x0, y0, x1, y1)| [x0, y0, x1, y1]);
            if is_instances {
                let res = list_block_instances_multi_layer_paged(
                    file,
                    lay,
                    !no_rotate,
                    block_name,
                    bbox,
                    &layers,
                    0,
                    0,
                )?;
                for it in &res.instances {
                    if let Ok(mut iv) = serde_json::to_value(it) {
                        if let Some(im) = iv.as_object_mut() {
                            im.insert("layout".into(), json!(res.active_layout));
                        }
                        all_items.push(iv);
                    }
                }
            } else {
                let res = query_scene_entities_rs_with_text_paged_opts(
                    file,
                    lay,
                    !no_rotate,
                    bbox,
                    &layers,
                    &types,
                    block_name,
                    None,
                    include_points,
                    include_occluded,
                    0,
                    0,
                )?;
                for it in &res.entities {
                    if let Ok(mut iv) = serde_json::to_value(it) {
                        if let Some(im) = iv.as_object_mut() {
                            im.insert("layout".into(), json!(res.active_layout));
                        }
                        all_items.push(iv);
                    }
                }
            }
        }
        let total_matched = all_items.len();
        let slice_start = offset.min(total_matched);
        let remain = total_matched - slice_start;
        let cap = if limit == 0 { remain } else { limit.min(remain) };
        let merged_items: Vec<Value> = all_items.into_iter().skip(slice_start).take(cap).collect();
        let returned = merged_items.len();
        let truncated = slice_start + returned < total_matched;
        let next_offset = if truncated { Some(slice_start + returned) } else { None };
        return Ok(if is_instances {
            json!({
                "ok": true,
                "multi_layout": true,
                "active_layout": "all",
                "layout_count": layout_names.len(),
                "total": total_matched,
                "offset": slice_start,
                "returned": returned,
                "truncated": truncated,
                "next_offset": next_offset,
                "instances": merged_items,
            })
        } else {
            json!({
                "ok": true,
                "multi_layout": true,
                "active_layout": "all",
                "layout_count": layout_names.len(),
                "total": total_matched,
                "offset": slice_start,
                "returned": returned,
                "truncated": truncated,
                "next_offset": next_offset,
                "entities": merged_items,
            })
        });
    }

    // Resolve `--norm` in `query`'s OWN target layout (`layout`, which maps `"auto"` via
    // `resolve_active_layout`), NEVER `resolve_measure_layout_with_reason` (`P0-3`, `BOMB-2`).
    let bbox = resolve_bbox_or_norm_cached_opts(args, file, layout, !no_rotate, true)?
        .map(|(x0, y0, x1, y1)| [x0, y0, x1, y1]);

    if is_instances {
        let res = list_block_instances_multi_layer_paged(
            file,
            layout,
            !no_rotate,
            block_name,
            bbox,
            &layers,
            offset,
            limit,
        )?;
        return serde_json::to_value(&res)
            .map_err(|e| format!("Failed serializing block instances result: {e}"));
    }

    let res = query_scene_entities_rs_with_text_paged_opts(
        file,
        layout,
        !no_rotate,
        bbox,
        &layers,
        &types,
        block_name,
        None,
        include_points,
        include_occluded,
        offset,
        limit,
    )?;
    serde_json::to_value(&res).map_err(|e| format!("Failed serializing query result: {e}"))
}

fn csv_escape(s: &str) -> String {
    if s.contains(',') || s.contains('"') || s.contains('\n') {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s.to_string()
    }
}

fn run_stats_or_instances_tool(
    args: &Value,
    default_limit: usize,
) -> Result<Value, String> {
    let file = req_str(args, "file")?;
    let layout = opt_str(args, "layout").unwrap_or("auto");
    let no_rotate = opt_bool(args, "no_rotate", false);
    let mut layers = opt_string_list(args, "layers");
    if layers.is_empty() {
        layers = opt_string_list(args, "layer");
    }
    let layer_csv = (!layers.is_empty()).then(|| layers.join(","));
    let instances = opt_bool(args, "instances", false);
    let block_filter = opt_str(args, "block").or_else(|| opt_str(args, "block_filter"));
    let offset = opt_usize(args, "offset", 0);
    let limit = opt_usize(args, "limit", default_limit);
    let unit = opt_str(args, "unit");
    let scale = args.get("scale").and_then(|v| v.as_f64());
    let csv_dir = opt_str(args, "csv_dir");
    let include_nonplot_layers = opt_bool(args, "include_nonplot_layers", false);
    let include_occluded = opt_bool(args, "include_occluded", false);
    let gap_tol = args.get("gap_tol").and_then(|v| v.as_f64());

    if layout.eq_ignore_ascii_case("all") {
        let layout_names = list_target_layouts_for_all_file(file)?;
        if instances {
            let mut all_instances = Vec::new();
            for lay in &layout_names {
                let bbox = resolve_bbox_or_norm_cached_opts(args, file, lay, !no_rotate, true)?;
                let bb = bbox.map(|(x0, y0, x1, y1)| [x0, y0, x1, y1]);
                let res = list_block_instances_multi_layer_paged(
                    file,
                    lay,
                    !no_rotate,
                    block_filter,
                    bb,
                    &layers,
                    0,
                    0,
                )?;
                for it in &res.instances {
                    if let Ok(mut iv) = serde_json::to_value(it) {
                        if let Some(im) = iv.as_object_mut() {
                            im.insert("layout".into(), json!(res.active_layout));
                        }
                        all_instances.push(iv);
                    }
                }
            }
            let total = all_instances.len();
            let slice_start = offset.min(total);
            let remain = total - slice_start;
            let cap = if limit == 0 { remain } else { limit.min(remain) };
            let paged: Vec<Value> = all_instances.into_iter().skip(slice_start).take(cap).collect();
            let returned = paged.len();
            let truncated = slice_start + returned < total;
            let next_offset = if truncated { Some(slice_start + returned) } else { None };
            return Ok(json!({
                "ok": true,
                "multi_layout": true,
                "active_layout": "all",
                "layout_count": layout_names.len(),
                "total": total,
                "offset": slice_start,
                "returned": returned,
                "truncated": truncated,
                "next_offset": next_offset,
                "instances": paged,
            }));
        }
        let mut layouts_data = Vec::with_capacity(layout_names.len());
        let mut total_net_area: Option<f64> = Some(0.0);
        let mut total_linear_length = 0.0_f64;
        for lay in &layout_names {
            let bbox = resolve_bbox_or_norm_cached_opts(args, file, lay, !no_rotate, true)?;
            let res = crate::stats_impl_with_all_opts(
                file,
                lay,
                !no_rotate,
                layer_csv.as_deref(),
                bbox,
                unit,
                scale,
                include_nonplot_layers,
                gap_tol,
                include_occluded,
            )?;
            total_net_area = match (total_net_area, res.total_net_area) {
                (Some(acc), Some(v)) => Some(acc + v),
                _ => None,
            };
            total_linear_length += res.total_linear_length;
            layouts_data.push(serde_json::to_value(&res).unwrap_or_else(|_| json!({})));
        }
        return Ok(json!({
            "ok": true,
            "multi_layout": true,
            "active_layout": "all",
            "layout_count": layouts_data.len(),
            "total_net_area": total_net_area,
            "total_linear_length": total_linear_length,
            "layouts_data": layouts_data,
        }));
    }

    let norm_layout: String = if !instances && layout.eq_ignore_ascii_case("auto") {
        let cached = load_cad_doc_cached(file)?;
        let ls = crate::build_layer_states(&cached.doc);
        crate::resolve_measure_layout_with_reason(&cached.doc, layout, &ls)?.0
    } else {
        layout.to_string()
    };
    let bbox = resolve_bbox_or_norm_cached_opts(args, file, &norm_layout, !no_rotate, true)?;

    if instances {
        let bb = bbox.map(|(x0, y0, x1, y1)| [x0, y0, x1, y1]);
        let res = list_block_instances_multi_layer_paged(
            file,
            layout,
            !no_rotate,
            block_filter,
            bb,
            &layers,
            offset,
            limit,
        )?;
        return serde_json::to_value(&res)
            .map_err(|e| format!("Failed serializing stats instances: {e}"));
    }

    let res = crate::stats_impl_with_all_opts(
        file,
        layout,
        !no_rotate,
        layer_csv.as_deref(),
        bbox,
        unit,
        scale,
        include_nonplot_layers,
        gap_tol,
        include_occluded,
    )?;
    if let Some(dir) = csv_dir {
        let d = Path::new(dir);
        fs::create_dir_all(d).map_err(|e| format!("Failed creating csv_dir: {e}"))?;
        let mut b_csv = String::from("\u{feff}block,count,dynamic_count,layers\n");
        for b in &res.by_block {
            b_csv.push_str(&format!(
                "{},{},{},{}\n",
                csv_escape(&b.block),
                b.count,
                b.dynamic_count,
                csv_escape(&b.layers.join(";"))
            ));
        }
        fs::write(d.join("blocks.csv"), b_csv)
            .map_err(|e| format!("Failed writing blocks.csv: {e}"))?;

        let mut l_csv = String::from("\u{feff}layer,entity_count,total_length,closed_area\n");
        for l in &res.by_layer {
            l_csv.push_str(&format!(
                "{},{},{:.3},{:.3}\n",
                csv_escape(&l.layer),
                l.entity_count,
                l.total_length,
                l.closed_area
            ));
        }
        fs::write(d.join("layers.csv"), l_csv)
            .map_err(|e| format!("Failed writing layers.csv: {e}"))?;
    }

    let mut val = serde_json::to_value(&res)
        .map_err(|e| format!("Failed serializing stats result: {e}"))?;
    if let Some(obj) = val.as_object_mut() {
        obj.insert("ok".into(), Value::Bool(true));
    }
    Ok(val)
}

fn tool_cad_stats(args: &Value) -> Result<Value, String> {
    run_stats_or_instances_tool(args, 500)
}

fn tool_cad_loops(args: &Value) -> Result<Value, String> {
    let file = req_str(args, "file")?;
    let layout = opt_str(args, "layout").unwrap_or("auto");
    let no_rotate = opt_bool(args, "no_rotate", false);
    let mut layers = opt_string_list(args, "layers");
    if layers.is_empty() {
        layers = opt_string_list(args, "layer");
    }
    let min_area = opt_f64(args, "min_area", 0.0);
    let include_vertices = if args.get("no_vertices").and_then(|v| v.as_bool()).is_some() {
        !opt_bool(args, "no_vertices", false)
    } else {
        opt_bool(args, "include_vertices", true)
    };
    let limit = opt_usize(args, "limit", 200);
    let unit = opt_str(args, "unit");
    let scale = args.get("scale").and_then(|v| v.as_f64());
    let include_nonplot_layers = opt_bool(args, "include_nonplot_layers", false);
    let include_occluded = opt_bool(args, "include_occluded", false);
    let gap_tol = args.get("gap_tol").and_then(|v| v.as_f64());

    if layout.eq_ignore_ascii_case("all") {
        let layout_names = list_target_layouts_for_all_file(file)?;
        let mut layouts_data = Vec::with_capacity(layout_names.len());
        let mut total_net_area: Option<f64> = Some(0.0);
        for lay in &layout_names {
            let bbox = resolve_bbox_or_norm_cached_opts(args, file, lay, !no_rotate, true)?
                .map(|(x0, y0, x1, y1)| [x0, y0, x1, y1]);
            let res = crate::scene_ir::extract_closed_loops_rs_with_all_opts(
                file,
                lay,
                !no_rotate,
                &layers,
                bbox,
                min_area,
                include_vertices,
                limit,
                unit,
                scale,
                include_nonplot_layers,
                gap_tol,
                include_occluded,
            )?;
            total_net_area = match (total_net_area, res.total_net_area) {
                (Some(acc), Some(v)) => Some(acc + v),
                _ => None,
            };
            layouts_data.push(serde_json::to_value(&res).unwrap_or_else(|_| json!({})));
        }
        return Ok(json!({
            "ok": true,
            "multi_layout": true,
            "active_layout": "all",
            "layout_count": layouts_data.len(),
            "total_net_area": total_net_area,
            "layouts_data": layouts_data,
        }));
    }

    let norm_layout: String = if layout.eq_ignore_ascii_case("auto") {
        let cached = load_cad_doc_cached(file)?;
        let ls = crate::build_layer_states(&cached.doc);
        crate::resolve_measure_layout_with_reason(&cached.doc, layout, &ls)?.0
    } else {
        layout.to_string()
    };
    let bbox = resolve_bbox_or_norm_cached_opts(args, file, &norm_layout, !no_rotate, true)?
        .map(|(x0, y0, x1, y1)| [x0, y0, x1, y1]);

    let res = crate::scene_ir::extract_closed_loops_rs_with_all_opts(
        file,
        layout,
        !no_rotate,
        &layers,
        bbox,
        min_area,
        include_vertices,
        limit,
        unit,
        scale,
        include_nonplot_layers,
        gap_tol,
        include_occluded,
    )?;
    serde_json::to_value(&res).map_err(|e| format!("Failed serializing loops result: {e}"))
}

fn tool_cad_measure(args: &Value) -> Result<Value, String> {
    let file = req_str(args, "file")?;
    let context_arg = v7_bridge::extract_mcp_context_arg(args)?;
    let save_context = opt_bool(args, "save_context", false);
    let (source_file, pack) =
        v7_bridge::resolve_rule_pack(Path::new(file), context_arg.as_deref(), save_context)?;
    let explicit_unit = opt_str(args, "unit");
    let explicit_scale = args.get("scale").and_then(|v| v.as_f64());
    let (eff_unit, eff_scale, unit_from_context) =
        v7_bridge::resolve_measure_priors(explicit_unit, explicit_scale, &pack);

    let mut eff_args = args.clone();
    if let Some(m) = eff_args.as_object_mut() {
        if unit_from_context {
            if let Some(u) = eff_unit {
                m.insert("unit".into(), json!(u));
            }
        }
        if explicit_scale.is_none() {
            if let Some(s) = eff_scale {
                m.insert("scale".into(), json!(s));
            }
        }
    }

    let mut val = if opt_bool(&eff_args, "loops", false) {
        tool_cad_loops(&eff_args)?
    } else {
        run_stats_or_instances_tool(&eff_args, 200)?
    };

    if let Some(obj) = val.as_object_mut() {
        v7_bridge::mark_measure_context_verified(obj, unit_from_context);
        if unit_from_context {
            if let Some(arr) = obj.get_mut("layouts_data").and_then(Value::as_array_mut) {
                for item in arr.iter_mut() {
                    if let Some(lm) = item.as_object_mut() {
                        v7_bridge::mark_measure_context_verified(lm, true);
                    }
                }
            }
        }
        if let Ok(cached) = load_cad_doc_cached(file) {
            v7_bridge::attach_measure_native_enrichments(obj, &cached.doc);
            let snap = Value::Object(obj.clone());
            v7_bridge::attach_elicitation_and_context(
                obj,
                VerbKind::Measure,
                &cached.doc,
                Some(&snap),
                None,
                source_file.as_deref(),
                &pack,
                None,
            );
        }
    }
    Ok(val)
}

fn parse_revcloud_boxes_from_json(val: &Value) -> Vec<(f64, f64, f64, f64, [u8; 3])> {
    let mut out = Vec::new();
    let arr = match val.as_array() {
        Some(a) => a,
        None => match val.get("boxes").and_then(|v| v.as_array()) {
            Some(a) => a,
            None => return out,
        },
    };
    for item in arr {
        if let Some(nums) = item.as_array() {
            if nums.len() >= 4 {
                if let (Some(x0), Some(y0), Some(x1), Some(y1)) = (
                    nums[0].as_f64(),
                    nums[1].as_f64(),
                    nums[2].as_f64(),
                    nums[3].as_f64(),
                ) {
                    if x0.is_finite() && y0.is_finite() && x1.is_finite() && y1.is_finite() {
                        out.push((x0, y0, x1, y1, [220, 40, 40]));
                    }
                }
            }
        } else if let Some(obj) = item.as_object() {
            if let Some(bb) = obj.get("bbox").and_then(|v| v.as_array()) {
                if bb.len() >= 4 {
                    if let (Some(x0), Some(y0), Some(x1), Some(y1)) = (
                        bb[0].as_f64(),
                        bb[1].as_f64(),
                        bb[2].as_f64(),
                        bb[3].as_f64(),
                    ) {
                        if x0.is_finite() && y0.is_finite() && x1.is_finite() && y1.is_finite() {
                            let color = obj
                                .get("color")
                                .and_then(|c| c.as_array())
                                .filter(|c| c.len() >= 3)
                                .map(|c| {
                                    [
                                        c[0].as_u64().unwrap_or(220).min(255) as u8,
                                        c[1].as_u64().unwrap_or(40).min(255) as u8,
                                        c[2].as_u64().unwrap_or(40).min(255) as u8,
                                    ]
                                })
                                .unwrap_or([220, 40, 40]);
                            out.push((x0, y0, x1, y1, color));
                        }
                    }
                }
            }
        }
    }
    out
}

fn tool_cad_crop(args: &Value) -> Result<(Value, Option<Vec<u8>>), String> {
    let file = req_str(args, "file")?;
    let out = req_str(args, "out")?;
    let layout = opt_str(args, "layout").unwrap_or("auto");
    let no_rotate = opt_bool(args, "no_rotate", false);
    let theme = opt_str(args, "theme").unwrap_or("color");
    let max_px = opt_u32(args, "max_px", 1200).clamp(8, 4096);
    let max_kb = opt_usize(args, "max_kb", 100);
    let ctb = opt_str(args, "ctb");
    let font = opt_str(args, "font");
    let shx_dir = opt_str(args, "shx_dir");
    let grid = opt_bool(args, "grid", false);
    let split_frames = opt_bool(args, "split_frames", false);
    let labels_json = opt_str(args, "labels_json");
    let return_base64 = opt_bool(args, "return_base64", false);

    if split_frames {
        let res = split_frames_export_with_shx_rs(
            file,
            out,
            layout,
            !no_rotate,
            theme,
            max_px,
            max_kb,
            false,
            ctb,
            font,
            grid,
            shx_dir,
        )?;
        let val = serde_json::to_value(&res)
            .map_err(|e| format!("Failed serializing split-frames result: {e}"))?;
        return Ok((val, None));
    }

    let resolved_bbox = resolve_bbox_or_norm_cached(args, file, layout, !no_rotate)?;

    let mut revclouds: Vec<(f64, f64, f64, f64, [u8; 3])> = Vec::new();
    let mut labels_out_path: Option<&str> = None;
    if let Some(lj) = labels_json {
        if lj.starts_with('[') || lj.starts_with('{') {
            if let Ok(parsed) = serde_json::from_str::<Value>(lj) {
                revclouds = parse_revcloud_boxes_from_json(&parsed);
            }
        } else {
            let p = Path::new(lj);
            if p.is_file() {
                if let Ok(raw) = fs::read_to_string(p) {
                    if let Ok(parsed) = serde_json::from_str::<Value>(&raw) {
                        revclouds = parse_revcloud_boxes_from_json(&parsed);
                    }
                }
            }
            if revclouds.is_empty() {
                labels_out_path = Some(lj);
            }
        }
    }

    let mut layers = opt_string_list(args, "layers");
    if layers.is_empty() {
        layers = opt_string_list(args, "layer");
    }
    let layers_opt = (!layers.is_empty()).then_some(layers.as_slice());
    let outcome = render_file_with_layers(
        file,
        out,
        layout,
        !no_rotate,
        theme,
        resolved_bbox,
        max_px,
        max_kb,
        font,
        ctb,
        grid,
        &revclouds,
        shx_dir,
        layers_opt,
    )?;

    let mut val = serde_json::to_value(&outcome)
        .map_err(|e| format!("Failed serializing render result: {e}"))?;

    if let Some(lp) = labels_out_path {
        let lo = export_labels_json_rs(
            file,
            lp,
            layout,
            !no_rotate,
            resolved_bbox,
            outcome.width,
            outcome.height,
            outcome.bbox,
        )?;
        if let Some(obj) = val.as_object_mut() {
            obj.insert(
                "labels_json".into(),
                json!({
                    "out_json_path": lo.out_json_path,
                    "label_count": lo.label_count,
                    "image_width": lo.image_width,
                    "image_height": lo.image_height,
                }),
            );
            obj.insert("labels_count".into(), json!(lo.label_count));
        }
    }

    let img_bytes = if return_base64 {
        let bytes = fs::read(&outcome.out_path)
            .map_err(|e| format!("Failed reading rendered JPEG '{}': {e}", outcome.out_path))?;
        Some(bytes)
    } else {
        None
    };

    Ok((val, img_bytes))
}

fn tool_cad_svg(args: &Value) -> Result<Value, String> {
    let file = req_str(args, "file")?;
    let out = req_str(args, "out")?;
    let layout = opt_str(args, "layout").unwrap_or("auto");
    let no_rotate = opt_bool(args, "no_rotate", false);
    let theme = opt_str(args, "theme").unwrap_or("color");
    let max_px = opt_u32(args, "max_px", 1600).clamp(8, 4096);
    let ctb = opt_str(args, "ctb");
    let resolved_bbox = resolve_bbox_or_norm_cached(args, file, layout, !no_rotate)?;
    let mut layers = opt_string_list(args, "layers");
    if layers.is_empty() {
        layers = opt_string_list(args, "layer");
    }
    let layers_opt = (!layers.is_empty()).then_some(layers.as_slice());

    let res = export_svg_with_layers(
        file,
        out,
        layout,
        !no_rotate,
        theme,
        resolved_bbox,
        max_px,
        ctb,
        layers_opt,
    )?;
    serde_json::to_value(&res).map_err(|e| format!("Failed serializing SVG result: {e}"))
}

fn tool_cad_pdf(args: &Value) -> Result<Value, String> {
    let file = req_str(args, "file")?;
    let out = req_str(args, "out")?;
    let layout = opt_str(args, "layout").unwrap_or("auto");
    let no_rotate = opt_bool(args, "no_rotate", false);
    let theme = opt_str(args, "theme").unwrap_or("color");
    let ctb = opt_str(args, "ctb");
    let grid = opt_bool(args, "grid", false);
    let font = opt_str(args, "font");
    let split_frames = opt_bool(args, "split_frames", false);
    let mut layers = opt_string_list(args, "layers");
    if layers.is_empty() {
        layers = opt_string_list(args, "layer");
    }
    let layers_opt = (!layers.is_empty()).then_some(layers.as_slice());

    if split_frames {
        let res = split_frames_export_rs(
            file, out, layout, !no_rotate, theme, 1200, 150, true, ctb, font, grid,
        )?;
        return serde_json::to_value(&res)
            .map_err(|e| format!("Failed serializing split-frames PDF result: {e}"));
    }

    let bbox = resolve_bbox_or_norm_cached_opts(args, file, layout, !no_rotate, true)?;
    let res = export_pdf_impl_with_layers(
        file, out, layout, !no_rotate, theme, bbox, font, ctb, grid, layers_opt,
    )?;
    serde_json::to_value(&res).map_err(|e| format!("Failed serializing PDF result: {e}"))
}

fn tool_cad_render(args: &Value) -> Result<(Value, Option<Vec<u8>>), String> {
    let file = req_str(args, "file")?;
    let context_arg = v7_bridge::extract_mcp_context_arg(args)?;
    let save_context = opt_bool(args, "save_context", false);
    let (source_file, pack) =
        v7_bridge::resolve_rule_pack(Path::new(file), context_arg.as_deref(), save_context)?;

    let (mut val, img_bytes) = if opt_bool(args, "tiles", false) {
        let out_dir = opt_str(args, "out")
            .or_else(|| opt_str(args, "out_dir"))
            .ok_or_else(|| "InvalidArgs: missing required string argument 'out'".to_string())?;
        (run_tile_tool_with_out(args, out_dir)?, None)
    } else if opt_str(args, "export_cad_dir").is_some() {
        (tool_cad_frames(args)?, None)
    } else {
        let out = req_str(args, "out")?;
        let ext = Path::new(out)
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase());
        match ext.as_deref() {
            Some("pdf") => (tool_cad_pdf(args)?, None),
            Some("svg") => (tool_cad_svg(args)?, None),
            _ => tool_cad_crop(args)?,
        }
    };

    if let Ok(cached) = load_cad_doc_cached(file) {
        let snap = val.clone();
        if let Some(obj) = val.as_object_mut() {
            v7_bridge::attach_elicitation_and_context(
                obj,
                VerbKind::Render,
                &cached.doc,
                Some(&snap),
                None,
                source_file.as_deref(),
                &pack,
                None,
            );
        }
    }
    Ok((val, img_bytes))
}

fn tool_cad_frames(args: &Value) -> Result<Value, String> {
    let file = req_str(args, "file")?;
    let layout = opt_str(args, "layout").unwrap_or("auto");
    let no_rotate = opt_bool(args, "no_rotate", false);
    let export_dir = opt_str(args, "export_dir");
    let export_pdf = opt_str(args, "export_pdf");
    let export_cad_dir = opt_str(args, "export_cad_dir");
    let cad_format = opt_str(args, "cad_format").unwrap_or("dwg");
    let theme = opt_str(args, "theme").unwrap_or("color");
    let max_px = opt_u32(args, "max_px", 980);
    let max_kb = opt_usize(args, "max_kb", 98);

    if export_dir.is_none() && export_pdf.is_none() && export_cad_dir.is_none() {
        let res = detect_frames_rs(file, layout, !no_rotate)?;
        serde_json::to_value(&res).map_err(|e| format!("Failed serializing frames result: {e}"))
    } else {
        let res = export_frames_unified_with_cad_rs(
            file,
            layout,
            !no_rotate,
            export_dir,
            export_pdf,
            export_cad_dir,
            cad_format,
            theme,
            max_px,
            max_kb,
            None,
            None,
            false,
        )?;
        serde_json::to_value(&res).map_err(|e| format!("Failed serializing frames export: {e}"))
    }
}

fn tool_cad_batch(args: &Value) -> Result<Value, String> {
    let input_dir = req_str(args, "input_dir")?;
    let out_dir = req_str(args, "out_dir")?;
    let recursive = opt_bool(args, "recursive", true);
    let layout = opt_str(args, "layout").unwrap_or("auto");
    let no_rotate = opt_bool(args, "no_rotate", false);
    let max_files = args
        .get("max_files")
        .and_then(|v| v.as_u64())
        .map(|n| n as usize);
    let query = opt_str(args, "query");
    let is_regex = opt_bool(args, "regex", false);
    let limit = opt_usize(args, "limit", 50).max(1);

    let batch_res = batch_catalog_rs(input_dir, out_dir, recursive, layout, !no_rotate, max_files)?;
    if let Some(q) = query {
        let search_res = search_catalog_rs(out_dir, q, is_regex, limit)?;
        Ok(json!({
            "ok": true,
            "batch": batch_res,
            "search": search_res
        }))
    } else {
        serde_json::to_value(&batch_res)
            .map_err(|e| format!("Failed serializing batch catalog result: {e}"))
    }
}

fn tool_cad_audit(args: &Value) -> Result<Value, String> {
    let file = req_str(args, "file")?;
    let layout = opt_str(args, "layout").unwrap_or("auto");
    let no_rotate = opt_bool(args, "no_rotate", false);
    let raw_domain = opt_str(args, "domain").unwrap_or("core");
    let with_axes = opt_bool(args, "with_axes", false);
    let max_anomalies = opt_usize(args, "max_anomalies", DEFAULT_AUDIT_MAX_ANOMALIES).max(1);
    let gap_tol = args.get("gap_tol").and_then(|v| v.as_f64());
    let standards = opt_str(args, "standards");
    let layer_state = opt_str(args, "layer_state");
    let lisp_expr = opt_str(args, "lisp");
    let context_arg = v7_bridge::extract_mcp_context_arg(args)?;
    let save_context = opt_bool(args, "save_context", false);
    let (source_file, pack) =
        v7_bridge::resolve_rule_pack(Path::new(file), context_arg.as_deref(), save_context)?;

    if Path::new(file).is_dir() || v7_bridge::is_dst_path(Path::new(file)) {
        let mut val = v7_bridge::audit_project_graph_path(Path::new(file))?;
        if let Some(ctx_v) = v7_bridge::build_context_applied_json(source_file.as_deref(), &pack) {
            if let Some(obj) = val.as_object_mut() {
                obj.insert("context_applied".into(), ctx_v);
            }
        }
        return Ok(val);
    }

    let domain = v7_bridge::resolve_audit_domain(raw_domain, &pack);
    let mut layers = opt_string_list(args, "layers");
    if layers.is_empty() {
        layers = opt_string_list(args, "layer");
    }

    if layout.eq_ignore_ascii_case("all") {
        let layout_names = list_target_layouts_for_all_file(file)?;
        let mut layouts_data = Vec::with_capacity(layout_names.len());
        let mut total_dims = 0usize;
        let mut total_anomalies = 0usize;
        for lay in &layout_names {
            let bbox_filter = resolve_bbox_or_norm_cached_opts(args, file, lay, !no_rotate, true)?
                .map(|(x0, y0, x1, y1)| [x0, y0, x1, y1]);
            let res =
                audit_impl_opts_with_gap_tol(file, lay, !no_rotate, bbox_filter, &layers, gap_tol)?;
            let health = compute_health_filtered_rs(file, lay, !no_rotate, bbox_filter, &layers)?;
            let health_val = serde_json::to_value(&health)
                .map_err(|e| format!("Failed serializing health result: {e}"))?;
            total_dims += res.total_dims;
            total_anomalies += res.dim_anomalies.len();
            let mut val = serde_json::to_value(&res)
                .map_err(|e| format!("Failed serializing audit result: {e}"))?;
            if let Some(obj) = val.as_object_mut() {
                let (dim_anomalies_total, dim_anomalies_truncated) =
                    truncate_json_array(obj.get_mut("dim_anomalies"), max_anomalies);
                obj.insert("dim_anomalies_total".into(), json!(dim_anomalies_total));
                obj.insert(
                    "dim_anomalies_truncated".into(),
                    json!(dim_anomalies_truncated),
                );
                obj.insert("domain".into(), json!(domain));
                obj.insert("health".into(), health_val);
                enrich_audit_json_with_domain_filtered(
                    obj, file, lay, !no_rotate, domain, bbox_filter, &layers,
                )?;
            }
            if with_axes {
                attach_axis_locations_to_json(&mut val, file, lay, !no_rotate)?;
            }
            layouts_data.push(val);
        }
        let mut out_val = json!({
            "ok": true,
            "multi_layout": true,
            "active_layout": "all",
            "layout_count": layouts_data.len(),
            "domain": domain,
            "total_dims": total_dims,
            "dim_anomalies_total": total_anomalies,
            "layouts_data": layouts_data,
        });
        if let Ok(cached) = load_cad_doc_cached(file) {
            let snap = out_val.clone();
            if let Some(obj) = out_val.as_object_mut() {
                v7_bridge::attach_audit_native_enrichments(
                    obj,
                    &cached.doc,
                    standards,
                    layer_state,
                    lisp_expr,
                )?;
                v7_bridge::attach_elicitation_and_context(
                    obj,
                    VerbKind::Audit,
                    &cached.doc,
                    Some(&snap),
                    None,
                    source_file.as_deref(),
                    &pack,
                    None,
                );
            }
        }
        return Ok(out_val);
    }

    let norm_layout: String = if layout.eq_ignore_ascii_case("auto") {
        let cached = load_cad_doc_cached(file)?;
        let ls = crate::build_layer_states(&cached.doc);
        crate::resolve_measure_layout_with_reason(&cached.doc, layout, &ls)?.0
    } else {
        layout.to_string()
    };
    let bbox_filter = resolve_bbox_or_norm_cached_opts(args, file, &norm_layout, !no_rotate, true)?
        .map(|(x0, y0, x1, y1)| [x0, y0, x1, y1]);

    let res =
        audit_impl_opts_with_gap_tol(file, layout, !no_rotate, bbox_filter, &layers, gap_tol)?;
    let eff_audit_layout = res.active_layout.as_str();
    let health =
        compute_health_filtered_rs(file, eff_audit_layout, !no_rotate, bbox_filter, &layers)?;
    let health_val = serde_json::to_value(&health)
        .map_err(|e| format!("Failed serializing health result: {e}"))?;

    let mut val = serde_json::to_value(&res)
        .map_err(|e| format!("Failed serializing audit result: {e}"))?;
    if let Some(obj) = val.as_object_mut() {
        let (dim_anomalies_total, dim_anomalies_truncated) =
            truncate_json_array(obj.get_mut("dim_anomalies"), max_anomalies);
        obj.insert("dim_anomalies_total".into(), json!(dim_anomalies_total));
        obj.insert(
            "dim_anomalies_truncated".into(),
            json!(dim_anomalies_truncated),
        );
        obj.insert("domain".into(), json!(domain));
        obj.insert("health".into(), health_val);
        enrich_audit_json_with_domain_filtered(
            obj,
            file,
            eff_audit_layout,
            !no_rotate,
            domain,
            bbox_filter,
            &layers,
        )?;
        let cached = load_cad_doc_cached(file)?;
        v7_bridge::attach_audit_native_enrichments(
            obj,
            &cached.doc,
            standards,
            layer_state,
            lisp_expr,
        )?;
        let snap = Value::Object(obj.clone());
        v7_bridge::attach_elicitation_and_context(
            obj,
            VerbKind::Audit,
            &cached.doc,
            Some(&snap),
            None,
            source_file.as_deref(),
            &pack,
            None,
        );
    }
    if with_axes {
        attach_axis_locations_to_json(&mut val, file, eff_audit_layout, !no_rotate)?;
    }
    Ok(val)
}

fn tool_cad_axes(args: &Value) -> Result<Value, String> {
    let file = req_str(args, "file")?;
    let layout = opt_str(args, "layout").unwrap_or("auto");
    let no_rotate = opt_bool(args, "no_rotate", false);
    let grid = aec::extract_axis_grid_rs(file, layout, !no_rotate)?;
    let mut val =
        serde_json::to_value(&grid).map_err(|e| format!("Failed serializing axis grid: {e}"))?;
    if let Some(pt) = args.get("locate").filter(|v| !v.is_null()) {
        let xy_opt = if let Some(s) = pt.as_str() {
            let parts: Vec<f64> = s
                .split(|c: char| c == ',' || c.is_whitespace())
                .filter(|x| !x.is_empty())
                .filter_map(|x| x.parse::<f64>().ok())
                .collect();
            (parts.len() == 2).then(|| (parts[0], parts[1]))
        } else if let Some(arr) = pt.as_array() {
            if arr.len() == 2 {
                match (arr[0].as_f64(), arr[1].as_f64()) {
                    (Some(x), Some(y)) => Some((x, y)),
                    _ => None,
                }
            } else {
                None
            }
        } else {
            None
        };
        if let Some((x, y)) = xy_opt {
            if let Some(loc) = grid.locate_point(x, y) {
                if let Some(obj) = val.as_object_mut() {
                    obj.insert("located".into(), serde_json::to_value(&loc).unwrap_or(json!(null)));
                }
            }
        }
    }
    Ok(val)
}

fn tool_cad_cross_check(args: &Value) -> Result<Value, String> {
    let file = req_str(args, "file")?;
    let layout = opt_str(args, "layout").unwrap_or("auto");
    let no_rotate = opt_bool(args, "no_rotate", false);
    let rep = aec::cross_check_schedule_rs(file, layout, !no_rotate)?;
    serde_json::to_value(&rep).map_err(|e| format!("Failed serializing cross_check result: {e}"))
}

fn tool_cad_overlay_check(args: &Value) -> Result<Value, String> {
    let files = opt_string_list(args, "files");
    if files.len() < 2 {
        return Err("InvalidArgs: 'files' must contain at least 2 CAD paths".to_string());
    }
    let layout = opt_str(args, "layout").unwrap_or("auto");
    let no_rotate = opt_bool(args, "no_rotate", false);
    let base_layers = opt_string_list(args, "base_layers");
    let other_layers = opt_string_list(args, "other_layers");
    let clash_tol = opt_f64(args, "clash_tol", 0.0);
    let limit = opt_usize(args, "limit", 200);
    let rep = aec::overlay_check_rs(
        &files,
        layout,
        !no_rotate,
        &base_layers,
        &other_layers,
        clash_tol,
        limit,
    )?;
    serde_json::to_value(&rep).map_err(|e| format!("Failed serializing overlay_check result: {e}"))
}

fn tool_cad_pmi(args: &Value) -> Result<Value, String> {
    let file = req_str(args, "file")?;
    let layout = opt_str(args, "layout").unwrap_or("auto");
    let no_rotate = opt_bool(args, "no_rotate", false);
    let rep = mcad::extract_pmi_rs(file, layout, !no_rotate)?;
    serde_json::to_value(&rep).map_err(|e| format!("Failed serializing pmi result: {e}"))
}

fn tool_cad_diff(args: &Value) -> Result<Value, String> {
    let file_a = req_str(args, "file_a")?;
    let file_b = req_str(args, "file_b")?;
    let layout = opt_str(args, "layout").unwrap_or("auto");
    let no_rotate = opt_bool(args, "no_rotate", false);
    let tol = args
        .get("tol")
        .and_then(|v| v.as_f64())
        .filter(|v| v.is_finite() && *v > 0.0);
    let auto_align = opt_bool(args, "auto_align", false);
    let with_axes = opt_bool(args, "with_axes", false);
    let out = opt_str(args, "out");
    let out_is_pdf = out
        .and_then(|p| Path::new(p).extension().and_then(|e| e.to_str()))
        .map(|e| e.eq_ignore_ascii_case("pdf"))
        .unwrap_or(false);
    let jpg = opt_str(args, "jpg").or_else(|| if !out_is_pdf { out } else { None });
    let pdf = opt_str(args, "pdf").or_else(|| if out_is_pdf { out } else { None });
    let theme = opt_str(args, "theme").unwrap_or("color");

    let res = diff_impl_opts_with_theme(
        file_a,
        file_b,
        layout,
        !no_rotate,
        tol,
        pdf,
        jpg,
        auto_align,
        theme,
    )?;
    let mut val =
        serde_json::to_value(&res).map_err(|e| format!("Failed serializing diff result: {e}"))?;
    if with_axes {
        attach_axis_locations_to_json(&mut val, file_b, layout, !no_rotate)?;
    }
    Ok(val)
}

fn run_tile_tool_with_out(args: &Value, out_dir: &str) -> Result<Value, String> {
    let file = req_str(args, "file")?;
    let layout = opt_str(args, "layout").unwrap_or("auto");
    let no_rotate = opt_bool(args, "no_rotate", false);
    let theme = opt_str(args, "theme").unwrap_or("color");
    let min_zoom = opt_u32(args, "min_zoom", 0);
    let max_zoom = opt_u32(args, "max_zoom", 4);
    let tile_size = opt_u32(args, "tile_size", 256);
    let format = opt_str(args, "format").unwrap_or("png");
    let epsg = args
        .get("epsg")
        .and_then(|v| v.as_u64())
        .and_then(|n| u32::try_from(n).ok());
    let mut gcps: Vec<GcpPoint> = Vec::new();
    if let Some(gcp_val) = args.get("gcp").or_else(|| args.get("gcps")) {
        if let Some(arr) = gcp_val.as_array() {
            for item in arr {
                if let Some(s) = item.as_str() {
                    gcps.push(parse_gcp_arg(s)?);
                } else if let Some(nums) = item.as_array() {
                    if nums.len() == 4 {
                        let vals: Option<Vec<f64>> = nums.iter().map(|n| n.as_f64()).collect();
                        let v = vals.ok_or_else(|| "InvalidGCP: expected 4 numbers".to_string())?;
                        gcps.push(parse_gcp_arg(&format!("{},{},{},{}", v[0], v[1], v[2], v[3]))?);
                    }
                }
            }
        }
    }
    let ctb = opt_str(args, "ctb");
    let font = opt_str(args, "font");
    let shx_dir = opt_str(args, "shx_dir");
    let mut layers = opt_string_list(args, "layers");
    if layers.is_empty() {
        layers = opt_string_list(args, "layer");
    }
    let layers_opt = (!layers.is_empty()).then_some(layers.as_slice());

    let res = generate_tiles_with_opts_and_layers_rs(
        file,
        out_dir,
        layout,
        !no_rotate,
        theme,
        min_zoom,
        max_zoom,
        tile_size,
        format,
        epsg,
        font,
        ctb,
        shx_dir,
        &gcps,
        layers_opt,
    )?;
    serde_json::to_value(&res).map_err(|e| format!("Failed serializing tile result: {e}"))
}

fn tool_cad_tile(args: &Value) -> Result<Value, String> {
    let out_dir = opt_str(args, "out_dir")
        .or_else(|| opt_str(args, "out"))
        .ok_or_else(|| "InvalidArgs: missing required string argument 'out_dir'".to_string())?;
    run_tile_tool_with_out(args, out_dir)
}

fn tool_cad_health(args: &Value) -> Result<Value, String> {
    let file = req_str(args, "file")?;
    let layout = opt_str(args, "layout").unwrap_or("auto");
    let no_rotate = opt_bool(args, "no_rotate", false);
    let res = compute_health_rs(file, layout, !no_rotate)?;
    serde_json::to_value(&res).map_err(|e| format!("Failed serializing health result: {e}"))
}

fn parse_annotations_value(val: &Value) -> Result<Vec<ReviewAnnotation>, String> {
    let arr_val = if val.is_array() {
        val.clone()
    } else if let Some(n) = val.get("notes").filter(|v| v.is_array()) {
        n.clone()
    } else if let Some(a) = val.get("annotations").filter(|v| v.is_array()) {
        a.clone()
    } else {
        return Err("InvalidArgs: expected JSON array or object with 'notes' array".to_string());
    };
    serde_json::from_value::<Vec<ReviewAnnotation>>(arr_val)
        .map_err(|e| format!("InvalidArgs: invalid review annotation schema: {e}"))
}

fn tool_cad_annotate(args: &Value) -> Result<Value, String> {
    let file = req_str(args, "file")?;
    let out = req_str(args, "out")?;
    let layout = opt_str(args, "layout").unwrap_or("auto");
    let no_rotate = opt_bool(args, "no_rotate", false);
    let include_audit = opt_bool(args, "include_audit", false);
    let allow_lossy_dwg = opt_bool(args, "allow_lossy_dwg", false);
    let layer = opt_str(args, "layer");

    let mut all_notes: Vec<ReviewAnnotation> = Vec::new();
    if let Some(notes_val) = args.get("notes").filter(|v| !v.is_null()) {
        all_notes.extend(parse_annotations_value(notes_val)?);
    }
    if let Some(nj) = opt_str(args, "notes_json") {
        let parsed: Value = if nj.starts_with('[') || nj.starts_with('{') {
            serde_json::from_str(nj).map_err(|e| format!("InvalidArgs: invalid notes_json: {e}"))?
        } else {
            if !Path::new(nj).exists() {
                return Err(format!("FileNotFound: notes_json file does not exist: {nj}"));
            }
            let raw = fs::read_to_string(nj)
                .map_err(|e| format!("Failed reading notes_json '{nj}': {e}"))?;
            serde_json::from_str(&raw)
                .map_err(|e| format!("InvalidArgs: invalid notes_json '{nj}': {e}"))?
        };
        all_notes.extend(parse_annotations_value(&parsed)?);
    }

    let res = annotate_review_dxf_with_full_opts(
        file,
        out,
        &all_notes,
        include_audit,
        layer,
        layout,
        !no_rotate,
        allow_lossy_dwg,
    )?;
    serde_json::to_value(&res).map_err(|e| format!("Failed serializing annotate result: {e}"))
}

// ---------------------------------------------------------------------------
// MCP Tool Definitions (7 orthogonal core tools + 15 legacy full-profile tools)
// ---------------------------------------------------------------------------

pub fn mcp_tool_definitions_for_profile(profile: &str) -> Value {
    match profile.trim().to_ascii_lowercase().as_str() {
        // "full" is a strict superset of "core" (all 7 core orthogonal primitives + all legacy tools)
        "full" => {
            let mut tools = mcp_core_tool_definitions()
                .as_array()
                .cloned()
                .unwrap_or_default();
            let mut seen: HashSet<String> = tools
                .iter()
                .filter_map(|t| t.get("name").and_then(|v| v.as_str()).map(str::to_string))
                .collect();
            if let Some(legacy) = mcp_tool_definitions().as_array() {
                for t in legacy {
                    if let Some(name) = t.get("name").and_then(|v| v.as_str()) {
                        if seen.insert(name.to_string()) {
                            tools.push(t.clone());
                        }
                    }
                }
            }
            Value::Array(tools)
        }
        "aec" => {
            let mut tools = mcp_core_tool_definitions()
                .as_array()
                .cloned()
                .unwrap_or_default();
            if let Some(extra) = mcp_aec_domain_tool_definitions().as_array() {
                tools.extend(extra.iter().cloned());
            }
            Value::Array(tools)
        }
        "mcad" => {
            let mut tools = mcp_core_tool_definitions()
                .as_array()
                .cloned()
                .unwrap_or_default();
            if let Some(extra) = mcp_mcad_domain_tool_definitions().as_array() {
                tools.extend(extra.iter().cloned());
            }
            Value::Array(tools)
        }
        // "core" (default) exposes strictly the 7 orthogonal core tools
        _ => mcp_core_tool_definitions(),
    }
}

fn mcp_aec_domain_tool_definitions() -> Value {
    json!([
        {
            "name": "cad_axes",
            "description": "[AEC Domain] Extract structural/architectural axis grid (1..N, A..Z) and optionally locate a CAD point (x,y) on the grid.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "file": { "type": "string", "description": "Path to .dwg or .dxf file" },
                    "layout": { "type": "string", "default": "auto" },
                    "no_rotate": { "type": "boolean", "default": false },
                    "locate": { "type": ["string", "array"], "description": "Optional CAD point 'x,y' or [x,y] to resolve into grid coordinates" }
                },
                "required": ["file"]
            }
        },
        {
            "name": "cad_cross_check",
            "description": "[AEC Domain] Automatically reconcile Door/Window/Equipment schedule tables against plan occurrences outside schedule bboxes.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "file": { "type": "string", "description": "Path to .dwg or .dxf file" },
                    "layout": { "type": "string", "default": "auto" },
                    "no_rotate": { "type": "boolean", "default": false }
                },
                "required": ["file"]
            }
        },
        {
            "name": "cad_overlay_check",
            "description": "[AEC Domain] Align 2..N discipline drawings (e.g. Arch + Struct + MEP) via shared axis intersections and detect spatial clashes.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "files": { "type": "array", "items": { "type": "string" }, "minItems": 2, "description": "List of >=2 .dwg/.dxf files (first is master reference)" },
                    "layout": { "type": "string", "default": "auto" },
                    "no_rotate": { "type": "boolean", "default": false },
                    "base_layers": { "type": ["array", "string"], "items": { "type": "string" } },
                    "other_layers": { "type": ["array", "string"], "items": { "type": "string" } },
                    "clash_tol": { "type": "number", "default": 0.0 },
                    "limit": { "type": "integer", "default": 200 }
                },
                "required": ["files"]
            }
        }
    ])
}

fn mcp_mcad_domain_tool_definitions() -> Value {
    json!([
        {
            "name": "cad_pmi",
            "description": "[MCAD Domain] Extract structured Mechanical PMI: GD&T feature control frames with leader binding, exact GB/T 1800 / ISO 286 fits, threads, chamfers & roughness.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "file": { "type": "string", "description": "Path to .dwg or .dxf file" },
                    "layout": { "type": "string", "default": "auto" },
                    "no_rotate": { "type": "boolean", "default": false }
                },
                "required": ["file"]
            }
        }
    ])
}

fn mcp_core_tool_definitions() -> Value {
    Value::Array(vec![
        json!({
            "name": "cad_inspect",
            "description": "Polymorphic CAD inspection: pass a .dwg/.dxf file for compact context-safe summary (title_block, design_notes, native/grid tables, frames, dims, geodata, xref_status, bbox, needs_oda_fallback), OR pass a directory to build a searchable catalog.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "file": { "type": "string", "description": "Path to .dwg/.dxf file or directory of drawings" },
                    "layout": { "type": "string", "default": "auto", "description": "Layout name ('auto', 'Model', or PaperSpace name)" },
                    "no_rotate": { "type": "boolean", "default": false, "description": "Disable automatic UCS rotation normalization" },
                    "full": { "type": "boolean", "default": false, "description": "Return full untruncated texts, dims, and callout_clusters while preserving isomorphic schema metadata (entity_rows requires include_entities=true)" },
                    "fields": { "type": "string", "description": "Optional comma-separated top-level fields to retain (always preserves ok and *_truncated/*_total safety flags)" },
                    "max_texts": { "type": "integer", "default": 80, "description": "Max items for texts, dims, and callout_clusters arrays in summary mode" },
                    "budget_tokens": { "type": "integer", "description": "Optional approximate token budget for inspect JSON (prunes lower-priority arrays with retrieval_hints while preserving title_block, bboxes, degraded_reasons & calibrated_scale)" },
                    "include_entities": { "type": "boolean", "default": false, "description": "Include raw entity_rows (false by default even when full=true; use cad_query instead)" },
                    "include_occluded": { "type": "boolean", "default": false, "description": "Include texts occluded behind higher-draw-order WIPEOUT masks" },
                    "allow_external_xrefs": { "type": "boolean", "default": false, "description": "Allow resolving external XREFs outside the drawing's directory tree (overrides default SameDirOrSubdir sandbox)" },
                    "out": { "type": "string", "description": "Optional catalog output directory when file is a directory (default: <file>/.cadpeek_catalog)" },
                    "recursive": { "type": "boolean", "default": true, "description": "Recursively scan subdirectories when file is a directory" },
                    "max_files": { "type": "integer", "description": "Optional max files to process when file is a directory" },
                    "context": { "type": ["object", "string"], "description": "Inline ProjectContext JSON object/string or path to .toml/.json rule pack (auto-discovers .maiyulao-context.toml when omitted)" },
                    "save_context": { "type": "boolean", "default": false, "description": "Atomically merge and persist answered context fields into <drawing_dir>/.maiyulao-context.toml" }
                },
                "required": ["file"]
            }
        }),
        json!({
            "name": "cad_query",
            "description": "Unified search & spatial R*-Tree query: pass text for text/regex search (file or catalog directory), instances=true for block/ATTRIB expansion, or bbox/norm/layers/types/block filters for normalized 2D scene geometry.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "file": { "type": "string", "description": "Path to .dwg/.dxf file (or catalog/drawing directory when text is set)" },
                    "layout": { "type": "string", "default": "auto", "description": "Layout name (default: auto)" },
                    "no_rotate": { "type": "boolean", "default": false, "description": "Disable automatic UCS rotation normalization" },
                    "bbox": { "type": ["string", "array"], "description": "Optional CAD world bbox 'xmin,ymin,xmax,ymax' or [xmin,ymin,xmax,ymax]" },
                    "norm": { "type": ["string", "array"], "description": "Optional normalized [0..1] bbox 'u0,v0,u1,v1'" },
                    "layers": { "type": ["array", "string"], "items": { "type": "string" }, "description": "Optional layer filter list or comma-separated string" },
                    "types": { "type": ["array", "string"], "items": { "type": "string" }, "description": "Optional entity type filter list or comma-separated string (e.g. LINE,ARC,INSERT, or ANY_TEXT for physical text entities: TEXT/MTEXT/ATTRIB/MULTILEADER/TOLERANCE/ACAD_TABLE_CELL/ACAD_PROXY_TEXT; pass STITCHED_TOKEN or ATTDEF explicitly for synthetic/template items)" },
                    "block_name": { "type": "string", "description": "Filter entities or block instances by block name" },
                    "include_points": { "type": "boolean", "default": false, "description": "Include geometry vertex points on each returned entity" },
                    "include_occluded": { "type": "boolean", "default": false, "description": "Include entities occluded behind higher-draw-order WIPEOUT masks" },
                    "allow_external_xrefs": { "type": "boolean", "default": false, "description": "Allow resolving external XREFs outside the drawing's directory tree" },
                    "text": { "type": "string", "description": "Optional substring or regex pattern to search texts, tables & notes (or catalog directory)" },
                    "regex": { "type": "boolean", "default": false, "description": "Treat text pattern as case-insensitive regular expression" },
                    "instances": { "type": "boolean", "default": false, "description": "Expand INSERT/MINSERT block instances with coordinates, rotation, scale & ATTRIBs" },
                    "like_bbox": { "type": ["string", "array"], "description": "Match-by-example template bbox 'xmin,ymin,xmax,ymax' to find all rotated/mirrored/scaled copies of an exploded symbol" },
                    "min_score": { "type": "number", "default": 0.85, "description": "Minimum geometric similarity score [0..1] for like_bbox matching" },
                    "allow_scale": { "type": "boolean", "default": false, "description": "Allow scaled copies (0.5x..2.0x) when matching like_bbox" },
                    "allow_mirror": { "type": "boolean", "default": false, "description": "Allow mirrored copies when matching like_bbox" },
                    "with_axes": { "type": "boolean", "default": false, "description": "Attach structural axis grid coordinates (e.g. '2-3轴交B-C轴') to every hit/entity" },
                    "offset": { "type": "integer", "default": 0, "description": "Zero-based cursor offset for pagination" },
                    "limit": { "type": "integer", "default": 200, "description": "Maximum items to return (0 = unlimited for geometry/instances)" },
                    "context": { "type": ["object", "string"], "description": "Inline ProjectContext JSON object/string or path to .toml/.json rule pack (auto-discovers .maiyulao-context.toml when omitted)" },
                    "save_context": { "type": "boolean", "default": false, "description": "Atomically merge and persist answered context fields into <drawing_dir>/.maiyulao-context.toml" }
                },
                "required": ["file"]
            }
        }),
        json!({
            "name": "cad_measure",
            "description": "Unified engineering takeoff: block BOM counts & per-layer lengths/areas (with optional csv_dir), instances=true for per-INSERT/MINSERT coordinates & ATTRIBs, or loops=true for closed planar polygon loops with area_m2 and contained_texts.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "file": { "type": "string", "description": "Path to .dwg or .dxf file" },
                    "layout": { "type": "string", "default": "auto" },
                    "no_rotate": { "type": "boolean", "default": false, "description": "Disable automatic UCS rotation normalization" },
                    "bbox": { "type": ["string", "array"], "description": "Optional CAD world bbox filter" },
                    "norm": { "type": ["string", "array"], "description": "Optional normalized [0..1] bbox filter" },
                    "layers": { "type": ["array", "string"], "items": { "type": "string" }, "description": "Optional layer filter list or comma-separated string" },
                    "block": { "type": "string", "description": "Optional block name substring filter when instances=true" },
                    "loops": { "type": "boolean", "default": false, "description": "Extract individual closed planar polygon loops with area_m2 & contained_texts" },
                    "min_area": { "type": "number", "default": 0.0, "description": "Minimum polygon area in CAD squared units when loops=true" },
                    "include_vertices": { "type": "boolean", "default": true, "description": "Include polygon vertices on each loop when loops=true" },
                    "instances": { "type": "boolean", "default": false, "description": "Emit per-INSERT/MINSERT coordinates, rotation, scale, handle & attributes" },
                    "unit": { "type": "string", "enum": ["auto", "mm", "cm", "m", "in", "ft"], "default": "auto", "description": "Explicit drawing length unit override" },
                    "scale": { "type": "number", "description": "Optional linear scale multiplier (e.g. 20 for 1:20 detail view)" },
                    "include_nonplot_layers": { "type": "boolean", "default": false, "description": "Include non-plotting layers (Defpoints / Layer.plot=false) in area/loop calculations" },
                    "include_occluded": { "type": "boolean", "default": false, "description": "Include entities occluded behind higher-draw-order WIPEOUT masks in area/length/loop calculations" },
                    "gap_tol": { "type": "number", "description": "Optional endpoint snapping tolerance in CAD world units to close small open-segment drafting gaps" },
                    "allow_external_xrefs": { "type": "boolean", "default": false, "description": "Allow resolving external XREFs outside the drawing's directory tree" },
                    "csv_dir": { "type": "string", "description": "Optional directory to write blocks.csv & layers.csv" },
                    "offset": { "type": "integer", "default": 0, "description": "Zero-based cursor offset for pagination when instances=true" },
                    "limit": { "type": "integer", "default": 200, "description": "Max loops or instances to return (0 = unlimited)" },
                    "context": { "type": ["object", "string"], "description": "Inline ProjectContext JSON object/string or path to .toml/.json rule pack (auto-discovers .maiyulao-context.toml when omitted)" },
                    "save_context": { "type": "boolean", "default": false, "description": "Atomically merge and persist answered context fields into <drawing_dir>/.maiyulao-context.toml" }
                },
                "required": ["file"]
            }
        }),
        json!({
            "name": "cad_render",
            "description": "Unified output-polymorphic CAD renderer: routes by out extension (.pdf -> vector PDF, .svg -> layer-grouped SVG, .jpg/.png or split_frames -> VLM-optimized JPEG + optional labels_json/return_base64) or tiles=true -> Slippy XYZ / Deep-Zoom tile pyramid.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "file": { "type": "string", "description": "Path to .dwg or .dxf file" },
                    "out": { "type": "string", "description": "Output path (.jpg/.png/.pdf/.svg, or directory when split_frames=true or tiles=true)" },
                    "bbox": { "type": ["string", "array"], "description": "Optional CAD world bbox 'xmin,ymin,xmax,ymax' or [xmin,ymin,xmax,ymax]" },
                    "norm": { "type": ["string", "array"], "description": "Optional normalized [0..1] bbox 'u0,v0,u1,v1'" },
                    "layers": { "type": ["array", "string"], "items": { "type": "string" }, "description": "Optional layer filter" },
                    "layout": { "type": "string", "default": "auto", "description": "Layout name ('auto', 'all' for multi-page PDF, 'Model', or PaperSpace name)" },
                    "no_rotate": { "type": "boolean", "default": false, "description": "Disable automatic UCS rotation normalization" },
                    "theme": { "type": "string", "enum": ["color", "dark", "bw"], "default": "color" },
                    "grid": { "type": "boolean", "default": false, "description": "Overlay CAD world coordinate ruler grid" },
                    "max_px": { "type": "integer", "default": 1200, "description": "Max output edge in pixels (8..4096)" },
                    "max_kb": { "type": "integer", "default": 100, "description": "Target max JPEG size in KB" },
                    "ctb": { "type": "string", "description": "Optional AutoCAD .ctb plot-style file path" },
                    "font": { "type": "string", "description": "Optional explicit CJK TTF/TTC/OTF font path" },
                    "shx_dir": { "type": "string", "description": "Optional directory containing AutoCAD .shx fonts" },
                    "split_frames": { "type": "boolean", "default": false, "description": "Auto-detect frames and export per-sheet JPEG or PDF into out dir" },
                    "export_cad_dir": { "type": "string", "description": "Optional directory to physically split detected frames into standalone .dwg or .dxf files" },
                    "cad_format": { "type": "string", "enum": ["dwg", "dxf"], "default": "dwg", "description": "Format for export_cad_dir" },
                    "labels_json": { "type": "string", "description": "Optional revcloud JSON string/file OR output path to export grounded pixel_bbox/norm_bbox labels JSON" },
                    "return_base64": { "type": "boolean", "default": false, "description": "Include native MCP JPEG image content block in tool response" },
                    "tiles": { "type": "boolean", "default": false, "description": "Generate multi-zoom tile pyramid, tilemap.json & Leaflet viewer into out dir" },
                    "min_zoom": { "type": "integer", "default": 0 },
                    "max_zoom": { "type": "integer", "default": 4 },
                    "tile_size": { "type": "integer", "default": 256 },
                    "format": { "type": "string", "enum": ["png", "jpg", "geojson"], "default": "png" },
                    "epsg": { "type": "integer", "description": "Optional EPSG CRS override (e.g. 4490, 4326, 3857, 3301)" },
                    "gcp": { "type": "array", "items": { "type": "string" }, "description": "Optional >=2 Ground Control Points ['cad_x,cad_y,lon,lat', ...] for 4-param satellite overlay" },
                    "context": { "type": ["object", "string"], "description": "Inline ProjectContext JSON object/string or path to .toml/.json rule pack (auto-discovers .maiyulao-context.toml when omitted)" },
                    "save_context": { "type": "boolean", "default": false, "description": "Atomically merge and persist answered context fields into <drawing_dir>/.maiyulao-context.toml" }
                },
                "required": ["file", "out"]
            }
        }),
        json!({
            "name": "cad_audit",
            "description": "Unified engineering QA audit with objective hygiene findings: flags overridden dimensions, binds callout leaders (rstar), verifies closed-loop polygon areas (i_overlay), and evaluates drawing hygiene.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "file": { "type": "string", "description": "Path to .dwg or .dxf file" },
                    "layout": { "type": "string", "default": "auto" },
                    "no_rotate": { "type": "boolean", "default": false },
                    "bbox": { "type": ["string", "array"], "description": "Optional CAD world bbox filter" },
                    "norm": { "type": ["string", "array"], "description": "Optional normalized [0..1] bbox filter" },
                    "layers": { "type": ["array", "string"], "items": { "type": "string" }, "description": "Optional layer filter" },
                    "domain": { "type": "string", "enum": ["core", "aec", "mcad"], "default": "core", "description": "Audit rule domain profile" },
                    "standards": { "type": "string", "description": "Optional external engineering standards file (.dws, .dwt, or .toml) for CHECKSTANDARDS compliance audit" },
                    "layer_state": { "type": "string", "description": "Optional AutoCAD .las layer-state file to validate drawing layer properties against" },
                    "lisp": { "type": "string", "description": "Optional read-only step-budgeted AutoLISP probe expression (e.g. '(sslength (ssget \"X\"))')" },
                    "gap_tol": { "type": "number", "description": "Optional endpoint snapping tolerance in CAD world units to close small open-segment drafting gaps" },
                    "allow_external_xrefs": { "type": "boolean", "default": false, "description": "Allow resolving external XREFs outside the drawing's directory tree" },
                    "with_axes": { "type": "boolean", "default": false, "description": "Attach structural axis grid coordinates to every anomaly & area check" },
                    "max_anomalies": { "type": "integer", "default": 150, "description": "Max dim_anomalies items to include in response" },
                    "context": { "type": ["object", "string"], "description": "Inline ProjectContext JSON object/string or path to .toml/.json rule pack (auto-discovers .maiyulao-context.toml when omitted)" },
                    "save_context": { "type": "boolean", "default": false, "description": "Atomically merge and persist answered context fields into <drawing_dir>/.maiyulao-context.toml" }
                },
                "required": ["file"]
            }
        }),
        json!({
            "name": "cad_diff",
            "description": "3-tier spatial and semantic revision comparison between two CAD files with optional redline output via out (.pdf/.jpg) or explicit jpg/pdf.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "file_a": { "type": "string", "description": "Baseline (old) .dwg or .dxf path" },
                    "file_b": { "type": "string", "description": "Revised (new) .dwg or .dxf path" },
                    "layout": { "type": "string", "default": "auto" },
                    "no_rotate": { "type": "boolean", "default": false },
                    "tol": { "type": "number", "description": "Spatial matching tolerance in CAD world units (default: adaptive from drawing scale)" },
                    "auto_align": { "type": "boolean", "default": false, "description": "Auto-align shifted, rotated, or rescaled drawings via 2D similarity RANSAC before diffing" },
                    "with_axes": { "type": "boolean", "default": false, "description": "Attach structural axis grid coordinates (from revised drawing B) to every diff change" },
                    "out": { "type": "string", "description": "Optional redline output path (auto-routed by .pdf or .jpg extension)" },
                    "jpg": { "type": "string", "description": "Optional redline JPEG output path" },
                    "pdf": { "type": "string", "description": "Optional redline vector PDF output path" },
                    "theme": { "type": "string", "enum": ["color", "dark", "bw"], "default": "color" }
                },
                "required": ["file_a", "file_b"]
            }
        }),
        json!({
            "name": "cad_annotate",
            "description": "Non-destructively draw AI review revision clouds & callouts onto a dedicated layer in a new output .dxf or .dwg file (never overwrites source file).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "file": { "type": "string", "description": "Path to source .dwg or .dxf file" },
                    "out": { "type": "string", "description": "Output .dxf or .dwg file path (must differ from input file)" },
                    "notes": {
                        "type": "array",
                        "description": "Review annotations [{x, y, message, radius?, severity?}]",
                        "items": { "type": "object" }
                    },
                    "notes_json": { "type": "string", "description": "Optional JSON file path or JSON string containing annotations" },
                    "include_audit": { "type": "boolean", "default": false, "description": "Automatically include overridden dimension anomalies from audit" },
                    "layer": { "type": "string", "default": "AI_REVIEW_NOTES", "description": "Target DXF/DWG layer for review callouts" },
                    "layout": { "type": "string", "default": "auto", "description": "Layout name ('auto', 'Model', or PaperSpace name)" },
                    "no_rotate": { "type": "boolean", "default": false, "description": "Disable automatic UCS rotation normalization" },
                    "allow_lossy_dwg": { "type": "boolean", "default": false, "description": "Explicitly allow lossy DWG version upgrade or omitting non-encodable custom records when writing .dwg" }
                },
                "required": ["file", "out"]
            }
        }),
    ])
}

fn mcp_tool_definitions() -> Value {
    json!([
        {
            "name": "cad_inspect",
            "description": "Compact context-safe CAD (.dwg/.dxf) inspection returning title_block, design_notes, native_tables, grid_tables, dims, geodata, xref_status, bbox, and needs_oda_fallback. Always omits entity_rows by default and preserves ok + *_truncated/*_total safety flags when fields is set.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "file": { "type": "string", "description": "Path to .dwg or .dxf file" },
                    "layout": { "type": "string", "default": "auto", "description": "Layout name ('auto', 'Model', or PaperSpace name)" },
                    "no_rotate": { "type": "boolean", "default": false, "description": "Disable automatic UCS rotation normalization" },
                    "full": { "type": "boolean", "default": false, "description": "Return full untruncated texts, dims, and callout_clusters while preserving isomorphic schema metadata (entity_rows requires include_entities=true)" },
                    "fields": { "type": "string", "description": "Optional comma-separated top-level fields to retain (always preserves ok and *_truncated/*_total safety flags)" },
                    "max_texts": { "type": "integer", "default": 80, "description": "Max items for texts, dims, and callout_clusters arrays in summary mode" },
                    "budget_tokens": { "type": "integer", "description": "Optional approximate token budget for inspect JSON (prunes lower-priority arrays with retrieval_hints while preserving title_block, bboxes, degraded_reasons & calibrated_scale)" },
                    "include_entities": { "type": "boolean", "default": false, "description": "Include raw entity_rows (false by default even when full=true; use cad_query instead)" },
                    "context": { "type": ["object", "string"], "description": "Inline ProjectContext JSON object/string or path to .toml/.json rule pack" },
                    "save_context": { "type": "boolean", "default": false, "description": "Persist answered context fields into .maiyulao-context.toml" }
                },
                "required": ["file"]
            }
        },
        {
            "name": "cad_search",
            "description": "Search CAD texts, vertical labels, dimensions, every matching row of native/grid tables, and design notes via case-insensitive substring or regex. Returns handle, exact CAD world (x, y), and suggested_bbox.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "file": { "type": "string", "description": "Path to .dwg or .dxf file" },
                    "pattern": { "type": "string", "description": "Substring or regex pattern to match" },
                    "regex": { "type": "boolean", "default": false, "description": "Treat pattern as case-insensitive regular expression" },
                    "layout": { "type": "string", "default": "auto", "description": "Layout name (default: auto)" },
                    "no_rotate": { "type": "boolean", "default": false, "description": "Disable automatic UCS rotation normalization" },
                    "limit": { "type": "integer", "default": 100, "description": "Maximum number of hits to return" }
                },
                "required": ["file", "pattern"]
            }
        },
        {
            "name": "cad_query",
            "description": "Spatial R*-Tree query over the normalized 2D CAD scene IR with bbox, layer, entity type, and block filters, returning exact lengths, areas, handles, and optional vertex coordinates.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "file": { "type": "string", "description": "Path to .dwg or .dxf file" },
                    "layout": { "type": "string", "default": "auto", "description": "Layout name (default: auto)" },
                    "no_rotate": { "type": "boolean", "default": false, "description": "Disable automatic UCS rotation normalization" },
                    "bbox": { "type": ["string", "array"], "description": "Optional CAD world bbox 'xmin,ymin,xmax,ymax' or [xmin,ymin,xmax,ymax]" },
                    "layers": { "type": ["array", "string"], "items": { "type": "string" }, "description": "Optional layer filter list or comma-separated string" },
                    "types": { "type": ["array", "string"], "items": { "type": "string" }, "description": "Optional entity type filter list or comma-separated string (e.g. LINE,ARC,INSERT, or ANY_TEXT for physical text entities: TEXT/MTEXT/ATTRIB/MULTILEADER/TOLERANCE/ACAD_TABLE_CELL/ACAD_PROXY_TEXT; pass STITCHED_TOKEN or ATTDEF explicitly for synthetic/template items)" },
                    "block_name": { "type": "string", "description": "Filter entities inside a specific block reference" },
                    "include_points": { "type": "boolean", "default": false, "description": "Include geometry vertex points on each returned entity" },
                    "include_occluded": { "type": "boolean", "default": false, "description": "Include entities occluded behind higher-draw-order WIPEOUT masks" },
                    "allow_external_xrefs": { "type": "boolean", "default": false, "description": "Allow resolving external XREFs outside the drawing's directory tree" },
                    "offset": { "type": "integer", "default": 0, "description": "Zero-based cursor offset for pagination" },
                    "limit": { "type": "integer", "default": 200, "description": "Maximum entities to return (0 = unlimited)" }
                },
                "required": ["file"]
            }
        },
        {
            "name": "cad_stats",
            "description": "Compute block BOM counts, per-layer lengths & closed areas (with optional CSV export), OR set instances=true to emit full per-INSERT/MINSERT coordinates, rotation, scale, handle & all block attributes.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "file": { "type": "string", "description": "Path to .dwg or .dxf file" },
                    "layout": { "type": "string", "default": "auto" },
                    "no_rotate": { "type": "boolean", "default": false },
                    "layer": { "type": "string", "description": "Optional layer filter" },
                    "bbox": { "type": ["string", "array"], "description": "Optional CAD world bbox filter" },
                    "instances": { "type": "boolean", "default": false, "description": "Emit per-INSERT/MINSERT coordinates, rotation, scale, handle & attributes" },
                    "block_filter": { "type": "string", "description": "Filter block instances by name substring when instances=true" },
                    "include_nonplot_layers": { "type": "boolean", "default": false, "description": "Include non-plotting layers (Defpoints / Layer.plot=false) in area calculations" },
                    "include_occluded": { "type": "boolean", "default": false, "description": "Include entities occluded behind higher-draw-order WIPEOUT masks in area calculations" },
                    "gap_tol": { "type": "number", "description": "Optional endpoint snapping tolerance in CAD world units to close small open-segment drafting gaps" },
                    "offset": { "type": "integer", "default": 0, "description": "Zero-based cursor offset for pagination when instances=true" },
                    "limit": { "type": "integer", "default": 500, "description": "Max block instances to return when instances=true (0 = unlimited)" },
                    "csv_dir": { "type": "string", "description": "Optional directory to write blocks.csv & layers.csv when instances=false" }
                },
                "required": ["file"]
            }
        },
        {
            "name": "cad_loops",
            "description": "Extract closed planar polygon loops (i_overlay + noded open segments) with exact area, $INSUNITS m2 conversion, contained text labels, and optional vertices.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "file": { "type": "string", "description": "Path to .dwg or .dxf file" },
                    "layout": { "type": "string", "default": "auto" },
                    "no_rotate": { "type": "boolean", "default": false, "description": "Disable automatic UCS rotation normalization" },
                    "layers": { "type": ["array", "string"], "items": { "type": "string" }, "description": "Optional layer filter list or comma-separated string" },
                    "bbox": { "type": ["string", "array"], "description": "Optional CAD world bbox filter" },
                    "min_area": { "type": "number", "default": 0.0, "description": "Minimum polygon area in CAD squared units" },
                    "include_vertices": { "type": "boolean", "default": true, "description": "Include polygon vertices on each loop" },
                    "include_nonplot_layers": { "type": "boolean", "default": false, "description": "Include non-plotting layers (Defpoints / Layer.plot=false) in loop calculations" },
                    "include_occluded": { "type": "boolean", "default": false, "description": "Include entities occluded behind higher-draw-order WIPEOUT masks in loop calculations" },
                    "gap_tol": { "type": "number", "description": "Optional endpoint snapping tolerance in CAD world units to close small open-segment drafting gaps" },
                    "limit": { "type": "integer", "default": 200, "description": "Max loops to return (0 = unlimited)" }
                },
                "required": ["file"]
            }
        },
        {
            "name": "cad_crop",
            "description": "Render full drawing, cropped region (bbox or norm [0..1]), or split multi-frame sheets to VLM-optimized JPEG. Exports grounded pixel_bbox/norm_bbox labels_json (or draws revclouds) and returns native MCP image content when return_base64=true.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "file": { "type": "string", "description": "Path to .dwg or .dxf file" },
                    "out": { "type": "string", "description": "Output JPEG file path (or output directory when split_frames=true)" },
                    "bbox": { "type": ["string", "array"], "description": "Optional CAD world bbox 'xmin,ymin,xmax,ymax' or [xmin,ymin,xmax,ymax]" },
                    "norm": { "type": ["string", "array"], "description": "Optional normalized [0..1] bbox 'u0,v0,u1,v1'" },
                    "layout": { "type": "string", "default": "auto", "description": "Layout name (default: auto)" },
                    "no_rotate": { "type": "boolean", "default": false, "description": "Disable automatic UCS rotation normalization" },
                    "theme": { "type": "string", "enum": ["color", "dark", "bw"], "default": "color" },
                    "grid": { "type": "boolean", "default": false, "description": "Overlay CAD world coordinate ruler grid" },
                    "max_px": { "type": "integer", "default": 1200, "description": "Max output edge in pixels (8..4096)" },
                    "max_kb": { "type": "integer", "default": 100, "description": "Target max JPEG size in KB" },
                    "ctb": { "type": "string", "description": "Optional AutoCAD .ctb plot-style file path" },
                    "font": { "type": "string", "description": "Optional explicit CJK TTF/TTC/OTF font path" },
                    "shx_dir": { "type": "string", "description": "Optional directory containing AutoCAD .shx fonts" },
                    "split_frames": { "type": "boolean", "default": false, "description": "Auto-detect frames and export one JPEG per sheet into out dir" },
                    "labels_json": { "type": "string", "description": "Optional revcloud JSON string/file OR output path to export grounded pixel_bbox/norm_bbox labels JSON" },
                    "return_base64": { "type": "boolean", "default": false, "description": "Include native MCP JPEG image content block in tool response" }
                },
                "required": ["file", "out"]
            }
        },
        {
            "name": "cad_svg",
            "description": "Export pure-Rust layer-grouped vector SVG (<g data-layer=...>) with optional bbox/norm crop, themes, and .ctb plot styles.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "file": { "type": "string", "description": "Path to .dwg or .dxf file" },
                    "out": { "type": "string", "description": "Output SVG file path" },
                    "bbox": { "type": ["string", "array"], "description": "Optional CAD world bbox" },
                    "norm": { "type": ["string", "array"], "description": "Optional normalized [0..1] bbox" },
                    "layout": { "type": "string", "default": "auto" },
                    "no_rotate": { "type": "boolean", "default": false },
                    "theme": { "type": "string", "enum": ["color", "dark", "bw"], "default": "color" },
                    "max_px": { "type": "integer", "default": 1600 },
                    "ctb": { "type": "string", "description": "Optional AutoCAD .ctb plot-style file path" }
                },
                "required": ["file", "out"]
            }
        },
        {
            "name": "cad_pdf",
            "description": "Export pure-Rust searchable vector PDF (supports layout='all', split_frames=true, CJK font subsetting, and .ctb plot styles).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "file": { "type": "string", "description": "Path to .dwg or .dxf file" },
                    "out": { "type": "string", "description": "Output PDF path (or directory when split_frames=true)" },
                    "layout": { "type": "string", "default": "auto", "description": "'auto', 'all', 'Model', or PaperSpace name" },
                    "no_rotate": { "type": "boolean", "default": false },
                    "theme": { "type": "string", "enum": ["color", "dark", "bw"], "default": "color" },
                    "bbox": { "type": ["string", "array"], "description": "Optional CAD world bbox" },
                    "ctb": { "type": "string", "description": "Optional AutoCAD .ctb plot-style file path" },
                    "grid": { "type": "boolean", "default": false },
                    "font": { "type": "string", "description": "Optional explicit CJK TTF/TTC/OTF font path" },
                    "split_frames": { "type": "boolean", "default": false, "description": "Auto-detect frames and export per-frame PDFs into out dir" }
                },
                "required": ["file", "out"]
            }
        },
        {
            "name": "cad_frames",
            "description": "Detect multi-frame drawing sheets inside a CAD file and optionally export per-frame JPEGs or a multi-page vector PDF via the unified batch_frames engine.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "file": { "type": "string", "description": "Path to .dwg or .dxf file" },
                    "layout": { "type": "string", "default": "auto", "description": "Layout name (default: auto)" },
                    "no_rotate": { "type": "boolean", "default": false },
                    "export_dir": { "type": "string", "description": "Optional directory to export per-frame JPEGs" },
                    "export_pdf": { "type": "string", "description": "Optional multi-page vector PDF output path" },
                    "theme": { "type": "string", "enum": ["color", "dark", "bw"], "default": "color" },
                    "max_px": { "type": "integer", "default": 980 },
                    "max_kb": { "type": "integer", "default": 98 }
                },
                "required": ["file"]
            }
        },
        {
            "name": "cad_audit",
            "description": "Engineering QA audit: flags overridden/tampered dimensions vs measured CAD geometry (capped safely with dim_anomalies_total/truncated), binds callout leaders (rstar), and verifies closed-loop polygon areas (i_overlay).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "file": { "type": "string", "description": "Path to .dwg or .dxf file" },
                    "layout": { "type": "string", "default": "auto" },
                    "bbox": { "type": "string", "description": "Optional CAD world bbox filter: xmin,ymin,xmax,ymax" },
                    "norm": { "type": "string", "description": "Optional normalized bbox in [0..1]: u0,v0,u1,v1" },
                    "layers": { "type": "array", "items": { "type": "string" }, "description": "Optional layer filter list" },
                    "no_rotate": { "type": "boolean", "default": false },
                    "domain": { "type": "string", "enum": ["core", "aec", "mcad"], "default": "core" },
                    "standards": { "type": "string", "description": "Optional .dws/.dwt/.toml standards file" },
                    "layer_state": { "type": "string", "description": "Optional .las layer state file" },
                    "lisp": { "type": "string", "description": "Optional read-only AutoLISP probe expression" },
                    "with_axes": { "type": "boolean", "default": false },
                    "gap_tol": { "type": "number", "description": "Optional endpoint snapping tolerance in CAD world units to close small open-segment drafting gaps" },
                    "max_anomalies": { "type": "integer", "default": 150, "description": "Max dim_anomalies items to include in response" },
                    "context": { "type": ["object", "string"], "description": "Inline ProjectContext JSON object/string or path to .toml/.json rule pack" },
                    "save_context": { "type": "boolean", "default": false, "description": "Persist answered context fields into .maiyulao-context.toml" }
                },
                "required": ["file"]
            }
        },
        {
            "name": "cad_health",
            "description": "Report objective CAD drawing hygiene, structural completeness, and advisories without subjective scoring.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "file": { "type": "string", "description": "Path to .dwg or .dxf file" },
                    "layout": { "type": "string", "default": "auto" },
                    "no_rotate": { "type": "boolean", "default": false }
                },
                "required": ["file"]
            }
        },
        {
            "name": "cad_annotate",
            "description": "Non-destructively draw AI review revision clouds & callouts onto a dedicated layer in a new output .dxf or .dwg file (never overwrites source file).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "file": { "type": "string", "description": "Path to source .dwg or .dxf file" },
                    "out": { "type": "string", "description": "Output .dxf or .dwg file path (must differ from input file)" },
                    "notes": {
                        "type": "array",
                        "description": "Review annotations [{x, y, message, radius?, severity?}]",
                        "items": { "type": "object" }
                    },
                    "notes_json": { "type": "string", "description": "Optional JSON file path or JSON string containing annotations" },
                    "include_audit": { "type": "boolean", "default": false, "description": "Automatically include overridden dimension anomalies from audit" },
                    "layer": { "type": "string", "default": "AI_REVIEW_NOTES", "description": "Target DXF layer for review callouts" },
                    "layout": { "type": "string", "default": "auto", "description": "Layout name ('auto', 'Model', or PaperSpace name)" },
                    "no_rotate": { "type": "boolean", "default": false, "description": "Disable automatic UCS rotation normalization" },
                    "allow_lossy_dwg": { "type": "boolean", "default": false, "description": "Explicitly allow lossy DWG version upgrade or omitting non-encodable custom records when writing .dwg" }
                },
                "required": ["file", "out"]
            }
        },
        {
            "name": "cad_diff",
            "description": "3-tier spatial and semantic revision comparison between two CAD files with optional redline JPEG and vector PDF output.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "file_a": { "type": "string", "description": "Baseline (old) .dwg or .dxf path" },
                    "file_b": { "type": "string", "description": "Revised (new) .dwg or .dxf path" },
                    "layout": { "type": "string", "default": "auto" },
                    "no_rotate": { "type": "boolean", "default": false },
                    "tol": { "type": "number", "description": "Spatial matching tolerance in CAD world units (default: adaptive from drawing scale)" },
                    "jpg": { "type": "string", "description": "Optional redline JPEG output path" },
                    "pdf": { "type": "string", "description": "Optional redline vector PDF output path" },
                    "theme": { "type": "string", "enum": ["color", "dark", "bw"], "default": "color" }
                },
                "required": ["file_a", "file_b"]
            }
        },
        {
            "name": "cad_tile",
            "description": "Generate multi-zoom Slippy XYZ or Deep-Zoom tile pyramid ({z}/{x}/{y}.{png|jpg}), tilemap.json, and self-contained Leaflet HTML viewer.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "file": { "type": "string", "description": "Path to .dwg or .dxf file" },
                    "out_dir": { "type": "string", "description": "Output directory for tile pyramid and Leaflet viewer" },
                    "layout": { "type": "string", "default": "auto" },
                    "no_rotate": { "type": "boolean", "default": false },
                    "theme": { "type": "string", "enum": ["color", "dark", "bw"], "default": "color" },
                    "min_zoom": { "type": "integer", "default": 0 },
                    "max_zoom": { "type": "integer", "default": 4 },
                    "tile_size": { "type": "integer", "default": 256 },
                    "format": { "type": "string", "enum": ["png", "jpg", "geojson"], "default": "png" },
                    "epsg": { "type": "integer", "description": "Optional EPSG CRS override (e.g. 4490, 4326, 3857, 3301)" },
                    "gcp": { "type": "array", "items": { "type": "string" }, "description": "Optional >=2 Ground Control Points ['cad_x,cad_y,lon,lat', ...] for 4-param satellite overlay" },
                    "ctb": { "type": "string", "description": "Optional AutoCAD .ctb file path" },
                    "font": { "type": "string", "description": "Optional CJK font path" },
                    "shx_dir": { "type": "string", "description": "Optional .shx font directory" }
                },
                "required": ["file", "out_dir"]
            }
        },
        {
            "name": "cad_batch",
            "description": "Index a folder of DWG/DXF drawings in parallel (rayon) into catalog.json, catalog_summary.csv, and catalog_search.jsonl, with optional immediate full-text catalog search.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "input_dir": { "type": "string", "description": "Input directory containing .dwg/.dxf drawings" },
                    "out_dir": { "type": "string", "description": "Output catalog directory" },
                    "recursive": { "type": "boolean", "default": true, "description": "Recursively scan subdirectories" },
                    "layout": { "type": "string", "default": "auto" },
                    "no_rotate": { "type": "boolean", "default": false },
                    "max_files": { "type": "integer", "description": "Optional cap on number of files processed" },
                    "query": { "type": "string", "description": "Optional search query to immediately search the generated catalog" },
                    "regex": { "type": "boolean", "default": false, "description": "Interpret query as regex" },
                    "limit": { "type": "integer", "default": 50, "description": "Max matching drawings when query is provided" }
                },
                "required": ["input_dir", "out_dir"]
            }
        }
    ])
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn test_base64_encode_rfc4648() {
        assert_eq!(base64_encode(b""), "");
        assert_eq!(base64_encode(b"f"), "Zg==");
        assert_eq!(base64_encode(b"fo"), "Zm8=");
        assert_eq!(base64_encode(b"foo"), "Zm9v");
        assert_eq!(base64_encode(b"foobar"), "Zm9vYmFy");
        assert_eq!(base64_encode(&[0xFF, 0xD8, 0xFF, 0xE0]), "/9j/4A==");
    }

    #[test]
    fn test_dual_stdin_framing_newline_and_content_length() {
        let nl_msg = r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#;
        let lsp_body = r#"{"jsonrpc":"2.0","id":2,"method":"initialize","params":{"note":"中文"}}"#;
        let stream = format!(
            "\n{nl_msg}\nContent-Type: application/vscode-jsonrpc; charset=utf-8\r\nContent-Length: {}\r\n\r\n{}",
            lsp_body.len(),
            lsp_body
        );
        let mut cursor = Cursor::new(stream.as_bytes());
        let (m1, f1) = read_next_mcp_message(&mut cursor).unwrap().unwrap();
        assert_eq!(f1, WireFraming::Newline);
        assert_eq!(m1, nl_msg);

        let (m2, f2) = read_next_mcp_message(&mut cursor).unwrap().unwrap();
        assert_eq!(f2, WireFraming::ContentLength);
        assert_eq!(m2, lsp_body);

        assert!(read_next_mcp_message(&mut cursor).unwrap().is_none());

        let mut out_nl = Vec::new();
        write_mcp_response(&mut out_nl, "{\"ok\":true}", WireFraming::Newline).unwrap();
        assert_eq!(String::from_utf8(out_nl).unwrap(), "{\"ok\":true}\n");

        let mut out_cl = Vec::new();
        write_mcp_response(&mut out_cl, "{\"ok\":true}", WireFraming::ContentLength).unwrap();
        assert_eq!(
            String::from_utf8(out_cl).unwrap(),
            "Content-Length: 11\r\n\r\n{\"ok\":true}"
        );
    }

    #[test]
    fn test_mcp_initialize_and_notifications() {
        let init_req = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05"}}"#;
        let resp_raw = handle_mcp_message(init_req).expect("initialize must respond");
        let resp: Value = serde_json::from_str(&resp_raw).unwrap();
        assert_eq!(resp["jsonrpc"], "2.0");
        assert_eq!(resp["id"], 1);
        assert_eq!(resp["result"]["protocolVersion"], "2024-11-05");
        assert_eq!(resp["result"]["serverInfo"]["name"], "maiyulao-cad");
        assert_eq!(resp["result"]["serverInfo"]["version"], CORE_VERSION);
        assert!(resp["result"]["capabilities"]["tools"].is_object());

        // Newer MCP clients (WorkBuddy / Cursor / Claude Code 2025-03-26 / 2025-06-18) negotiate cleanly
        let init_2025 = r#"{"jsonrpc":"2.0","id":2,"method":"initialize","params":{"protocolVersion":"2025-06-18"}}"#;
        let resp_2025: Value = serde_json::from_str(&handle_mcp_message(init_2025).unwrap()).unwrap();
        assert_eq!(resp_2025["result"]["protocolVersion"], "2025-06-18");

        // Unsupported/missing version falls back to default 2024-11-05
        let init_old = r#"{"jsonrpc":"2.0","id":3,"method":"initialize","params":{"protocolVersion":"1999-01-01"}}"#;
        let resp_old: Value = serde_json::from_str(&handle_mcp_message(init_old).unwrap()).unwrap();
        assert_eq!(resp_old["result"]["protocolVersion"], "2024-11-05");

        assert!(handle_mcp_message(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#).is_none());
        assert!(handle_mcp_message(r#"{"jsonrpc":"2.0","id":99,"method":"notifications/cancelled"}"#).is_none());
    }

    #[test]
    fn test_mcp_ping_and_unknown_method() {
        let ping_raw = handle_mcp_message(r#"{"jsonrpc":"2.0","id":"p1","method":"ping"}"#).unwrap();
        let ping_v: Value = serde_json::from_str(&ping_raw).unwrap();
        assert_eq!(ping_v["id"], "p1");
        assert_eq!(ping_v["result"], json!({}));

        let unk_raw = handle_mcp_message(r#"{"jsonrpc":"2.0","id":2,"method":"resources/list"}"#).unwrap();
        let unk_v: Value = serde_json::from_str(&unk_raw).unwrap();
        assert_eq!(unk_v["id"], 2);
        assert_eq!(unk_v["error"]["code"], -32601);
    }

    #[test]
    fn test_mcp_tools_list_defaults_to_seven_core_tools() {
        let raw = handle_mcp_message(r#"{"jsonrpc":"2.0","id":3,"method":"tools/list"}"#).unwrap();
        let val: Value = serde_json::from_str(&raw).unwrap();
        let tools = val["result"]["tools"].as_array().expect("tools array");
        assert_eq!(tools.len(), 7);

        let expected = [
            "cad_inspect",
            "cad_query",
            "cad_measure",
            "cad_render",
            "cad_audit",
            "cad_diff",
            "cad_annotate",
        ];
        for (tool, name) in tools.iter().zip(expected.iter()) {
            assert_eq!(tool["name"], *name);
            assert!(tool["description"].as_str().map(|s| !s.is_empty()).unwrap_or(false));
            assert_eq!(tool["inputSchema"]["type"], "object");
            assert!(tool["inputSchema"]["properties"].is_object());
            assert!(tool["inputSchema"]["required"].is_array());
        }
        assert_eq!(
            tools[0]["inputSchema"]["properties"]["max_texts"]["default"],
            80
        );
        assert_eq!(
            tools[3]["inputSchema"]["properties"]["max_kb"]["default"],
            100
        );
    }

    #[test]
    fn test_mcp_tools_list_has_fifteen_valid_tools_and_unified_defaults() {
        let raw = handle_mcp_message_with_profile(
            r#"{"jsonrpc":"2.0","id":3,"method":"tools/list"}"#,
            "full",
        )
        .unwrap();
        let val: Value = serde_json::from_str(&raw).unwrap();
        let tools = val["result"]["tools"].as_array().expect("tools array");
        // Full profile is a strict superset of the 7 core tools + all legacy tools (17 unique tools).
        assert_eq!(tools.len(), 17);

        let names: HashSet<&str> = tools
            .iter()
            .filter_map(|t| t["name"].as_str())
            .collect();
        for required in [
            "cad_inspect",
            "cad_query",
            "cad_measure",
            "cad_render",
            "cad_audit",
            "cad_diff",
            "cad_annotate",
            "cad_search",
            "cad_stats",
            "cad_loops",
            "cad_crop",
            "cad_svg",
            "cad_pdf",
            "cad_frames",
            "cad_health",
            "cad_tile",
            "cad_batch",
        ] {
            assert!(names.contains(required), "full profile missing tool {required}");
        }
        for tool in tools {
            assert!(tool["description"].as_str().map(|s| !s.is_empty()).unwrap_or(false));
            assert_eq!(tool["inputSchema"]["type"], "object");
            assert!(tool["inputSchema"]["properties"].is_object());
            assert!(tool["inputSchema"]["required"].is_array());
        }
        let find_tool = |name: &str| tools.iter().find(|t| t["name"] == name).unwrap();
        assert_eq!(
            find_tool("cad_inspect")["inputSchema"]["properties"]["max_texts"]["default"],
            80
        );
        assert_eq!(
            find_tool("cad_crop")["inputSchema"]["properties"]["max_kb"]["default"],
            100
        );
        assert_eq!(
            find_tool("cad_batch")["inputSchema"]["properties"]["recursive"]["default"],
            true
        );
    }

    #[test]
    fn test_mcp_cad_inspect_missing_file_returns_is_error() {
        let req = r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"cad_inspect","arguments":{"file":"/nonexistent/path/missing_test_drawing.dwg"}}}"#;
        let raw = handle_mcp_message(req).unwrap();
        let val: Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(val["id"], 4);
        assert_eq!(val["result"]["isError"], true);
        let text = val["result"]["content"][0]["text"].as_str().unwrap();
        let inner: Value = serde_json::from_str(text).unwrap();
        assert_eq!(inner["ok"], false);
        assert!(inner["error_code"].is_string());
        assert!(inner["message"].is_string());
    }

    #[test]
    fn test_mcp_e2e_new_tools_and_fixed_search_crop_on_dxf() {
        use acadrust::entities::{DimensionAligned, Line, LwPolyline, MText, Text};
        use acadrust::{CadDocument, EntityType, Vector2, Vector3};

        let mut doc = CadDocument::new();
        let mut l1 = Line::default();
        l1.common.layer = "A-WALL".to_string();
        l1.start = Vector3::new(0.0, 0.0, 0.0);
        l1.end = Vector3::new(100.0, 0.0, 0.0);
        doc.add_entity(EntityType::Line(l1)).unwrap();

        let mut poly = LwPolyline::new();
        poly.common.layer = "A-AREA".to_string();
        poly.is_closed = true;
        for (x, y) in [(0.0, 0.0), (100.0, 0.0), (100.0, 50.0), (0.0, 50.0)] {
            poly.add_point(Vector2::new(x, y));
        }
        doc.add_entity(EntityType::LwPolyline(poly)).unwrap();

        let mut t1 = Text::default();
        t1.common.layer = "A-ANNO".to_string();
        t1.value = "ROOM 101".to_string();
        t1.insertion_point = Vector3::new(20.0, 20.0, 0.0);
        t1.height = 5.0;
        doc.add_entity(EntityType::Text(t1)).unwrap();

        let mut m1 = MText::default();
        m1.common.layer = "A-NOTE".to_string();
        m1.value = "NOTES:\\P1. M10 anchor\\P2. M10 washer".to_string();
        m1.insertion_point = Vector3::new(150.0, 50.0, 0.0);
        m1.height = 5.0;
        doc.add_entity(EntityType::MText(Box::new(m1))).unwrap();

        let mut d1 = DimensionAligned::new(
            Vector3::new(0.0, 0.0, 0.0),
            Vector3::new(100.0, 0.0, 0.0),
        );
        d1.base.common.layer = "A-DIM".to_string();
        d1.base.text_middle_point = Vector3::new(50.0, -10.0, 0.0);
        d1.base.text = "999".to_string();
        doc.add_entity(EntityType::Dimension(Box::new(
            acadrust::entities::Dimension::Aligned(d1),
        )))
        .unwrap();

        let tmp = std::env::temp_dir().join(format!("cadpeek_mcp_test_{}", std::process::id()));
        fs::create_dir_all(&tmp).unwrap();
        let dxf_path = tmp.join("sample.dxf");
        acadrust::DxfWriter::new(&doc).write_to_file(&dxf_path).unwrap();
        let dxf_str = dxf_path.to_str().unwrap();

        // 1. cad_inspect with fields preserves ok and safety flags
        let ins_req = json!({
            "jsonrpc": "2.0", "id": 10, "method": "tools/call",
            "params": { "name": "cad_inspect", "arguments": { "file": dxf_str, "fields": "bbox" } }
        });
        let ins_resp: Value =
            serde_json::from_str(&handle_mcp_message(&ins_req.to_string()).unwrap()).unwrap();
        assert_eq!(ins_resp["result"]["isError"], false);
        let ins_body: Value =
            serde_json::from_str(ins_resp["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(ins_body["ok"], true);
        assert!(ins_body.get("dims_total").is_some());
        assert!(ins_body.get("dims_truncated").is_some());
        assert!(ins_body.get("probe").is_none());

        // 2. cad_query
        let q_req = json!({
            "jsonrpc": "2.0", "id": 11, "method": "tools/call",
            "params": { "name": "cad_query", "arguments": { "file": dxf_str, "layers": ["A-WALL"], "types": "LINE" } }
        });
        let q_resp: Value =
            serde_json::from_str(&handle_mcp_message(&q_req.to_string()).unwrap()).unwrap();
        let q_body: Value =
            serde_json::from_str(q_resp["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(q_body["ok"], true);
        assert_eq!(q_body["total"], 1);
        assert_eq!(q_body["entities"][0]["etype"], "LINE");

        // 3. cad_loops
        let lp_req = json!({
            "jsonrpc": "2.0", "id": 12, "method": "tools/call",
            "params": { "name": "cad_loops", "arguments": { "file": dxf_str, "min_area": 100.0 } }
        });
        let lp_resp: Value =
            serde_json::from_str(&handle_mcp_message(&lp_req.to_string()).unwrap()).unwrap();
        let lp_body: Value =
            serde_json::from_str(lp_resp["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(lp_body["ok"], true);
        assert!(lp_body["total"].as_u64().unwrap() >= 1);

        // 4. cad_crop with labels_json exports real pixel_bbox & norm_bbox
        let jpg_path = tmp.join("crop.jpg");
        let labels_path = tmp.join("labels.json");
        let cr_req = json!({
            "jsonrpc": "2.0", "id": 13, "method": "tools/call",
            "params": {
                "name": "cad_crop",
                "arguments": {
                    "file": dxf_str,
                    "out": jpg_path.to_str().unwrap(),
                    "labels_json": labels_path.to_str().unwrap()
                }
            }
        });
        let cr_resp: Value =
            serde_json::from_str(&handle_mcp_message(&cr_req.to_string()).unwrap()).unwrap();
        assert_eq!(cr_resp["result"]["isError"], false);
        let lbl_val: Value =
            serde_json::from_str(&fs::read_to_string(&labels_path).unwrap()).unwrap();
        assert!(lbl_val["label_count"].as_u64().unwrap() >= 1);
        assert!(lbl_val["labels"][0]["pixel_bbox"].is_array());
        assert!(lbl_val["labels"][0]["norm_bbox"].is_array());

        // 5. cad_svg, cad_pdf, cad_annotate, cad_stats, cad_audit
        let svg_path = tmp.join("out.svg");
        let svg_req = json!({
            "jsonrpc": "2.0", "id": 14, "method": "tools/call",
            "params": { "name": "cad_svg", "arguments": { "file": dxf_str, "out": svg_path.to_str().unwrap() } }
        });
        let svg_resp: Value =
            serde_json::from_str(&handle_mcp_message(&svg_req.to_string()).unwrap()).unwrap();
        assert_eq!(svg_resp["result"]["isError"], false);
        assert!(svg_path.exists());

        let pdf_path = tmp.join("out.pdf");
        let pdf_req = json!({
            "jsonrpc": "2.0", "id": 15, "method": "tools/call",
            "params": { "name": "cad_pdf", "arguments": { "file": dxf_str, "out": pdf_path.to_str().unwrap() } }
        });
        let pdf_resp: Value =
            serde_json::from_str(&handle_mcp_message(&pdf_req.to_string()).unwrap()).unwrap();
        assert_eq!(pdf_resp["result"]["isError"], false);
        assert!(pdf_path.exists());

        let ann_path = tmp.join("ann.dxf");
        let ann_req = json!({
            "jsonrpc": "2.0", "id": 16, "method": "tools/call",
            "params": {
                "name": "cad_annotate",
                "arguments": {
                    "file": dxf_str,
                    "out": ann_path.to_str().unwrap(),
                    "notes": [{ "x": 10.0, "y": 10.0, "message": "Check corner" }],
                    "include_audit": true
                }
            }
        });
        let ann_resp: Value =
            serde_json::from_str(&handle_mcp_message(&ann_req.to_string()).unwrap()).unwrap();
        assert_eq!(ann_resp["result"]["isError"], false);
        assert!(ann_path.exists());

        // 6. cad_stats csv_dir emits UTF-8-SIG BOM
        let csv_out = tmp.join("stats_csv");
        let st_req = json!({
            "jsonrpc": "2.0", "id": 17, "method": "tools/call",
            "params": {
                "name": "cad_stats",
                "arguments": {
                    "file": dxf_str,
                    "csv_dir": csv_out.to_string_lossy()
                }
            }
        });
        let st_raw = handle_mcp_message(&st_req.to_string()).unwrap_or_default();
        let st_resp: Value = serde_json::from_str(&st_raw).unwrap_or(Value::Null);
        assert_eq!(st_resp["result"]["isError"], false);
        assert!(fs::read_to_string(csv_out.join("blocks.csv"))
            .unwrap_or_default()
            .starts_with('\u{feff}'));
        assert!(fs::read_to_string(csv_out.join("layers.csv"))
            .unwrap_or_default()
            .starts_with('\u{feff}'));

        // 7. New core tools under default "core" profile: cad_measure, cad_render, cad_audit (with embedded health), cad_query --text, and legacy cad_search
        let ms_loops_req = json!({
            "jsonrpc": "2.0", "id": 18, "method": "tools/call",
            "params": { "name": "cad_measure", "arguments": { "file": dxf_str, "loops": true, "min_area": 100.0 } }
        });
        let ms_loops_resp: Value =
            serde_json::from_str(&handle_mcp_message(&ms_loops_req.to_string()).unwrap()).unwrap();
        assert_eq!(ms_loops_resp["result"]["isError"], false);
        let ms_loops_body: Value = serde_json::from_str(
            ms_loops_resp["result"]["content"][0]["text"].as_str().unwrap(),
        )
        .unwrap();
        assert_eq!(ms_loops_body["ok"], true);
        assert!(ms_loops_body["total"].as_u64().unwrap() >= 1);

        let ms_bom_req = json!({
            "jsonrpc": "2.0", "id": 19, "method": "tools/call",
            "params": { "name": "cad_measure", "arguments": { "file": dxf_str } }
        });
        let ms_bom_resp: Value =
            serde_json::from_str(&handle_mcp_message(&ms_bom_req.to_string()).unwrap()).unwrap();
        assert_eq!(ms_bom_resp["result"]["isError"], false);

        let ren_jpg_path = tmp.join("render_out.jpg");
        let ren_svg_path = tmp.join("render_out.svg");
        let ren_pdf_path = tmp.join("render_out.pdf");
        for (req_id, out_p) in [(20, &ren_jpg_path), (21, &ren_svg_path), (22, &ren_pdf_path)] {
            let ren_req = json!({
                "jsonrpc": "2.0", "id": req_id, "method": "tools/call",
                "params": { "name": "cad_render", "arguments": { "file": dxf_str, "out": out_p.to_str().unwrap() } }
            });
            let ren_resp: Value =
                serde_json::from_str(&handle_mcp_message(&ren_req.to_string()).unwrap()).unwrap();
            assert_eq!(ren_resp["result"]["isError"], false);
            assert!(out_p.exists());
        }

        let au_req = json!({
            "jsonrpc": "2.0", "id": 23, "method": "tools/call",
            "params": { "name": "cad_audit", "arguments": { "file": dxf_str } }
        });
        let au_resp: Value =
            serde_json::from_str(&handle_mcp_message(&au_req.to_string()).unwrap()).unwrap();
        assert_eq!(au_resp["result"]["isError"], false);
        let au_body: Value =
            serde_json::from_str(au_resp["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(au_body["ok"], true);
        assert!(au_body["health"]["status"].is_string());
        assert!(au_body["health"]["finding_count"].is_number());
        assert!(au_body["health"]["findings"].is_array());
        assert!(au_body["dim_anomalies"].is_array());

        let sr_req = json!({
            "jsonrpc": "2.0", "id": 24, "method": "tools/call",
            "params": { "name": "cad_search", "arguments": { "file": dxf_str, "pattern": "ROOM" } }
        });
        let sr_resp: Value =
            serde_json::from_str(&handle_mcp_message(&sr_req.to_string()).unwrap()).unwrap();
        assert_eq!(sr_resp["result"]["isError"], false);
        let sr_body: Value =
            serde_json::from_str(sr_resp["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert!(sr_body["hit_count"].as_u64().unwrap() >= 1);

        let qt_req = json!({
            "jsonrpc": "2.0", "id": 25, "method": "tools/call",
            "params": { "name": "cad_query", "arguments": { "file": dxf_str, "text": "ROOM" } }
        });
        let qt_resp: Value =
            serde_json::from_str(&handle_mcp_message(&qt_req.to_string()).unwrap()).unwrap();
        assert_eq!(qt_resp["result"]["isError"], false);
        let qt_body: Value =
            serde_json::from_str(qt_resp["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert!(qt_body["hit_count"].as_u64().unwrap() >= 1);

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_mcp_oversized_content_length_returns_32600_with_content_length_framing() {
        let oversized = MAX_MCP_MESSAGE_BYTES + 1;
        let payload = format!("Content-Length: {oversized}\r\n\r\n");
        let mut cursor = Cursor::new(payload.as_bytes());
        let mut out = Vec::new();
        assert!(run_mcp_stdio_with_rw(&mut cursor, &mut out).is_ok());
        let resp_str = String::from_utf8(out).unwrap_or_default();
        assert!(resp_str.starts_with("Content-Length: "));
        let body = resp_str.split("\r\n\r\n").nth(1).unwrap_or("");
        let val: Value = serde_json::from_str(body).unwrap_or(Value::Null);
        assert_eq!(val["error"]["code"], -32600);
    }

    #[test]
    fn test_mcp_norm_validation_and_schema_no_rotate_fields() {
        let raw_core_tools = handle_mcp_message(r#"{"jsonrpc":"2.0","id":30,"method":"tools/list"}"#)
            .unwrap_or_default();
        let core_val: Value = serde_json::from_str(&raw_core_tools).unwrap_or(Value::Null);
        let core_tools = core_val["result"]["tools"].as_array().cloned().unwrap_or_default();
        for name in ["cad_query", "cad_measure", "cad_render", "cad_annotate"] {
            let t = core_tools.iter().find(|item| item["name"] == name);
            assert!(t.is_some(), "missing core tool {name}");
            if let Some(tool) = t {
                assert!(tool["inputSchema"]["properties"]["no_rotate"].is_object());
                if name == "cad_annotate" {
                    assert!(tool["inputSchema"]["properties"]["layout"].is_object());
                }
            }
        }

        let raw_full_tools = handle_mcp_message_with_profile(
            r#"{"jsonrpc":"2.0","id":31,"method":"tools/list"}"#,
            "full",
        )
        .unwrap_or_default();
        let full_val: Value = serde_json::from_str(&raw_full_tools).unwrap_or(Value::Null);
        let full_tools = full_val["result"]["tools"].as_array().cloned().unwrap_or_default();
        for name in ["cad_query", "cad_loops", "cad_annotate"] {
            let t = full_tools.iter().find(|item| item["name"] == name);
            assert!(t.is_some());
            if let Some(tool) = t {
                assert!(tool["inputSchema"]["properties"]["no_rotate"].is_object());
                if name == "cad_annotate" {
                    assert!(tool["inputSchema"]["properties"]["layout"].is_object());
                }
            }
        }

        let bad_norm_args = json!({ "file": "dummy.dwg", "norm": "0.0,0.0,1.5,1.0" });
        let err = resolve_bbox_or_norm_cached(&bad_norm_args, "dummy.dwg", "auto", true).err();
        assert!(err
            .as_deref()
            .is_some_and(|m| m.contains("--norm expects normalized [0.0..1.0] fractions")));
        assert_eq!(
            classify_mcp_error(err.as_deref().unwrap_or("")),
            "INVALID_BBOX"
        );
    }

    #[test]
    fn test_mcp_domain_profiles_aec_and_mcad() {
        let aec_raw = handle_mcp_message_with_profile(
            r#"{"jsonrpc":"2.0","id":40,"method":"tools/list"}"#,
            "aec",
        )
        .unwrap();
        let aec_val: Value = serde_json::from_str(&aec_raw).unwrap();
        let aec_tools = aec_val["result"]["tools"].as_array().unwrap();
        assert_eq!(aec_tools.len(), 10);
        let aec_names: Vec<&str> = aec_tools
            .iter()
            .filter_map(|t| t["name"].as_str())
            .collect();
        assert!(aec_names.contains(&"cad_axes"));
        assert!(aec_names.contains(&"cad_cross_check"));
        assert!(aec_names.contains(&"cad_overlay_check"));

        let mcad_raw = handle_mcp_message_with_profile(
            r#"{"jsonrpc":"2.0","id":41,"method":"tools/list"}"#,
            "mcad",
        )
        .unwrap();
        let mcad_val: Value = serde_json::from_str(&mcad_raw).unwrap();
        let mcad_tools = mcad_val["result"]["tools"].as_array().unwrap();
        assert_eq!(mcad_tools.len(), 8);
        assert!(mcad_tools.iter().any(|t| t["name"] == "cad_pmi"));
    }
}
