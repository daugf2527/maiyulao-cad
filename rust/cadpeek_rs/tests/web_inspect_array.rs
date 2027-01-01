#![cfg(feature = "web")]

use _rust_core::web_host::NativeWebBackend;
use acadrust::entities::{EntityType, Insert, LwPolyline, LwVertex, Text};
use acadrust::tables::{BlockRecord, Layer};
use acadrust::types::Vector3;
use acadrust::{CadDocument, DxfWriter, Handle};
use cad_web::WebCadBackend;
use std::path::Path;

fn fixture(path: &Path, columns: u16, rows: u16, grids: usize) {
    write(&fixture_doc(columns, rows, grids), path);
}

fn write(doc: &CadDocument, path: &Path) {
    DxfWriter::new(doc).write_to_file(path).expect("write fixture");
}

fn add_block(doc: &mut CadDocument, name: &str) -> Handle {
    let mut block = BlockRecord::new(name);
    block.handle = doc.allocate_handle();
    block.block_entity_handle = doc.allocate_handle();
    block.block_end_handle = doc.allocate_handle();
    let owner = block.handle;
    doc.block_records.add(block).expect("add block");
    owner
}

fn add_insert(doc: &mut CadDocument, owner: Option<Handle>, block: &str) {
    let mut insert = Insert::new(block, Vector3::new(0., 0., 0.));
    if let Some(owner) = owner {
        insert.common.owner_handle = owner;
    }
    doc.add_entity(EntityType::Insert(Box::new(insert))).expect("add insert");
}

fn add_direct_texts(doc: &mut CadDocument, count: usize) {
    for i in 0..count {
        let mut text = Text::new();
        text.height = 3.5;
        text.value = format!("NOTE-{i}");
        text.insertion_point = Vector3::new(i as f64 * 10., -100., 0.);
        doc.add_entity(EntityType::Text(Box::new(text))).expect("add direct text");
    }
}

/// A mutual block cycle and a nesting chain deeper than the expander's depth guard, both
/// placed once in model space.
fn add_block_limit_offenders(doc: &mut CadDocument) {
    let a = add_block(doc, "CYC_A");
    let b = add_block(doc, "CYC_B");
    add_insert(doc, Some(a), "CYC_B");
    add_insert(doc, Some(b), "CYC_A");
    add_insert(doc, None, "CYC_A");
    let depth = cad_kernel::expander::MAX_BLOCK_DEPTH + 4;
    let owners: Vec<Handle> = (0..=depth).map(|i| add_block(doc, &format!("DEEP_{i}"))).collect();
    for i in 0..depth {
        add_insert(doc, Some(owners[i]), &format!("DEEP_{}", i + 1));
    }
    let mut leaf = LwPolyline::new();
    leaf.common.owner_handle = owners[depth];
    leaf.vertices = vec![LwVertex::from_coords(0., 0.), LwVertex::from_coords(1., 1.)];
    doc.add_entity(EntityType::LwPolyline(leaf)).expect("add deep leaf");
    add_insert(doc, None, "DEEP_0");
}

fn fixture_doc(columns: u16, rows: u16, grids: usize) -> CadDocument {
    let mut doc = CadDocument::new();
    for name in ["VISIBLE_HOST", "FROZEN_HOST"] {
        let mut layer = Layer::new(name);
        layer.flags.frozen = name == "FROZEN_HOST";
        doc.layers.add(layer).expect("add layer");
    }
    let owner = add_block(&mut doc, "PUMP");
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
    doc.add_entity(EntityType::Text(Box::new(text))).expect("add text");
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
        doc.add_entity(EntityType::Insert(Box::new(grid.clone()))).expect("add array");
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
    doc.add_entity(EntityType::Insert(Box::new(hidden))).expect("add frozen");
    doc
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
    assert_eq!(opening["expansion_deferred_reason"], serde_json::Value::Null);
    assert_eq!(opening["texts_total"], 12);
    assert_eq!(opening["texts_truncated"], false);
    assert_eq!(opening["depth_truncated_count"], 0);
    assert_eq!(opening["cycle_refs_count"], 0);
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
    assert_eq!(fast["inspect"]["expansion_deferred_reason"], "entity_budget");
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
    assert_eq!(summary["expansion_deferred_reason"], "clamped_array");
    assert_eq!(summary["texts"], serde_json::json!([]));
    assert_eq!(summary["texts_total"], 0);
    assert_eq!(summary["texts_truncated"], false);
    assert!(summary.get("bbox").is_none());
}

/// PR #1556 review: the clamp preflight is scoped to the sheet being opened. A clamped array
/// on a paper sheet leaves the Model opening expanded (bbox, labels); the paper sheet itself,
/// and any paper sheet whose viewports could show a clamped Model array, still defers.
#[test]
fn clamped_array_defers_only_the_sheets_that_can_reach_it() {
    let dir = tempfile::tempdir().expect("tempdir");
    let wide_cols = cad_kernel::MAX_MINSERT_DIM + 1;
    let mut wide = Insert::new("PUMP", Vector3::new(0., 0., 0.));
    wide.column_count = wide_cols as _;
    wide.row_count = 3;
    wide.row_spacing = 800.;
    wide.column_spacing = 1500.;

    let paper_path = dir.path().join("paper_clamp.dxf");
    let mut doc = fixture_doc(4, 3, 1);
    doc.add_paper_space_entity(EntityType::Insert(Box::new(wide))).expect("paper array");
    write(&doc, &paper_path);
    let backend = NativeWebBackend::new_shared();
    let model = backend.inspect(&paper_path, "Model").expect("model opening");
    let model = &model["inspect"];
    assert_eq!(model["expansion_deferred"], false, "{model}");
    assert_eq!(model["expansion_deferred_reason"], serde_json::Value::Null);
    assert_eq!(model["bbox"]["xmax"], 5500.);
    assert_eq!(model["texts_total"], 12);
    let paper = backend.inspect(&paper_path, "Layout1").expect("paper opening");
    let paper = &paper["inspect"];
    assert_eq!(paper["active_layout"], "Layout1");
    assert_eq!(paper["expansion_deferred"], true, "{paper}");
    assert_eq!(paper["expansion_deferred_reason"], "clamped_array");
    assert!(paper.get("bbox").is_none());

    let model_path = dir.path().join("model_clamp.dxf");
    let mut doc = fixture_doc(wide_cols, 3, 1);
    let mut border = LwPolyline::new();
    border.vertices = vec![LwVertex::from_coords(0., 0.), LwVertex::from_coords(420., 297.)];
    doc.add_paper_space_entity(EntityType::LwPolyline(border)).expect("paper border");
    write(&doc, &model_path);
    let paper = backend.inspect(&model_path, "Layout1").expect("paper opening");
    let paper = &paper["inspect"];
    assert_eq!(paper["expansion_deferred"], true, "{paper}");
    assert_eq!(paper["expansion_deferred_reason"], "clamped_array");
}

#[test]
fn working_set_refusal_opens_the_deferred_summary_instead_of_failing() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("budget.dxf");
    // 14 400 two-entity cells: 28 800 placed entities, far below the 250k entity gate, yet
    // ~22 MB of expanded-scene working set at the walker's per-entity admission rate.
    fixture(&path, 120, 120, 1);
    let backend = NativeWebBackend::new_shared();
    let roomy = backend.inspect(&path, "Model").expect("opening within the normal budget");
    assert_eq!(roomy["inspect"]["expansion_deferred"], false);
    assert_eq!(roomy["inspect"]["texts_total"], 14_400);
    // Leave a few MiB on top of what this process already holds: enough for the opening's
    // own bookkeeping, far too little for the walker's working set.
    let limit = cad_runtime::memory_budget::current_total_reserved() + (4 << 20);
    let tight = cad_runtime::memory_budget::with_test_limit(limit, || backend.inspect(&path, "Model"))
        .expect("a working-set refusal must still open the sheet");
    let summary = &tight["inspect"];
    assert_eq!(summary["expansion_deferred"], true);
    // A working-set (memory budget) refusal is told apart from the fixed hard caps.
    assert_eq!(summary["expansion_deferred_reason"], "memory_budget");
    let detail = summary["expansion_deferred_detail"].as_str().expect("refusal detail");
    assert!(detail.contains("ResourceLimitExceeded"), "{detail}");
    assert!(detail.contains("available budget"), "{detail}");
    assert_eq!(summary["visible_entities"], 1);
    assert!(summary.get("bbox").is_none());
    assert_eq!(summary["texts"], serde_json::json!([]));
    assert_eq!(summary["texts_total"], 0);
    assert_eq!(summary["texts_truncated"], false);
    assert_eq!(tight["doc_id"], roomy["doc_id"]);
    assert_eq!(tight["snapshot_version"], tight["doc_id"]);
}

#[test]
fn non_budget_errors_still_fail_the_opening() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("array.dxf");
    fixture(&path, 4, 3, 1);
    let err = NativeWebBackend::new_shared()
        .inspect(&path, "NO_SUCH_SHEET")
        .expect_err("an unknown sheet is not a degradable budget refusal");
    assert_ne!(err.code(), _rust_core::CadErrorCode::ResourceLimit, "{err}");
}

#[test]
fn more_than_80_direct_texts_report_the_same_truncation_on_both_paths() {
    let dir = tempfile::tempdir().expect("tempdir");
    for (columns, deferred) in [(4, false), (cad_kernel::MAX_MINSERT_DIM + 1, true)] {
        let path = dir.path().join(format!("notes-{columns}.dxf"));
        let mut doc = fixture_doc(columns, 1, 1);
        add_direct_texts(&mut doc, 95);
        write(&doc, &path);
        let fast = NativeWebBackend::new_shared().inspect(&path, "Model").expect("opening");
        let summary = &fast["inspect"];
        assert_eq!(summary["expansion_deferred"], deferred);
        // The expanded path also places one label per array cell; the deferred path only
        // reads direct objects.
        let placed_labels = if deferred { 0 } else { usize::from(columns) };
        assert_eq!(summary["texts_total"], 95 + placed_labels);
        assert_eq!(summary["texts_truncated"], true);
        assert_eq!(summary["texts"].as_array().expect("texts").len(), 80);
    }
}

#[test]
fn depth_and_cycle_guards_are_reported_the_same_on_both_paths() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut counts = Vec::new();
    for (columns, deferred) in [(4, false), (cad_kernel::MAX_MINSERT_DIM + 1, true)] {
        let path = dir.path().join(format!("limits-{columns}.dxf"));
        let mut doc = fixture_doc(columns, 1, 1);
        add_block_limit_offenders(&mut doc);
        write(&doc, &path);
        let fast = NativeWebBackend::new_shared().inspect(&path, "Model").expect("opening");
        let summary = &fast["inspect"];
        assert_eq!(summary["expansion_deferred"], deferred);
        let depth = summary["depth_truncated_count"].as_u64().expect("depth count");
        let cycles = summary["cycle_refs_count"].as_u64().expect("cycle count");
        assert!(depth >= 1, "depth guard not reported: {summary}");
        assert!(cycles >= 1, "cycle guard not reported: {summary}");
        counts.push((depth, cycles));
    }
    assert_eq!(counts[0], counts[1]);
}
