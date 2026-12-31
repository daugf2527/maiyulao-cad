use super::{check_vm, plan, Shape};
use acadrust::{CadDocument, Circle, DwgReadOptions, DwgReader, DwgWriter, EntityType, Line};
use anyhow::{bail, ensure, Result};
use std::io::Cursor;
use wasm_bindgen::prelude::*;

fn js_error(err: anyhow::Error) -> JsError {
    JsError::new(&err.to_string())
}

#[wasm_bindgen]
pub fn check_runtime() -> Result<(), JsError> {
    check_vm().map_err(js_error)
}

fn read(bytes: &[u8]) -> Result<CadDocument> {
    // Both inputs are fixed, small fixtures. Do not use the desktop reader limits.
    ensure!(bytes.len() <= 1024 * 1024, "input too large for probe");
    let opts = DwgReadOptions::default()
        .with_max_decompressed_bytes(32 * 1024 * 1024)
        .with_max_section_bytes(16 * 1024 * 1024);
    let read = DwgReader::from_stream_with_options(Cursor::new(bytes), opts).read_with_stats()?;
    let stats = read.stats;
    ensure!(
        stats.stream_completed
            && stats.record_stream_read
            && stats.skipped_source_records == 0
            && stats.recovered_errors == 0,
        "incomplete DWG read"
    );
    Ok(read.document)
}

fn verify(doc: &CadDocument, expected: &[Shape]) -> Result<Vec<Shape>> {
    ensure!(doc.header.insertion_units == 4, "expected millimetres");
    let mut remaining = expected.iter().collect::<Vec<_>>();
    let mut verified = Vec::new();
    for entity in doc.model_space_entities() {
        let actual = match entity {
            EntityType::Line(l) if l.start.z == 0. && l.end.z == 0. => Shape::Line {
                from: [l.start.x, l.start.y],
                to: [l.end.x, l.end.y],
            },
            EntityType::Circle(c)
                if c.center.z == 0. && c.normal == acadrust::types::Vector3::UNIT_Z =>
            {
                Shape::Circle {
                    center: [c.center.x, c.center.y],
                    radius: c.radius,
                }
            }
            _ => bail!("unexpected or non-planar entity in plan"),
        };
        // All coordinates in the fixture are exactly representable integers.
        let Some(index) = remaining.iter().position(|shape| **shape == actual) else {
            bail!("unexpected geometry: {actual:?}");
        };
        remaining.swap_remove(index);
        verified.push(actual);
    }
    ensure!(remaining.is_empty(), "missing plan geometry");
    Ok(verified)
}

#[wasm_bindgen(getter_with_clone)]
pub struct VerifiedPlan {
    pub bytes: Vec<u8>,
    pub preview: String,
}

fn build_plan() -> Result<VerifiedPlan> {
    let shapes = plan()?;
    let mut doc = CadDocument::new();
    doc.header.insertion_units = 4;
    for shape in &shapes {
        let entity = match *shape {
            Shape::Line { from, to } => {
                EntityType::Line(Line::from_coords(from[0], from[1], 0., to[0], to[1], 0.))
            }
            Shape::Circle { center, radius } => {
                EntityType::Circle(Circle::from_coords(center[0], center[1], 0., radius))
            }
        };
        doc.add_entity(entity)?;
    }
    let bytes = DwgWriter::write_to_vec(&doc)?;
    let verified = verify(&read(&bytes)?, &shapes)?;
    Ok(VerifiedPlan {
        bytes,
        preview: serde_json::to_string(&verified)?,
    })
}

/// The bytes are available to the host only after a successful in-memory round trip.
#[wasm_bindgen]
pub fn draw_plan() -> Result<VerifiedPlan, JsError> {
    build_plan().map_err(js_error)
}

#[wasm_bindgen]
pub fn read_fixture(bytes: &[u8]) -> Result<usize, JsError> {
    let doc = read(bytes).map_err(js_error)?;
    let count = doc.model_space_entities().count();
    Ok(count)
}
