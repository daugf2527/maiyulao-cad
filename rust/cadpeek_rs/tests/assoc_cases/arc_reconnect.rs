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
fn linked() -> (CadDocument, [Handle; 4], Handle) {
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
