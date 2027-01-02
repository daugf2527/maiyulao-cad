#![cfg(feature = "cli")]
//! `inspect` expands a 3D solid once, however many passes and inserts need it.

use acadrust::entities::{acis::primitives::build_box, Insert, Solid3D};
use acadrust::tables::BlockRecord;
use acadrust::types::Vector3;
use acadrust::{CadDocument, DxfWriter, EntityType};
use serde_json::Value;
use std::path::Path;

pub mod support;
use support::{hermetic_cmd, hermetic_tempdir, path_str};

/// A block holding one solid, inserted twice.
fn write_drawing(path: &Path) {
    let mut doc = CadDocument::new();
    let mut block = BlockRecord::new("PART");
    block.handle = doc.allocate_handle();
    let owner = block.handle;
    doc.block_records.add(block).unwrap();
    let sat = build_box([0.0, 0.0, 0.0], 30.0, 40.0, 50.0);
    let mut solid = EntityType::Solid3D(Box::new(Solid3D::from_sat(&sat.to_sat_string())));
    solid.as_entity_mut().common_mut().owner_handle = owner;
    doc.add_entity(solid).unwrap();
    for x in [0.0, 100.0] {
        doc.add_entity(EntityType::Insert(Box::new(Insert::new("PART", Vector3::new(x, 0.0, 0.0)))))
            .unwrap();
    }
    DxfWriter::new(&doc).write_to_file(path).unwrap();
}

/// Output of `inspect` and how often it expanded the solid.
fn inspect(drawing: &Path, trace: &Path, cache_mb: &str) -> (Value, usize) {
    let run = hermetic_cmd()
        .args(["inspect", path_str(drawing), "--json"])
        .env("MAIYULAO_SURFACE_CACHE_MB", cache_mb)
        .env("MAIYULAO_TRACE_JSONL", trace)
        .output()
        .expect("run CLI");
    assert!(run.status.success(), "{}", String::from_utf8_lossy(&run.stderr));
    let nodes = std::fs::read_to_string(trace).expect("trace");
    let expanded = nodes
        .lines()
        .filter(|l| serde_json::from_str::<Value>(l).expect("trace line")["node"] == "acis.expand")
        .count();
    (serde_json::from_slice(&run.stdout).expect("CLI JSON"), expanded)
}

#[test]
fn inspect_expands_a_solid_once() {
    let dir = hermetic_tempdir();
    let drawing = dir.path().join("part.dxf");
    write_drawing(&drawing);
    let (shared, once) = inspect(&drawing, &dir.path().join("shared.jsonl"), "16");
    let (separate, repeated) = inspect(&drawing, &dir.path().join("separate.jsonl"), "0");
    assert_eq!(once, 1);
    assert!(repeated > 1, "expanded {repeated} times without the cache");
    assert_eq!(shared, separate);
}
