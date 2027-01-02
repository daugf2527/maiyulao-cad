#![cfg(feature = "cli")]
//! Regression tests for inspect field dependency closure (#1570, #1593, #1607).

use acadrust::{
    entities::{Line, LwPolyline, Text},
    types::{Vector2, Vector3},
    CadDocument, DxfWriter, EntityType,
};
use serde_json::Value;
use std::path::Path;
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_maiyulao-cad");

fn hermetic_tempdir() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir(dir.path().join(".git")).expect("context discovery boundary");
    dir
}

fn run_json(args: &[&str]) -> Value {
    let mut cmd = Command::new(BIN);
    for (key, _) in std::env::vars_os() {
        let k = key.to_string_lossy();
        if k.starts_with("CADPEEK_") || k.starts_with("MAIYULAO_") {
            cmd.env_remove(&key);
        }
    }
    let out = cmd.args(args).output().expect("spawn maiyulao-cad");
    assert!(
        out.status.success(),
        "args={args:?} exit={:?} stderr={}",
        out.status.code(),
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).expect("valid JSON stdout")
}

fn add_rect(doc: &mut CadDocument, w: f64, h: f64) {
    let mut poly = LwPolyline::from_points(vec![
        Vector2::new(0.0, 0.0),
        Vector2::new(w, 0.0),
        Vector2::new(w, h),
        Vector2::new(0.0, h),
    ]);
    poly.close();
    doc.add_entity(EntityType::LwPolyline(poly)).unwrap();
}

fn write_sub_view_dxf(path: &Path) {
    let mut doc = CadDocument::new();
    add_rect(&mut doc, 10000.0, 8000.0);
    doc.add_entity(EntityType::Line(Line::from_coords(500.0, 500.0, 0.0, 1100.0, 500.0, 0.0)))
        .unwrap();
    doc.add_entity(EntityType::Line(Line::from_coords(1100.0, 500.0, 0.0, 1100.0, 1000.0, 0.0)))
        .unwrap();
    doc.add_entity(EntityType::Line(Line::from_coords(500.0, 1000.0, 0.0, 1100.0, 1000.0, 0.0)))
        .unwrap();
    let mut label = Text::with_value("SHEET", Vector3::new(100.0, 7800.0, 0.0));
    label.height = 30.0;
    doc.add_entity(EntityType::Text(Box::new(label))).unwrap();
    DxfWriter::new(&doc).write_to_file(path).unwrap();
}

fn write_grid_table_frame_dxf(path: &Path) {
    let mut doc = CadDocument::new();
    add_rect(&mut doc, 800.0, 600.0);
    for x in [100.0, 140.0, 180.0, 220.0] {
        doc.add_entity(EntityType::Line(Line::from_coords(x, 100.0, 0.0, x, 145.0, 0.0)))
            .unwrap();
    }
    for y in [100.0, 115.0, 130.0, 145.0] {
        doc.add_entity(EntityType::Line(Line::from_coords(100.0, y, 0.0, 220.0, y, 0.0)))
            .unwrap();
    }
    for i in 0..9 {
        let x = 102.0 + 40.0 * (i % 3) as f64;
        let y = 136.0 - 15.0 * (i / 3) as f64;
        let mut t = Text::with_value(&format!("T{i}"), Vector3::new(x, y, 0.0));
        t.height = 3.0;
        doc.add_entity(EntityType::Text(Box::new(t))).unwrap();
    }
    DxfWriter::new(&doc).write_to_file(path).unwrap();
}

#[test]
fn fields_sub_views_and_texts_returns_detected_sub_views() {
    let tmp = hermetic_tempdir();
    let dxf = tmp.path().join("sv.dxf");
    write_sub_view_dxf(&dxf);
    let file = dxf.to_str().unwrap();

    let full = run_json(&["inspect", file, "--full", "--json"])["inspect"].clone();
    assert_eq!(full["sub_views"].as_array().unwrap().len(), 1, "{full}");

    let projected =
        run_json(&["inspect", file, "--fields", "sub_views,texts", "--full", "--json"])["inspect"]
            .clone();
    assert_eq!(projected["sub_views"], full["sub_views"]);
    assert!(projected.get("frames").is_none(), "{projected}");
}

#[test]
fn fields_frames_includes_grid_tables_and_matches_full_frame() {
    let tmp = hermetic_tempdir();
    let dxf = tmp.path().join("grid.dxf");
    write_grid_table_frame_dxf(&dxf);
    let file = dxf.to_str().unwrap();

    let full = run_json(&["inspect", file, "--layout", "Model", "--full", "--json"])["inspect"]
        .clone();
    let expected = &full["frames"]["frames"][0];
    assert_eq!(expected["table_count"], 1, "{expected}");

    for fields in ["frames", "frames,texts"] {
        let projected = run_json(&[
            "inspect", file, "--layout", "Model", "--full", "--fields", fields, "--json",
        ])["inspect"]
            .clone();
        assert!(projected.get("grid_tables").is_none(), "{fields}: {projected}");
        assert_eq!(projected["frames"]["frames"][0], *expected, "{fields}");
    }
}
