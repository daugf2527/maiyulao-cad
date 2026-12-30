//! Outgoing HTTP/1.1 response serialization with strict CRLF/NUL header validation
//! and RFC 5987 Content-Disposition filename encoding.

use crate::backend::WebError;
use serde_json::Value;
use std::io::{self, BufWriter, ErrorKind, Write};
use std::ops::Deref;
use std::sync::Arc;

/// Immutable shared byte buffer for zero-copy HTTP binary responses.
pub type SharedBytes = Arc<[u8]>;

/// Outgoing HTTP body supporting owned `Vec<u8>` or zero-copy [`SharedBytes`].
#[derive(Debug, Clone)]
pub enum HttpBody {
    Owned(Vec<u8>),
    Shared(SharedBytes),
}

impl HttpBody {
    #[inline]
    pub fn as_bytes(&self) -> &[u8] {
        match self {
            Self::Owned(v) => v.as_slice(),
            Self::Shared(s) => s.as_ref(),
        }
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.as_bytes().len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.as_bytes().is_empty()
    }
}

impl Deref for HttpBody {
    type Target = [u8];

    #[inline]
    fn deref(&self) -> &Self::Target {
        self.as_bytes()
    }
}

impl AsRef<[u8]> for HttpBody {
    #[inline]
    fn as_ref(&self) -> &[u8] {
        self.as_bytes()
    }
}

impl From<Vec<u8>> for HttpBody {
    #[inline]
    fn from(value: Vec<u8>) -> Self {
        Self::Owned(value)
    }
}

impl From<SharedBytes> for HttpBody {
    #[inline]
    fn from(value: SharedBytes) -> Self {
        Self::Shared(value)
    }
}

/// Outgoing HTTP/1.1 response ready to serialize.
#[derive(Debug, Clone)]
pub struct HttpResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: HttpBody,
    pub close_connection: bool,
}

impl HttpResponse {
    pub fn json(status: u16, value: &Value) -> Result<Self, WebError> {
        let body = serde_json::to_vec(value)
            .map_err(|err| WebError::internal(format!("Failed encoding JSON response: {err}")))?;
        Ok(Self {
            status,
            headers: vec![("Content-Type".to_string(), "application/json; charset=utf-8".to_string())],
            body: body.into(),
            close_connection: false,
        })
    }

    pub fn error(err: &WebError, close_connection: bool) -> Self {
        let body = serde_json::to_vec(&err.to_json_value())
            .unwrap_or_else(|_| br#"{"code":"SERVER_ERROR","message":"Internal error"}"#.to_vec());
        Self {
            status: err.status,
            headers: vec![("Content-Type".to_string(), "application/json; charset=utf-8".to_string())],
            body: body.into(),
            close_connection,
        }
    }
}

/// Reject header injection (`\r`, `\n`, `\0`) in outgoing header names and values.
pub fn validate_header_pair(name: &str, value: &str) -> Result<(), WebError> {
    let bad_name = name.is_empty() || name.bytes().any(|b| !b.is_ascii_graphic() || b == b':');
    let bad_value = value.bytes().any(|b| matches!(b, b'\r' | b'\n' | 0));
    if bad_name || bad_value {
        return Err(WebError::internal(
            "Rejected unsafe response header containing control characters.",
        ));
    }
    Ok(())
}

/// Write an [`HttpResponse`] over `writer`, enforcing CRLF/NUL header validation.
pub fn write_http_response<W: Write>(writer: &mut W, resp: &HttpResponse) -> io::Result<()> {
    let mut has_nosniff = false;
    for (name, value) in &resp.headers {
        validate_header_pair(name, value)
            .map_err(|_| io::Error::new(ErrorKind::InvalidInput, "unsafe header value"))?;
        if name.eq_ignore_ascii_case("x-content-type-options") {
            has_nosniff = true;
        }
    }
    let mut buf = BufWriter::with_capacity(16 * 1024, writer);
    write!(buf, "HTTP/1.1 {} {}\r\n", resp.status, reason_phrase(resp.status))?;
    for (name, value) in &resp.headers {
        if name.eq_ignore_ascii_case("content-length") || name.eq_ignore_ascii_case("connection") {
            continue;
        }
        write!(buf, "{name}: {value}\r\n")?;
    }
    if !has_nosniff {
        buf.write_all(b"X-Content-Type-Options: nosniff\r\n")?;
    }
    let conn = if resp.close_connection { "close" } else { "keep-alive" };
    write!(
        buf,
        "Content-Length: {}\r\nConnection: {conn}\r\n\r\n",
        resp.body.len()
    )?;
    buf.write_all(&resp.body)?;
    buf.flush()
}

/// Percent-encode a download filename for `Content-Disposition: attachment; filename*=UTF-8''...`.
pub fn percent_encode_rfc5987(input: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(input.len());
    for b in input.bytes() {
        let safe = b.is_ascii_alphanumeric()
            || matches!(
                b,
                b'!' | b'#' | b'$' | b'&' | b'+' | b'-' | b'.' | b'^' | b'_' | b'`' | b'|' | b'~'
            );
        if safe {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(HEX[usize::from(b >> 4)] as char);
            out.push(HEX[usize::from(b & 0x0f)] as char);
        }
    }
    out
}

fn reason_phrase(status: u16) -> &'static str {
    match status {
        200 => "OK",
        304 => "Not Modified",
        400 => "Bad Request",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        408 => "Request Timeout",
        413 => "Payload Too Large",
        422 => "Unprocessable Content",
        431 => "Request Header Fields Too Large",
        500 => "Internal Server Error",
        503 => "Service Unavailable",
        504 => "Gateway Timeout",
        _ => "Unknown",
    }
}
