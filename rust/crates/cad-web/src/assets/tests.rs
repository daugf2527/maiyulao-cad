use super::*;

#[test]
fn rejects_traversal_and_normalizes_root() {
    assert_eq!(sanitize_asset_path("/").as_deref(), Some("/index.html"));
    assert_eq!(sanitize_asset_path("/assets/app.js?v=1").as_deref(), Some("/assets/app.js"));
    assert_eq!(sanitize_asset_path("/../etc/passwd"), None);
    assert_eq!(sanitize_asset_path("/assets/%2e%2e/secret"), None);
    assert_eq!(sanitize_asset_path("/a\\b"), None);
    assert_eq!(sanitize_asset_path("/a%00b"), None);
}

#[test]
fn matches_etags_and_accept_encoding_gzip() {
    assert!(etag_matches(Some("\"abc\""), "\"abc\""));
    assert!(etag_matches(Some("W/\"abc\", \"def\""), "\"abc\""));
    assert!(etag_matches(Some("*"), "\"abc\""));
    assert!(!etag_matches(Some("\"xyz\""), "\"abc\""));
    assert!(client_accepts_gzip(Some("deflate, gzip, br")));
    assert!(!client_accepts_gzip(Some("gzip;q=0, br")));
    assert!(!client_accepts_gzip(None));
}

#[test]
fn serves_ui_dir_with_etag_304_and_blocks_symlink_escape() {
    let dir = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    fs::write(outside.path().join("secret.txt"), b"top-secret").unwrap();
    fs::write(dir.path().join("index.html"), b"<html>ok</html>").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(outside.path().join("secret.txt"), dir.path().join("leak.txt")).unwrap();

    let resp = serve_asset(
        Some(dir.path()),
        AssetQuery {
            raw_path: "/",
            if_none_match: None,
            accept_encoding: Some("gzip"),
            head_only: false,
        },
    )
    .unwrap();
    assert_eq!(resp.status, 200);
    assert_eq!(resp.body, b"<html>ok</html>");
    assert_eq!(resp.content_type, "text/html; charset=utf-8");

    let not_mod = serve_asset(
        Some(dir.path()),
        AssetQuery {
            raw_path: "/index.html",
            if_none_match: Some(&resp.etag),
            accept_encoding: None,
            head_only: false,
        },
    )
    .unwrap();
    assert_eq!(not_mod.status, 304);
    assert!(not_mod.body.is_empty());

    #[cfg(unix)]
    {
        let err = serve_asset(
            Some(dir.path()),
            AssetQuery {
                raw_path: "/leak.txt",
                if_none_match: None,
                accept_encoding: None,
                head_only: false,
            },
        )
        .unwrap_err();
        assert_eq!(err.status, 404);
    }
}

#[test]
fn gunzip_decodes_rfc1952_frame_and_embedded_assets_work_when_present() {
    let raw = b"hello world cad-web gzip roundtrip";
    let deflated = miniz_oxide::deflate::compress_to_vec(raw, 9);
    let mut gz = vec![0x1f, 0x8b, 0x08, 0x00, 0x00, 0x00, 0x00, 0x00, 0x02, 0xff];
    gz.extend_from_slice(&deflated);
    gz.extend_from_slice(&[0u8; 8]);
    assert_eq!(gunzip_rfc1952(&gz, 1024).unwrap(), raw);

    if let Some(index) = find_embedded("/index.html") {
        let gz_resp = serve_asset(
            None,
            AssetQuery {
                raw_path: "/",
                if_none_match: None,
                accept_encoding: Some("gzip"),
                head_only: false,
            },
        )
        .unwrap();
        assert_eq!(gz_resp.status, 200);
        assert_eq!(gz_resp.content_encoding, Some("gzip"));
        assert_eq!(gz_resp.body, index.bytes);

        let plain_resp = serve_asset(
            None,
            AssetQuery {
                raw_path: "/",
                if_none_match: None,
                accept_encoding: None,
                head_only: false,
            },
        )
        .unwrap();
        assert_eq!(plain_resp.status, 200);
        assert_eq!(plain_resp.content_encoding, None);
        assert!(String::from_utf8_lossy(&plain_resp.body).contains("<html"));
    }
}
