#![cfg(feature = "cli")]

use acadrust::{
    entities::{AttributeEntity, Insert, Line},
    tables::{BlockRecord, Layer},
    CadDocument, DxfWriter, EntityType, Vector3,
};
use std::path::Path;
pub mod support;
use support::{hermetic_cmd, hermetic_tempdir, path_str};

fn new_doc() -> CadDocument {
    let mut doc = CadDocument::new();
    doc.header.insertion_units = 4;
    for name in ["ON", "OFF", "FROZEN"] {
        let mut layer = Layer::new(name);
        layer.flags.off = name == "OFF";
        layer.flags.frozen = name == "FROZEN";
        doc.layers.add(layer).unwrap();
    }
    doc
}

fn add_block(doc: &mut CadDocument, name: &str) -> acadrust::Handle {
    let mut br = BlockRecord::new(name);
    br.handle = doc.allocate_handle();
    br.block_entity_handle = doc.allocate_handle();
    br.block_end_handle = doc.allocate_handle();
    let owner = br.handle;
    doc.block_records.add(br).unwrap();
    owner
}

/// `MARK` holds a line on `ON` (skipped by the `move` edit) and one on layer `"0"`.
fn add_mark(doc: &mut CadDocument, edit: &str, delta: f64) {
    let mark = add_block(doc, "MARK");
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
}

/// Pads `MARK` past the 2048 leaves the exact INSERT walk measures, so its bounds come from the
/// block bounds instead. Every pad line is on layer `"0"`, reaching y = 100 like the hidden line.
fn pad_mark(doc: &mut CadDocument) {
    let mark = doc.block_records.get("MARK").unwrap().handle;
    for i in 0..2048u32 {
        let x = f64::from(i) / 64.;
        let mut line = Line::from_coords(x, 0., 0., x, 100., 0.);
        line.common.layer = "0".into();
        line.common.owner_handle = mark;
        doc.add_entity(EntityType::Line(line)).unwrap();
    }
}

fn finish(doc: &mut CadDocument, path: &Path) {
    doc.add_entity(EntityType::Line(Line::from_coords(
        -5000., 0., 0., -4000., 0., 0.,
    )))
    .unwrap();
    DxfWriter::new(&*doc).write_to_file(path).unwrap();
}

fn drawing(path: &Path, placement: &str, edit: &str, delta: f64) {
    let mut doc = new_doc();
    add_mark(&mut doc, edit, delta);
    if placement.ends_with("large") {
        pad_mark(&mut doc);
    }
    let parent = add_block(&mut doc, "PARENT");
    let x = if edit == "move" { delta } else { 0. };
    let mut child = Insert::new("MARK", Vector3::new(x, 0., 0.));
    child.common.layer = match placement {
        "frozen" => "FROZEN",
        // At the top level layer "0" is a real layer, not one inherited from an owner.
        "top-zero" => "0",
        _ => "OFF",
    }
    .into();
    if placement == "top-zero" {
        doc.layers.get_mut("0").unwrap().flags.off = true;
    }
    child.common.invisible = placement == "invisible";
    if placement == "top-grid" {
        // 25 coincident cells: more than the exact INSERT walk measures, the same bounds as one.
        (child.row_count, child.column_count) = (5, 5);
    }
    if placement.starts_with("top") || placement == "mixed" {
        doc.add_entity(EntityType::Insert(child)).unwrap();
        if placement == "mixed" {
            let mut other = Insert::new("MARK", Vector3::new(2000., 0., 0.));
            other.common.layer = "ON".into();
            doc.add_entity(EntityType::Insert(other)).unwrap();
        }
    } else {
        // Keep the outer bounds fixed so only the nested fingerprint can detect the edit.
        // `only` leaves the OFF child as the parent's sole content, so its bounds come
        // entirely from what the OFF child shows.
        if !placement.starts_with("only") {
            let mut span = Line::from_coords(-100., -100., 0., 500., 500., 0.);
            span.common.owner_handle = parent;
            span.common.layer = "ON".into();
            doc.add_entity(EntityType::Line(span)).unwrap();
        }
        child.common.owner_handle = parent;
        doc.add_entity(EntityType::Insert(child)).unwrap();
        let mut root = Insert::new("PARENT", Vector3::ZERO);
        root.common.layer = "ON".into();
        doc.add_entity(EntityType::Insert(root)).unwrap();
    }
    finish(&mut doc, path);
}

fn diff(a: &Path, b: &Path) -> serde_json::Value {
    let out = hermetic_cmd()
        .args([
            "diff",
            path_str(a),
            path_str(b),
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
    serde_json::from_slice(&out.stdout).unwrap()
}

fn counts(r: &serde_json::Value) -> [u64; 3] {
    ["added", "removed", "modified"].map(|k| r[k].as_u64().unwrap())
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
        ("only", "ON", 1),
        ("only", "0", 0),
        ("only", "move", 0),
    ] {
        let tmp = hermetic_tempdir();
        let a = tmp.path().join("old.dxf");
        let b = tmp.path().join("new.dxf");
        drawing(&a, placement, edit, 0.);
        drawing(&b, placement, edit, 20.);
        let r = diff(&a, &b);
        assert_eq!(counts(&r), [0, 0, expected], "{placement} {edit}");
    }
}

/// The bounds of an OFF reference, and of a parent holding nothing but one, cover the children
/// it shows on other layers and none of the layer-"0" children that inherit OFF, also when the
/// reference is too large to walk exactly (a MINSERT grid, a block of more than 2048 objects).
#[test]
fn off_reference_bounds_cover_only_what_it_shows() {
    for placement in ["top", "only", "top-grid", "top-large", "only-large", "top-zero"] {
        let tmp = hermetic_tempdir();
        let a = tmp.path().join("old.dxf");
        let b = tmp.path().join("new.dxf");
        drawing(&a, placement, "ON", 0.);
        drawing(&b, placement, "ON", 20.);
        let r = diff(&a, &b);
        assert_eq!(counts(&r), [0, 0, 1], "{placement}");
        let bbox: Vec<f64> = r["changes"][0]["bbox"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_f64().unwrap())
            .collect();
        // The ON line now runs from (0, 0) to (70, 50); the hidden layer-"0" line reaches y = 100.
        for (got, want) in bbox.iter().zip([0., 0., 70., 50.]) {
            assert!((got - want).abs() < 1e-6, "{placement}: {bbox:?}");
        }
    }
}

/// A top-level OFF reference to `MARK` with only a layer-"0" line (hidden) and one attribute on
/// `ON`, moved between the two drawings: it is a change exactly when $ATTMODE shows the attribute.
fn attributed(path: &Path, mode: i16, flagged_invisible: bool, delta: f64) {
    let mut doc = new_doc();
    doc.header.attribute_visibility = mode;
    add_mark(&mut doc, "move", delta);
    let mut ins = Insert::new("MARK", Vector3::new(delta, 0., 0.));
    ins.common.handle = doc.allocate_handle();
    ins.common.layer = "OFF".into();
    let mut att = AttributeEntity::new("ID".into(), "A11".into());
    att.common.handle = doc.allocate_handle();
    att.common.owner_handle = ins.common.handle;
    att.common.layer = "ON".into();
    att.insertion_point = Vector3::new(20. + delta, 30., 0.);
    att.height = 10.;
    att.flags.invisible = flagged_invisible;
    ins.attributes.push(att);
    ins.seqend_handle = Some(doc.allocate_handle());
    doc.add_entity(EntityType::Insert(ins)).unwrap();
    finish(&mut doc, path);
}

#[test]
fn off_reference_attributes_follow_attmode() {
    for (mode, flagged_invisible, changed) in [
        (0, false, false),
        (1, false, true),
        (1, true, false),
        (2, true, true),
    ] {
        let tmp = hermetic_tempdir();
        let a = tmp.path().join("old.dxf");
        let b = tmp.path().join("new.dxf");
        attributed(&a, mode, flagged_invisible, 0.);
        attributed(&b, mode, flagged_invisible, 20.);
        let r = diff(&a, &b);
        let total: u64 = counts(&r).iter().sum();
        assert_eq!(total > 0, changed, "ATTMODE {mode}, invisible {flagged_invisible}: {r}");
    }
}
