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
