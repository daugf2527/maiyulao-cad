//! HTTP/1.1 request head parser (`httparse`) and streaming body decoders
//! (`Content-Length` and `Transfer-Encoding: chunked`).

pub use super::response::{
    percent_encode_rfc5987, validate_header_pair, write_http_response, HttpBody, HttpResponse,
    SharedBytes,
};

use crate::backend::WebError;
use std::io::{self, ErrorKind, Read};
use std::net::TcpStream;
use std::time::{Duration, Instant};

pub const MAX_HEADER_BYTES: usize = 64 * 1024;
pub const MAX_HEADERS: usize = 128;
pub const HEADER_READ_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_CHUNK_LINE_BYTES: usize = 4 * 1024;
const MAX_TRAILER_BYTES: usize = 16 * 1024;

/// Parsed HTTP/1.x request head.
#[derive(Debug, Clone)]
pub struct ParsedHead {
    pub method: String,
    pub raw_target: String,
    pub minor_version: u8,
    pub headers: Vec<(String, Vec<u8>)>,
}

impl ParsedHead {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .and_then(|(_, v)| std::str::from_utf8(v).ok())
            .map(str::trim)
    }

    pub fn path_and_query(&self) -> (&str, &str) {
        let target = strip_http_origin(&self.raw_target);
        match target.split_once('?') {
            Some((p, q)) => (p, q),
            None => (target, ""),
        }
    }

    pub fn is_chunked(&self) -> Result<bool, WebError> {
        let te_values: Vec<&str> = self
            .headers
            .iter()
            .filter(|(k, _)| k.eq_ignore_ascii_case("transfer-encoding"))
            .filter_map(|(_, v)| std::str::from_utf8(v).ok())
            .collect();
        if te_values.is_empty() {
            return Ok(false);
        }
        let has_cl = self
            .headers
            .iter()
            .any(|(k, _)| k.eq_ignore_ascii_case("content-length"));
        if has_cl {
            return Err(WebError::bad_request(
                "BAD_REQUEST",
                "Conflicting Content-Length and Transfer-Encoding headers.",
            ));
        }
        let joined = te_values.join(",");
        let last = joined
            .split(',')
            .map(str::trim)
            .rfind(|s| !s.is_empty())
            .unwrap_or("");
        if last.eq_ignore_ascii_case("chunked") {
            Ok(true)
        } else {
            Err(WebError::bad_request(
                "BAD_REQUEST",
                "Unsupported Transfer-Encoding.",
            ))
        }
    }

    pub fn content_length(&self) -> Result<Option<u64>, WebError> {
        let mut parsed: Option<u64> = None;
        for (name, raw) in &self.headers {
            if !name.eq_ignore_ascii_case("content-length") {
                continue;
            }
            let text = std::str::from_utf8(raw)
                .map(str::trim)
                .map_err(|_| WebError::bad_request("BAD_REQUEST", "Invalid Content-Length header."))?;
            if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
                return Err(WebError::bad_request("BAD_REQUEST", "Invalid Content-Length header."));
            }
            let val = text
                .parse::<u64>()
                .map_err(|_| WebError::bad_request("BAD_REQUEST", "Invalid Content-Length header."))?;
            if let Some(prev) = parsed {
                if prev != val {
                    return Err(WebError::bad_request(
                        "BAD_REQUEST",
                        "Conflicting Content-Length headers.",
                    ));
                }
            }
            parsed = Some(val);
        }
        Ok(parsed)
    }

    pub fn wants_close(&self) -> bool {
        let mut saw_keep_alive = false;
        for (name, raw) in &self.headers {
            if !name.eq_ignore_ascii_case("connection") {
                continue;
            }
            if let Ok(val) = std::str::from_utf8(raw) {
                for tok in val.split(',').map(str::trim) {
                    if tok.eq_ignore_ascii_case("close") {
                        return true;
                    }
                    if tok.eq_ignore_ascii_case("keep-alive") {
                        saw_keep_alive = true;
                    }
                }
            }
        }
        self.minor_version == 0 && !saw_keep_alive
    }
}

fn strip_http_origin(target: &str) -> &str {
    if let Some(rest) = target.strip_prefix("http://") {
        match rest.find('/') {
            Some(idx) => &rest[idx..],
            None => "/",
        }
    } else {
        target
    }
}

/// Errors encountered while reading an HTTP request head from a TCP socket.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HttpReadError {
    Timeout,
    HeaderTooLarge,
    Malformed,
    Io(String),
}

/// Read and parse an HTTP/1.x request head, returning `Ok(None)` on clean idle EOF.
pub fn read_request_head(
    stream: &mut TcpStream,
    carry: &mut Vec<u8>,
) -> Result<Option<ParsedHead>, HttpReadError> {
    let deadline = Instant::now() + HEADER_READ_TIMEOUT;
    loop {
        if !carry.is_empty() {
            if let Some(parsed) = try_parse_head(carry)? {
                return Ok(Some(parsed));
            }
        }
        if carry.len() >= MAX_HEADER_BYTES {
            return Err(HttpReadError::HeaderTooLarge);
        }
        if Instant::now() >= deadline {
            return Err(HttpReadError::Timeout);
        }
        let mut tmp = [0u8; 4096];
        let max_read = (MAX_HEADER_BYTES - carry.len()).min(tmp.len());
        let n = match stream.read(&mut tmp[..max_read]) {
            Ok(n) => n,
            Err(err) if matches!(err.kind(), ErrorKind::TimedOut | ErrorKind::WouldBlock) => {
                return Err(HttpReadError::Timeout);
            }
            Err(err) if err.kind() == ErrorKind::Interrupted => continue,
            Err(err) => return Err(HttpReadError::Io(err.to_string())),
        };
        if n == 0 {
            if carry.is_empty() {
                return Ok(None);
            }
            return Err(HttpReadError::Malformed);
        }
        carry.extend_from_slice(&tmp[..n]);
    }
}

fn try_parse_head(carry: &mut Vec<u8>) -> Result<Option<ParsedHead>, HttpReadError> {
    let mut header_buf = [httparse::EMPTY_HEADER; MAX_HEADERS];
    let mut req = httparse::Request::new(&mut header_buf);
    let parsed = match req.parse(carry) {
        Ok(httparse::Status::Complete(head_len)) => {
            let method = req.method.unwrap_or("").to_string();
            let raw_target = req.path.unwrap_or("").to_string();
            let minor_version = req.version.unwrap_or(1);
            let headers = req
                .headers
                .iter()
                .map(|h| (h.name.to_string(), h.value.to_vec()))
                .collect();
            Some((
                head_len,
                ParsedHead {
                    method,
                    raw_target,
                    minor_version,
                    headers,
                },
            ))
        }
        Ok(httparse::Status::Partial) => None,
        Err(httparse::Error::TooManyHeaders) => return Err(HttpReadError::HeaderTooLarge),
        Err(_) => return Err(HttpReadError::Malformed),
    };
    if let Some((head_len, head)) = parsed {
        carry.drain(..head_len);
        Ok(Some(head))
    } else {
        Ok(None)
    }
}

/// Reader that drains buffered prefix bytes from `carry` before reading from `inner`.
pub struct PrefixReader<'a, R: Read> {
    carry: &'a mut Vec<u8>,
    inner: &'a mut R,
}

impl<'a, R: Read> PrefixReader<'a, R> {
    pub fn new(carry: &'a mut Vec<u8>, inner: &'a mut R) -> Self {
        Self { carry, inner }
    }
}

impl<R: Read> Read for PrefixReader<'_, R> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if out.is_empty() {
            return Ok(0);
        }
        if !self.carry.is_empty() {
            let n = out.len().min(self.carry.len());
            out[..n].copy_from_slice(&self.carry[..n]);
            self.carry.drain(..n);
            return Ok(n);
        }
        self.inner.read(out)
    }
}

/// Streaming HTTP/1.1 `Transfer-Encoding: chunked` body decoder using `httparse::parse_chunk_size`.
pub struct ChunkedReader<'a, R: Read> {
    inner: PrefixReader<'a, R>,
    buf: Vec<u8>,
    remaining_in_chunk: u64,
    need_chunk_crlf: bool,
    finished: bool,
}

impl<'a, R: Read> ChunkedReader<'a, R> {
    pub fn new(inner: PrefixReader<'a, R>) -> Self {
        Self {
            inner,
            buf: Vec::new(),
            remaining_in_chunk: 0,
            need_chunk_crlf: false,
            finished: false,
        }
    }

    pub fn into_carry(self) {
        if !self.buf.is_empty() {
            let mut rest = self.buf;
            rest.extend_from_slice(self.inner.carry);
            *self.inner.carry = rest;
        }
    }

    fn fill_buf(&mut self, max_buf: usize) -> io::Result<()> {
        if self.buf.len() >= max_buf {
            return Err(io::Error::new(ErrorKind::InvalidData, "chunk framing too large"));
        }
        let mut tmp = [0u8; 4096];
        let want = (max_buf - self.buf.len()).min(tmp.len());
        let n = self.inner.read(&mut tmp[..want])?;
        if n == 0 {
            return Err(io::Error::new(ErrorKind::UnexpectedEof, "unexpected EOF in chunked body"));
        }
        self.buf.extend_from_slice(&tmp[..n]);
        Ok(())
    }

    fn consume_crlf(&mut self) -> io::Result<()> {
        while self.buf.len() < 2 {
            self.fill_buf(MAX_CHUNK_LINE_BYTES)?;
        }
        if &self.buf[..2] != b"\r\n" {
            return Err(io::Error::new(ErrorKind::InvalidData, "missing chunk CRLF"));
        }
        self.buf.drain(..2);
        Ok(())
    }

    fn consume_trailers(&mut self) -> io::Result<()> {
        loop {
            if self.buf.starts_with(b"\r\n") {
                self.buf.drain(..2);
                return Ok(());
            }
            if let Some(pos) = self.buf.windows(4).position(|w| w == b"\r\n\r\n") {
                self.buf.drain(..pos + 4);
                return Ok(());
            }
            self.fill_buf(MAX_TRAILER_BYTES)?;
        }
    }
}

impl<R: Read> Read for ChunkedReader<'_, R> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if out.is_empty() || self.finished {
            return Ok(0);
        }
        loop {
            if self.remaining_in_chunk > 0 {
                let want = out
                    .len()
                    .min(usize::try_from(self.remaining_in_chunk).unwrap_or(usize::MAX));
                let n = if !self.buf.is_empty() {
                    let take = want.min(self.buf.len());
                    out[..take].copy_from_slice(&self.buf[..take]);
                    self.buf.drain(..take);
                    take
                } else {
                    let read_n = self.inner.read(&mut out[..want])?;
                    if read_n == 0 {
                        return Err(io::Error::new(ErrorKind::UnexpectedEof, "truncated chunk payload"));
                    }
                    read_n
                };
                self.remaining_in_chunk -= n as u64;
                if self.remaining_in_chunk == 0 {
                    self.need_chunk_crlf = true;
                }
                return Ok(n);
            }
            if self.need_chunk_crlf {
                self.consume_crlf()?;
                self.need_chunk_crlf = false;
            }
            match httparse::parse_chunk_size(&self.buf) {
                Ok(httparse::Status::Complete((consumed, size))) => {
                    self.buf.drain(..consumed);
                    if size == 0 {
                        self.consume_trailers()?;
                        self.finished = true;
                        return Ok(0);
                    }
                    self.remaining_in_chunk = size;
                }
                Ok(httparse::Status::Partial) => {
                    self.fill_buf(MAX_CHUNK_LINE_BYTES)?;
                }
                Err(_) => {
                    return Err(io::Error::new(ErrorKind::InvalidData, "invalid chunk size"));
                }
            }
        }
    }
}

/// Read a bounded JSON request body (`<= max_bytes`), verifying full `Content-Length` if fixed.
pub fn read_bounded_body<R: Read>(
    reader: &mut R,
    expected_len: Option<u64>,
    max_bytes: usize,
) -> Result<Vec<u8>, WebError> {
    let mut limited = reader.take((max_bytes as u64).saturating_add(1));
    let mut out = Vec::new();
    let mut buf = [0u8; 16 * 1024];
    loop {
        let n = limited
            .read(&mut buf)
            .map_err(|err| WebError::bad_request("BAD_REQUEST", format!("Failed reading request body: {err}")))?;
        if n == 0 {
            break;
        }
        if out.len().saturating_add(n) > max_bytes {
            return Err(WebError::unprocessable(
                "REQUEST_TOO_BIG",
                "That is too much for one request.",
            ));
        }
        out.extend_from_slice(&buf[..n]);
    }
    if let Some(expected) = expected_len {
        if (out.len() as u64) < expected {
            return Err(WebError::bad_request(
                "BAD_REQUEST",
                "Incomplete request body before connection closed.",
            ));
        }
    }
    Ok(out)
}
