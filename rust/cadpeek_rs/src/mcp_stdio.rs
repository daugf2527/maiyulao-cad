//! Native pure-Rust JSON-RPC 2.0 `stdio` MCP server for `maiyulao-cad`.
//!
//! Exposes the embedded JS/TS CAD compiler tool `cad_eval` and workflow prompts.
//! Supports both newline-delimited JSON-RPC 2.0 and `Content-Length: N\r\n\r\n`
//! LSP/MCP framing on `stdin`, writing matching JSON-RPC 2.0 responses to `stdout`.

use crate::error_classify::{CadError, CadErrorCode};
use crate::CORE_VERSION;
use serde_json::{json, Value};
use std::fs;
use std::io::{self, BufRead, Read, Write};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::Arc;

const MCP_PROTOCOL_VERSION: &str = "2024-11-05";
pub const MAX_MCP_MESSAGE_BYTES: usize = 32 * 1024 * 1024;
const MAX_MCP_HEADER_LINES: usize = 64;
const MAX_MCP_HEADER_LINE_BYTES: usize = 16 * 1024;

/// MCP protocol revisions accepted by `initialize`, oldest first; ordering is used for
/// capability gating. Sessions that never initialize use the default (oldest) revision.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum McpProtocol {
    #[default]
    V2024_11_05,
    V2025_06_18,
    V2025_11_25,
}

impl McpProtocol {
    /// Every supported revision, oldest first.
    pub const SUPPORTED: [McpProtocol; 3] =
        [Self::V2024_11_05, Self::V2025_06_18, Self::V2025_11_25];

    /// The `protocolVersion` wire string of this revision.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::V2024_11_05 => MCP_PROTOCOL_VERSION,
            Self::V2025_06_18 => "2025-06-18",
            Self::V2025_11_25 => "2025-11-25",
        }
    }

    /// The newest supported revision not later than a YYYY-MM-DD request; a missing or
    /// malformed version, or a date before every supported revision, gets the default.
    pub fn negotiate(requested: Option<&str>) -> McpProtocol {
        let Some(date) = requested.filter(|v| is_revision_date(v)) else {
            return Self::default();
        };
        // YYYY-MM-DD strings sort lexicographically in date order.
        Self::SUPPORTED
            .into_iter()
            .rev()
            .find(|p| p.as_str() <= date)
            .unwrap_or_default()
    }

    /// Whether `outputSchema` / `structuredContent` may be sent: revision 2025-06-18 or later
    /// and the `CADPEEK_MCP_STRUCTURED` switch not turned off.
    pub fn structured(self) -> bool {
        self >= McpProtocol::V2025_06_18 && structured_output_enabled()
    }
}

/// Whether `v` is a protocol revision date: exactly `YYYY-MM-DD` in ASCII digits, month
/// 01-12 and day 01-31 (days are not checked against the month).
fn is_revision_date(v: &str) -> bool {
    let b = v.as_bytes();
    let two = |at: usize| match (b[at], b[at + 1]) {
        (h @ b'0'..=b'9', l @ b'0'..=b'9') => Some(u32::from(h - b'0') * 10 + u32::from(l - b'0')),
        _ => None,
    };
    b.len() == 10
        && b[..4].iter().all(u8::is_ascii_digit)
        && b[4] == b'-'
        && b[7] == b'-'
        && two(5).is_some_and(|month| (1..=12).contains(&month))
        && two(8).is_some_and(|day| (1..=31).contains(&day))
}

/// `CADPEEK_MCP_STRUCTURED=0` (surrounding whitespace ignored) turns structured output off;
/// unset or any other value keeps it on.
pub fn structured_output_enabled() -> bool {
    cad_runtime::runtime_config::RuntimeConfig::from_env().mcp_structured
}

/// Capacity shared by all MCP response frames in flight: `MAIYULAO_MCP_OUTPUT_MB` / `CADPEEK_MCP_OUTPUT_MB`
/// (whole MiB, default 64).
pub fn mcp_output_capacity_bytes() -> usize {
    cad_runtime::runtime_config::RuntimeConfig::from_env().mcp_output_bytes()
}

/// Size limit of one tool result frame: `MAIYULAO_MCP_RESULT_MB` / `CADPEEK_MCP_RESULT_MB` (whole MiB, default 6; 0 means
/// the default), never above the in-flight capacity or 32 MiB.
pub fn mcp_result_limit_bytes() -> usize {
    let cfg = cad_runtime::runtime_config::RuntimeConfig::from_env();
    output::effective_result_limit(cfg.mcp_result_bytes(), cfg.mcp_output_bytes())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WireFraming {
    Newline,
    ContentLength,
}

/// Encode raw bytes as standard RFC 4648 base64 via the `base64` crate (SIMD-accelerated).
pub fn base64_encode(bytes: &[u8]) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

#[derive(Debug, Clone)]
struct McpFrameError {
    message: String,
    framing: WireFraming,
    code: i64,
    recoverable: bool,
}

enum BoundedLineResult {
    Eof,
    Line,
    TooLong(usize),
    InvalidUtf8,
}

pub(crate) fn strip_optional_utf8_bom(s: &str) -> &str {
    s.strip_prefix('\u{feff}').unwrap_or(s)
}

fn is_lsp_header_start(trimmed: &str) -> bool {
    let Some((name, _)) = trimmed.split_once(':') else {
        return false;
    };
    let field = name.trim();
    field.eq_ignore_ascii_case("content-length") || field.eq_ignore_ascii_case("content-type")
}

fn is_valid_http_header_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Read at most `max_bytes` bytes of a single line from `reader`, preventing unbounded heap
/// allocation when an untrusted client omits newline terminators and checking byte length
/// before UTF-8 validation so multi-byte codepoints split at `max_bytes` still report `TooLong`.
fn read_line_bounded<R: BufRead>(
    reader: &mut R,
    buf: &mut String,
    max_bytes: usize,
) -> io::Result<BoundedLineResult> {
    buf.clear();
    let limit = (max_bytes as u64).saturating_add(1);
    let mut raw = Vec::new();
    let n = reader.take(limit).read_until(b'\n', &mut raw)?;
    if n == 0 {
        return Ok(BoundedLineResult::Eof);
    }
    if n > max_bytes && !raw.ends_with(b"\n") {
        return Ok(BoundedLineResult::TooLong(n));
    }
    let mut trimmed_len = raw.len();
    while trimmed_len > 0 && matches!(raw[trimmed_len - 1], b'\r' | b'\n') {
        trimmed_len -= 1;
    }
    if trimmed_len > max_bytes {
        return Ok(BoundedLineResult::TooLong(trimmed_len));
    }
    match String::from_utf8(raw) {
        Ok(s) => {
            *buf = s;
            Ok(BoundedLineResult::Line)
        }
        Err(_) => Ok(BoundedLineResult::InvalidUtf8),
    }
}

fn read_next_mcp_message_ex<R: BufRead>(
    reader: &mut R,
) -> Result<Option<(String, WireFraming)>, McpFrameError> {
    let mut first_line = String::new();
    loop {
        match read_line_bounded(reader, &mut first_line, MAX_MCP_MESSAGE_BYTES).map_err(|e| {
            McpFrameError {
                message: format!("MCP stdin read failed: {e}"),
                framing: WireFraming::Newline,
                code: -32700,
                recoverable: false,
            }
        })? {
            BoundedLineResult::Eof => return Ok(None),
            BoundedLineResult::TooLong(n) => {
                return Err(McpFrameError {
                    message: format!(
                        "Message too large: line length >= {n} exceeds maximum allowed {MAX_MCP_MESSAGE_BYTES} bytes"
                    ),
                    framing: WireFraming::Newline,
                    code: -32600,
                    recoverable: false,
                });
            }
            BoundedLineResult::InvalidUtf8 => {
                return Err(McpFrameError {
                    message: "Parse error: MCP request line is not valid UTF-8".to_string(),
                    framing: WireFraming::Newline,
                    code: -32700,
                    recoverable: true,
                });
            }
            BoundedLineResult::Line => {}
        }
        if first_line.starts_with('\u{feff}') {
            first_line.drain(..'\u{feff}'.len_utf8());
        }
        let trimmed = strip_optional_utf8_bom(first_line.trim());
        if trimmed.is_empty() {
            continue;
        }
        // Only enter LSP/MCP Content-Length header framing when the line explicitly starts
        // with `Content-Length:` or `Content-Type:` (case-insensitive). All other lines
        // (JSON objects, bare `null`/`123`/arrays, or malformed garbage) are handled as
        // single newline-delimited frames so malformed first lines never wedge the session.
        if !is_lsp_header_start(trimmed) {
            if trimmed.len() > MAX_MCP_MESSAGE_BYTES {
                return Err(McpFrameError {
                    message: format!(
                        "Message too large: message length {} exceeds maximum allowed {} bytes",
                        trimmed.len(),
                        MAX_MCP_MESSAGE_BYTES
                    ),
                    framing: WireFraming::Newline,
                    code: -32600,
                    recoverable: false,
                });
            }
            first_line.truncate(first_line.trim_end().len());
            let lead_ws = first_line.len() - first_line.trim_start().len();
            if lead_ws > 0 {
                first_line.drain(..lead_ws);
            }
            if first_line.starts_with('\u{feff}') {
                first_line.drain(..'\u{feff}'.len_utf8());
            }
            let lead_after_bom = first_line.len() - first_line.trim_start().len();
            if lead_after_bom > 0 {
                first_line.drain(..lead_after_bom);
            }
            return Ok(Some((first_line, WireFraming::Newline)));
        }
        if trimmed.len() > MAX_MCP_HEADER_LINE_BYTES {
            return Err(McpFrameError {
                message: format!(
                    "Invalid Request: MCP header line length {} exceeds maximum {MAX_MCP_HEADER_LINE_BYTES} bytes",
                    trimmed.len()
                ),
                framing: WireFraming::ContentLength,
                code: -32600,
                recoverable: false,
            });
        }
        let mut saw_cl_header = false;
        let mut content_length: Option<usize> = match parse_content_length_header_checked(
            trimmed,
            &mut saw_cl_header,
        ) {
            Some(Ok(len)) => Some(len),
            Some(Err((code, recoverable, msg))) => {
                return Err(McpFrameError {
                    message: msg,
                    framing: WireFraming::ContentLength,
                    code,
                    recoverable,
                });
            }
            None => None,
        };
        let mut header_line = String::new();
        let mut header_count = 1usize;
        loop {
            match read_line_bounded(reader, &mut header_line, MAX_MCP_HEADER_LINE_BYTES).map_err(
                |e| McpFrameError {
                    message: format!("MCP header read failed: {e}"),
                    framing: WireFraming::ContentLength,
                    code: -32700,
                    recoverable: false,
                },
            )? {
                BoundedLineResult::Eof => {
                    return Err(McpFrameError {
                        message: "Parse error: unexpected EOF while reading MCP headers".to_string(),
                        framing: WireFraming::ContentLength,
                        code: -32700,
                        recoverable: false,
                    });
                }
                BoundedLineResult::TooLong(n) => {
                    return Err(McpFrameError {
                        message: format!(
                            "Invalid Request: MCP header line length >= {n} exceeds maximum {MAX_MCP_HEADER_LINE_BYTES} bytes"
                        ),
                        framing: WireFraming::ContentLength,
                        code: -32600,
                        recoverable: false,
                    });
                }
                BoundedLineResult::InvalidUtf8 => {
                    return Err(McpFrameError {
                        message: "Parse error: MCP header line is not valid UTF-8".to_string(),
                        framing: WireFraming::ContentLength,
                        code: -32700,
                        recoverable: true,
                    });
                }
                BoundedLineResult::Line => {}
            }
            let htrim = strip_optional_utf8_bom(header_line.trim());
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
            let Some((hname, _)) = htrim.split_once(':') else {
                return Err(McpFrameError {
                    message: format!("Parse error: malformed MCP header line '{htrim}'"),
                    framing: WireFraming::ContentLength,
                    code: -32700,
                    recoverable: true,
                });
            };
            if !is_valid_http_header_name(hname.trim()) {
                return Err(McpFrameError {
                    message: format!("Parse error: invalid MCP header field '{}'", hname.trim()),
                    framing: WireFraming::ContentLength,
                    code: -32700,
                    recoverable: true,
                });
            }
            if let Some(parsed) = parse_content_length_header_checked(htrim, &mut saw_cl_header) {
                match parsed {
                    Ok(len) => {
                        if content_length.is_none() {
                            content_length = Some(len);
                        }
                    }
                    Err((code, recoverable, msg)) => {
                        return Err(McpFrameError {
                            message: msg,
                            framing: WireFraming::ContentLength,
                            code,
                            recoverable,
                        });
                    }
                }
            }
        }
        let Some(len) = content_length else {
            return Err(McpFrameError {
                message: "Parse error: missing Content-Length header".to_string(),
                framing: WireFraming::ContentLength,
                code: -32700,
                recoverable: true,
            });
        };
        if len > MAX_MCP_MESSAGE_BYTES {
            return Err(McpFrameError {
                message: format!(
                    "Message too large: Content-Length {len} exceeds maximum allowed {MAX_MCP_MESSAGE_BYTES} bytes"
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
) -> Result<Option<(String, WireFraming)>, CadError> {
    read_next_mcp_message_ex(reader).map_err(|e| CadError::runtime(e.message))
}

fn parse_content_length_header_checked(
    line: &str,
    saw_cl_header: &mut bool,
) -> Option<Result<usize, (i64, bool, String)>> {
    let (name, val) = line.split_once(':')?;
    if name.trim().eq_ignore_ascii_case("content-length") {
        *saw_cl_header = true;
        let raw = val.trim();
        if !raw.is_empty() && raw.bytes().all(|b| b.is_ascii_digit()) {
            match raw.parse::<usize>() {
                Ok(len) => Some(Ok(len)),
                Err(_) => Some(Err((
                    -32600,
                    false,
                    format!(
                        "Message too large: Content-Length '{raw}' exceeds maximum allowed {MAX_MCP_MESSAGE_BYTES} bytes"
                    ),
                ))),
            }
        } else {
            Some(Err((
                -32700,
                true,
                format!("Parse error: invalid Content-Length value '{raw}'"),
            )))
        }
    } else {
        None
    }
}

/// Write a JSON-RPC 2.0 response string using the detected framing.
pub fn write_mcp_response<W: Write>(
    writer: &mut W,
    resp: &str,
    framing: WireFraming,
) -> Result<(), CadError> {
    match framing {
        WireFraming::Newline => {
            writer
                .write_all(resp.as_bytes())
                .map_err(|e| CadError::runtime(format!("MCP stdout write failed: {e}")))?;
            writer
                .write_all(b"\n")
                .map_err(|e| CadError::runtime(format!("MCP stdout newline failed: {e}")))?;
        }
        WireFraming::ContentLength => {
            let header = format!("Content-Length: {}\r\n\r\n", resp.len());
            writer
                .write_all(header.as_bytes())
                .map_err(|e| CadError::runtime(format!("MCP stdout header write failed: {e}")))?;
            writer
                .write_all(resp.as_bytes())
                .map_err(|e| CadError::runtime(format!("MCP stdout body write failed: {e}")))?;
        }
    }
    writer
        .flush()
        .map_err(|e| CadError::runtime(format!("MCP stdout flush failed: {e}")))
}

pub(crate) use cad_kernel::request_ctx::{
    current_request, request_cancelled, with_request, CancelFlag, RequestContext,
};


mod output;
mod policy;
mod prompts;
mod runtime;

pub use policy::{validate_workspace_arg, McpServerConfig, OutputTargetKind};

fn mcp_worker_count() -> usize {
    if let Some(n) = cad_runtime::runtime_config::RuntimeConfig::from_env().mcp_workers {
        return n.clamp(1, 8);
    }
    let cores = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(2);
    cores.clamp(2, 4)
}

pub fn run_mcp_stdio_with_rw_config<R: BufRead, W: Write + Send>(
    reader: &mut R,
    writer: &mut W,
    config: McpServerConfig,
) -> Result<(), CadError> {
    crate::ensure_domain_hooks_registered();
    runtime::serve(
        reader,
        writer,
        Arc::new(runtime::Server::with_config(config)),
    )
}

pub fn run_mcp_stdio_with_rw<R: BufRead, W: Write + Send>(
    reader: &mut R,
    writer: &mut W,
) -> Result<(), CadError> {
    run_mcp_stdio_with_rw_config(reader, writer, McpServerConfig::default())
}

/// Run the blocking JSON-RPC 2.0 `stdio` MCP server loop with explicit security configuration.
pub fn run_mcp_stdio_with_config(config: McpServerConfig) -> Result<(), CadError> {
    runtime::stdio_with_config(config)
}

/// Run the blocking JSON-RPC 2.0 `stdio` MCP server loop exposing `cad_eval`.
pub fn run_mcp_stdio() -> Result<(), CadError> {
    run_mcp_stdio_with_config(McpServerConfig::default())
}

/// Run the blocking JSON-RPC 2.0 `stdio` MCP server loop until EOF.
pub fn run_mcp_stdio_server() -> Result<(), CadError> {
    run_mcp_stdio()
}

/// Process a single JSON-RPC 2.0 message using the default [`McpServerConfig`].
///
/// Notifications (missing `id` or `notifications/*` methods) return `None` per JSON-RPC 2.0.
pub fn handle_mcp_message(raw_line: &str) -> Option<String> {
    handle_mcp_message_with_config(raw_line, &McpServerConfig::default())
}

/// Process a single JSON-RPC 2.0 message under an explicit [`McpServerConfig`].
pub fn handle_mcp_message_with_config(raw_line: &str, config: &McpServerConfig) -> Option<String> {
    let cleaned = strip_optional_utf8_bom(raw_line.trim_start());
    let req: Value = match serde_json::from_str(cleaned) {
        Ok(v) => v,
        Err(e) => {
            return Some(jsonrpc_error(
                Value::Null,
                -32700,
                &format!("Parse error: {e}"),
            ));
        }
    };
    handle_request_with_config(&req, config, McpProtocol::default())
}

fn handle_request_with_config(
    req: &Value,
    config: &McpServerConfig,
    _protocol: McpProtocol,
) -> Option<String> {
    let Some(obj) = req.as_object() else {
        return Some(jsonrpc_error(
            Value::Null,
            -32600,
            "Invalid Request: expected JSON object",
        ));
    };

    let id_opt = obj.get("id");
    if id_opt.is_some_and(|id| !runtime::valid_id(id)) {
        return Some(jsonrpc_error(Value::Null, -32600, "Invalid Request: invalid id"));
    }
    let Some(method) = obj.get("method").and_then(|v| v.as_str()) else {
        return Some(jsonrpc_error(
            id_opt.cloned().unwrap_or(Value::Null),
            -32600,
            "Invalid Request: missing 'method'",
        ));
    };

    if method.starts_with("notifications/") || id_opt.is_none() {
        return None;
    }

    let id = id_opt.cloned().unwrap_or(Value::Null);
    let params = obj.get("params");

    match method {
        "initialize" => {
            let negotiated_ver = McpProtocol::negotiate(
                params
                    .and_then(|p| p.get("protocolVersion"))
                    .and_then(|v| v.as_str()),
            )
            .as_str();
            Some(jsonrpc_ok(
                id,
                json!({
                    "protocolVersion": negotiated_ver,
                    "capabilities": {
                        "tools": {},
                        "prompts": {}
                    },
                    "serverInfo": {
                        "name": "maiyulao-cad",
                        "version": CORE_VERSION
                    },
                    "instructions": "Use `cad_eval` to run JavaScript/TypeScript in-process against the pure-Rust CAD kernel via global `cad`. Prefer `const doc = cad.open(path)` to reuse the in-memory document cache, filter in Rust (`doc.entities/rawEntities/texts/dimensions/inserts/loops/duplicateSegments`), pass `{ include_hidden: true }` when inspecting frozen/off layers, pass a directory path to `cad.audit(dirPath)` for multi-sheet project consistency, use `cad.sketch()` for 2D constraint solving and `cad.ir()` for parametric dependency graphs, return `doc.render('preview.jpg', ...)` to inspect drawings visually, and call `cad.dts()` for the full TypeScript API declaration."
                }),
            ))
        }
        "ping" => Some(jsonrpc_ok(id, json!({}))),
        "tools/list" => Some(jsonrpc_ok(id, json!({ "tools": mcp_tool_definitions() }))),
        "tools/call" => {
            let budget = Default::default();
            let body = handle_tools_call(&id, params, &budget, config)
                .map(|(text, _permit)| text)
                .unwrap_or_else(|| runtime::output_exceeded(&id));
            Some(body)
        }
        "resources/list" => Some(jsonrpc_ok(id, json!({ "resources": [] }))),
        "resources/templates/list" => Some(jsonrpc_ok(id, json!({ "resourceTemplates": [] }))),
        "resources/read" => Some(output::resource_not_found(
            &id,
            params.and_then(|p| p.get("uri")).unwrap_or(&Value::Null),
        )
        .to_string()),
        "prompts/list" => Some(jsonrpc_ok(id, prompts::prompts_list())),
        "prompts/get" => Some(match prompts::prompts_get(params) {
            Ok(result) => jsonrpc_ok(id, result),
            Err(err) => jsonrpc_error(id, -32602, err.message()),
        }),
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
    .unwrap_or_else(|e| jsonrpc_error(Value::Null, -32603, &format!("Serialization error: {e}")))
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
        r#"{"jsonrpc":"2.0","id":null,"error":{"code":-32603,"message":"Serialization error"}}"#
            .to_string()
    })
}

fn check_call(params: Option<&Value>) -> Result<(&str, Option<&Value>), &'static str> {
    let Some(params) = params.and_then(Value::as_object) else {
        return Err("Invalid params: expected object");
    };
    let Some(tool_name) = params.get("name").and_then(Value::as_str) else {
        return Err("Invalid params: missing tool 'name'");
    };
    match params.get("arguments") {
        None | Some(Value::Null) => Ok((tool_name, None)),
        Some(args @ Value::Object(_)) => Ok((tool_name, Some(args))),
        Some(_) => Err("Invalid params: tool 'arguments' must be an object"),
    }
}

fn handle_tools_call(
    id: &Value,
    params: Option<&Value>,
    budget: &Arc<output::Budget>,
    config: &McpServerConfig,
) -> Option<(String, Option<output::Permit>)> {
    let (tool_name, args) = match check_call(params) {
        Ok(call) => call,
        Err(message) => return Some((jsonrpc_error(id.clone(), -32602, message), None)),
    };
    if tool_name != "cad_eval" {
        return Some((
            jsonrpc_error(id.clone(), -32602, &format!("UnknownTool: '{tool_name}'")),
            None,
        ));
    }
    let empty_args = Value::Object(serde_json::Map::new());
    let args = args.unwrap_or(&empty_args);
    let res = run_cad_eval(args, config)?;
    let call = output::Call {
        tool: tool_name,
        args: Some(args),
    };
    output::encode(budget, id, &call, res).map(|(body, permit)| (body, Some(permit)))
}

fn run_cad_eval(
    args: &Value,
    config: &McpServerConfig,
) -> Option<Result<(Value, Option<Vec<u8>>), output::ToolFailure>> {
    let trace = crate::cad_trace::IdentityTrace::begin("mcp", "eval");
    let outcome = catch_unwind(AssertUnwindSafe(|| {
        validate_cad_eval_args(args)?;
        let _xref_guard =
            crate::fidelity_ext::enter_allow_external_xrefs(config.allow_external_xrefs);
        tool_cad_eval(args, config)
    }));
    if crate::cad_trace::is_recording_flow() {
        match &outcome {
            Ok(Ok((val, img))) => {
                let bytes = serde_json::to_string(val).map_or(0, |s| s.len());
                let img_bytes = img.as_ref().map_or(0, Vec::len);
                crate::cad_trace::record_step(
                    "mcp.reply",
                    "eval",
                    &format!("ok,bytes={bytes},img={img_bytes}"),
                );
            }
            Ok(Err(err)) => {
                let code = err.code().as_str();
                crate::cad_trace::mark_outcome(false, code);
                crate::cad_trace::record_step("mcp.reply", "eval", &format!("ERR:{code}"));
            }
            Err(_) => {
                crate::cad_trace::mark_outcome(false, "INTERNAL_PANIC");
                crate::cad_trace::record_step("mcp.reply", "eval", "ERR:INTERNAL_PANIC");
            }
        }
    }
    drop(trace);
    if request_cancelled() {
        return None;
    }
    Some(match outcome {
        Ok(r) => r.map_err(|err| output::ToolFailure::from_cad_error(err, None)),
        Err(payload) => {
            let msg = if let Some(s) = payload.downcast_ref::<&str>() {
                (*s).to_string()
            } else if let Some(s) = payload.downcast_ref::<String>() {
                s.clone()
            } else {
                "Unexpected internal panic during tool execution".to_string()
            };
            Err(output::ToolFailure {
                code: Some(CadErrorCode::RuntimeError),
                message: format!("InternalPanic: {msg}"),
                executed: None,
            })
        }
    })
}

impl From<CadError> for output::ToolFailure {
    fn from(err: CadError) -> Self {
        Self::from_cad_error(err, None)
    }
}

fn validate_cad_eval_args(args: &Value) -> Result<(), CadError> {
    let Some(obj) = args.as_object() else {
        return Err(CadError::invalid_args("arguments must be a JSON object"));
    };
    for (key, val) in obj {
        match key.as_str() {
            "code" => {
                if !val.is_string() {
                    return Err(CadError::invalid_args(
                        "argument 'code' expects a string",
                    ));
                }
            }
            "timeout_ms" => {
                if !val.is_null() && val.as_i64().is_none() && val.as_u64().is_none() {
                    return Err(CadError::invalid_args(
                        "argument 'timeout_ms' expects an integer",
                    ));
                }
            }
            other => {
                return Err(CadError::invalid_args(format!(
                    "unknown argument '{other}' for tool 'cad_eval'"
                )));
            }
        }
    }
    if obj.get("code").and_then(Value::as_str).is_none_or(|s| s.trim().is_empty()) {
        return Err(CadError::invalid_args("missing required parameter 'code'"));
    }
    Ok(())
}

fn classify_mcp_error(msg: &str) -> &'static str {
    crate::error_classify::classify_error_message(msg).code
}

fn req_str<'a>(args: &'a Value, key: &str) -> Result<&'a str, CadError> {
    match args.get(key) {
        Some(Value::String(s)) if !s.trim().is_empty() => Ok(s.trim()),
        _ => Err(CadError::invalid_args(format!(
            "missing required parameter '{key}'"
        ))),
    }
}

#[cfg(feature = "agent-compiler")]
fn find_eval_raster_out_path(val: &Value) -> Option<&str> {
    let is_raster = |s: &str| {
        let lower = s.trim().to_ascii_lowercase();
        lower.ends_with(".jpg") || lower.ends_with(".jpeg") || lower.ends_with(".png")
    };
    let obj = val.as_object()?;
    if let Some(p) = obj
        .get("out_path")
        .and_then(Value::as_str)
        .filter(|s| is_raster(s))
    {
        return Some(p);
    }
    for v in obj.values() {
        if let Some(p) = v
            .as_object()
            .and_then(|m| m.get("out_path"))
            .and_then(Value::as_str)
            .filter(|s| is_raster(s))
        {
            return Some(p);
        }
    }
    None
}

#[cfg(feature = "agent-compiler")]
fn extract_eval_inline_image(eval_out: &Value, config: &McpServerConfig) -> Option<Vec<u8>> {
    let result = eval_out.get("result")?;
    let raw_path = find_eval_raster_out_path(result)?;
    let resolved =
        policy::validate_mcp_output_path(raw_path, OutputTargetKind::File, &[], config).ok()?;
    let max_bytes = (mcp_result_limit_bytes() / 2).min(4 * 1024 * 1024);
    let meta = fs::metadata(&resolved).ok()?;
    if !meta.is_file() || meta.len() == 0 || (meta.len() as usize) > max_bytes {
        return None;
    }
    let bytes = fs::read(&resolved).ok()?;
    image::guess_format(&bytes).ok()?;
    Some(bytes)
}

fn eval_instruction_budget(timeout_ms: Option<u64>) -> usize {
    match timeout_ms {
        Some(ms) => (ms.clamp(1, 120_000) as usize).saturating_mul(500),
        None => 5_000_000,
    }
}

fn eval_with_wall_deadline<T>(timeout_ms: Option<u64>, run: impl FnOnce() -> T) -> T {
    let Some(ms) = timeout_ms.map(|m| m.clamp(1, 120_000)) else {
        return run();
    };
    let flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();
    let timer_flag = Arc::clone(&flag);
    let handle = std::thread::Builder::new()
        .name("cad-eval-deadline".to_owned())
        .spawn(move || {
            if let Err(std::sync::mpsc::RecvTimeoutError::Timeout) =
                done_rx.recv_timeout(std::time::Duration::from_millis(ms))
            {
                timer_flag.store(true, std::sync::atomic::Ordering::Relaxed);
            }
        })
        .ok();
    let out = cad_kernel::request_ctx::with_request(Some(flag), run);
    drop(done_tx);
    if let Some(h) = handle {
        let _ = h.join();
    }
    out
}

fn tool_cad_eval(
    args: &Value,
    config: &McpServerConfig,
) -> Result<(Value, Option<Vec<u8>>), CadError> {
    let code = req_str(args, "code")?;
    let timeout_ms = args.get("timeout_ms").and_then(Value::as_u64);
    #[cfg(feature = "agent-compiler")]
    {
        let max_instructions = eval_instruction_budget(timeout_ms);
        let ws = config
            .workspace
            .clone()
            .or_else(|| Some(config.startup_cwd.clone()));
        let opts = crate::compiler_host::CompilerEvalOpts {
            workspace: ws,
            max_instructions,
            filename: "cad_eval.js".to_owned(),
            ..Default::default()
        };
        let eval_out = eval_with_wall_deadline(timeout_ms, || {
            crate::compiler_host::eval_cad_script(code, &opts)
        })
        .map_err(|err_val| {
            let msg = serde_json::to_string(&err_val).unwrap_or_else(|_| {
                err_val
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("cad_eval execution failed")
                    .to_owned()
            });
            CadError::runtime(msg)
        })?;
        let img = extract_eval_inline_image(&eval_out, config);
        Ok((eval_out, img))
    }
    #[cfg(not(feature = "agent-compiler"))]
    {
        let _ = (code, timeout_ms, config);
        Err(CadError::unsupported(
            "cad_eval requires compiling with feature 'agent-compiler'",
        ))
    }
}

const CAD_EVAL_MCP_DESCRIPTION: &str = "\
Execute JavaScript/TypeScript in-process against the pure-Rust CAD kernel via global `cad` (zero external Node.js, zero Python/ODA). Return any JSON value or use `console.log()`. Call `cad.dts()` or `cad.help()` at runtime for the full TypeScript declaration. Returning a raster render result (`out_path` ending in `.jpg`/`.jpeg`/`.png`) automatically attaches the rendered image inline for visual inspection.

API CONTRACT (`globalThis.cad`):
- Open & cache drawing: `const doc = cad.open(path, { layout?, auto_rotate?, include_hidden?, max_file_bytes? })` -> `DrawingDoc`:
  - `doc.summary({ include_frames? })` -> `{ path, layout, units, insunits_code, bbox, bbox_unavailable_reason, visible_entity_count, hidden_layer_entity_count, hidden_by_layer, raw_top_level_entity_count, raw_top_level_hidden_count, layers: [{ name, frozen, off, hidden, color, visible_count, hidden_count, raw_top_level_count }], blocks: [{ name, count }], layouts: [{ name, raw_name, entities, annotations, direct_native_tables }], frame_count, frames_computed }` (fast direct metadata walk; set `include_frames: true` only when you need sheet-frame/titleblock detection)
  - `doc.hiddenLayers()` -> `{ hidden_layer_entity_count, hidden_by_layer }`
  - `doc.snapshotVersion()` -> string
  - `doc.entities({ type?, layer?, block?, bbox?, text?, regex?, include_hidden?, expand_blocks?, include_points?, limit? })` -> `EntityInfo[]` (`handle, type, layer, layer_hidden, layer_frozen, color, bbox, center?, start?, end?, radius?, length, area, perimeter?, closed, vertices?, loops?, vertices_omitted?, text?, height?, rotation?, block_name?, scale?, measurement?`)
  - `doc.rawEntities({ type?, layer?, block?, include_hidden?, offset?, limit? })` -> unexploded top-level space entities (counts each INSERT as 1)
  - `doc.texts({ layer?, regex?, include_hidden? })` -> `{ handle, type, layer, layer_hidden, layer_frozen, text, x, y, height, rotation, bbox }[]`
  - `doc.dimensions({ layer?, include_hidden? })` -> `{ handle, type, layer, display_text, numeric_text, actual_measurement, is_overridden, mismatch_delta, bbox }[]`
  - `doc.inserts({ block?, layer?, include_hidden? })` -> `{ handle, block, layer, x, y, scale, rotation, bbox, attrs }[]`
  - `doc.loops({ layer?, bbox? })` -> `{ index, layer, area, area_m2, perimeter, bbox, centroid, vertices }[]`
  - `doc.pointInLoop(x, y, { layer? })` -> `{ inside, loop_index, area }`
  - `doc.segments({ layer?, include_hidden? })` / `doc.duplicateSegments({ layer?, tol? })` / `doc.segmentRelations({ layer?, against_layer?, parallel_gap?, max_cap_len?, bbox? })` / `doc.viewports({ layout? })`
  - `doc.decompile({ include_hidden? })` -> `{ snapshot_version, units, layers, blocks, entities, code }`
  - `doc.decompileIR({ include_hidden? })` -> `ConstructionIR` dependency graph lifted from doc entities
  - `doc.beginEdit()` -> `EditTransaction`: `.move(targets, dx, dy)`, `.rotate(targets, cx, cy, angleDeg)`, `.scale(targets, cx, cy, factor)`, `.delete(targets)`, `.set(target, patch)`, `.protect({ layers?, handles?, tol? })`, `.commit(outPath)`
  - `doc.inspect(opts?)`, `doc.query(opts?)`, `doc.measure(opts?)`, `doc.audit(opts?)`, `doc.render(out, opts?)`, `doc.note(out, notes, opts?)`
- Parametric creation: `const d = new cad.Drawing({ units?: 'mm'|'m'|'in' })`:
  - `.layer(name, { color?, linetype?, plot? })`, `.line(x1,y1,x2,y2,opts?)`, `.circle(cx,cy,r,opts?)`, `.arc(cx,cy,r,startDeg,endDeg,opts?)`
  - `.rect(x,y,w,h,opts?)`, `.centeredRect(cx,cy,w,h,opts?)`, `.offsetRect(x,y,w,h,delta,opts?)`, `.polyline(pts,{closed?,bulges?,layer?})`, `.offsetPolyline(pts,delta,opts?)`
  - `.text(x,y,val,opts?)`, `.mtext(x,y,val,opts?)`, `.linearDim(p1,p2,{offset?,layer?,text?,axis?})`, `.block(name, builderFn, {base_point?})`, `.insert(block,x,y,{layer?,scale?,rotation?,attrs?})`
  - `.polarArray(n, r, (i,x,y,deg)=>..., {center?,startDeg?,stepDeg?})`, `.axisGrid({xSpans,ySpans,origin?,overhang?})`, `.raw(specEntity)`, `.toSpec()`, `.save(outPath, opts?)`
  - `save()` writes the whole drawing and can be called again, e.g. for `.dxf` and `.dwg`. `outPath` must be a new file. After a wrong path or a missing definition, correct it and call `save()` again on the same object; if the content itself is invalid, `close()` the drawing and draw it again. Call `toSpec()` before the first `save()`.
- 2D constraint sketch solver: `cad.sketch(opts?)` / `cad.solveSketch(spec)` -> fluent `.point/.line/.circle/.arc` + constraints (`.fixed/.coincident/.distance/.horizontal/.vertical/.parallel/.perpendicular/.angle/.tangent/.radius/...`) -> `.solve()` (with DOF diagnostics) -> `.emitTo(doc, opts?)`
- Parametric dependency IR: `cad.ir(opts?)` / `cad.loadIR(json)` -> `.param/.params/.primitive/.sketch/.polarPattern/.linearPattern/.assert/.evaluate()/.patchParams(updates,{allow_protected?})/.patchNode(id,spec)/.inspect()/.toJSON()/.flatten()/.compileTo(outPath)`
- Top-level helpers: `cad.inspect(fileOrDir, opts?)`, `cad.query(path, opts?)`, `cad.measure(path, opts?)`, `cad.audit(fileOrProjectDir, opts?)` (pass dir for multi-sheet index/callout audit), `cad.diff(a, b, opts?)`, `cad.render(path, out, opts?)`, `cad.create(spec, out)`, `cad.edit(path, tx, out)`, `cad.note(path, out, notes)`, `cad.exportXlsx(outPath, spec)` (multi-sheet `.xlsx` with live formulas, `{col}` templates, `total` rows, status highlights & PNG/JPEG images), `cad.assert(cond, msg, detail?)`, `cad.checkAll(fns)`, `cad.assertProtected(before, after, {layers?,handles?,tol?})`, `cad.polarPoints(...)`, `cad.axisGrid(...)`, `cad.dts()`, `cad.help()`.

EXAMPLES:
1. Inspect & hidden layers: `const d = cad.open('plan.dxf'); return { s: d.summary(), hidden: d.texts({ include_hidden: true }).filter(t => t.layer_hidden) };`
2. Audit fake dims & duplicates: `const d = cad.open('plan.dxf'); return { fake: d.dimensions().filter(x => x.is_overridden && Math.abs(x.mismatch_delta) > 1), dup: d.duplicateSegments() };`
3. Parametric create: `const w = new cad.Drawing({ units: 'mm' }); w.circle(0,0,100,{layer:'OUTER'}); w.polarArray(8,80,(i,x,y)=>w.circle(x,y,9,{layer:'HOLES'})); return w.save('flange.dxf');`
4. Safe edit + visual check: `const d = cad.open('a.dxf'); const ms = d.inserts({ block: 'DOOR' }).filter(x => x.y > 1000); d.beginEdit().move(ms, 600, 0).protect({ layers: ['WALL'] }).commit('b.dxf'); return cad.render('b.dxf', 'b.jpg', { max_px: 1200, max_kb: 100 });`";

/// MCP `tools/list` array exposing only the embedded JS/TS compiler tool `cad_eval`.
pub fn mcp_tool_definitions() -> Value {
    json!([{
        "name": "cad_eval",
        "description": CAD_EVAL_MCP_DESCRIPTION,
        "inputSchema": {
            "type": "object",
            "properties": {
                "code": {
                    "type": "string",
                    "description": "JavaScript/TypeScript program using global `cad` (or `import * as cad from \"cad\"`). Return a value or use console.log()."
                },
                "timeout_ms": {
                    "type": "integer",
                    "description": "Optional execution time/instruction budget hint in milliseconds (default 30000)"
                }
            },
            "required": ["code"],
            "additionalProperties": false
        }
    }])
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
        write_mcp_response(&mut out_nl, r#"{"ok":true}"#, WireFraming::Newline).unwrap();
        assert_eq!(String::from_utf8(out_nl).unwrap(), "{\"ok\":true}\n");
        let mut out_cl = Vec::new();
        write_mcp_response(&mut out_cl, r#"{"ok":true}"#, WireFraming::ContentLength).unwrap();
        assert_eq!(
            String::from_utf8(out_cl).unwrap(),
            "Content-Length: 11\r\n\r\n{\"ok\":true}"
        );
    }

    #[test]
    fn test_mcp_initialize_and_tools_list_expose_only_cad_eval() {
        let init_req = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18"}}"#;
        let resp: Value = serde_json::from_str(&handle_mcp_message(init_req).unwrap()).unwrap();
        assert_eq!(resp["result"]["protocolVersion"], "2025-06-18");
        assert_eq!(resp["result"]["serverInfo"]["name"], "maiyulao-cad");
        assert_eq!(resp["result"]["serverInfo"]["version"], CORE_VERSION);
        assert!(resp["result"]["capabilities"]["tools"].is_object());
        assert!(resp["result"]["capabilities"]["prompts"].is_object());
        assert!(resp["result"]["capabilities"].get("resources").is_none());
        assert!(handle_mcp_message(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#).is_none());
        assert!(handle_mcp_message(r#"{"jsonrpc":"2.0","id":99,"method":"notifications/cancelled"}"#).is_none());

        let tools_resp: Value =
            serde_json::from_str(&handle_mcp_message(r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#).unwrap()).unwrap();
        let tools = tools_resp["result"]["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0]["name"], "cad_eval");
        assert!(tools[0].get("outputSchema").is_none());
        assert!(!tools[0]["description"].as_str().unwrap().contains("cad.schema"));

        let legacy: Value = serde_json::from_str(
            &handle_mcp_message(
                r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"cad_inspect","arguments":{"file":"a.dwg"}}}"#,
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(legacy["error"]["code"], -32602);
        assert!(legacy["error"]["message"].as_str().unwrap().contains("UnknownTool"));
    }

    #[test]
    fn test_mcp_ping_resources_and_unknown_method() {
        let ping_v: Value = serde_json::from_str(
            &handle_mcp_message(r#"{"jsonrpc":"2.0","id":"p1","method":"ping"}"#).unwrap(),
        )
        .unwrap();
        assert_eq!(ping_v["id"], "p1");
        assert_eq!(ping_v["result"], json!({}));

        let res_list: Value = serde_json::from_str(
            &handle_mcp_message(r#"{"jsonrpc":"2.0","id":2,"method":"resources/templates/list"}"#).unwrap(),
        )
        .unwrap();
        assert_eq!(res_list["result"]["resourceTemplates"], json!([]));

        let res_read: Value = serde_json::from_str(
            &handle_mcp_message(
                r#"{"jsonrpc":"2.0","id":3,"method":"resources/read","params":{"uri":"maiyulao-cad://inspect//tmp/a.dwg"}}"#,
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(res_read["error"]["code"], -32002);

        let unk_v: Value = serde_json::from_str(
            &handle_mcp_message(r#"{"jsonrpc":"2.0","id":4,"method":"completion/complete"}"#).unwrap(),
        )
        .unwrap();
        assert_eq!(unk_v["error"]["code"], -32601);
    }

    #[test]
    fn test_mcp_oversized_and_malformed_lines_do_not_wedge_session() {
        let bom_stream = concat!(
            "\u{feff}{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{}}\n",
            "{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"ping\"}\n"
        );
        let mut out = Vec::new();
        run_mcp_stdio_with_rw(&mut Cursor::new(bom_stream.as_bytes()), &mut out).unwrap();
        let lines: Vec<Value> = String::from_utf8(out)
            .unwrap()
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[1]["result"], json!({}));

        let bad_stream = concat!(
            "null\n",
            "garbage_first_line\n",
            "Content-Length: not_a_number\r\n\r\n",
            "{\"jsonrpc\":\"2.0\",\"id\":99,\"method\":\"ping\"}\n"
        );
        let mut out2 = Vec::new();
        run_mcp_stdio_with_rw(&mut Cursor::new(bad_stream.as_bytes()), &mut out2).unwrap();
        let text = String::from_utf8(out2).unwrap();
        assert!(text.contains("-32600"), "{text}");
        assert!(text.contains("-32700"), "{text}");
        assert!(text.contains("\"id\":99"), "{text}");
    }

    #[test]
    fn test_mcp_concurrent_stdio_and_cancelled_notification() {
        let input = concat!(
            r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#,
            "\n",
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"cad_eval","arguments":{"code":"return 1+1;"}}}"#,
            "\n",
            r#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":2,"reason":"client_cancelled"}}"#,
            "\n",
            r#"{"jsonrpc":"2.0","id":3,"method":"ping"}"#,
            "\n",
        );
        let mut out = Vec::new();
        run_mcp_stdio_with_rw(&mut Cursor::new(input.as_bytes()), &mut out).unwrap();
        let text = String::from_utf8(out).unwrap();
        let ids: Vec<i64> = text
            .lines()
            .filter(|l| !l.trim().is_empty())
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .filter_map(|v| v.get("id").and_then(Value::as_i64))
            .collect();
        assert!(ids.contains(&1) && ids.contains(&3), "{text}");
    }

    #[test]
    fn test_phase1_external_xrefs_raii_guard_resets_on_panic() {
        assert!(!crate::fidelity_ext::allow_external_xrefs_enabled());
        let panicked = std::panic::catch_unwind(|| {
            let _g = crate::fidelity_ext::enter_allow_external_xrefs(true);
            assert!(crate::fidelity_ext::allow_external_xrefs_enabled());
            panic!("simulated tool panic");
        });
        assert!(panicked.is_err());
        assert!(!crate::fidelity_ext::allow_external_xrefs_enabled());
    }

    #[test]
    fn test_eval_instruction_budget_and_wall_deadline() {
        assert_eq!(eval_instruction_budget(None), 5_000_000);
        assert_eq!(eval_instruction_budget(Some(20)), 10_000);
        assert_eq!(eval_instruction_budget(Some(0)), 500);
        assert_eq!(eval_instruction_budget(Some(200_000)), 60_000_000);

        let flagged = eval_with_wall_deadline(Some(20), || {
            std::thread::sleep(std::time::Duration::from_millis(60));
            cad_kernel::request_ctx::current_request()
                .is_some_and(|f| f.load(std::sync::atomic::Ordering::Relaxed))
        });
        assert!(flagged);
        let early = eval_with_wall_deadline(Some(5_000), || {
            cad_kernel::request_ctx::current_request()
                .is_some_and(|f| f.load(std::sync::atomic::Ordering::Relaxed))
        });
        assert!(!early);
    }
}
