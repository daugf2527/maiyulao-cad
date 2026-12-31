#![cfg(feature = "web")]

use _rust_core::web_host::NativeWebBackend;
use acadrust::entities::{EntityType, Insert, LwPolyline, LwVertex, Text};
use acadrust::tables::{BlockRecord, Layer};
use acadrust::types::Vector3;
use acadrust::{CadDocument, DxfWriter};
use cad_web::WebCadBackend;
use std::path::Path;

fn fixture(path: &Path, columns: u16, rows: u16, grids: usize, direct_texts: usize) {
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
    for i in 0..direct_texts {
        let mut note = Text::new();
        note.height = 3.5;
        note.value = format!("NOTE-{i}");
        note.insertion_point = Vector3::new(i as f64 * 20., -50., 0.);
        doc.add_entity(EntityType::Text(note)).expect("direct text");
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
    fixture(&path, 4, 3, 1, 0);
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
    assert_eq!(opening["block_depth_truncated"], 0);
    assert_eq!(opening["block_cycle_refs"], 0);
}

#[test]
fn initial_text_projection_is_bounded() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("many.dxf");
    fixture(&path, 12, 10, 1, 0);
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
    fixture(&path, 200, 200, 4, 0);
    let fast = NativeWebBackend::new_shared().inspect(&path, "Model").expect("opening");
    assert_eq!(fast["inspect"]["visible_entities"], 2_004);
    assert_eq!(fast["inspect"]["expansion_deferred"], true);
    assert_eq!(fast["inspect"]["expansion_deferred_reason"], "entity_budget");
    assert!(fast["inspect"].get("bbox").is_none());
}

#[test]
fn clamped_array_defers_geometry_without_publishing_definition_heights() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("large.dxf");
    fixture(&path, cad_kernel::MAX_MINSERT_DIM + 1, 3, 1, 0);
    let fast = NativeWebBackend::new_shared().inspect(&path, "Model").expect("opening");
    let summary = &fast["inspect"];
    assert_eq!(summary["visible_entities"], 1);
    assert_eq!(summary["expansion_deferred"], true);
    assert_eq!(summary["expansion_deferred_reason"], "minsert_clamped");
    assert_eq!(summary["texts"], serde_json::json!([]));
    assert_eq!(summary["texts_total"], 0);
    assert_eq!(summary["texts_truncated"], false);
    assert!(summary.get("bbox").is_none());
}

#[test]
fn refused_working_set_admission_keeps_a_deferred_summary() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("budget.dxf");
    fixture(&path, 4, 3, 1, 0);
    let backend = NativeWebBackend::new_shared();
    // Same document within the 250k entity gate: the default budget admits the walker.
    let admitted = backend.inspect(&path, "Model").expect("opening");
    assert_eq!(admitted["inspect"]["expansion_deferred"], false);
    // A budget below the walker's working set must degrade, not fail the first view.
    let low = cad_kernel::request_ctx::with_memory_limit_override(1, || backend.inspect(&path, "Model"))
        .expect("low-budget opening still returns a summary");
    let summary = &low["inspect"];
    assert_eq!(summary["expansion_deferred"], true);
    assert_eq!(summary["expansion_deferred_reason"], "resource_limit");
    assert_eq!(summary["visible_entities"], 1);
    assert_eq!(summary["texts"], serde_json::json!([]));
    assert_eq!(summary["texts_total"], 0);
    assert_eq!(summary["texts_truncated"], false);
    assert_eq!(summary["block_depth_truncated"], 0);
    assert_eq!(summary["block_cycle_refs"], 0);
    assert!(summary.get("bbox").is_none());
    assert_eq!(low["doc_id"], admitted["doc_id"]);
}

#[test]
fn deferred_sheet_bounds_more_than_80_direct_texts() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("notes.dxf");
    fixture(&path, cad_kernel::MAX_MINSERT_DIM + 1, 3, 1, 85);
    let fast = NativeWebBackend::new_shared().inspect(&path, "Model").expect("opening");
    let summary = &fast["inspect"];
    assert_eq!(summary["expansion_deferred"], true);
    assert_eq!(summary["visible_entities"], 86);
    assert_eq!(summary["texts_total"], 85);
    assert_eq!(summary["texts_truncated"], true);
    let texts = summary["texts"].as_array().expect("texts");
    assert_eq!(texts.len(), 80);
    assert!(texts.iter().all(|t| t["height"] == 3.5));
}

#[test]
fn deferred_sheet_with_80_direct_texts_is_not_truncated() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("notes80.dxf");
    fixture(&path, cad_kernel::MAX_MINSERT_DIM + 1, 3, 1, 80);
    let fast = NativeWebBackend::new_shared().inspect(&path, "Model").expect("opening");
    let summary = &fast["inspect"];
    assert_eq!(summary["texts_total"], 80);
    assert_eq!(summary["texts_truncated"], false);
    assert_eq!(summary["texts"].as_array().expect("texts").len(), 80);
}

fn add_block(doc: &mut CadDocument, name: &str) -> acadrust::Handle {
    let mut block = BlockRecord::new(name);
    block.handle = doc.allocate_handle();
    block.block_entity_handle = doc.allocate_handle();
    block.block_end_handle = doc.allocate_handle();
    let owner = block.handle;
    doc.block_records.add(block).expect("add block");
    owner
}

fn nested_insert(doc: &mut CadDocument, owner: acadrust::Handle, target: &str) {
    let mut ins = Insert::new(target, Vector3::new(1., 1., 0.));
    ins.common.owner_handle = owner;
    doc.add_entity(EntityType::Insert(ins)).expect("nested insert");
}

/// A self-referencing block and a chain one level past `MAX_BLOCK_DEPTH`, optionally next
/// to a clamped array that defers expansion.
fn limits_fixture(path: &Path, deferred: bool) {
    let mut doc = CadDocument::new();
    let looped = add_block(&mut doc, "LOOP");
    nested_insert(&mut doc, looped, "LOOP");
    let depth = cad_kernel::expander::MAX_BLOCK_DEPTH;
    for level in 0..=depth {
        let owner = add_block(&mut doc, &format!("D{level}"));
        if level < depth {
            nested_insert(&mut doc, owner, &format!("D{}", level + 1));
        } else {
            let mut rect = LwPolyline::new();
            rect.common.owner_handle = owner;
            rect.vertices = vec![LwVertex::from_coords(0., 0.), LwVertex::from_coords(1., 1.)];
            doc.add_entity(EntityType::LwPolyline(rect)).expect("leaf");
        }
    }
    doc.add_entity(EntityType::Insert(Insert::new("LOOP", Vector3::new(0., 0., 0.))))
        .expect("loop insert");
    doc.add_entity(EntityType::Insert(Insert::new("D0", Vector3::new(10., 0., 0.))))
        .expect("chain insert");
    let mut text = Text::new();
    text.height = 2.0;
    text.value = "LIMITS".into();
    doc.add_entity(EntityType::Text(text)).expect("direct text");
    if deferred {
        let leaf = add_block(&mut doc, "CELL");
        let mut line = LwPolyline::new();
        line.common.owner_handle = leaf;
        line.vertices = vec![LwVertex::from_coords(0., 0.), LwVertex::from_coords(1., 0.)];
        doc.add_entity(EntityType::LwPolyline(line)).expect("cell");
        let mut grid = Insert::new("CELL", Vector3::new(0., 100., 0.));
        grid.column_count = (cad_kernel::MAX_MINSERT_DIM + 1) as _;
        grid.row_count = 2;
        grid.column_spacing = 2.;
        grid.row_spacing = 2.;
        doc.add_entity(EntityType::Insert(grid)).expect("clamped grid");
    }
    DxfWriter::new(&doc).write_to_file(path).expect("write fixture");
}

#[test]
fn both_opening_paths_report_depth_and_cycle_guards() {
    let dir = tempfile::tempdir().expect("tempdir");
    for deferred in [false, true] {
        let path = dir.path().join(format!("limits-{deferred}.dxf"));
        limits_fixture(&path, deferred);
        let fast = NativeWebBackend::new_shared().inspect(&path, "Model").expect("opening");
        let summary = &fast["inspect"];
        assert_eq!(summary["expansion_deferred"], deferred, "{summary}");
        assert_eq!(summary["block_depth_truncated"], 1, "{summary}");
        assert_eq!(summary["block_cycle_refs"], 1, "{summary}");
        assert_eq!(summary["texts_total"], 1, "{summary}");
        assert_eq!(summary["texts_truncated"], false, "{summary}");
    }
}
