use super::*;
#[path = "frozen.rs"]
mod frozen;
#[path = "frozen_endpoint.rs"]
mod frozen_endpoint;
use acadrust::{
    entities::{
        hatch::{BoundaryEdge, BoundaryPath, LineEdge},
        Hatch,
    },
    objects::{AssociativeData, ObjectType},
    Vector2,
};

fn split(h: Handle) -> Value {
    json!({"op":"break","on_association":"preserve","handle_hex":format!("{:X}",h.value()),"at":[40.,0.]})
}
fn join(a: Handle, b: Handle) -> Value {
    json!({"op":"join","on_association":"preserve","handles":[format!("{:X}",a.value()),format!("{:X}",b.value())]})
}
fn half(d: &CadDocument, src: Handle) -> Handle {
    d.entities()
        .find_map(|e| match e {
            EntityType::Line(l)
                if l.start == Vector3::new(40., 0., 0.) && l.common.handle != src =>
            {
                Some(l.common.handle)
            }
            _ => None,
        })
        .unwrap()
}
pub(super) fn rectangle() -> (CadDocument, Handle, Handle) {
    let mut d = CadDocument::new();
    let mut p = BoundaryPath::external();
    for (x, y, u, v) in [
        (0., 0., 100., 0.),
        (100., 0., 100., 50.),
        (100., 50., 0., 50.),
        (0., 50., 0., 0.),
    ] {
        let h = d
            .add_entity(EntityType::Line(Line::from_coords(x, y, 0., u, v, 0.)))
            .unwrap();
        p.add_edge(BoundaryEdge::Line(LineEdge {
            start: Vector2::new(x, y),
            end: Vector2::new(u, v),
        }));
        p.boundary_handles.push(h);
    }
    let src = p.boundary_handles[0];
    p.boundary_handles.rotate_left(1);
    let mut fill = Hatch::solid();
    fill.is_associative = true;
    fill.seed_points.push(Vector2::new(20., 20.));
    let supports = p.boundary_handles.clone();
    fill.paths = vec![p];
    let h = d.add_entity(EntityType::Hatch(Box::new(fill))).unwrap();
    for s in supports {
        d.get_entity_mut(s).unwrap().common_mut().reactors.push(h);
    }
    (d, src, h)
}
#[test]
fn split_save_join_restores_hatch_and_retires_only_the_child() {
    let dir = tempfile::tempdir().unwrap();
    let (d, a, h) = rectangle();
    let src = dir.path().join("in.dwg");
    let mid = dir.path().join("mid.dwg");
    let end = dir.path().join("end.dwg");
    DwgWriter::write_to_file(&src, &d).unwrap();
    let orig = DwgReader::from_file(&src).unwrap().read().unwrap();
    let mut op = split(a);
    op["id"] = json!("parts");
    let version = _rust_core::scene_ir::drawing_snapshot_version(&src).unwrap();
    let mut tx = json!({"snapshot_version":version,"operations":[op],
        "expected_changes":{"modified":[format!("{:X}",a.value())],"added":["parts.1"]}});
    let submit = |spec: &Value| {
        _rust_core::drawing::edit(src.to_str().unwrap(), spec, mid.to_str().unwrap())
    };
    assert!(submit(&tx).is_err());
    assert!(!mid.exists());
    tx["expected_changes"]["modified"] =
        json!([format!("{:X}", a.value()), format!("{:X}", h.value())]);
    let res = submit(&tx).unwrap();
    assert_eq!(res["associations_updated"], true);
    let saved = DwgReader::from_file(&mid).unwrap().read().unwrap();
    let b = half(&saved, a);
    let EntityType::Hatch(f) = saved.get_entity(h).unwrap() else {
        panic!()
    };
    assert_eq!(f.paths[0].edges.len(), 5);
    for id in [a, b] {
        assert!(f.paths[0].boundary_handles.contains(&id));
        assert_eq!(saved.get_entity(id).unwrap().common().reactors, vec![h]);
    }
    edit(&mid, &end, json!([join(a, b)])).unwrap();
    let read = DwgReader::from_file(&end).unwrap().read().unwrap();
    assert!(read.get_entity(b).is_none());
    assert_eq!(read.get_entity(a), orig.get_entity(a));
    assert_eq!(read.get_entity(h), orig.get_entity(h));
}

#[test]
fn dimension_end_moves_to_the_new_line_and_survives_another_edit() {
    let dir = tempfile::tempdir().unwrap();
    let (d, a, label) = pair();
    let src = dir.path().join("in.dwg");
    let mid = dir.path().join("mid.dwg");
    let end = dir.path().join("end.dwg");
    DwgWriter::write_to_file(&src, &d).unwrap();
    edit(&src, &mid, json!([split(a)])).unwrap();
    let saved = DwgReader::from_file(&mid).unwrap().read().unwrap();
    let b = half(&saved, a);
    let id = saved.get_entity(a).unwrap().common().reactors[0];
    let ObjectType::Associative(obj) = saved.objects.get(&id).unwrap() else {
        panic!()
    };
    let AssociativeData::DimensionAssociation(data) = &obj.data else {
        panic!()
    };
    assert_eq!(data.references[0][0].xrefs, vec![a]);
    assert_eq!(data.references[1][0].xrefs, vec![b]);
    assert_eq!(saved.get_entity(b).unwrap().common().reactors, vec![id]);
    let shifted = dir.path().join("shifted.dwg");
    edit(&mid, &shifted, json!([move_line(b, [5., 0.])])).unwrap();
    let next = DwgReader::from_file(&shifted).unwrap().read().unwrap();
    let EntityType::Dimension(dim) = next.get_entity(label).unwrap() else {
        panic!()
    };
    assert_eq!(dim.measurement(), 105.);
    edit(&mid, &end, json!([join(a, b)])).unwrap();
    let read = DwgReader::from_file(&end).unwrap().read().unwrap();
    let orig = DwgReader::from_file(&src).unwrap().read().unwrap();
    assert_eq!(read.objects.get(&id), orig.objects.get(&id));
    assert!(read.get_entity(b).is_none());
}

#[test]
fn refuses_loss_of_support_or_dimensioned_junction() {
    let dir = tempfile::tempdir().unwrap();
    let (mut d, a, _) = pair();
    let b = d
        .add_entity(EntityType::Line(Line::from_coords(
            100., 0., 0., 110., 0., 0.,
        )))
        .unwrap();
    let src = dir.path().join("in.dwg");
    let out = dir.path().join("bad.dwg");
    DwgWriter::write_to_file(&src, &d).unwrap();
    let mut gap = split(a);
    gap["to"] = json!([60., 0.]);
    let mut off = split(a);
    off["at"] = json!([40., 1.]);
    let mut plain = split(a);
    plain.as_object_mut().unwrap().remove("on_association");
    for ops in [
        json!([gap]),
        json!([off]),
        json!([plain]),
        json!([split(a), split(a)]),
        json!([join(a, b)]),
    ] {
        assert!(edit(&src, &out, ops).is_err());
        assert!(!out.exists());
    }
}

#[test]
fn adjacent_endpoint_rounding_is_preserved_but_a_gap_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    for (x, ok) in [
        (100_f64.next_up(), true),
        (100_f64.next_up().next_up(), false),
    ] {
        let (mut d, a, h) = rectangle();
        let EntityType::Hatch(fill) = d.get_entity_mut(h).unwrap() else {
            panic!()
        };
        let other = fill.paths[0].boundary_handles[0];
        let BoundaryEdge::Line(edge) = &mut fill.paths[0].edges[1] else {
            panic!()
        };
        edge.start.x = x;
        let EntityType::Line(line) = d.get_entity_mut(other).unwrap() else {
            panic!()
        };
        line.start.x = x;
        let src = dir.path().join(format!("in{ok}.dwg"));
        let mid = dir.path().join(format!("mid{ok}.dwg"));
        DwgWriter::write_to_file(&src, &d).unwrap();
        let result = edit(&src, &mid, json!([split(a)]));
        assert_eq!(result.is_ok(), ok, "{result:?}");
        assert_eq!(mid.exists(), ok);
        if ok {
            let saved = DwgReader::from_file(&mid).unwrap().read().unwrap();
            let EntityType::Hatch(fill) = saved.get_entity(h).unwrap() else {
                panic!()
            };
            let BoundaryEdge::Line(edge) = &fill.paths[0].edges[2] else {
                panic!()
            };
            assert_eq!(edge.start.x, x);
            let back = dir.path().join("back.dwg");
            edit(&mid, &back, json!([join(a, half(&saved, a))])).unwrap();
            let restored = DwgReader::from_file(&back).unwrap().read().unwrap();
            let orig = DwgReader::from_file(&src).unwrap().read().unwrap();
            assert_eq!(orig.get_entity(h), restored.get_entity(h));
        }
    }
}

#[test]
fn shared_line_relinks_hatch_and_dimension_in_one_transaction() {
    let dir = tempfile::tempdir().unwrap();
    let (mut d, a, h) = rectangle();
    let mut dim = DimensionAligned::new(Vector3::ZERO, Vector3::new(100., 0., 0.));
    dim.set_offset(10.);
    dim.base.definition_point = dim.definition_point;
    let label = d
        .add_entity(EntityType::Dimension(Box::new(Dimension::Aligned(dim))))
        .unwrap();
    d.build_dimension_block(label).unwrap();
    let id = d
        .associate_dimension_point(label, 0, a, DimensionOsnap::Start)
        .unwrap();
    d.associate_dimension_point(label, 1, a, DimensionOsnap::End)
        .unwrap();
    let src = dir.path().join("both.dwg");
    let mid = dir.path().join("split.dwg");
    let end = dir.path().join("join.dwg");
    DwgWriter::write_to_file(&src, &d).unwrap();
    edit(&src, &mid, json!([split(a)])).unwrap();
    let saved = DwgReader::from_file(&mid).unwrap().read().unwrap();
    let b = half(&saved, a);
    for line in [a, b] {
        assert_eq!(
            saved.get_entity(line).unwrap().common().reactors,
            vec![h, id]
        );
    }
    edit(&mid, &end, json!([join(a, b)])).unwrap();
    let read = DwgReader::from_file(&end).unwrap().read().unwrap();
    let orig = DwgReader::from_file(&src).unwrap().read().unwrap();
    assert_eq!(read.objects.get(&id), orig.objects.get(&id));
    for item in [a, h, label] {
        assert_eq!(read.get_entity(item), orig.get_entity(item));
    }
}

#[test]
fn modified_solid_arrow_cannot_be_replaced_by_a_default_one() {
    let dir = tempfile::tempdir().unwrap();
    let (d, a, label) = pair();
    let src = dir.path().join("in.dwg");
    let mid = dir.path().join("split.dwg");
    let stale = dir.path().join("custom.dwg");
    let rejected = dir.path().join("out.dwg");
    DwgWriter::write_to_file(&src, &d).unwrap();
    edit(&src, &mid, json!([split(a)])).unwrap();
    let mut saved = DwgReader::from_file(&mid).unwrap().read().unwrap();
    let b = half(&saved, a);
    let EntityType::Dimension(dim) = saved.get_entity(label).unwrap() else {
        panic!()
    };
    let arrow = *saved
        .block_records
        .get(&dim.base().block_name)
        .unwrap()
        .entity_handles
        .iter()
        .find(|&&h| matches!(saved.get_entity(h), Some(EntityType::Solid(_))))
        .unwrap();
    let EntityType::Solid(s) = saved.get_entity_mut(arrow).unwrap() else {
        panic!()
    };
    s.first_corner.y += 1.;
    s.common.raw_record = None;
    DwgWriter::write_to_file(&stale, &saved).unwrap();
    let err = edit(&stale, &rejected, json!([move_line(b, [5., 0.])])).unwrap_err();
    assert!(err.contains("stale closed-arrow graphic"), "{err}");
    assert!(!rejected.exists());
}
