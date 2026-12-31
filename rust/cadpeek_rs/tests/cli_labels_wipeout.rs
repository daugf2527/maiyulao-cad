#![cfg(feature = "cli")]

use _rust_core::svg_labels::{export_labels_json, SvgLabelOpts};
use acadrust::{
    entities::{Insert, Text, Wipeout},
    tables::BlockRecord,
    CadDocument, DxfWriter, EntityType, Vector2, Vector3,
};
use serde_json::Value;
use std::{fs, process::Command};

fn mask(x0: f64, x1: f64) -> EntityType {
    let ring = [(x0, -8.), (x1, -8.), (x1, 8.), (x0, 8.)].map(|(x, y)| Vector2::new(x, y));
    EntityType::Wipeout(Wipeout::polygonal(&ring, 0.))
}

fn drawing() -> CadDocument {
    let mut doc = CadDocument::new();
    let mut block = BlockRecord::new("NOTE");
    block.handle = doc.allocate_handle();
    let mut note = Text::with_value("OLD", Vector3::ZERO).with_height(2.);
    note.common.owner_handle = block.handle;
    doc.block_records.add(block).unwrap();
    doc.add_entity(EntityType::Text(note)).unwrap();
    let insert = |x| EntityType::Insert(Insert::new("NOTE", Vector3::new(x, 0., 0.)));
    doc.add_entity(insert(0.)).unwrap();
    // The first instance is covered jointly, the second is drawn over both masks.
    doc.add_entity(mask(-10., 2.)).unwrap();
    doc.add_entity(mask(2., 20.)).unwrap();
    doc.add_entity(insert(1.)).unwrap();
    // Only the left edge of this occurrence is covered.
    doc.add_entity(insert(50.)).unwrap();
    doc.add_entity(mask(42., 50.5)).unwrap();
    doc
}

#[test]
fn wipeout_filters_individual_occurrences_in_both_label_exports() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::create_dir(root.join(".git")).unwrap();
    let path = root.join("notes.dxf");
    DxfWriter::new(&drawing()).write_to_file(&path).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_maiyulao-cad"))
        .current_dir(root)
        .args([
            "render",
            "notes.dxf",
            "-o",
            "notes.png",
            "--labels-json",
            "labels.json",
            "--bbox=-15,-15,70,15",
            "--max-px",
            "850",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let png: Value = serde_json::from_slice(&fs::read(root.join("labels.json")).unwrap()).unwrap();
    let sidecar = root.join("only.json");
    let only = export_labels_json(&SvgLabelOpts {
        path: path.to_str().unwrap(),
        out_json_path: sidecar.to_str().unwrap(),
        layout: "Model",
        auto_rotate: false,
        bbox_override: Some((-15., -15., 70., 15.)),
        rendered_width: 850,
        rendered_height: 300,
        rendered_bbox: [-15., -15., 70., 15.],
        layers: None,
        font_path: None,
        shx_dir: None,
    })
    .unwrap();
    assert_eq!(only.label_count, 2);
    assert_eq!(png["label_count"], 2);
    for (i, x) in [1., 50.].into_iter().enumerate() {
        assert_eq!(only.labels[i].text, "OLD");
        assert_eq!(only.labels[i].world_xy, [x, 0.]);
        assert_eq!(png["labels"][i]["world_xy"][0], x);
    }
}
