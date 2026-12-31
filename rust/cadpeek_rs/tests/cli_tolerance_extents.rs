#![cfg(feature = "cli")]

use acadrust::{entities::Tolerance, types::Vector3, CadDocument, DxfWriter, EntityType};
use serde_json::Value;
use std::{fs, path::Path, process::Command};

fn cli(dir: &Path, args: &[&str]) -> Value {
    let result = Command::new(env!("CARGO_BIN_EXE_maiyulao-cad"))
        .current_dir(dir)
        .args(args)
        .arg("--json")
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    serde_json::from_slice(&result.stdout).unwrap()
}

fn drawing(direction: Vector3, text: &str, count: usize) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir(dir.path().join(".git")).unwrap();
    let mut doc = CadDocument::new();
    doc.header.dim_text_height = 2.5;
    doc.header.dim_scale = 1.0;
    for i in 0..count {
        let mut tol = Tolerance::default();
        tol.insertion_point = Vector3::new(0.0, 20.0 * i as f64, 0.0);
        tol.direction = direction;
        tol.text = text.to_string();
        doc.add_entity(EntityType::Tolerance(tol)).unwrap();
    }
    DxfWriter::new(&doc)
        .write_to_file(dir.path().join("frames.dxf"))
        .unwrap();
    dir
}

/// `inspect` and `render` publish extents rounded outward on a decimal grid of at least two
/// decimals (`BBoxDict::from_bounds`): a published edge never cuts into the exact edge and lies
/// at most one such step outside it. Re-publishing is a fixed point, so two reports of one edge
/// agree within the same step.
const PUBLISHED_STEP: f64 = 0.01;

fn assert_published_max(published: &Value, exact: f64) {
    let published = published.as_f64().unwrap();
    let outward = published - exact;
    assert!((0.0..=PUBLISHED_STEP).contains(&outward), "{published} vs exact {exact}");
}

fn assert_published_min(published: &Value, exact: f64) {
    let published = published.as_f64().unwrap();
    let outward = exact - published;
    assert!((0.0..=PUBLISHED_STEP).contains(&outward), "{published} vs exact {exact}");
}

#[test]
fn auto_fit_includes_the_last_datum_of_each_aligned_frame() {
    let dir = drawing(Vector3::UNIT_X, r"{\Fgdt;j}%%v{\Fgdt;n}0.05%%vA%%vB%%vC", 4);
    let root = dir.path();
    let render = cli(
        root,
        &[
            "render",
            "frames.dxf",
            "-o",
            "frames.png",
            "--max-px",
            "900",
            "--labels-json",
            "labels.json",
        ],
    );
    let labels: Value =
        serde_json::from_slice(&fs::read(root.join("labels.json")).unwrap()).unwrap();
    let cells = labels["labels"].as_array().unwrap();
    assert_eq!(cells.len(), 16);
    assert_eq!(cells.iter().filter(|c| c["text"] == "C").count(), 4);
    let inspect = cli(root, &["inspect", "frames.dxf", "--full"]);
    let bbox = &inspect["inspect"]["bbox"];
    let query = cli(root, &["query", "frames.dxf", "--type", "TOLERANCE"]);
    let frame = &query["entities"][0]["bbox"];
    let right = frame[2].as_f64().unwrap();
    assert!(right > 20.0);
    // Both reports contain the exact right edge of the frame and round it outward by at most
    // one grid step, so they also agree with each other within that step.
    assert_published_max(&bbox["xmax"], right);
    assert_published_max(&render["bbox"][2], right);
    let agree = bbox["xmax"].as_f64().unwrap() - render["bbox"][2].as_f64().unwrap();
    assert!(agree.abs() <= PUBLISHED_STEP, "inspect and render disagree by {agree}");
    assert!(bbox["ymin"].as_f64().unwrap() < 0.0);
    assert!(bbox["ymax"].as_f64().unwrap() > 60.0);
}

#[test]
fn rotated_continuation_row_extends_to_the_right_of_the_anchor() {
    let dir = drawing(Vector3::UNIT_Y, r"{\Fgdt;j}%%v0.05%%vA^J%%v0.02%%vB%%vC", 1);
    let query = cli(dir.path(), &["query", "frames.dxf", "--type", "TOLERANCE"]);
    let bbox = &query["entities"][0]["bbox"];
    let render = cli(dir.path(), &["render", "frames.dxf", "-o", "turned.png"]);
    assert_published_min(&render["bbox"][0], bbox[0].as_f64().unwrap());
    assert_published_max(&render["bbox"][2], bbox[2].as_f64().unwrap());
    // At 90 degrees the second row adds a full cell height along +X.
    let half = 2.5 * 1.95 / 2.0;
    assert!((bbox[0].as_f64().unwrap() + half).abs() < 0.01);
    assert!((bbox[2].as_f64().unwrap() - 3.0 * half).abs() < 0.01);
    assert!(bbox[3].as_f64().unwrap() > 15.0);
}
