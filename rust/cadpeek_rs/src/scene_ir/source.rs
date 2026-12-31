//! Resolve a persistent identity against the very same host snapshot the
//! scene is built from. The IR crate need not know about the edit journal.
use crate::{drawing::lineage::Index, CadError};
pub use cad_scene_ir::scene_ir::source::*;
use serde_json::{json, Map, Value};
mod placement;
pub use placement::{origin_report, OriginReport};

pub fn run(
    file: &str,
    layout: &str,
    rotate: bool,
    selector: &str,
    action: Action<'_>,
) -> Result<Value, CadError> {
    let stage = match &action {
        Action::Query { .. } => "query.source",
        Action::Measure => "measure.source",
        Action::Render { .. } => "render.source",
    };
    let instance = selector.strip_prefix("instance:");
    let result = match instance {
        Some(id) => placement::select(file, layout, rotate, id, action),
        None => native(file, layout, rotate, selector, action),
    };
    if crate::cad_trace::is_enabled() {
        let id = instance.unwrap_or(selector);
        let safe = !id.is_empty()
            && id.len() <= 128
            && id
                .bytes()
                .all(|b| b.is_ascii_hexdigit() || matches!(b, b'.' | b'v'));
        if safe {
            let entity = result.as_ref().map_or(&Value::Null, |v| &v["entity"]);
            // `source` holds the selector text without its prefix. Keep the kind
            // so `doctor --replay --source instance:ID` can tell a failed
            // instance request from a lineage, handle or source_ref request.
            let kind = if instance.is_some() { "instance" } else { "native" };
            crate::cad_trace::emit_entity(
                stage,
                id,
                json!({
                    "ok":result.is_ok(),"selector":kind,
                    "error_code":result.as_ref().err().map(|e|e.classify().code),
                    "handle":entity["handle_hex"], "kind":entity["etype"],
                    "source_document_id":entity["source_document_id"],
                    "length_xy":result.as_ref().ok().and_then(|v|v.get("length_xy")),
                    "lineage_id":entity["lineage_id"], "source_ref":entity["source_ref"],
                    "instance":entity["instance"].as_str().or_else(||entity["pdf_origin"]["instance"].as_str()),
                    "insert_handle_path":entity["insert_handle_path"],
                }),
            );
        }
    }
    result
}

fn native(
    file: &str,
    layout: &str,
    rotate: bool,
    selector: &str,
    action: Action<'_>,
) -> Result<Value, CadError> {
    if selector.len() != 32 || selector.contains('.') {
        return cad_scene_ir::scene_ir::source::run(file, layout, rotate, selector, action)
            .map_err(Into::into);
    }
    let (cached, _, version) =
        crate::doc_loader::load_versioned_doc_for_layout(file, layout, None)?;
    let handle = Index::for_read(&cached.doc, version)?.live_handle(&cached.doc, selector)?;
    let scene = super::load_scene_snapshot(file, layout, rotate, Some((&cached, version)))?;
    let mut value = run_in_scene(file, &scene, handle.value(), Target::UniqueHost, action)?;
    value["entity"]["lineage_id"] = Value::String(selector.to_ascii_lowercase());
    Ok(value)
}

/// MCP and script requests share source selection and reject filters that
/// would otherwise be silently ignored on an isolated entity.
pub(crate) fn from_options(
    file: &str,
    args: &Map<String, Value>,
    action: Action<'_>,
) -> Result<Value, CadError> {
    for name in [
        "bbox",
        "norm",
        "layer",
        "layers",
        "types",
        "type",
        "entity_type",
        "entity_types",
        "instances",
        "include_blocks",
        "include_properties",
        "loops",
        "rooms",
        "line_faces",
        "mixed_faces",
        "block",
        "block_name",
        "text",
        "pattern",
        "like_bbox",
        "sample_bbox",
        "include_points",
        "with_axes",
        "tiles",
        "preview",
        "split_frames",
        "export_cad_dir",
        "ctb",
        "grid",
        "labels_json",
        "scale",
        "unit",
        "csv_dir",
        "include_occluded",
        "include_hidden",
        "include_hidden_layers",
        "include_nonplot_layers",
        "count_only",
        "group_by",
        "gap_tol",
        "min_area",
    ] {
        if args.get(name).is_some_and(|v| !v.is_null() && v != false) {
            return Err(CadError::invalid_args(format!(
                "source conflicts with {name}"
            )));
        }
    }
    let source = args
        .get("source")
        .and_then(Value::as_str)
        .ok_or_else(|| CadError::invalid_args("source must be a string"))?;
    let layout = args.get("layout").and_then(Value::as_str).unwrap_or("auto");
    let rotate = args.get("no_rotate").and_then(Value::as_bool) != Some(true);
    run(file, layout, rotate, source, action)
}
