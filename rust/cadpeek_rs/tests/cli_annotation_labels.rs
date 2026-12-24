#![cfg(feature = "cli")]

use acadrust::{CadDocument, DwgReader, EntityType, Handle};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

fn sample() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join(
        "../../tests/fixtures/annotations/architectural_-_annotation_scaling_and_multileaders.dwg",
    )
}

fn edit(source: &Path, out: &Path, ops: Value) -> Result<Value, String> {
    let version = _rust_core::scene_ir::drawing_snapshot_version(source).unwrap();
    let spec = json!({"snapshot_version":version,"operations":ops});
    _rust_core::drawing::edit(source.to_str().unwrap(), &spec, out.to_str().unwrap())
}

fn read(path: &Path) -> CadDocument {
    DwgReader::from_file(path).unwrap().read().unwrap()
}

fn contents(doc: &CadDocument, id: u64) -> &str {
    let Some(EntityType::MText(m)) = doc.get_entity(Handle::new(id)) else {
        panic!("missing MTEXT")
    };
    &m.value
}

#[test]
fn single_scale_text_and_dimension_survive_two_edits() {
    let dir = tempfile::tempdir().unwrap();
    let input = sample();
    let before = read(&input);
    assert!(!before.recomposed_layer_handles().is_empty());
    let mut source = input;
    for (text, label) in [("修订", "REV-B"), ("复核", "REV-C")] {
        let out = dir.path().join(format!("{label}.dwg"));
        let ops = json!([
            {"op":"set","handle_hex":"C25","value":text},
            {"op":"set","handle_hex":"9EA","text_override":label}
        ]);
        assert_eq!(edit(&source, &out, ops).unwrap()["readback_verified"], true);
        let saved = read(&out);
        assert_eq!(
            before.recomposed_layer_handles(),
            saved.recomposed_layer_handles()
        );
        assert_eq!(contents(&saved, 0xc25), text);
        assert_eq!(contents(&saved, 0xcbcc), label);
        let Some(EntityType::Dimension(d)) = saved.get_entity(Handle::new(0x9ea)) else {
            panic!("missing dimension")
        };
        assert_eq!(d.base().text_override(), Some(label));
        for old in before.entities() {
            let c = old.common();
            if c.extended_data.get_record("AcadAnnotative").is_some() {
                let new = saved.get_entity(c.handle).unwrap().common();
                assert_eq!(new.layer_handle, c.layer_handle);
                assert_eq!(new.xdictionary_handle, c.xdictionary_handle);
                for app in ["ACAD", "AcadAnnotative"] {
                    assert_eq!(
                        new.extended_data.get_record(app),
                        c.extended_data.get_record(app)
                    );
                }
            }
        }
        source = out;
    }
}

#[test]
fn no_geometry_fields_or_format_conversion_on_protected_labels() {
    let dir = tempfile::tempdir().unwrap();
    for (op, name, expected) in [
        (
            json!({"handle_hex":"C25","value":"X","color":2}),
            "color.dwg",
            "protected extension dictionary",
        ),
        (
            json!({"handle_hex":"C25","value":"%<field>%"}),
            "field.dwg",
            "unsafe annotation edit",
        ),
        (
            json!({"handle_hex":"9EA","text_override":"REV","offset":3}),
            "offset.dwg",
            "independent XY",
        ),
        (
            json!({"handle_hex":"9EA","text_override":"<>"}),
            "auto.dwg",
            "independent XY",
        ),
        (
            json!({"handle_hex":"C25","value":"X"}),
            "export.dxf",
            "same input and output format",
        ),
    ] {
        let mut command = op;
        command["op"] = json!("set");
        let out = dir.path().join(name);
        let error = edit(&sample(), &out, json!([command])).unwrap_err();
        assert!(error.contains(expected), "{name} {error}");
        assert!(!out.exists());
    }
}

#[test]
fn xy_translation_and_deletion_keep_elevated_lines_in_their_plane() {
    use acadrust::{DwgWriter, Line, Vector3};
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("elevated.dwg");
    let out = dir.path().join("moved.dwg");
    let mut doc = CadDocument::new();
    let mut line = |y, end_z| {
        let line = Line::from_coords(0., y, -2., 8., y, end_z);
        doc.add_entity(EntityType::Line(line)).unwrap()
    };
    let moved = line(0., -2.);
    let deleted = line(1., -2.);
    let sloped = line(2., 0.);
    DwgWriter::write_to_file(&src, &doc).unwrap();
    let op = |h: Handle| {
        json!({
            "op":"move", "etype":"LINE", "handle_hex":format!("{:X}", h.value()), "delta":[3,4]
        })
    };
    assert!(edit(&src, &out, json!([op(sloped)])).is_err());
    assert!(!out.exists());
    let ops = json!([op(moved), {
        "op":"delete","etype":"LINE","handle_hex":format!("{:X}",deleted.value())
    }]);
    edit(&src, &out, ops).unwrap();
    let saved = read(&out);
    let Some(EntityType::Line(line)) = saved.get_entity(moved) else {
        panic!("lost line")
    };
    assert_eq!(line.start, Vector3::new(3., 4., -2.));
    assert_eq!(line.end, Vector3::new(11., 4., -2.));
    assert!(saved.get_entity(deleted).is_none());
}

#[test]
fn aligned_label_uses_the_private_block_without_moving_or_guessing() {
    use acadrust::entities::{AttachmentPoint, Dimension, DimensionAligned, MText};
    use acadrust::{tables::BlockRecord, DwgWriter, Vector3};
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("aligned.dwg");
    let out = dir.path().join("label.dwg");
    let mut doc = CadDocument::new();
    let mut block = BlockRecord::new("*D1");
    block.handle = doc.allocate_handle();
    block.flags.anonymous = true;
    let owner = block.handle;
    doc.block_records.add(block).unwrap();
    let mut dim = DimensionAligned::new(Vector3::ZERO, Vector3::new(3., 4., 0.));
    dim.set_offset(2.);
    dim.base.block_name = "*D1".into();
    let id = doc
        .add_entity(EntityType::Dimension(Box::new(Dimension::Aligned(dim))))
        .unwrap();
    let mut label = MText::new();
    label.value = "5".into();
    label.attachment_point = AttachmentPoint::MiddleCenter;
    label.insertion_point = Vector3::new(1., 7., 0.);
    label.common.owner_handle = owner;
    let text = doc
        .add_entity(EntityType::MText(Box::new(label.clone())))
        .unwrap();
    DwgWriter::write_to_file(&src, &doc).unwrap();
    let op = json!([{"op":"set","handle_hex":format!("{:X}",id.value()),"text_override":"REV"}]);
    edit(&src, &out, op.clone()).unwrap();
    let saved = read(&out);
    let Some(EntityType::MText(t)) = saved.get_entity(text) else {
        panic!("missing display label")
    };
    assert_eq!(t.insertion_point, label.insertion_point);
    assert_eq!(t.value, "REV");
    doc.add_entity(EntityType::MText(Box::new(label))).unwrap();
    let ambiguous = dir.path().join("ambiguous.dwg");
    DwgWriter::write_to_file(&ambiguous, &doc).unwrap();
    let refused = dir.path().join("refused.dwg");
    assert!(edit(&ambiguous, &refused, op).is_err());
    assert!(!refused.exists());
}

#[test]
fn strict_layer_creation_resolves_default_linetype_in_the_source_table() {
    use _rust_core::compiler_host::{eval_cad_script, CompilerEvalOpts};
    use acadrust::{DwgWriter, Line};
    let dir = tempfile::tempdir().unwrap();
    let mut doc = CadDocument::new();
    doc.line_types.get_mut("Continuous").unwrap().name = "CONTINUOUS".into();
    doc.add_entity(EntityType::Line(Line::from_coords(0., 0., 0., 1., 0., 0.)))
        .unwrap();
    let src = dir.path().join("source.dwg");
    DwgWriter::write_to_file(&src, &doc).unwrap();
    assert_eq!(
        read(&src).line_types.get("Continuous").unwrap().name,
        "CONTINUOUS"
    );
    let opts = CompilerEvalOpts {
        workspace: Some(dir.path().to_owned()),
        filename: "layer.js".to_owned(),
        ..CompilerEvalOpts::default()
    };
    let result = eval_cad_script(
        r#"
        const d = cad.open("source.dwg").beginEdit();
        d.layer("NewLayer", {color: 3});
        d.line(0, 1, 1, 1, {layer: "NewLayer"});
        return d.commit("result.dwg", {allow_lossy: false});
        "#,
        &opts,
    )
    .unwrap();
    assert_eq!(result["result"]["readback_verified"], true);
    let saved = read(&dir.path().join("result.dwg"));
    assert_eq!(
        saved.layers.get("NewLayer").unwrap().line_type,
        "CONTINUOUS"
    );
}
