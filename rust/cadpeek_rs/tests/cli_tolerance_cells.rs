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

#[test]
fn tolerance_cells_keep_their_structure_and_decode_once() {
    let rows = _rust_core::protocol::parse_gdt_tolerance_text(
        r"{\Fgdt;j}%%V%%C0.1{\Fgdt;m}%%vA%%pB%%v\U+007C%%vØ%%C^J%%v%%c0.01/100%%v\U+0025\U+0025c",
    );
    assert_eq!(rows.len(), 2);
    assert!(rows[0].diameter_zone && rows[1].diameter_zone);
    assert_eq!(rows[0].tolerance_value, Some(0.1));
    assert_eq!(rows[0].material_modifier.as_deref(), Some("MMC"));
    assert_eq!(rows[0].datums, ["A±B", "|", "Ø⌀"]);
    assert_eq!(rows[1].symbol, rows[0].symbol);
    assert_eq!(rows[1].tolerance_value, None);
    assert_eq!(rows[1].raw_tolerance, "⌀0.01/100");
    assert_eq!(rows[1].datums, ["%%c"]);
}

#[test]
fn tolerance_query_inspect_and_render_agree_without_changing_raw_text() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::create_dir(root.join(".git")).unwrap();
    let mut doc = CadDocument::new();
    doc.header.dim_text_height = 2.5;
    doc.header.dim_scale = 1.0;
    let cases = [
        (r"{\Fgdt;j}%%v%%C0.1{\Fgdt;m}%%vA-B", "⌖ ⌀0.1Ⓜ | A-B"),
        (
            r"{\Fgdt;u}%%v%%c0.01/100{\Fgdt;l}%%vA%%pB",
            "⏤ ⌀0.01/100Ⓛ | A±B",
        ),
        (r"{\Fgdt;j}%%v%%c0.05%%vA", "⌖ ⌀0.05 | A"),
        (r"{\Fgdt;j}%%v{\Fgdt;n}0.05%%vA", "⌖ ⌀0.05 | A"),
    ];
    for (i, (raw, _)) in cases.iter().enumerate() {
        let mut tol = Tolerance::default();
        tol.insertion_point = Vector3::new(0.0, 20.0 * i as f64, 0.0);
        tol.direction = Vector3::UNIT_X;
        tol.text = raw.to_string();
        doc.add_entity(EntityType::Tolerance(Box::new(tol))).unwrap();
    }
    DxfWriter::new(&doc)
        .write_to_file(root.join("cells.dxf"))
        .unwrap();
    let query = cli(root, &["query", "cells.dxf", "--include-raw-text"]);
    let inspect = cli(root, &["inspect", "cells.dxf", "--full"]);
    for (raw, display) in cases {
        assert!(
            query["entities"]
                .as_array()
                .unwrap()
                .iter()
                .any(|e| e["raw_text"] == raw && e["text"] == display),
            "{raw}"
        );
        assert!(
            inspect["inspect"]["texts"]
                .as_array()
                .unwrap()
                .iter()
                .any(|e| e["text"] == display),
            "{display}"
        );
    }
    let matches = cli(root, &["query", "cells.dxf", "--text", "⌀0.05"]);
    assert_eq!(matches["total"], 2);
    cli(
        root,
        &[
            "render",
            "cells.dxf",
            "-o",
            "cells.png",
            // Isolate cell text from auto-fit of vertically aligned anchors.
            "--bbox=-5,-5,80,65",
            "--max-px",
            "600",
            "--labels-json",
            "labels.json",
        ],
    );
    let labels: Value =
        serde_json::from_slice(&fs::read(root.join("labels.json")).unwrap()).unwrap();
    let cells = labels["labels"].as_array().unwrap();
    for value in ["⌀0.1Ⓜ", "⌀0.01/100Ⓛ", "A±B"] {
        assert!(
            cells.iter().any(|cell| cell["text"] == value),
            "{value}: {cells:?}"
        );
    }
}
