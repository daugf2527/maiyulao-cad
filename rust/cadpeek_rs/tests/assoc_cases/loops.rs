use super::*;
use acadrust::{
    entities::{
        hatch::{BoundaryEdge, BoundaryPath, BoundaryPathFlags, CircularArcEdge, LineEdge},
        Circle, Hatch,
    },
    Vector2,
};

fn link(d: &mut CadDocument, paths: Vec<BoundaryPath>, seeds: Vec<Vector2>) -> Handle {
    let mut hatch = Hatch::solid();
    hatch.is_associative = true;
    let handles: std::collections::BTreeSet<_> = paths
        .iter()
        .flat_map(|p| p.boundary_handles.iter().copied())
        .collect();
    hatch.paths = paths;
    hatch.seed_points = seeds;
    let h = d.add_entity(EntityType::Hatch(Box::new(hatch))).unwrap();
    for b in handles {
        d.get_entity_mut(b).unwrap().common_mut().reactors.push(h);
    }
    h
}

#[test]
fn shared_circle_preserves_both_annuli_and_refuses_contact_or_escape() {
    let dir = tempfile::tempdir().unwrap();
    let mut d = CadDocument::new();
    let x = 1e7;
    let paths = [4., 8., 16.].map(|r| {
        let h = d
            .add_entity(EntityType::Circle(Circle::from_coords(x, x, 0., r)))
            .unwrap();
        let mut p = BoundaryPath::new();
        p.add_edge(BoundaryEdge::CircularArc(CircularArcEdge {
            center: Vector2::new(x, x),
            radius: r,
            start_angle: 0.,
            end_angle: std::f64::consts::TAU,
            counter_clockwise: true,
        }));
        p.boundary_handles.push(h);
        p
    });
    let circle = paths[1].boundary_handles[0];
    let hatches = [1, 2].map(|i| {
        let mut outer = paths[i].clone();
        outer.flags = BoundaryPathFlags::EXTERNAL;
        link(
            &mut d,
            vec![outer, paths[i - 1].clone()],
            vec![Vector2::new(x, x + 6.)],
        )
    });
    let src = dir.path().join("in.dwg");
    let out = dir.path().join("out.dwg");
    DwgWriter::write_to_file(&src, &d).unwrap();
    let shift = |dx: f64| json!([{"op":"move","handle_hex":format!("{:X}",circle.value()),"etype":"CIRCLE","delta":[dx,0.]}]);
    for dx in [4., 5., 30.] {
        assert!(edit(&src, &out, shift(dx)).is_err());
        assert!(!out.exists());
    }
    edit(&src, &out, shift(1.)).unwrap();
    let saved = DwgReader::from_file(&out).unwrap().read().unwrap();
    for (i, h) in hatches.into_iter().enumerate() {
        let EntityType::Hatch(fill) = saved.get_entity(h).unwrap() else {
            panic!()
        };
        assert!(fill.is_associative);
        assert_eq!(fill.paths.len(), 2);
        assert_eq!(fill.paths[i].boundary_handles, vec![circle]);
        for (j, path) in fill.paths.iter().enumerate() {
            let [BoundaryEdge::CircularArc(a)] = path.edges.as_slice() else {
                panic!()
            };
            assert_eq!(a.center.x, if i == j { x + 1. } else { x });
        }
    }
}

#[test]
fn unordered_line_edges_keep_a_sloping_triangle_closed_across_edits() {
    let dir = tempfile::tempdir().unwrap();
    let mut d = CadDocument::new();
    let [base, left, right] =
        [(-5., 0., 15., 0.), (0., 0., 5., 10.), (10., 0., 5., 10.)].map(|(x, y, u, v)| {
            d.add_entity(EntityType::Line(Line::from_coords(x, y, 0., u, v, 0.)))
                .unwrap()
        });
    let mut path = BoundaryPath::with_flags(BoundaryPathFlags::EXTERNAL);
    for (x, y, u, v) in [(0., 0., 10., 0.), (10., 0., 5., 10.), (5., 10., 0., 0.)] {
        path.add_edge(BoundaryEdge::Line(LineEdge {
            start: Vector2::new(x, y),
            end: Vector2::new(u, v),
        }));
    }
    path.boundary_handles = vec![left, right, base];
    let h = link(&mut d, vec![path], vec![Vector2::new(5., 5.)]);
    let src = dir.path().join("in.dwg");
    let out = dir.path().join("out.dwg");
    DwgWriter::write_to_file(&src, &d).unwrap();
    for dy in [-1., 5., 6., 10.] {
        assert!(edit(&src, &out, json!([move_line(base, [0., dy])])).is_err());
        assert!(!out.exists());
    }
    edit(&src, &out, json!([move_line(base, [0., 2.])])).unwrap();
    let saved = DwgReader::from_file(&out).unwrap().read().unwrap();
    let EntityType::Hatch(fill) = saved.get_entity(h).unwrap() else {
        panic!()
    };
    let BoundaryEdge::Line(edge) = &fill.paths[0].edges[0] else {
        panic!()
    };
    assert_eq!(edge.start, Vector2::new(1., 2.));
    assert_eq!(edge.end, Vector2::new(9., 2.));
    edit(
        &out,
        &dir.path().join("again.dwg"),
        json!([move_line(base, [0., -2.])]),
    )
    .unwrap();
}

#[test]
fn translating_only_the_circle_keeps_pattern_origin_and_pick_point() {
    use acadrust::entities::hatch::{HatchPattern, HatchPatternLine};
    let dir = tempfile::tempdir().unwrap();
    let mut d = CadDocument::new();
    let circle = d
        .add_entity(EntityType::Circle(Circle::from_coords(0., 0., 0., 10.)))
        .unwrap();
    let mut path = BoundaryPath::with_flags(BoundaryPathFlags::EXTERNAL);
    path.add_edge(BoundaryEdge::CircularArc(CircularArcEdge {
        center: Vector2::ZERO,
        radius: 10.,
        start_angle: 0.,
        end_angle: std::f64::consts::TAU,
        counter_clockwise: true,
    }));
    path.boundary_handles.push(circle);
    let h = link(&mut d, vec![path], vec![Vector2::new(1., 2.)]);
    let Some(EntityType::Hatch(fill)) = d.get_entity_mut(h) else {
        panic!()
    };
    fill.is_solid = false;
    fill.pattern = HatchPattern::new("ANSI31");
    fill.pattern.add_line(HatchPatternLine {
        angle: 0.,
        base_point: Vector2::new(5., 6.),
        offset: Vector2::new(0., 1.),
        dash_lengths: vec![],
    });
    assert!(fill.record_pattern_origin(Vector2::new(5., 6.)));
    let src = dir.path().join("in.dwg");
    let out = dir.path().join("out.dwg");
    DwgWriter::write_to_file(&src, &d).unwrap();
    let op = json!({"op":"move","handle_hex":format!("{:X}",circle.value()),"etype":"CIRCLE","delta":[20.,3.]});
    edit(&src, &out, json!([op])).unwrap();
    let read = DwgReader::from_file(&out).unwrap().read().unwrap();
    let EntityType::Hatch(hatch) = read.get_entity(h).unwrap() else {
        panic!()
    };
    assert_eq!(hatch.pattern_origin(), Vector2::new(5., 6.));
    assert_eq!(hatch.seed_points, vec![Vector2::new(1., 2.)]);
    assert_eq!(hatch.pattern.lines[0].base_point, Vector2::new(5., 6.));
    let BoundaryEdge::CircularArc(edge) = &hatch.paths[0].edges[0] else {
        panic!()
    };
    assert_eq!(edge.center, Vector2::new(20., 3.));
}

#[test]
fn finite_cycle_preserves_support_order_and_rejects_gaps_and_extra_faces() {
    use _rust_core::scene_ir::supported_cycle;
    let edges = [
        [[0., 2.], [0., -1.]],
        [[-1., 0.], [3., 0.]],
        [[2., 0.], [2., 2.]],
        [[0., 2.], [2., 2.]],
    ];
    let corners = [[0., 2.], [0., 0.], [2., 0.], [2., 2.]];
    assert_eq!(supported_cycle(&edges).unwrap(), corners);
    let mut rotated = edges;
    rotated.rotate_left(1);
    assert_eq!(
        supported_cycle(&rotated).unwrap(),
        [corners[1], corners[2], corners[3], corners[0]]
    );
    rotated.swap(1, 2);
    assert!(supported_cycle(&rotated).is_err());
    let mut gap = edges;
    gap[0][0][1] = 2f64.next_down();
    assert!(supported_cycle(&gap).is_err());
    let mut split = edges.to_vec();
    split.push([[1., 0.], [1., 2.]]);
    assert!(supported_cycle(&split).is_err());
}

#[test]
fn picks_distinguish_complementary_faces_of_one_translated_circle() {
    use acadrust::entities::hatch::PolylineEdge;
    let dir = tempfile::tempdir().unwrap();
    let mut doc = CadDocument::new();
    let c = doc
        .add_entity(EntityType::Circle(Circle::from_coords(0., 0., 0., 10.)))
        .unwrap();
    let x = doc
        .add_entity(EntityType::Line(Line::from_coords(
            -10., 0., 0., 10., 0., 0.,
        )))
        .unwrap();
    let y = doc
        .add_entity(EntityType::Line(Line::from_coords(
            0., 10., 0., 0., -10., 0.,
        )))
        .unwrap();
    let paths = [1., -1.]
        .into_iter()
        .map(|s| {
            let mut p = BoundaryPath::external();
            p.flags.set_derived(true);
            p.flags.set_polyline(true);
            let mut edge = PolylineEdge::new(vec![], true);
            edge.add_vertex(Vector2::new(0., s * 10.), std::f64::consts::FRAC_PI_8.tan());
            edge.add_vertex(Vector2::new(-s * 10., 0.), 0.);
            edge.add_vertex(Vector2::ZERO, 0.);
            p.add_edge(BoundaryEdge::Polyline(edge));
            p.boundary_handles = vec![x, c, y];
            p
        })
        .collect();
    let picks = vec![Vector2::new(3., -3.), Vector2::new(-3., 3.)];
    let h = link(&mut doc, paths, picks.clone());
    let src = dir.path().join("in.dwg");
    let out = dir.path().join("out.dwg");
    DwgWriter::write_to_file(&src, &doc).unwrap();
    let action = |dx: f64, dy: f64| json!([{"op":"move","handle_hex":format!("{:X}",c.value()),"etype":"CIRCLE","delta":[dx,dy]}]);
    for dx in [10., 30.] {
        assert!(edit(&src, &out, action(dx, 0.)).is_err());
        assert!(!out.exists());
    }
    edit(&src, &out, action(1., -1.)).unwrap();
    let back = dir.path().join("back.dwg");
    edit(&out, &back, action(-1., 1.)).unwrap();
    for (file, total) in [(out, std::f64::consts::TAU), (back, std::f64::consts::PI)] {
        let read = DwgReader::from_file(&file).unwrap().read().unwrap();
        let EntityType::Hatch(fill) = read.get_entity(h).unwrap() else {
            panic!()
        };
        assert_eq!(fill.seed_points, picks);
        let mut sweep = 0.;
        for path in &fill.paths {
            assert_eq!(path.boundary_handles, vec![x, c, y]);
            let [BoundaryEdge::Polyline(edge)] = path.edges.as_slice() else {
                panic!()
            };
            assert!(edge.is_closed);
            sweep += edge.vertices.iter().map(|p| 4. * p.z.atan()).sum::<f64>();
        }
        assert!((sweep - total).abs() <= total * f64::EPSILON);
    }
}

#[test]
fn large_world_coordinates_keep_nearly_vertical_supports_on_the_circle() {
    use acadrust::entities::hatch::PolylineEdge;
    let dir = tempfile::tempdir().unwrap();
    let mut doc = CadDocument::new();
    let x = f64::from(1 << 21);
    let cx = x.next_up();
    let mut add = |e| doc.add_entity(e).unwrap();
    let c = add(EntityType::Circle(Circle::from_coords(cx, 0., 0., 10.)));
    let u = add(EntityType::Line(Line::from_coords(
        cx - 10.,
        0.,
        0.,
        x,
        0.,
        0.,
    )));
    let v = add(EntityType::Line(Line::from_coords(x, 0., 0., cx, 10., 0.)));
    let mut p = BoundaryPath::external();
    p.flags.set_derived(true);
    p.flags.set_polyline(true);
    let mut edge = PolylineEdge::new(vec![], true);
    edge.add_vertex(Vector2::new(cx, 10.), std::f64::consts::FRAC_PI_8.tan());
    edge.add_vertex(Vector2::new(cx - 10., 0.), 0.);
    edge.add_vertex(Vector2::new(x, 0.), 0.);
    p.add_edge(BoundaryEdge::Polyline(edge));
    p.boundary_handles = vec![u, c, v];
    let h = link(&mut doc, vec![p], vec![Vector2::new(cx - 3., 3.)]);
    let src = dir.path().join("in.dwg");
    let out = dir.path().join("out.dwg");
    DwgWriter::write_to_file(&src, &doc).unwrap();
    edit(&src, &out, json!([{"op":"move","handle_hex":format!("{:X}",c.value()),"etype":"CIRCLE","delta":[1.,-1.]}])).unwrap();
    let read = DwgReader::from_file(&out).unwrap().read().unwrap();
    let EntityType::Hatch(fill) = read.get_entity(h).unwrap() else {
        panic!()
    };
    let [BoundaryEdge::Polyline(poly)] = fill.paths[0].edges.as_slice() else {
        panic!()
    };
    assert_eq!(poly.vertices.len(), 3);
    assert!(poly.vertices[0].z > 0.);
    for p in &poly.vertices[..2] {
        assert!(((p.x - (cx + 1.)).hypot(p.y + 1.) - 10.).abs() <= cx.next_up() - cx);
    }
}
