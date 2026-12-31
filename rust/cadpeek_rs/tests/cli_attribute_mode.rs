#![cfg(feature = "cli")]

#[path = "support/bounded_cli.rs"]
mod bounded_cli;

use acadrust::{
    entities::{AttributeEntity, Insert},
    tables::{BlockRecord, Layer},
    CadDocument, DxfWriter, EntityType, Line, Vector3,
};
use bounded_cli::{hermetic_tempdir, path_str, run_json};
use std::path::Path;

fn stamp(path: &Path, mode: i16) {
    let mut doc = CadDocument::new();
    doc.header.attribute_visibility = mode;
    let mut block = BlockRecord::new("STAMP");
    block.handle = doc.allocate_handle();
    doc.block_records.add(block).unwrap();
    let mut ice = Layer::new("ICE");
    ice.freeze();
    doc.layers.add(ice).unwrap();
    let mut off = Layer::new("OFF");
    off.turn_off();
    doc.layers.add(off).unwrap();
    doc.add_entity(EntityType::Line(Line::from_points(
        Vector3::new(0., 0., 0.),
        Vector3::new(50., 50., 0.),
    )))
    .unwrap();
    let mut ins = Insert::new("STAMP", Vector3::new(20., 20., 0.));
    ins.common.handle = doc.allocate_handle();
    for (tag, value, x, hidden, suppressed, layer) in [
        ("REF", "C34", 100., false, false, "0"),
        ("COST", "COST249", 500., true, false, "0"),
        ("OTHER", "SUPPRESSED", 900., false, true, "0"),
        ("F", "FROZEN999", 1000., true, false, "ICE"),
        ("O", "OFF999", 1100., false, false, "OFF"),
    ] {
        let mut att = AttributeEntity::new(tag.into(), value.into());
        att.common.handle = doc.allocate_handle();
        att.common.owner_handle = ins.common.handle;
        att.insertion_point = Vector3::new(x, 20., 0.);
        att.height = 10.;
        att.flags.invisible = hidden;
        att.common.invisible = suppressed;
        att.common.layer = layer.into();
        ins.attributes.push(att);
    }
    ins.seqend_handle = Some(doc.allocate_handle());
    doc.add_entity(EntityType::Insert(Box::new(ins))).unwrap();
    DxfWriter::new(&doc).write_to_file(path).unwrap();
}

#[test]
fn attmode_controls_visible_text_and_extents_without_removing_instance_values() {
    for mode in 0..=2 {
        let dir = hermetic_tempdir();
        let tmp = dir.path();
        let path = tmp.join("stamp.dxf");
        stamp(&path, mode);
        let file = path_str(&path);
        let svg = tmp.join("stamp.svg");
        let render = run_json(
            &[
                "render",
                file,
                "-o",
                path_str(&svg),
                "--no-rotate",
                "--json",
            ],
            tmp,
            "render",
        );
        let image = std::fs::read_to_string(svg).unwrap();
        assert_eq!(image.contains("C34"), mode >= 1, "mode {mode}");
        assert_eq!(image.contains("COST249"), mode == 2, "mode {mode}");
        for hidden in ["SUPPRESSED", "FROZEN999", "OFF999"] {
            assert!(!image.contains(hidden), "mode {mode}: {hidden}");
        }
        let xmax = render["bbox"][2].as_f64().unwrap();
        assert_eq!(xmax > 100., mode >= 1, "mode {mode}: {xmax}");
        assert_eq!(xmax > 500., mode == 2, "mode {mode}: {xmax}");
        assert!(xmax < 900., "hidden attribute enlarged mode {mode}: {xmax}");
        let query = run_json(&["query", file, "--type", "ATTRIB", "--json"], tmp, "query");
        assert_eq!(query["entities"].as_array().unwrap().len(), mode as usize);
        let raw = run_json(&["query", file, "--instances", "--json"], tmp, "raw");
        assert_eq!(raw["instances"][0]["attribs"]["REF"], "C34");
        assert_eq!(raw["instances"][0]["attribs"]["COST"], "COST249");
    }
}
