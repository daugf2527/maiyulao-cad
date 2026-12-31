use super::*;

fn fixture() -> (CadDocument, Handle, [Handle; 3], Handle, Handle) {
    let (mut doc, driver, hatch) = rectangle();
    let Some(EntityType::Hatch(fill)) = doc.get_entity(hatch) else {
        panic!()
    };
    let upper = fill.paths[0].boundary_handles[1];
    let [foot, prior] = [80., 20.].map(|x| {
        doc.add_entity(EntityType::Line(Line::from_coords(x, 60., 0., x, 40., 0.)))
            .unwrap()
    });
    let mut d = DimensionAligned::new(Vector3::new(20., 50., 0.), Vector3::new(80., 50., 0.));
    d.set_offset(10.);
    d.base.definition_point = d.definition_point;
    d.base.actual_measurement = 60.;
    let dim = doc
        .add_entity(EntityType::Dimension(Box::new(Dimension::Aligned(d))))
        .unwrap();
    doc.build_dimension_block(dim).unwrap();
    let id = doc
        .associate_dimension_point(dim, 1, foot, DimensionOsnap::Start)
        .unwrap();
    for h in [prior, upper, dim] {
        doc.get_entity_mut(h)
            .unwrap()
            .common_mut()
            .reactors
            .push(id);
    }
    let Some(ObjectType::Associative(obj)) = doc.objects.get_mut(&id) else {
        panic!()
    };
    let AssociativeData::DimensionAssociation(data) = &mut obj.data else {
        panic!()
    };
    let slot = &mut data.references[1];
    let r = &mut slot[0];
    r.osnap_type = 8;
    r.osnap_distance = 0.5;
    r.osnap_point = Vector3::ZERO;
    r.has_last_point_reference = true;
    let mut prev = r.clone();
    prev.xrefs = vec![prior];
    prev.osnap_type = 11;
    prev.intersection_objects = vec![upper];
    prev.intersection_subent_type = 2;
    prev.has_last_point_reference = false;
    slot.push(prev);
    (doc, driver, [foot, prior, upper], dim, id)
}

fn reconnect(h: Handle, dy: f64) -> Value {
    let mut op = move_line(h, [0., dy]);
    op["on_association"] = json!("reconnect");
    json!([op])
}

#[test]
fn stationary_chain_preserves_intersection_and_all_display_members() {
    let (doc, driver, sources, dim, id) = fixture();
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("in.dwg");
    DwgWriter::write_to_file(&src, &doc).unwrap();
    let before = DwgReader::from_file(&src).unwrap().read().unwrap();
    let Some(EntityType::Dimension(d)) = before.get_entity(dim) else {
        panic!()
    };
    let name = &d.base().block_name;
    let block = before.block_records.get(name).unwrap();
    let mut current = src;
    for (dy, file) in [(5., "out.dwg"), (-5., "back.dwg")] {
        let out = dir.path().join(file);
        edit(&current, &out, reconnect(driver, dy)).unwrap();
        let read = DwgReader::from_file(&out).unwrap().read().unwrap();
        assert_eq!(read.objects.get(&id), before.objects.get(&id));
        assert_eq!(read.block_records.get(name), Some(block));
        for &h in sources.iter().chain([&dim]).chain(&block.entity_handles) {
            assert_eq!(read.get_entity(h), before.get_entity(h));
        }
        current = out;
    }
}

#[test]
fn stationary_chain_rejects_nonreciprocal_sources_lost_intersection_and_partition() {
    let (base, driver, sources, _, id) = fixture();
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("reject.dwg");
    for (i, h) in sources.into_iter().enumerate() {
        let mut doc = base.clone();
        doc.get_entity_mut(h)
            .unwrap()
            .common_mut()
            .reactors
            .retain(|&r| r != id);
        let src = dir.path().join(format!("missing-{i}.dwg"));
        DwgWriter::write_to_file(&src, &doc).unwrap();
        assert!(edit(&src, &out, reconnect(driver, 5.)).is_err());
        assert!(!out.exists());
    }
    let src = dir.path().join("in.dwg");
    DwgWriter::write_to_file(&src, &base).unwrap();
    for ops in [reconnect(sources[2], 15.), json!([split(driver)])] {
        assert!(edit(&src, &out, ops).is_err());
        assert!(!out.exists());
    }
    let mut extra = base;
    let h = extra
        .add_entity(EntityType::Line(Line::from_coords(
            200., 0., 0., 300., 0., 0.,
        )))
        .unwrap();
    extra
        .get_entity_mut(h)
        .unwrap()
        .common_mut()
        .reactors
        .push(id);
    let src = dir.path().join("extra.dwg");
    DwgWriter::write_to_file(&src, &extra).unwrap();
    for h in [driver, sources[2]] {
        let err = edit(&src, &out, reconnect(h, 5.)).unwrap_err();
        assert!(err.contains("unexpected DIMASSOC reactor"), "{err}");
        assert!(!out.exists());
    }
}

#[test]
fn chained_dimension_rejects_a_reactor_on_a_hidden_block_marker() {
    let (doc, lower, [_, _, upper], _, id) = fixture();
    let dir = tempfile::tempdir().unwrap();
    let initial = dir.path().join("initial.dwg");
    DwgWriter::write_to_file(&initial, &doc).unwrap();
    let mut doc = DwgReader::from_file(&initial).unwrap().read().unwrap();
    let marker = doc
        .block_records
        .get("*Model_Space")
        .unwrap()
        .block_entity_handle;
    doc.get_entity_mut(marker)
        .unwrap()
        .common_mut()
        .reactors
        .push(id);
    let src = dir.path().join("with-marker.dwg");
    DwgWriter::write_to_file(&src, &doc).unwrap();
    let before = DwgReader::from_file(&src).unwrap().read().unwrap();
    assert!(before
        .get_entity(marker)
        .unwrap()
        .common()
        .reactors
        .contains(&id));
    let out = dir.path().join("reject.dwg");
    for h in [lower, upper] {
        let err = edit(&src, &out, reconnect(h, 5.)).unwrap_err();
        assert!(err.contains("unexpected DIMASSOC reactor"), "{err}");
        assert!(!out.exists());
    }
}

#[test]
fn driven_chain_recomputes_crossing_and_foot_on_each_reopen() {
    let (doc, _, [foot, prior, upper], dim, id) = fixture();
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("in.dwg");
    DwgWriter::write_to_file(&src, &doc).unwrap();
    let before = DwgReader::from_file(&src).unwrap().read().unwrap();
    let mut current = src;
    for (dy, y, t, file) in [(5., 55., 0.25, "out.dwg"), (-5., 50., 0.5, "back.dwg")] {
        let out = dir.path().join(file);
        edit(&current, &out, reconnect(upper, dy)).unwrap();
        let read = DwgReader::from_file(&out).unwrap().read().unwrap();
        let Some(EntityType::Dimension(d)) = read.get_entity(dim) else {
            panic!()
        };
        let Dimension::Aligned(d) = d.as_ref() else {
            panic!()
        };
        assert_eq!(d.first_point, Vector3::new(20., 50., 0.));
        assert_eq!(d.second_point, Vector3::new(80., y, 0.));
        assert_eq!(d.base.actual_measurement, 60f64.hypot(y - 50.));
        let Some(ObjectType::Associative(obj)) = read.objects.get(&id) else {
            panic!()
        };
        let AssociativeData::DimensionAssociation(data) = &obj.data else {
            panic!()
        };
        let [a, b] = data.references[1].as_slice() else {
            panic!()
        };
        assert_eq!([a.osnap_distance, b.osnap_distance], [t, t]);
        assert_eq!(a.xrefs, [foot]);
        assert_eq!(b.xrefs, [prior]);
        assert_eq!(b.intersection_objects, [upper]);
        for h in [foot, prior] {
            assert_eq!(read.get_entity(h), before.get_entity(h));
        }
        current = out;
    }
}

#[test]
fn driven_chain_rejects_stale_parameters_and_clamped_feet_atomically() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("reject.dwg");
    for (i, t) in [
        (0, 1f64.next_up()),
        (1, 1f64.next_up()),
        (0, 0.5f64.next_down()),
        (1, 0.5f64.next_up()),
    ] {
        let (mut doc, _, [_, _, upper], _, id) = fixture();
        let Some(ObjectType::Associative(obj)) = doc.objects.get_mut(&id) else {
            panic!()
        };
        let AssociativeData::DimensionAssociation(data) = &mut obj.data else {
            panic!()
        };
        data.references[1][i].osnap_distance = t;
        let src = dir.path().join(format!("invalid-{i}-{}.dwg", t.to_bits()));
        DwgWriter::write_to_file(&src, &doc).unwrap();
        let err = edit(&src, &out, reconnect(upper, 5.)).unwrap_err();
        assert!(err.contains("stale or locked DIMASSOC chain"), "{err}");
        assert!(!out.exists());
    }
    let (mut doc, _, [foot, _, upper], _, _) = fixture();
    let Some(EntityType::Line(l)) = doc.get_entity_mut(foot) else {
        panic!()
    };
    l.start.y = 54.;
    l.end.y = 46.;
    let src = dir.path().join("clamp.dwg");
    DwgWriter::write_to_file(&src, &doc).unwrap();
    let err = edit(&src, &out, reconnect(upper, 5.)).unwrap_err();
    assert!(err.contains("interior DIMASSOC chain parameter"), "{err}");
    assert!(!out.exists());
}

#[test]
fn extended_snap_requires_adjacent_ordinate_and_both_stored_parameters() {
    let dir = tempfile::tempdir().unwrap();
    for (name, t, stale) in [
        ("valid", 1_f64.next_up(), false),
        ("far", 1.5, false),
        ("bad", 1_f64.next_up(), true),
    ] {
        let (mut doc, _, hatch) = rectangle();
        let Some(EntityType::Hatch(fill)) = doc.get_entity(hatch) else {
            panic!()
        };
        let upper = fill.paths[0].boundary_handles[1];
        let driver = fill.paths[0].boundary_handles[0];
        let [target, main] = [0., 80.].map(|x| {
            doc.add_entity(EntityType::Line(Line::from_coords(x, 18., 0., x, 50., 0.)))
                .unwrap()
        });
        let y = 18. + t * 32.;
        let mut dim = acadrust::entities::DimensionLinear::horizontal(
            Vector3::new(80., y, 0.),
            Vector3::new(0., y, 0.),
        );
        dim.set_offset(10.);
        dim.base.definition_point = dim.definition_point;
        dim.base.actual_measurement = 80.;
        let h = doc
            .add_entity(EntityType::Dimension(Box::new(Dimension::Linear(dim))))
            .unwrap();
        doc.build_dimension_block(h).unwrap();
        let id = doc
            .associate_dimension_point(h, 1, target, DimensionOsnap::End)
            .unwrap();
        for support in [main, upper, h] {
            doc.get_entity_mut(support)
                .unwrap()
                .common_mut()
                .reactors
                .push(id);
        }
        let Some(ObjectType::Associative(obj)) = doc.objects.get_mut(&id) else {
            panic!()
        };
        let AssociativeData::DimensionAssociation(data) = &mut obj.data else {
            panic!()
        };
        let slot = &mut data.references[1];
        let foot = &mut slot[0];
        foot.osnap_type = 8;
        foot.osnap_distance = t;
        foot.osnap_point = Vector3::ZERO;
        foot.has_last_point_reference = true;
        let mut prev = foot.clone();
        prev.osnap_type = 11;
        prev.xrefs = vec![main];
        prev.intersection_objects = vec![upper];
        prev.intersection_subent_type = 2;
        prev.has_last_point_reference = false;
        if stale {
            prev.osnap_distance = 1.5;
        }
        slot.push(prev);
        let src = dir.path().join(format!("{name}.dwg"));
        let dst = dir.path().join(format!("{name}-out.dwg"));
        DwgWriter::write_to_file(&src, &doc).unwrap();
        let mut op = move_line(driver, [5., 0.]);
        op["on_association"] = json!("reconnect");
        let result = edit(&src, &dst, json!([op]));
        if name == "valid" {
            assert_eq!(result.unwrap()["readback_verified"], true);
            let before = DwgReader::from_file(&src).unwrap().read().unwrap();
            let after = DwgReader::from_file(&dst).unwrap().read().unwrap();
            assert_eq!(before.objects.get(&id), after.objects.get(&id));
            assert_eq!(before.get_entity(h), after.get_entity(h));
        } else {
            assert!(result
                .unwrap_err()
                .contains("unverified extended DIMASSOC witnesses"));
            assert!(!dst.exists());
        }
    }
}
