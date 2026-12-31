#![cfg(feature = "cli")]

#[path = "support/bounded_cli.rs"]
mod bounded_cli;

use acadrust::{
    entities::{AttributeEntity, Insert, Line},
    tables::{BlockRecord, Layer},
    CadDocument, DxfWriter, EntityType, Vector3,
};
use bounded_cli::{hermetic_tempdir, path_str, run_json};
use std::path::Path;

fn drawing(path: &Path, kind: &str) {
    let mut doc = CadDocument::new();
    let mut off = Layer::new("OFF");
    off.turn_off();
    doc.layers.add(off).unwrap();
    let mut block = BlockRecord::new("N");
    block.handle = doc.allocate_handle();
    block.block_entity_handle = doc.allocate_handle();
    block.block_end_handle = doc.allocate_handle();
    let mut line = Line::from_coords(0., 0., 0., 100., 100., 0.);
    line.common.owner_handle = block.handle;
    doc.block_records.add(block).unwrap();
    doc.add_entity(EntityType::Line(line)).unwrap();

    let mut ins = Insert::new("N", Vector3::ZERO);
    if kind != "none" {
        ins.common.handle = doc.allocate_handle();
        let value = if kind == "edited" { "B22" } else { "A11" };
        let mut a = AttributeEntity::new("ID".into(), value.into());
        a.common.handle = doc.allocate_handle();
        a.common.owner_handle = ins.common.handle;
        a.insertion_point = Vector3::new(20., 30., 0.);
        a.height = 10.;
        a.flags.invisible = matches!(kind, "hidden" | "edited");
        a.common.invisible = kind == "suppressed";
        if kind == "off" {
            a.common.layer = "OFF".into();
        }
        ins.attributes.push(a);
        ins.seqend_handle = Some(doc.allocate_handle());
    }
    doc.add_entity(EntityType::Insert(Box::new(ins))).unwrap();
    DxfWriter::new(&doc).write_to_file(path).unwrap();
}

#[test]
fn only_visible_attributes_change_the_insert_digest() {
    for (before, after, modified) in [
        ("none", "hidden", 0),
        ("hidden", "none", 0),
        ("hidden", "edited", 0),
        ("none", "off", 0),
        ("none", "suppressed", 0),
        ("none", "visible", 1),
        ("visible", "hidden", 1),
    ] {
        let dir = hermetic_tempdir();
        let a = dir.path().join("a.dxf");
        let b = dir.path().join("b.dxf");
        drawing(&a, before);
        drawing(&b, after);
        let diff = run_json(
            &[
                "diff",
                path_str(&a),
                path_str(&b),
                "--layout",
                "Model",
                "--no-rotate",
                "--json",
            ],
            dir.path(),
            "diff",
        );
        let counts = ["added", "removed", "modified"].map(|k| diff[k].as_u64().unwrap());
        assert_eq!(counts, [0, 0, modified], "{before} -> {after}");
    }
}
