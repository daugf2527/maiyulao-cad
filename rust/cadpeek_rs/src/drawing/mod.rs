//! Model-space drawing commands shared by CLI, MCP and PyO3.
mod associative;
mod attributes;
pub(crate) use attributes::{created_mirror_text, created_text, derived_attribute, CreatedText};
mod batch;
mod blocked;
mod block_ops;
mod closed_world;
mod curves;
mod dependencies;
mod derive;
mod dimensions;
mod center_mark;
mod dim_jog;
mod dim_links;
mod dim_modes;
pub(crate) mod geometry;
mod hatch_loop;
mod document;
mod draw_order;
mod dyn_block_eval;
#[cfg(test)]
#[path = "dynamic_gates/tests.rs"]
mod dynamic_gate_tests;
pub(crate) mod edit_lossy;
mod entities;
#[cfg(feature = "agent-compiler")]
pub(crate) use entities::escape_mtext_literal;
pub(crate) use entities::{valid_name, MTEXT_ATTACH};
mod erase;
mod evidence;
mod expected;
mod explode;
mod field_aliases;
mod layout_space;
mod layouts;
mod leaders;
pub(crate) mod lineage;
mod parameters;
mod path;
mod properties;
mod relink;
mod schema;
pub(crate) mod session;
pub(crate) mod settings;
mod snap;
mod stretch;
mod suggestions;
mod transaction;
mod transforms;
pub(crate) mod validation;
mod xref_guard;
pub mod xref_overlay;
use document::build;
use schema::Drawing;
use serde::Deserialize;
use serde_json::{json, Value};
use std::{io::Read, path::Path};
pub use suggestions::suggest_links;
pub use lineage::area::{export_net_drawing, replay_areas, pdf::export_evidence_pdf};
pub use dependencies::dependencies;
pub(crate) use curves::{accepts_hatch_boundary, check_hatch_boundary};
pub(crate) use entities::accepts_table_grid;
pub(crate) use properties::{accepts_hatch_style, check_lineweight, check_text};
pub(crate) use parameters::APP as PARAM_APP;
pub use transaction::{create_blank_web_drawing, edit, edit_and_warm_cache_typed};

/// Whether block record `block` is a dynamic block definition or an evaluated
/// representation of one. Every edit gate that refuses dynamic blocks asks this, so a
/// DWG definition whose evaluation graph is reachable only through its owner (which
/// `CadDocument::is_dynamic_block` misses, while inspect lists its parameters) is
/// refused too.
pub(crate) fn is_dynamic_block_record(doc: &acadrust::CadDocument, block: acadrust::Handle) -> bool {
    is_dynamic_block_record_in(doc, block, None)
}

/// [`is_dynamic_block_record`] for a gate asking about many records of `doc`, which
/// passes one [`cad_kernel::DynamicBlockIndex`] of `doc` for all of them: unindexed,
/// each record without an extension dictionary of its own walks every object.
pub(crate) fn is_dynamic_block_record_in(
    doc: &acadrust::CadDocument,
    block: acadrust::Handle,
    index: Option<&cad_kernel::DynamicBlockIndex>,
) -> bool {
    cad_kernel::block_record_dynamic_definition(doc, block, index).is_some()
}

/// Shared cap on model + operation + block-definition entities when creating or exporting a drawing.
/// Nested block expansion remains independently bounded by `Batch::budget` (500,000) and `MAX_BLOCK_DEPTH`.
pub(crate) const MAX_DRAWING_ENTITIES: usize = 120_000;

/// Maximum number of cells accepted by a single drawing table.
pub(crate) const MAX_TABLE_CELLS: usize = 4096;

/// Append the script line that issued a drawing request to its error, when known.
/// Shared by entity (`session`) and operation (`batch`) failures.
fn with_script_line(message: impl std::fmt::Display, line: Option<u64>) -> String {
    match line {
        Some(line) => format!("{message} (script line {line})"),
        None => message.to_string(),
    }
}

pub fn create_from_file(input: &str, out: &str) -> Result<Value, String> {
    create_from_file_with_version_typed(input, out, None).map_err(String::from)
}

pub fn create_from_file_with_version_typed(
    input: &str,
    out: &str,
    dwg_version: Option<&str>,
) -> Result<Value, crate::CadError> {
    let spec = read_spec(input).map_err(crate::CadError::from)?;
    create_with_version_typed(&spec, out, dwg_version)
}

pub fn edit_from_file(file: &str, input: &str, out: &str) -> Result<Value, String> {
    edit(file, &read_spec(input)?, out)
}

pub fn edit_from_file_with_opts(
    file: &str,
    input: &str,
    out: &str,
    strict: bool,
) -> Result<Value, crate::CadError> {
    let spec = read_spec(input).map_err(crate::CadError::from)?;
    edit_lossy::edit_extended_cli_compat(file, &spec, out, strict)
}

const MAX_SPEC_JSON_BYTES: u64 = 64 * 1024 * 1024;

fn read_spec(input: &str) -> Result<Value, String> {
    let reader: Box<dyn Read> = if input == "-" {
        Box::new(std::io::stdin())
    } else {
        Box::new(std::fs::File::open(input).map_err(|e| format!("Read {input}: {e}"))?)
    };
    let mut data = Vec::new();

    reader
        .take(MAX_SPEC_JSON_BYTES + 1)
        .read_to_end(&mut data)
        .map_err(|e| e.to_string())?;
    if data.len() as u64 > MAX_SPEC_JSON_BYTES {
        return Err("InvalidArgs: drawing JSON exceeds 64 MiB".into());
    }
    let spec =
        serde_json::from_slice(&data).map_err(|e| format!("InvalidArgs: drawing JSON: {e}"))?;
    Ok(spec)
}

pub(super) fn new_target(out: &str) -> Result<(&Path, String), String> {
    let target = Path::new(out);
    let format = target
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if !matches!(format.as_str(), "dwg" | "dxf") {
        return Err("InvalidArgs: specify a .dwg or .dxf output".into());
    }
    if target.symlink_metadata().is_ok() {
        return Err(format!("InvalidArgs: output already exists: {out}"));
    }
    Ok((target, format))
}

/// Name the failing element of a drawing spec (`layers[0]: missing field ...`) when the whole-document
/// error from serde carries no path (#259). Entities are checked later by `document::build` with their own
/// `entities[i]` prefix, so only the typed top-level arrays are probed here.
fn locate_spec_error(spec: &Value) -> Option<String> {
    fn first_bad<T: serde::de::DeserializeOwned>(spec: &Value, key: &str) -> Option<String> {
        let items = spec.get(key)?.as_array()?;
        items
            .iter()
            .enumerate()
            .find_map(|(i, item)| T::deserialize(item).err().map(|e| format!("{key}[{i}]: {e}")))
    }
    first_bad::<schema::LayerSpec>(spec, "layers")
        .or_else(|| first_bad::<schema::Block>(spec, "blocks"))
        .or_else(|| first_bad::<schema::LineTypeSpec>(spec, "linetypes"))
        .or_else(|| first_bad::<schema::Style>(spec, "dimension_styles"))
        .or_else(|| first_bad::<schema::TextStyleSpec>(spec, "text_styles"))
        .or_else(|| first_bad::<schema::Sheet>(spec, "layouts"))
}

struct PublishedDrawing {
    version: String,
    diagnostics: Vec<String>,
    bbox: cad_scene_ir::BBoxDict,
    publish_us: u64,
}

fn publish_created(
    target: &Path,
    format: &str,
    doc: &acadrust::CadDocument,
    batch: &batch::Batch,
) -> Result<PublishedDrawing, crate::CadError> {
    let dwg = format == "dwg";
    let diagnostics = if dwg {
        acadrust::DwgWriter::write_diagnostics(doc)
            .into_iter()
            .map(|d| format!("{d:?}"))
            .collect()
    } else {
        Vec::new()
    };
    let start = std::time::Instant::now();
    let version = crate::writeback::publish_document_checked_typed(
        target,
        dwg,
        crate::writeback::PublishMode::CreateNew,
        None,
        doc,
        |read| {
            validation::verify(doc, read)?;
            batch.new_hatches.verify(doc, read)?;
            draw_order::verify(doc, read, batch).map_err(crate::CadError::from)
        },
    )?;
    lineage::trace_edit(doc, batch, true, false);
    let min = doc.header.model_space_extents_min;
    let max = doc.header.model_space_extents_max;
    Ok(PublishedDrawing {
        version,
        diagnostics,
        publish_us: start.elapsed().as_micros() as u64,
        // Report the exact header coordinates, without inspect's display rounding.
        bbox: cad_scene_ir::BBoxDict {
            xmin: min.x,
            ymin: min.y,
            xmax: max.x,
            ymax: max.y,
            width: max.x - min.x,
            height: max.y - min.y,
        },
    })
}

pub fn create(spec: &Value, out: &str) -> Result<Value, String> {
    create_with_version_typed(spec, out, None).map_err(String::from)
}

pub fn create_with_version_typed(
    spec: &Value,
    out: &str,
    dwg_version: Option<&str>,
) -> Result<Value, crate::CadError> {
    create_verified(spec, out, dwg_version, |_, _| Ok(()))
}

fn create_verified(
    spec: &Value,
    out: &str,
    dwg_version: Option<&str>,
    attach: impl FnOnce(&mut acadrust::CadDocument, &batch::Batch) -> Result<(), crate::CadError>,
) -> Result<Value, crate::CadError> {
    let (target, format) = new_target(out).map_err(crate::CadError::from)?;
    let mut drawing = Drawing::deserialize(spec).map_err(|e| {
        let detail = locate_spec_error(spec).unwrap_or_else(|| format!("drawing: {e}"));
        crate::CadError::invalid_args(format!(
            "{detail} (see `maiyulao-cad eval --dts` or `maiyulao-cad annotate --help`)"
        ))
    })?;
    if let Some(ver) = dwg_version {
        document::parse_target_dwg_version(Some(ver))?;
        drawing.version = Some(ver.to_owned());
    }
    let mut result = json!({
        "ok":true, "mode":"create", "out_path":out, "format":format, "units":drawing.units,
        "entities_created":drawing.entities.len(), "blocks_created":drawing.blocks.len(),
        "dimension_styles_created":drawing.dimension_styles.len(),"layouts_created":drawing.layouts.len(),
        "viewports_created":drawing.layouts.iter().map(|l|l.viewports.len()).sum::<usize>(),
        "layers_created":drawing.layers.len()
    });
    let (mut doc, mut batch) = build(drawing).map_err(crate::CadError::invalid_args)?;
    lineage::created(&mut doc, &mut batch)?;
    attach(&mut doc, &batch)?;
    let published = publish_created(target, &format, &doc, &batch)?;
    result["version"] = json!(document::format_dwg_version(doc.version));
    result["readback_verified"] = json!(true);
    result["snapshot_version"] = json!(published.version);
    result["bbox"] = json!(published.bbox);
    result["write_diagnostics"] = json!(published.diagnostics);
    let entities = batch.entities(&doc);
    result["entities_created"] = json!(entities.as_array().map_or(0, Vec::len));
    result["entities"] = entities;
    result["changes"] = Value::Array(batch.changes);
    result["executed"] = json!(true);
    Ok(result)
}
