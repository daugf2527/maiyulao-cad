use super::*;
use acadrust::{
    entities::{
        hatch::{BoundaryEdge, BoundaryPath, BoundaryPathFlags as Flags, LineEdge},
        Hatch,
    },
    Vector2,
};

fn chain(points: &[(f64, f64)]) -> (CadDocument, Vec<Handle>, Handle) {
    let mut doc = CadDocument::new();
    let mut p = BoundaryPath::with_flags(Flags::from_bits(
        Flags::EXTERNAL.bits() | Flags::NOT_CLOSED.bits(),
    ));
    let mut order = Vec::new();
    for (i, x) in points.windows(2).enumerate() {
        let [(a, b), (u, v)] = [x[i % 2], x[1 - i % 2]];
        let h = doc
            .add_entity(EntityType::Line(Line::from_coords(a, b, 0., u, v, 0.)))
            .unwrap();
        order.push(h);
        p.boundary_handles.push(h);
        p.add_edge(BoundaryEdge::Line(LineEdge {
            start: Vector2::new(a, b),
            end: Vector2::new(u, v),
        }));
    }
    p.boundary_handles.rotate_left(1);
    p.edges.rotate_right(1);
    let mut fill = Hatch::solid();
    fill.is_associative = true;
    fill.seed_points.push(Vector2::new(5., 5.));
    fill.add_path(p);
    let id = doc.add_entity(EntityType::Hatch(Box::new(fill))).unwrap();
    for &h in &order {
        doc.get_entity_mut(h)
            .unwrap()
            .common_mut()
            .reactors
            .push(id);
    }
    (doc, order, id)
}

fn repair(id: Handle, order: &[Handle]) -> Value {
    let names: Vec<_> = order.iter().map(|h| format!("{:X}", h.value())).collect();
    json!({"op":"repair_hatch","on_association":"repair","handle_hex":format!("{:X}",id.value()),"boundary_handles":names})
}

#[test]
fn repairs_one_declared_gap_preserving_the_native_line_direction() {
    let dir = tempfile::tempdir().unwrap();
    let (doc, order, id) = chain(&[(0., 0.), (10., 0.), (10., 10.), (0., 10.), (0., 1.)]);
    let src = dir.path().join("open.dwg");
    let out = dir.path().join("closed.dwg");
    DwgWriter::write_to_file(&src, &doc).unwrap();
    let original = DwgReader::from_file(&src).unwrap().read().unwrap();
    let op = repair(id, &order);
    let response = edit(&src, &out, json!([op])).unwrap();
    assert_eq!(response["associations_updated"], true);
    let read = DwgReader::from_file(&out).unwrap().read().unwrap();
    let Some(EntityType::Hatch(h)) = read.get_entity(id) else {
        panic!()
    };
    assert_eq!(h.paths[0].flags, Flags::EXTERNAL);
    assert_eq!(h.paths[0].boundary_handles, order);
    assert_eq!(h.seed_points, vec![Vector2::new(5., 5.)]);
    for &k in &order[..3] {
        assert_eq!(original.get_entity(k), read.get_entity(k));
    }
    let Some(EntityType::Line(l)) = read.get_entity(order[3]) else {
        panic!()
    };
    assert_eq!(l.start, Vector3::ZERO);
    assert_eq!(l.end, Vector3::new(0., 10., 0.));
    assert_eq!(l.common.reactors, vec![id]);
    let later = dir.path().join("again.dwg");
    assert!(edit(&out, &later, json!([op])).is_err());
    assert!(!later.exists());
    let mut movement = move_line(order[3], [1., 0.]);
    movement["on_association"] = json!("reconnect");
    edit(&out, &later, json!([movement])).unwrap();
}

#[test]
fn rejects_ambiguous_incomplete_or_implicit_repairs() {
    let dir = tempfile::tempdir().unwrap();
    let (doc, order, id) = chain(&[(0., 0.), (10., 0.), (10., 10.), (0., 10.), (0., 1.)]);
    let src = dir.path().join("open.dwg");
    let out = dir.path().join("bad.dwg");
    DwgWriter::write_to_file(&src, &doc).unwrap();
    let before = std::fs::read(&src).unwrap();
    let mut implicit = repair(id, &order);
    implicit.as_object_mut().unwrap().remove("on_association");
    let mut repeated = order.clone();
    repeated[3] = repeated[0];
    let mut wrong = order.clone();
    wrong.swap(1, 2);
    for op in [
        implicit,
        repair(id, &order[..3]),
        repair(id, &repeated),
        repair(id, &wrong),
        move_line(order[0], [0., 1.]),
    ] {
        assert!(edit(&src, &out, json!([op])).is_err());
        assert!(!out.exists());
        assert_eq!(std::fs::read(&src).unwrap(), before);
    }
}

#[test]
fn refuses_off_axis_retraction_self_intersection_and_flag_only() {
    let dir = tempfile::tempdir().unwrap();
    for (i, points) in [
        [(0., 0.), (10., 0.), (10., 10.), (0., 10.), (1., 1.)],
        [(0., 0.), (10., 0.), (10., 10.), (0., 10.), (0., -1.)],
        [(0., 0.), (10., 10.), (10., 0.), (0., 10.), (0., 1.)],
        [(0., 0.), (10., 0.), (10., 10.), (0., 10.), (0., 0.)],
    ]
    .into_iter()
    .enumerate()
    {
        let (doc, order, id) = chain(&points);
        let src = dir.path().join(format!("{i}.dwg"));
        let out = dir.path().join("bad.dwg");
        DwgWriter::write_to_file(&src, &doc).unwrap();
        assert!(edit(&src, &out, json!([repair(id, &order)])).is_err());
        assert!(!out.exists());
    }
}

#[test]
fn declared_extension_respects_the_endpoint_representation_interval() {
    let dir = tempfile::tempdir().unwrap();
    for (x, accepted) in [(1_f64.next_up(), true), (1_f64.next_up().next_up(), false)] {
        let (doc, order, id) = chain(&[(x, 0.), (10., 0.), (10., 10.), (1., 10.), (1., 1.)]);
        let src = dir.path().join(format!("input-{accepted}.dwg"));
        let out = dir.path().join(format!("output-{accepted}.dwg"));
        DwgWriter::write_to_file(&src, &doc).unwrap();
        let result = edit(&src, &out, json!([repair(id, &order)]));
        assert_eq!(result.is_ok(), accepted, "{result:?}");
        assert_eq!(out.exists(), accepted);
        if accepted {
            let read = DwgReader::from_file(&out).unwrap().read().unwrap();
            let Some(EntityType::Line(line)) = read.get_entity(order[3]) else {
                panic!()
            };
            assert_eq!(line.start, Vector3::new(x, 0., 0.));
        }
    }
}

#[test]
fn repair_refuses_seed_on_new_span_but_preserves_an_exterior_placeholder() {
    let dir = tempfile::tempdir().unwrap();
    for (x, accepted) in [(0., false), (-1., true)] {
        let (mut doc, order, id) = chain(&[(0., 0.), (10., 0.), (10., 10.), (0., 10.), (0., 1.)]);
        let Some(EntityType::Hatch(fill)) = doc.get_entity_mut(id) else {
            panic!()
        };
        fill.seed_points.push(Vector2::new(x, 0.5));
        let src = dir.path().join(format!("seed-{accepted}.dwg"));
        let out = dir.path().join(format!("result-{accepted}.dwg"));
        DwgWriter::write_to_file(&src, &doc).unwrap();
        let original = std::fs::read(&src).unwrap();
        let result = edit(&src, &out, json!([repair(id, &order)]));
        assert_eq!(result.is_ok(), accepted, "{result:?}");
        assert_eq!(out.exists(), accepted);
        assert_eq!(std::fs::read(&src).unwrap(), original);
        if accepted {
            let read = DwgReader::from_file(&out).unwrap().read().unwrap();
            let Some(EntityType::Hatch(h)) = read.get_entity(id) else {
                panic!()
            };
            assert_eq!(h.seed_points, [Vector2::new(5., 5.), Vector2::new(x, 0.5)]);
        }
    }
}
