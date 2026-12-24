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
