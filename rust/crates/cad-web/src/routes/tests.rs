use crate::backend::{WebBinaryFile, WebCadBackend, WebDrawingSvg, WebExportKind, WebExportRequest};
use crate::{start_server, WebServerConfig};
use cad_runtime::error_classify::CadError;
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::net::{Shutdown, SocketAddr, TcpStream};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

struct StubBackend {
    cancelled_seen: Arc<AtomicBool>,
}

impl WebCadBackend for StubBackend {
    fn inspect(&self, _doc_path: &Path, layout: &str) -> Result<Value, CadError> {
        Ok(json!({ "ok": true, "active_layout": layout, "snapshot_version": "sv-1" }))
    }
    fn layers(&self, _doc_path: &Path, _layout: &str) -> Result<Value, CadError> {
        Ok(json!({ "layers": [] }))
    }
    fn layer_table(&self, _doc_path: &Path, _layout: &str) -> Result<Value, CadError> {
        Ok(json!([]))
    }
    fn properties(&self, _doc_path: &Path, layout: &str) -> Result<Value, CadError> {
        Ok(json!({ "layout": layout, "showWeights": false, "lineTypes": [], "dimStyles": [], "dimStyle": "", "own": {} }))
    }
    fn measure(&self, _doc_path: &Path, _layout: &str) -> Result<Value, CadError> {
        for _ in 0..80 {
            if cad_kernel::request_ctx::request_cancelled() {
                self.cancelled_seen.store(true, Ordering::SeqCst);
                return Err(CadError::cancelled("client closed"));
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        Ok(json!({ "ok": true }))
    }
    fn rooms(&self, _doc_path: &Path, _layout: &str) -> Result<Value, CadError> {
        Ok(json!({ "ok": true }))
    }
    fn audit(&self, _doc_path: &Path, _layout: &str) -> Result<Value, CadError> {
        Ok(json!({ "ok": true }))
    }
    fn instances(&self, _doc_path: &Path, _layout: &str, block: &str) -> Result<Value, CadError> {
        Ok(json!({ "block": block, "instances": [] }))
    }
    fn search(&self, _doc_path: &Path, _layout: &str, text: &str) -> Result<Value, CadError> {
        Ok(json!({ "query": text, "hits": [] }))
    }
    fn pick_at(&self, _doc_path: &Path, _layout: &str, bbox: [f64; 4], limit: usize) -> Result<Value, CadError> {
        Ok(json!({ "bbox": bbox, "limit": limit, "entities": [] }))
    }
    fn pick_handles(&self, _doc_path: &Path, _layout: &str, handles: &[String]) -> Result<Value, CadError> {
        Ok(json!({ "entities": handles }))
    }
    fn snap_json(&self, _doc_path: &Path, _layout: &str) -> Result<Value, CadError> {
        Ok(json!({ "layers": [], "objects": [], "edges": [], "ends": [] }))
    }
    fn snap_binary(&self, _doc_path: &Path, _layout: &str) -> Result<crate::SharedBytes, CadError> {
        Ok(vec![1u8, 2, 3, 4].into())
    }
    fn render_svg(&self, doc_path: &Path, layout: &str, _theme: &str) -> Result<WebDrawingSvg, CadError> {
        let is_blank_unseen = std::fs::read(doc_path).ok().as_deref() == Some(b"BLANK_UNSEEN");
        if is_blank_unseen {
            return Ok(WebDrawingSvg {
                layout: layout.to_string(),
                width: 1200,
                height: 720,
                bbox: [0.0, 0.0, 20_000.0, 12_000.0],
                elements: 0,
                can_order: true,
                unseen: true,
                svg_bytes: b"<svg/>".to_vec().into(),
            });
        }
        Ok(WebDrawingSvg {
            layout: layout.to_string(),
            width: 1200,
            height: 800,
            bbox: [0.0, 0.0, 100.0, 50.0],
            elements: 5,
            can_order: true,
            unseen: false,
            svg_bytes: b"<svg/>".to_vec().into(),
        })
    }
    fn diff(&self, _before: &Path, _after: &Path, _layout: &str) -> Result<Value, CadError> {
        Ok(json!({ "ok": true }))
    }
    fn export(&self, _doc_path: &Path, req: &WebExportRequest) -> Result<WebBinaryFile, CadError> {
        if req.kind == WebExportKind::Dxf {
            return Ok(WebBinaryFile {
                data: b"  0\nEOF\n".to_vec(),
                file_name: "drawing.dxf".to_string(),
                content_type: "application/octet-stream".to_string(),
            });
        }
        Ok(WebBinaryFile {
            data: b"%PDF-1.4".to_vec(),
            file_name: format!("out{:?}.pdf", req.kind),
            content_type: "application/pdf".to_string(),
        })
    }
    fn export_redline_pdf(&self, _before: &Path, _after: &Path, _layout: &str) -> Result<WebBinaryFile, CadError> {
        Ok(WebBinaryFile {
            data: b"%PDF-redline".to_vec(),
            file_name: "redline.pdf".to_string(),
            content_type: "application/pdf".to_string(),
        })
    }
    fn create_new(&self, units: &str, out_path: &Path) -> Result<Value, CadError> {
        std::fs::write(out_path, format!("0\nEOF\n;units={units}\n"))
            .map_err(|e| CadError::runtime(e.to_string()))?;
        Ok(json!({ "ok": true, "units": units, "snapshot_version": "sv-new" }))
    }
    fn apply_edit_json(&self, _doc_path: &Path, _sv: &str, _ops: &[Value], out_path: &Path) -> Result<Value, CadError> {
        std::fs::write(out_path, b"0\nEOF\n").map_err(|e| CadError::runtime(e.to_string()))?;
        Ok(json!({ "snapshot_version": "sv-2" }))
    }
    fn fingerprint(&self, _doc_path: &Path) -> Result<String, CadError> {
        Ok("sv-1".to_string())
    }
}

fn send_raw_http(addr: SocketAddr, req_bytes: &[u8]) -> (u16, String, Vec<u8>) {
    let mut stream = TcpStream::connect(addr).unwrap();
    stream.write_all(req_bytes).unwrap();
    stream.flush().unwrap();
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).unwrap();
    let split = raw.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
    let head = String::from_utf8_lossy(&raw[..split]).to_string();
    let status = head.lines().next().unwrap().split_whitespace().nth(1).unwrap().parse::<u16>().unwrap();
    (status, head, raw[split + 4..].to_vec())
}

#[test]
fn end_to_end_http_session_guard_upload_drawing_and_disconnect_cancel() {
    let root = tempfile::tempdir().unwrap();
    let ui_dir = root.path().join("ui");
    std::fs::create_dir_all(&ui_dir).unwrap();
    std::fs::write(ui_dir.join("index.html"), b"<html><body>CAD</body></html>").unwrap();

    let preloaded = root.path().join("init.dxf");
    std::fs::write(&preloaded, b"0\nEOF\n").unwrap();

    let cfg = WebServerConfig {
        work_root: Some(root.path().to_path_buf()),
        ui_dir: Some(ui_dir),
        preloaded_file: Some(preloaded),
        max_upload_bytes: 64,
        ..WebServerConfig::default()
    };
    let cancelled_seen = Arc::new(AtomicBool::new(false));
    let mut handle = start_server(cfg, Arc::new(StubBackend { cancelled_seen: Arc::clone(&cancelled_seen) })).unwrap();
    let addr = handle.bound_addr();
    let host = format!("127.0.0.1:{}", addr.port());
    let token = handle.token().to_string();

    // Static asset served without bearer token, with nosniff & CSP
    let asset_req = format!("GET / HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n");
    let (st, hdr, body) = send_raw_http(addr, asset_req.as_bytes());
    assert_eq!(st, 200);
    assert!(hdr.to_ascii_lowercase().contains("content-security-policy:"));
    assert!(hdr.to_ascii_lowercase().contains("x-content-type-options: nosniff"));
    assert_eq!(body, b"<html><body>CAD</body></html>");

    // Missing Bearer token -> 403 FORBIDDEN + Connection: close
    let unauth = format!("GET /api/session HTTP/1.1\r\nHost: {host}\r\nSec-Fetch-Site: same-origin\r\nConnection: close\r\n\r\n");
    let (st, hdr, body) = send_raw_http(addr, unauth.as_bytes());
    assert_eq!(st, 403);
    assert!(hdr.to_ascii_lowercase().contains("x-content-type-options: nosniff"));
    assert_eq!(serde_json::from_slice::<Value>(&body).unwrap()["code"], "FORBIDDEN");

    // Authorized GET /api/session -> 200 with preloaded DocSummary
    let sess_req = format!(
        "GET /api/session HTTP/1.1\r\nHost: {host}\r\nSec-Fetch-Site: same-origin\r\nAuthorization: Bearer {token}\r\nConnection: close\r\n\r\n"
    );
    let (st, _, body) = send_raw_http(addr, sess_req.as_bytes());
    assert_eq!(st, 200);
    let sess: Value = serde_json::from_slice(&body).unwrap();
    let doc_id = sess["id"].as_str().unwrap().to_string();
    assert_eq!(sess["name"], "init.dxf");

    // Streaming chunked upload exceeding max_upload_bytes -> 422 FILE_TOO_BIG + Connection: close
    let chunk_data = "x".repeat(80);
    let chunked_up = format!(
        "POST /api/docs?name=chunked.dxf HTTP/1.1\r\nHost: {host}\r\nSec-Fetch-Site: same-origin\r\nAuthorization: Bearer {token}\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n{chunk_data}\r\n0\r\n\r\n",
        chunk_data.len()
    );
    let (st, hdr, body) = send_raw_http(addr, chunked_up.as_bytes());
    assert_eq!(st, 422);
    assert!(hdr.to_ascii_lowercase().contains("connection: close"));
    assert_eq!(serde_json::from_slice::<Value>(&body).unwrap()["code"], "FILE_TOO_BIG");

    // Drawing SVG + snap.bin endpoints + headers
    let svg_req = format!(
        "GET /api/docs/{doc_id}/drawing.svg?layout=Model HTTP/1.1\r\nHost: {host}\r\nSec-Fetch-Site: same-origin\r\nAuthorization: Bearer {token}\r\nConnection: close\r\n\r\n"
    );
    let (st, hdr, body) = send_raw_http(addr, svg_req.as_bytes());
    assert_eq!(st, 200);
    assert!(hdr.contains("image/svg+xml"));
    assert!(hdr.contains("X-Cad-Can-Order: 1"));
    assert!(!hdr.contains("X-Cad-Unseen:"));
    assert_eq!(body, b"<svg/>");

    let drawing_json_req = format!(
        "GET /api/docs/{doc_id}/drawing?layout=Model HTTP/1.1\r\nHost: {host}\r\nSec-Fetch-Site: same-origin\r\nAuthorization: Bearer {token}\r\nConnection: close\r\n\r\n"
    );
    let (st, _, body) = send_raw_http(addr, drawing_json_req.as_bytes());
    assert_eq!(st, 200);
    let drawing_json: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(drawing_json["canOrder"], true);
    assert!(drawing_json.get("unseen").is_none());

    // Blank unseen Model SVG (elements == 0) + X-Cad-Unseen: 1
    let blank_payload = b"BLANK_UNSEEN";
    let blank_up = format!(
        "POST /api/docs?name=blank.dxf HTTP/1.1\r\nHost: {host}\r\nSec-Fetch-Site: same-origin\r\nAuthorization: Bearer {token}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        blank_payload.len()
    );
    let mut blank_req = blank_up.into_bytes();
    blank_req.extend_from_slice(blank_payload);
    let (st, _, body) = send_raw_http(addr, &blank_req);
    assert_eq!(st, 200);
    let blank_id = serde_json::from_slice::<Value>(&body).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    let blank_svg_req = format!(
        "GET /api/docs/{blank_id}/drawing.svg?layout=Model HTTP/1.1\r\nHost: {host}\r\nSec-Fetch-Site: same-origin\r\nAuthorization: Bearer {token}\r\nConnection: close\r\n\r\n"
    );
    let (st, hdr, _) = send_raw_http(addr, blank_svg_req.as_bytes());
    assert_eq!(st, 200);
    assert!(hdr.contains("X-Cad-Elements: 0"));
    assert!(hdr.contains("X-Cad-Unseen: 1"));
    let blank_json_req = format!(
        "GET /api/docs/{blank_id}/drawing?layout=Model HTTP/1.1\r\nHost: {host}\r\nSec-Fetch-Site: same-origin\r\nAuthorization: Bearer {token}\r\nConnection: close\r\n\r\n"
    );
    let (st, _, body) = send_raw_http(addr, blank_json_req.as_bytes());
    assert_eq!(st, 200);
    let blank_json: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(blank_json["elements"], 0);
    assert_eq!(blank_json["unseen"], true);
    assert_eq!(blank_json["canOrder"], true);

    // POST /api/docs/new + export drawing/dxf
    let new_req = format!(
        "POST /api/docs/new?units=mm HTTP/1.1\r\nHost: {host}\r\nSec-Fetch-Site: same-origin\r\nAuthorization: Bearer {token}\r\nConnection: close\r\n\r\n"
    );
    let (st, _, body) = send_raw_http(addr, new_req.as_bytes());
    assert_eq!(st, 200);
    let new_doc: Value = serde_json::from_slice(&body).unwrap();
    let new_id = new_doc["id"].as_str().unwrap().to_string();
    assert_eq!(new_doc["name"], "Drawing1.dwg");
    assert_eq!(new_doc["isNew"], true);

    let bad_new_req = format!(
        "POST /api/docs/new?units=cm HTTP/1.1\r\nHost: {host}\r\nSec-Fetch-Site: same-origin\r\nAuthorization: Bearer {token}\r\nConnection: close\r\n\r\n"
    );
    let (st, _, _) = send_raw_http(addr, bad_new_req.as_bytes());
    assert_eq!(st, 422);

    let edit_new_body = r#"{"action":{"op":"add","layer":"0","shapes":[{"type":"mtext","at":[0,0],"value":"Hi\nThere","height":250,"width":0}]},"targets":[]}"#;
    let edit_new_req = format!(
        "POST /api/docs/{new_id}/edit HTTP/1.1\r\nHost: {host}\r\nSec-Fetch-Site: same-origin\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{edit_new_body}",
        edit_new_body.len()
    );
    let (st, _, body) = send_raw_http(addr, edit_new_req.as_bytes());
    assert_eq!(st, 200);
    let edit_new_res: Value = serde_json::from_slice(&body).unwrap();
    let edited_new_id = edit_new_res["doc"]["id"].as_str().unwrap().to_string();
    assert_eq!(edit_new_res["doc"]["isNew"], true);

    let export_new_body = r#"{"kind":"drawing","layout":"Model","notes":[],"includeAudit":false}"#;
    let export_new_req = format!(
        "POST /api/docs/{edited_new_id}/export HTTP/1.1\r\nHost: {host}\r\nSec-Fetch-Site: same-origin\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{export_new_body}",
        export_new_body.len()
    );
    let (st, hdr, _) = send_raw_http(addr, export_new_req.as_bytes());
    assert_eq!(st, 200);
    assert!(hdr.contains("Drawing1.dwg"));
    assert!(!hdr.contains("-edited"));

    let export_dxf_body = r#"{"kind":"dxf","layout":"Model","notes":[],"includeAudit":false}"#;
    let export_dxf_req = format!(
        "POST /api/docs/{doc_id}/export HTTP/1.1\r\nHost: {host}\r\nSec-Fetch-Site: same-origin\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{export_dxf_body}",
        export_dxf_body.len()
    );
    let (st, hdr, body) = send_raw_http(addr, export_dxf_req.as_bytes());
    assert_eq!(st, 200);
    assert!(hdr.contains("init.dxf"));
    assert_eq!(body, b"  0\nEOF\n");

    // Assistant compatibility stubs
    let asst_req = format!(
        "GET /api/assistant HTTP/1.1\r\nHost: {host}\r\nSec-Fetch-Site: same-origin\r\nAuthorization: Bearer {token}\r\nConnection: close\r\n\r\n"
    );
    let (st, _, body) = send_raw_http(addr, asst_req.as_bytes());
    assert_eq!(st, 200);
    assert_eq!(serde_json::from_slice::<Value>(&body).unwrap(), json!({ "state": "missing" }));

    for (method, path) in [
        ("POST", format!("/api/docs/{doc_id}/ask")),
        ("POST", "/api/chats/c1/requests/r1".to_string()),
        ("POST", "/api/chats/c1/rest".to_string()),
        ("POST", "/api/chats/c1/drafts/d1".to_string()),
        ("DELETE", "/api/chats/c1/drafts/d1".to_string()),
        ("DELETE", "/api/chats/c1".to_string()),
    ] {
        let stub_req = format!(
            "{method} {path} HTTP/1.1\r\nHost: {host}\r\nSec-Fetch-Site: same-origin\r\nAuthorization: Bearer {token}\r\nConnection: close\r\n\r\n"
        );
        let (st, _, body) = send_raw_http(addr, stub_req.as_bytes());
        assert_eq!(st, 503, "{method} {path}");
        assert_eq!(serde_json::from_slice::<Value>(&body).unwrap()["code"], "ASSISTANT_UNAVAILABLE");
    }
    // Not routes of the Node helper either, so they stay unknown.
    for (method, path) in [
        ("GET", "/api/chats/c1/drafts/d1"),
        ("POST", "/api/chats/c1/drafts/"),
        ("DELETE", "/api/chats/c1/drafts/d1/x"),
        ("DELETE", "/api/chats/c1/rest"),
    ] {
        let stub_req = format!(
            "{method} {path} HTTP/1.1\r\nHost: {host}\r\nSec-Fetch-Site: same-origin\r\nAuthorization: Bearer {token}\r\nConnection: close\r\n\r\n"
        );
        let (st, _, body) = send_raw_http(addr, stub_req.as_bytes());
        assert_eq!(st, 404, "{method} {path}");
        assert_eq!(serde_json::from_slice::<Value>(&body).unwrap()["code"], "NOT_FOUND");
    }

    let snap_req = format!(
        "GET /api/docs/{doc_id}/snap.bin?layout=Model HTTP/1.1\r\nHost: {host}\r\nSec-Fetch-Site: same-origin\r\nAuthorization: Bearer {token}\r\nConnection: close\r\n\r\n"
    );
    let (st, _, body) = send_raw_http(addr, snap_req.as_bytes());
    assert_eq!(st, 200);
    assert_eq!(body, vec![1, 2, 3, 4]);

    // /properties must isolate caches by layout
    let p_model_req = format!(
        "GET /api/docs/{doc_id}/properties?layout=Model HTTP/1.1\r\nHost: {host}\r\nSec-Fetch-Site: same-origin\r\nAuthorization: Bearer {token}\r\nConnection: close\r\n\r\n"
    );
    let p_lay1_req = format!(
        "GET /api/docs/{doc_id}/properties?layout=Layout1 HTTP/1.1\r\nHost: {host}\r\nSec-Fetch-Site: same-origin\r\nAuthorization: Bearer {token}\r\nConnection: close\r\n\r\n"
    );
    let (st1, _, b1) = send_raw_http(addr, p_model_req.as_bytes());
    let (st2, _, b2) = send_raw_http(addr, p_lay1_req.as_bytes());
    assert_eq!((st1, st2), (200, 200));
    assert_eq!(serde_json::from_slice::<Value>(&b1).unwrap()["layout"], "Model");
    assert_eq!(serde_json::from_slice::<Value>(&b2).unwrap()["layout"], "Layout1");

    // Disconnect watcher cancels slow /measure call when client sends TCP FIN
    let mut abort_stream = TcpStream::connect(addr).unwrap();
    let slow_req = format!(
        "GET /api/docs/{doc_id}/measure?layout=Model HTTP/1.1\r\nHost: {host}\r\nSec-Fetch-Site: same-origin\r\nAuthorization: Bearer {token}\r\n\r\n"
    );
    abort_stream.write_all(slow_req.as_bytes()).unwrap();
    abort_stream.flush().unwrap();
    std::thread::sleep(Duration::from_millis(30));
    drop(abort_stream.shutdown(Shutdown::Both));
    drop(abort_stream);
    for _ in 0..40 {
        if cancelled_seen.load(Ordering::SeqCst) {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(cancelled_seen.load(Ordering::SeqCst));

    handle.shutdown();
}
