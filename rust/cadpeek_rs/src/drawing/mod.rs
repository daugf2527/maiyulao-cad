//! Model-space drawing commands shared by CLI, MCP and PyO3.
mod associative;
mod attributes;
mod batch;
mod closed_world;
mod curves;
mod dependencies;
mod derive;
mod dimensions;
mod document;
mod entities;
mod evidence;
mod expected;
mod layouts;
mod parameters;
mod path;
mod properties;
mod schema;
mod snap;
mod suggestions;
mod transaction;
mod transforms;
mod validation;
use document::build;
use schema::Drawing;
use serde::Deserialize;
use serde_json::{json, Value};
use std::{io::Read, path::Path};
pub use suggestions::suggest_links;
pub use dependencies::dependencies;
pub(crate) use parameters::APP as PARAM_APP;
pub use transaction::edit;

pub fn create_from_file(input: &str, out: &str) -> Result<Value, String> {
    create(&read_spec(input)?, out)
}

pub fn edit_from_file(file: &str, input: &str, out: &str) -> Result<Value, String> {
    edit(file, &read_spec(input)?, out)
}

fn read_spec(input: &str) -> Result<Value, String> {
    let reader: Box<dyn Read> = if input == "-" {
        Box::new(std::io::stdin())
    } else {
        Box::new(std::fs::File::open(input).map_err(|e| format!("Read {input}: {e}"))?)
    };
    let mut data = Vec::new();
    reader
        .take(16 * 1024 * 1024 + 1)
        .read_to_end(&mut data)
        .map_err(|e| e.to_string())?;
    if data.len() > 16 * 1024 * 1024 {
        return Err("InvalidArgs: drawing JSON exceeds 16 MiB".into());
    }
    let spec =
        serde_json::from_slice(&data).map_err(|e| format!("InvalidArgs: drawing JSON: {e}"))?;
    Ok(spec)
}

fn new_target(out: &str) -> Result<(&Path, String), String> {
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

pub fn create(spec: &Value, out: &str) -> Result<Value, String> {
    let (target, format) = new_target(out)?;
    let drawing = Drawing::deserialize(spec).map_err(|e| format!("InvalidArgs: drawing: {e}"))?;
    let mut result = json!({
        "ok":true, "mode":"create", "out_path":out, "format":format, "units":drawing.units,
        "entities_created":drawing.entities.len(), "blocks_created":drawing.blocks.len(),
        "dimension_styles_created":drawing.dimension_styles.len(),"layouts_created":drawing.layouts.len(),
        "viewports_created":drawing.layouts.iter().map(|l|l.viewports.len()).sum::<usize>(),
        "layers_created":drawing.layers.len(), "readback_verified":true
    });
    let (doc, batch) = build(drawing).map_err(|e| format!("InvalidArgs: {e}"))?;
    let dwg = format == "dwg";
    let version = crate::writeback::publish_document_checked(
        target,
        dwg,
        crate::writeback::PublishMode::CreateNew,
        None,
        &doc,
        |read| validation::verify(&doc, read),
    )?;
    result["snapshot_version"] = json!(version);
    let entities = batch.entities(&doc);
    result["entities_created"] = json!(entities.as_array().map_or(0, Vec::len));
    result["entities"] = entities;
    result["changes"] = Value::Array(batch.changes);
    result["executed"] = json!(true);
    Ok(result)
}
