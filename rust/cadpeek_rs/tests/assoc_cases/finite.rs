use super::*;

#[test]
fn stretched_line_retains_the_original_rounded_far_end() {
    let y = 50_f64;
    for (far, accept) in [(y.next_down(), true), (y.next_down().next_down(), false)] {
        let (mut doc, ids, owner) =
            linked(&[(0., 0.), (100., 0.), (100., y.next_up()), (0., y)], true);
        let Some(EntityType::Line(right)) = doc.get_entity_mut(ids[1]) else {
            panic!()
        };
        right.start.y = far;
        let Some(EntityType::Line(top)) = doc.get_entity_mut(ids[2]) else {
            panic!()
        };
        top.end.y = y;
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
        let Some(EntityType::Line(right)) = saved.get_entity(ids[1]) else {
            panic!()
        };
        assert_eq!(right.start, Vector3::new(100., far, 0.));
        assert_eq!(right.end, Vector3::new(100., 5., 0.));
        let Some(EntityType::Hatch(fill)) = saved.get_entity(owner) else {
            panic!()
        };
        let [BoundaryEdge::Polyline(poly)] = fill.paths[0].edges.as_slice() else {
            panic!()
        };
        assert_eq!(poly.vertices[2], Vector3::new(100., y.next_up(), 0.));
        edit(&out, &back, request(ids[0], [0., -5.])).unwrap();
        let restored = DwgReader::from_file(&back).unwrap().read().unwrap();
        for entity in before.entities() {
            assert_eq!(restored.get_entity(entity.common().handle), Some(entity));
        }
    }
}

#[test]
fn interior_cut_requires_a_proper_crossing_and_a_common_witness() {
    // The slope is y = x - 60. At x = 80 one step spans four y steps.
    // The adjacent coordinate boxes of a pick and its common witness
    // can therefore cover 2 * (4 + 1) steps, but not one more.
    let y = f64::from_bits(20_f64.to_bits() - 10);
    for (pick, lower, accept) in [
        (y, -10., true),
        (y.next_down(), -10., false),
        (y, 21., false),
    ] {
        let (mut doc, ids, owner) = linked(
            &[(0., 0.), (60., 0.), (80., pick), (80., 50.), (0., 50.)],
            true,
        );
        let Some(EntityType::Line(slope)) = doc.get_entity_mut(ids[1]) else {
            panic!()
        };
        slope.start = Vector3::new(100., 40., 0.);
        slope.end = Vector3::new(40., -20., 0.);
        let Some(EntityType::Line(vertical)) = doc.get_entity_mut(ids[2]) else {
            panic!()
        };
        vertical.end.y = lower;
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
        let Some(EntityType::Hatch(fill)) = saved.get_entity(owner) else {
            panic!()
        };
        let [BoundaryEdge::Polyline(poly)] = fill.paths[0].edges.as_slice() else {
            panic!()
        };
        assert_eq!(poly.vertices[1], Vector3::new(65., 5., 0.));
        assert_eq!(poly.vertices[2], Vector3::new(80., pick, 0.));
        for &h in &ids[1..=3] {
            assert_eq!(saved.get_entity(h), before.get_entity(h));
        }
        edit(&out, &back, request(ids[0], [0., -5.])).unwrap();
        let restored = DwgReader::from_file(&back).unwrap().read().unwrap();
        for entity in before.entities() {
            assert_eq!(restored.get_entity(entity.common().handle), Some(entity));
        }
    }
}

fn braced_room(reverse: bool) -> (CadDocument, Handle, Handle, Handle) {
    let (mut doc, driver, chain, owner) = fixed_polyline_room();
    let Some(EntityType::LwPolyline(poly)) = doc.get_entity_mut(chain) else {
        panic!()
    };
    poly.vertices[0].location.y = 0.;
    poly.vertices[3].location.y = 0.;
    if reverse {
        poly.vertices.reverse();
    }
    let Some(EntityType::Hatch(fill)) = doc.get_entity_mut(owner) else {
        panic!()
    };
    if reverse {
        fill.elevation = 3.25;
        fill.paths[0].boundary_handles.reverse();
    }
    let [BoundaryEdge::Polyline(outline)] = fill.paths[0].edges.as_mut_slice() else {
        panic!()
    };
    outline.vertices[1].x = 100_f64.next_down();
    outline.vertices[2].y = 50_f64.next_up();
    outline.vertices.rotate_left(2);
    (doc, driver, chain, owner)
}

#[test]
fn closing_line_extends_both_polyline_ends_and_keeps_independent_picks() {
    for reverse in [true, false] {
        let (doc, driver, chain, owner) = braced_room(reverse);
        let dir = tempfile::tempdir().unwrap();
        let mut src = dir.path().join("input.dwg");
        DwgWriter::write_to_file(&src, &doc).unwrap();
        let before = DwgReader::from_file(&src).unwrap().read().unwrap();
        let Some(EntityType::LwPolyline(original)) = before.get_entity(chain) else {
            panic!()
        };
        for (i, (dy, y)) in [(-5., -5.), (10., 5.), (-5., 0.)].into_iter().enumerate() {
            let out = dir.path().join(format!("step{i}.dwg"));
            edit(&src, &out, request(driver, [0., dy])).unwrap();
            let saved = DwgReader::from_file(&out).unwrap().read().unwrap();
            let Some(EntityType::LwPolyline(actual)) = saved.get_entity(chain) else {
                panic!()
            };
            let mut expected = original.vertices.clone();
            expected[0].location.y = y;
            expected[3].location.y = y;
            assert_eq!(actual.vertices, expected);
            assert_eq!(actual.common.reactors, [owner]);
            let Some(EntityType::Hatch(fill)) = saved.get_entity(owner) else {
                panic!()
            };
            let [BoundaryEdge::Polyline(outline)] = fill.paths[0].edges.as_slice() else {
                panic!()
            };
            assert_eq!(fill.elevation, if reverse { 3.25 } else { 0. });
            assert_eq!(
                outline.vertices[3],
                Vector3::new(100_f64.next_down(), y, 0.)
            );
            assert_eq!(outline.vertices[0].y, 50_f64.next_up());
            if y == 0. {
                for e in before.entities() {
                    assert_eq!(saved.get_entity(e.common().handle), Some(e));
                }
            }
            src = out;
        }
    }
}

#[test]
fn closing_line_refuses_stale_picks_tangential_slides_or_shared_polyline() {
    let dir = tempfile::tempdir().unwrap();
    for case in [
        "stale",
        "tangential",
        "seed",
        "shared",
        "short",
        "width",
        "bulge",
    ] {
        let (mut doc, driver, chain, owner) = braced_room(false);
        let mut delta = [0., -5.];
        let Some(EntityType::LwPolyline(poly)) = doc.get_entity_mut(chain) else {
            panic!()
        };
        match case {
            "stale" => {
                let Some(EntityType::Hatch(fill)) = doc.get_entity_mut(owner) else {
                    panic!()
                };
                let [BoundaryEdge::Polyline(outline)] = fill.paths[0].edges.as_mut_slice() else {
                    panic!()
                };
                outline.vertices[3].x = 100_f64.next_down().next_down();
            }
            "tangential" => delta = [1., 0.],
            "seed" => delta[1] = 25.,
            "shared" => poly.common.reactors.push(driver),
            "short" => poly.vertices[0].location.y = 1.,
            "width" => poly.vertices[0].start_width = 2.,
            "bulge" => poly.vertices[1].bulge = 1.,
            _ => unreachable!(),
        }
        let src = dir.path().join(format!("{case}.dwg"));
        let out = dir.path().join("reject.dwg");
        DwgWriter::write_to_file(&src, &doc).unwrap();
        let original = std::fs::read(&src).unwrap();
        assert!(edit(&src, &out, request(driver, delta)).is_err(), "{case}");
        assert!(!out.exists());
        assert_eq!(std::fs::read(&src).unwrap(), original);
    }
}

#[test]
fn closing_line_intersects_oblique_ends_in_both_directions() {
    let (mut doc, driver, chain, owner) = braced_room(false);
    let Some(EntityType::LwPolyline(poly)) = doc.get_entity_mut(chain) else {
        panic!()
    };
    poly.vertices[1].location.x = 25.;
    poly.vertices[2].location.x = 75.;
    let Some(EntityType::Hatch(fill)) = doc.get_entity_mut(owner) else {
        panic!()
    };
    let [BoundaryEdge::Polyline(outline)] = fill.paths[0].edges.as_mut_slice() else {
        panic!()
    };
    outline.vertices[0].x = 75.;
    outline.vertices[1].x = 25.;
    outline.vertices[3].x = 100.;
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("in.dwg");
    DwgWriter::write_to_file(&src, &doc).unwrap();
    let before = DwgReader::from_file(&src).unwrap().read().unwrap();
    for dy in [-10., 10.] {
        let out = dir.path().join(format!("{dy}.dwg"));
        let back = dir.path().join(format!("undo{dy}.dwg"));
        edit(&src, &out, request(driver, [0., dy])).unwrap();
        let saved = DwgReader::from_file(&out).unwrap().read().unwrap();
        let Some(EntityType::LwPolyline(side)) = saved.get_entity(chain) else {
            panic!()
        };
        let Some(EntityType::Line(wall)) = saved.get_entity(driver) else {
            panic!()
        };
        assert_eq!(wall.end, Vector3::new(dy / 2., dy, 0.));
        assert_eq!(wall.start, Vector3::new(100. - dy / 2., dy, 0.));
        assert_eq!(
            side.vertices[0].location,
            Vector2::new(wall.end.x, wall.end.y)
        );
        assert_eq!(
            side.vertices[3].location,
            Vector2::new(wall.start.x, wall.start.y)
        );
        edit(&out, &back, request(driver, [0., -dy])).unwrap();
        let restored = DwgReader::from_file(&back).unwrap().read().unwrap();
        for e in before.entities() {
            assert_eq!(restored.get_entity(e.common().handle), Some(e));
        }
    }
}

#[test]
fn clipped_line_cannot_acquire_both_fixed_polyline_ends_on_reopen() {
    // On reopening there is no way to tell a newly coincident pair
    // from an original joined corner. The inverse would trim both ends.
    let (doc, driver, _, _) = fixed_polyline_room();
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("input.dwg");
    let out = dir.path().join("out.dwg");
    DwgWriter::write_to_file(&src, &doc).unwrap();
    let original = std::fs::read(&src).unwrap();
    assert!(edit(&src, &out, request(driver, [0., -10.])).is_err());
    assert!(!out.exists());
    assert_eq!(std::fs::read(&src).unwrap(), original);
}

#[test]
fn fixed_span_rounding_requires_real_finite_crossings_at_both_ends() {
    let x = 100_f64;
    for (end, pick, accept) in [
        (x, x.next_up(), true),
        (x, x.next_up().next_up(), false),
        (x.next_down(), x.next_down(), false),
    ] {
        let (mut doc, wall, side, owner) = fixed_polyline_room();
        let Some(EntityType::Line(driver)) = doc.get_entity_mut(wall) else {
            panic!()
        };
        driver.start.x = end;
        let Some(EntityType::Hatch(fill)) = doc.get_entity_mut(owner) else {
            panic!()
        };
        let [BoundaryEdge::Polyline(path)] = fill.paths[0].edges.as_mut_slice() else {
            panic!()
        };
        path.vertices[1].x = pick;
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("input.dwg");
        let out = dir.path().join("output.dwg");
        let back = dir.path().join("return.dwg");
        DwgWriter::write_to_file(&src, &doc).unwrap();
        let before = DwgReader::from_file(&src).unwrap().read().unwrap();
        let result = edit(&src, &out, request(wall, [0., -5.]));
        if !accept {
            assert!(result.is_err());
            assert!(!out.exists());
            continue;
        }
        result.unwrap();
        let saved = DwgReader::from_file(&out).unwrap().read().unwrap();
        assert_eq!(saved.get_entity(side), before.get_entity(side));
        let Some(EntityType::Hatch(fill)) = saved.get_entity(owner) else {
            panic!()
        };
        let [BoundaryEdge::Polyline(path)] = fill.paths[0].edges.as_slice() else {
            panic!()
        };
        assert_eq!(path.vertices[1], Vector3::new(pick, -5., 0.));
        edit(&out, &back, request(wall, [0., 5.])).unwrap();
        let restored = DwgReader::from_file(&back).unwrap().read().unwrap();
        for entity in before.entities() {
            assert_eq!(restored.get_entity(entity.common().handle), Some(entity));
        }
    }
}

#[test]
fn shallow_crossing_rounds_to_the_same_height_as_a_line_endpoint() {
    let y = 50_f64;
    let high = f64::from_bits(y.to_bits() + 4);
    for (end, accept) in [(high, true), (y.next_down(), false)] {
        let (mut doc, ids, _) = linked(&[(0., 0.), (100., 0.), (100., y), (0., y)], true);
        // The top LINE crosses the left side one ULP above the stored
        // corner. A side that stops below that crossing cannot support it.
        let Some(EntityType::Line(top)) = doc.get_entity_mut(ids[2]) else {
            panic!()
        };
        top.start = Vector3::new(-200., high, 0.);
        let Some(EntityType::Line(left)) = doc.get_entity_mut(ids[3]) else {
            panic!()
        };
        left.end.y = end;
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("input.dwg");
        let out = dir.path().join("moved.dwg");
        let back = dir.path().join("undo.dwg");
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
        assert_eq!(before.get_entity(ids[2]), saved.get_entity(ids[2]));
        edit(&out, &back, request(ids[0], [0., -5.])).unwrap();
        let restored = DwgReader::from_file(&back).unwrap().read().unwrap();
        for entity in before.entities() {
            assert_eq!(restored.get_entity(entity.common().handle), Some(entity));
        }
    }
}

#[test]
fn oblique_fixed_cut_preserves_the_stored_intersection_residual() {
    // Along x = y - 30 the y coordinate has twice the spacing of x.
    // The two independent rounding boxes meet at six x steps, not seven.
    let x = f64::from_bits(20_f64.to_bits() + 6);
    for pick in [x, x.next_up()] {
        let (mut doc, ids, owner) = linked(
            &[(pick, 50.), (100., 50.), (100., 0.), (0., 0.), (0., 30.)],
            true,
        );
        let Some(EntityType::Line(wall)) = doc.get_entity_mut(ids[0]) else {
            panic!()
        };
        wall.end.x = -10.;
        let mut chain = acadrust::LwPolyline::from_points(
            [(100., 70.), (100., 0.), (0., 0.), (0., 30.), (30., 60.)]
                .map(|(u, v)| Vector2::new(u, v))
                .to_vec(),
        );
        chain.common.reactors.push(owner);
        let side = doc.add_entity(EntityType::LwPolyline(chain)).unwrap();
        let Some(EntityType::Hatch(fill)) = doc.get_entity_mut(owner) else {
            panic!()
        };
        fill.paths[0].boundary_handles = vec![ids[0], side];
        for &id in &ids[1..] {
            doc.remove_entity(id).unwrap();
        }
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("input.dwg");
        let out = dir.path().join("changed.dwg");
        let back = dir.path().join("restored.dwg");
        DwgWriter::write_to_file(&src, &doc).unwrap();
        let before = DwgReader::from_file(&src).unwrap().read().unwrap();
        let result = edit(&src, &out, request(ids[0], [0., 5.]));
        if pick != x {
            assert!(result.is_err());
            assert!(!out.exists());
            continue;
        }
        result.unwrap();
        let saved = DwgReader::from_file(&out).unwrap().read().unwrap();
        assert_eq!(saved.get_entity(side), before.get_entity(side));
        let Some(EntityType::Hatch(fill)) = saved.get_entity(owner) else {
            panic!()
        };
        let [BoundaryEdge::Polyline(path)] = fill.paths[0].edges.as_slice() else {
            panic!()
        };
        assert_eq!(path.vertices[0], Vector3::new(x + 5., 55., 0.));
        edit(&out, &back, request(ids[0], [0., -5.])).unwrap();
        let restored = DwgReader::from_file(&back).unwrap().read().unwrap();
        for e in before.entities() {
            assert_eq!(restored.get_entity(e.common().handle), Some(e));
        }
    }
}

#[test]
fn non_polyline_line_hatch_reconnects_over_shared_fixed_polyline_and_overhang() {
    // Non-polyline straight-edge HATCH (4 BoundaryEdge::Line edges, 2 source handles:
    // 1 overhanging moving LINE + 1 fixed open 3-segment LWPOLYLINE).
    let (mut doc, ids, owner) = linked(&[(0., 0.), (100., 0.), (100., 50.), (0., 50.)], false);
    let Some(EntityType::Line(wall)) = doc.get_entity_mut(ids[0]) else {
        panic!()
    };
    wall.start.x = -10.;
    wall.end.x = 120.;
    let mut chain = acadrust::LwPolyline::from_points(
        [(100., -10.), (100., 50.), (0., 50.), (0., -10.)]
            .map(|(u, v)| Vector2::new(u, v))
            .to_vec(),
    );
    chain.common.reactors.push(owner);
    let side = doc.add_entity(EntityType::LwPolyline(chain)).unwrap();
    let Some(EntityType::Hatch(fill)) = doc.get_entity_mut(owner) else {
        panic!()
    };
    assert!(!fill.paths[0].is_polyline());
    assert_eq!(fill.paths[0].edges.len(), 4);
    fill.paths[0].boundary_handles = vec![ids[0], side];
    for &id in &ids[1..] {
        doc.remove_entity(id).unwrap();
    }
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("input.dwg");
    let out = dir.path().join("moved.dwg");
    let back = dir.path().join("restored.dwg");
    DwgWriter::write_to_file(&src, &doc).unwrap();
    let before = DwgReader::from_file(&src).unwrap().read().unwrap();
    edit(&src, &out, request(ids[0], [0., 5.])).unwrap();
    let saved = DwgReader::from_file(&out).unwrap().read().unwrap();
    assert_eq!(saved.get_entity(side), before.get_entity(side));
    let Some(EntityType::Hatch(fill)) = saved.get_entity(owner) else {
        panic!()
    };
    assert_eq!(fill.paths[0].boundary_handles, vec![ids[0], side]);
    let BoundaryEdge::Line(bottom) = &fill.paths[0].edges[0] else {
        panic!()
    };
    assert_eq!(bottom.start, Vector2::new(0., 5.));
    assert_eq!(bottom.end, Vector2::new(100., 5.));
    edit(&out, &back, request(ids[0], [0., -5.])).unwrap();
    let restored = DwgReader::from_file(&back).unwrap().read().unwrap();
    for e in before.entities() {
        assert_eq!(restored.get_entity(e.common().handle), Some(e));
    }
}
