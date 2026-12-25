use super::*;
use acadrust::{
    entities::{
        hatch::{BoundaryEdge, BoundaryPath, LineEdge},
        Hatch,
    },
    Vector2,
};

pub(super) fn rooms(skew: f64) -> (CadDocument, Handle, [Handle; 2], [Handle; 3]) {
    let (mut doc, lines, first, dims) = super::chain::box_with_dimensions();
    let mut path = BoundaryPath::external();
    for (i, (x, y, u, v)) in [
        (0., 0., 0., 80.),
        (0., 80., -100., 80. + skew),
        (-100., 80. + skew, -100., 0.),
        (-100., 0., 0., 0.),
    ]
    .into_iter()
    .enumerate()
    {
        let h = if i == 0 {
            lines[0]
        } else {
            doc.add_entity(EntityType::Line(Line::from_coords(x, y, 0., u, v, 0.)))
                .unwrap()
        };
        path.boundary_handles.push(h);
        path.add_edge(BoundaryEdge::Line(LineEdge {
            start: Vector2::new(x, y),
            end: Vector2::new(u, v),
        }));
    }
    path.boundary_handles.rotate_left(2);
    let refs = path.boundary_handles.clone();
    let mut fill = Hatch::solid();
    fill.is_associative = true;
    fill.paths.push(path);
    fill.seed_points.push(Vector2::new(-50., 40.));
    let second = doc.add_entity(EntityType::Hatch(Box::new(fill))).unwrap();
    for h in refs {
        doc.get_entity_mut(h)
            .unwrap()
            .common_mut()
            .reactors
            .push(second);
    }
    (doc, lines[0], [first, second], dims)
}

pub(super) fn shift(h: Handle, x: f64) -> Value {
    let mut item = move_line(h, [x, 0.]);
    item["on_association"] = json!("reconnect");
    json!([item])
}

#[test]
fn shared_wall_reconnect_updates_both_rooms_and_dimensions_then_restores() {
    let (d, h, rooms, dims) = rooms(0.);
    let t = tempfile::tempdir().unwrap();
    let src = t.path().join("input.dwg");
    let mid = t.path().join("shift.dwg");
    let back = t.path().join("restore.dwg");
    DwgWriter::write_to_file(&src, &d).unwrap();
    let original = DwgReader::from_file(&src).unwrap().read().unwrap();
    let result = edit(&src, &mid, shift(h, 25.)).unwrap();
    assert_eq!(result["impact"]["modified"].as_array().unwrap().len(), 9);
    let saved = DwgReader::from_file(&mid).unwrap().read().unwrap();
    for id in rooms {
        let Some(EntityType::Hatch(fill)) = saved.get_entity(id) else {
            panic!()
        };
        assert!(fill.is_associative);
        assert!(fill.paths[0].boundary_handles.contains(&h));
        let xs: Vec<_> = fill.paths[0]
            .edges
            .iter()
            .map(|e| {
                let BoundaryEdge::Line(l) = e else { panic!() };
                l.start.x
            })
            .collect();
        assert_eq!(xs.iter().filter(|&&x| x == 25.).count(), 2);
        assert_eq!(
            xs.iter()
                .filter(|&&x| x == if id == rooms[0] { 100. } else { -100. })
                .count(),
            2
        );
    }
    for (i, dim) in dims.into_iter().enumerate() {
        let Some(EntityType::Dimension(d)) = saved.get_entity(dim) else {
            panic!()
        };
        let Dimension::Aligned(d) = d.as_ref() else {
            panic!()
        };
        assert_eq!(
            d.second_point.x - d.first_point.x,
            if i == 2 { 50. } else { 75. }
        );
    }
    edit(&mid, &back, shift(h, -25.)).unwrap();
    let restored = DwgReader::from_file(&back).unwrap().read().unwrap();
    for e in original.entities() {
        assert_eq!(restored.get_entity(e.common().handle), Some(e));
    }
}

#[test]
fn conflicting_shared_corner_or_seed_crossing_aborts_both_rooms() {
    let t = tempfile::tempdir().unwrap();
    for (skew, x) in [(20., 25.), (0., -60.)] {
        let (d, h, _, _) = rooms(skew);
        let src = t.path().join(format!("room{skew}.dwg"));
        let out = t.path().join("rejected.dwg");
        DwgWriter::write_to_file(&src, &d).unwrap();
        let raw = std::fs::read(&src).unwrap();
        let err = edit(&src, &out, shift(h, x)).unwrap_err();
        assert!(
            err.contains(if skew == 0. {
                "seed crossed"
            } else {
                "conflicting HATCH support positions"
            }),
            "{err}"
        );
        assert!(!out.exists());
        assert_eq!(raw, std::fs::read(&src).unwrap());
    }
}

fn along(h: Handle, others: &[Handle], dy: f64) -> Value {
    let mut item = move_line(h, [0., dy]);
    item["on_association"] = json!("reconnect");
    item["continuation_handles"] = json!(others
        .iter()
        .map(|h| format!("{:X}", h.value()))
        .collect::<Vec<_>>());
    json!([item])
}

fn upper_edges(d: &CadDocument, rooms: [Handle; 2]) -> [Handle; 2] {
    rooms.map(|h| {
        let Some(EntityType::Hatch(fill))=d.get_entity(h) else {panic!()};
        *fill.paths[0].boundary_handles.iter().find(|&&id| matches!(d.get_entity(id),Some(EntityType::Line(l)) if l.start.y>=80. && l.end.y>=80.)).unwrap()
    })
}

#[test]
fn stale_tilted_witness_refusal_does_not_publish_either_room() {
    let (mut d, _, rooms, dims) = rooms(0.);
    let Some(EntityType::Dimension(dim)) = d.get_entity_mut(dims[2]) else {
        panic!()
    };
    dim.base_mut().actual_measurement += 1.;
    let [a, b] = upper_edges(&d, rooms);
    let t = tempfile::tempdir().unwrap();
    let src = t.path().join("rooms.dwg");
    DwgWriter::write_to_file(&src, &d).unwrap();
    let raw = std::fs::read(&src).unwrap();
    for (h, other) in [(a, b), (b, a)] {
        let out = t.path().join(format!("{}.dwg", h.value()));
        let err = edit(&src, &out, along(h, &[other], -10.)).unwrap_err();
        assert!(
            err.contains("unsupported or stale dimension style"),
            "{err}"
        );
        assert!(!out.exists());
        assert_eq!(std::fs::read(&src).unwrap(), raw);
    }
}

#[test]
fn continuation_refuses_skew_duplicate_or_seed_crossing_before_publish() {
    let t = tempfile::tempdir().unwrap();
    for skew in [0., 20.] {
        let (d, _, rooms, _) = rooms(skew);
        let [a, b] = upper_edges(&d, rooms);
        let src = t.path().join(format!("rooms{skew}.dwg"));
        let out = t.path().join("reject.dwg");
        DwgWriter::write_to_file(&src, &d).unwrap();
        let raw = std::fs::read(&src).unwrap();
        for op in [
            along(a, &[a], -10.),
            along(a, &[b], if skew == 0. { -50. } else { -10. }),
        ] {
            assert!(edit(&src, &out, op).is_err());
            assert!(!out.exists());
            assert_eq!(std::fs::read(&src).unwrap(), raw);
        }
    }
}

fn three_rooms() -> (CadDocument, [Handle; 3], [Handle; 4], [Handle; 3], Handle) {
    let mut doc = CadDocument::new();
    let walls = [0., 100., 200., 300.].map(|x| {
        doc.add_entity(EntityType::Line(Line::from_coords(x, 0., 0., x, 80., 0.)))
            .unwrap()
    });
    let mut tops = [walls[0]; 3];
    let fills = [0usize, 1, 2].map(|i| {
        let x = i as f64 * 100.;
        let mut path = BoundaryPath::external();
        for (k, (a, b, u, v)) in [
            (x, 0., x + 100., 0.),
            (x + 100., 0., x + 100., 80.),
            (x + 100., 80., x, 80.),
            (x, 80., x, 0.),
        ]
        .into_iter()
        .enumerate()
        {
            let h = match k {
                1 => walls[i + 1],
                3 => walls[i],
                _ => doc
                    .add_entity(EntityType::Line(Line::from_coords(a, b, 0., u, v, 0.)))
                    .unwrap(),
            };
            if k == 2 {
                tops[i] = h;
            }
            path.boundary_handles.push(h);
            path.add_edge(BoundaryEdge::Line(LineEdge {
                start: Vector2::new(a, b),
                end: Vector2::new(u, v),
            }));
        }
        path.boundary_handles.rotate_left(i);
        let refs = path.boundary_handles.clone();
        let mut fill = Hatch::solid();
        fill.is_associative = true;
        fill.seed_points.push(Vector2::new(x + 50., 40.));
        fill.paths.push(path);
        let id = doc.add_entity(EntityType::Hatch(Box::new(fill))).unwrap();
        for h in refs {
            doc.get_entity_mut(h)
                .unwrap()
                .common_mut()
                .reactors
                .push(id);
        }
        id
    });
    let mut d = DimensionAligned::new(Vector3::new(200., 80., 0.), Vector3::new(300., 80., 0.));
    d.set_offset(10.);
    d.base.definition_point = d.definition_point;
    d.base.actual_measurement = 100.;
    let dim = doc
        .add_entity(EntityType::Dimension(Box::new(Dimension::Aligned(d))))
        .unwrap();
    doc.build_dimension_block(dim).unwrap();
    doc.associate_dimension_point(dim, 0, tops[2], DimensionOsnap::End)
        .unwrap();
    doc.associate_dimension_point(dim, 1, tops[2], DimensionOsnap::Start)
        .unwrap();
    (doc, tops, walls, fills, dim)
}

#[test]
fn three_rooms_resolve_once_in_either_order_and_restore() {
    let (doc, [a, b, c], walls, fills, dim) = three_rooms();
    let t = tempfile::tempdir().unwrap();
    let src = t.path().join("original.dwg");
    DwgWriter::write_to_file(&src, &doc).unwrap();
    let before = DwgReader::from_file(&src).unwrap().read().unwrap();
    let raw = std::fs::read(&src).unwrap();
    let rejected = t.path().join("rejected.dwg");
    for others in [&[][..], &[b], &[c], &[b, c, b]] {
        assert!(edit(&src, &rejected, along(a, others, -10.)).is_err());
        assert!(!rejected.exists());
        assert_eq!(std::fs::read(&src).unwrap(), raw);
    }
    let mut results = Vec::new();
    for (h, others) in [(a, [c, b]), (c, [a, b]), (b, [a, c])] {
        let out = t.path().join(format!("{}.dwg", h.value()));
        let result = edit(&src, &out, along(h, &others, -10.)).unwrap();
        assert_eq!(result["impact"]["modified"].as_array().unwrap().len(), 11);
        let saved = DwgReader::from_file(&out).unwrap().read().unwrap();
        for wall in walls {
            let Some(EntityType::Line(line)) = saved.get_entity(wall) else {
                panic!()
            };
            assert_eq!((line.start.y, line.end.y), (0., 70.));
        }
        for id in fills {
            let Some(EntityType::Hatch(fill)) = saved.get_entity(id) else {
                panic!()
            };
            let BoundaryEdge::Line(edge) = &fill.paths[0].edges[2] else {
                panic!()
            };
            assert_eq!((edge.start.y, edge.end.y), (70., 70.));
        }
        let Some(EntityType::Dimension(d)) = saved.get_entity(dim) else {
            panic!()
        };
        let Dimension::Aligned(d) = d.as_ref() else {
            panic!()
        };
        assert_eq!((d.first_point.y, d.second_point.y), (70., 70.));
        assert_eq!(d.base.actual_measurement, 100.);
        results.push(saved);
        let back = t.path().join(format!("back{}.dwg", h.value()));
        edit(&out, &back, along(h, &others, 10.)).unwrap();
        let restored = DwgReader::from_file(&back).unwrap().read().unwrap();
        for e in before.entities() {
            assert_eq!(restored.get_entity(e.common().handle), Some(e));
        }
    }
    for d in &results[1..] {
        for e in results[0].entities() {
            assert_eq!(d.get_entity(e.common().handle), Some(e));
        }
    }
}

// Each pair indexes two explicit vertical walls. Distinct wall handles
// may occupy the same position without forming an association.
fn network(xs: &[f64], pairs: &[(usize, usize)]) -> (CadDocument, Vec<Handle>) {
    let mut doc = CadDocument::new();
    let walls: Vec<_> = xs
        .iter()
        .map(|&x| {
            doc.add_entity(EntityType::Line(Line::from_coords(x, 0., 0., x, 80., 0.)))
                .unwrap()
        })
        .collect();
    let mut tops = Vec::new();
    for &(left, right) in pairs {
        let (x, u) = (xs[left], xs[right]);
        let mut path = BoundaryPath::external();
        for (a, b, c, d, side) in [
            (x, 0., u, 0., None),
            (u, 0., u, 80., Some(walls[right])),
            (u, 80., x, 80., None),
            (x, 80., x, 0., Some(walls[left])),
        ] {
            let h = side.unwrap_or_else(|| {
                doc.add_entity(EntityType::Line(Line::from_coords(a, b, 0., c, d, 0.)))
                    .unwrap()
            });
            if b == 80. && d == 80. {
                tops.push(h);
            }
            path.boundary_handles.push(h);
            path.add_edge(BoundaryEdge::Line(LineEdge {
                start: Vector2::new(a, b),
                end: Vector2::new(c, d),
            }));
        }
        let refs = path.boundary_handles.clone();
        let mut fill = Hatch::solid();
        fill.is_associative = true;
        fill.seed_points.push(Vector2::new((x + u) / 2., 40.));
        fill.paths.push(path);
        let id = doc.add_entity(EntityType::Hatch(Box::new(fill))).unwrap();
        for h in refs {
            doc.get_entity_mut(h)
                .unwrap()
                .common_mut()
                .reactors
                .push(id);
        }
    }
    (doc, tops)
}

fn refuse_network(xs: &[f64], pairs: &[(usize, usize)], reason: &str) {
    let (d, mut tops) = network(xs, pairs);
    let t = tempfile::tempdir().unwrap();
    let src = t.path().join("source.dwg");
    let out = t.path().join("rejected.dwg");
    DwgWriter::write_to_file(&src, &d).unwrap();
    let raw = std::fs::read(&src).unwrap();
    for _ in 0..tops.len() {
        let err = edit(&src, &out, along(tops[0], &tops[1..], -10.)).unwrap_err();
        assert!(err.contains(reason), "{err}");
        assert!(!out.exists());
        assert_eq!(std::fs::read(&src).unwrap(), raw);
        tops.rotate_left(1);
    }
}

#[test]
fn continuation_rejects_branching_in_every_hatch_order() {
    let xs = [0., 100., 200., -100.];
    let mut pairs = [(0, 1), (1, 2), (3, 1)];
    for _ in 0..pairs.len() {
        refuse_network(&xs, &pairs, "branching HATCH continuation");
        pairs.rotate_left(1);
    }
}

#[test]
fn continuation_rejects_cycles_and_coincident_but_unlinked_walls() {
    refuse_network(
        &[0., 100., 200., 100.],
        &[(0, 1), (1, 2), (3, 2), (0, 3)],
        "cyclic HATCH continuation",
    );
    refuse_network(
        &[0., 100., 100., 200.],
        &[(0, 1), (2, 3)],
        "connect through shared",
    );
}

#[test]
fn tilted_witness_keeps_centered_horizontal_text_and_closed_arrows() {
    let (d, _, rooms, dims) = rooms(0.);
    let [a, b] = upper_edges(&d, rooms);
    let t = tempfile::tempdir().unwrap();
    let src = t.path().join("rooms.dwg");
    DwgWriter::write_to_file(&src, &d).unwrap();
    let read = |path: &Path| DwgReader::from_file(path).unwrap().read().unwrap();
    let original = read(&src);
    for (h, other) in [(a, b), (b, a)] {
        for dy in [-10., 10.] {
            let out = t.path().join(format!("{}-{dy}.dwg", h.value()));
            let back = t.path().join(format!("restore-{}-{dy}.dwg", h.value()));
            let result = edit(&src, &out, along(h, &[other], dy)).unwrap();
            assert_eq!(result["impact"]["modified"].as_array().unwrap().len(), 9);
            let saved = read(&out);
            let Some(EntityType::Dimension(d)) = saved.get_entity(dims[2]) else {
                panic!()
            };
            let Dimension::Aligned(dim) = d.as_ref() else {
                panic!()
            };
            assert_eq!(dim.first_point, Vector3::new(50., 80., 0.));
            assert_eq!(dim.second_point, Vector3::new(100., 80. + dy, 0.));
            let len = 50f64.hypot(dy);
            assert_eq!(dim.base.actual_measurement, len);
            let tips = [
                dim.definition_point - (dim.second_point - dim.first_point),
                dim.definition_point,
            ];
            let name = &dim.base.block_name;
            let members = &saved.block_records.get(name).unwrap().entity_handles;
            assert_eq!(
                members,
                &original.block_records.get(name).unwrap().entity_handles
            );
            let mut arrows = Vec::new();
            let mut labels = 0;
            for &id in members {
                match saved.get_entity(id).unwrap() {
                    EntityType::MText(text) => {
                        labels += 1;
                        assert_eq!(text.value, format!(r"\A1;{len:.4}"));
                        assert_eq!(text.rotation, 0.);
                        assert_eq!(text.insertion_point, dim.base.text_middle_point);
                        assert!(
                            text.insertion_point.distance(&((tips[0] + tips[1]) * 0.5))
                                <= f64::EPSILON * dim.definition_point.length()
                        );
                    }
                    EntityType::Solid(arrow) => arrows.push(arrow.third_corner),
                    _ => {}
                }
            }
            assert_eq!(labels, 1);
            assert_eq!(arrows.len(), 2);
            for (tip, arrow) in tips.into_iter().zip(arrows) {
                assert!(tip.distance(&arrow) <= f64::EPSILON * tip.length());
            }
            edit(&out, &back, along(other, &[h], -dy)).unwrap();
            let restored = read(&back);
            for e in original.entities() {
                assert_eq!(restored.get_entity(e.common().handle), Some(e));
            }
        }
    }
}

fn stretch(h: Handle, delta: [f64; 2]) -> Value {
    let mut item = move_line(h, delta);
    item["on_association"] = json!("reconnect");
    item["stretch_neighbors"] = json!(true);
    item
}

#[test]
fn stretch_neighbors_preserves_skewed_shared_paths_and_dimensions_across_reopens() {
    use super::reconnect::{check_paired_paths, paired_paths};
    for swap in [false, true] {
        let (doc, wall, owner, [bottom, top, fixed]) = paired_paths(20., swap);
        let t = tempfile::tempdir().unwrap();
        let mut src = t.path().join("original.dwg");
        DwgWriter::write_to_file(&src, &doc).unwrap();
        let read = |p: &Path| DwgReader::from_file(p).unwrap().read().unwrap();
        let before = read(&src);
        for (dx, x) in [(25., 25.), (-35., -10.), (10., 0.)] {
            let out = t.path().join(format!("shift{x}.dwg"));
            let result = edit(&src, &out, json!([stretch(wall, [dx, 0.])])).unwrap();
            assert_eq!(result["readback_verified"], true);
            assert_eq!(result["changes"][0]["stretch_neighbors"], true);
            assert_eq!(
                result["changes"][0]["changed_supports"]
                    .as_array()
                    .unwrap()
                    .len(),
                5
            );
            let saved = read(&out);
            check_paired_paths(&before, &saved, owner, x);
            assert_eq!(saved.get_entity(fixed), before.get_entity(fixed));
            for (h, y) in [(bottom, 0.), (top, 80.)] {
                let Some(EntityType::Dimension(d)) = saved.get_entity(h) else {
                    panic!()
                };
                let Dimension::Aligned(d) = d.as_ref() else {
                    panic!()
                };
                assert_eq!(d.first_point, Vector3::new(x, y, 0.));
                assert_eq!(d.second_point, Vector3::new(100., y, 0.));
                assert_eq!(d.base.actual_measurement, 100. - x);
            }
            src = out;
        }
        let restored = read(&src);
        for e in before.entities() {
            assert_eq!(restored.get_entity(e.common().handle), Some(e));
        }
    }
}

#[test]
fn stretch_neighbors_requires_opt_in_and_preserves_transaction_guards() {
    let (doc, wall, rooms, _) = rooms(20.);
    let [a, b] = upper_edges(&doc, rooms);
    let t = tempfile::tempdir().unwrap();
    let src = t.path().join("original.dwg");
    DwgWriter::write_to_file(&src, &doc).unwrap();
    let raw = std::fs::read(&src).unwrap();
    let out = t.path().join("out.dwg");
    let mut strict = shift(wall, 25.);
    strict[0]["stretch_neighbors"] = json!(false);
    let mut chain = along(a, &[b], -10.);
    chain[0]["stretch_neighbors"] = json!(true);
    let first = stretch(wall, [25., 0.]);
    for (ops, reason) in [
        (strict, "conflicting HATCH support positions"),
        (chain, "requires a single driver"),
        (json!([stretch(wall, [0., 5.])]), "transverse displacement"),
        (json!([first, stretch(wall, [35., 0.])]), "seed crossed"),
        (json!([stretch(wall, [110., 0.])]), "collapsed or reversed"),
    ] {
        let err = edit(&src, &out, ops).unwrap_err();
        assert!(err.contains(reason), "{err}");
        assert!(!out.exists());
        assert_eq!(std::fs::read(&src).unwrap(), raw);
    }
    let result = edit(&src, &out, json!([first])).unwrap();
    assert_eq!(result["impact"]["modified"].as_array().unwrap().len(), 9);
}

#[test]
fn stretch_neighbors_refuses_clipped_and_curved_paths() {
    let (mut clipped, ids, _) =
        super::reconnect::linked(&[(0., 0.), (100., 0.), (100., 100.)], true);
    let Some(EntityType::Line(driver)) = clipped.get_entity_mut(ids[2]) else {
        panic!()
    };
    driver.start = Vector3::new(-20., -20., 0.);
    driver.end = Vector3::new(120., 120., 0.);
    let (curved, arc_ids, _) = super::arc_reconnect::linked();
    for (doc, h) in [(clipped, ids[2]), (curved, arc_ids[0])] {
        let t = tempfile::tempdir().unwrap();
        let src = t.path().join("original.dwg");
        let out = t.path().join("out.dwg");
        DwgWriter::write_to_file(&src, &doc).unwrap();
        let raw = std::fs::read(&src).unwrap();
        let err = edit(&src, &out, json!([stretch(h, [0., 2.])])).unwrap_err();
        assert!(err.contains("stretch_neighbors requires"), "{err}");
        assert!(!out.exists());
        assert_eq!(std::fs::read(&src).unwrap(), raw);
    }
}
