#![cfg(feature = "cli")]
//! The web host applies the same measure flag contract as CLI `measure` and `cad.measure`:
//! `/rooms` and `/rooms.bin` refuse `layout=all` with HTTP 422 `INVALID_ARGS` instead of
//! answering multi-layout stats, or a `CRMS` stream with no rooms and a NaN total area (#1726).
use _rust_core::web_host::NativeWebBackend;
use acadrust::entities::{Line, Text};
use acadrust::{CadDocument, DxfWriter, EntityType, Vector3};
use cad_web::{WebCadBackend, WebError};
use std::path::PathBuf;
use std::sync::Arc;
use tempfile::TempDir;

/// A 10000 x 8000 room drawn in millimetres with one label inside.
fn plan() -> (TempDir, PathBuf) {
    let mut doc = CadDocument::new();
    // `$INSUNITS` = millimetres: a unitless drawing reports `rooms_total_area_m2: null`, which
    // `CRMS` encodes as a NaN total area, and that would hide the #1726 NaN this test guards.
    doc.header.insertion_units = 4;
    let corners = [[0.0, 0.0], [10_000.0, 0.0], [10_000.0, 8_000.0], [0.0, 8_000.0]];
    for i in 0..4 {
        let [x0, y0] = corners[i];
        let [x1, y1] = corners[(i + 1) % 4];
        let line = Line::from_points(Vector3::new(x0, y0, 0.0), Vector3::new(x1, y1, 0.0));
        doc.add_entity(EntityType::Line(line)).expect("wall");
    }
    let label = Text::with_value("LIVING ROOM", Vector3::new(4_000.0, 4_000.0, 0.0)).with_height(300.0);
    doc.add_entity(EntityType::Text(Box::new(label))).expect("label");
    let dir = tempfile::tempdir().expect("tempdir");
    // Stops project-context discovery at the test's own directory.
    std::fs::create_dir(dir.path().join(".git")).expect("discovery boundary");
    let file = dir.path().join("plan.dxf");
    DxfWriter::new(&doc).write_to_file(&file).expect("write plan");
    (dir, file)
}

fn assert_rooms_refusal(err: _rust_core::CadError, what: &str) {
    let web = WebError::from(err);
    assert_eq!(web.status, 422, "{what}: {web:?}");
    assert_eq!(web.code, "INVALID_ARGS", "{what}: {web:?}");
    assert!(web.message.contains("rooms requires a single layout"), "{what}: {web:?}");
}

#[test]
fn web_rooms_refuse_all_layouts_like_cli() {
    let (_dir, file) = plan();
    let backend: Arc<NativeWebBackend> = NativeWebBackend::new_shared();

    // A single layout still answers rooms, in JSON and in binary.
    let one = backend.rooms(&file, "Model").expect("rooms on Model");
    assert!(one["rooms"].as_array().is_some_and(|r| !r.is_empty()), "{one}");
    let area = one["rooms_total_area_m2"].as_f64().expect("rooms total area in square metres");
    assert!((area - 80.0).abs() < 0.01, "{one}");
    let bin = backend.rooms_binary(&file, "Model").expect("rooms.bin on Model").expect("bytes");
    assert_eq!(&bin[0..4], b"CRMS");
    assert!(u32::from_le_bytes(bin[8..12].try_into().unwrap()) >= 1, "room count");
    let bin_area = f64::from_le_bytes(bin[24..32].try_into().unwrap());
    assert!((bin_area - area).abs() < 1e-9, "total area {bin_area} vs {area}");

    for layout in ["all", "ALL"] {
        let err = backend.rooms(&file, layout).expect_err("rooms must refuse layout=all");
        assert_rooms_refusal(err, &format!("rooms?layout={layout}"));
        let err = backend.rooms_binary(&file, layout).expect_err("rooms.bin must refuse layout=all");
        assert_rooms_refusal(err, &format!("rooms.bin?layout={layout}"));
    }

    // Whole-document stats and block instances keep answering every layout.
    let stats = backend.measure(&file, "all").expect("measure all");
    assert_eq!(stats["multi_layout"], true, "{stats}");
    backend.instances(&file, "all", "").expect("instances all");
}
