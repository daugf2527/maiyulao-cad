use super::*;
use acadrust::objects::{AssociativeData, ObjectType};

fn edge(doc: &mut CadDocument, x: f64) -> String {
    let h = doc
        .add_entity(EntityType::Line(Line::from_coords(x, -5., 0., x, 5., 0.)))
        .unwrap();
    format!("{:X}", h.value())
}

fn trim(h: Handle, cutter: &str, x: f64) -> Value {
    json!({"op":"trim","handle_hex":format!("{:X}", h.value()),
        "against":[cutter],"pick":[x,0.],"on_association":"preserve"})
}

fn extend(h: Handle, bound: &str, end: &str) -> Value {
    json!({"op":"extend","handle_hex":format!("{:X}", h.value()),
        "to":bound,"end":end,"on_association":"preserve"})
}

#[test]
fn trim_and_extend_preserve_both_end_snaps_and_display_handles() {
    for (at, pick, bound, end, limits) in [
        (75., 90., 100., "end", [0., 75.]),
        (25., 10., 0., "start", [25., 100.]),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let (mut d, line, label) = pair();
        let cut = edge(&mut d, at);
        let stop = edge(&mut d, bound);
        let src = dir.path().join("in.dwg");
        DwgWriter::write_to_file(&src, &d).unwrap();
        let original = DwgReader::from_file(&src).unwrap().read().unwrap();
        let assoc = original.get_entity(line).unwrap().common().reactors[0];
        let mut input = src;
        for (op, [x, y], name) in [
            (trim(line, &cut, pick), limits, "trim"),
            (extend(line, &stop, end), [0., 100.], "extend"),
        ] {
            let out = dir.path().join(format!("{name}.dwg"));
            let reply = edit(&input, &out, json!([op])).unwrap();
            assert_eq!(reply["associations_updated"], true);
            assert_eq!(reply["readback_verified"], true);
            let read = DwgReader::from_file(&out).unwrap().read().unwrap();
            let Some(EntityType::Line(l)) = read.get_entity(line) else {
                panic!()
            };
            assert_eq!(l.start, Vector3::new(x, 0., 0.));
            assert_eq!(l.end, Vector3::new(y, 0., 0.));
            assert_eq!(l.common.reactors, vec![assoc]);
            assert_eq!(read.objects.get(&assoc), original.objects.get(&assoc));
            let Some(EntityType::Dimension(dim)) = read.get_entity(label) else {
                panic!()
            };
            let Dimension::Aligned(a) = dim.as_ref() else {
                panic!()
            };
            assert_eq!((a.first_point, a.second_point), (l.start, l.end));
            assert_eq!(dim.measurement(), y - x);
            assert_eq!(a.base.actual_measurement, y - x);
            let key = &a.base.block_name;
            let members = &read.block_records.get(key).unwrap().entity_handles;
            assert_eq!(
                members,
                &original.block_records.get(key).unwrap().entity_handles
            );
            let text = members
                .iter()
                .find_map(|&h| match read.get_entity(h)? {
                    EntityType::MText(t) => Some(t),
                    _ => None,
                })
                .unwrap();
            assert_eq!(text.insertion_point.x, (x + y) / 2.);
            assert_eq!(text.insertion_point, a.base.text_middle_point);
            assert_eq!(text.value, format!("\\A1;{:.4}", y - x));
            input = out;
        }
    }
}

#[test]
fn endpoint_cut_rejects_default_ambiguous_and_multiple_operations() {
    let dir = tempfile::tempdir().unwrap();
    let (mut doc, h, _) = pair();
    let near = edge(&mut doc, 25.);
    let far = edge(&mut doc, 75.);
    let stop = edge(&mut doc, 120.);
    let src = dir.path().join("in.dwg");
    let out = dir.path().join("out.dwg");
    DwgWriter::write_to_file(&src, &doc).unwrap();
    let cut = trim(h, &near, 10.);
    let mut gap = trim(h, &near, 50.);
    gap["against"] = json!([near, far]);
    let mut plain = cut.clone();
    plain.as_object_mut().unwrap().remove("on_association");
    let mut plain_extend = extend(h, &stop, "end");
    plain_extend
        .as_object_mut()
        .unwrap()
        .remove("on_association");
    for ops in [
        json!([plain]),
        json!([plain_extend]),
        json!([gap]),
        json!([cut, cut]),
        json!([trim(h, &near, 25.)]),
        json!([extend(h, &stop, "start")]),
        json!([extend(h, &near, "end")]),
    ] {
        assert!(edit(&src, &out, ops).is_err());
        assert!(!out.exists());
    }
}

#[test]
fn endpoint_cut_rejects_midpoint_stale_or_missing_backlink() {
    let dir = tempfile::tempdir().unwrap();
    for case in ["midpoint", "stale", "orphan"] {
        let (mut doc, h, label) = pair();
        let cutter = edge(&mut doc, 75.);
        let id = doc.get_entity(h).unwrap().common().reactors[0];
        let Some(EntityType::Dimension(dim)) = doc.get_entity_mut(label) else {
            panic!()
        };
        let Dimension::Aligned(a) = dim.as_mut() else {
            panic!()
        };
        match case {
            "midpoint" => {
                a.first_point.x = 50.;
                let Some(ObjectType::Associative(obj)) = doc.objects.get_mut(&id) else {
                    panic!()
                };
                let AssociativeData::DimensionAssociation(data) = &mut obj.data else {
                    panic!()
                };
                data.references[0][0].osnap_type = 2;
                data.references[0][0].osnap_distance = 0.5;
            }
            "stale" => a.second_point.x = 99.,
            _ => doc.get_entity_mut(h).unwrap().common_mut().reactors.clear(),
        }
        let src = dir.path().join(format!("{case}.dwg"));
        let out = dir.path().join("out.dwg");
        DwgWriter::write_to_file(&src, &doc).unwrap();
        assert!(edit(&src, &out, json!([trim(h, &cutter, 90.)])).is_err());
        assert!(!out.exists());
    }
}

#[test]
fn shared_dimension_on_the_stationary_end_is_untouched() {
    use acadrust::entities::DimensionLinear;

    let dir = tempfile::tempdir().unwrap();
    let (mut doc, h, moving) = pair();
    let mut dim = DimensionLinear::horizontal(Vector3::ZERO, Vector3::new(50., 0., 0.));
    dim.set_offset(15.);
    dim.base.definition_point = dim.definition_point;
    dim.base.actual_measurement = 50.;
    let fixed = doc
        .add_entity(EntityType::Dimension(Box::new(Dimension::Linear(dim))))
        .unwrap();
    doc.build_dimension_block(fixed).unwrap();
    let id = doc
        .associate_dimension_point(fixed, 0, h, DimensionOsnap::Start)
        .unwrap();
    let cutter = edge(&mut doc, 75.);
    let src = dir.path().join("in.dwg");
    let out = dir.path().join("out.dwg");
    DwgWriter::write_to_file(&src, &doc).unwrap();
    let original = DwgReader::from_file(&src).unwrap().read().unwrap();
    edit(&src, &out, json!([trim(h, &cutter, 90.)])).unwrap();
    let saved = DwgReader::from_file(&out).unwrap().read().unwrap();
    let Some(EntityType::Dimension(d)) = saved.get_entity(moving) else {
        panic!()
    };
    assert_eq!(d.measurement(), 75.);
    assert_eq!(saved.objects.get(&id), original.objects.get(&id));
    assert_eq!(saved.get_entity(fixed), original.get_entity(fixed));
    let Some(EntityType::Dimension(d)) = saved.get_entity(fixed) else {
        panic!()
    };
    let block = original.block_records.get(&d.base().block_name).unwrap();
    for &member in &block.entity_handles {
        assert_eq!(saved.get_entity(member), original.get_entity(member));
    }
}

#[test]
fn cutting_a_dimensioned_hatch_boundary_is_atomic() {
    use acadrust::{
        entities::{
            hatch::{BoundaryEdge, BoundaryPath, LineEdge},
            Hatch,
        },
        Vector2,
    };
    let dir = tempfile::tempdir().unwrap();
    let (mut doc, h, _) = pair();
    let mut path = BoundaryPath::external();
    for (x, y, u, v) in [(0., 0., 100., 0.), (100., 0., 50., 50.), (50., 50., 0., 0.)] {
        let support = if path.boundary_handles.is_empty() {
            h
        } else {
            doc.add_entity(EntityType::Line(Line::from_coords(x, y, 0., u, v, 0.)))
                .unwrap()
        };
        path.boundary_handles.push(support);
        path.add_edge(BoundaryEdge::Line(LineEdge {
            start: Vector2::new(x, y),
            end: Vector2::new(u, v),
        }));
    }
    let handles = path.boundary_handles.clone();
    let mut hatch = Hatch::solid();
    hatch.is_associative = true;
    hatch.seed_points.push(Vector2::new(50., 10.));
    hatch.add_path(path);
    let id = doc.add_entity(EntityType::Hatch(Box::new(hatch))).unwrap();
    for support in handles {
        doc.get_entity_mut(support)
            .unwrap()
            .common_mut()
            .reactors
            .push(id);
    }
    let cutter = edge(&mut doc, 75.);
    let src = dir.path().join("in.dwg");
    let out = dir.path().join("out.dwg");
    DwgWriter::write_to_file(&src, &doc).unwrap();
    let error = edit(&src, &out, json!([trim(h, &cutter, 90.)])).unwrap_err();
    assert!(error.contains("only direct DIMASSOC endpoints"), "{error}");
    assert!(!out.exists());
}

#[test]
fn closed_world_uses_the_changed_endpoint_even_with_a_reversed_duplicate() {
    let dir = tempfile::tempdir().unwrap();
    let (mut doc, h, dim) = pair();
    let cutter = edge(&mut doc, 75.);
    let stop = edge(&mut doc, 100.);
    let other = doc
        .add_entity(EntityType::Line(Line::from_coords(
            100., 0., 0., 0., 0., 0.,
        )))
        .unwrap();
    let src = dir.path().join("in.dwg");
    let mid = dir.path().join("cut.dwg");
    let end = dir.path().join("restored.dwg");
    DwgWriter::write_to_file(&src, &doc).unwrap();
    edit(&src, &mid, json!([trim(h, &cutter, 90.)])).unwrap();
    let key = |id: Handle| format!("{:X}", id.value());
    let submit = |id| {
        _rust_core::drawing::edit(
            mid.to_str().unwrap(),
            &json!({
                "snapshot_version":_rust_core::scene_ir::drawing_snapshot_version(&mid).unwrap(),
                "operations":[extend(h,&stop,"end")],
                "expected_changes":{"modified":[key(id),key(dim)]}
            }),
            end.to_str().unwrap(),
        )
    };
    assert!(submit(other)
        .unwrap_err()
        .starts_with("ExpectedChangesMismatch"));
    assert!(!end.exists());
    submit(h).unwrap();
    let input = DwgReader::from_file(&src).unwrap().read().unwrap();
    let read = DwgReader::from_file(&end).unwrap().read().unwrap();
    for id in [other, h, dim] {
        assert_eq!(input.get_entity(id), read.get_entity(id));
    }
}

#[test]
fn multiple_cutters_retain_only_the_segment_opposite_an_outer_pick() {
    let dir = tempfile::tempdir().unwrap();
    let (mut doc, h, label) = pair();
    let near = edge(&mut doc, 25.);
    let far = edge(&mut doc, 75.);
    let miss = edge(&mut doc, 120.);
    let src = dir.path().join("input.dwg");
    DwgWriter::write_to_file(&src, &doc).unwrap();
    let request = |a: &str, b: &str, pick: f64| {
        let mut op = trim(h, a, pick);
        op["against"] = json!([a, b]);
        json!([op])
    };
    for (i, (a, b, pick, x, y)) in [
        (&near, &far, 10., 25., 100.),
        (&far, &near, 10., 25., 100.),
        (&near, &far, 90., 0., 75.),
        (&far, &near, 90., 0., 75.),
    ]
    .into_iter()
    .enumerate()
    {
        let out = dir.path().join(format!("{i}.dwg"));
        let receipt = edit(&src, &out, request(a, b, pick)).unwrap();
        assert_eq!(receipt["changes"][0]["removed_length"], 25.);
        let read = DwgReader::from_file(&out).unwrap().read().unwrap();
        let Some(EntityType::Line(l)) = read.get_entity(h) else {
            panic!()
        };
        assert_eq!((l.start.x, l.end.x), (x, y));
        let Some(EntityType::Dimension(d)) = read.get_entity(label) else {
            panic!()
        };
        assert_eq!(d.measurement(), 75.);
        assert_eq!(d.base().actual_measurement, 75.);
    }
    let out = dir.path().join("reject.dwg");
    for ops in [
        request(&near, &miss, 10.),
        request(&far, &far, 90.),
        request(&near, &far, 50.),
        request(&near, &far, 75.),
    ] {
        assert!(edit(&src, &out, ops).is_err());
        assert!(!out.exists());
    }
}

#[test]
fn explicit_hatch_driver_matches_direct_wall_move_and_restores_after_extend() {
    let dir = tempfile::tempdir().unwrap();
    let (mut doc, lines, _, _) = super::chain::box_with_dimensions();
    let near = edge(&mut doc, 25.);
    let far = edge(&mut doc, 75.);
    let stop = edge(&mut doc, 0.);
    let src = dir.path().join("input.dwg");
    let direct = dir.path().join("direct.dwg");
    let cut = dir.path().join("cut.dwg");
    let back = dir.path().join("back.dwg");
    DwgWriter::write_to_file(&src, &doc).unwrap();
    let hx = |h: Handle| format!("{:X}", h.value());
    let mut op = trim(lines[1], &near, 10.);
    op["against"] = json!([far, near]);
    op["reconnect_handle"] = json!(hx(lines[0]));
    let mut undo = extend(lines[1], &stop, "start");
    undo["reconnect_handle"] = json!(hx(lines[0]));
    let mut wall = move_line(lines[0], [25., 0.]);
    wall["on_association"] = json!("reconnect");
    edit(&src, &direct, json!([wall])).unwrap();
    let result = edit(&src, &cut, json!([op])).unwrap();
    assert_eq!(
        result["changes"][0]["reconnect"]["handle_hex"],
        hx(lines[0])
    );
    edit(&cut, &back, json!([undo])).unwrap();
    for (expected, actual) in [(&direct, &cut), (&src, &back)] {
        let a = DwgReader::from_file(expected).unwrap().read().unwrap();
        let b = DwgReader::from_file(actual).unwrap().read().unwrap();
        assert_eq!(a.entities().count(), b.entities().count());
        for e in a.entities() {
            assert_eq!(b.get_entity(e.common().handle), Some(e));
        }
        for (id, obj) in &a.objects {
            if matches!(obj, ObjectType::Associative(_)) {
                assert_eq!(b.objects.get(id), Some(obj));
            }
        }
    }
    let once = dir.path().join("once.dwg");
    let result = edit(&src, &once, json!([op, undo])).unwrap();
    assert_eq!(result["impact"]["modified"], json!([]));
    let original = std::fs::read(&src).unwrap();
    let reject = dir.path().join("reject.dwg");
    let mut moving_cutter = op.clone();
    moving_cutter["against"] = json!([near, hx(lines[0])]);
    let mut wrong = op.clone();
    wrong["reconnect_handle"] = json!(hx(lines[2]));
    let mut crossed = op.clone();
    crossed["against"] = json!([far]);
    for invalid in [moving_cutter, wrong, crossed, trim(lines[1], &near, 10.)] {
        assert!(edit(&src, &reject, json!([invalid])).is_err());
        assert!(!reject.exists());
        assert_eq!(original, std::fs::read(&src).unwrap());
    }
}
