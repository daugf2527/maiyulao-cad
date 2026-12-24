use super::*;
use acadrust::{
    entities::Arc,
    objects::{AssociativeData, ObjectType},
};
use std::f64::consts::{FRAC_PI_2, TAU};

fn fixture() -> (CadDocument, Handle, Handle, Handle) {
    let mut doc = CadDocument::new();
    let arc = Arc::from_center_radius_angles(Vector3::ZERO, 50., TAU - FRAC_PI_2, 0.7);
    let mut dim = DimensionAligned::new(arc.start_point(), arc.end_point());
    dim.set_offset(10.);
    dim.base.definition_point = dim.definition_point;
    let h = doc.add_entity(EntityType::Arc(arc)).unwrap();
    let label = doc
        .add_entity(EntityType::Dimension(Box::new(Dimension::Aligned(dim))))
        .unwrap();
    doc.build_dimension_block(label).unwrap();
    let id = doc
        .associate_dimension_point(label, 0, h, DimensionOsnap::Start)
        .unwrap();
    doc.associate_dimension_point(label, 1, h, DimensionOsnap::End)
        .unwrap();
    (doc, h, label, id)
}
fn key(h: Handle) -> String {
    format!("{:X}", h.value())
}
fn split(h: Handle, at: [f64; 2]) -> Value {
    json!([{"op":"break","handle_hex":key(h),"at":at,"on_association":"preserve"}])
}
fn join(a: Handle, b: Handle) -> Value {
    json!([{"op":"join","handles":[key(a),key(b)],"on_association":"preserve"}])
}
#[test]
fn split_arc_at_seam_and_restore_unwrapped_dimension_parameter() {
    let dir = tempfile::tempdir().unwrap();
    let (doc, a, label, id) = fixture();
    let src = dir.path().join("arc.dwg");
    let mid = dir.path().join("split.dwg");
    let end = dir.path().join("joined.dwg");
    DwgWriter::write_to_file(&src, &doc).unwrap();
    let orig = DwgReader::from_file(&src).unwrap().read().unwrap();
    edit(&src, &mid, split(a, [50., 0.])).unwrap();
    let saved = DwgReader::from_file(&mid).unwrap().read().unwrap();
    let ObjectType::Associative(obj) = saved.objects.get(&id).unwrap() else {
        panic!()
    };
    let AssociativeData::DimensionAssociation(data) = &obj.data else {
        panic!()
    };
    assert_eq!(data.references[0][0].xrefs, [a]);
    let b = data.references[1][0].xrefs[0];
    assert_ne!(b, a);
    assert_eq!(data.references[1][0].osnap_distance, 0.7);
    for h in [a, b] {
        let Some(EntityType::Arc(arc)) = saved.get_entity(h) else {
            panic!()
        };
        assert_eq!(arc.common.reactors, [id]);
        assert_eq!(arc.radius, 50.);
        assert_eq!(
            if h == a {
                arc.end_angle
            } else {
                arc.start_angle
            },
            0.
        );
    }
    edit(&mid, &end, join(a, b)).unwrap();
    let read = DwgReader::from_file(&end).unwrap().read().unwrap();
    assert!(read.get_entity(b).is_none());
    assert_eq!(read.objects.get(&id), orig.objects.get(&id));
    for h in [a, label] {
        assert_eq!(read.get_entity(h), orig.get_entity(h));
    }
}
#[test]
fn arc_rejects_off_curve_stale_snap_and_lost_junction_without_output() {
    let dir = tempfile::tempdir().unwrap();
    let (mut doc, a, _, id) = fixture();
    let src = dir.path().join("in.dwg");
    let out = dir.path().join("bad.dwg");
    let b = doc
        .add_entity(EntityType::Arc(Arc::from_center_radius_angles(
            Vector3::ZERO,
            50.,
            0.7,
            1.,
        )))
        .unwrap();
    DwgWriter::write_to_file(&src, &doc).unwrap();
    let before = std::fs::read(&src).unwrap();
    for ops in [split(a, [51., 0.]), split(a, [-50., 0.]), join(a, b)] {
        assert!(edit(&src, &out, ops).is_err());
        assert!(!out.exists());
    }
    assert_eq!(before, std::fs::read(&src).unwrap());
    let Some(ObjectType::Associative(obj)) = doc.objects.get_mut(&id) else {
        panic!()
    };
    let AssociativeData::DimensionAssociation(data) = &mut obj.data else {
        panic!()
    };
    data.references[1][0].osnap_distance = 0.7;
    let stale = dir.path().join("stale.dwg");
    DwgWriter::write_to_file(&stale, &doc).unwrap();
    assert!(edit(&stale, &out, split(a, [50., 0.])).is_err());
    assert!(!out.exists());
}

fn poly_fixture() -> (CadDocument, Handle, Handle, Handle) {
    use acadrust::{LwPolyline, Vector2};
    let mut doc = CadDocument::new();
    let mut poly = LwPolyline::new();
    poly.add_point(Vector2::ZERO);
    poly.add_point_with_bulge(Vector2::new(20., 0.), -1.);
    poly.add_point(Vector2::new(60., 0.));
    poly.add_point(Vector2::new(80., 0.));
    let a = doc.add_entity(EntityType::LwPolyline(poly)).unwrap();
    let mut dim = DimensionAligned::new(Vector3::new(20., 0., 0.), Vector3::new(60., 0., 0.));
    dim.set_offset(30.);
    dim.base.definition_point = dim.definition_point;
    let label = doc
        .add_entity(EntityType::Dimension(Box::new(Dimension::Aligned(dim))))
        .unwrap();
    doc.build_dimension_block(label).unwrap();
    let id = doc.associate_dimension_vertex(label, 0, a, 1).unwrap();
    doc.associate_dimension_vertex(label, 1, a, 2).unwrap();
    (doc, a, label, id)
}

fn vertices(doc: &CadDocument, h: Handle) -> &acadrust::LwPolyline {
    let Some(EntityType::LwPolyline(p)) = doc.get_entity(h) else {
        panic!()
    };
    p
}
fn anchors(doc: &CadDocument, id: Handle) -> [(Handle, i32); 2] {
    let Some(ObjectType::Associative(obj)) = doc.objects.get(&id) else {
        panic!()
    };
    let AssociativeData::DimensionAssociation(d) = &obj.data else {
        panic!()
    };
    [0, 1].map(|slot| {
        let r = &d.references[slot][0];
        assert_eq!(r.osnap_type, DimensionOsnap::End.osnap_type());
        assert_eq!(r.osnap_distance, 1.);
        (r.xrefs[0], r.main_gs_marker)
    })
}
#[test]
fn split_polyline_at_vertex_or_inside_span_preserves_both_dimension_anchors() {
    let dir = tempfile::tempdir().unwrap();
    let (doc, a, label, id) = poly_fixture();
    let src = dir.path().join("poly.dwg");
    DwgWriter::write_to_file(&src, &doc).unwrap();
    let orig = DwgReader::from_file(&src).unwrap().read().unwrap();
    for (i, at) in [[20., 0.], [40., 20.], [10., 0.], [70., 0.]]
        .into_iter()
        .enumerate()
    {
        let mid = dir.path().join(format!("mid{i}.dwg"));
        let out = dir.path().join(format!("out{i}.dwg"));
        edit(&src, &mid, split(a, at)).unwrap();
        let saved = DwgReader::from_file(&mid).unwrap().read().unwrap();
        let b = saved
            .entities()
            .find_map(|e| match e {
                EntityType::LwPolyline(p) if p.common.handle != a => Some(p.common.handle),
                _ => None,
            })
            .unwrap();
        let expected = match i {
            2 => [(b, 1), (b, 2)],
            3 => [(a, 1), (a, 2)],
            _ => [(a, 1), (b, 1)],
        };
        assert_eq!(anchors(&saved, id), expected);
        for h in [a, b] {
            assert_eq!(
                vertices(&saved, h).common.reactors.contains(&id),
                expected.iter().any(|p| p.0 == h)
            );
        }
        edit(&mid, &out, join(a, b)).unwrap();
        let read = DwgReader::from_file(&out).unwrap().read().unwrap();
        assert!(read.get_entity(b).is_none());
        assert_eq!(read.get_entity(label), orig.get_entity(label));
        let p = vertices(&read, a);
        assert_eq!(p.common.reactors, [id]);
        assert_eq!(p.vertices.len(), if i == 0 { 4 } else { 5 });
        assert_eq!(
            anchors(&read, id),
            match i {
                1 => [(a, 1), (a, 3)],
                2 => [(a, 2), (a, 3)],
                _ => [(a, 1), (a, 2)],
            }
        );
        if i == 0 {
            assert_eq!(read.get_entity(a), orig.get_entity(a));
            assert_eq!(read.objects.get(&id), orig.objects.get(&id));
        }
        if i == 1 {
            for v in &p.vertices[1..3] {
                assert_eq!(v.bulge, -std::f64::consts::FRAC_PI_8.tan());
            }
        }
    }
}

#[test]
fn polyline_preserve_rejects_stale_markers_and_ambiguous_or_off_path_cuts() {
    let dir = tempfile::tempdir().unwrap();
    for i in 0..6 {
        let (mut doc, a, _, id) = poly_fixture();
        let Some(ObjectType::Associative(obj)) = doc.objects.get_mut(&id) else {
            panic!()
        };
        let AssociativeData::DimensionAssociation(d) = &mut obj.data else {
            panic!()
        };
        let r = &mut d.references[1][0];
        let at = match i {
            0 => {
                r.main_gs_marker = 3;
                [20., 0.]
            }
            1 => {
                r.main_gs_marker = 0;
                [20., 0.]
            }
            2 => {
                r.osnap_distance = 0.;
                [20., 0.]
            }
            3 => [40., 0.],
            4 => [10., 1.],
            _ => {
                let Some(EntityType::LwPolyline(p)) = doc.get_entity_mut(a) else {
                    panic!()
                };
                p.add_point(acadrust::Vector2::new(10., 0.));
                [10., 0.]
            }
        };
        let src = dir.path().join(format!("poly{i}.dwg"));
        let out = dir.path().join("bad.dwg");
        DwgWriter::write_to_file(&src, &doc).unwrap();
        let bytes = std::fs::read(&src).unwrap();
        assert!(edit(&src, &out, split(a, at)).is_err(), "{i}");
        assert!(!out.exists());
        assert_eq!(std::fs::read(src).unwrap(), bytes);
    }
}

#[test]
fn joining_two_polylines_keeps_a_dimension_on_the_second_start() {
    use acadrust::{LwPolyline, Vector2};
    let (mut doc, b, label, id) = poly_fixture();
    let Some(EntityType::LwPolyline(poly)) = doc.get_entity_mut(b) else {
        panic!()
    };
    poly.vertices.remove(0);
    doc.associate_dimension_vertex(label, 0, b, 0).unwrap();
    doc.associate_dimension_vertex(label, 1, b, 1).unwrap();
    let mut head = LwPolyline::new();
    head.add_point(Vector2::ZERO);
    head.add_point(Vector2::new(20., 0.));
    let a = doc.add_entity(EntityType::LwPolyline(head)).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("head.dwg");
    let out = dir.path().join("joined.dwg");
    DwgWriter::write_to_file(&src, &doc).unwrap();
    edit(&src, &out, join(a, b)).unwrap();
    let read = DwgReader::from_file(&out).unwrap().read().unwrap();
    assert_eq!(anchors(&read, id), [(a, 1), (a, 2)]);
    assert_eq!(vertices(&read, a).vertices[1].bulge, -1.);
    assert_eq!(vertices(&read, a).common.reactors, [id]);
    assert!(read.get_entity(b).is_none());
}

#[test]
fn reject_loss_of_native_polyline_attributes() {
    let dir = tempfile::tempdir().unwrap();
    for i in 0..6 {
        let (mut doc, a, _, _) = poly_fixture();
        let Some(EntityType::LwPolyline(p)) = doc.get_entity_mut(a) else {
            panic!()
        };
        match i {
            0 => p.is_closed = true,
            1 => p.constant_width = 1.,
            2 => p.vertices[1].vertex_id = 2,
            3 => p.vertices[1].start_width = 1.,
            4 => p.vertices[3].bulge = 1.,
            _ => p.plinegen = true,
        }
        let src = dir.path().join(format!("attributes{i}.dwg"));
        let out = dir.path().join("bad.dwg");
        DwgWriter::write_to_file(&src, &doc).unwrap();
        assert!(edit(&src, &out, split(a, [20., 0.])).is_err(), "{i}");
        assert!(!out.exists());
    }
}
