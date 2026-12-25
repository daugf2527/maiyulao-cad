use super::*;
use acadrust::{
    entities::{
        hatch::{BoundaryEdge, BoundaryPath, CircularArcEdge, LineEdge},
        Arc, Hatch,
    },
    Vector2,
};
use std::f64::consts::{PI, TAU};

// A concave semicircle. A moved base can cross the arc while remaining
// well below its chord. LINE directions and source order are independent.
pub(super) fn linked() -> (CadDocument, [Handle; 4], Handle) {
    let mut d = CadDocument::new();
    let mut path = BoundaryPath::external();
    for (x, y, u, v) in [(10., 0., 0., 0.), (0., 0., 0., 10.), (10., 10., 10., 0.)] {
        let h = d
            .add_entity(EntityType::Line(Line::from_coords(u, v, 0., x, y, 0.)))
            .unwrap();
        path.boundary_handles.push(h);
        path.add_edge(BoundaryEdge::Line(LineEdge {
            start: Vector2::new(x, y),
            end: Vector2::new(u, v),
        }));
    }
    let arc = d
        .add_entity(EntityType::Arc(Arc::from_coords(5., 10., 0., 5., PI, 0.)))
        .unwrap();
    path.boundary_handles.push(arc);
    path.edges.insert(
        2,
        BoundaryEdge::CircularArc(CircularArcEdge {
            center: Vector2::new(5., 10.),
            radius: 5.,
            start_angle: PI,
            end_angle: TAU,
            counter_clockwise: true,
        }),
    );
    let ids: [Handle; 4] = path.boundary_handles.clone().try_into().unwrap();
    path.boundary_handles.rotate_left(1);
    let mut fill = Hatch::solid();
    fill.is_associative = true;
    fill.paths.push(path);
    fill.seed_points.push(Vector2::new(-4., -4.));
    let hatch = d.add_entity(EntityType::Hatch(Box::new(fill))).unwrap();
    for h in ids {
        d.get_entity_mut(h)
            .unwrap()
            .common_mut()
            .reactors
            .push(hatch);
    }
    (d, ids, hatch)
}
fn request(id: Handle, dy: f64) -> Value {
    let mut op = move_line(id, [0., dy]);
    op["on_association"] = json!("reconnect");
    json!([op])
}

#[test]
fn arc_support_survives_reconnect_reopen_and_inverse() {
    let (d, ids, hatch) = linked();
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("in.dwg");
    let out = dir.path().join("out.dwg");
    let back = dir.path().join("back.dwg");
    DwgWriter::write_to_file(&src, &d).unwrap();
    let original = DwgReader::from_file(&src).unwrap().read().unwrap();
    edit(&src, &out, request(ids[0], 2.)).unwrap();
    let saved = DwgReader::from_file(&out).unwrap().read().unwrap();
    assert_eq!(saved.get_entity(ids[3]), original.get_entity(ids[3]));
    let EntityType::Hatch(old) = original.get_entity(hatch).unwrap() else {
        panic!()
    };
    let EntityType::Hatch(fill) = saved.get_entity(hatch).unwrap() else {
        panic!()
    };
    assert!(fill.is_associative);
    assert_eq!(old.seed_points, fill.seed_points);
    assert_eq!(old.paths[0].edges[2], fill.paths[0].edges[2]);
    assert_eq!(
        old.paths[0].boundary_handles,
        fill.paths[0].boundary_handles
    );
    let EntityType::Line(l) = saved.get_entity(ids[0]).unwrap() else {
        panic!()
    };
    assert_eq!(l.start, Vector3::new(0., 2., 0.));
    assert_eq!(l.end, Vector3::new(10., 2., 0.));
    edit(&out, &back, request(ids[0], -2.)).unwrap();
    let restored = DwgReader::from_file(&back).unwrap().read().unwrap();
    for id in ids.into_iter().chain([hatch]) {
        assert_eq!(original.get_entity(id), restored.get_entity(id));
    }
}

#[test]
fn arc_contact_stale_radius_seed_loss_and_moving_an_arc_neighbour_are_atomic() {
    let dir = tempfile::tempdir().unwrap();
    for (kind, index, dy) in [
        ("cross", 0, 6.),
        ("tangent", 0, 5.),
        ("seed", 0, 2.),
        ("stale", 0, 2.),
        ("adjacent", 1, 2.),
    ] {
        let (mut d, ids, hatch) = linked();
        let EntityType::Hatch(fill) = d.get_entity_mut(hatch).unwrap() else {
            panic!()
        };
        if kind == "seed" {
            fill.seed_points[0] = Vector2::new(4., 1.);
        }
        if kind == "stale" {
            let BoundaryEdge::CircularArc(a) = &mut fill.paths[0].edges[2] else {
                panic!()
            };
            a.radius = a.radius.next_up();
        }
        let src = dir.path().join(format!("{kind}.dwg"));
        let out = dir.path().join("unsafe.dwg");
        DwgWriter::write_to_file(&src, &d).unwrap();
        let raw = std::fs::read(&src).unwrap();
        let mut op = request(ids[index], dy);
        if kind == "adjacent" {
            op[0]["delta"] = json!([2., 0.]);
        }
        assert!(edit(&src, &out, op).is_err(), "{kind}");
        assert!(!out.exists());
        assert_eq!(raw, std::fs::read(&src).unwrap());
    }
}

// A major arc above two vertical walls. The same supports can be traversed
// either way. The cap can also consist of two consecutive tangent arcs.
fn cap(clockwise: bool, divided: bool) -> (CadDocument, [Handle; 4], Handle) {
    use std::f64::consts::{FRAC_PI_2, FRAC_PI_4};
    let (mut doc, ids, hatch) = linked();
    let radius = 5_f64.hypot(5.);
    let start = TAU - FRAC_PI_4;
    let end = PI + FRAC_PI_4;
    let middle = FRAC_PI_2;
    let make_arc = |a, b| Arc::from_coords(5., 15., 0., radius, a, b);
    let second = divided.then(|| {
        let h = doc
            .add_entity(EntityType::Arc(make_arc(middle, end)))
            .unwrap();
        doc.get_entity_mut(h)
            .unwrap()
            .common_mut()
            .reactors
            .push(hatch);
        h
    });
    let Some(EntityType::Arc(arc)) = doc.get_entity_mut(ids[3]) else {
        panic!()
    };
    let common = arc.common.clone();
    *arc = make_arc(start, if divided { middle } else { end });
    arc.common = common;
    let Some(EntityType::Hatch(fill)) = doc.get_entity_mut(hatch) else {
        panic!()
    };
    fill.seed_points[0] = Vector2::new(5., 15.);
    let path = &mut fill.paths[0];
    let edge = |a, b| {
        BoundaryEdge::CircularArc(CircularArcEdge {
            center: Vector2::new(5., 15.),
            radius,
            start_angle: if clockwise { TAU - b } else { a },
            end_angle: if clockwise { TAU - a } else { b },
            counter_clockwise: !clockwise,
        })
    };
    if let Some(h) = second {
        path.boundary_handles.push(h);
        path.edges[2] = edge(middle, end);
        path.edges.insert(3, edge(start, middle));
    } else {
        path.edges[2] = edge(start, end);
    }
    if !clockwise {
        path.edges.reverse();
        for edge in &mut path.edges {
            if let BoundaryEdge::Line(l) = edge {
                std::mem::swap(&mut l.start, &mut l.end);
            }
        }
    }
    (doc, ids, hatch)
}

#[test]
fn keep_major_or_tangent_pair_in_either_winding() {
    let dir = tempfile::tempdir().unwrap();
    for (i, (cw, divided)) in [(false, false), (true, false), (true, true), (false, true)]
        .into_iter()
        .enumerate()
    {
        let (d, ids, hatch) = cap(cw, divided);
        let src = dir.path().join(format!("in{i}.dwg"));
        let out = dir.path().join(format!("out{i}.dwg"));
        let back = dir.path().join(format!("back{i}.dwg"));
        DwgWriter::write_to_file(&src, &d).unwrap();
        let original = DwgReader::from_file(&src).unwrap().read().unwrap();
        edit(&src, &out, request(ids[0], 2.)).unwrap();
        let saved = DwgReader::from_file(&out).unwrap().read().unwrap();
        let fill = |doc: &CadDocument| {
            let Some(EntityType::Hatch(h)) = doc.get_entity(hatch) else {
                panic!()
            };
            h.clone()
        };
        let old = fill(&original);
        let new = fill(&saved);
        assert!(new.is_associative);
        assert_eq!(old.seed_points, new.seed_points);
        assert_eq!(old.paths[0].boundary_handles, new.paths[0].boundary_handles);
        for (a, b) in old.paths[0].edges.iter().zip(&new.paths[0].edges) {
            if matches!(a, BoundaryEdge::CircularArc(_)) {
                assert_eq!(a, b);
            }
        }
        edit(&out, &back, request(ids[0], -2.)).unwrap();
        let restored = DwgReader::from_file(&back).unwrap().read().unwrap();
        for &h in old.paths[0].boundary_handles.iter().chain([&hatch]) {
            assert_eq!(original.get_entity(h), restored.get_entity(h));
            if matches!(original.get_entity(h), Some(EntityType::Arc(_))) {
                assert_eq!(original.get_entity(h), saved.get_entity(h));
            }
        }
    }
}

#[test]
fn clockwise_cap_refuses_stale_angles_direction_and_seed_loss() {
    let dir = tempfile::tempdir().unwrap();
    for i in 0..4 {
        let (mut d, ids, hatch) = cap(true, false);
        let Some(EntityType::Hatch(fill)) = d.get_entity_mut(hatch) else {
            panic!()
        };
        let BoundaryEdge::CircularArc(a) = &mut fill.paths[0].edges[2] else {
            panic!()
        };
        match i {
            0 => a.counter_clockwise = true,
            1 => a.start_angle = a.start_angle.next_up(),
            2 => fill.seed_points[0] = Vector2::new(5., 1.),
            _ => std::mem::swap(&mut a.start_angle, &mut a.end_angle),
        }
        let src = dir.path().join(format!("bad{i}.dwg"));
        let out = dir.path().join("unsafe.dwg");
        DwgWriter::write_to_file(&src, &d).unwrap();
        let original = std::fs::read(&src).unwrap();
        assert!(edit(&src, &out, request(ids[0], 2.)).is_err(), "{i}");
        assert!(!out.exists());
        assert_eq!(original, std::fs::read(src).unwrap());
    }
}

fn side(h: Handle, dx: f64) -> Value {
    let mut ops = request(h, 0.);
    ops[0]["delta"] = json!([dx, 0.]);
    ops
}

#[test]
fn transverse_arc_neighbour_keeps_circle_and_opposite_endpoint_after_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let mut reference = None;
    for (i, (cw, divided, index, dx)) in [
        (false, false, 1, 1.),
        (true, false, 2, -1.),
        (false, true, 2, 1.),
        (true, true, 1, -1.),
        (true, false, 1, 1.),
    ]
    .into_iter()
    .enumerate()
    {
        let (d, ids, hatch) = cap(cw, divided);
        let src = dir.path().join(format!("in{i}.dwg"));
        let out = dir.path().join(format!("out{i}.dwg"));
        let back = dir.path().join(format!("back{i}.dwg"));
        DwgWriter::write_to_file(&src, &d).unwrap();
        let original = DwgReader::from_file(&src).unwrap().read().unwrap();
        edit(&src, &out, side(ids[index], dx)).unwrap();
        let saved = DwgReader::from_file(&out).unwrap().read().unwrap();
        let Some(EntityType::Line(wall)) = saved.get_entity(ids[index]) else {
            panic!()
        };
        let x = if index == 1 { dx } else { 10. + dx };
        assert_eq!((wall.start.x, wall.end.x), (x, x));
        let y = wall.start.y.max(wall.end.y);
        assert!(y < 15. && y > 0.);
        let mut changed = 0;
        for e in original.entities() {
            let EntityType::Arc(a) = e else { continue };
            let Some(EntityType::Arc(b)) = saved.get_entity(a.common.handle) else {
                panic!()
            };
            if a == b {
                continue;
            }
            changed += 1;
            assert_eq!(a.center, b.center);
            assert_eq!(a.radius, b.radius);
            assert_eq!(a.common.reactors, b.common.reactors);
            let joint = if index == 1 {
                assert_eq!(a.start_angle, b.start_angle);
                b.end_point()
            } else {
                assert_eq!(a.end_angle, b.end_angle);
                b.start_point()
            };
            assert!((joint.x - x).hypot(joint.y - y) <= 128. * f64::EPSILON * a.radius);
        }
        assert_eq!(changed, 1);
        edit(&out, &back, side(ids[index], -dx)).unwrap();
        let restored = DwgReader::from_file(&back).unwrap().read().unwrap();
        let Some(EntityType::Hatch(h)) = restored.get_entity(hatch) else {
            panic!()
        };
        assert!(h.is_associative);
        assert_eq!(h.seed_points, [Vector2::new(5., 15.)]);
        let Some(EntityType::Line(l)) = restored.get_entity(ids[index]) else {
            panic!()
        };
        assert_eq!(l.start.x, x - dx);
        if index == 1 && !divided {
            let positions = (wall.start, wall.end, l.start, l.end);
            assert_eq!(*reference.get_or_insert(positions), positions);
        }
        assert!((l.start.y.max(l.end.y) - 10.).abs() <= 128. * f64::EPSILON * 10.);
    }
}

#[test]
fn lost_or_tangent_arc_intersections_are_atomic() {
    let dir = tempfile::tempdir().unwrap();
    let (doc, ids, _) = cap(true, false);
    let src = dir.path().join("cap.dwg");
    DwgWriter::write_to_file(&src, &doc).unwrap();
    let bytes = std::fs::read(&src).unwrap();
    for dx in [-3., 5. - 5_f64.hypot(5.), 10.] {
        let out = dir.path().join("bad.dwg");
        assert!(edit(&src, &out, side(ids[1], dx)).is_err());
        assert!(!out.exists());
        assert_eq!(bytes, std::fs::read(&src).unwrap());
    }
}
