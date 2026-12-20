//! Keep a single serialized JSON-RPC frame. Serde escapes the nested tool JSON
//! and base64 writes the image in chunks. The permit follows the frame through
//! the worker, queue and writer, including cancellation and broken pipes.
//! No frame exceeds the per-result cap: a call that already wrote files answers with a
//! compact receipt instead, any other call with an `OUTPUT_TOO_LARGE` tool error.
use super::*;
use serde::{Serialize, Serializer};
use serde_json::Map;
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};

/// Default of `CADPEEK_MCP_RESULT_MB`, the size limit of one tool result frame.
pub(super) const DEFAULT_RESULT_MB: usize = 6;
/// Default of `CADPEEK_MCP_OUTPUT_MB`, the capacity shared by all frames in flight.
pub(super) const DEFAULT_OUTPUT_MB: usize = 64;

/// One frame never exceeds the in-flight capacity or the largest accepted message; a zero
/// result limit means unset and takes the default.
pub(super) fn effective_result_limit(result: usize, output: usize) -> usize {
    let result = if result == 0 {
        DEFAULT_RESULT_MB << 20
    } else {
        result
    };
    result.min(output).min(MAX_MCP_MESSAGE_BYTES)
}

/// What a result over the frame cap may raise: nothing at the 32 MiB message maximum;
/// otherwise the in-flight capacity when the cap reaches it (equal included), else the
/// result limit.
fn limit_advice(frame_cap: usize, capacity: usize) -> &'static str {
    if frame_cap >= MAX_MCP_MESSAGE_BYTES {
        "narrow the request; 32 MiB is the largest MCP message and cannot be raised"
    } else if frame_cap >= capacity {
        "narrow the request or raise CADPEEK_MCP_OUTPUT_MB"
    } else {
        "narrow the request or raise CADPEEK_MCP_RESULT_MB"
    }
}

/// The OUTPUT_TOO_LARGE message of a result of `result_bytes` over the frame cap of `budget`,
/// naming the limit that binds.
fn too_large_message(result_bytes: usize, budget: &Budget) -> String {
    format!(
        "OutputTooLarge: tool result of {result_bytes} bytes exceeds the {}-byte MCP result limit; {}",
        budget.frame_cap,
        limit_advice(budget.frame_cap, budget.limit)
    )
}

pub(super) struct Budget {
    limit: usize,
    /// Size limit of a single frame, see [`effective_result_limit`].
    frame_cap: usize,
    used: AtomicUsize,
}

impl Default for Budget {
    fn default() -> Self {
        Self::with_frame_cap(
            super::mcp_output_capacity_bytes(),
            super::mcp_result_limit_bytes(),
        )
    }
}

impl Budget {
    pub(super) fn with_frame_cap(limit: usize, frame_cap: usize) -> Self {
        Self {
            limit,
            frame_cap,
            used: AtomicUsize::new(0),
        }
    }
    #[cfg(test)]
    pub(super) fn new(limit: usize) -> Self {
        Self::with_frame_cap(limit, limit.min(MAX_MCP_MESSAGE_BYTES))
    }
    fn acquire(&self, bytes: usize) -> bool {
        let mut cur = self.used.load(Ordering::Relaxed);
        loop {
            let Some(next) = cur.checked_add(bytes).filter(|&total| total <= self.limit) else {
                return false;
            };
            match self.used.compare_exchange_weak(
                cur,
                next,
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(_) => return true,
                Err(actual) => cur = actual,
            }
        }
    }
}

struct Body {
    data: Vec<u8>,
    permit: Permit,
    cap: usize,
    /// Size of a frame that outgrew `cap`: past the cap the buffer and its permit are released
    /// and the rest is only counted. Any write error is contention, cancellation or OOM.
    over_cap: Option<usize>,
}

pub(super) struct Permit {
    budget: Arc<Budget>,
    bytes: usize,
}

impl Drop for Permit {
    fn drop(&mut self) {
        self.budget.used.fetch_sub(self.bytes, Ordering::Relaxed);
    }
}

impl Write for Body {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if let Some(counted) = self.over_cap.as_mut() {
            if request_cancelled() {
                return Err(io::ErrorKind::ConnectionAborted.into());
            }
            *counted = counted.saturating_add(buf.len());
            return Ok(buf.len());
        }
        let required = self
            .data
            .len()
            .checked_add(buf.len())
            .ok_or(io::ErrorKind::FileTooLarge)?;
        if required > self.cap {
            self.over_cap = Some(required);
            self.data = Vec::new();
            self.permit.budget.used.fetch_sub(self.permit.bytes, Ordering::Relaxed);
            self.permit.bytes = 0;
            return Ok(buf.len());
        }
        if required > self.permit.bytes {
            if request_cancelled() {
                return Err(io::ErrorKind::ConnectionAborted.into());
            }
            let extra = required - self.permit.bytes;
            let mut grow = self.permit.bytes.clamp(1024, 256 << 10).max(extra);
            if !self.permit.budget.acquire(grow) {
                grow = extra;
                if !self.permit.budget.acquire(grow) {
                    return Err(io::ErrorKind::FileTooLarge.into());
                }
            }
            self.permit.bytes += grow;
            self.data
                .try_reserve_exact(self.permit.bytes - self.data.len())
                .map_err(|_| io::Error::from(io::ErrorKind::OutOfMemory))?;
        }
        self.data.extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[derive(Serialize)]
struct Response<'a> {
    jsonrpc: &'static str,
    id: &'a Value,
    result: ToolResult<'a>,
}

#[derive(Serialize)]
struct ToolResult<'a> {
    content: Vec<Content<'a>>,
    #[serde(rename = "structuredContent", skip_serializing_if = "Option::is_none")]
    structured: Option<&'a Value>,
    #[serde(rename = "isError")]
    is_error: bool,
}

#[derive(Serialize)]
#[serde(tag = "type", rename_all = "lowercase")]
enum Content<'a> {
    Text {
        #[serde(serialize_with = "as_text")]
        text: &'a Value,
    },
    Image {
        #[serde(serialize_with = "as_base64")]
        data: &'a [u8],
        #[serde(rename = "mimeType")]
        mime: &'static str,
    },
}

fn as_text<S: Serializer>(value: &Value, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.collect_str(value)
}

fn as_base64<S: Serializer>(data: &[u8], serializer: S) -> Result<S::Ok, S::Error> {
    use base64::{display::Base64Display, engine::general_purpose::STANDARD};
    serializer.collect_str(&Base64Display::new(data, &STANDARD))
}

/// The tools/call being answered, as far as the frame layout depends on it.
#[derive(Clone, Copy, Default)]
pub(super) struct Call<'a> {
    pub(super) tool: &'a str,
    /// The admitted session revision allows `structuredContent`.
    pub(super) structured: bool,
    /// The call arguments; they tell whether an oversized result follows written files.
    pub(super) args: Option<&'a Value>,
}

/// A failed tool call. `code` preserves the strongly-typed [`CadErrorCode`] produced by
/// the tool or validator so [`error_body`] never has to reverse-guess it from `message`.
/// `executed` says whether a tool with side effects already acted; read-only tools leave
/// it `None` and their error bodies carry no `executed` key.
pub(super) struct ToolFailure {
    pub(super) code: Option<CadErrorCode>,
    pub(super) message: String,
    pub(super) executed: Option<bool>,
}

impl ToolFailure {
    pub(super) fn from_cad_error(err: CadError, executed: Option<bool>) -> Self {
        Self {
            code: Some(err.code()),
            message: err.to_string(),
            executed,
        }
    }

    pub(super) fn from_message(message: impl Into<String>) -> Self {
        let message = message.into();
        let code = crate::error_classify::classify_error_message(&message).error_code();
        Self {
            code,
            message,
            executed: None,
        }
    }
}

impl From<String> for ToolFailure {
    fn from(message: String) -> Self {
        Self::from_message(message)
    }
}

/// Only the seven core tools declare an `outputSchema`.
fn is_core_tool(tool: &str) -> bool {
    cad_plugin_api::COMMAND_SPECS
        .iter()
        .any(|s| s.mcp_tool_name == tool)
}

/// Arguments that name an output file or directory of the tool.
const WRITE_ARGS: [&str; 9] = [
    "out",
    "out_dir",
    "export_dir",
    "export_pdf",
    "export_cad_dir",
    "csv_dir",
    "pdf",
    "jpg",
    "labels_json",
];

/// Raw degradation reason and registry code of a result over the frame cap.
const TOO_LARGE_REASON: &str = "output_too_large";

fn arg<'a>(call: &Call<'a>, key: &str) -> Option<&'a Value> {
    call.args.and_then(|args| args.get(key))
}

fn saves_context(call: &Call<'_>) -> bool {
    arg(call, "save_context") == Some(&Value::Bool(true))
}

fn names_path(value: &Value) -> bool {
    value.as_str().is_some_and(|s| !s.trim().is_empty())
}

/// Whether the call already wrote files, so that an oversized result must not read as a
/// failure: annotate always writes, `save_context` persists the rule pack, a directory
/// inspect writes its catalog, and the other tools write when given an output path.
fn wrote_files(call: &Call<'_>, value: &Value) -> bool {
    call.tool == "cad_annotate"
        || saves_context(call)
        || if call.tool == "cad_inspect" {
            value.get("catalog_json_path").is_some()
        } else {
            WRITE_ARGS
                .iter()
                .any(|key| arg(call, key).is_some_and(names_path))
        }
}

/// The output arguments of a call that wrote files, reported when even its receipt is
/// too large.
fn written(call: &Call<'_>) -> Value {
    let mut written: Map<String, Value> = WRITE_ARGS
        .iter()
        .filter_map(|&key| {
            arg(call, key)
                .filter(|v| names_path(v))
                .map(|v| (key.to_owned(), v.clone()))
        })
        .collect();
    if saves_context(call) {
        written.insert("save_context".into(), Value::Bool(true));
    }
    Value::Object(written)
}

/// The isError body for a result over the frame cap of `budget`; it never carries
/// `structuredContent`. `written` lists the outputs of a call that wrote files
/// (`side_effects`) and is `None` for any other call. `narrower` is the hint's
/// `suggested_call`, null when absent.
fn too_large(
    value: &Value,
    result_bytes: usize,
    budget: &Budget,
    executed: bool,
    written: Option<Value>,
    narrower: Option<Value>,
) -> Value {
    let message = too_large_message(result_bytes, budget);
    let mut body = json!({
        "ok": false,
        "error_code": "OUTPUT_TOO_LARGE",
        "error": message,
        "message": message,
        "executed": executed,
        "side_effects": written.is_some(),
        "result_bytes": result_bytes,
        "limit_bytes": budget.frame_cap,
    });
    if let Some(obj) = body.as_object_mut() {
        if let Some(written) = written {
            obj.insert("written".into(), written);
        }
        let mut hints = crate::agent_hints::degraded_hints(&[json!(TOO_LARGE_REASON)]);
        if let (Some(call), Some(hint)) = (narrower, hints.first_mut().and_then(Value::as_object_mut)) {
            // Replacing the existing key keeps suggested_call last in the hint.
            hint.insert("suggested_call".into(), call);
        }
        obj.insert("degraded_reasons".into(), json!([TOO_LARGE_REASON]));
        obj.insert("degraded_hints".into(), Value::Array(hints));
        if let Some(doc_id) = value.get("doc_id") {
            obj.shift_insert(1, "doc_id".into(), doc_id.clone());
        }
    }
    body
}

/// The success result of a call that already wrote files, cut down to fit: scalar
/// fields (output paths among them) stay in place, arrays, objects and a dropped image
/// are named in `omitted`, and `output_too_large` joins the degradation reasons.
fn receipt(
    value: &Map<String, Value>,
    dropped_image: bool,
    result_bytes: usize,
    limit_bytes: usize,
) -> Value {
    let mut out = Map::new();
    let mut omitted = Vec::new();
    for (key, v) in value {
        let nested = v.is_array() || v.is_object();
        if nested && key != "degraded_reasons" && key != "degraded_hints" {
            omitted.push(key.clone());
        } else {
            out.insert(key.clone(), v.clone());
        }
    }
    if dropped_image {
        omitted.push("image".to_owned());
    }
    out.insert("degraded".into(), Value::Bool(true));
    let mut reasons = match out.get("degraded_reasons") {
        Some(Value::Array(reasons)) => reasons.clone(),
        _ => Vec::new(),
    };
    reasons.push(json!(TOO_LARGE_REASON));
    if let Some(slot) = out.get_mut("degraded_reasons") {
        *slot = Value::Array(reasons);
    } else {
        let at = out
            .keys()
            .position(|k| k == "degraded")
            .map_or(out.len(), |i| i + 1);
        out.shift_insert(at, "degraded_reasons".into(), Value::Array(reasons));
    }
    // Rebuilt from the final reasons; replaying a call that wrote files is never suggested.
    crate::agent_hints::attach_degraded_hints_map(&mut out);
    for (key, v) in [
        ("executed", json!(true)),
        ("output_truncated", json!(true)),
        ("omitted", json!(omitted)),
        ("result_bytes", json!(result_bytes)),
        ("limit_bytes", json!(limit_bytes)),
    ] {
        out.shift_remove(key);
        out.insert(key.into(), v);
    }
    Value::Object(out)
}

fn error_body(failure: &ToolFailure) -> Value {
    let message = &failure.message;
    let error_code = failure
        .code
        .map(CadErrorCode::as_str)
        .unwrap_or_else(|| classify_mcp_error(message));
    let mut body = json!({"ok":false,"error_code":error_code,"error":message,"message":message});
    if let (Some(executed), Some(obj)) = (failure.executed, body.as_object_mut()) {
        obj.insert("executed".into(), Value::Bool(executed));
    }
    body
}

fn response<'a>(
    id: &'a Value,
    call: &Call<'_>,
    text: &'a Value,
    image: Option<&'a [u8]>,
    is_error: bool,
) -> Response<'a> {
    // structuredContent is this same Value written compactly, exactly as the text
    // block's string is, so the two are byte-for-byte equal; errors never carry it.
    let structured = (call.structured && !is_error && is_core_tool(call.tool)).then_some(text);
    let mut content = vec![Content::Text { text }];
    if let Some(bytes) = image {
        let mime =
            image::guess_format(bytes).map_or("application/octet-stream", |f| f.to_mime_type());
        content.push(Content::Image { data: bytes, mime });
    }
    Response {
        jsonrpc: "2.0",
        id,
        result: ToolResult {
            content,
            structured,
            is_error,
        },
    }
}

/// Serializes one frame against the budget, in a single pass. On failure, carries the exact
/// size of a frame that outgrew the per-result cap; `None` means contention, cancellation or
/// allocation failure.
fn write_frame(
    budget: &Arc<Budget>,
    frame: &impl Serialize,
) -> Result<(String, Permit), Option<usize>> {
    let mut body = Body {
        data: Vec::new(),
        permit: Permit {
            budget: Arc::clone(budget),
            bytes: 0,
        },
        cap: budget.frame_cap,
        over_cap: None,
    };
    if serde_json::to_writer(&mut body, frame).is_err() {
        return Err(None);
    }
    if let Some(bytes) = body.over_cap {
        return Err(Some(bytes));
    }
    let text = String::from_utf8(body.data).map_err(|_| None)?;
    Ok((text, body.permit))
}

pub(super) fn encode(
    budget: &Arc<Budget>,
    id: &Value,
    call: &Call<'_>,
    result: Result<(Value, Option<Vec<u8>>), ToolFailure>,
) -> Option<(String, Permit)> {
    // `failed` holds what an oversized error reports as executed.
    let (text, image, failed) = match result {
        Ok((text, image)) => (text, image, None),
        Err(failure) => (
            error_body(&failure),
            None,
            Some(failure.executed.unwrap_or(true)),
        ),
    };
    let frame = response(id, call, &text, image.as_deref(), failed.is_some());
    let result_bytes = match write_frame(budget, &frame) {
        Ok(done) => return Some(done),
        Err(Some(bytes)) => bytes,
        // In-flight contention, cancellation and allocation failure stay JSON-RPC -32002.
        Err(None) => return None,
    };
    let limit_bytes = budget.frame_cap;
    if let (None, Some(value)) = (failed, text.as_object()) {
        if wrote_files(call, &text) {
            let compact = receipt(value, image.is_some(), result_bytes, limit_bytes);
            match write_frame(budget, &response(id, call, &compact, None, false)) {
                Ok(done) => return Some(done),
                Err(None) => return None,
                Err(Some(_)) => {
                    let outputs = Some(written(call));
                    let body = too_large(&text, result_bytes, budget, true, outputs, None);
                    return write_frame(budget, &response(id, call, &body, None, true)).ok();
                }
            }
        }
    }
    let body = match failed {
        None => too_large_result(call, &text, result_bytes, result_bytes, budget),
        // Only an oversized result can be narrowed by the request; an oversized failure cannot.
        Some(executed) => too_large(&text, result_bytes, budget, executed, None, None),
    };
    write_frame(budget, &response(id, call, &body, None, true)).ok()
}

/// The isError body of a successful result over the frame cap, suggesting the narrower
/// call the request allows, if any. The suggestion is scaled by `call_bytes`, the frame the
/// call yields as `tools/call`; the body reports `result_bytes`, the frame actually built.
fn too_large_result(
    call: &Call<'_>,
    value: &Value,
    result_bytes: usize,
    call_bytes: usize,
    budget: &Budget,
) -> Value {
    let narrower = call.args.and_then(|args| {
        crate::agent_hints::output_too_large_call(
            call.tool,
            args,
            value,
            call_bytes,
            budget.frame_cap,
            call.structured,
        )
    });
    too_large(value, result_bytes, budget, true, None, narrower)
}

#[derive(Serialize)]
struct ResourceResponse<'a> {
    jsonrpc: &'static str,
    id: &'a Value,
    result: ResourceResult<'a>,
}

#[derive(Serialize)]
struct ResourceResult<'a> {
    contents: [ResourceText<'a>; 1],
}

#[derive(Serialize)]
struct ResourceText<'a> {
    uri: &'a str,
    #[serde(rename = "mimeType")]
    mime: &'static str,
    #[serde(serialize_with = "as_text")]
    text: &'a Value,
}

/// Longest piece of request text echoed back in an error, in characters.
pub(super) const MAX_ECHO_CHARS: usize = 256;

/// `text` as echoed in an error: its first [`MAX_ECHO_CHARS`] characters, followed by `…`
/// when it was cut.
pub(super) fn clip_echo(text: &str) -> String {
    match text.char_indices().nth(MAX_ECHO_CHARS) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text.to_owned(),
    }
}

/// JSON-RPC -32002 of a `resources/read` whose URI names no readable resource or a missing
/// file; `data.uri` echoes the requested URI, clipped by [`clip_echo`].
pub(super) fn resource_not_found(id: &Value, uri: &Value) -> Value {
    let uri = match uri.as_str() {
        Some(text) => Value::String(clip_echo(text)),
        None => uri.clone(),
    };
    json!({"jsonrpc": "2.0", "id": id, "error": {
        "code": -32002, "message": "Resource not found", "data": {"uri": uri}
    }})
}

/// The JSON-RPC error of a failed resource read: a missing file is -32002 like an unknown
/// URI; anything else is -32603 with the tool error body, when there is one, in `data.error`.
fn resource_error(id: &Value, uri: &str, error: Option<Value>) -> Value {
    let data = match error {
        Some(error) if error.get("error_code") == Some(&json!("FILE_NOT_FOUND")) => {
            return resource_not_found(id, &json!(uri));
        }
        Some(error) => json!({"uri": uri, "error": error}),
        None => json!({"uri": uri}),
    };
    json!({"jsonrpc": "2.0", "id": id, "error": {
        "code": -32603, "message": "Resource read failed", "data": data
    }})
}

/// The -32603 answer of a resource read whose frame cannot fit the frame cap at all, not even
/// as an error. It holds no permit and is sent outside the in-flight capacity, so it carries
/// only fixed fields and the URI; `result_bytes` is the size of the frame that did not fit.
fn unfit_resource(id: &Value, uri: &str, result_bytes: usize, budget: &Budget) -> Value {
    let message = too_large_message(result_bytes, budget);
    json!({"jsonrpc": "2.0", "id": id, "error": {
        "code": -32603, "message": "Resource read failed", "data": {
            "uri": uri,
            "retryable": false,
            "error": {
                "ok": false,
                "error_code": "OUTPUT_TOO_LARGE",
                "error": message,
                "message": message,
                "result_bytes": result_bytes,
                "limit_bytes": budget.frame_cap,
            }
        }
    }})
}

/// The `resources/read` answer of a tool result, under the same frame cap and in-flight
/// capacity as [`encode`]: its text is the `tools/call` text block, serialized the same
/// way, and it never carries `structuredContent`. Failures are JSON-RPC errors (see
/// [`resource_error`]); an oversized result puts the `tools/call` OUTPUT_TOO_LARGE body in
/// `data.error`. `None` only on in-flight contention, cancellation or allocation failure; an
/// answer that cannot fit one frame at all is sent outside the budget with `retryable` false
/// (see [`unfit_resource`]).
pub(super) fn encode_resource(
    budget: &Arc<Budget>,
    id: &Value,
    uri: &str,
    call: &Call<'_>,
    result: Result<(Value, Option<Vec<u8>>), ToolFailure>,
) -> Option<(String, Option<Permit>)> {
    // `result_bytes` is the size of a success frame over the cap, reported again when even
    // its error frame does not fit.
    let (error, result_bytes) = match result {
        Ok((value, None)) => {
            let frame = ResourceResponse {
                jsonrpc: "2.0",
                id,
                result: ResourceResult {
                    contents: [ResourceText {
                        uri,
                        mime: resources::MIME_TYPE,
                        text: &value,
                    }],
                },
            };
            match write_frame(budget, &frame) {
                Ok((text, permit)) => return Some((text, Some(permit))),
                Err(None) => return None,
                Err(Some(result_bytes)) => {
                    // The suggested call is a tools/call, which in a structured session carries
                    // the result twice (text and structuredContent); this frame has it once.
                    let call_bytes = if call.structured {
                        result_bytes.saturating_mul(2)
                    } else {
                        result_bytes
                    };
                    let body = too_large_result(call, &value, result_bytes, call_bytes, budget);
                    (Some(body), Some(result_bytes))
                }
            }
        }
        // Templates only map tools that return no image, so an image here is a defect;
        // failing beats silently answering with less than the equivalent tools/call.
        Ok((_, Some(_))) => (None, None),
        Err(failure) => (Some(error_body(&failure)), None),
    };
    let frame = resource_error(id, uri, error);
    match write_frame(budget, &frame) {
        Ok((text, permit)) => Some((text, Some(permit))),
        Err(None) => None,
        Err(Some(bytes)) => {
            let result_bytes = result_bytes.unwrap_or(bytes);
            Some((unfit_resource(id, uri, result_bytes, budget).to_string(), None))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn over_cap_frame_is_sized_in_one_pass_and_frees_its_permit() {
        // An oversized frame was serialized up to the cap, dropped, then serialized again in
        // full just to learn its size. The count now continues in the same pass and holds
        // neither the buffer nor its share of the output budget.
        let budget = Arc::new(Budget::with_frame_cap(64 << 20, 1024));
        let value = json!({"text": "x".repeat(10_000)});
        let size = serde_json::to_vec(&value).unwrap().len();
        assert_eq!(write_frame(&budget, &value).err(), Some(Some(size)));
        assert_eq!(budget.used.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn cancellation_stops_counting_an_over_cap_frame() {
        // The size of an oversized frame was counted with no cancellation check, so a
        // cancelled request kept a worker busy serializing the whole frame.
        struct CancelMidway(CancelFlag);
        impl Serialize for CancelMidway {
            fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                use serde::ser::SerializeSeq;
                let mut seq = serializer.serialize_seq(Some(2))?;
                // Past the 1024-byte cap: the frame is now only counted.
                seq.serialize_element(&"x".repeat(2048))?;
                self.0.store(true, Ordering::Release);
                seq.serialize_element(&"y".repeat(2048))?;
                seq.end()
            }
        }
        let budget = Arc::new(Budget::with_frame_cap(64 << 20, 1024));
        let flag = CancelFlag::default();
        let frame = CancelMidway(flag.clone());
        let result = with_request(Some(flag), || write_frame(&budget, &frame));
        assert_eq!(result.err(), Some(None));
    }

    #[test]
    fn resource_not_found_clips_the_echoed_uri() {
        // data.uri used to echo the request URI in full, so one multi-megabyte URI made a
        // reply larger than the reader's control queue accepts.
        let uri = "x".repeat(1 << 20);
        let frame = resource_not_found(&json!(1), &json!(uri));
        let echoed = frame["error"]["data"]["uri"].as_str().unwrap();
        assert_eq!(echoed.chars().count(), MAX_ECHO_CHARS + 1);
        assert!(echoed.ends_with('…'));
        let short = resource_not_found(&json!(1), &json!("cad://x"));
        assert_eq!(short["error"]["data"]["uri"], "cad://x");
    }

    #[test]
    fn encode_escapes_text_and_streams_image_and_releases_capacity() {
        let image = b"\x89PNG\r\n\x1a\n".repeat(4096);
        let text = json!({"a":"x\n\\\"","b":[1,2,3],"unicode":"鱼"});
        let budget = Arc::new(Budget::new(96 << 10));
        let call = Call {
            tool: "cad_query",
            ..Call::default()
        };
        let encode_one =
            || encode(&budget, &json!(5), &call, Ok((text.clone(), Some(image.clone()))));
        let (body, permit) = encode_one().unwrap();
        let frame: Value = serde_json::from_str(&body).unwrap();
        let content = &frame["result"]["content"];
        assert_eq!(content[0]["text"], text.to_string());
        assert_eq!(content[1]["data"], base64_encode(&image));
        assert_eq!(content[1]["mimeType"], "image/png");
        assert!(budget.used.load(Ordering::Relaxed) >= body.len());
        assert!(encode_one().is_none());
        drop(permit);
        assert_eq!(budget.used.load(Ordering::Relaxed), 0);
        assert!(encode_one().is_some());
    }

    fn frame(call: Call<'_>, result: Result<(Value, Option<Vec<u8>>), String>) -> String {
        let budget = Arc::new(Budget::new(1 << 20));
        let result = result.map_err(ToolFailure::from);
        encode(&budget, &json!(5), &call, result).unwrap().0
    }

    #[test]
    fn structured_content_is_the_text_bytes() {
        let value = json!({"ok":true,"a":"x\n\"","n":1.5});
        let call = Call {
            tool: "cad_query",
            structured: true,
            ..Call::default()
        };
        let body = frame(call, Ok((value.clone(), None)));
        // Raw bytes between the key and the closing isError, never parsed.
        let (_, rest) = body.split_once("\"structuredContent\":").unwrap();
        let raw = rest.strip_suffix(",\"isError\":false}}").unwrap();
        assert_eq!(raw, serde_json::to_string(&value).unwrap());
        let parsed: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(parsed.pointer("/result/content/0/text"), Some(&json!(raw)));
        let result = parsed["result"].as_object().unwrap();
        assert_eq!(
            result.keys().collect::<Vec<_>>(),
            ["content", "structuredContent", "isError"]
        );
    }

    #[test]
    fn error_results_have_no_structured_content() {
        let call = Call {
            tool: "cad_query",
            structured: true,
            ..Call::default()
        };
        let body = frame(call, Err("FileNotFound: missing.dwg".into()));
        let parsed: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(parsed.pointer("/result/isError"), Some(&json!(true)));
        assert!(!body.contains("structuredContent"));
    }

    #[test]
    fn non_core_tools_have_no_structured_content() {
        let ok = || Ok((json!({"ok":true}), None));
        let call = |tool| Call {
            tool,
            structured: true,
            ..Call::default()
        };
        assert!(frame(call("cad_query"), ok()).contains("\"structuredContent\":"));
        assert!(!frame(call("cad_stats"), ok()).contains("structuredContent"));
    }

    #[test]
    fn unstructured_frame_bytes_unchanged() {
        let call = Call {
            tool: "cad_query",
            ..Call::default()
        };
        assert_eq!(
            frame(call, Ok((json!({"a":1}), None))),
            r#"{"jsonrpc":"2.0","id":5,"result":{"content":[{"type":"text","text":"{\"a\":1}"}],"isError":false}}"#
        );
    }

    /// The parsed JSON inside the first (text) content block of a frame.
    fn text_of(frame: &Value) -> Value {
        let text = frame
            .pointer("/result/content/0/text")
            .and_then(Value::as_str)
            .expect("content[0].text is a string");
        serde_json::from_str(text).expect("content[0].text is JSON")
    }

    fn keys(value: &Value) -> Vec<&str> {
        value
            .as_object()
            .expect("a JSON object")
            .keys()
            .map(String::as_str)
            .collect()
    }

    fn too_large_hint_with(suggested_call: Value) -> Value {
        json!({
            "reason_code": "output_too_large",
            "message": cad_plugin_api::reason_codes::ReasonCode::OutputTooLarge.message(),
            "suggested_call": suggested_call
        })
    }

    fn too_large_hint() -> Value {
        too_large_hint_with(Value::Null)
    }

    #[test]
    fn frame_cap_returns_output_too_large_with_exact_size() {
        let value = json!({"ok": true, "doc_id": "d", "s": "a".repeat(4096)});
        let args = json!({"file": "f", "offset": 3});
        let call = Call {
            tool: "cad_query",
            structured: true,
            args: Some(&args),
        };
        let roomy = Arc::new(Budget::new(64 << 20));
        let (full, _) = encode(&roomy, &json!(5), &call, Ok((value.clone(), None))).unwrap();
        assert!(full.len() > 1024);
        let budget = Arc::new(Budget::with_frame_cap(64 << 20, 1024));
        let (body, permit) = encode(&budget, &json!(5), &call, Ok((value, None))).unwrap();
        assert!(body.len() <= 1024, "error frame of {} bytes", body.len());
        let parsed: Value = serde_json::from_str(&body).unwrap();
        // An error never carries structuredContent, even in a structured session.
        assert_eq!(keys(&parsed["result"]), ["content", "isError"]);
        assert_eq!(parsed.pointer("/result/isError"), Some(&json!(true)));
        let error = text_of(&parsed);
        assert_eq!(
            keys(&error),
            [
                "ok",
                "doc_id",
                "error_code",
                "error",
                "message",
                "executed",
                "side_effects",
                "result_bytes",
                "limit_bytes",
                "degraded_reasons",
                "degraded_hints"
            ]
        );
        let message = format!(
            "OutputTooLarge: tool result of {} bytes exceeds the 1024-byte MCP result limit; narrow the request or raise CADPEEK_MCP_RESULT_MB",
            full.len()
        );
        // The default limit of 200 scaled to 80% of the cap: 200 × 1024 × 8 / (bytes × 10).
        let limit = 200 * 1024 * 8 / (full.len() * 10);
        assert!(limit >= 1 && limit < 200, "suggested limit {limit}");
        let suggested = json!({"tool": "cad_query", "arguments": {"file": "f", "offset": 3, "limit": limit}});
        assert_eq!(
            error,
            json!({
                "ok": false,
                "doc_id": "d",
                "error_code": "OUTPUT_TOO_LARGE",
                "error": message,
                "message": message,
                "executed": true,
                "side_effects": false,
                "result_bytes": full.len(),
                "limit_bytes": 1024,
                "degraded_reasons": ["output_too_large"],
                "degraded_hints": [too_large_hint_with(suggested)]
            })
        );
        let hint = &error["degraded_hints"][0];
        assert_eq!(keys(hint), ["reason_code", "message", "suggested_call"]);
        assert_eq!(keys(&hint["suggested_call"]["arguments"]), ["file", "offset", "limit"]);
        // The oversized attempt released its capacity; only the answer holds a permit.
        assert!(budget.used.load(Ordering::Relaxed) >= body.len());
        drop(permit);
        assert_eq!(budget.used.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn receipt_keeps_scalars_and_lists_omitted_keys() {
        let args = json!({"file": "f", "out": "o.jpg"});
        let call = Call {
            tool: "cad_render",
            structured: true,
            args: Some(&args),
        };
        // A stale hint: the receipt rebuilds every hint from its final reasons.
        let stale_hint = json!({"reason_code": "unclassified", "message": "m", "suggested_call": null});
        let first_hint = json!({
            "reason_code": "unclassified",
            "message": cad_plugin_api::reason_codes::ReasonCode::Unclassified.message(),
            "suggested_call": null
        });
        let value = json!({
            "ok": true,
            "doc_id": "d",
            "out_path": "o.jpg",
            "width": 640,
            "big": vec![7; 1000],
            "degraded_reasons": ["x"],
            "degraded_hints": [stale_hint],
        });
        let roomy = Arc::new(Budget::new(64 << 20));
        let (full, _) = encode(&roomy, &json!(5), &call, Ok((value.clone(), None))).unwrap();
        assert!(full.len() > 2048);
        let budget = Arc::new(Budget::with_frame_cap(64 << 20, 2048));
        let (body, _permit) = encode(&budget, &json!(5), &call, Ok((value, None))).unwrap();
        assert!(body.len() <= 2048, "receipt frame of {} bytes", body.len());
        let parsed: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(parsed.pointer("/result/isError"), Some(&json!(false)));
        // A receipt is a success: structuredContent repeats the text bytes.
        let (_, rest) = body.split_once("],\"structuredContent\":").unwrap();
        let raw = rest.strip_suffix(",\"isError\":false}}").unwrap();
        assert_eq!(parsed.pointer("/result/content/0/text"), Some(&json!(raw)));
        let receipt = text_of(&parsed);
        assert_eq!(
            keys(&receipt),
            [
                "ok",
                "doc_id",
                "out_path",
                "width",
                "degraded_reasons",
                "degraded_hints",
                "degraded",
                "executed",
                "output_truncated",
                "omitted",
                "result_bytes",
                "limit_bytes"
            ]
        );
        assert_eq!(
            receipt,
            json!({
                "ok": true,
                "doc_id": "d",
                "out_path": "o.jpg",
                "width": 640,
                "degraded_reasons": ["x", "output_too_large"],
                "degraded_hints": [first_hint, too_large_hint()],
                "degraded": true,
                "executed": true,
                "output_truncated": true,
                "omitted": ["big"],
                "result_bytes": full.len(),
                "limit_bytes": 2048
            })
        );
    }

    #[test]
    fn oversized_image_is_dropped_from_receipt() {
        let args = json!({"file": "f", "out": "o.png", "return_base64": true});
        let call = Call {
            tool: "cad_render",
            args: Some(&args),
            ..Call::default()
        };
        let image = b"\x89PNG\r\n\x1a\n".repeat(1024);
        let value = json!({"ok": true, "out_path": "o.png", "degraded": false});
        let budget = Arc::new(Budget::with_frame_cap(64 << 20, 4096));
        let (body, _permit) = encode(&budget, &json!(5), &call, Ok((value, Some(image)))).unwrap();
        let parsed: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(parsed.pointer("/result/isError"), Some(&json!(false)));
        let content = parsed.pointer("/result/content").and_then(Value::as_array).unwrap();
        assert_eq!(content.len(), 1);
        assert_eq!(content[0].get("type"), Some(&json!("text")));
        let receipt = text_of(&parsed);
        assert_eq!(
            keys(&receipt),
            [
                "ok",
                "out_path",
                "degraded",
                "degraded_reasons",
                "degraded_hints",
                "executed",
                "output_truncated",
                "omitted",
                "result_bytes",
                "limit_bytes"
            ]
        );
        assert_eq!(receipt["degraded"], true);
        assert_eq!(receipt["degraded_reasons"], json!(["output_too_large"]));
        assert_eq!(receipt["degraded_hints"], json!([too_large_hint()]));
        assert_eq!(receipt["omitted"], json!(["image"]));
    }

    #[test]
    fn receipt_over_cap_reports_written_outputs() {
        let args = json!({"file": "f", "out": "o.jpg", "jpg": " ", "save_context": true});
        let call = Call {
            tool: "cad_render",
            args: Some(&args),
            ..Call::default()
        };
        // A scalar is kept in the receipt, so this one does not fit even there.
        let value = json!({"ok": true, "doc_id": "d", "out_path": "o".repeat(4096)});
        let budget = Arc::new(Budget::with_frame_cap(64 << 20, 1024));
        let (body, _permit) =
            encode(&budget, &json!(5), &call, Ok((value.clone(), None))).unwrap();
        let parsed: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(parsed.pointer("/result/isError"), Some(&json!(true)));
        let error = text_of(&parsed);
        assert_eq!(
            keys(&error),
            [
                "ok",
                "doc_id",
                "error_code",
                "error",
                "message",
                "executed",
                "side_effects",
                "result_bytes",
                "limit_bytes",
                "written",
                "degraded_reasons",
                "degraded_hints"
            ]
        );
        assert_eq!(error["executed"], true);
        assert_eq!(error["side_effects"], true);
        assert_eq!(error["written"], json!({"out": "o.jpg", "save_context": true}));
        assert_eq!(error["degraded_hints"], json!([too_large_hint()]));
        // A call that wrote files is never suggested again, even when it could be narrowed.
        let args = json!({"file": "f", "save_context": true});
        let query = Call {
            tool: "cad_query",
            args: Some(&args),
            ..Call::default()
        };
        let (body, _query_permit) =
            encode(&budget, &json!(6), &query, Ok((value.clone(), None))).unwrap();
        let error = text_of(&serde_json::from_str(&body).unwrap());
        assert_eq!(error.get("side_effects"), Some(&json!(true)));
        assert_eq!(error.get("degraded_hints"), Some(&json!([too_large_hint()])));
        // Without room even for that error, the call falls back to JSON-RPC -32002.
        let tiny = Arc::new(Budget::with_frame_cap(64 << 20, 64));
        assert!(encode(&tiny, &json!(5), &call, Ok((value, None))).is_none());
    }

    #[test]
    fn oversized_failure_suggests_nothing() {
        // With the default limit a result of this size would be narrowed; a failure is not.
        let args = json!({"file": "f"});
        let call = Call {
            tool: "cad_query",
            args: Some(&args),
            ..Call::default()
        };
        let tight = Arc::new(Budget::with_frame_cap(1 << 20, 1024));
        let failure = ToolFailure::from(format!("FileNotFound: {}", "x".repeat(4096)));
        let (body, _permit) = encode(&tight, &json!(5), &call, Err(failure)).unwrap();
        let error = text_of(&serde_json::from_str(&body).unwrap());
        assert_eq!(error.get("error_code"), Some(&json!("OUTPUT_TOO_LARGE")));
        assert_eq!(error.get("degraded_hints"), Some(&json!([too_large_hint()])));
    }

    #[test]
    fn failures_report_executed_when_known() {
        let call = Call {
            tool: "cad_annotate",
            ..Call::default()
        };
        let error_text = |budget: &Arc<Budget>, failure: ToolFailure| {
            let (body, _) = encode(budget, &json!(5), &call, Err(failure)).unwrap();
            text_of(&serde_json::from_str(&body).unwrap())
        };
        let roomy = Arc::new(Budget::new(1 << 20));
        let missing = "FileNotFound: missing.dwg".to_owned();
        let failure = ToolFailure {
            code: Some(CadErrorCode::FileNotFound),
            message: missing.clone(),
            executed: Some(false),
        };
        let error = error_text(&roomy, failure);
        assert_eq!(keys(&error), ["ok", "error_code", "error", "message", "executed"]);
        assert_eq!(error["executed"], false);
        let plain = error_text(&roomy, ToolFailure::from(missing));
        assert_eq!(keys(&plain), ["ok", "error_code", "error", "message"]);
        // An oversized failure keeps the reported value instead of the default true.
        let tight = Arc::new(Budget::with_frame_cap(1 << 20, 1024));
        let huge = ToolFailure {
            code: Some(CadErrorCode::FileNotFound),
            message: format!("FileNotFound: {}", "x".repeat(4096)),
            executed: Some(false),
        };
        let error = error_text(&tight, huge);
        assert_eq!(error.get("error_code"), Some(&json!("OUTPUT_TOO_LARGE")));
        assert_eq!(error.get("executed"), Some(&json!(false)));
        assert_eq!(error.get("side_effects"), Some(&json!(false)));
    }

    #[test]
    fn typed_cad_error_code_bypasses_message_reclassification() {
        let call = Call {
            tool: "cad_query",
            ..Call::default()
        };
        let roomy = Arc::new(Budget::new(1 << 20));
        // Construct a typed CadError whose raw payload mentions another prefix-like token
        // to verify `error_body()` preserves the typed `CadErrorCode` directly without re-parsing.
        let typed = CadError::RulePackError("FileNotFound: decoy payload".to_owned());
        let failure = ToolFailure::from(typed);
        assert_eq!(failure.code, Some(CadErrorCode::RulePackError));
        let (body, _) = encode(&roomy, &json!(7), &call, Err(failure)).unwrap();
        let parsed = text_of(&serde_json::from_str(&body).unwrap());
        assert_eq!(parsed["error_code"], "RULE_PACK_ERROR");

        // `ToolFailure::from_cad_error` with `executed` preserves both typed code and flag.
        let annotate_failure = ToolFailure::from_cad_error(
            CadError::LossyDwgWriteRefused("custom payload".to_owned()),
            Some(false),
        );
        let (body2, _) = encode(&roomy, &json!(8), &call, Err(annotate_failure)).unwrap();
        let parsed2 = text_of(&serde_json::from_str(&body2).unwrap());
        assert_eq!(parsed2["error_code"], "LOSSY_DWG_WRITE_REFUSED");
        assert_eq!(parsed2["executed"], false);
    }

    #[test]
    fn contention_still_returns_none() {
        let budget = Arc::new(Budget::new(4096));
        let call = Call {
            tool: "cad_query",
            ..Call::default()
        };
        let sized = |n: usize| Ok((json!({"s": "a".repeat(n)}), None));
        let held = encode(&budget, &json!(1), &call, sized(3 << 10)).unwrap();
        // The 2 KiB frame is within the 4096-byte cap, but the in-flight capacity is taken.
        assert!(encode(&budget, &json!(2), &call, sized(2 << 10)).is_none());
        drop(held);
        let (body, _permit) = encode(&budget, &json!(2), &call, sized(2 << 10)).unwrap();
        let parsed: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(text_of(&parsed), json!({"s": "a".repeat(2 << 10)}));

        // The free capacity fits an OUTPUT_TOO_LARGE body but not the 2 KiB frame, which is
        // within the cap, so contention must not turn into that error.
        let roomy = Arc::new(Budget::new(64 << 20));
        let need = encode(&roomy, &json!(2), &call, sized(2 << 10)).unwrap().0.len();
        let capped = Arc::new(Budget::with_frame_cap(64 << 20, need - 1));
        let error_len = encode(&capped, &json!(2), &call, sized(2 << 10)).unwrap().0.len();
        let budget = Arc::new(Budget::new(5 << 10));
        let _held = encode(&budget, &json!(1), &call, sized(3 << 10)).unwrap();
        let free = (5 << 10) - budget.used.load(Ordering::Relaxed);
        assert!(
            error_len <= free && free < need,
            "free {free}, frame {need}, error {error_len}"
        );
        assert!(encode(&budget, &json!(2), &call, sized(2 << 10)).is_none());
    }

    #[test]
    fn oversized_result_names_output_mb_when_capacity_binds() {
        // The frame cap equals the in-flight capacity, so a larger result limit cannot help.
        let budget = Arc::new(Budget::new(1024));
        let call = Call {
            tool: "cad_query",
            ..Call::default()
        };
        let value = json!({"ok": true, "s": "a".repeat(4096)});
        let (body, _permit) = encode(&budget, &json!(5), &call, Ok((value, None))).unwrap();
        let parsed: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(parsed.pointer("/result/isError"), Some(&json!(true)));
        let error = text_of(&parsed);
        assert_eq!(error.get("error_code"), Some(&json!("OUTPUT_TOO_LARGE")));
        let message = error.get("message").and_then(Value::as_str).expect("a message");
        assert!(message.ends_with("raise CADPEEK_MCP_OUTPUT_MB"), "{message}");
    }

    #[test]
    fn effective_result_limit_takes_minimum() {
        assert_eq!(effective_result_limit(6 << 20, 64 << 20), 6 << 20);
        assert_eq!(effective_result_limit(64 << 20, 64 << 20), 32 << 20);
        assert_eq!(effective_result_limit(64 << 20, 1 << 20), 1 << 20);
    }

    #[test]
    fn zero_result_limit_takes_the_default() {
        // Zero means unset: the default 6 MiB, still capped by the in-flight capacity.
        assert_eq!(effective_result_limit(0, 64 << 20), 6 << 20);
        assert_eq!(effective_result_limit(0, 1 << 20), 1 << 20);
        assert_eq!(effective_result_limit(0, 0), 0);
    }

    #[test]
    fn limit_advice_names_the_binding_limit() {
        let (result, output) = ("CADPEEK_MCP_RESULT_MB", "CADPEEK_MCP_OUTPUT_MB");
        let advice = limit_advice(6 << 20, 64 << 20);
        assert!(advice.contains(result) && !advice.contains(output), "{advice}");
        // A cap that reaches the in-flight capacity is bound by it, a zero capacity included.
        for (cap, capacity) in [(1 << 20, 1 << 20), (0, 0)] {
            let advice = limit_advice(cap, capacity);
            assert!(advice.contains(output) && !advice.contains(result), "{advice}");
        }
        // The largest MCP message cannot be raised by either setting.
        for capacity in [64 << 20, 32 << 20] {
            let advice = limit_advice(32 << 20, capacity);
            assert!(advice.contains("cannot be raised"), "{advice}");
            assert!(!advice.contains(result) && !advice.contains(output), "{advice}");
        }
    }

    const URI: &str = "maiyulao-cad://query/texts/0//d/a.dwg";

    /// The parsed `resources/read` frame of a tool result.
    fn resource_frame(
        budget: &Arc<Budget>,
        call: &Call<'_>,
        result: Result<(Value, Option<Vec<u8>>), ToolFailure>,
    ) -> Value {
        let (body, _permit) = encode_resource(budget, &json!(5), URI, call, result).expect("a frame");
        serde_json::from_str(&body).expect("the frame is JSON")
    }

    #[test]
    fn resource_frame_text_matches_tool_text() {
        let value = json!({"ok": true, "a": "x\n\\\"", "n": 1.5, "unicode": "\u{e9}"});
        // A structured session changes neither the text nor the resource frame.
        let call = Call {
            tool: "cad_query",
            structured: true,
            ..Call::default()
        };
        let budget = Arc::new(Budget::new(1 << 20));
        let (tool, _tool_permit) = encode(&budget, &json!(5), &call, Ok((value.clone(), None))).unwrap();
        let tool: Value = serde_json::from_str(&tool).unwrap();
        let text = tool.pointer("/result/content/0/text").expect("tools/call text");
        let frame = resource_frame(&budget, &call, Ok((value, None)));
        assert_eq!(keys(&frame), ["jsonrpc", "id", "result"]);
        assert_eq!(keys(&frame["result"]), ["contents"]);
        let contents = frame.pointer("/result/contents").and_then(Value::as_array).unwrap();
        assert_eq!(contents.len(), 1);
        assert_eq!(keys(&contents[0]), ["uri", "mimeType", "text"]);
        assert_eq!(contents[0].get("uri"), Some(&json!(URI)));
        assert_eq!(contents[0].get("mimeType"), Some(&json!("application/json")));
        assert_eq!(contents[0].get("text"), Some(text));
    }

    #[test]
    fn resource_file_not_found_is_32002() {
        let call = Call {
            tool: "cad_query",
            ..Call::default()
        };
        let budget = Arc::new(Budget::new(1 << 20));
        let failure = ToolFailure::from("FileNotFound: missing.dwg".to_owned());
        let frame = resource_frame(&budget, &call, Err(failure));
        assert_eq!(keys(&frame), ["jsonrpc", "id", "error"]);
        assert_eq!(
            frame["error"],
            json!({"code": -32002, "message": "Resource not found", "data": {"uri": URI}})
        );
    }

    #[test]
    fn resource_tool_error_is_32603() {
        let call = Call {
            tool: "cad_query",
            ..Call::default()
        };
        let budget = Arc::new(Budget::new(1 << 20));
        let failure = ToolFailure::from("InvalidArgs: bad layout".to_owned());
        let frame = resource_frame(&budget, &call, Err(failure));
        assert_eq!(keys(&frame), ["jsonrpc", "id", "error"]);
        let error = json!({
            "ok": false,
            "error_code": "INVALID_ARGS",
            "error": "InvalidArgs: bad layout",
            "message": "InvalidArgs: bad layout"
        });
        assert_eq!(
            frame["error"],
            json!({"code": -32603, "message": "Resource read failed", "data": {"uri": URI, "error": error}})
        );
        assert_eq!(keys(&frame["error"]["data"]), ["uri", "error"]);
    }

    #[test]
    fn resource_over_limit_is_32603_with_output_too_large() {
        let value = json!({"ok": true, "doc_id": "d", "s": "a".repeat(4096)});
        let args = json!({"file": "/d/a.dwg", "types": "ANY_TEXT", "offset": 0});
        let call = Call {
            tool: "cad_query",
            args: Some(&args),
            ..Call::default()
        };
        let roomy = Arc::new(Budget::new(64 << 20));
        let (full, _) = encode_resource(&roomy, &json!(5), URI, &call, Ok((value.clone(), None))).unwrap();
        assert!(full.len() > 1024);
        let budget = Arc::new(Budget::with_frame_cap(64 << 20, 1024));
        let (body, permit) = encode_resource(&budget, &json!(5), URI, &call, Ok((value, None))).unwrap();
        assert!(body.len() <= 1024, "error frame of {} bytes", body.len());
        let frame: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(keys(&frame), ["jsonrpc", "id", "error"]);
        assert_eq!(keys(&frame["error"]), ["code", "message", "data"]);
        assert_eq!(frame["error"]["code"], -32603);
        assert_eq!(frame["error"]["message"], "Resource read failed");
        assert_eq!(keys(&frame["error"]["data"]), ["uri", "error"]);
        assert_eq!(frame["error"]["data"]["uri"], URI);
        // The tools/call body, sized by the full resource frame: the default limit of 200
        // scaled to 80% of the cap is 200 × 1024 × 8 / (bytes × 10).
        let limit = 200 * 1024 * 8 / (full.len() * 10);
        assert!(limit >= 1 && limit < 200, "suggested limit {limit}");
        let arguments = json!({"file": "/d/a.dwg", "types": "ANY_TEXT", "offset": 0, "limit": limit});
        let error = &frame["error"]["data"]["error"];
        assert_eq!(
            keys(error),
            [
                "ok",
                "doc_id",
                "error_code",
                "error",
                "message",
                "executed",
                "side_effects",
                "result_bytes",
                "limit_bytes",
                "degraded_reasons",
                "degraded_hints"
            ]
        );
        let message = format!(
            "OutputTooLarge: tool result of {} bytes exceeds the 1024-byte MCP result limit; narrow the request or raise CADPEEK_MCP_RESULT_MB",
            full.len()
        );
        assert_eq!(
            *error,
            json!({
                "ok": false,
                "doc_id": "d",
                "error_code": "OUTPUT_TOO_LARGE",
                "error": message,
                "message": message,
                "executed": true,
                "side_effects": false,
                "result_bytes": full.len(),
                "limit_bytes": 1024,
                "degraded_reasons": ["output_too_large"],
                "degraded_hints": [too_large_hint_with(json!({"tool": "cad_query", "arguments": arguments}))]
            })
        );
        // Only the error frame holds capacity.
        assert!(budget.used.load(Ordering::Relaxed) >= body.len());
        drop(permit);
        assert_eq!(budget.used.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn resource_rejects_image_bytes() {
        let call = Call {
            tool: "cad_query",
            ..Call::default()
        };
        let budget = Arc::new(Budget::new(1 << 20));
        let frame = resource_frame(&budget, &call, Ok((json!({"ok": true}), Some(vec![1, 2, 3]))));
        assert_eq!(keys(&frame), ["jsonrpc", "id", "error"]);
        assert_eq!(frame.pointer("/error/code"), Some(&json!(-32603)));
        assert_eq!(frame.pointer("/error/data"), Some(&json!({"uri": URI})));
    }

    #[test]
    fn resource_error_that_cannot_fit_is_not_retryable() {
        let call = Call {
            tool: "cad_query",
            ..Call::default()
        };
        let value = json!({"ok": true, "doc_id": "d", "s": "a".repeat(64)});
        let failure = || ToolFailure::from("InvalidArgs: bad layout".to_owned());
        // What a roomy budget answers: the full success frame and the -32603 error frame.
        let roomy = Arc::new(Budget::new(64 << 20));
        let (success, _) = encode_resource(&roomy, &json!(5), URI, &call, Ok((value.clone(), None))).unwrap();
        let (failed, _) = encode_resource(&roomy, &json!(5), URI, &call, Err(failure())).unwrap();
        // With no output capacity not even an error frame fits, so a retry can never succeed.
        let zero = Arc::new(Budget::with_frame_cap(0, 0));
        let cases: [(Result<(Value, Option<Vec<u8>>), ToolFailure>, usize); 2] =
            [(Ok((value, None)), success.len()), (Err(failure()), failed.len())];
        for (result, full) in cases {
            let (body, permit) = encode_resource(&zero, &json!(5), URI, &call, result).expect("an answer");
            assert!(permit.is_none(), "the answer holds output capacity");
            assert_eq!(zero.used.load(Ordering::Relaxed), 0);
            let frame: Value = serde_json::from_str(&body).unwrap();
            assert_eq!(keys(&frame), ["jsonrpc", "id", "error"]);
            assert_eq!(frame.pointer("/error/code"), Some(&json!(-32603)));
            assert_eq!(frame.pointer("/error/message"), Some(&json!("Resource read failed")));
            let data = &frame["error"]["data"];
            assert_eq!(keys(data), ["uri", "retryable", "error"]);
            assert_eq!(data["uri"], URI);
            assert_eq!(data["retryable"], false);
            let error = &data["error"];
            assert_eq!(keys(error), ["ok", "error_code", "error", "message", "result_bytes", "limit_bytes"]);
            assert_eq!(error["error_code"], "OUTPUT_TOO_LARGE");
            // The size of the answer that did not fit, also named in the message.
            assert_eq!(error["result_bytes"], full);
            assert_eq!(error["limit_bytes"], 0);
            let message = format!(
                "OutputTooLarge: tool result of {full} bytes exceeds the 0-byte MCP result limit; narrow the request or raise CADPEEK_MCP_OUTPUT_MB"
            );
            assert_eq!(error["message"], message);
        }
    }

    #[test]
    fn resource_contention_still_returns_none() {
        let call = Call {
            tool: "cad_query",
            ..Call::default()
        };
        let failure = || ToolFailure::from("InvalidArgs: bad layout".to_owned());
        let held_value = || Ok((json!({"s": "a".repeat(3 << 10)}), None));
        let roomy = Arc::new(Budget::new(64 << 20));
        let need = encode_resource(&roomy, &json!(2), URI, &call, Err(failure())).unwrap().0.len();
        let held_len = encode(&roomy, &json!(1), &call, held_value()).unwrap().0.len();
        // The capacity left beside the held frame is one byte short of the error frame.
        let budget = Arc::new(Budget::new(held_len + need - 1));
        let held = encode(&budget, &json!(1), &call, held_value()).unwrap();
        let free = budget.limit - budget.used.load(Ordering::Relaxed);
        // The error frame is within the cap, so this is contention a retry can resolve.
        assert!(
            free < need && need <= budget.frame_cap,
            "free {free}, error frame {need}, cap {}",
            budget.frame_cap
        );
        assert!(encode_resource(&budget, &json!(2), URI, &call, Err(failure())).is_none());
        drop(held);
        let (body, permit) = encode_resource(&budget, &json!(2), URI, &call, Err(failure())).unwrap();
        assert!(permit.is_some(), "the error frame holds output capacity");
        let frame: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(frame.pointer("/error/code"), Some(&json!(-32603)));
        assert_eq!(frame.pointer("/error/message"), Some(&json!("Resource read failed")));
    }

    #[test]
    fn resource_suggestion_counts_two_copies_in_structured_sessions() {
        let value = json!({"ok": true, "doc_id": "d", "s": "a".repeat(4096)});
        // No limit: the default of 200 is narrowed.
        let args = json!({"file": "/d/a.dwg", "types": "ANY_TEXT", "offset": 0});
        let call = |structured| Call {
            tool: "cad_query",
            structured,
            args: Some(&args),
        };
        let roomy = Arc::new(Budget::new(64 << 20));
        let (full, _) = encode_resource(&roomy, &json!(5), URI, &call(false), Ok((value.clone(), None))).unwrap();
        let budget = Arc::new(Budget::with_frame_cap(64 << 20, 1024));
        let error = |structured| {
            let frame = resource_frame(&budget, &call(structured), Ok((value.clone(), None)));
            frame["error"]["data"]["error"].clone()
        };
        let suggested_limit = |error: &Value| {
            error
                .pointer("/degraded_hints/0/suggested_call/arguments/limit")
                .and_then(Value::as_u64)
                .expect("a suggested limit")
        };
        let (plain, structured) = (error(false), error(true));
        // Both report the resource frame actually built.
        for error in [&plain, &structured] {
            assert_eq!(error.get("result_bytes"), Some(&json!(full.len())));
            assert_eq!(error.get("limit_bytes"), Some(&json!(1024)));
        }
        // The suggested tools/call carries the result twice in a structured session.
        let want = (200 * 1024 * 8 / (2 * full.len() * 10)).max(1) as u64;
        assert_eq!(suggested_limit(&structured), want);
        assert!(
            suggested_limit(&structured) < suggested_limit(&plain),
            "structured {} plain {}",
            suggested_limit(&structured),
            suggested_limit(&plain)
        );
    }
}
