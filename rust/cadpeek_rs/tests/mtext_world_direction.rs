//! Loaded MTEXT baselines are already in WCS, even with a negative extrusion.
use _rust_core::{build_layer_states, detect_ucs_deg, rich_ir, scene_ir, topology};
use acadrust::entities::{Insert, MText, Text};
use acadrust::tables::BlockRecord;
use acadrust::{CadDocument, EntityType, Vector3};
use std::path::Path;

fn direction(degrees: f64) -> Vector3 {
    let (sin, cos) = degrees.to_radians().sin_cos();
    Vector3::new(cos, sin, 0.0)
}

fn label(normal_z: f64, degrees: f64) -> MText {
    let mut m = MText::new();
    m.value = "LABEL".into();
    m.height = 5.0;
    m.insertion_point = Vector3::new(5.0, 30.0, 0.0);
    m.normal = Vector3::new(0.0, 0.0, normal_z);
    m.rotation = degrees.to_radians();
    m
}

fn assert_angle(actual: f64, expected: f64) {
    // Angles are in degrees and may wrap at +/-180.
    let delta = (actual - expected + 180.0).rem_euclid(360.0) - 180.0;
    assert!(
        delta.abs() < 1e-9,
        "got {actual} degrees, expected {expected}"
    );
}

fn check_views(doc: &CadDocument, degrees: f64) {
    let scene = scene_ir::build_normalized_scene_with_opts(doc, None, "Model", false, &[]).unwrap();
    let item = scene
        .entities
        .iter()
        .find(|e| e.text.as_deref() == Some("LABEL"))
        .unwrap();
    assert_angle(item.rotation_deg, degrees);
    let rich = rich_ir::build_rich_scene_ir(doc, Path::new(""), "Model", false, None).unwrap();
    let run = rich
        .primitives
        .iter()
        .find_map(|p| match p {
            rich_ir::RichPrimitive::PositionedText(t) if t.text == "LABEL" => Some(t),
            _ => None,
        })
        .unwrap();
    assert_angle(run.rotation_rad.to_degrees(), degrees);
}

#[test]
fn mtext_normal_does_not_reflect_the_loaded_direction() {
    for z in [1.0, -1.0] {
        let mut doc = CadDocument::new();
        doc.add_entity(EntityType::MText(Box::new(label(z, 170.0))))
            .unwrap();
        check_views(&doc, 170.0);
    }
}

#[test]
fn tilted_mtext_uses_the_projected_wcs_axis() {
    let mut doc = CadDocument::new();
    let mut m = label(0.8, 0.0);
    m.normal.x = 0.6;
    m.dwg_x_direction = Some(Vector3::new(0.8, 0.0, -0.6));
    doc.add_entity(EntityType::MText(Box::new(m))).unwrap();
    check_views(&doc, 0.0);
}

#[test]
fn dwg_axis_wins_and_the_parent_can_still_mirror_and_rotate() {
    let mut doc = CadDocument::new();
    let mut m = label(-1.0, 0.0);
    m.dwg_x_direction = Some(direction(30.0));
    let h = doc.add_entity(EntityType::MText(Box::new(m))).unwrap();
    doc.block_records
        .get_mut("*Model_Space")
        .unwrap()
        .entity_handles
        .retain(|&id| id != h);
    let mut block = BlockRecord::new("NOTE");
    block.entity_handles.push(h);
    doc.block_records.add(block).unwrap();
    let insert = Insert::new("NOTE", Vector3::new(100.0, 0.0, 0.0))
        .with_scale(-1.0, 1.0, 1.0)
        .with_rotation(45_f64.to_radians());
    doc.add_entity(EntityType::Insert(Box::new(insert))).unwrap();
    check_views(&doc, 180.0 - 30.0 + 45.0);
}

#[test]
fn ucs_votes_use_the_same_mtext_axis_as_the_bounds() {
    let mut doc = CadDocument::new();
    doc.header.model_space_ucs_x_axis = direction(170.0);
    for x in [0.0, 50.0, 100.0] {
        let mut m = label(-1.0, 0.0);
        m.dwg_x_direction = Some(direction(170.0));
        m.insertion_point.x = x;
        doc.add_entity(EntityType::MText(Box::new(m))).unwrap();
    }
    let entities: Vec<_> = doc.entities().collect();
    assert_angle(
        detect_ucs_deg(&doc, "Model", &entities, &build_layer_states(&doc)),
        170.0,
    );
}

#[test]
fn single_line_text_still_uses_ocs() {
    let mut doc = CadDocument::new();
    let mut t = Text::new();
    t.value = "TEXT".into();
    t.height = 5.0;
    t.rotation = 10_f64.to_radians();
    t.normal = Vector3::new(0.0, 0.0, -1.0);
    doc.add_entity(EntityType::Text(Box::new(t))).unwrap();
    let scene = scene_ir::build_normalized_scene(&doc, "Model", &[]).unwrap();
    let item = scene
        .entities
        .iter()
        .find(|e| e.text.as_deref() == Some("TEXT"))
        .unwrap();
    assert_angle(item.rotation_deg, 170.0);
}

#[test]
fn diff_compares_wcs_directions_and_detects_a_real_change() {
    let dir = tempfile::tempdir().unwrap();
    let write = |name: &str, z: i32, axis: &str| {
        let path = dir.path().join(name);
        let dxf = format!(
            "0\nSECTION\n2\nHEADER\n9\n$ACADVER\n1\nAC1027\n0\nENDSEC\n0\nSECTION\n2\nENTITIES\n\
             0\nMTEXT\n5\nA0\n100\nAcDbEntity\n8\n0\n100\nAcDbMText\n10\n5\n20\n30\n30\n0\n\
             40\n5\n41\n60\n71\n1\n1\nLABEL\n210\n0\n220\n0\n230\n{z}\n{axis}\n0\nENDSEC\n0\nEOF\n"
        );
        std::fs::write(&path, dxf).unwrap();
        path.to_str().unwrap().to_owned()
    };
    let v = direction(170.0);
    let axis = format!("11\n{}\n21\n{}\n31\n0", v.x, v.y);
    let reference = write("plus.dxf", 1, &axis);
    let compare = |file: &str| {
        topology::diff_impl_opts(&reference, file, "Model", false, None, None, None, false).unwrap()
    };
    for file in [
        write("minus.dxf", -1, &axis),
        write("angle.dxf", -1, "50\n10"),
    ] {
        let same = compare(&file);
        assert_eq!((same.unchanged, same.total_changes), (1, 0));
    }
    let changed = compare(&write("turned.dxf", 1, "50\n10"));
    assert_eq!(changed.modified, 1);
}
