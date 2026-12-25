use super::*;
use acadrust::{
    entities::{
        hatch::{BoundaryEdge, BoundaryPath, PolylineEdge},
        Circle, Hatch,
    },
    Vector2,
};

fn annulus() -> (CadDocument, [Handle; 4], Handle) {
    let mut doc = CadDocument::new();
    let ids = [
        EntityType::Line(Line::from_coords(15., 0., 0., -15., 0., 0.)),
        EntityType::Line(Line::from_coords(0., -15., 0., 0., 15., 0.)),
        EntityType::Circle(Circle::from_coords(0., 0., 0., 12.)),
        EntityType::Circle(Circle::from_coords(0., 0., 0., 8.)),
    ]
    .map(|e| doc.add_entity(e).unwrap());
    let mut fill = Hatch::solid();
    fill.is_associative = true;
    for (i, (x, y)) in [(1., 1.), (-1., 1.), (-1., -1.), (1., -1.)]
        .into_iter()
        .enumerate()
    {
        let mut path = BoundaryPath::external();
        path.flags.set_polyline(true);
        path.flags.set_derived(true);
        path.boundary_handles = ids.to_vec();
        path.boundary_handles.rotate_left(i);
        let bulge = x * y / (1. + std::f64::consts::SQRT_2);
        let mut poly = PolylineEdge::new(vec![], true);
        poly.add_vertex(Vector2::new(8. * x, 0.), 0.);
        poly.add_vertex(Vector2::new(12. * x, 0.), bulge);
        poly.add_vertex(Vector2::new(0., 12. * y), 0.);
        poly.add_vertex(Vector2::new(0., 8. * y), -bulge);
        poly.vertices.rotate_right(i);
        path.add_edge(BoundaryEdge::Polyline(poly));
        fill.paths.push(path);
        fill.seed_points.push(Vector2::new(x * 7., y * 7.));
    }
    let id = doc.add_entity(EntityType::Hatch(Box::new(fill))).unwrap();
    for h in ids {
        doc.get_entity_mut(h)
            .unwrap()
            .common_mut()
            .reactors
            .push(id);
    }
    (doc, ids, id)
}

fn op(h: Handle, dy: f64) -> Value {
    let mut op = move_line(h, [0., dy]);
    op["on_association"] = json!("reconnect");
    json!([op])
}

fn hatch(doc: &CadDocument, id: Handle) -> &Hatch {
    let Some(EntityType::Hatch(h)) = doc.get_entity(id) else {
        panic!()
    };
    h
}

#[test]
fn annular_faces_follow_the_same_secant_through_multiple_reopens() {
    let (doc, ids, id) = annulus();
    let dir = tempfile::tempdir().unwrap();
    let mut src = dir.path().join("in.dwg");
    DwgWriter::write_to_file(&src, &doc).unwrap();
    let original = DwgReader::from_file(&src).unwrap().read().unwrap();
    let before = hatch(&original, id);
    for (i, (dy, y)) in [(1., 1.), (1., 2.), (-2., 0.)].into_iter().enumerate() {
        let out = dir.path().join(format!("step{i}.dwg"));
        edit(&src, &out, op(ids[0], dy)).unwrap();
        let saved = DwgReader::from_file(&out).unwrap().read().unwrap();
        for &h in &ids[1..] {
            assert_eq!(saved.get_entity(h), original.get_entity(h));
        }
        let fill = hatch(&saved, id);
        assert!(fill.is_associative);
        assert_eq!(fill.seed_points, before.seed_points);
        assert_eq!(fill.paths.len(), 4);
        for (p, q) in fill.paths.iter().zip(&before.paths) {
            assert_eq!(p.flags, q.flags);
            assert_eq!(p.boundary_handles, q.boundary_handles);
            let ([BoundaryEdge::Polyline(a)], [BoundaryEdge::Polyline(b)]) =
                (p.edges.as_slice(), q.edges.as_slice())
            else {
                panic!()
            };
            assert!(a.is_closed);
            assert_eq!(a.vertices.len(), 4);
            for (u, v) in a.vertices.iter().zip(&b.vertices) {
                if v.y == 0. {
                    assert_eq!(u.y, y);
                    assert_eq!(u.x.signum(), v.x.signum());
                    assert!((u.x.hypot(u.y) - v.x.abs()).abs() <= f64::EPSILON * 15.);
                } else {
                    assert_eq!((u.x, u.y), (v.x, v.y));
                }
                assert_eq!(u.z.signum(), v.z.signum());
                assert_eq!(u.z == 0., v.z == 0.);
                if y != 0. && v.z != 0. {
                    assert_ne!(u.z, v.z);
                }
            }
        }
        if y == 0. {
            for h in [ids[0], id] {
                assert_eq!(saved.get_entity(h), original.get_entity(h));
            }
        }
        src = out;
    }
}

#[test]
fn annular_faces_refuse_seed_loss_tangency_stale_bulges_and_missing_faces() {
    let dir = tempfile::tempdir().unwrap();
    for (kind, dy) in [
        ("seed", 1.),
        ("tangent", 8.),
        ("stale", 1.),
        ("repeat", 1.),
        ("wrong_branch", 1.),
    ] {
        let (mut doc, ids, id) = annulus();
        let Some(EntityType::Hatch(fill)) = doc.get_entity_mut(id) else {
            panic!()
        };
        match kind {
            "seed" => fill.seed_points[0] = Vector2::new(10., 0.5),
            "repeat" => fill.paths[1] = fill.paths[0].clone(),
            "stale" | "wrong_branch" => {
                let BoundaryEdge::Polyline(poly) = &mut fill.paths[0].edges[0] else {
                    panic!()
                };
                if kind == "stale" {
                    poly.vertices[1].z = poly.vertices[1].z.next_up();
                } else {
                    poly.vertices[0].x = -poly.vertices[0].x;
                }
            }
            _ => {}
        }
        let src = dir.path().join(format!("{kind}.dwg"));
        let out = dir.path().join("unsafe.dwg");
        DwgWriter::write_to_file(&src, &doc).unwrap();
        let bytes = std::fs::read(&src).unwrap();
        assert!(edit(&src, &out, op(ids[0], dy)).is_err(), "{kind}");
        assert!(!out.exists());
        assert_eq!(std::fs::read(&src).unwrap(), bytes);
    }
}

fn radius_snap(
    doc: &mut CadDocument,
    source: Handle,
    center: Vector3,
    radius: f64,
) -> (Handle, Handle) {
    use acadrust::entities::DimensionRadius;
    let point = center + Vector3::new(radius, 0., 0.);
    let mut dim = DimensionRadius::new(center, point);
    dim.base.definition_point = point;
    dim.base.text_middle_point = point + Vector3::new(5., 0., 0.);
    let h = doc
        .add_entity(EntityType::Dimension(Box::new(Dimension::Radius(dim))))
        .unwrap();
    doc.build_dimension_block(h).unwrap();
    let snap = doc
        .associate_dimension_point(h, 1, source, DimensionOsnap::Center)
        .unwrap();
    doc.get_entity_mut(h)
        .unwrap()
        .common_mut()
        .reactors
        .push(snap);
    (h, snap)
}

#[test]
fn annular_reconnect_keeps_both_stationary_radius_dimensions_and_display_blocks() {
    let (mut doc, ids, _) = annulus();
    let dimensions = [
        radius_snap(&mut doc, ids[2], Vector3::ZERO, 12.),
        radius_snap(&mut doc, ids[3], Vector3::ZERO, 8.),
    ];
    let dir = tempfile::tempdir().unwrap();
    let mut src = dir.path().join("in.dwg");
    DwgWriter::write_to_file(&src, &doc).unwrap();
    let original = DwgReader::from_file(&src).unwrap().read().unwrap();
    for (dy, name) in [(1., "out.dwg"), (-1., "back.dwg")] {
        let out = dir.path().join(name);
        edit(&src, &out, op(ids[0], dy)).unwrap();
        let saved = DwgReader::from_file(&out).unwrap().read().unwrap();
        for (&source, (dim, snap)) in ids[2..].iter().zip(dimensions) {
            let Some(EntityType::Dimension(d)) = original.get_entity(dim) else {
                panic!()
            };
            let name = &d.base().block_name;
            let block = original.block_records.get(name).unwrap();
            assert!(!block.entity_handles.is_empty());
            assert_eq!(saved.objects.get(&snap), original.objects.get(&snap));
            assert_eq!(saved.block_records.get(name), Some(block));
            for h in [source, dim]
                .into_iter()
                .chain(block.entity_handles.iter().copied())
            {
                assert_eq!(saved.get_entity(h), original.get_entity(h));
            }
        }
        src = out;
    }
}

#[test]
fn stationary_radius_refuses_stale_measurement_center_or_source_reactor() {
    let dir = tempfile::tempdir().unwrap();
    for kind in ["radius", "center", "missing", "extra"] {
        let (mut doc, ids, _) = annulus();
        // Keep the dimension and its display mutually consistent. Only the
        // reference to its unchanged circle is wrong in each rejection.
        let center = if kind == "center" {
            Vector3::new(1., 0., 0.)
        } else {
            Vector3::ZERO
        };
        let radius = if kind == "radius" { 11. } else { 12. };
        let (_, snap) = radius_snap(&mut doc, ids[2], center, radius);
        if kind == "missing" {
            doc.get_entity_mut(ids[2])
                .unwrap()
                .common_mut()
                .reactors
                .retain(|&r| r != snap);
        }
        if kind == "extra" {
            doc.get_entity_mut(ids[3])
                .unwrap()
                .common_mut()
                .reactors
                .push(snap);
        }
        let src = dir.path().join(format!("{kind}.dwg"));
        let out = dir.path().join("reject.dwg");
        DwgWriter::write_to_file(&src, &doc).unwrap();
        let raw = std::fs::read(&src).unwrap();
        assert!(edit(&src, &out, op(ids[0], 1.)).is_err(), "{kind}");
        assert!(!out.exists());
        assert_eq!(std::fs::read(&src).unwrap(), raw);
    }
}

fn picked_cap(clipped: bool) -> (CadDocument, [Handle; 4], Handle) {
    use acadrust::LwPolyline;
    let mut doc = CadDocument::new();
    let bottom = if clipped {
        Line::from_coords(14., 0., 0., -4., 0., 0.)
    } else {
        Line::from_coords(10., 0., 0., 0., 0., 0.)
    };
    let side = |x| {
        if clipped {
            EntityType::LwPolyline(LwPolyline::from_points(vec![
                Vector2::new(x, 10.),
                Vector2::new(x, 0.),
            ]))
        } else {
            EntityType::Line(Line::from_coords(x, 10., 0., x, 0., 0.))
        }
    };
    let mut cap = LwPolyline::from_points(vec![Vector2::new(0., 10.), Vector2::new(10., 10.)]);
    cap.vertices[0].bulge = -0.5;
    let ids = [
        EntityType::Line(bottom),
        side(10.),
        EntityType::LwPolyline(cap),
        side(0.),
    ]
    .map(|e| doc.add_entity(e).unwrap());
    let mut path = BoundaryPath::external();
    path.flags.set_polyline(true);
    path.flags.set_derived(true);
    path.boundary_handles = ids.to_vec();
    path.boundary_handles.rotate_left(1);
    let mut poly = PolylineEdge::new(vec![], true);
    for (x, y, bulge) in [(0., 0., 0.), (10., 0., 0.), (10., 10., 0.5), (0., 10., 0.)] {
        poly.add_vertex(Vector2::new(x, y), bulge);
    }
    path.add_edge(BoundaryEdge::Polyline(poly));
    let mut fill = Hatch::solid();
    fill.is_associative = true;
    fill.paths.push(path);
    fill.seed_points.push(Vector2::new(5., 5.));
    let id = doc.add_entity(EntityType::Hatch(Box::new(fill))).unwrap();
    for h in ids {
        doc.get_entity_mut(h)
            .unwrap()
            .common_mut()
            .reactors
            .push(id);
    }
    (doc, ids, id)
}

#[test]
fn picked_cap_keeps_reverse_bulge_and_finite_supports_over_reopens() {
    for clipped in [false, true] {
        let (doc, ids, id) = picked_cap(clipped);
        let dir = tempfile::tempdir().unwrap();
        let mut src = dir.path().join("in.dwg");
        DwgWriter::write_to_file(&src, &doc).unwrap();
        let original = DwgReader::from_file(&src).unwrap().read().unwrap();
        for (i, (dy, y)) in [(1., 1.), (1., 2.), (-2., 0.)].into_iter().enumerate() {
            let out = dir.path().join(format!("step{i}.dwg"));
            edit(&src, &out, op(ids[0], dy)).unwrap();
            let saved = DwgReader::from_file(&out).unwrap().read().unwrap();
            let Some(EntityType::Line(driver)) = saved.get_entity(ids[0]) else {
                panic!()
            };
            let (x0, x1) = if clipped { (14., -4.) } else { (10., 0.) };
            assert_eq!(driver.start, Vector3::new(x0, y, 0.));
            assert_eq!(driver.end, Vector3::new(x1, y, 0.));
            let mut expected = hatch(&original, id).paths.clone();
            let BoundaryEdge::Polyline(poly) = &mut expected[0].edges[0] else {
                panic!()
            };
            for v in &mut poly.vertices[..2] {
                v.y = y;
            }
            assert_eq!(hatch(&saved, id).paths, expected);
            for &h in &ids[1..] {
                if clipped || h == ids[2] || y == 0. {
                    assert_eq!(saved.get_entity(h), original.get_entity(h));
                } else {
                    let Some(EntityType::Line(side)) = saved.get_entity(h) else {
                        panic!()
                    };
                    assert_eq!(side.end.y, y);
                }
            }
            src = out;
        }
    }
}

#[test]
fn picked_cap_refuses_stale_bulge_seed_crossing_and_out_of_range_contact() {
    let dir = tempfile::tempdir().unwrap();
    for (case, dy) in [
        ("stale", 1.),
        ("seed", 6.),
        ("overrun", -1.),
        ("wrong_arc", 1.),
        ("acquire", -1.),
    ] {
        let (mut doc, ids, id) = picked_cap(true);
        if case == "acquire" {
            // The second move after reopening would now shorten these
            // previously stationary supports, even for an inverse move.
            for side in [ids[1], ids[3]] {
                let Some(EntityType::LwPolyline(poly)) = doc.get_entity(side) else {
                    panic!()
                };
                let x = poly.vertices[0].location.x;
                let mut line = Line::from_coords(x, 10., 0., x, -1., 0.);
                line.common = poly.common.clone();
                *doc.get_entity_mut(side).unwrap() = EntityType::Line(line);
            }
        }
        let Some(EntityType::Hatch(fill)) = doc.get_entity_mut(id) else {
            panic!()
        };
        let BoundaryEdge::Polyline(poly) = &mut fill.paths[0].edges[0] else {
            panic!()
        };
        if case == "stale" {
            poly.vertices[2].z = 0.75;
        }
        if case == "wrong_arc" {
            poly.vertices[2].z = -2.;
        }
        let src = dir.path().join(format!("{case}.dwg"));
        let out = dir.path().join("unsafe.dwg");
        DwgWriter::write_to_file(&src, &doc).unwrap();
        let before = std::fs::read(&src).unwrap();
        assert!(edit(&src, &out, op(ids[0], dy)).is_err(), "{case}");
        assert!(!out.exists());
        assert_eq!(std::fs::read(&src).unwrap(), before);
    }
}
