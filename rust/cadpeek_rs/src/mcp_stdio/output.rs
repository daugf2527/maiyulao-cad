//! Keep a single serialized JSON-RPC frame. Serde escapes the nested tool JSON
//! and base64 writes the image in chunks. The permit follows the frame through
//! the worker, queue and writer, including cancellation and broken pipes.
use super::*;
use serde::{Serialize, Serializer};
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};

pub(super) struct Budget {
    limit: usize,
    used: AtomicUsize,
}

impl Default for Budget {
    fn default() -> Self {
        Self::new(crate::parse_cache_budget_bytes("CADPEEK_MCP_OUTPUT_MB", 64))
    }
}

impl Budget {
    pub(super) fn new(limit: usize) -> Self {
        Self {
            limit,
            used: AtomicUsize::new(0),
        }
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
        let required = self
            .data
            .len()
            .checked_add(buf.len())
            .ok_or(io::ErrorKind::FileTooLarge)?;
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
}

/// Only the seven core tools declare an `outputSchema`.
fn is_core_tool(tool: &str) -> bool {
    cad_plugin_api::COMMAND_SPECS
        .iter()
        .any(|s| s.mcp_tool_name == tool)
}

pub(super) fn encode(
    budget: &Arc<Budget>,
    id: &Value,
    call: &Call<'_>,
    result: Result<(Value, Option<Vec<u8>>), String>,
) -> Option<(String, Permit)> {
    let (text, image, is_error) = match result {
        Ok((text, image)) => (text, image, false),
        Err(message) => {
            let code = classify_mcp_error(&message);
            (
                json!({"ok":false,"error_code":code,"message":message}),
                None,
                true,
            )
        }
    };
    // structuredContent is this same Value written compactly, exactly as the text
    // block's string is, so the two are byte-for-byte equal; errors never carry it.
    let structured = (call.structured && !is_error && is_core_tool(call.tool)).then_some(&text);
    let mut content = vec![Content::Text { text: &text }];
    if let Some(bytes) = image.as_deref() {
        let mime =
            image::guess_format(bytes).map_or("application/octet-stream", |f| f.to_mime_type());
        content.push(Content::Image { data: bytes, mime });
    }
    let mut body = Body {
        data: Vec::new(),
        permit: Permit {
            budget: Arc::clone(budget),
            bytes: 0,
        },
    };
    let frame = Response {
        jsonrpc: "2.0",
        id,
        result: ToolResult {
            content,
            structured,
            is_error,
        },
    };
    serde_json::to_writer(&mut body, &frame).ok()?;
    Some((String::from_utf8(body.data).ok()?, body.permit))
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
