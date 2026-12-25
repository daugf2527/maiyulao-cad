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
fn stationary_chain_rejects_nonreciprocal_or_moving_sources_and_partition() {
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
    for ops in [reconnect(sources[2], 5.), json!([split(driver)])] {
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
    assert!(edit(&src, &out, reconnect(driver, 5.)).is_err());
    assert!(!out.exists());
}
