use super::codec::*;
use std::io::Cursor;

#[test]
fn rejects_crlf_and_nul_in_response_headers() {
    assert!(validate_header_pair("Content-Type", "application/json").is_ok());
    assert!(validate_header_pair("X-Test", "ok\r\nInjected: yes").is_err());
    assert!(validate_header_pair("X-Test", "bad\nline").is_err());
    assert!(validate_header_pair("X-Test", "bad\0nul").is_err());
    assert!(validate_header_pair("Bad:Name", "val").is_err());

    let mut out = Vec::new();
    let bad_resp = HttpResponse {
        status: 200,
        headers: vec![("X-Bad".to_string(), "val\r\nSet-Cookie: evil=1".to_string())],
        body: b"{}".to_vec().into(),
        close_connection: true,
    };
    assert!(write_http_response(&mut out, &bad_resp).is_err());
    assert!(out.is_empty());
}

#[test]
fn decodes_chunked_stream_preserving_trailing_pipelined_bytes() {
    let wire = b"4\r\nRust\r\n5;ext=1\r\nHello\r\n0\r\nX-Trailer: 1\r\n\r\nNEXT";
    let mut carry = Vec::new();
    let mut cursor = Cursor::new(&wire[..]);
    let mut reader = ChunkedReader::new(PrefixReader::new(&mut carry, &mut cursor));
    let mut body = Vec::new();
    std::io::Read::read_to_end(&mut reader, &mut body).unwrap();
    reader.into_carry();
    assert_eq!(body, b"RustHello");
    assert_eq!(carry, b"NEXT");
}

#[test]
fn detects_conflicting_content_length_and_transfer_encoding() {
    let head = ParsedHead {
        method: "POST".into(),
        raw_target: "/api/docs".into(),
        minor_version: 1,
        headers: vec![
            ("Content-Length".into(), b"10".to_vec()),
            ("Content-Length".into(), b"20".to_vec()),
        ],
    };
    assert!(head.content_length().is_err());

    let smuggle = ParsedHead {
        method: "POST".into(),
        raw_target: "/api/docs".into(),
        minor_version: 1,
        headers: vec![
            ("Content-Length".into(), b"10".to_vec()),
            ("Transfer-Encoding".into(), b"chunked".to_vec()),
        ],
    };
    assert!(smuggle.is_chunked().is_err());
}

#[test]
fn encodes_rfc5987_filenames_safely() {
    let encoded = percent_encode_rfc5987("平面 图\r\n\"test\".dwg");
    assert!(!encoded.contains('\r'));
    assert!(!encoded.contains('\n'));
    assert!(!encoded.contains('"'));
    assert!(encoded.ends_with(".dwg"));
}

/// Trace spans keep the error body's own code, and only a stable code (never free text that
/// could carry request data) reaches the journal.
#[test]
fn trace_reads_the_stable_error_code_from_the_body() {
    use crate::backend::WebError;
    let code = |resp: &HttpResponse| super::response_error_code(resp);
    for (err, expected) in [
        (WebError::not_found("gone"), "NOT_FOUND"),
        (WebError::internal("boom"), "SERVER_ERROR"),
        (WebError::service_unavailable("ASSISTANT_UNAVAILABLE", "x"), "ASSISTANT_UNAVAILABLE"),
    ] {
        assert_eq!(code(&HttpResponse::error(&err, false)).as_deref(), Some(expected));
    }
    let raw = |status: u16, body: &[u8]| HttpResponse {
        status,
        headers: Vec::new(),
        body: body.to_vec().into(),
        close_connection: false,
    };
    let legacy = raw(500, br#"{"error_code":"RUNTIME_ERROR"}"#);
    assert_eq!(code(&legacy).as_deref(), Some("RUNTIME_ERROR"));
    for body in [
        &b"plain text"[..],
        br#"{"message":"no code"}"#,
        br#"{"code":""}"#,
        br#"{"code":7}"#,
        br#"{"code":"/api/docs/private-id"}"#,
        br#"{"code":"not found"}"#,
    ] {
        assert_eq!(code(&raw(500, body)), None, "{}", String::from_utf8_lossy(body));
    }
}
