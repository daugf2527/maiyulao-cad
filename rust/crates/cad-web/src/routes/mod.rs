//! HTTP route dispatch (`web/server/routes/`), query decoding, and input validation.

pub mod api;
pub mod docs;

#[cfg(test)]
mod tests;

use crate::assets::{serve_asset, AssetQuery, SECURITY_CSP};
use crate::backend::{WebCadBackend, WebError};
use crate::edit_ops::is_name;
use crate::guard::SessionGuard;
use crate::http::codec::{HttpResponse, ParsedHead};
use crate::jobs::CancelToken;
use crate::store::DocStore;
use std::path::PathBuf;
use std::sync::Arc;

/// Shared server state injected into every HTTP worker.
pub struct AppState {
    pub backend: Arc<dyn WebCadBackend>,
    pub store: Arc<DocStore>,
    pub guard: Arc<SessionGuard>,
    pub ui_dir: Option<PathBuf>,
    pub dev_proxy: bool,
}

pub type QueryPairs = Vec<(String, String)>;

pub fn is_api_path(path: &str) -> bool {
    path == "/api" || path.starts_with("/api/")
}

/// Only stable operation names are safe to log. Never emit ids, raw paths or query strings.
pub(crate) fn trace_verb(path: &str) -> &str {
    match path {
        "/api/session" => "session",
        "/api/assistant" => "assistant",
        "/api/samples" => "samples",
        "/api/docs" => "upload",
        "/api/docs/new" => "new",
        "/api/diff" => "diff",
        "/api/diff/pdf" => "diff.pdf",
        _ => {
            let Some(rest) = path.strip_prefix("/api/docs/") else {
                return "unknown";
            };
            let Some((_, endpoint)) = rest.split_once('/') else {
                return "doc";
            };
            match endpoint {
                "inspect" | "layers" | "layer-table" | "properties" | "measure" | "rooms"
                | "rooms.bin" | "audit" | "instances" | "instances.bin" | "search" | "at"
                | "objects" | "pick.bin" | "snap" | "snap.bin" | "drawing" | "drawing.svg"
                | "drawing.bin" | "edit" | "export" | "ask" => endpoint,
                _ => "unknown",
            }
        }
    }
}

/// Dispatch an authenticated HTTP request to `/api/*` or static assets.
pub fn dispatch(
    app: &AppState,
    head: &ParsedHead,
    body: &[u8],
    cancel: &CancelToken,
) -> HttpResponse {
    let (raw_path, raw_query) = head.path_and_query();
    if is_api_path(raw_path) {
        let query = match parse_query_pairs(raw_query) {
            Ok(q) => q,
            Err(err) => return HttpResponse::error(&err, false),
        };
        let sub_path = raw_path.strip_prefix("/api").unwrap_or("");
        match dispatch_api(app, head, sub_path, &query, body, cancel) {
            Ok(resp) => resp,
            Err(err) => HttpResponse::error(&err, false),
        }
    } else {
        serve_static(app, head, raw_path)
    }
}

fn dispatch_api(
    app: &AppState,
    head: &ParsedHead,
    sub_path: &str,
    query: &QueryPairs,
    body: &[u8],
    cancel: &CancelToken,
) -> Result<HttpResponse, WebError> {
    let method = head.method.as_str();
    match (method, sub_path) {
        ("GET", "/session") => api::get_session(app),
        ("GET", "/assistant") => api::get_assistant(),
        ("GET", "/samples") => api::get_samples(app),
        ("POST", "/samples") => api::post_samples(app, query),
        ("POST", "/docs/new") => api::post_new_doc(app, query, cancel),
        ("GET", "/diff") => api::get_diff(app, query, cancel),
        ("POST", "/diff/pdf") => api::post_diff_pdf(app, query, cancel),
        _ => {
            if let Some(rest) = sub_path.strip_prefix("/docs/") {
                return dispatch_doc_subpath(app, head, rest, query, body, cancel);
            }
            if let Some(rest) = sub_path.strip_prefix("/chats/") {
                return dispatch_chat_subpath(method, rest);
            }
            Err(WebError::not_found("Route not found."))
        }
    }
}

fn dispatch_doc_subpath(
    app: &AppState,
    head: &ParsedHead,
    rest: &str,
    query: &QueryPairs,
    body: &[u8],
    cancel: &CancelToken,
) -> Result<HttpResponse, WebError> {
    let method = head.method.as_str();
    let (id, endpoint) = match rest.split_once('/') {
        Some((id, ep)) => (id, Some(ep)),
        None => (rest, None),
    };
    match (method, endpoint) {
        ("DELETE", None) => api::delete_doc(app, id),
        ("POST", Some("edit")) => api::post_edit(app, id, body, cancel),
        ("POST", Some("export")) => api::post_export(app, id, body, cancel),
        ("POST", Some("ask")) if !id.is_empty() => Err(api::assistant_unavailable()),
        ("GET", Some(sheet_ep)) => docs::dispatch_sheet(app, id, sheet_ep, query, cancel),
        _ => Err(WebError::not_found("Route not found.")),
    }
}

fn dispatch_chat_subpath(method: &str, rest: &str) -> Result<HttpResponse, WebError> {
    if rest.is_empty() {
        return Err(WebError::not_found("Route not found."));
    }
    match rest.split_once('/') {
        None if method == "DELETE" => Err(api::assistant_unavailable()),
        Some((chat, tail)) if !chat.is_empty() => {
            // Same routes as `web/server/routes/assistant.ts`: one id after the prefix, nothing more.
            let one = |prefix: &str| {
                tail.strip_prefix(prefix)
                    .is_some_and(|id| !id.is_empty() && !id.contains('/'))
            };
            let known = match method {
                "POST" => tail == "rest" || one("requests/") || one("drafts/"),
                "DELETE" => one("drafts/"),
                _ => false,
            };
            if known {
                Err(api::assistant_unavailable())
            } else {
                Err(WebError::not_found("Route not found."))
            }
        }
        _ => Err(WebError::not_found("Route not found.")),
    }
}

fn serve_static(app: &AppState, head: &ParsedHead, raw_path: &str) -> HttpResponse {
    let head_only = head.method.eq_ignore_ascii_case("HEAD");
    if !head_only && !head.method.eq_ignore_ascii_case("GET") {
        return HttpResponse::error(
            &WebError {
                status: 405,
                code: "METHOD_NOT_ALLOWED".to_string(),
                message: "Method not allowed.".to_string(),
                hint: None,
            },
            false,
        );
    }
    let query = AssetQuery {
        raw_path,
        if_none_match: head.header("if-none-match"),
        accept_encoding: head.header("accept-encoding"),
        head_only,
    };
    match serve_asset(app.ui_dir.as_deref(), query) {
        Ok(asset) => {
            let mut headers = vec![
                ("Content-Type".to_string(), asset.content_type.to_string()),
                ("ETag".to_string(), asset.etag),
                ("Cache-Control".to_string(), asset.cache_control.to_string()),
                ("X-Content-Type-Options".to_string(), "nosniff".to_string()),
                ("Content-Security-Policy".to_string(), SECURITY_CSP.to_string()),
            ];
            if let Some(enc) = asset.content_encoding {
                headers.push(("Content-Encoding".to_string(), enc.to_string()));
            }
            if asset.vary_accept_encoding {
                headers.push(("Vary".to_string(), "Accept-Encoding".to_string()));
            }
            HttpResponse {
                status: asset.status,
                headers,
                body: asset.body.into(),
                close_connection: false,
            }
        }
        Err(err) => HttpResponse::error(&err, false),
    }
}

pub fn query_opt<'a>(pairs: &'a QueryPairs, key: &str) -> Option<&'a str> {
    pairs.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
}

pub fn name_of(value: Option<&str>) -> Result<String, WebError> {
    match value {
        Some(s) if is_name(s) => Ok(s.to_string()),
        _ => Err(WebError::unprocessable("BAD_NAME", "That name is not valid.")),
    }
}

pub fn layout_of(pairs: &QueryPairs) -> Result<String, WebError> {
    match query_opt(pairs, "layout") {
        None => Ok("auto".to_string()),
        Some(raw) => name_of(Some(raw)),
    }
}

pub fn box_of(pairs: &QueryPairs) -> Result<[f64; 4], WebError> {
    let raw = query_opt(pairs, "bbox").unwrap_or("");
    let parts: Vec<&str> = raw.split(',').collect();
    if parts.len() != 4 {
        return Err(WebError::unprocessable("BAD_POINT", "That point is not valid."));
    }
    let mut nums = [0.0f64; 4];
    for (idx, part) in parts.iter().enumerate() {
        let trimmed = part.trim();
        if trimmed.is_empty() {
            return Err(WebError::unprocessable("BAD_POINT", "That point is not valid."));
        }
        let val = trimmed
            .parse::<f64>()
            .ok()
            .filter(|n| n.is_finite())
            .ok_or_else(|| WebError::unprocessable("BAD_POINT", "That point is not valid."))?;
        nums[idx] = val;
    }
    Ok(nums)
}

pub fn parse_query_pairs(raw_query: &str) -> Result<QueryPairs, WebError> {
    let mut out = Vec::new();
    if raw_query.is_empty() {
        return Ok(out);
    }
    for pair in raw_query.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (raw_k, raw_v) = match pair.split_once('=') {
            Some((k, v)) => (k, v),
            None => (pair, ""),
        };
        let key = decode_query_component(raw_k)?;
        let val = decode_query_component(raw_v)?;
        out.push((key, val));
    }
    Ok(out)
}

fn decode_query_component(raw: &str) -> Result<String, WebError> {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' => {
                if i + 2 >= bytes.len() {
                    return Err(WebError::bad_request("BAD_REQUEST", "Invalid percent encoding in query."));
                }
                let hi = hex_nibble(bytes[i + 1])?;
                let lo = hex_nibble(bytes[i + 2])?;
                out.push((hi << 4) | lo);
                i += 3;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8(out)
        .map_err(|_| WebError::bad_request("BAD_REQUEST", "Query parameter is not valid UTF-8."))
}

fn hex_nibble(b: u8) -> Result<u8, WebError> {
    match b {
        b'0'..=b'9' => Ok(b - b'0'),
        b'a'..=b'f' => Ok(b - b'a' + 10),
        b'A'..=b'F' => Ok(b - b'A' + 10),
        _ => Err(WebError::bad_request("BAD_REQUEST", "Invalid hex escape in query.")),
    }
}
