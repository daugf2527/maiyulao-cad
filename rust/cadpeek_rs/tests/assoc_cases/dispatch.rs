use super::*;

fn two_supports() -> (CadDocument, Handle, Handle, Handle) {
    let mut doc = CadDocument::new();
    let [a, b] = [0., 100.].map(|x| {
        doc.add_entity(EntityType::Line(Line::from_coords(x, 0., 0., x, 20., 0.)))
            .unwrap()
    });
    let mut dim = DimensionAligned::new(Vector3::ZERO, Vector3::new(100., 0., 0.));
    dim.set_offset(10.);
    dim.base.definition_point = dim.definition_point;
    dim.base.actual_measurement = 100.;
    let h = doc
        .add_entity(EntityType::Dimension(Box::new(Dimension::Aligned(dim))))
        .unwrap();
    doc.build_dimension_block(h).unwrap();
    doc.associate_dimension_point(h, 0, a, DimensionOsnap::Start)
        .unwrap();
    doc.associate_dimension_point(h, 1, b, DimensionOsnap::Start)
        .unwrap();
    (doc, a, b, h)
}

#[test]
fn dispatch_uses_final_support_positions_in_either_order() {
    let dir = tempfile::tempdir().unwrap();
    let (doc, a, b, dim) = two_supports();
    let input = dir.path().join("source.dwg");
    DwgWriter::write_to_file(&input, &doc).unwrap();
    let mut results = Vec::new();
    for (index, [left, right]) in [[a, b], [b, a]].into_iter().enumerate() {
        let out = dir.path().join(format!("{index}.dwg"));
        // The first command alone would reverse the dimension in one order.
        // Both together are an ordinary rigid translation.
        let ops = json!([move_line(left, [120., 0.]), move_line(right, [120., 0.])]);
        let response = edit(&input, &out, ops).unwrap();
        assert_eq!(response["associations_updated"], true);
        let saved = DwgReader::from_file(&out).unwrap().read().unwrap();
        let Some(EntityType::Dimension(d)) = saved.get_entity(dim) else {
            panic!()
        };
        let Dimension::Aligned(d) = d.as_ref() else {
            panic!()
        };
        assert_eq!(d.first_point, Vector3::new(120., 0., 0.));
        assert_eq!(d.second_point, Vector3::new(220., 0., 0.));
        results.push(saved);
    }
    for h in [a, b, dim] {
        assert_eq!(results[0].get_entity(h), results[1].get_entity(h));
    }
}

#[test]
fn dispatch_refuses_a_stale_stationary_witness_or_unexpected_reactor() {
    let dir = tempfile::tempdir().unwrap();
    for extra in [false, true] {
        let (mut doc, a, b, _) = two_supports();
        if extra {
            let id = doc.get_entity(a).unwrap().common().reactors[0];
            let mut unrelated = Line::from_coords(5., 5., 0., 6., 6., 0.);
            unrelated.common.reactors.push(id);
            doc.add_entity(EntityType::Line(unrelated)).unwrap();
        } else {
            let Some(EntityType::Line(line)) = doc.get_entity_mut(b) else {
                panic!()
            };
            line.start.x = 101.;
        }
        let input = dir.path().join(format!("source-{extra}.dwg"));
        DwgWriter::write_to_file(&input, &doc).unwrap();
        let before = std::fs::read(&input).unwrap();
        let out = dir.path().join("rejected.dwg");
        let err = edit(&input, &out, json!([move_line(a, [5., 0.])])).unwrap_err();
        let why = if extra {
            "unexpected DIMASSOC reactor"
        } else {
            "stale DIMASSOC slot 1"
        };
        assert!(err.contains(why), "{err}");
        assert_eq!(std::fs::read(&input).unwrap(), before);
        assert!(!out.exists());
    }
}

#[test]
fn hatch_on_existing_circle_registers_reactor_and_drives_after_reopen() {
    use acadrust::entities::Circle;
    let dir = tempfile::tempdir().unwrap();
    let mut doc = CadDocument::new();
    let h = doc
        .add_entity(EntityType::Circle(Circle::from_coords(0., 0., 0., 10.)))
        .unwrap();
    let key = format!("{:X}", h.value());
    let input = dir.path().join("original.dwg");
    let filled = dir.path().join("filled.dwg");
    let moved = dir.path().join("moved.dwg");
    DwgWriter::write_to_file(&input, &doc).unwrap();
    let before = std::fs::read(&input).unwrap();
    let op = json!({"op":"add","type":"hatch","id":"fill","refs":[key],"associative":true});
    let shift = json!({"op":"move","etype":"CIRCLE","handle_hex":key,"delta":[8.,2.]});
    let together = dir.path().join("together.dwg");
    let combined = edit(&input, &together, json!([op, shift])).unwrap();
    assert_eq!(combined["associations_updated"], true);
    let spec = json!({"snapshot_version":_rust_core::scene_ir::drawing_snapshot_version(&input).unwrap(),
        "operations":[op],"expected_changes":{"modified":[key],"added":["fill"]}});
    let result =
        _rust_core::drawing::edit(input.to_str().unwrap(), &spec, filled.to_str().unwrap())
            .unwrap();
    assert_eq!(result["closed_world"]["basis"], "readback+diff+references");
    let row = edit(&filled, &moved, json!([shift])).unwrap();
    assert_eq!(row["associations_updated"], true);
    let saved = DwgReader::from_file(&moved).unwrap().read().unwrap();
    let Some(EntityType::Circle(c)) = saved.get_entity(h) else {
        panic!()
    };
    let &[id] = c.common.reactors.as_slice() else {
        panic!()
    };
    let Some(EntityType::Hatch(fill)) = saved.get_entity(id) else {
        panic!()
    };
    assert_eq!(fill.paths[0].boundary_handles, [h]);
    let [acadrust::entities::hatch::BoundaryEdge::CircularArc(edge)] =
        fill.paths[0].edges.as_slice()
    else {
        panic!()
    };
    assert_eq!(edge.center, acadrust::Vector2::new(8., 2.));
    let single = DwgReader::from_file(&together).unwrap().read().unwrap();
    let Some(EntityType::Circle(other)) = single.get_entity(h) else {
        panic!()
    };
    assert_eq!(other.center, c.center);
    assert_eq!(other.common.reactors, [id]);
    let Some(EntityType::Hatch(other)) = single.get_entity(id) else {
        panic!()
    };
    assert!(other.is_associative);
    assert_eq!(other.paths, fill.paths);
    assert_eq!(std::fs::read(&input).unwrap(), before);
}

#[test]
fn fixed_two_vertex_polyline_requires_matching_marker_and_endpoint() {
    use acadrust::{
        objects::{AssociativeData, ObjectType},
        LwPolyline, Vector2,
    };
    let dir = tempfile::tempdir().unwrap();
    for (i, (marker, x)) in [(1, 100.), (0, 100.), (2, 100.), (1, 101.)]
        .into_iter()
        .enumerate()
    {
        let (mut doc, a, b, dim) = two_supports();
        let e = doc.get_entity_mut(b).unwrap();
        let mut poly = LwPolyline::new();
        poly.common = e.common().clone();
        let id = poly.common.reactors[0];
        poly.add_point(Vector2::new(x, 0.));
        poly.add_point(Vector2::new(x, 20.));
        *e = EntityType::LwPolyline(poly);
        let Some(ObjectType::Associative(o)) = doc.objects.get_mut(&id) else {
            panic!()
        };
        let AssociativeData::DimensionAssociation(d) = &mut o.data else {
            panic!()
        };
        d.references[1][0].main_gs_marker = marker;
        let src = dir.path().join(format!("in{i}.dwg"));
        let out = dir.path().join(format!("out{i}.dwg"));
        DwgWriter::write_to_file(&src, &doc).unwrap();
        let r = edit(&src, &out, json!([move_line(a, [5., 0.])]));
        if i != 0 {
            assert!(r.is_err() && !out.exists());
            continue;
        }
        r.unwrap();
        let read = DwgReader::from_file(&out).unwrap().read().unwrap();
        let Some(EntityType::Dimension(d)) = read.get_entity(dim) else {
            panic!()
        };
        let Dimension::Aligned(d) = d.as_ref() else {
            panic!()
        };
        assert_eq!(d.first_point.x, 5.);
        assert_eq!(d.second_point.x, 100.);
    }
}
