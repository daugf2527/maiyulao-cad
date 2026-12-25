use super::*;
use acadrust::{
    entities::{
        hatch::{BoundaryEdge, BoundaryPath, LineEdge, PolylineEdge},
        Hatch,
    },
    Vector2,
};

// Reverse every LINE relative to the HATCH walk and rotate the support
// list. The moved edge also spans the cyclic start of the walk.
fn linked(points: &[(f64, f64)], poly: bool) -> (CadDocument, Vec<Handle>, Handle) {
    let mut doc = CadDocument::new();
    let mut path = BoundaryPath::external();
    for (&(x, y), &(u, v)) in points.iter().zip(points.iter().cycle().skip(1)) {
        let id = doc
            .add_entity(EntityType::Line(Line::from_coords(u, v, 0., x, y, 0.)))
            .unwrap();
        path.boundary_handles.push(id);
        if !poly {
            path.add_edge(BoundaryEdge::Line(LineEdge {
                start: Vector2::new(x, y),
                end: Vector2::new(u, v),
            }));
        }
    }
    if poly {
        let vertices = points.iter().map(|&(x, y)| Vector2::new(x, y)).collect();
        path.add_edge(BoundaryEdge::Polyline(PolylineEdge::new(vertices, true)));
    }
    let ids = path.boundary_handles.clone();
    path.boundary_handles.rotate_left(1);
    let mut fill = Hatch::solid();
    fill.is_associative = true;
    fill.paths.push(path);
    fill.seed_points.push(Vector2::new(50., 20.));
    let hatch = doc.add_entity(EntityType::Hatch(Box::new(fill))).unwrap();
    for &h in &ids {
        doc.get_entity_mut(h)
            .unwrap()
            .common_mut()
            .reactors
            .push(hatch);
    }
    (doc, ids, hatch)
}

fn request(h: Handle, delta: [f64; 2]) -> Value {
    let mut op = move_line(h, delta);
    op["on_association"] = json!("reconnect");
    json!([op])
}

#[test]
fn sloped_neighbours_reconnect_in_both_encodings_and_survive_reopen() {
    for poly in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let (doc, ids, hatch) = linked(&[(0., 0.), (100., 0.), (50., 50.)], poly);
        let src = dir.path().join("in.dwg");
        let mid = dir.path().join("mid.dwg");
        let back = dir.path().join("back.dwg");
        DwgWriter::write_to_file(&src, &doc).unwrap();
        let input = DwgReader::from_file(&src).unwrap().read().unwrap();
        let res = edit(&src, &mid, request(ids[0], [0., 10.])).unwrap();
        assert_eq!(res["associations_updated"], true);
        let read = DwgReader::from_file(&mid).unwrap().read().unwrap();
        let EntityType::Hatch(fill) = read.get_entity(hatch).unwrap() else {
            panic!()
        };
        assert!(fill.is_associative);
        assert_eq!(fill.paths[0].boundary_handles, [ids[1], ids[2], ids[0]]);
        assert_eq!(fill.seed_points, [Vector2::new(50., 20.)]);
        let points = [(10., 10.), (90., 10.), (50., 50.)];
        for (i, &h) in ids.iter().enumerate() {
            let EntityType::Line(l) = read.get_entity(h).unwrap() else {
                panic!()
            };
            assert_eq!(l.common.reactors, [hatch]);
            let (x, y) = points[i];
            let (u, v) = points[(i + 1) % points.len()];
            assert_eq!(l.start, Vector3::new(u, v, 0.));
            assert_eq!(l.end, Vector3::new(x, y, 0.));
            if poly {
                let [BoundaryEdge::Polyline(p)] = fill.paths[0].edges.as_slice() else {
                    panic!()
                };
                assert_eq!(p.vertices[i], l.end);
            } else {
                let BoundaryEdge::Line(edge) = &fill.paths[0].edges[i] else {
                    panic!()
                };
                assert_eq!(edge.start, Vector2::new(x, y));
                assert_eq!(edge.end, Vector2::new(u, v));
            }
        }
        edit(&mid, &back, request(ids[0], [0., -10.])).unwrap();
        let restored = DwgReader::from_file(&back).unwrap().read().unwrap();
        for id in ids.into_iter().chain([hatch]) {
            assert_eq!(restored.get_entity(id), input.get_entity(id));
        }
    }
}

#[test]
fn refuses_tangency_seed_loss_crossing_and_inversion_without_writing() {
    let dir = tempfile::tempdir().unwrap();
    let (doc, ids, _) = linked(&[(0., 0.), (100., 0.), (50., 50.)], false);
    let src = dir.path().join("input.dwg");
    let out = dir.path().join("unsafe.dwg");
    DwgWriter::write_to_file(&src, &doc).unwrap();
    let bytes = std::fs::read(&src).unwrap();
    for delta in [
        [f64::EPSILON, 1.],
        [2., 0.],
        [0., 20.],
        [0., 21.],
        [0., 50.],
        [0., 55.],
    ] {
        assert!(edit(&src, &out, request(ids[0], delta)).is_err());
        assert!(!out.exists());
        assert_eq!(std::fs::read(&src).unwrap(), bytes);
    }
    let (doc, ids, _) = linked(
        &[
            (0., 0.),
            (100., 0.),
            (100., 70.),
            (80., 70.),
            (80., 5.),
            (70., 5.),
            (70., 70.),
            (0., 70.),
        ],
        true,
    );
    let notch = dir.path().join("notch.dwg");
    DwgWriter::write_to_file(&notch, &doc).unwrap();
    assert!(edit(&notch, &out, request(ids[0], [0., 10.])).is_err());
    assert!(!out.exists());
}

#[test]
fn only_a_single_representable_step_is_accepted_at_an_untouched_corner() {
    let dir = tempfile::tempdir().unwrap();
    let rounded = 100_f64.next_up();
    for (x, accept) in [(rounded, true), (rounded.next_up(), false)] {
        let (mut d, ids, hatch) = linked(&[(0., 0.), (100., 0.), (100., 50.), (0., 50.)], false);
        let EntityType::Hatch(fill) = d.get_entity_mut(hatch).unwrap() else {
            panic!()
        };
        let BoundaryEdge::Line(edge) = &mut fill.paths[0].edges[2] else {
            panic!()
        };
        edge.start.x = x;
        let EntityType::Line(line) = d.get_entity_mut(ids[2]).unwrap() else {
            panic!()
        };
        line.end.x = x;
        let src = dir.path().join(format!("source-{accept}.dwg"));
        let out = dir.path().join(format!("out-{accept}.dwg"));
        DwgWriter::write_to_file(&src, &d).unwrap();
        let r = edit(&src, &out, request(ids[0], [0., -10.]));
        assert_eq!(r.is_ok(), accept, "{r:?}");
        assert_eq!(out.exists(), accept);
        if accept {
            let read = DwgReader::from_file(&out).unwrap().read().unwrap();
            let EntityType::Hatch(fill) = read.get_entity(hatch).unwrap() else {
                panic!()
            };
            let BoundaryEdge::Line(edge) = &fill.paths[0].edges[2] else {
                panic!()
            };
            assert_eq!(edge.start.x, x);
            let EntityType::Line(line) = read.get_entity(ids[2]).unwrap() else {
                panic!()
            };
            assert_eq!(line.end.x, x);
        }
    }
}

#[test]
fn rejects_collinear_neighbour_missing_support_and_stale_edge() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("out.dwg");
    for defect in ["collinear", "orphan", "stale"] {
        let mut points = vec![(0., 0.), (100., 0.), (100., 50.), (0., 50.)];
        if defect == "collinear" {
            points.insert(1, (20., 0.));
        }
        let (mut d, ids, hatch) = linked(&points, false);
        if defect == "orphan" {
            // A DWG writer can restore missing reactors from the forward
            // link. Keep a reactor whose corresponding support is absent.
            let Some(EntityType::Hatch(fill)) = d.get_entity_mut(hatch) else {
                panic!()
            };
            fill.paths[0].boundary_handles.retain(|h| *h != ids[1]);
        }
        if defect == "stale" {
            let EntityType::Line(line) = d.get_entity_mut(ids[1]).unwrap() else {
                panic!()
            };
            line.start.x = line.start.x.next_up();
        }
        let src = dir.path().join(format!("{defect}.dwg"));
        DwgWriter::write_to_file(&src, &d).unwrap();
        assert!(
            edit(&src, &out, request(ids[0], [0., -10.])).is_err(),
            "{defect}"
        );
        assert!(!out.exists());
    }
}

#[test]
fn closed_world_checks_the_whole_changed_chain_when_adjacent_edges_are_short() {
    let (mut doc, ids, hatch) = linked(
        &[
            (34., 19.),
            (38., 19.),
            (38., 0.),
            (0., 0.),
            (0., 19.),
            (4., 19.),
            (4., 4.),
            (34., 4.),
        ],
        false,
    );
    let Some(EntityType::Hatch(fill)) = doc.get_entity_mut(hatch) else {
        panic!()
    };
    fill.seed_points = vec![Vector2::new(2., 2.)];
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("in.dwg");
    let out = dir.path().join("shifted.dwg");
    let back = dir.path().join("back.dwg");
    DwgWriter::write_to_file(&src, &doc).unwrap();
    let keys = [ids[0], ids[1], ids[7], hatch].map(|h| format!("{:X}", h.value()));
    for (a, b, offset) in [(&src, &out, [12., -7.]), (&out, &back, [-12., 7.])] {
        let submit = |changed: &[String]| {
            _rust_core::drawing::edit(
                a.to_str().unwrap(),
                &json!({
                    "snapshot_version":_rust_core::scene_ir::drawing_snapshot_version(a).unwrap(),
                    "operations":request(ids[0],offset),"expected_changes":{"modified":changed}
                }),
                b.to_str().unwrap(),
            )
        };
        assert!(submit(&keys[1..])
            .unwrap_err()
            .starts_with("ExpectedChangesMismatch"));
        assert!(!b.exists());
        submit(&keys).unwrap();
    }
    let input = DwgReader::from_file(&src).unwrap().read().unwrap();
    let restored = DwgReader::from_file(&back).unwrap().read().unwrap();
    for h in ids.into_iter().chain([hatch]) {
        assert_eq!(input.get_entity(h), restored.get_entity(h));
    }
}

#[test]
fn reconnect_one_of_two_rings_preserves_the_other_and_refuses_crossings() {
    let dir = tempfile::tempdir().unwrap();
    let (mut d, ids, hatch) = linked(&[(0., 0.), (100., 0.), (100., 50.), (0., 50.)], false);
    let mut inner = BoundaryPath::new();
    let pts = [(20., 10.), (20., 15.), (30., 15.), (30., 10.)];
    for (&(x, y), &(u, v)) in pts.iter().zip(pts.iter().cycle().skip(1)) {
        let mut line = Line::from_coords(x, y, 0., u, v, 0.);
        line.common.reactors.push(hatch);
        inner
            .boundary_handles
            .push(d.add_entity(EntityType::Line(line)).unwrap());
        inner.add_edge(BoundaryEdge::Line(LineEdge {
            start: Vector2::new(x, y),
            end: Vector2::new(u, v),
        }));
    }
    let Some(EntityType::Hatch(fill)) = d.get_entity_mut(hatch) else {
        panic!()
    };
    fill.paths.push(inner.clone());
    let src = dir.path().join("in.dwg");
    let out = dir.path().join("out.dwg");
    let bad = dir.path().join("bad.dwg");
    DwgWriter::write_to_file(&src, &d).unwrap();
    edit(&src, &out, request(ids[0], [0., 5.])).unwrap();
    let saved = DwgReader::from_file(&out).unwrap().read().unwrap();
    let Some(EntityType::Hatch(fill)) = saved.get_entity(hatch) else {
        panic!()
    };
    assert_eq!(fill.paths[1], inner);
    assert!(edit(&src, &bad, request(ids[0], [0., 12.])).is_err());
    assert!(!bad.exists());
    let Some(EntityType::Hatch(fill)) = d.get_entity_mut(hatch) else {
        panic!()
    };
    fill.paths[1].boundary_handles.push(ids[0]);
    let duplicate = dir.path().join("duplicate.dwg");
    DwgWriter::write_to_file(&duplicate, &d).unwrap();
    assert!(edit(&duplicate, &bad, request(ids[0], [0., 5.]))
        .unwrap_err()
        .contains("multiple HATCH paths"));
    assert!(!bad.exists());
}

#[test]
fn picked_line_extends_only_the_short_neighbour_and_keeps_the_other_overhang() {
    let dir = tempfile::tempdir().unwrap();
    let (mut doc, ids, hatch) = linked(&[(0., 0.), (100., 0.), (100., 50.), (0., 50.)], true);
    let Some(EntityType::Hatch(fill)) = doc.get_entity_mut(hatch) else {
        panic!()
    };
    fill.paths[0].flags.set_derived(true);
    let Some(EntityType::Line(bottom)) = doc.get_entity_mut(ids[0]) else {
        panic!()
    };
    bottom.start.x = 150.;
    let Some(EntityType::Line(top)) = doc.get_entity_mut(ids[2]) else {
        panic!()
    };
    top.end.x = 110.;
    let src = dir.path().join("picked.dwg");
    let out = dir.path().join("out.dwg");
    DwgWriter::write_to_file(&src, &doc).unwrap();
    edit(&src, &out, request(ids[1], [20., -5.])).unwrap();
    let saved = DwgReader::from_file(&out).unwrap().read().unwrap();
    let line = |i: usize| {
        let Some(EntityType::Line(line)) = saved.get_entity(ids[i]) else {
            panic!()
        };
        (line.start, line.end)
    };
    assert_eq!(line(0), (Vector3::new(150., 0., 0.), Vector3::ZERO));
    assert_eq!(
        line(1),
        (Vector3::new(120., 50., 0.), Vector3::new(120., 0., 0.))
    );
    assert_eq!(
        line(2),
        (Vector3::new(0., 50., 0.), Vector3::new(120., 50., 0.))
    );
    let bad = dir.path().join("bad.dwg");
    assert!(edit(&src, &bad, request(ids[1], [-120., 0.])).is_err());
    assert!(!bad.exists());
}

#[test]
fn reconnect_preserves_reversed_driver_overhangs_without_derived_flag() {
    let dir = tempfile::tempdir().unwrap();
    let (mut doc, ids, hatch) = linked(&[(0., 0.), (100., 0.), (100., 100.)], true);
    let Some(EntityType::Line(driver)) = doc.get_entity_mut(ids[2]) else {
        panic!()
    };
    driver.start = Vector3::new(-20., -20., 0.);
    driver.end = Vector3::new(120., 120., 0.);
    let src = dir.path().join("in.dwg");
    let out = dir.path().join("out.dwg");
    DwgWriter::write_to_file(&src, &doc).unwrap();
    edit(&src, &out, request(ids[2], [0., 10.])).unwrap();
    let saved = DwgReader::from_file(&out).unwrap().read().unwrap();
    let Some(EntityType::Line(driver)) = saved.get_entity(ids[2]) else {
        panic!()
    };
    assert_eq!(driver.start, Vector3::new(-20., -10., 0.));
    assert_eq!(driver.end, Vector3::new(120., 130., 0.));
    assert_eq!(driver.common.reactors, [hatch]);
    let Some(EntityType::Hatch(fill)) = saved.get_entity(hatch) else {
        panic!()
    };
    let [BoundaryEdge::Polyline(poly)] = fill.paths[0].edges.as_slice() else {
        panic!()
    };
    assert_eq!(poly.vertices[0], Vector3::new(-10., 0., 0.));
    assert_eq!(poly.vertices[2], Vector3::new(100., 110., 0.));
    let back = dir.path().join("back.dwg");
    edit(&out, &back, request(ids[2], [0., -10.])).unwrap();
    let restored = DwgReader::from_file(&back).unwrap().read().unwrap();
    let original = DwgReader::from_file(&src).unwrap().read().unwrap();
    for id in ids.into_iter().chain([hatch]) {
        assert_eq!(restored.get_entity(id), original.get_entity(id));
    }
}

#[test]
fn reconnect_refuses_partial_coverage_or_a_parallel_offset() {
    let dir = tempfile::tempdir().unwrap();
    for (start, end) in [(1., 120.), (-20., 99.), (-20., 120.)] {
        let (mut doc, ids, _) = linked(&[(0., 0.), (100., 0.), (100., 100.)], true);
        let Some(EntityType::Line(driver)) = doc.get_entity_mut(ids[2]) else {
            panic!()
        };
        let offset = if start < 0. && end > 100. { 1. } else { 0. };
        driver.start = Vector3::new(start, start + offset, 0.);
        driver.end = Vector3::new(end, end + offset, 0.);
        let src = dir.path().join("in.dwg");
        let out = dir.path().join("unsafe.dwg");
        DwgWriter::write_to_file(&src, &doc).unwrap();
        assert!(edit(&src, &out, request(ids[2], [0., 10.])).is_err());
        assert!(!out.exists());
    }
}
