use super::*;

// The upper triangle uses both physical endpoints. The lower rectangle
// picks only the interior of the same LINE, leaving two overhangs.
fn pair(reverse: bool, left: f64) -> (CadDocument, Handle) {
    let (mut doc, ids, first) = linked(&[(0., 0.), (100., 0.), (50., 50.)], true);
    let points = [(left, 0.), (75., 0.), (75., -30.), (left, -30.)];
    let mut path = BoundaryPath::external();
    path.add_edge(BoundaryEdge::Polyline(PolylineEdge::new(
        points.map(|(x, y)| Vector2::new(x, y)).to_vec(),
        true,
    )));
    path.boundary_handles.push(ids[0]);
    for (&(x, y), &(u, v)) in points.iter().zip(points.iter().cycle().skip(1)).skip(1) {
        path.boundary_handles.push(
            doc.add_entity(EntityType::Line(Line::from_coords(x, y, 0., u, v, 0.)))
                .unwrap(),
        );
    }
    let handles = path.boundary_handles.clone();
    let mut fill = Hatch::solid();
    fill.is_associative = true;
    fill.paths.push(path);
    fill.seed_points.push(Vector2::new(50., -10.));
    let second = doc.add_entity(EntityType::Hatch(Box::new(fill))).unwrap();
    for h in handles {
        doc.get_entity_mut(h)
            .unwrap()
            .common_mut()
            .reactors
            .push(second);
    }
    if reverse {
        let mut a = doc.get_entity(first).unwrap().clone();
        let mut b = doc.get_entity(second).unwrap().clone();
        std::mem::swap(a.common_mut(), b.common_mut());
        *doc.get_entity_mut(first).unwrap() = b;
        *doc.get_entity_mut(second).unwrap() = a;
        for h in ids.iter().skip(1).copied() {
            doc.get_entity_mut(h).unwrap().common_mut().reactors = vec![second];
        }
        let Some(EntityType::Hatch(fill)) = doc.get_entity(first) else {
            panic!()
        };
        for h in fill.paths[0].boundary_handles.clone().into_iter().skip(1) {
            doc.get_entity_mut(h).unwrap().common_mut().reactors = vec![first];
        }
    }
    (doc, ids[0])
}

#[test]
fn shared_endpoint_respects_interior_cuts_in_both_owner_orders() {
    for reverse in [false, true] {
        for left in [25., 10., 5., 0.] {
            let (doc, h) = pair(reverse, left);
            let dir = tempfile::tempdir().unwrap();
            let src = dir.path().join("in.dwg");
            let out = dir.path().join("out.dwg");
            let back = dir.path().join("back.dwg");
            DwgWriter::write_to_file(&src, &doc).unwrap();
            let before = DwgReader::from_file(&src).unwrap().read().unwrap();
            let result = edit(&src, &out, request(h, [0., 10.]));
            if left <= 10. {
                assert!(result
                    .unwrap_err()
                    .contains("conflicting HATCH support positions"));
                assert!(!out.exists());
                continue;
            }
            result.unwrap();
            let mid = DwgReader::from_file(&out).unwrap().read().unwrap();
            let Some(EntityType::Line(line)) = mid.get_entity(h) else {
                panic!()
            };
            assert_eq!(line.start, Vector3::new(90., 10., 0.));
            assert_eq!(line.end, Vector3::new(10., 10., 0.));
            edit(&out, &back, request(h, [0., -10.])).unwrap();
            let restored = DwgReader::from_file(&back).unwrap().read().unwrap();
            for e in before.entities() {
                assert_eq!(restored.get_entity(e.common().handle), Some(e));
            }
        }
    }
}

#[test]
fn separately_rounded_physical_ends_and_pick_survive_an_axial_slide() {
    let y = 50_f64;
    let (mut doc, ids, _) = linked(&[(0., 0.), (100., 0.), (100., y.next_up()), (0., y)], true);
    let Some(EntityType::Line(top)) = doc.get_entity_mut(ids[2]) else {
        panic!()
    };
    top.end = Vector3::new(100_f64.next_down(), y, 0.);
    let Some(EntityType::Line(right)) = doc.get_entity_mut(ids[1]) else {
        panic!()
    };
    right.start.y = y.next_down();
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("in.dwg");
    let out = dir.path().join("out.dwg");
    let back = dir.path().join("back.dwg");
    DwgWriter::write_to_file(&src, &doc).unwrap();
    let before = DwgReader::from_file(&src).unwrap().read().unwrap();
    edit(&src, &out, request(ids[2], [0., 0.5])).unwrap();
    let mid = DwgReader::from_file(&out).unwrap().read().unwrap();
    let Some(EntityType::Line(top)) = mid.get_entity(ids[2]) else {
        panic!()
    };
    assert_eq!(top.end, Vector3::new(100_f64.next_down(), 50.5, 0.));
    edit(&out, &back, request(ids[2], [0., -0.5])).unwrap();
    let restored = DwgReader::from_file(&back).unwrap().read().unwrap();
    for e in before.entities() {
        assert_eq!(restored.get_entity(e.common().handle), Some(e));
    }
}

#[test]
fn an_interior_pick_leaves_even_a_single_step_of_overhang_fixed() {
    let (mut doc, ids, _) = linked(&[(0., 0.), (100., 0.), (100., 50.), (0., 50.)], true);
    let Some(EntityType::Line(right)) = doc.get_entity_mut(ids[1]) else {
        panic!()
    };
    right.start.y = 50_f64.next_up();
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("in.dwg");
    let out = dir.path().join("out.dwg");
    let back = dir.path().join("back.dwg");
    DwgWriter::write_to_file(&src, &doc).unwrap();
    let before = DwgReader::from_file(&src).unwrap().read().unwrap();
    edit(&src, &out, request(ids[2], [0., -0.5])).unwrap();
    let mid = DwgReader::from_file(&out).unwrap().read().unwrap();
    assert_eq!(mid.get_entity(ids[1]), before.get_entity(ids[1]));
    edit(&out, &back, request(ids[2], [0., 0.5])).unwrap();
    let restored = DwgReader::from_file(&back).unwrap().read().unwrap();
    for e in before.entities() {
        assert_eq!(restored.get_entity(e.common().handle), Some(e));
    }
}
