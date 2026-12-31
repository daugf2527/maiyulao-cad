#![cfg(feature = "cli")]

use acadrust::{
    entities::{Insert, Line},
    tables::{BlockRecord, Layer},
    CadDocument, DxfWriter, EntityType, Vector3,
};
use std::path::Path;
pub mod support;
use support::{hermetic_cmd, hermetic_tempdir, path_str};

fn drawing(path: &Path, placement: &str, edit: &str, delta: f64) {
    let mut doc = CadDocument::new();
    doc.header.insertion_units = 4;
    for name in ["ON", "OFF", "FROZEN"] {
        let mut layer = Layer::new(name);
        layer.flags.off = name == "OFF";
        layer.flags.frozen = name == "FROZEN";
        doc.layers.add(layer).unwrap();
    }
    let mut block = |name: &str| {
        let mut br = BlockRecord::new(name);
        br.handle = doc.allocate_handle();
        br.block_entity_handle = doc.allocate_handle();
        br.block_end_handle = doc.allocate_handle();
        let owner = br.handle;
        doc.block_records.add(br).unwrap();
        owner
    };
    let mark = block("MARK");
    let parent = block("PARENT");
    for layer in ["ON", "0"] {
        if edit == "move" && layer == "ON" {
            continue;
        }
        let end = 50. + if edit == layer { delta } else { 0. };
        let y = if layer == "ON" { 50. } else { 100. };
        let mut line = Line::from_coords(0., 0., 0., end, y, 0.);
        line.common.layer = layer.into();
        line.common.owner_handle = mark;
        doc.add_entity(EntityType::Line(line)).unwrap();
    }
    let x = if edit == "move" { delta } else { 0. };
    let mut child = Insert::new("MARK", Vector3::new(x, 0., 0.));
    child.common.layer = if placement == "frozen" {
        "FROZEN"
    } else {
        "OFF"
    }
    .into();
    child.common.invisible = placement == "invisible";
    if matches!(placement, "top" | "mixed") {
        doc.add_entity(EntityType::Insert(child)).unwrap();
        if placement == "mixed" {
            let mut other = Insert::new("MARK", Vector3::new(2000., 0., 0.));
            other.common.layer = "ON".into();
            doc.add_entity(EntityType::Insert(other)).unwrap();
        }
    } else {
        // Keep the outer bounds fixed so only the nested fingerprint can detect the edit.
        let mut span = Line::from_coords(-100., -100., 0., 500., 500., 0.);
        span.common.owner_handle = parent;
        span.common.layer = "ON".into();
        doc.add_entity(EntityType::Line(span)).unwrap();
        child.common.owner_handle = parent;
        doc.add_entity(EntityType::Insert(child)).unwrap();
        let mut root = Insert::new("PARENT", Vector3::ZERO);
        root.common.layer = "ON".into();
        doc.add_entity(EntityType::Insert(root)).unwrap();
    }
    doc.add_entity(EntityType::Line(Line::from_coords(
        -5000., 0., 0., -4000., 0., 0.,
    )))
    .unwrap();
    DxfWriter::new(&doc).write_to_file(path).unwrap();
}

#[test]
fn diff_expands_off_references_but_hides_inherited_leaves() {
    for (placement, edit, expected) in [
        ("inner", "ON", 1),
        ("inner", "0", 0),
        ("frozen", "ON", 0),
        ("invisible", "ON", 0),
        ("top", "ON", 1),
        ("top", "0", 0),
        ("mixed", "0", 1),
        ("mixed", "ON", 2),
        ("top", "move", 0),
        ("inner", "move", 0),
    ] {
        let tmp = hermetic_tempdir();
        let a = tmp.path().join("old.dxf");
        let b = tmp.path().join("new.dxf");
        drawing(&a, placement, edit, 0.);
        drawing(&b, placement, edit, 20.);
        let out = hermetic_cmd()
            .args([
                "diff",
                path_str(&a),
                path_str(&b),
                "--layout",
                "Model",
                "--no-rotate",
                "--json",
            ])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let r: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        let counts = ["added", "removed", "modified"].map(|k| r[k].as_u64().unwrap());
        assert_eq!(counts, [0, 0, expected], "{placement} {edit}");
    }
}
