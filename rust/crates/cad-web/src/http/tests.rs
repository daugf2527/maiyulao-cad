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
