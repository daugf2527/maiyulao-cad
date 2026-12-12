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

pub(super) fn encode(
    budget: &Arc<Budget>,
    id: &Value,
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
        result: ToolResult { content, is_error },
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
        let encode_one = || encode(&budget, &json!(5), Ok((text.clone(), Some(image.clone()))));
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
}
