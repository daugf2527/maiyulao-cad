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
pub(super) fn linked(points: &[(f64, f64)], poly: bool) -> (CadDocument, Vec<Handle>, Handle) {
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

// Preserve the same geometry and DIMASSOC graph as the two-HATCH control.
// A support shared by two paths needs only one reactor to their common owner.
pub(super) fn paired_paths(skew: f64, swap: bool) -> (CadDocument, Handle, Handle, [Handle; 3]) {
    let (mut doc, wall, [owner, extra], dims) = super::shared::rooms(skew);
    let Some(EntityType::Hatch(other)) = doc.remove_entity(extra) else {
        panic!()
    };
    for &h in &other.paths[0].boundary_handles {
        let reactors = &mut doc.get_entity_mut(h).unwrap().common_mut().reactors;
        reactors.retain(|&id| id != extra);
        if h != wall {
            reactors.push(owner);
        }
    }
    let Some(EntityType::Hatch(fill)) = doc.get_entity_mut(owner) else {
        panic!()
    };
    fill.paths.extend(other.paths);
    fill.seed_points.extend(other.seed_points);
    if swap {
        fill.paths.swap(0, 1);
    }
    (doc, wall, owner, dims)
}

pub(super) fn check_paired_paths(before: &CadDocument, saved: &CadDocument, owner: Handle, x: f64) {
    let (Some(EntityType::Hatch(old)), Some(EntityType::Hatch(new))) =
        (before.get_entity(owner), saved.get_entity(owner))
    else {
        panic!()
    };
    assert!(new.is_associative);
    assert_eq!(new.seed_points, old.seed_points);
    let mut paths = old.paths.clone();
    assert_eq!(paths.len(), 2);
    for path in &mut paths {
        for edge in &mut path.edges {
            let BoundaryEdge::Line(line) = edge else {
                panic!()
            };
            for p in [&mut line.start, &mut line.end] {
                if p.x == 0. {
                    p.x = x;
                }
            }
        }
    }
    assert_eq!(new.paths, paths);
    for e in before.entities() {
        let EntityType::Line(line) = e else { continue };
        if !line.common.reactors.contains(&owner) {
            continue;
        }
        let Some(EntityType::Line(next)) = saved.get_entity(line.common.handle) else {
            panic!()
        };
        let at_wall = |mut p: Vector3| {
            if p.x == 0. {
                p.x = x;
            }
            p
        };
        assert_eq!(next.start, at_wall(line.start));
        assert_eq!(next.end, at_wall(line.end));
        assert_eq!(next.common.reactors, line.common.reactors);
        for id in line.common.reactors.iter().filter(|&&id| id != owner) {
            assert_eq!(saved.objects.get(id), before.objects.get(id));
        }
    }
}

#[test]
fn same_hatch_shared_wall_reconnect_follows_dimensions_across_reopens() {
    for swap in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let (doc, wall, owner, [bottom, top, fixed]) = paired_paths(0., swap);
        let mut src = dir.path().join("input.dwg");
        DwgWriter::write_to_file(&src, &doc).unwrap();
        let before = DwgReader::from_file(&src).unwrap().read().unwrap();
        for (dx, x) in [(25., 25.), (-35., -10.), (10., 0.)] {
            let out = dir.path().join(format!("wall-{x}.dwg"));
            let result = edit(&src, &out, request(wall, [dx, 0.])).unwrap();
            assert_eq!(result["readback_verified"], true);
            // Wall, four neighbours, one HATCH and just the two driven labels.
            assert_eq!(result["impact"]["modified"].as_array().unwrap().len(), 8);
            let saved = DwgReader::from_file(&out).unwrap().read().unwrap();
            check_paired_paths(&before, &saved, owner, x);
            assert_eq!(saved.get_entity(fixed), before.get_entity(fixed));
            for (id, y) in [(bottom, 0.), (top, 80.)] {
                let Some(EntityType::Dimension(dim)) = saved.get_entity(id) else {
                    panic!()
                };
                let Dimension::Aligned(d) = dim.as_ref() else {
                    panic!()
                };
                assert_eq!(d.first_point, Vector3::new(x, y, 0.));
                assert_eq!(d.second_point, Vector3::new(100., y, 0.));
                assert_eq!(d.base.actual_measurement, 100. - x);
                let name = &d.base.block_name;
                let members = &saved.block_records.get(name).unwrap().entity_handles;
                assert_eq!(
                    members,
                    &before.block_records.get(name).unwrap().entity_handles
                );
                let text = members
                    .iter()
                    .find_map(|&h| match saved.get_entity(h)? {
                        EntityType::MText(t) => Some(t),
                        _ => None,
                    })
                    .unwrap();
                assert_eq!(text.value, format!("\\A1;{:.4}", 100. - x));
                assert_eq!(text.insertion_point.x, (100. + x) / 2.);
            }
            src = out;
        }
        let restored = DwgReader::from_file(&src).unwrap().read().unwrap();
        for e in before.entities() {
            assert_eq!(restored.get_entity(e.common().handle), Some(e));
        }
    }
}

#[test]
fn same_hatch_shared_wall_rejects_conflicting_corners_and_seed_transfer() {
    for (skew, dx) in [(20., 25.), (0., 60.), (0., -60.)] {
        let dir = tempfile::tempdir().unwrap();
        let (doc, wall, _, _) = paired_paths(skew, false);
        let src = dir.path().join("input.dwg");
        let out = dir.path().join("unsafe.dwg");
        DwgWriter::write_to_file(&src, &doc).unwrap();
        let bytes = std::fs::read(&src).unwrap();
        assert!(edit(&src, &out, request(wall, [dx, 0.])).is_err());
        assert!(!out.exists());
        assert_eq!(std::fs::read(&src).unwrap(), bytes);
    }
}

#[test]
fn same_hatch_shared_wall_transaction_matches_reopen_and_rolls_back_a_bad_second_step() {
    let dir = tempfile::tempdir().unwrap();
    let (doc, wall, _, _) = paired_paths(0., false);
    let src = dir.path().join("input.dwg");
    let mid = dir.path().join("first.dwg");
    let out = dir.path().join("second.dwg");
    let batch = dir.path().join("batch.dwg");
    let bad = dir.path().join("reject.dwg");
    DwgWriter::write_to_file(&src, &doc).unwrap();
    let bytes = std::fs::read(&src).unwrap();
    let first = request(wall, [25., 0.]);
    let second = request(wall, [-35., 0.]);
    edit(&src, &mid, first.clone()).unwrap();
    edit(&mid, &out, second.clone()).unwrap();
    edit(&src, &batch, json!([first[0], second[0]])).unwrap();
    let saved = DwgReader::from_file(&batch).unwrap().read().unwrap();
    let reopened = DwgReader::from_file(&out).unwrap().read().unwrap();
    for e in reopened.entities() {
        assert_eq!(saved.get_entity(e.common().handle), Some(e));
    }
    // The second +35 alone is safe. Combined with the first +25, the
    // shared edge would transfer the right-hand seed to the other path.
    let unsafe_move = request(wall, [35., 0.]);
    let err = edit(&src, &bad, json!([first[0], unsafe_move[0]])).unwrap_err();
    assert!(
        err.contains("operations[1]") && err.contains("seed crossed"),
        "{err}"
    );
    assert!(!bad.exists());
    assert_eq!(std::fs::read(&src).unwrap(), bytes);
}

#[test]
fn split_visible_intervals_follow_one_reversed_driver_and_keep_the_far_room() {
    let mut doc = CadDocument::new();
    let mut fill = Hatch::solid();
    fill.is_associative = true;
    let mut sources = Vec::new();
    let mut line = |x, y, u, v| {
        let h = doc
            .add_entity(EntityType::Line(Line::from_coords(x, y, 0., u, v, 0.)))
            .unwrap();
        sources.push(h);
        h
    };
    let driver = line(100., 0., -20., 0.);
    let divider = line(40., 0., 40., 60.);
    let cap = line(0., 60., 80., 60.);
    let left = line(0., 0., 0., 60.);
    let right = line(80., 0., 80., 60.);
    let far = [
        line(80., 60., 120., 60.),
        line(120., 60., 120., 0.),
        line(120., 0., 80., 0.),
    ];
    for (x, refs) in [
        (0., [left, driver, divider, cap]),
        (40., [right, cap, driver, divider]),
        (80., [right, far[0], far[1], far[2]]),
    ] {
        let mut path = BoundaryPath::external();
        let vertices =
            [(x, 0.), (x + 40., 0.), (x + 40., 60.), (x, 60.)].map(|(x, y)| Vector2::new(x, y));
        path.add_edge(BoundaryEdge::Polyline(PolylineEdge::new(
            vertices.to_vec(),
            true,
        )));
        path.boundary_handles = refs.to_vec();
        fill.paths.push(path);
        fill.seed_points.push(Vector2::new(x + 20., 30.));
    }
    let owner = doc.add_entity(EntityType::Hatch(Box::new(fill))).unwrap();
    for h in sources {
        doc.get_entity_mut(h)
            .unwrap()
            .common_mut()
            .reactors
            .push(owner);
    }
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("intervals.dwg");
    let out = dir.path().join("result.dwg");
    DwgWriter::write_to_file(&src, &doc).unwrap();
    // The third room is supported by the very same right wall. Moving it
    // without reconnecting the third room must not publish a dangling path.
    assert!(edit(&src, &out, request(driver, [0., 5.])).is_err());
    assert!(!out.exists());
    let Some(EntityType::Hatch(fill)) = doc.get_entity_mut(owner) else {
        panic!()
    };
    fill.paths.pop();
    fill.seed_points.pop();
    for h in far {
        doc.remove_entity(h).unwrap();
    }
    DwgWriter::write_to_file(&src, &doc).unwrap();
    let before = DwgReader::from_file(&src).unwrap().read().unwrap();
    let result = edit(&src, &out, request(driver, [0., 5.])).unwrap();
    assert_eq!(result["impact"]["modified"].as_array().unwrap().len(), 5);
    let saved = DwgReader::from_file(&out).unwrap().read().unwrap();
    let Some(EntityType::Line(l)) = saved.get_entity(driver) else {
        panic!()
    };
    assert_eq!(
        (l.start, l.end),
        (Vector3::new(100., 5., 0.), Vector3::new(-20., 5., 0.))
    );
    let Some(EntityType::Hatch(fill)) = saved.get_entity(owner) else {
        panic!()
    };
    assert_eq!(fill.paths.len(), 2);
    for path in &fill.paths {
        let [BoundaryEdge::Polyline(poly)] = path.edges.as_slice() else {
            panic!()
        };
        assert_eq!(
            poly.vertices.iter().map(|p| p.y).collect::<Vec<_>>(),
            [5., 5., 60., 60.]
        );
    }
    let back = dir.path().join("back.dwg");
    edit(&out, &back, request(driver, [0., -5.])).unwrap();
    let restored = DwgReader::from_file(&back).unwrap().read().unwrap();
    for entity in before.entities() {
        assert_eq!(restored.get_entity(entity.common().handle), Some(entity));
    }
}

#[test]
fn sloped_shared_corner_has_a_common_representable_position_in_either_order() {
    for swap in [false, true] {
        let (mut doc, ids, owner) = linked(
            &[(0., 0.), (4., 0.), (4., 3.), (2.5_f64.next_down(), 3.)],
            false,
        );
        let mut path = BoundaryPath::external();
        let points = [(4., 0.), (0., 0.), (-2.5_f64.next_up(), -3.), (4., -3.)];
        for (i, (&(x, y), &(u, v))) in points.iter().zip(points.iter().cycle().skip(1)).enumerate()
        {
            let support = if i == 0 {
                ids[0]
            } else {
                let id = doc
                    .add_entity(EntityType::Line(Line::from_coords(x, y, 0., u, v, 0.)))
                    .unwrap();
                doc.get_entity_mut(id)
                    .unwrap()
                    .common_mut()
                    .reactors
                    .push(owner);
                id
            };
            path.boundary_handles.push(support);
            path.add_edge(BoundaryEdge::Line(LineEdge {
                start: Vector2::new(x, y),
                end: Vector2::new(u, v),
            }));
        }
        let Some(EntityType::Hatch(fill)) = doc.get_entity_mut(owner) else {
            panic!()
        };
        fill.paths.push(path);
        fill.seed_points = vec![Vector2::new(3., 2.), Vector2::new(2., -1.)];
        if swap {
            fill.paths.reverse();
        }
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("input.dwg");
        let out = dir.path().join("output.dwg");
        DwgWriter::write_to_file(&src, &doc).unwrap();
        edit(&src, &out, request(ids[0], [0., 1.5])).unwrap();
        let saved = DwgReader::from_file(&out).unwrap().read().unwrap();
        let Some(EntityType::Line(wall)) = saved.get_entity(ids[0]) else {
            panic!()
        };
        assert_eq!(wall.end, Vector3::new(1.25, 1.5, 0.));
        assert_eq!(wall.start, Vector3::new(4., 1.5, 0.));
    }
}

#[test]
fn clipped_reconnect_requires_a_common_corner_and_preserves_the_overhanging_sibling() {
    let y = 50_f64;
    for (end, accept) in [(y.next_down(), true), (y.next_down().next_down(), false)] {
        let points = [
            (0., 0.),
            (100., 0.),
            (100., y),
            (75., y.next_up()),
            (75., 35.),
            (0., 35.),
        ];
        let (mut doc, ids, owner) = linked(&points, true);
        // The stored corner and the finite vertical support must both
        // admit the intersection (75, y) on the longer horizontal LINE.
        let Some(EntityType::Line(top)) = doc.get_entity_mut(ids[2]) else {
            panic!()
        };
        top.start = Vector3::new(65., y, 0.);
        let Some(EntityType::Line(vertical)) = doc.get_entity_mut(ids[3]) else {
            panic!()
        };
        vertical.end.y = end;
        let Some(EntityType::Line(driver)) = doc.get_entity_mut(ids[0]) else {
            panic!()
        };
        driver.start.x = 120.;
        let mut sibling = BoundaryPath::external();
        let far = [(200., 0.), (250., 0.), (250., y), (200., y)];
        for (&(x, y), &(u, v)) in far.iter().zip(far.iter().cycle().skip(1)) {
            let mut line = Line::from_coords(x, y, 0., u, v, 0.);
            line.start.x -= u - x;
            line.start.y -= v - y;
            line.common.reactors.push(owner);
            sibling
                .boundary_handles
                .push(doc.add_entity(EntityType::Line(line)).unwrap());
        }
        sibling.add_edge(BoundaryEdge::Polyline(PolylineEdge::new(
            far.map(|(x, y)| Vector2::new(x, y)).to_vec(),
            true,
        )));
        let Some(EntityType::Hatch(fill)) = doc.get_entity_mut(owner) else {
            panic!()
        };
        fill.paths.push(sibling);
        fill.seed_points.push(Vector2::new(225., 20.));
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("in.dwg");
        let out = dir.path().join("out.dwg");
        let back = dir.path().join("back.dwg");
        DwgWriter::write_to_file(&src, &doc).unwrap();
        let before = DwgReader::from_file(&src).unwrap().read().unwrap();
        let result = edit(&src, &out, request(ids[0], [0., 5.]));
        if !accept {
            assert!(result.is_err());
            assert!(!out.exists());
            continue;
        }
        result.unwrap();
        let saved = DwgReader::from_file(&out).unwrap().read().unwrap();
        let Some(EntityType::Hatch(original)) = before.get_entity(owner) else {
            panic!()
        };
        let Some(EntityType::Hatch(updated)) = saved.get_entity(owner) else {
            panic!()
        };
        assert_eq!(updated.paths.len(), 2);
        assert_eq!(updated.paths[1], original.paths[1]);
        assert_eq!(updated.seed_points, original.seed_points);
        let [BoundaryEdge::Polyline(poly)] = updated.paths[0].edges.as_slice() else {
            panic!()
        };
        assert_eq!(poly.vertices[0], Vector3::new(0., 5., 0.));
        assert_eq!(poly.vertices[1], Vector3::new(100., 5., 0.));
        assert_eq!(poly.vertices[3], Vector3::new(75., y.next_up(), 0.));
        for &h in original.paths[1].boundary_handles.iter().chain(&ids[2..5]) {
            assert_eq!(saved.get_entity(h), before.get_entity(h));
        }
        edit(&out, &back, request(ids[0], [0., -5.])).unwrap();
        let restored = DwgReader::from_file(&back).unwrap().read().unwrap();
        for entity in before.entities() {
            assert_eq!(restored.get_entity(entity.common().handle), Some(entity));
        }
    }
}

#[test]
fn shared_interior_picks_preserve_distinct_cuts_in_both_orders() {
    for swap in [false, true] {
        let y = 50_f64;
        let (mut doc, ids, owner) = linked(
            &[(0., 0.), (100., 0.), (100., y.next_down()), (0., y)],
            true,
        );
        for (index, a, b) in [
            (0, (0., 0.), (200., 0.)),
            (1, (100., -20.), (100., 70.)),
            (2, (0., y), (200., y)),
        ] {
            let Some(EntityType::Line(l)) = doc.get_entity_mut(ids[index]) else {
                panic!()
            };
            l.start = Vector3::new(a.0, a.1, 0.);
            l.end = Vector3::new(b.0, b.1, 0.);
        }
        let mut far = Line::from_coords(200., 0., 0., 200., y, 0.);
        far.common.reactors.push(owner);
        let right = doc.add_entity(EntityType::Line(far)).unwrap();
        let mut second = BoundaryPath::external();
        second.boundary_handles = vec![right, ids[0], ids[2], ids[1]];
        second.add_edge(BoundaryEdge::Polyline(PolylineEdge::new(
            [(100., 0.), (200., 0.), (200., y), (100., y)]
                .map(|(x, y)| Vector2::new(x, y))
                .to_vec(),
            true,
        )));
        let Some(EntityType::Hatch(fill)) = doc.get_entity_mut(owner) else {
            panic!()
        };
        fill.paths.push(second);
        fill.seed_points.push(Vector2::new(150., 20.));
        if swap {
            fill.paths.reverse();
        }
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("in.dwg");
        let out = dir.path().join("out.dwg");
        let back = dir.path().join("back.dwg");
        DwgWriter::write_to_file(&src, &doc).unwrap();
        let before = DwgReader::from_file(&src).unwrap().read().unwrap();
        edit(&src, &out, request(ids[1], [0.5, 0.])).unwrap();
        let next = DwgReader::from_file(&out).unwrap().read().unwrap();
        let Some(EntityType::Hatch(fill)) = next.get_entity(owner) else {
            panic!()
        };
        for (path, top) in fill.paths.iter().zip(if swap {
            [y, y.next_down()]
        } else {
            [y.next_down(), y]
        }) {
            let [BoundaryEdge::Polyline(poly)] = path.edges.as_slice() else {
                panic!()
            };
            assert!(poly.vertices.contains(&Vector3::new(100.5, top, 0.)));
        }
        edit(&out, &back, request(ids[1], [-0.5, 0.])).unwrap();
        let restored = DwgReader::from_file(&back).unwrap().read().unwrap();
        for entity in before.entities() {
            assert_eq!(restored.get_entity(entity.common().handle), Some(entity));
        }
    }
}

#[test]
fn legacy_dimension_reactor_is_frozen_only_on_a_stationary_support() {
    for moving in [false, true] {
        let (mut doc, ids, _) = linked(&[(0., 0.), (100., 0.), (100., 50.), (0., 50.)], true);
        let remote = doc
            .add_entity(EntityType::Line(Line::from_coords(
                200., 0., 0., 300., 0., 0.,
            )))
            .unwrap();
        let mut d = DimensionAligned::new(Vector3::new(200., 0., 0.), Vector3::new(300., 0., 0.));
        d.set_offset(10.);
        d.base.definition_point = d.definition_point;
        d.base.actual_measurement = 100.;
        let dim = doc
            .add_entity(EntityType::Dimension(Box::new(Dimension::Aligned(d))))
            .unwrap();
        doc.build_dimension_block(dim).unwrap();
        let id = doc
            .associate_dimension_point(dim, 0, remote, DimensionOsnap::Start)
            .unwrap();
        let edge = if moving { ids[1] } else { ids[2] };
        doc.get_entity_mut(edge)
            .unwrap()
            .common_mut()
            .reactors
            .push(id);
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("input.dwg");
        let out = dir.path().join("saved.dwg");
        DwgWriter::write_to_file(&src, &doc).unwrap();
        let before = DwgReader::from_file(&src).unwrap().read().unwrap();
        let result = edit(&src, &out, request(ids[0], [0., 5.]));
        if moving {
            assert!(result.is_err());
            assert!(!out.exists());
            continue;
        }
        result.unwrap();
        let saved = DwgReader::from_file(&out).unwrap().read().unwrap();
        assert_eq!(before.objects.get(&id), saved.objects.get(&id));
        for h in [dim, remote, edge] {
            assert_eq!(before.get_entity(h), saved.get_entity(h));
        }
    }
}

fn notched_ring(extra_source: bool) -> (CadDocument, Vec<Handle>, Handle) {
    let points = [
        (0., 0.),
        (30., 0.),
        (30., 10.),
        (70., 10.),
        (70., 0.),
        (100., 0.),
        (100., 50.),
        (0., 50.),
    ];
    let (mut doc, ids, hatch) = linked(&points, true);
    // The reversed driver supports both feet of the notch, with an overhang at either end.
    let Some(EntityType::Line(driver)) = doc.get_entity_mut(ids[0]) else {
        panic!()
    };
    driver.start = Vector3::new(120., 0., 0.);
    driver.end = Vector3::new(-20., 0., 0.);
    if extra_source {
        let Some(EntityType::Line(extra)) = doc.get_entity_mut(ids[4]) else {
            panic!()
        };
        extra.start = Vector3::new(250., 80., 0.);
        extra.end = Vector3::new(200., 80., 0.);
    } else {
        let Some(EntityType::Hatch(fill)) = doc.get_entity_mut(hatch) else {
            panic!()
        };
        fill.paths[0].boundary_handles.retain(|&h| h != ids[4]);
        doc.remove_entity(ids[4]).unwrap();
    }
    (doc, ids, hatch)
}

#[test]
fn same_ring_reconnect_moves_both_disjoint_intervals_of_one_clipped_line() {
    let (doc, ids, hatch) = notched_ring(false);
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("input.dwg");
    let out = dir.path().join("moved.dwg");
    let back = dir.path().join("restored.dwg");
    DwgWriter::write_to_file(&src, &doc).unwrap();
    let before = DwgReader::from_file(&src).unwrap().read().unwrap();
    let result = edit(&src, &out, request(ids[0], [0., 5.])).unwrap();
    assert_eq!(result["associations_updated"], true);
    let moved = DwgReader::from_file(&out).unwrap().read().unwrap();
    let Some(EntityType::Hatch(fill)) = moved.get_entity(hatch) else {
        panic!()
    };
    assert!(fill.is_associative);
    assert_eq!(fill.seed_points, [Vector2::new(50., 20.)]);
    assert_eq!(fill.paths.len(), 1);
    assert_eq!(
        fill.paths[0].boundary_handles,
        [ids[1], ids[2], ids[3], ids[5], ids[6], ids[7], ids[0]]
    );
    let [BoundaryEdge::Polyline(poly)] = fill.paths[0].edges.as_slice() else {
        panic!()
    };
    let expected = [
        (0., 5.),
        (30., 5.),
        (30., 10.),
        (70., 10.),
        (70., 5.),
        (100., 5.),
        (100., 50.),
        (0., 50.),
    ]
    .map(|(x, y)| Vector3::new(x, y, 0.));
    assert_eq!(poly.vertices, expected);
    for i in [0, 1, 2, 3, 5, 6, 7] {
        let Some(EntityType::Line(line)) = moved.get_entity(ids[i]) else {
            panic!()
        };
        assert_eq!(line.common.reactors, [hatch]);
        if i == 0 {
            assert_eq!(line.start, Vector3::new(120., 5., 0.));
            assert_eq!(line.end, Vector3::new(-20., 5., 0.));
        } else {
            assert_eq!(line.start, expected[(i + 1) % expected.len()]);
            assert_eq!(line.end, expected[i]);
        }
    }
    edit(&out, &back, request(ids[0], [0., -5.])).unwrap();
    let restored = DwgReader::from_file(&back).unwrap().read().unwrap();
    for entity in before.entities() {
        assert_eq!(restored.get_entity(entity.common().handle), Some(entity));
    }
}

#[test]
fn same_ring_reconnect_refuses_a_source_contributing_to_neither_interval() {
    let (doc, ids, _) = notched_ring(true);
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("input.dwg");
    let out = dir.path().join("rejected.dwg");
    DwgWriter::write_to_file(&src, &doc).unwrap();
    let original = std::fs::read(&src).unwrap();
    assert!(edit(&src, &out, request(ids[0], [0., 5.])).is_err());
    assert!(!out.exists());
    assert_eq!(std::fs::read(&src).unwrap(), original);
}

#[test]
fn nested_support_cut_is_frozen_and_independent_of_handle_order() {
    for reversed in [true, false] {
        let (mut doc, ids, hatch) = notched_ring(false);
        let mut short = Line::from_coords(60., 0., 0., 75., 0., 0.);
        short.common.reactors.push(hatch);
        let short = doc.add_entity(EntityType::Line(short)).unwrap();
        let Some(EntityType::Hatch(fill)) = doc.get_entity_mut(hatch) else {
            panic!()
        };
        let path = &mut fill.paths[0];
        path.boundary_handles.push(short);
        if reversed {
            path.boundary_handles.reverse();
        }
        let [BoundaryEdge::Polyline(poly)] = path.edges.as_mut_slice() else {
            panic!()
        };
        poly.vertices.insert(5, Vector3::new(75., 0., 0.));
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("input.dwg");
        let out = dir.path().join("moved.dwg");
        let bad = dir.path().join("bad.dwg");
        DwgWriter::write_to_file(&src, &doc).unwrap();
        let before = DwgReader::from_file(&src).unwrap().read().unwrap();
        edit(&src, &out, request(ids[6], [0., 2.])).unwrap();
        let saved = DwgReader::from_file(&out).unwrap().read().unwrap();
        for h in [ids[0], short] {
            assert_eq!(before.get_entity(h), saved.get_entity(h));
            assert!(edit(&src, &bad, request(h, [0., 2.])).is_err());
            assert!(!bad.exists());
        }
        // Sliding the notch over the cut would change the shared interval
        // even though both physical horizontal lines remain stationary.
        assert!(edit(&src, &bad, request(ids[3], [1., 0.])).is_err());
        assert!(!bad.exists());
    }
}

fn fixed_polyline_room() -> (CadDocument, Handle, Handle, Handle) {
    let (mut doc, ids, hatch) = linked(&[(0., 0.), (100., 0.), (100., 50.), (0., 50.)], true);
    // Three HATCH edges use distinct stretches of one open, reversed polyline.
    let mut poly = acadrust::LwPolyline::from_points(vec![
        Vector2::new(0., -10.),
        Vector2::new(0., 50.),
        Vector2::new(100., 50.),
        Vector2::new(100., -10.),
    ]);
    poly.common.reactors.push(hatch);
    let side = doc.add_entity(EntityType::LwPolyline(poly)).unwrap();
    let Some(EntityType::Hatch(fill)) = doc.get_entity_mut(hatch) else {
        panic!()
    };
    fill.paths[0].boundary_handles = vec![side, ids[0]];
    for &h in &ids[1..] {
        doc.remove_entity(h).unwrap();
    }
    (doc, ids[0], side, hatch)
}

#[test]
fn clipped_open_polyline_stays_fixed_across_reconnect_and_reverse() {
    let (doc, wall, side, hatch) = fixed_polyline_room();
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("input.dwg");
    let out = dir.path().join("moved.dwg");
    let back = dir.path().join("restored.dwg");
    DwgWriter::write_to_file(&src, &doc).unwrap();
    let before = DwgReader::from_file(&src).unwrap().read().unwrap();
    edit(&src, &out, request(wall, [0., -5.])).unwrap();
    let saved = DwgReader::from_file(&out).unwrap().read().unwrap();
    assert_eq!(saved.get_entity(side), before.get_entity(side));
    assert_eq!(saved.get_entity(side).unwrap().common().reactors, [hatch]);
    let Some(EntityType::Line(line)) = saved.get_entity(wall) else {
        panic!()
    };
    assert_eq!(line.start, Vector3::new(100., -5., 0.));
    assert_eq!(line.end, Vector3::new(0., -5., 0.));
    let Some(EntityType::Hatch(fill)) = saved.get_entity(hatch) else {
        panic!()
    };
    assert!(fill.is_associative);
    assert_eq!(fill.paths[0].boundary_handles, [side, wall]);
    assert_eq!(fill.seed_points, [Vector2::new(50., 20.)]);
    let [BoundaryEdge::Polyline(path)] = fill.paths[0].edges.as_slice() else {
        panic!()
    };
    assert_eq!(
        path.vertices,
        [
            line.end,
            line.start,
            Vector3::new(100., 50., 0.),
            Vector3::new(0., 50., 0.)
        ]
    );
    edit(&out, &back, request(wall, [0., 5.])).unwrap();
    let restored = DwgReader::from_file(&back).unwrap().read().unwrap();
    for entity in before.entities() {
        assert_eq!(restored.get_entity(entity.common().handle), Some(entity));
    }
}

#[test]
fn clipped_open_polyline_rejects_extrapolation_ambiguity_bulges_and_overlapping_closure() {
    for case in ["extrapolation", "ambiguous", "bulge", "closed", "offset"] {
        let (mut doc, wall, side, _) = fixed_polyline_room();
        let Some(EntityType::LwPolyline(poly)) = doc.get_entity_mut(side) else {
            panic!()
        };
        let mut dy = -5.;
        match case {
            "extrapolation" => dy = -11.,
            "ambiguous" => poly.add_point(Vector2::new(100., 60.)),
            "bulge" => poly.vertices[0].bulge = 1.,
            "closed" => { poly.close(); dy = -10.; }
            "offset" => poly.elevation = 1.,
            _ => unreachable!(),
        }
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("input.dwg");
        let out = dir.path().join("rejected.dwg");
        DwgWriter::write_to_file(&src, &doc).unwrap();
        let original = std::fs::read(&src).unwrap();
        assert!(edit(&src, &out, request(wall, [0., dy])).is_err(), "{case}");
        assert!(!out.exists(), "{case}");
        assert_eq!(std::fs::read(&src).unwrap(), original);
    }
}

#[test]
fn clipped_picks_slide_between_a_nested_source_and_a_stationary_sibling() {
    let (mut doc, ids, owner) = notched_ring(false);
    let Some(EntityType::Line(bottom)) = doc.get_entity_mut(ids[0]) else {
        panic!()
    };
    bottom.start.x = 100.;
    let mut short = Line::from_coords(60., 0., 0., 75., 0., 0.);
    short.common.reactors.push(owner);
    let short = doc.add_entity(EntityType::Line(short)).unwrap();
    let mut sibling = BoundaryPath::external();
    let points = [(0., 50.), (30., 50.), (30., 70.), (0., 70.)];
    sibling.boundary_handles.push(ids[6]);
    for (&(x, y), &(u, v)) in points.iter().zip(points.iter().cycle().skip(1)).skip(1) {
        let mut l = Line::from_coords(x, y, 0., u, v, 0.);
        l.common.reactors.push(owner);
        sibling
            .boundary_handles
            .push(doc.add_entity(EntityType::Line(l)).unwrap());
    }
    sibling.add_edge(BoundaryEdge::Polyline(PolylineEdge::new(
        points.map(|(x, y)| Vector2::new(x, y)).to_vec(),
        true,
    )));
    let Some(EntityType::Hatch(fill)) = doc.get_entity_mut(owner) else {
        panic!()
    };
    fill.paths.push(sibling);
    fill.seed_points.push(Vector2::new(10., 60.));
    let path = &mut fill.paths[0];
    path.boundary_handles.push(short);
    let [BoundaryEdge::Polyline(poly)] = path.edges.as_mut_slice() else {
        panic!()
    };
    poly.vertices.insert(5, Vector3::new(75., 0., 0.));

    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("input.dwg");
    let out = dir.path().join("moved.dwg");
    let back = dir.path().join("restored.dwg");
    DwgWriter::write_to_file(&src, &doc).unwrap();
    let before = DwgReader::from_file(&src).unwrap().read().unwrap();
    let driver = ids[5];
    for dx in [1., -26.] {
        assert!(edit(&src, &out, request(driver, [dx, 0.])).is_err());
        assert!(!out.exists());
    }
    edit(&src, &out, request(driver, [-2., 0.])).unwrap();
    let moved = DwgReader::from_file(&out).unwrap().read().unwrap();
    let Some(EntityType::Hatch(original)) = before.get_entity(owner) else {
        panic!()
    };
    let Some(EntityType::Hatch(saved)) = moved.get_entity(owner) else {
        panic!()
    };
    let mut expected = original.paths.clone();
    let [BoundaryEdge::Polyline(poly)] = expected[0].edges.as_mut_slice() else {
        panic!()
    };
    poly.vertices[6].x = 98.;
    poly.vertices[7].x = 98.;
    assert_eq!(saved.paths, expected);
    assert_eq!(saved.seed_points, original.seed_points);
    edit(&out, &back, request(driver, [2., 0.])).unwrap();
    let restored = DwgReader::from_file(&back).unwrap().read().unwrap();
    for e in before.entities() {
        let h = e.common().handle;
        if h != owner && h != driver {
            assert_eq!(moved.get_entity(h), Some(e));
        }
        assert_eq!(restored.get_entity(h), Some(e));
    }
}

#[test]
fn nested_line_stretches_at_a_remote_or_common_endpoint_and_reverses() {
    for (paired, reversed) in [(false, false), (false, true), (true, false), (true, true)] {
        let (mut doc, ids, owner) = notched_ring(false);
        let Some(EntityType::Line(long)) = doc.get_entity_mut(ids[0]) else {
            panic!()
        };
        long.start.x = 100.;
        let (a, b) = if paired { (75., 100.) } else { (60., 75.) };
        let mut short = Line::from_coords(a, 0., 0., b, 0., 0.);
        short.common.reactors.push(owner);
        let short = doc.add_entity(EntityType::Line(short)).unwrap();
        let Some(EntityType::Hatch(fill)) = doc.get_entity_mut(owner) else {
            panic!()
        };
        let path = &mut fill.paths[0];
        path.boundary_handles.push(short);
        if reversed {
            path.boundary_handles.reverse();
        }
        let [BoundaryEdge::Polyline(poly)] = path.edges.as_mut_slice() else {
            panic!()
        };
        poly.vertices.insert(5, Vector3::new(75., 0., 0.));
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("input.dwg");
        let out = dir.path().join("moved.dwg");
        let back = dir.path().join("restored.dwg");
        DwgWriter::write_to_file(&src, &doc).unwrap();
        let before = DwgReader::from_file(&src).unwrap().read().unwrap();
        let driver = ids[5];
        for (h, delta) in [
            (driver, [-25., 0.]),
            (driver, [-26., 0.]),
            (short, [0., 1.]),
            (ids[0], [0., 1.]),
        ] {
            assert!(edit(&src, &out, request(h, delta)).is_err());
            assert!(!out.exists());
        }
        edit(&src, &out, request(driver, [2., 0.])).unwrap();
        let moved = DwgReader::from_file(&out).unwrap().read().unwrap();
        let Some(EntityType::Hatch(original)) = before.get_entity(owner) else {
            panic!()
        };
        let Some(EntityType::Hatch(saved)) = moved.get_entity(owner) else {
            panic!()
        };
        let mut paths = original.paths.clone();
        let [BoundaryEdge::Polyline(poly)] = paths[0].edges.as_mut_slice() else {
            panic!()
        };
        poly.vertices[6].x = 102.;
        poly.vertices[7].x = 102.;
        assert_eq!(saved.paths, paths);
        assert_eq!(saved.seed_points, original.seed_points);
        assert!(saved.is_associative);
        let Some(EntityType::Line(long)) = moved.get_entity(ids[0]) else {
            panic!()
        };
        assert_eq!(long.start, Vector3::new(102., 0., 0.));
        assert_eq!(long.end, Vector3::new(-20., 0., 0.));
        let Some(EntityType::Line(inner)) = moved.get_entity(short) else {
            panic!()
        };
        assert_eq!(inner.start, Vector3::new(a, 0., 0.));
        assert_eq!(
            inner.end,
            Vector3::new(if paired { 102. } else { b }, 0., 0.)
        );
        assert_eq!(inner.common.reactors, [owner]);
        edit(&out, &back, request(driver, [-2., 0.])).unwrap();
        let restored = DwgReader::from_file(&back).unwrap().read().unwrap();
        for e in before.entities() {
            let h = e.common().handle;
            if ![owner, ids[0], driver, ids[6]].contains(&h) && !(paired && h == short) {
                assert_eq!(moved.get_entity(h), Some(e));
            }
            assert_eq!(restored.get_entity(h), Some(e));
        }
    }
}

#[path = "finite.rs"]
mod finite;
#[path = "textbox.rs"]
mod textbox;

#[path = "driver_cuts.rs"]
mod driver_cuts;

#[path = "closed_support.rs"]
mod closed_support;
