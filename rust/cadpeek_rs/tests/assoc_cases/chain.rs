use super::*;
use acadrust::{
    entities::{
        hatch::{BoundaryEdge, BoundaryPath, LineEdge},
        Hatch,
    },
    Vector2,
};

pub(super) fn box_with_dimensions() -> (CadDocument, [Handle; 4], Handle, [Handle; 3]) {
    let mut doc = CadDocument::new();
    let mut path = BoundaryPath::external();
    let lines = [
        (0., 80., 0., 0.),
        (0., 0., 100., 0.),
        (100., 0., 100., 80.),
        (100., 80., 0., 80.),
    ]
    .map(|(x, y, u, v)| {
        let h = doc
            .add_entity(EntityType::Line(Line::from_coords(x, y, 0., u, v, 0.)))
            .unwrap();
        path.boundary_handles.push(h);
        path.add_edge(BoundaryEdge::Line(LineEdge {
            start: Vector2::new(x, y),
            end: Vector2::new(u, v),
        }));
        h
    });
    let mut fill = Hatch::solid();
    fill.is_associative = true;
    fill.paths.push(path);
    fill.seed_points.push(Vector2::new(50., 40.));
    let hatch = doc.add_entity(EntityType::Hatch(Box::new(fill))).unwrap();
    for h in lines {
        doc.get_entity_mut(h)
            .unwrap()
            .common_mut()
            .reactors
            .push(hatch);
    }
    let mut dimension = |x: f64, y: f64, offset: f64| {
        let mut d = DimensionAligned::new(Vector3::new(x, y, 0.), Vector3::new(100., y, 0.));
        d.set_offset(offset);
        d.base.definition_point = d.definition_point;
        d.base.actual_measurement = 100. - x;
        let h = doc
            .add_entity(EntityType::Dimension(Box::new(Dimension::Aligned(d))))
            .unwrap();
        doc.build_dimension_block(h).unwrap();
        h
    };
    let bottom = dimension(0., 0., 10.);
    let top = dimension(0., 80., 10.);
    let fixed = dimension(50., 80., 20.);
    // The first dimension reads both the moving support and one neighbour.
    // The second reads only the other neighbour. The third reads its fixed end.
    for (h, slot, support, snap) in [
        (bottom, 0, lines[0], DimensionOsnap::End),
        (bottom, 1, lines[1], DimensionOsnap::End),
        (top, 0, lines[3], DimensionOsnap::End),
        (top, 1, lines[3], DimensionOsnap::Start),
        (fixed, 1, lines[3], DimensionOsnap::Start),
    ] {
        doc.associate_dimension_point(h, slot, support, snap)
            .unwrap();
    }
    (doc, lines, hatch, [bottom, top, fixed])
}

fn request(line: Handle, x: f64) -> Value {
    let mut op = move_line(line, [x, 0.]);
    op["on_association"] = json!("reconnect");
    json!([op])
}

// The supports on the two sides of this wall intersect its offset at
// neighbouring f64 values. Swapping construction order changes handle order.
fn shared_rounding_case(upper: f64, reverse: bool) -> (CadDocument, Handle) {
    let top = [(16., 100.), (48., 100.), (48., 104.), (upper, 104.)];
    let bottom = [(48., 100.), (16., 100.), (15.9, 96.), (48., 96.)];
    let (first, second) = if reverse {
        (bottom, top)
    } else {
        (top, bottom)
    };
    let (mut doc, ids, owner) = super::reconnect::linked(&first, false);
    let mut path = BoundaryPath::external();
    for (i, (&(x, y), &(u, v))) in second.iter().zip(second.iter().cycle().skip(1)).enumerate() {
        let id = if i == 0 {
            ids[0]
        } else {
            let h = doc
                .add_entity(EntityType::Line(Line::from_coords(x, y, 0., u, v, 0.)))
                .unwrap();
            doc.get_entity_mut(h)
                .unwrap()
                .common_mut()
                .reactors
                .push(owner);
            h
        };
        path.boundary_handles.push(id);
        path.add_edge(BoundaryEdge::Line(LineEdge {
            start: Vector2::new(x, y),
            end: Vector2::new(u, v),
        }));
    }
    let Some(EntityType::Hatch(fill)) = doc.get_entity_mut(owner) else {
        panic!()
    };
    fill.paths.push(path);
    fill.seed_points = vec![Vector2::new(32., 102.), Vector2::new(32., 98.)];
    (doc, ids[0])
}

#[test]
fn shared_rounding_does_not_drift_on_repeated_inverse_moves() {
    for reverse in [false, true] {
        let (doc, wall) = shared_rounding_case(16.1_f64.next_up(), reverse);
        let dir = tempfile::tempdir().unwrap();
        let mut src = dir.path().join("original.dwg");
        DwgWriter::write_to_file(&src, &doc).unwrap();
        let original = DwgReader::from_file(&src).unwrap().read().unwrap();
        for step in 0..6 {
            let dst = dir.path().join(format!("step{step}.dwg"));
            let dy = if step % 2 == 0 { 0.5 } else { -0.5 };
            let mut op = move_line(wall, [0., dy]);
            op["on_association"] = json!("reconnect");
            edit(&src, &dst, json!([op])).unwrap();
            let saved = DwgReader::from_file(&dst).unwrap().read().unwrap();
            if step % 2 == 0 {
                let Some(EntityType::Line(line)) = saved.get_entity(wall) else {
                    panic!()
                };
                assert_eq!(line.start.y, 100.5);
                assert_eq!(line.end.y, 100.5);
            } else {
                for entity in original.entities() {
                    assert_eq!(saved.get_entity(entity.common().handle), Some(entity));
                }
            }
            src = dst;
        }
    }
}

#[test]
fn shared_rounding_refuses_incompatible_supports_in_either_order() {
    for reverse in [false, true] {
        let (doc, wall) = shared_rounding_case(17., reverse);
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("original.dwg");
        let dst = dir.path().join("out.dwg");
        DwgWriter::write_to_file(&src, &doc).unwrap();
        let mut op = move_line(wall, [0., 0.5]);
        op["on_association"] = json!("reconnect");
        let error = edit(&src, &dst, json!([op])).unwrap_err();
        assert!(
            error.contains("conflicting HATCH support positions"),
            "{error}"
        );
        assert!(!dst.exists());
    }
}

#[test]
fn reconnect_drives_two_dimensions_once_and_leaves_the_fixed_end_alone() {
    let dir = tempfile::tempdir().unwrap();
    let (doc, lines, hatch, [bottom, top, fixed]) = box_with_dimensions();
    let src = dir.path().join("in.dwg");
    DwgWriter::write_to_file(&src, &doc).unwrap();
    let before = DwgReader::from_file(&src).unwrap().read().unwrap();
    let mut source = src;
    for (dx, x, name) in [(25., 25., "moved"), (-25., 0., "restored")] {
        let out = dir.path().join(format!("{name}.dwg"));
        let result = edit(&source, &out, request(lines[0], dx)).unwrap();
        assert_eq!(result["associations_updated"], true);
        assert_eq!(result["readback_verified"], true);
        let read = DwgReader::from_file(&out).unwrap().read().unwrap();
        let Some(EntityType::Hatch(fill)) = read.get_entity(hatch) else {
            panic!()
        };
        assert_eq!(fill.paths[0].boundary_handles, lines);
        let BoundaryEdge::Line(edge) = &fill.paths[0].edges[0] else {
            panic!()
        };
        assert_eq!(edge.start, Vector2::new(x, 80.));
        assert_eq!(edge.end, Vector2::new(x, 0.));
        for h in lines {
            let old = &before.get_entity(h).unwrap().common().reactors;
            assert_eq!(&read.get_entity(h).unwrap().common().reactors, old);
            for id in old.iter().filter(|&&id| id != hatch) {
                assert_eq!(read.objects.get(id), before.objects.get(id));
            }
        }
        assert_eq!(before.get_entity(lines[2]), read.get_entity(lines[2]));
        for (id, y) in [(bottom, 0.), (top, 80.), (fixed, 80.)] {
            let Some(EntityType::Dimension(dim)) = read.get_entity(id) else {
                panic!()
            };
            let Dimension::Aligned(d) = dim.as_ref() else {
                panic!()
            };
            let start = if id == fixed { 50. } else { x };
            assert_eq!(d.first_point, Vector3::new(start, y, 0.));
            assert_eq!(d.second_point, Vector3::new(100., y, 0.));
            assert_eq!(dim.measurement(), 100. - start);
            assert_eq!(d.base.actual_measurement, 100. - start);
            let block = &d.base.block_name;
            let members = &read.block_records.get(block).unwrap().entity_handles;
            assert_eq!(
                members,
                &before.block_records.get(block).unwrap().entity_handles
            );
            if id == fixed {
                for h in members.iter().chain([&fixed]) {
                    assert_eq!(read.get_entity(*h), before.get_entity(*h));
                }
            }
            let text = members
                .iter()
                .find_map(|&h| match read.get_entity(h)? {
                    EntityType::MText(t) => Some(t),
                    _ => None,
                })
                .unwrap();
            assert_eq!(text.insertion_point.x, (start + 100.) / 2.);
            assert_eq!(text.value, format!("\\A1;{:.4}", 100. - start));
        }
        source = out;
    }
}

#[test]
fn reconnect_refuses_stale_or_protected_neighbour_dimension_before_publication() {
    let dir = tempfile::tempdir().unwrap();
    for issue in ["stale", "manual", "orphan"] {
        let (mut doc, lines, hatch, [_, top, _]) = box_with_dimensions();
        let Some(EntityType::Dimension(dim)) = doc.get_entity_mut(top) else {
            panic!()
        };
        let Dimension::Aligned(d) = dim.as_mut() else {
            panic!()
        };
        match issue {
            "stale" => d.first_point.x += 1.,
            "manual" => d.base.text_user_positioned = true,
            _ => doc
                .get_entity_mut(lines[3])
                .unwrap()
                .common_mut()
                .reactors
                .retain(|&id| id == hatch),
        }
        let src = dir.path().join(format!("{issue}.dwg"));
        let out = dir.path().join("bad.dwg");
        DwgWriter::write_to_file(&src, &doc).unwrap();
        let bytes = std::fs::read(&src).unwrap();
        assert!(edit(&src, &out, request(lines[0], 25.)).is_err(), "{issue}");
        assert_eq!(std::fs::read(&src).unwrap(), bytes);
        assert!(!out.exists());
    }
}

#[test]
fn reconnect_requires_the_exact_two_changed_dimensions_in_the_declaration() {
    let dir = tempfile::tempdir().unwrap();
    let (doc, lines, hatch, [bottom, top, fixed]) = box_with_dimensions();
    let src = dir.path().join("in.dwg");
    let out = dir.path().join("out.dwg");
    DwgWriter::write_to_file(&src, &doc).unwrap();
    let version = _rust_core::scene_ir::drawing_snapshot_version(&src).unwrap();
    let declare = |labels: &[Handle]| {
        let changed = [lines[0], lines[1], lines[3], hatch]
            .iter()
            .chain(labels)
            .map(|h| format!("{:X}", h.value()))
            .collect::<Vec<_>>();
        let spec = json!({"snapshot_version":version,
            "operations":request(lines[0],25.),"expected_changes":{"modified":changed}});
        _rust_core::drawing::edit(src.to_str().unwrap(), &spec, out.to_str().unwrap())
    };
    for wrong in [&[bottom][..], &[bottom, top, fixed][..]] {
        let err = declare(wrong).unwrap_err();
        assert!(err.starts_with("ExpectedChangesMismatch"), "{err}");
        assert!(!out.exists());
    }
    assert_eq!(declare(&[bottom, top]).unwrap()["published"], true);
}

#[test]
fn sloped_neighbours_drive_both_witnesses_of_one_dimension() {
    let (mut doc, bottom, direct) = pair();
    let mut path = BoundaryPath::external();
    for (x, y, u, v) in [(0., 0., 100., 0.), (100., 0., 50., 50.), (50., 50., 0., 0.)] {
        let h = if path.boundary_handles.is_empty() {
            bottom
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
    let supports = path.boundary_handles.clone();
    let mut fill = Hatch::solid();
    fill.is_associative = true;
    fill.seed_points.push(Vector2::new(50., 20.));
    fill.paths.push(path);
    let hatch = doc.add_entity(EntityType::Hatch(Box::new(fill))).unwrap();
    for &h in &supports {
        doc.get_entity_mut(h)
            .unwrap()
            .common_mut()
            .reactors
            .push(hatch);
    }
    let mut d = DimensionAligned::new(Vector3::ZERO, Vector3::new(100., 0., 0.));
    d.set_offset(15.);
    d.base.definition_point = d.definition_point;
    d.base.actual_measurement = 100.;
    let coupled = doc
        .add_entity(EntityType::Dimension(Box::new(Dimension::Aligned(d))))
        .unwrap();
    doc.build_dimension_block(coupled).unwrap();
    doc.associate_dimension_point(coupled, 0, supports[2], DimensionOsnap::End)
        .unwrap();
    doc.associate_dimension_point(coupled, 1, supports[1], DimensionOsnap::Start)
        .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("in.dwg");
    let out = dir.path().join("out.dwg");
    DwgWriter::write_to_file(&src, &doc).unwrap();
    let mut op = move_line(bottom, [0., 10.]);
    op["on_association"] = json!("reconnect");
    edit(&src, &out, json!([op])).unwrap();
    let read = DwgReader::from_file(&out).unwrap().read().unwrap();
    for h in [direct, coupled] {
        let Some(EntityType::Dimension(dim)) = read.get_entity(h) else {
            panic!()
        };
        let Dimension::Aligned(d) = dim.as_ref() else {
            panic!()
        };
        assert_eq!(d.first_point, Vector3::new(10., 10., 0.));
        assert_eq!(d.second_point, Vector3::new(90., 10., 0.));
        assert_eq!(d.base.actual_measurement, 80.);
        let block = read.block_records.get(&d.base.block_name).unwrap();
        let mut members = block
            .entity_handles
            .iter()
            .filter_map(|&id| read.get_entity(id));
        let tips = members
            .clone()
            .filter_map(|e| match e {
                EntityType::Solid(s) => Some(s.third_corner.x),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(tips, vec![10., 90.]);
        assert!(members.any(|e| matches!(e,EntityType::MText(t) if t.value=="\\A1;80.0000")));
    }
}

#[test]
fn measured_closed_arrows_require_both_gap_endpoints_and_the_original_tips() {
    let dir = tempfile::tempdir().unwrap();
    for issue in ["valid", "gap", "tip", "width"] {
        let (mut doc, lines, _, [dim, ..]) = box_with_dimensions();
        let Some(EntityType::Dimension(d)) = doc.get_entity(dim) else {
            panic!()
        };
        let style = doc.dim_styles.get(&d.base().style_name).unwrap();
        let gap = style.dimscale * style.dimgap;
        let members = doc
            .block_records
            .get(&d.base().block_name)
            .unwrap()
            .entity_handles
            .clone();
        let Some(EntityType::MText(text)) = doc.get_entity_mut(members[6]) else {
            panic!()
        };
        let center = text.insertion_point;
        text.extents_width = text.height * 6.;
        text.extents_height = text.height;
        text.dwg_x_direction = Some(Vector3::UNIT_X);
        let half = text.extents_width * 0.5 + gap;
        if issue == "width" {
            text.extents_width += text.height;
        }
        let Some(EntityType::Line(left)) = doc.get_entity_mut(members[2]) else {
            panic!()
        };
        left.end = center - Vector3::UNIT_X * half;
        let Some(EntityType::Line(right)) = doc.get_entity_mut(members[3]) else {
            panic!()
        };
        right.start = right.end;
        right.end = center + Vector3::UNIT_X * half;
        if issue == "gap" {
            right.end.x += gap;
        }
        let Some(EntityType::Solid(arrow)) = doc.get_entity_mut(members[5]) else {
            panic!()
        };
        std::mem::swap(&mut arrow.first_corner, &mut arrow.second_corner);
        if issue == "tip" {
            arrow.third_corner.x += gap;
            arrow.fourth_corner = arrow.third_corner;
        }
        let src = dir.path().join(format!("{issue}.dwg"));
        let out = dir.path().join(format!("{issue}-out.dwg"));
        DwgWriter::write_to_file(&src, &doc).unwrap();
        let result = edit(&src, &out, request(lines[0], 25.));
        if issue != "valid" {
            let err = result.unwrap_err();
            assert!(err.contains("stale closed-arrow graphic"), "{issue} {err}");
            assert!(!out.exists());
            continue;
        }
        result.unwrap();
        let saved = DwgReader::from_file(&out).unwrap().read().unwrap();
        let Some(EntityType::Dimension(d)) = saved.get_entity(dim) else {
            panic!()
        };
        assert_eq!(d.base().actual_measurement, 75.);
        assert_eq!(
            saved
                .block_records
                .get(&d.base().block_name)
                .unwrap()
                .entity_handles,
            members
        );
        let back = dir.path().join("back.dwg");
        edit(&out, &back, request(lines[0], -25.)).unwrap();
    }
}

fn nearest_pair(parameter: f64) -> (CadDocument, Handle, Handle, Handle, Handle) {
    use acadrust::objects::{AssociativeData, ObjectType};
    let (mut doc, lower, hatch) = super::relink::rectangle();
    let Some(EntityType::Hatch(fill)) = doc.get_entity(hatch) else {
        panic!()
    };
    let [right, upper, ..] = fill.paths[0].boundary_handles[..] else {
        panic!()
    };
    let mut d = DimensionAligned::new(Vector3::new(25., 0., 0.), Vector3::new(25., 50., 0.));
    d.set_offset(10.);
    d.base.definition_point = d.definition_point;
    d.base.actual_measurement = 50.;
    let dim = doc
        .add_entity(EntityType::Dimension(Box::new(Dimension::Aligned(d))))
        .unwrap();
    doc.build_dimension_block(dim).unwrap();
    let id = doc
        .associate_dimension_point(dim, 0, lower, DimensionOsnap::Start)
        .unwrap();
    doc.associate_dimension_point(dim, 1, upper, DimensionOsnap::End)
        .unwrap();
    let Some(ObjectType::Associative(obj)) = doc.objects.get_mut(&id) else {
        panic!()
    };
    let AssociativeData::DimensionAssociation(data) = &mut obj.data else {
        panic!()
    };
    for (i, t) in [parameter, 0.75].into_iter().enumerate() {
        let r = &mut data.references[i][0];
        r.osnap_type = 10;
        r.osnap_distance = t;
        r.osnap_point = Vector3::ZERO;
    }
    (doc, lower, right, dim, id)
}

#[test]
fn nearest_reconnect_requires_original_parameter_and_translation_without_resizing() {
    let dir = tempfile::tempdir().unwrap();
    let (doc, lower, right, dim, id) = nearest_pair(0.25);
    let src = dir.path().join("input.dwg");
    let dst = dir.path().join("saved.dwg");
    let back = dir.path().join("restored.dwg");
    let rejected = dir.path().join("reject.dwg");
    DwgWriter::write_to_file(&src, &doc).unwrap();
    let before = DwgReader::from_file(&src).unwrap().read().unwrap();
    let move_y = |h, dy| {
        let mut op = move_line(h, [0., dy]);
        op["on_association"] = json!("reconnect");
        json!([op])
    };
    edit(&src, &dst, move_y(lower, 5.)).unwrap();
    let read = DwgReader::from_file(&dst).unwrap().read().unwrap();
    assert_eq!(before.objects.get(&id), read.objects.get(&id));
    let Some(EntityType::Dimension(label)) = read.get_entity(dim) else {
        panic!()
    };
    let Dimension::Aligned(label) = label.as_ref() else {
        panic!()
    };
    assert_eq!(label.first_point, Vector3::new(25., 5., 0.));
    assert_eq!(label.second_point, Vector3::new(25., 50., 0.));
    assert_eq!(label.base.actual_measurement, 45.);
    edit(&dst, &back, move_y(lower, -5.)).unwrap();
    let restored = DwgReader::from_file(&back).unwrap().read().unwrap();
    assert_eq!(before.get_entity(dim), restored.get_entity(dim));
    let err = edit(&src, &rejected, request(right, 5.)).unwrap_err();
    assert!(
        err.contains("NEAREST reconnect requires a translated LINE"),
        "{err}"
    );
    assert!(!rejected.exists());
    let split = json!([{"op":"break","on_association":"preserve","handle_hex":format!("{:X}",lower.value()),"at":[40.,0.]}]);
    assert!(edit(&src, &rejected, split).is_err());
    assert!(!rejected.exists());
    let lowered = move_y(lower, 5.);
    let restored_in_batch = move_y(lower, -5.);
    let seq = dir.path().join("sequence.dwg");
    edit(&src, &seq, json!([lowered[0], restored_in_batch[0]])).unwrap();
    let read = DwgReader::from_file(&seq).unwrap().read().unwrap();
    assert_eq!(read.get_entity(dim), before.get_entity(dim));
    assert_eq!(read.objects.get(&id), before.objects.get(&id));
    let split_after = json!({"op":"break","on_association":"preserve",
        "handle_hex":format!("{:X}",lower.value()),"at":[40.,5.]});
    let err = edit(&src, &rejected, json!([lowered[0], split_after])).unwrap_err();
    assert!(err.contains("operations[1]"), "{err}");
    assert!(!rejected.exists());
    for (n, t) in [0.25_f64.next_up(), -0.125, 1.125].into_iter().enumerate() {
        let (d, h, ..) = nearest_pair(t);
        let stale = dir.path().join(format!("stale-{n}.dwg"));
        DwgWriter::write_to_file(&stale, &d).unwrap();
        assert!(edit(&stale, &rejected, move_y(h, 5.)).is_err());
        assert!(!rejected.exists());
    }
}
