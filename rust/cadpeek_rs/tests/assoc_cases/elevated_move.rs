use super::*;
use acadrust::{
    entities::{Arc, MText, Text, TextHorizontalAlignment},
    DxfVersion,
};

#[test]
fn repeat_xy_move_at_elevation_keeps_arc_angles_and_both_text_anchors() {
    let dir = tempfile::tempdir().unwrap();
    for version in [DxfVersion::AC1021, DxfVersion::AC1032] {
        let mut doc = CadDocument::with_version(version);
        let p = Vector3::new(31., 42., -17.25);
        let q = Vector3::new(41., 42., -17.25);
        let mut text = Text::with_value("detail", p);
        text.horizontal_alignment = TextHorizontalAlignment::Center;
        text.alignment_point = Some(q);
        text.rotation = 0.45;
        let mut note = MText::with_value("section", p);
        note.rotation = 0.65;
        let [arc, label, mt] = [
            EntityType::Arc(Arc::from_coords(p.x, p.y, p.z, 0.125, 5.2, 0.3)),
            EntityType::Text(Box::new(text)),
            EntityType::MText(Box::new(note)),
        ]
        .map(|e| doc.add_entity(e).unwrap());
        let mut src = dir.path().join(format!("{version:?}.dwg"));
        DwgWriter::write_to_file(&src, &doc).unwrap();
        let initial = DwgReader::from_file(&src).unwrap().read().unwrap();
        let EntityType::MText(original) = initial.get_entity(mt).unwrap() else {
            panic!()
        };
        for step in 0..4 {
            let out = dir.path().join(format!("{version:?}-{step}.dwg"));
            let sign = if step % 2 == 0 { 1. } else { -1. };
            let ops = [(arc, "ARC"), (label, "TEXT"), (mt, "MTEXT")].map(|(h, kind)| {
                json!({"op":"move","handle_hex":format!("{:X}",h.value()),"etype":kind,
                     "delta":[12.*sign,-7.*sign]})
            });
            edit(&src, &out, json!(ops)).unwrap();
            let saved = DwgReader::from_file(&out).unwrap().read().unwrap();
            let shift = if sign > 0. {
                Vector3::new(12., -7., 0.)
            } else {
                Vector3::ZERO
            };
            let EntityType::Arc(a) = saved.get_entity(arc).unwrap() else {
                panic!()
            };
            assert_eq!(a.center, p + shift);
            assert_eq!((a.radius, a.start_angle, a.end_angle), (0.125, 5.2, 0.3));
            let EntityType::Text(t) = saved.get_entity(label).unwrap() else {
                panic!()
            };
            assert_eq!(t.insertion_point, p + shift);
            assert_eq!(t.alignment_point, Some(q + shift));
            assert_eq!(t.rotation, 0.45);
            let EntityType::MText(m) = saved.get_entity(mt).unwrap() else {
                panic!()
            };
            assert_eq!(m.insertion_point, p + shift);
            assert_eq!(m.dwg_x_direction, original.dwg_x_direction);
            src = out;
        }
    }
}

#[test]
fn elevated_move_preserves_placement_and_operation_guards() {
    let dir = tempfile::tempdir().unwrap();
    let mut doc = CadDocument::new();
    let mut arc = Arc::from_coords(10., 15., 3., 2., 1., 2.);
    let id = doc.add_entity(EntityType::Arc(arc.clone())).unwrap();
    arc.normal = Vector3::UNIT_Y;
    let tilted = doc.add_entity(EntityType::Arc(arc)).unwrap();
    let src = dir.path().join("source.dwg");
    let out = dir.path().join("out.dwg");
    DwgWriter::write_to_file(&src, &doc).unwrap();
    let h = format!("{:X}", id.value());
    for op in [
        json!({"op":"move","handle_hex":format!("{:X}",tilted.value()),"etype":"ARC","delta":[1.,2.]}),
        json!({"op":"copy","handle_hex":h,"etype":"ARC","delta":[1.,2.]}),
        json!({"op":"delete","handle_hex":h,"etype":"ARC"}),
        json!({"op":"move","handle_hex":h,"etype":"TEXT","delta":[1.,2.]}),
        json!({"op":"move","handle_hex":h,"etype":"ARC","block":"B","delta":[1.,2.]}),
    ] {
        assert!(edit(&src, &out, json!([op])).is_err());
        assert!(!out.exists());
    }
    doc.layers.get_mut("0").unwrap().lock();
    let locked = dir.path().join("locked.dwg");
    DwgWriter::write_to_file(&locked, &doc).unwrap();
    let op = json!({"op":"move","handle_hex":h,"etype":"ARC","delta":[1.,2.]});
    assert!(edit(&locked, &out, json!([op]))
        .unwrap_err()
        .contains("locked"));
    assert!(!out.exists());
}
