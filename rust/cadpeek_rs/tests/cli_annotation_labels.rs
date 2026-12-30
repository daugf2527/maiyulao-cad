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

type LayerRecord = (
    Handle,
    Option<Handle>,
    Vec<acadrust::xdata::ExtendedDataRecord>,
);

/// What each scale layer holds on disk: its extension dictionary and XDATA,
/// read with the copies on it kept out of recomposition.
fn stored_scale_layers(path: &Path, layers: &[Handle]) -> Vec<LayerRecord> {
    let stored = DwgReader::from_file(path)
        .unwrap()
        .read_visiting(|_, e| {
            (!e.common().layer_handle.is_some_and(|h| layers.contains(&h))).then_some(e)
        })
        .unwrap();
    layers
        .iter()
        .map(|&h| {
            let xdata = stored.object_xdata(h).map(|x| x.records().to_vec());
            (
                h,
                stored.extension_dictionary_handle(h),
                xdata.unwrap_or_default(),
            )
        })
        .collect()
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
    let scale_layers = stored_scale_layers(&input, before.recomposed_layer_handles());
    for (h, dictionary, xdata) in &scale_layers {
        assert!(
            dictionary.is_some(),
            "scale layer {h} without its scale record"
        );
        assert!(
            xdata
                .iter()
                .any(|r| r.application_name == "AcadAnnotativeDecomposition"),
            "scale layer {h} without its decomposition XDATA"
        );
    }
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
        assert_eq!(
            stored_scale_layers(&out, before.recomposed_layer_handles()),
            scale_layers
        );
        assert_eq!(contents(&saved, 0xc25), text);
        assert_eq!(contents(&saved, 0xcbcc), format!(r"\A1;{label}"));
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
    let sloped_out = dir.path().join("sloped.dwg");
    edit(&src, &sloped_out, json!([op(sloped)])).unwrap();
    let sloped_doc = read(&sloped_out);
    let Some(EntityType::Line(line)) = sloped_doc.get_entity(sloped) else {
        panic!("lost sloped line")
    };
    assert_eq!(line.start, Vector3::new(3., 6., -2.));
    assert_eq!(line.end, Vector3::new(11., 6., 0.));
    let scale = json!({"op":"scale","etype":"LINE","handle_hex":format!("{:X}",sloped.value()),"center":[0,0],"factor":2});
    assert!(edit(&src, &out, json!([scale])).is_err());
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

#[test]
fn static_hatch_reference_moves_without_touching_its_members() {
    use acadrust::{entities::Insert, tables::BlockRecord, DwgWriter, Line, Vector3};
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("hatch.dwg");
    let out = dir.path().join("out.dwg");
    let mut doc = CadDocument::new();
    let mut br = BlockRecord::new("*X1");
    br.flags.anonymous = true;
    br.handle = doc.allocate_handle();
    let mut line = Line::from_coords(1., 2., 0., 5., 6., 0.);
    line.common.owner_handle = br.handle;
    doc.block_records.add(br).unwrap();
    let member = doc.add_entity(EntityType::Line(line)).unwrap();
    let id = doc
        .add_entity(EntityType::Insert(Box::new(Insert::new("*X1", Vector3::ZERO))))
        .unwrap();
    DwgWriter::write_to_file(&src, &doc).unwrap();
    let source = read(&src);
    let Some(EntityType::Insert(ins)) = source.get_entity(id) else {
        panic!("source")
    };
    let action = |op| json!([{"op":op,"handle_hex":format!("{:X}", id.value()),"etype":"INSERT","block":ins.block_name,"delta":[12,-7]}]);
    assert!(edit(&src, &out, action("copy")).is_err());
    assert!(!out.exists());
    edit(&src, &out, action("move")).unwrap();
    let saved = read(&out);
    let Some(EntityType::Insert(i)) = saved.get_entity(id) else {
        panic!("missing insert")
    };
    assert_eq!(i.insert_point, Vector3::new(12., -7., 0.));
    let Some(EntityType::Line(l)) = saved.get_entity(member) else {
        panic!("missing line")
    };
    assert_eq!(l.start, Vector3::new(1., 2., 0.));
    assert_eq!(l.end, Vector3::new(5., 6., 0.));
}

#[test]
fn moving_a_block_preserves_its_attribute_identity_and_alignment() {
    use acadrust::{
        entities::{AttributeEntity, Insert},
        tables::BlockRecord,
        DwgWriter, Vector3,
    };
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("attr.dwg");
    let out = dir.path().join("out.dwg");
    let mut doc = CadDocument::new();
    let mut br = BlockRecord::new("VALVE");
    br.handle = doc.allocate_handle();
    doc.block_records.add(br).unwrap();
    let mut i = Insert::new("VALVE", Vector3::new(10., 20., 0.));
    i.common.handle = doc.allocate_handle();
    let mut a = AttributeEntity::new("TAG".into(), "alpha".into());
    a.common.handle = doc.allocate_handle();
    a.common.owner_handle = i.common.handle;
    a.insertion_point = Vector3::new(11., 21., 0.);
    a.alignment_point = Vector3::new(14., 23., 0.);
    let mut center = a.clone();
    center.tag = "NUMBER".into();
    center.common.handle = doc.allocate_handle();
    center.horizontal_alignment =
        acadrust::entities::attribute_definition::HorizontalAlignment::Center;
    i.attributes.push(a);
    i.attributes.push(center);
    i.seqend_handle = Some(doc.allocate_handle());
    let id = doc.add_entity(EntityType::Insert(Box::new(i))).unwrap();
    DwgWriter::write_to_file(&src, &doc).unwrap();
    let op = json!([{"op":"move","handle_hex":format!("{:X}", id.value()),"etype":"INSERT","block":"VALVE","delta":[12,-7]}]);
    edit(&src, &out, op.clone()).unwrap();
    let mut before = read(&src);
    let saved = read(&out);
    let Some(EntityType::Insert(x)) = before.get_entity(id) else {
        panic!("source")
    };
    let Some(EntityType::Insert(y)) = saved.get_entity(id) else {
        panic!("output")
    };
    assert_eq!(x.seqend_handle, y.seqend_handle);
    let delta = Vector3::new(12., -7., 0.);
    assert_eq!(y.insert_point, x.insert_point + delta);
    assert_eq!(y.attributes.len(), 2);
    let (a, b) = (&x.attributes[0], &y.attributes[0]);
    assert_eq!(a.common.handle, b.common.handle);
    assert_eq!(b.common.owner_handle, id);
    assert_eq!(b.value, "alpha");
    assert_eq!(b.insertion_point, a.insertion_point + delta);
    assert_eq!(b.alignment_point, a.alignment_point);
    assert_eq!(
        y.attributes[1].alignment_point,
        x.attributes[1].alignment_point + delta
    );
    assert_eq!(y.attributes[1].common.handle, x.attributes[1].common.handle);
    let Some(EntityType::Insert(i)) = before.get_entity_mut(id) else {
        panic!("source")
    };
    i.attributes[0].value = "%<field>%".into();
    i.attributes[0].common.raw_record = None;
    DwgWriter::write_to_file(&src, &before).unwrap();
    let blocked = dir.path().join("field.dwg");
    assert!(edit(&src, &blocked, op).is_err());
    assert!(!blocked.exists());
}
