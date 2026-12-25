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
