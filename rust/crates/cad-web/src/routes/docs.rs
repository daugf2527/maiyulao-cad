//! Sheet-scoped endpoints under `/api/docs/:id/*` (`web/server/routes/sheet.ts`,
//! plus `/snap.bin` and `/drawing.svg` zero-copy binary/SVG extensions).

use super::{box_of, layout_of, name_of, query_opt, AppState, QueryPairs};
use crate::backend::{WebDrawingSvg, WebError};
use crate::edit_ops::{remember_fingerprint, MAX_NAME};
use crate::frame::picture_box;
use crate::http::codec::{percent_encode_rfc5987, HttpResponse};
use crate::jobs::CancelToken;
use crate::store::StoredDoc;
use cad_kernel::request_ctx::with_request;
use cad_runtime::error_classify::CadError;
use serde_json::{json, Value};

const ONE_POINT_LIMIT: usize = 200;
const WHOLE_AREA_LIMIT: usize = 100_000;
const MAX_HANDLES: usize = 4096;

pub fn dispatch_sheet(
    app: &AppState,
    id: &str,
    endpoint: &str,
    query: &QueryPairs,
    cancel: &CancelToken,
) -> Result<HttpResponse, WebError> {
    let doc = app.store.get_doc(id)?;
    match endpoint {
        "inspect" => {
            let layout = layout_of(query)?;
            let full_info = query_opt(query, "detail") == Some("info");
            let key = if full_info { format!("inspect:info:{layout}") } else { format!("inspect:{layout}") };
            run_json_job(&doc, &key, cancel, |l| {
                app.backend.inspect_with_detail(&doc.file, &l, full_info)
            }, layout)
        }
        "layers" => {
            let layout = layout_of(query)?;
            run_json_job(&doc, &format!("layers:{layout}"), cancel, |l| {
                app.backend.layers(&doc.file, &l)
            }, layout)
        }
        "layer-table" => {
            let layout = layout_of(query)?;
            run_json_job(&doc, "layer-table", cancel, |l| {
                app.backend.layer_table(&doc.file, &l)
            }, layout)
        }
        "properties" => get_properties(app, &doc, query, cancel),
        "measure" => {
            let layout = layout_of(query)?;
            let fast = query_opt(query, "fast") == Some("1");
            let key = if fast { format!("measure:fast:{layout}") } else { format!("measure:{layout}") };
            run_json_job(&doc, &key, cancel, |l| {
                app.backend.measure_with_opts(&doc.file, &l, fast)
            }, layout)
        }
        "rooms" => {
            let layout = layout_of(query)?;
            run_json_job(&doc, &format!("rooms:{layout}"), cancel, |l| {
                app.backend.rooms(&doc.file, &l)
            }, layout)
        }
        "rooms.bin" => get_optional_shared_binary(app, &doc, cancel, format!("rooms.bin:{}", layout_of(query)?), {
            let layout = layout_of(query)?;
            move |a, d| Ok(a.backend.rooms_binary(&d.file, &layout)?.map(Into::into))
        }),
        "audit" => {
            let layout = layout_of(query)?;
            let spec = match query_opt(query, "spec") {
                None | Some("false" | "0") => false,
                Some("true" | "1") => true,
                _ => return Err(WebError::bad_request("BAD_SPEC", "spec must be true or false.")),
            };
            run_json_job(&doc, &format!("audit:{spec}:{layout}"), cancel, |l| {
                app.backend.audit_with_spec(&doc.file, &l, spec)
            }, layout)
        }
        "instances" => get_instances(app, &doc, query, cancel),
        "instances.bin" => {
            let layout = layout_of(query)?;
            let block = name_of(query_opt(query, "block"))?;
            let key = format!("instances.bin:{layout}:{block}");
            get_optional_shared_binary(app, &doc, cancel, key, move |a, d| {
                Ok(a.backend.instances_binary(&d.file, &layout, &block)?.map(Into::into))
            })
        }
        "search" => get_search(app, &doc, query, cancel),
        "at" => get_at(app, &doc, query, cancel),
        "objects" => get_objects(app, &doc, query, cancel),
        "pick.bin" => {
            let layout = layout_of(query)?;
            let key = format!("pick.bin:{layout}");
            get_optional_shared_binary(app, &doc, cancel, key, move |a, d| {
                a.backend.pick_binary(&d.file, &layout)
            })
        }
        "snap" => {
            let layout = layout_of(query)?;
            run_json_job(&doc, &format!("snap:{layout}"), cancel, |l| {
                app.backend.snap_json(&doc.file, &l)
            }, layout)
        }
        "snap.bin" => get_snap_binary(app, &doc, query, cancel),
        "drawing" => get_drawing_json(app, &doc, query, cancel),
        "drawing.svg" => get_drawing_svg(app, &doc, query, cancel),
        "drawing.bin" => get_drawing_binary(app, &doc, query, cancel),
        _ => Err(WebError::not_found("Route not found.")),
    }
}

fn run_json_job<F>(
    doc: &StoredDoc,
    key: &str,
    cancel: &CancelToken,
    make: F,
    layout: String,
) -> Result<HttpResponse, WebError>
where
    F: FnOnce(String) -> Result<Value, CadError>,
{
    let val = doc.jobs.share(key, cancel, || make(layout))?;
    remember_fingerprint(doc, &val);
    HttpResponse::json(200, &val)
}

fn get_properties(
    app: &AppState,
    doc: &StoredDoc,
    query: &QueryPairs,
    cancel: &CancelToken,
) -> Result<HttpResponse, WebError> {
    let layout = layout_of(query)?;
    match query_opt(query, "handles") {
        None => run_json_job(
            doc,
            &format!("properties:{layout}"),
            cancel,
            |l| app.backend.properties_filtered(&doc.file, &l, None),
            layout,
        ),
        Some("") => run_json_job(
            doc,
            "properties:meta",
            cancel,
            |l| app.backend.properties_filtered(&doc.file, &l, Some(&[])),
            layout,
        ),
        Some(raw) => {
            let handles: Vec<String> = raw
                .split(',')
                .take(MAX_HANDLES)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
                .collect();
            let val = with_request(Some(cancel.flag()), || {
                app.backend.properties_filtered(&doc.file, &layout, Some(&handles))
            })?;
            HttpResponse::json(200, &val)
        }
    }
}

fn get_optional_shared_binary<F>(
    app: &AppState,
    doc: &StoredDoc,
    cancel: &CancelToken,
    key: String,
    make: F,
) -> Result<HttpResponse, WebError>
where
    F: FnOnce(&AppState, &StoredDoc) -> Result<Option<crate::SharedBytes>, CadError>,
{
    let opt = doc.jobs.share_inflight(&key, cancel, || make(app, doc))?;
    let Some(bytes) = opt else {
        return Err(WebError::not_found("Route not found."));
    };
    Ok(HttpResponse {
        status: 200,
        headers: vec![("Content-Type".to_string(), "application/octet-stream".to_string())],
        body: bytes.into(),
        close_connection: false,
    })
}

fn get_instances(
    app: &AppState,
    doc: &StoredDoc,
    query: &QueryPairs,
    cancel: &CancelToken,
) -> Result<HttpResponse, WebError> {
    let layout = layout_of(query)?;
    let block = name_of(query_opt(query, "block"))?;
    let key = format!("instances:{layout}:{block}");
    let val = doc
        .jobs
        .share(&key, cancel, || app.backend.instances(&doc.file, &layout, &block))?;
    remember_fingerprint(doc, &val);
    HttpResponse::json(200, &val)
}

fn get_search(
    app: &AppState,
    doc: &StoredDoc,
    query: &QueryPairs,
    cancel: &CancelToken,
) -> Result<HttpResponse, WebError> {
    let layout = layout_of(query)?;
    let raw = query_opt(query, "text").unwrap_or("");
    let cleaned: String = raw
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let trimmed = cleaned.trim();
    let text: String = trimmed.chars().take(MAX_NAME).collect();
    if text.is_empty() {
        return HttpResponse::json(200, &json!({ "total": 0, "hits": [] }));
    }
    let key = format!("search:{layout}:{text}");
    let val = doc
        .jobs
        .share(&key, cancel, || app.backend.search(&doc.file, &layout, &text))?;
    remember_fingerprint(doc, &val);
    HttpResponse::json(200, &val)
}

fn get_at(
    app: &AppState,
    doc: &StoredDoc,
    query: &QueryPairs,
    cancel: &CancelToken,
) -> Result<HttpResponse, WebError> {
    let layout = layout_of(query)?;
    let bbox = box_of(query)?;
    let many = query_opt(query, "many").is_some_and(|s| !s.is_empty());
    let inside_only = query_opt(query, "inside") == Some("1");
    let limit = if many { WHOLE_AREA_LIMIT } else { ONE_POINT_LIMIT };
    let val = with_request(Some(cancel.flag()), || {
        app.backend.pick_at_query(
            &doc.file,
            crate::backend::WebPickQuery { layout: &layout, bbox, limit, inside_only },
        )
    })?;
    HttpResponse::json(200, &val)
}

fn get_objects(
    app: &AppState,
    doc: &StoredDoc,
    query: &QueryPairs,
    cancel: &CancelToken,
) -> Result<HttpResponse, WebError> {
    let layout = layout_of(query)?;
    let handles: Vec<String> = query_opt(query, "handles")
        .unwrap_or("")
        .split(',')
        .take(MAX_HANDLES)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .collect();
    let val = with_request(Some(cancel.flag()), || {
        app.backend.pick_handles(&doc.file, &layout, &handles)
    })?;
    HttpResponse::json(200, &val)
}

fn get_snap_binary(
    app: &AppState,
    doc: &StoredDoc,
    query: &QueryPairs,
    cancel: &CancelToken,
) -> Result<HttpResponse, WebError> {
    let layout = layout_of(query)?;
    let key = format!("snap.bin:{layout}");
    let bytes = doc
        .jobs
        .share_inflight(&key, cancel, || app.backend.snap_binary(&doc.file, &layout))?;
    Ok(HttpResponse {
        status: 200,
        headers: vec![("Content-Type".to_string(), "application/octet-stream".to_string())],
        body: bytes.into(),
        close_connection: false,
    })
}

fn load_drawing_svg(
    app: &AppState,
    doc: &StoredDoc,
    query: &QueryPairs,
    cancel: &CancelToken,
) -> Result<(WebDrawingSvg, [f64; 4]), WebError> {
    let layout = layout_of(query)?;
    let theme = if query_opt(query, "theme") == Some("light") {
        "color"
    } else {
        "dark"
    };
    let key = format!("drawing:{layout}:{theme}");
    let svg = doc
        .jobs
        .share(&key, cancel, || app.backend.render_svg(&doc.file, &layout, theme))?;
    if svg.width == 0 || svg.height == 0 || !svg.bbox.iter().all(|v| v.is_finite()) {
        return Err(WebError::unprocessable(
            "NO_SIZE",
            "The size of this drawing could not be read.",
        ));
    }
    if svg.elements == 0 && svg.layout != "Model" {
        return Err(WebError::unprocessable(
            "EMPTY_DRAWING",
            "There is nothing on this sheet.",
        ));
    }
    let framed = if svg.elements == 0
        && svg.layout == "Model"
        && svg.bbox[2] > svg.bbox[0]
        && svg.bbox[3] > svg.bbox[1]
    {
        svg.bbox
    } else {
        picture_box(svg.bbox, svg.width, svg.height)
    };
    Ok((svg, framed))
}

fn is_false(value: &bool) -> bool {
    !*value
}

#[derive(serde::Serialize)]
struct DrawingJson<'a> {
    #[serde(rename = "canOrder")]
    can_order: bool,
    layout: &'a str,
    width: u32,
    height: u32,
    bbox: [f64; 4],
    elements: usize,
    #[serde(skip_serializing_if = "is_false")]
    unseen: bool,
    svg: &'a str,
}

fn get_drawing_json(
    app: &AppState,
    doc: &StoredDoc,
    query: &QueryPairs,
    cancel: &CancelToken,
) -> Result<HttpResponse, WebError> {
    let (svg, framed) = load_drawing_svg(app, doc, query, cancel)?;
    let svg_text = std::str::from_utf8(svg.svg_bytes.as_ref())
        .map_err(|_| WebError::unprocessable("BAD_PICTURE", "The picture of this drawing is damaged, so it cannot be shown."))?;
    let payload = serde_json::to_value(DrawingJson {
        can_order: svg.can_order,
        layout: &svg.layout,
        width: svg.width,
        height: svg.height,
        bbox: framed,
        elements: svg.elements,
        unseen: svg.unseen,
        svg: svg_text,
    })
    .map_err(|err| WebError::internal(err.to_string()))?;
    HttpResponse::json(200, &payload)
}

fn drawing_response_headers(content_type: &str, svg: &WebDrawingSvg, framed: [f64; 4]) -> Vec<(String, String)> {
    let encoded_layout = percent_encode_rfc5987(&svg.layout);
    let bbox_hdr = format!("{},{},{},{}", framed[0], framed[1], framed[2], framed[3]);
    let mut headers = vec![
        ("Content-Type".to_string(), content_type.to_string()),
        ("X-Cad-Layout".to_string(), encoded_layout),
        ("X-Cad-Width".to_string(), svg.width.to_string()),
        ("X-Cad-Height".to_string(), svg.height.to_string()),
        ("X-Cad-Elements".to_string(), svg.elements.to_string()),
        ("X-Cad-Bbox".to_string(), bbox_hdr),
    ];
    if svg.can_order { headers.push(("X-Cad-Can-Order".to_string(), "1".to_string())); }
    if svg.unseen { headers.push(("X-Cad-Unseen".to_string(), "1".to_string())); }
    headers
}

fn validate_drawing_meta(svg: &WebDrawingSvg) -> Result<[f64; 4], WebError> {
    if svg.width == 0 || svg.height == 0 || !svg.bbox.iter().all(|v| v.is_finite()) {
        return Err(WebError::unprocessable("NO_SIZE", "The size of this drawing could not be read."));
    }
    if svg.elements == 0 && svg.layout != "Model" {
        return Err(WebError::unprocessable("EMPTY_DRAWING", "There is nothing on this sheet."));
    }
    Ok(if svg.elements == 0 && svg.layout == "Model" && svg.bbox[2] > svg.bbox[0] && svg.bbox[3] > svg.bbox[1] {
        svg.bbox
    } else {
        picture_box(svg.bbox, svg.width, svg.height)
    })
}

fn get_drawing_binary(
    app: &AppState,
    doc: &StoredDoc,
    query: &QueryPairs,
    cancel: &CancelToken,
) -> Result<HttpResponse, WebError> {
    let layout = layout_of(query)?;
    let theme = if query_opt(query, "theme") == Some("light") { "color" } else { "dark" };
    let key = format!("drawing-bin:{layout}:{theme}");
    let opt = if layout.eq_ignore_ascii_case("auto") {
        doc.jobs
            .share_inflight(&key, cancel, || app.backend.render_binary(&doc.file, &layout, theme))?
    } else {
        doc.jobs
            .share(&key, cancel, || app.backend.render_binary(&doc.file, &layout, theme))?
    };
    let Some(bin) = opt else { return Err(WebError::not_found("Route not found.")); };
    let framed = validate_drawing_meta(&bin)?;
    Ok(HttpResponse {
        status: 200,
        headers: drawing_response_headers("application/octet-stream", &bin, framed),
        body: bin.svg_bytes.into(),
        close_connection: false,
    })
}

fn get_drawing_svg(
    app: &AppState,
    doc: &StoredDoc,
    query: &QueryPairs,
    cancel: &CancelToken,
) -> Result<HttpResponse, WebError> {
    let (svg, framed) = load_drawing_svg(app, doc, query, cancel)?;
    Ok(HttpResponse {
        status: 200,
        headers: drawing_response_headers("image/svg+xml; charset=utf-8", &svg, framed),
        body: svg.svg_bytes.into(),
        close_connection: false,
    })
}
