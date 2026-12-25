use super::*;
use acadrust::objects::{AssociativeData, ObjectType};

fn fixture() -> (CadDocument, Handle, Handle, Handle, [Handle; 2]) {
    let (mut doc, ids, _) =
        reconnect::linked(&[(0., 0.), (100., 0.), (100., 50.), (0., 50.)], true);
    let points = [100., 80.].map(|y| Vector3::new(300., y, 0.));
    let lines = points.map(|p| {
        doc.add_entity(EntityType::Line(Line::from_points(
            p,
            Vector3::new(200., p.y, 0.),
        )))
        .unwrap()
    });
    let mut d = DimensionAligned::new(points[0], points[1]);
    d.set_offset(10.);
    d.base.definition_point = d.definition_point;
    d.base.actual_measurement = 20.;
    let dim = doc
        .add_entity(EntityType::Dimension(Box::new(Dimension::Aligned(d))))
        .unwrap();
    doc.build_dimension_block(dim).unwrap();
    let id = doc
        .associate_dimension_point(dim, 0, lines[0], DimensionOsnap::Start)
        .unwrap();
    doc.associate_dimension_point(dim, 1, lines[1], DimensionOsnap::Start)
        .unwrap();
    for h in [dim, ids[0]] {
        let r = &mut doc.get_entity_mut(h).unwrap().common_mut().reactors;
        if !r.contains(&id) {
            r.push(id);
        }
    }
    let Some(ObjectType::Associative(obj)) = doc.objects.get_mut(&id) else {
        panic!()
    };
    let AssociativeData::DimensionAssociation(data) = &mut obj.data else {
        panic!()
    };
    data.references[0][0].osnap_point = points[0];
    let previous = data.references[0][0].clone();
    let foot = &mut data.references[1][0];
    foot.osnap_point = points[1];
    foot.osnap_type = 8;
    foot.has_last_point_reference = true;
    data.references[1].push(previous);
    (doc, ids[0], id, dim, lines)
}

fn request(line: Handle, dy: f64) -> Value {
    let mut op = move_line(line, [0., dy]);
    op["on_association"] = json!("reconnect");
    json!([op])
}

#[test]
fn a_legacy_notice_preserves_both_witnesses_display_and_notification_list() {
    let (doc, line, id, dim, lines) = fixture();
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("in.dwg");
    DwgWriter::write_to_file(&src, &doc).unwrap();
    let before = DwgReader::from_file(&src).unwrap().read().unwrap();
    let Some(EntityType::Dimension(d)) = before.get_entity(dim) else {
        panic!()
    };
    let block = before.block_records.get(&d.base().block_name).unwrap();
    let mut current = src;
    for (dy, file) in [(5., "out.dwg"), (-5., "back.dwg")] {
        let out = dir.path().join(file);
        edit(&current, &out, request(line, dy)).unwrap();
        let read = DwgReader::from_file(&out).unwrap().read().unwrap();
        assert_eq!(read.objects.get(&id), before.objects.get(&id));
        assert_eq!(
            read.get_entity(line).unwrap().common().reactors,
            before.get_entity(line).unwrap().common().reactors
        );
        for &h in lines.iter().chain([&dim]).chain(&block.entity_handles) {
            assert_eq!(read.get_entity(h), before.get_entity(h));
        }
        current = out;
    }
}

#[test]
fn refuses_broken_notices_and_moving_witnesses() {
    let (base, line, id, _, lines) = fixture();
    let dir = tempfile::tempdir().unwrap();
    for case in ["missing", "duplicate", "chain", "moving"] {
        let mut doc = base.clone();
        match case {
            "missing" => doc
                .get_entity_mut(lines[0])
                .unwrap()
                .common_mut()
                .reactors
                .clear(),
            "duplicate" => doc
                .get_entity_mut(line)
                .unwrap()
                .common_mut()
                .reactors
                .push(id),
            _ => {
                let Some(ObjectType::Associative(obj)) = doc.objects.get_mut(&id) else {
                    panic!()
                };
                let AssociativeData::DimensionAssociation(data) = &mut obj.data else {
                    panic!()
                };
                if case == "chain" {
                    data.references[1][1].xrefs = vec![lines[1]];
                } else {
                    data.references[1][0].xrefs = vec![line];
                }
            }
        }
        let src = dir.path().join(format!("{case}.dwg"));
        let out = dir.path().join("out.dwg");
        DwgWriter::write_to_file(&src, &doc).unwrap();
        assert!(edit(&src, &out, request(line, 5.)).is_err(), "{case}");
        assert!(!out.exists());
    }
}
