use super::*;
use acadrust::LwPolyline;

fn fixture() -> (CadDocument, Handle, [Handle; 2], Handle, Handle) {
    projection_fixture(false)
}

fn projection_fixture(intersection: bool) -> (CadDocument, Handle, [Handle; 2], Handle, Handle) {
    let (mut doc, driver, hatch) = rectangle();
    let Some(EntityType::Hatch(fill)) = doc.get_entity(hatch) else {
        panic!()
    };
    let upper = fill.paths[0].boundary_handles[1];
    let mut d = DimensionAligned::new(Vector3::new(25., 70., 0.), Vector3::new(25., 50., 0.));
    d.set_offset(10.);
    d.base.definition_point = d.definition_point;
    d.base.actual_measurement = 20.;
    let dim = doc
        .add_entity(EntityType::Dimension(Box::new(Dimension::Aligned(d))))
        .unwrap();
    doc.build_dimension_block(dim).unwrap();
    let (source, id) = if intersection {
        let main = doc
            .add_entity(EntityType::Line(Line::from_coords(
                25., 80., 0., 25., 60., 0.,
            )))
            .unwrap();
        let other = doc
            .add_entity(EntityType::Line(Line::from_coords(
                0., 70., 0., 50., 70., 0.,
            )))
            .unwrap();
        let id = doc
            .associate_dimension_point(dim, 0, main, DimensionOsnap::Start)
            .unwrap();
        doc.get_entity_mut(other)
            .unwrap()
            .common_mut()
            .reactors
            .push(id);
        let Some(ObjectType::Associative(obj)) = doc.objects.get_mut(&id) else {
            panic!()
        };
        let AssociativeData::DimensionAssociation(data) = &mut obj.data else {
            panic!()
        };
        let first = &mut data.references[0][0];
        first.osnap_type = 11;
        first.osnap_distance = 0.5;
        first.osnap_point = Vector3::ZERO;
        first.intersection_objects = vec![other];
        first.intersection_subent_type = 2;
        (main, id)
    } else {
        let poly = LwPolyline::from_points(vec![Vector2::new(25., 80.), Vector2::new(25., 70.)]);
        let source = doc.add_entity(EntityType::LwPolyline(poly)).unwrap();
        (
            source,
            doc.associate_dimension_vertex(dim, 0, source, 1).unwrap(),
        )
    };
    assert_eq!(
        doc.associate_dimension_point(dim, 1, upper, DimensionOsnap::Start)
            .unwrap(),
        id
    );
    doc.get_entity_mut(dim)
        .unwrap()
        .common_mut()
        .reactors
        .push(id);
    let Some(ObjectType::Associative(obj)) = doc.objects.get_mut(&id) else {
        panic!()
    };
    let AssociativeData::DimensionAssociation(data) = &mut obj.data else {
        panic!()
    };
    let previous = data.references[0][0].clone();
    let slot = &mut data.references[1];
    slot[0].osnap_type = 8;
    slot[0].osnap_distance = 0.75;
    slot[0].osnap_point = Vector3::ZERO;
    slot[0].has_last_point_reference = true;
    slot.push(previous);
    (doc, driver, [source, upper], dim, id)
}

fn operation(h: Handle, dy: f64) -> Value {
    let mut op = move_line(h, [0., dy]);
    op["on_association"] = json!("reconnect");
    json!([op])
}

#[test]
fn stationary_apparent_intersection_requires_both_witnesses_and_finite_supports() {
    let dir = tempfile::tempdir().unwrap();
    for case in ["ok", "stale", "extension", "drive"] {
        let (mut doc, driver, [main, upper], dim, id) = projection_fixture(true);
        let Some(ObjectType::Associative(obj)) = doc.objects.get_mut(&id) else {
            panic!()
        };
        let AssociativeData::DimensionAssociation(data) = &mut obj.data else {
            panic!()
        };
        let other = data.references[0][0].intersection_objects[0];
        if case == "stale" {
            data.references[0][0].osnap_distance = 0.25;
            data.references[1][1].osnap_distance = 0.25;
        }
        if case == "extension" {
            let Some(EntityType::Line(l)) = doc.get_entity_mut(other) else {
                panic!()
            };
            l.end.x = 20.;
        }
        let src = dir.path().join(format!("{case}.dwg"));
        let dst = dir.path().join(format!("{case}-out.dwg"));
        DwgWriter::write_to_file(&src, &doc).unwrap();
        let h = if case == "drive" { upper } else { driver };
        let result = edit(&src, &dst, operation(h, 5.));
        if case == "ok" {
            result.unwrap();
            let before = DwgReader::from_file(&src).unwrap().read().unwrap();
            let after = DwgReader::from_file(&dst).unwrap().read().unwrap();
            assert_eq!(before.objects.get(&id), after.objects.get(&id));
            for source in [main, other, upper, dim] {
                assert_eq!(before.get_entity(source), after.get_entity(source));
            }
        } else {
            let err = result.unwrap_err();
            let expected = if case == "drive" {
                "invalid DIMASSOC chain sources"
            } else {
                "invalid stationary DIMASSOC"
            };
            assert!(err.contains(expected), "{case}: {err}");
            assert!(!dst.exists());
        }
    }
}

#[test]
fn frozen_polyline_endpoint_and_projection_survive_reopen_but_cannot_drive() {
    let (doc, driver, sources, dim, id) = fixture();
    let err = frozen_roundtrip_then_drive(&doc, driver, &sources, dim, id);
    assert!(err.contains("invalid DIMASSOC chain sources"), "{err}");
}

fn frozen_roundtrip_then_drive(
    doc: &CadDocument,
    driver: Handle,
    sources: &[Handle],
    dim: Handle,
    id: Handle,
) -> String {
    let dir = tempfile::tempdir().unwrap();
    let mut src = dir.path().join("in.dwg");
    DwgWriter::write_to_file(&src, doc).unwrap();
    let before = DwgReader::from_file(&src).unwrap().read().unwrap();
    let Some(EntityType::Dimension(d)) = before.get_entity(dim) else {
        panic!()
    };
    let name = &d.base().block_name;
    let block = before.block_records.get(name).unwrap();
    let dict = d.base().common.xdictionary_handle.unwrap();
    for (dy, file) in [(5., "next.dwg"), (-5., "back.dwg")] {
        let dst = dir.path().join(file);
        edit(&src, &dst, operation(driver, dy)).unwrap();
        let read = DwgReader::from_file(&dst).unwrap().read().unwrap();
        assert_eq!(read.objects.get(&id), before.objects.get(&id));
        assert_eq!(read.objects.get(&dict), before.objects.get(&dict));
        assert_eq!(read.block_records.get(name), Some(block));
        for &h in sources.iter().chain([&dim]).chain(&block.entity_handles) {
            assert_eq!(read.get_entity(h), before.get_entity(h));
        }
        src = dst;
    }
    let dst = dir.path().join("reject.dwg");
    let support = *sources.last().unwrap();
    let err = edit(&src, &dst, operation(support, 5.)).unwrap_err();
    assert!(!dst.exists());
    err
}

fn cached_pair() -> (CadDocument, Handle, Handle, Handle, Handle) {
    let (mut doc, driver, hatch) = rectangle();
    let Some(EntityType::Hatch(fill)) = doc.get_entity(hatch) else {
        panic!()
    };
    let upper = fill.paths[0].boundary_handles[1];
    let Some(EntityType::Line(line)) = doc.get_entity(upper) else {
        panic!()
    };
    let (a, b) = (line.start, line.end);
    let mut d = DimensionAligned::new(a, b);
    d.set_offset(10.);
    d.base.definition_point = d.definition_point;
    d.base.actual_measurement = d.measurement();
    let dim = doc
        .add_entity(EntityType::Dimension(Box::new(Dimension::Aligned(d))))
        .unwrap();
    doc.build_dimension_block(dim).unwrap();
    let id = doc
        .associate_dimension_point(dim, 0, upper, DimensionOsnap::Start)
        .unwrap();
    assert_eq!(
        doc.associate_dimension_point(dim, 1, upper, DimensionOsnap::End)
            .unwrap(),
        id
    );
    doc.get_entity_mut(dim)
        .unwrap()
        .common_mut()
        .reactors
        .push(id);
    let Some(ObjectType::Associative(obj)) = doc.objects.get_mut(&id) else {
        panic!()
    };
    let AssociativeData::DimensionAssociation(data) = &mut obj.data else {
        panic!()
    };
    data.references[0][0].osnap_point = a;
    data.references[1][0].osnap_point = b;
    (doc, driver, upper, dim, id)
}

#[test]
fn cached_line_endpoints_survive_reopen_but_cannot_drive() {
    let (doc, driver, upper, dim, id) = cached_pair();
    let err = frozen_roundtrip_then_drive(&doc, driver, &[upper], dim, id);
    assert!(
        err.contains("expected an exact reciprocal DIMASSOC endpoint"),
        "{err}"
    );
}

#[test]
fn cached_line_endpoints_require_both_witnesses_and_the_actual_support() {
    let dir = tempfile::tempdir().unwrap();
    let dst = dir.path().join("reject.dwg");
    for case in ["first", "second", "parameter", "missing-reactor"] {
        let (mut doc, driver, _, dim, id) = cached_pair();
        let Some(ObjectType::Associative(obj)) = doc.objects.get_mut(&id) else {
            panic!()
        };
        let AssociativeData::DimensionAssociation(data) = &mut obj.data else {
            panic!()
        };
        match case {
            "first" => data.references[0][0].osnap_point.x -= 1.,
            "second" => data.references[1][0].osnap_point.x += 1.,
            "parameter" => data.references[1][0].osnap_distance = 0.,
            "missing-reactor" => doc
                .get_entity_mut(dim)
                .unwrap()
                .common_mut()
                .reactors
                .clear(),
            _ => unreachable!(),
        }
        let src = dir.path().join(format!("{case}.dwg"));
        DwgWriter::write_to_file(&src, &doc).unwrap();
        let err = edit(&src, &dst, operation(driver, 5.)).unwrap_err();
        assert!(err.contains("invalid HATCH links"), "{case}: {err}");
        assert!(!dst.exists());
    }
}

#[test]
fn frozen_projection_rejects_stale_points_wrong_previous_and_extra_notification() {
    let dir = tempfile::tempdir().unwrap();
    let dst = dir.path().join("reject.dwg");
    for case in [
        "wrong-foot",
        "wrong-previous",
        "stale-source",
        "extra",
        "duplicate",
    ] {
        let (mut doc, driver, [source, upper], _, id) = fixture();
        let Some(ObjectType::Associative(obj)) = doc.objects.get_mut(&id) else {
            panic!()
        };
        let AssociativeData::DimensionAssociation(data) = &mut obj.data else {
            panic!()
        };
        let slot = &mut data.references[1];
        match case {
            "wrong-foot" => slot[0].osnap_distance = 0.5,
            "wrong-previous" => slot[1].xrefs = vec![upper],
            "stale-source" => {
                let Some(EntityType::LwPolyline(p)) = doc.get_entity_mut(source) else {
                    panic!()
                };
                p.vertices[1].location.x = 45.;
            }
            "duplicate" => doc
                .get_entity_mut(source)
                .unwrap()
                .common_mut()
                .reactors
                .push(id),
            "extra" => {
                let h = doc
                    .add_entity(EntityType::Line(Line::from_coords(
                        5., 80., 0., 40., 80., 0.,
                    )))
                    .unwrap();
                doc.get_entity_mut(h)
                    .unwrap()
                    .common_mut()
                    .reactors
                    .push(id);
            }
            _ => unreachable!(),
        }
        let src = dir.path().join(format!("{case}.dwg"));
        DwgWriter::write_to_file(&src, &doc).unwrap();
        let err = edit(&src, &dst, operation(driver, 5.)).unwrap_err();
        let expected = if case == "extra" {
            "unexpected DIMASSOC reactor"
        } else {
            "invalid stationary DIMASSOC"
        };
        assert!(err.contains(expected), "{case}: {err}");
        assert!(!dst.exists());
    }
}

#[test]
fn missing_boundary_notification_reports_the_incoming_dimension() {
    let (mut doc, driver, upper, _, id) = cached_pair();
    doc.get_entity_mut(upper)
        .unwrap()
        .common_mut()
        .reactors
        .retain(|&h| h != id);
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("in.dwg");
    let dst = dir.path().join("out.dwg");
    DwgWriter::write_to_file(&src, &doc).unwrap();
    let err = edit(&src, &dst, operation(driver, 5.)).unwrap_err();
    assert!(
        err.contains(&format!("unverified DIMASSOC {id} references {upper}")),
        "{err}"
    );
    assert!(!dst.exists());
}
