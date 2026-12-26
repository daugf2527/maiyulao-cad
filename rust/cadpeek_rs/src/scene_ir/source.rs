//! Resolve a persistent identity against the very same host snapshot the
//! scene is built from. The IR crate need not know about the edit journal.
use crate::{drawing::lineage::Index, CadError};
pub use cad_scene_ir::scene_ir::source::*;
use serde_json::{Map, Value};

pub fn run(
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
