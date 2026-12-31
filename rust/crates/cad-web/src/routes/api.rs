//! Document, sample, edit, export, session, and diff endpoints (`web/server/routes/`).

use super::{layout_of, name_of, query_opt, AppState, QueryPairs};
use crate::backend::{WebBinaryFile, WebError, WebExportKind, WebExportRequest, WebNoteText};
use crate::edit_ops::{edit_doc, parse_edit, remember_fingerprint, MAX_NOTES};
use crate::http::codec::{percent_encode_rfc5987, HttpResponse};
use crate::jobs::CancelToken;
use crate::store::DocPlan;
use cad_kernel::request_ctx::with_request;
use serde_json::{json, Value};
use std::fs::File;
use std::io::Read;
use std::path::Path;

const MAX_EXPORT_BYTES: u64 = 1024 * 1024 * 1024;
const NEW_DRAWING_NAME: &str = "Drawing1.dwg";
const NEW_DRAWING_PLANNED_BYTES: u64 = 32 * 1024;

pub fn get_session(app: &AppState) -> Result<HttpResponse, WebError> {
    let payload = match app.store.preloaded_doc() {
        Some(doc) => serde_json::to_value(doc).map_err(|err| WebError::internal(err.to_string()))?,
        None => Value::Null,
    };
    HttpResponse::json(200, &payload)
}

pub fn get_assistant() -> Result<HttpResponse, WebError> {
    HttpResponse::json(200, &json!({ "state": "missing" }))
}

pub fn assistant_unavailable() -> WebError {
    WebError::service_unavailable(
        "ASSISTANT_UNAVAILABLE",
        "AI chat assistant is not bundled in standalone Rust server mode yet.",
    )
}

pub fn get_samples(app: &AppState) -> Result<HttpResponse, WebError> {
    let list = serde_json::to_value(app.store.list_samples())
        .map_err(|err| WebError::internal(err.to_string()))?;
    HttpResponse::json(200, &list)
}

pub fn post_samples(app: &AppState, query: &QueryPairs) -> Result<HttpResponse, WebError> {
    let name = query_opt(query, "name").unwrap_or("");
    let doc = app.store.add_sample(name)?;
    let val = serde_json::to_value(doc.summary())
        .map_err(|err| WebError::internal(err.to_string()))?;
    HttpResponse::json(200, &val)
}

pub fn post_new_doc(
    app: &AppState,
    query: &QueryPairs,
    cancel: &CancelToken,
) -> Result<HttpResponse, WebError> {
    let units = match query_opt(query, "units") {
        Some("mm") => "mm",
        Some("in") => "in",
        _ => {
            return Err(WebError::unprocessable(
                "BAD_REQUEST",
                "A new drawing needs a unit.",
            ))
        }
    };
    let mut created_meta: Option<Value> = None;
    let doc = app.store.create_doc(
        NEW_DRAWING_NAME,
        DocPlan {
            planned_bytes: NEW_DRAWING_PLANNED_BYTES,
            family: None,
            is_new: true,
        },
        |out_path| {
            let res = with_request(Some(cancel.flag()), || {
                app.backend.create_new(units, out_path)
            })?;
            created_meta = Some(res);
            Ok(())
        },
    )?;
    if let Some(meta) = &created_meta {
        remember_fingerprint(&doc, meta);
    }
    let val = serde_json::to_value(doc.summary())
        .map_err(|err| WebError::internal(err.to_string()))?;
    HttpResponse::json(200, &val)
}

pub fn delete_doc(app: &AppState, id: &str) -> Result<HttpResponse, WebError> {
    let removed_file = app.store.get_doc(id).ok().map(|d| d.file);
    app.store.remove_doc(id);
    if let Some(file) = removed_file {
        app.backend.on_doc_removed(&file);
    }
    HttpResponse::json(200, &json!({ "ok": true }))
}

pub fn post_edit(
    app: &AppState,
    id: &str,
    body: &[u8],
    cancel: &CancelToken,
) -> Result<HttpResponse, WebError> {
    let json_body = parse_json_object(body)?;
    let req = parse_edit(&json_body)?;
    let doc = app.store.get_doc(id)?;
    let outcome = edit_doc(&app.store, &doc, &req, cancel, app.backend.as_ref())?;
    let val = serde_json::to_value(outcome).map_err(|err| WebError::internal(err.to_string()))?;
    HttpResponse::json(200, &val)
}

pub fn post_export(
    app: &AppState,
    id: &str,
    body: &[u8],
    cancel: &CancelToken,
) -> Result<HttpResponse, WebError> {
    let json_body = parse_json_object(body)?;
    let obj = json_body
        .as_object()
        .ok_or_else(|| WebError::unprocessable("BAD_REQUEST", "The helper could not read this request."))?;
    let kind = obj
        .get("kind")
        .and_then(Value::as_str)
        .and_then(WebExportKind::parse)
        .ok_or_else(|| WebError::unprocessable("BAD_EXPORT", "That export type is not supported."))?;

    let layout = match obj.get("layout") {
        None | Some(Value::Null) => "auto".to_string(),
        Some(v) => name_of(v.as_str())?,
    };
    let notes = parse_notes(obj.get("notes"))?;
    let include_audit = obj.get("includeAudit").and_then(Value::as_bool) == Some(true);
    let doc = app.store.get_doc(id)?;

    if kind == WebExportKind::Drawing {
        return export_current_drawing(&doc.file, &doc.name, doc.is_new);
    }

    let req = WebExportRequest {
        kind,
        layout,
        notes,
        include_audit,
    };
    let mut file = with_request(Some(cancel.flag()), || app.backend.export(&doc.file, &req))?;
    if file.file_name.is_empty()
        || file.file_name.starts_with("drawing.")
        || file.file_name.starts_with("drawing-")
    {
        file.file_name = export_download_name(&doc.name, kind);
    }
    binary_attachment_response(file)
}

pub fn get_diff(
    app: &AppState,
    query: &QueryPairs,
    cancel: &CancelToken,
) -> Result<HttpResponse, WebError> {
    let before = app.store.get_doc(query_opt(query, "before").unwrap_or(""))?;
    let after = app.store.get_doc(query_opt(query, "after").unwrap_or(""))?;
    let layout = layout_of(query)?;
    let key = format!("diff:{}:{layout}", before.id);
    let val = after
        .jobs
        .share(&key, cancel, || app.backend.diff(&before.file, &after.file, &layout))?;
    HttpResponse::json(200, &val)
}

pub fn post_diff_pdf(
    app: &AppState,
    query: &QueryPairs,
    cancel: &CancelToken,
) -> Result<HttpResponse, WebError> {
    let before = app.store.get_doc(query_opt(query, "before").unwrap_or(""))?;
    let after = app.store.get_doc(query_opt(query, "after").unwrap_or(""))?;
    let layout = layout_of(query)?;
    let mut file = with_request(Some(cancel.flag()), || {
        app.backend
            .export_redline_pdf(&before.file, &after.file, &layout)
    })?;
    if file.file_name.is_empty()
        || file.file_name.starts_with("drawing.")
        || file.file_name.starts_with("drawing-")
    {
        let stem = Path::new(&after.name)
            .file_stem()
            .and_then(|s| s.to_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("drawing");
        file.file_name = format!("{stem}-changes.pdf");
    }
    binary_attachment_response(file)
}

fn export_download_name(doc_name: &str, kind: WebExportKind) -> String {
    let stem = Path::new(doc_name)
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("drawing");
    let (ext, suffix) = kind.file_ext_and_suffix();
    format!("{stem}{suffix}{ext}")
}

fn export_current_drawing(
    file_path: &Path,
    doc_name: &str,
    is_new: bool,
) -> Result<HttpResponse, WebError> {
    let stem = Path::new(doc_name)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("drawing");
    let ext = Path::new(doc_name)
        .extension()
        .and_then(|s| s.to_str())
        .map(|s| format!(".{s}"))
        .unwrap_or_default();
    let suffix = if is_new { "" } else { "-edited" };
    let f = File::open(file_path)
        .map_err(|err| WebError::internal(format!("Failed reading drawing file: {err}")))?;
    let mut data = Vec::new();
    f.take(MAX_EXPORT_BYTES + 1)
        .read_to_end(&mut data)
        .map_err(|err| WebError::internal(format!("Failed reading drawing file: {err}")))?;
    if data.len() as u64 > MAX_EXPORT_BYTES {
        return Err(WebError::unprocessable(
            "OUTPUT_TOO_BIG",
            "The result is too big to open here.",
        ));
    }
    binary_attachment_response(WebBinaryFile {
        data,
        file_name: format!("{stem}{suffix}{ext}"),
        content_type: "application/octet-stream".to_string(),
    })
}

fn binary_attachment_response(file: WebBinaryFile) -> Result<HttpResponse, WebError> {
    let encoded_name = percent_encode_rfc5987(&file.file_name);
    let content_type = if file.content_type.is_empty() {
        "application/octet-stream".to_string()
    } else {
        file.content_type
    };
    Ok(HttpResponse {
        status: 200,
        headers: vec![
            ("Content-Type".to_string(), content_type),
            (
                "Content-Disposition".to_string(),
                format!("attachment; filename*=UTF-8''{encoded_name}"),
            ),
        ],
        body: file.data.into(),
        close_connection: false,
    })
}

pub fn parse_json_object(body: &[u8]) -> Result<Value, WebError> {
    let val: Value = serde_json::from_slice(body)
        .map_err(|_| WebError::unprocessable("BAD_REQUEST", "The helper could not read this request."))?;
    if !val.is_object() {
        return Err(WebError::unprocessable(
            "BAD_REQUEST",
            "The helper could not read this request.",
        ));
    }
    Ok(val)
}

fn parse_notes(raw: Option<&Value>) -> Result<Vec<WebNoteText>, WebError> {
    let Some(arr) = raw.and_then(Value::as_array) else {
        return Ok(Vec::new());
    };
    if arr.len() > MAX_NOTES {
        return Err(WebError::unprocessable(
            "TOO_MANY_NOTES",
            "Up to 1,000 notes can be saved at a time.",
        ));
    }
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let Some(obj) = item.as_object() else {
            continue;
        };
        let Some(x) = obj.get("x").and_then(Value::as_f64).filter(|n| n.is_finite()) else {
            continue;
        };
        let Some(y) = obj.get("y").and_then(Value::as_f64).filter(|n| n.is_finite()) else {
            continue;
        };
        let Some(msg) = obj.get("message").and_then(Value::as_str) else {
            continue;
        };
        let message: String = msg.chars().take(500).collect();
        out.push(WebNoteText { x, y, message });
    }
    Ok(out)
}
