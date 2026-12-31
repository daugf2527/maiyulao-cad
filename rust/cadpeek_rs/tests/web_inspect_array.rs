#![cfg(feature = "web")]

use _rust_core::web_host::NativeWebBackend;
use acadrust::entities::{EntityType, Insert, LwPolyline, LwVertex, Text};
use acadrust::tables::{BlockRecord, Layer};
use acadrust::types::Vector3;
use acadrust::{CadDocument, DxfWriter};
use cad_web::WebCadBackend;
use std::path::Path;

fn fixture(path: &Path, columns: u16, rows: u16, grids: usize) {
    let mut doc = CadDocument::new();
    for name in ["VISIBLE_HOST", "FROZEN_HOST"] {
        let mut layer = Layer::new(name);
        layer.flags.frozen = name == "FROZEN_HOST";
        doc.layers.add(layer).expect("add layer");
    }
    let mut block = BlockRecord::new("PUMP");
    block.handle = doc.allocate_handle();
    block.block_entity_handle = doc.allocate_handle();
    block.block_end_handle = doc.allocate_handle();
    let owner = block.handle;
    doc.block_records.add(block).expect("add block");
    let mut rect = LwPolyline::new();
    rect.common.owner_handle = owner;
    rect.is_closed = true;
    rect.vertices = vec![
        LwVertex::from_coords(0., 0.),
        LwVertex::from_coords(100., 0.),
        LwVertex::from_coords(100., 50.),
        LwVertex::from_coords(0., 50.),
    ];
    doc.add_entity(EntityType::LwPolyline(rect)).expect("add rectangle");
    let mut text = Text::new();
    text.common.owner_handle = owner;
    text.height = 2.5;
    text.value = "PUMP-A1".into();
    text.insertion_point = Vector3::new(10., 10., 0.);
    doc.add_entity(EntityType::Text(text)).expect("add text");
    let mut grid = Insert::new("PUMP", Vector3::new(0., 0., 0.));
    grid.common.layer = "VISIBLE_HOST".into();
    grid.set_x_scale(10.);
    grid.set_y_scale(10.);
    grid.column_count = columns as _;
    grid.row_count = rows as _;
    grid.row_spacing = 800.;
    grid.column_spacing = 1500.;
    for i in 0..grids {
        grid.insert_point.x = i as f64 * 400_000.;
        doc.add_entity(EntityType::Insert(grid.clone())).expect("add array");
    }
    // A model with detailed direct geometry plus repeated arrays, within the loader's
    // normal file-size amplification budget. No environment overrides.
    if grids > 1 {
        for i in 0..2_000 {
            let x = i as f64 * 5.;
            let mut outline = LwPolyline::new();
            outline.vertices = vec![
                LwVertex::from_coords(x, -2.),
                LwVertex::from_coords(x, -1.),
                LwVertex::from_coords(x + 1., -1.),
            ];
            doc.add_entity(EntityType::LwPolyline(outline)).expect("direct geometry");
        }
    }
    let mut hidden = Insert::new("PUMP", Vector3::new(99_000., 0., 0.));
    hidden.common.layer = "FROZEN_HOST".into();
    doc.add_entity(EntityType::Insert(hidden)).expect("add frozen");
    DxfWriter::new(&doc).write_to_file(path).expect("write fixture");
}

#[test]
fn opening_matches_detail_for_array_placement_and_frozen_insert() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("array.dxf");
    fixture(&path, 4, 3, 1);
    let backend = NativeWebBackend::new_shared();
    let fast = backend.inspect(&path, "auto").expect("opening");
    let detail = backend.inspect_with_detail(&path, "auto", true).expect("detail");
    let info = &detail["inspect"];
    let opening = &fast["inspect"];
    assert_eq!(info["visible_entities"], 1);
    assert_eq!(opening["visible_entities"], info["visible_entities"]);
    let labels = opening["texts"].as_array().expect("texts");
    assert_eq!(labels.len(), 12);
    for label in labels {
        assert_eq!(label["text"], "PUMP-A1");
        assert_eq!(label["layer"], "VISIBLE_HOST");
        assert_eq!(label["height"], 25.0);
    }
    assert_eq!(opening["texts"], info["texts"]);
    assert_eq!(opening["bbox"], info["bbox"]);
    assert_eq!(opening["bbox"]["xmax"], 5500.);
    assert_eq!(opening["bbox"]["ymax"], 2100.);
    assert_eq!(fast["doc_id"], detail["doc_id"]);
    assert_eq!(fast["snapshot_version"], fast["doc_id"]);
    assert_eq!(opening["expansion_deferred"], false);
}

#[test]
fn initial_text_projection_is_bounded() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("many.dxf");
    fixture(&path, 12, 10, 1);
    let fast = NativeWebBackend::new_shared().inspect(&path, "Model").expect("opening");
    let summary = &fast["inspect"];
    assert_eq!(summary["texts_total"], 120);
    assert_eq!(summary["texts_truncated"], true);
    assert_eq!(summary["texts"].as_array().expect("texts").len(), 80);
}

#[test]
fn deferred_sheet_counts_direct_objects_without_materializing_320k_block_leaves() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("large.dxf");
    fixture(&path, 200, 200, 4);
    let fast = NativeWebBackend::new_shared().inspect(&path, "Model").expect("opening");
    assert_eq!(fast["inspect"]["visible_entities"], 2_004);
    assert_eq!(fast["inspect"]["expansion_deferred"], true);
    assert!(fast["inspect"].get("bbox").is_none());
}

#[test]
fn clamped_array_defers_geometry_without_publishing_definition_heights() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("large.dxf");
    fixture(&path, cad_kernel::MAX_MINSERT_DIM + 1, 3, 1);
    let fast = NativeWebBackend::new_shared().inspect(&path, "Model").expect("opening");
    let summary = &fast["inspect"];
    assert_eq!(summary["visible_entities"], 1);
    assert_eq!(summary["expansion_deferred"], true);
    assert_eq!(summary["texts"], serde_json::json!([]));
    assert!(summary.get("bbox").is_none());
}
