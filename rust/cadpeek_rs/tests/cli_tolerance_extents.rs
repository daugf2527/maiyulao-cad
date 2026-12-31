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
    drawing_in(direction, text, count, "ANSI_1252")
}

fn drawing_in(direction: Vector3, text: &str, count: usize, code_page: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir(dir.path().join(".git")).unwrap();
    let mut doc = CadDocument::new();
    doc.header.code_page = code_page.into();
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
    assert!(frame[2].as_f64().unwrap() > 20.0);
    assert_eq!(bbox["xmax"], render["bbox"][2]);
    assert!(bbox["ymin"].as_f64().unwrap() < 0.0);
    assert!(bbox["ymax"].as_f64().unwrap() > 60.0);
    let right = frame[2].as_f64().unwrap();
    assert!((bbox["xmax"].as_f64().unwrap() - right).abs() < 0.01);
}

#[test]
fn rotated_continuation_row_extends_to_the_right_of_the_anchor() {
    let dir = drawing(Vector3::UNIT_Y, r"{\Fgdt;j}%%v0.05%%vA^J%%v0.02%%vB%%vC", 1);
    let query = cli(dir.path(), &["query", "frames.dxf", "--type", "TOLERANCE"]);
    let bbox = &query["entities"][0]["bbox"];
    let render = cli(dir.path(), &["render", "frames.dxf", "-o", "turned.png"]);
    for index in [0, 2] {
        let x = render["bbox"][index].as_f64().unwrap();
        assert!((x - bbox[index].as_f64().unwrap()).abs() < 0.01);
    }
    // At 90 degrees the second row adds a full cell height along +X.
    let half = 2.5 * 1.95 / 2.0;
    assert!((bbox[0].as_f64().unwrap() + half).abs() < 0.01);
    assert!((bbox[2].as_f64().unwrap() - 3.0 * half).abs() < 0.01);
    assert!(bbox[3].as_f64().unwrap() > 15.0);
}

#[test]
fn frame_cells_and_extents_use_the_drawing_code_page() {
    let dir = drawing_in(
        Vector3::UNIT_X,
        r"{\Fgdt;u}%%v%%c0.01/100{\Fgdt;l}%%v%%192",
        1,
        "ANSI_1251",
    );
    let root = dir.path();
    let render = cli(
        root,
        &["render", "frames.dxf", "-o", "frames.png", "--labels-json", "labels.json"],
    );
    let labels: Value =
        serde_json::from_slice(&fs::read(root.join("labels.json")).unwrap()).unwrap();
    let texts: Vec<&str> = labels["labels"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|c| c["text"].as_str())
        .collect();
    assert!(texts.contains(&"⌀0.01/100Ⓛ"), "{texts:?}");
    assert!(texts.contains(&"А"), "{texts:?}");
    assert!(!texts.iter().any(|t| t.contains("⌀⌀") || t.contains("ⓁⓁ")), "{texts:?}");
    let query = cli(root, &["query", "frames.dxf", "--type", "TOLERANCE"]);
    let frame = &query["entities"][0]["bbox"];
    for index in [0, 2] {
        let x = render["bbox"][index].as_f64().unwrap();
        assert!((x - frame[index].as_f64().unwrap()).abs() < 0.01);
    }
}
