#![cfg(feature = "cli")]
//! Run the JavaScript examples from the drawing guide through the same CLI readers use.

use acadrust::{CadDocument, DwgReader, DxfReader, EntityType};
use serde_json::Value;
use std::path::Path;

#[path = "support/bounded_cli.rs"]
mod bounded_cli;
use bounded_cli::{hermetic_tempdir, path_str, run_json};

fn run_example(workspace: &Path, filename: &str) -> Value {
    // Identify each code block by its filename, independently of the surrounding prose.
    let guide = include_str!("../../../examples/drawing.md").replace("\r\n", "\n");
    let marker = format!("```js\n// {filename}\n");
    let (_, snippet) = guide
        .split_once(marker.as_str())
        .unwrap_or_else(|| panic!("missing {filename}"));
    let (script, _) = snippet.split_once("\n```").expect("closing code fence");
    let path = workspace.join(filename);
    std::fs::write(&path, script).expect("write guide example");
    let output = run_json(
        &[
            "eval",
            "--workspace",
            path_str(workspace),
            "--file",
            path_str(&path),
        ],
        workspace,
        filename,
    );
    assert_eq!(output["ok"], true, "{output}");
    let receipt = &output["result"];
    assert_eq!(receipt["readback_verified"], true, "{receipt}");
    receipt.clone()
}

#[test]
fn outline_writes_a_closed_rectangle_and_a_native_width_dimension() {
    let dir = hermetic_tempdir();
    let receipt = run_example(dir.path(), "outline.js");
    assert_eq!(receipt["entities_created"], 2);

    let doc = DxfReader::from_file(dir.path().join("outline.dxf"))
        .expect("open guide output")
        .read()
        .expect("read guide output");
    assert_eq!(doc.header.insertion_units, 4); // millimetres
    let outline = doc
        .entities()
        .find_map(|e| match e {
            EntityType::LwPolyline(p) if p.common.layer == "AREA" => Some(p),
            _ => None,
        })
        .expect("AREA outline");
    assert!(outline.is_closed);
    let points: Vec<_> = outline
        .vertices
        .iter()
        .map(|v| (v.location.x, v.location.y))
        .collect();
    assert_eq!(points, [(0., 0.), (4000., 0.), (4000., 3000.), (0., 3000.)]);
    let width = doc.entities().find_map(|e| match e {
        EntityType::Dimension(d) => Some(d.measurement()),
        _ => None,
    });
    assert_eq!(width, Some(4000.));
}

fn read_drawing(path: &Path) -> CadDocument {
    if path.extension().is_some_and(|e| e == "dwg") {
        DwgReader::from_file(path).expect("open").read().expect("read")
    } else {
        DxfReader::from_file(path).expect("open").read().expect("read")
    }
}

#[test]
fn both_formats_have_the_same_outline_and_width() {
    let dir = hermetic_tempdir();
    let receipt = run_example(dir.path(), "both-formats.js");
    assert_eq!(receipt["format"], "dwg");
    for name in ["room.dxf", "room.dwg"] {
        let doc = read_drawing(&dir.path().join(name));
        let outlines = doc.entities().filter(|e| matches!(e, EntityType::LwPolyline(_))).count();
        let widths: Vec<_> = doc
            .entities()
            .filter_map(|e| match e {
                EntityType::Dimension(d) => Some(d.measurement()),
                _ => None,
            })
            .collect();
        assert_eq!((outlines, widths), (1, vec![4000.]), "{name}");
    }
}

#[test]
fn large_grid_is_complete_in_both_formats() {
    let dir = hermetic_tempdir();
    let receipt = run_example(dir.path(), "large-grid.js");
    assert_eq!(receipt["entities_created"], 5000);
    for name in ["grid.dxf", "grid.dwg"] {
        let doc = read_drawing(&dir.path().join(name));
        let lines = doc.entities().filter(|e| matches!(e, EntityType::Line(_))).count();
        assert_eq!(lines, 5000, "{name}");
    }
}

#[test]
fn new_name_keeps_the_existing_file() {
    let dir = hermetic_tempdir();
    let first = dir.path().join("part.dxf");
    run_example(dir.path(), "new-name.js");
    let before = std::fs::read(&first).expect("read part.dxf");
    run_example(dir.path(), "new-name.js");
    assert_eq!(std::fs::read(&first).expect("read part.dxf"), before);
    let second = read_drawing(&dir.path().join("part-2.dxf"));
    assert!(second.entities().any(|e| matches!(e, EntityType::Circle(_))));
}

fn create_from_example(workspace: &Path, spec: &str, output: &str) {
    let input = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../examples")
        .join(spec);
    let path = workspace.join(output);
    run_json(
        &[
            "annotate",
            "--create",
            path_str(&input),
            "-o",
            path_str(&path),
            "--json",
        ],
        workspace,
        spec,
    );
}

#[test]
fn widen_updates_the_bound_dimension() {
    let dir = hermetic_tempdir();
    create_from_example(dir.path(), "parametric-opening.json", "base.dwg");
    let edit = run_example(dir.path(), "widen.js");
    assert_eq!(edit["associations_updated"], true);
    assert_eq!(edit["changes"][0]["value"], 1000.);
}

#[test]
fn move_door_moves_only_the_chosen_insert() {
    let dir = hermetic_tempdir();
    create_from_example(dir.path(), "apartment.json", "apartment.dwg");
    let edit = run_example(dir.path(), "move-door.js");
    assert_eq!(edit["changes_count"], 1);
    let change = &edit["changes"][0];
    assert_eq!(change["block"], "Door900");
    assert_eq!(change["from"][0], 3900.);
    assert_eq!(change["from"][1], 180.);
    assert_eq!(change["to"][0], 4200.);
    assert_eq!(change["to"][1], 180.);
}
