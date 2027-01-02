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
        doc.add_entity(EntityType::Tolerance(Box::new(tol))).unwrap();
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
fn rotated_composite_frame_decodes_each_cell_once_with_the_drawing_code_page() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::create_dir(root.join(".git")).unwrap();
    let mut doc = CadDocument::new();
    doc.header.dim_text_height = 2.5;
    doc.header.dim_scale = 1.0;
    doc.header.code_page = "ANSI_1251".into();
    let mut tol = Tolerance::default();
    tol.direction = Vector3::UNIT_Y;
    tol.text = r"{\Fgdt;j}%%v{\Fgdt;n}0.05{\Fgdt;m}%%v%%192^J%%v%%c0.01/100{\Fgdt;l}%%v%%192%%vB%%vC"
        .to_string();
    doc.add_entity(EntityType::Tolerance(Box::new(tol))).unwrap();
    DxfWriter::new(&doc)
        .write_to_file(root.join("frames.dxf"))
        .unwrap();

    let query = cli(root, &["query", "frames.dxf", "--type", "TOLERANCE"]);
    let entity = &query["entities"][0];
    let text = entity["text"].as_str().unwrap();
    assert!(text.contains('А') && !text.contains('À'), "{text}");
    let bbox = &entity["bbox"];
    let render = cli(
        root,
        &[
            "render",
            "frames.dxf",
            "-o",
            "turned.png",
            "--max-px",
            "900",
            "--labels-json",
            "labels.json",
        ],
    );
    for index in [0, 2] {
        let x = render["bbox"][index].as_f64().unwrap();
        assert!((x - bbox[index].as_f64().unwrap()).abs() < 0.01);
    }
    // The continuation row is stacked along +X next to the first row at 90 degrees.
    let half = 2.5 * 1.95 / 2.0;
    assert!((bbox[0].as_f64().unwrap() + half).abs() < 0.01);
    assert!((bbox[2].as_f64().unwrap() - 3.0 * half).abs() < 0.01);

    let labels: Value =
        serde_json::from_slice(&fs::read(root.join("labels.json")).unwrap()).unwrap();
    let cells: Vec<&str> = labels["labels"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|cell| cell["text"].as_str())
        .collect();
    for value in ["⌀0.05Ⓜ", "⌀0.01/100Ⓛ", "B", "C"] {
        assert_eq!(cells.iter().filter(|c| **c == value).count(), 1, "{value}: {cells:?}");
    }
    assert_eq!(cells.iter().filter(|c| **c == "А").count(), 2, "{cells:?}");
    for cell in &cells {
        for doubled in ["⌀⌀", "ⓂⓂ", "ⓁⓁ", "%%", "À"] {
            assert!(!cell.contains(doubled), "{cell}");
        }
    }
}
