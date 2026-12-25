use super::*;

fn key(h: Handle) -> String {
    format!("{:X}", h.value())
}
fn merge(wall: Handle, keep: Handle, drop: Handle) -> Value {
    json!([{"op":"delete","etype":"LINE","handle_hex":key(wall),"on_association":"merge_hatches","keep_hatch":key(keep),"remove_hatch":key(drop)}])
}
fn boundary(doc: &CadDocument, h: Handle) -> Vec<Handle> {
    let Some(EntityType::Hatch(fill)) = doc.get_entity(h) else {
        panic!()
    };
    fill.paths[0].boundary_handles.clone()
}
fn rooms() -> (CadDocument, Handle, [Handle; 2], [Handle; 3]) {
    let (mut doc, wall, ids, dims) = super::shared::rooms(0.);
    let bottom = boundary(&doc, ids[0])[1];
    doc.associate_dimension_point(dims[0], 0, bottom, DimensionOsnap::Start)
        .unwrap();
    (doc, wall, ids, dims)
}

#[test]
fn merge_opposite_rooms_preserves_nominated_identity_and_both_seeds() {
    let dir = tempfile::tempdir().unwrap();
    let (doc, wall, [a, b], dims) = rooms();
    let src = dir.path().join("rooms.dwg");
    DwgWriter::write_to_file(&src, &doc).unwrap();
    let original = DwgReader::from_file(&src).unwrap().read().unwrap();
    for (keep, drop) in [(a, b), (b, a)] {
        let out = dir.path().join(format!("{}.dwg", key(keep)));
        let mut changed = boundary(&doc, drop)
            .into_iter()
            .filter(|&h| h != wall)
            .map(key)
            .collect::<Vec<_>>();
        let mut tx = json!({"snapshot_version":_rust_core::scene_ir::drawing_snapshot_version(&src).unwrap(),
     "operations":merge(wall,keep,drop),"expected_changes":{"removed":[key(wall),key(drop)],"modified":changed}});
        let submit =
            |t: &Value| _rust_core::drawing::edit(src.to_str().unwrap(), t, out.to_str().unwrap());
        changed.push(key(keep));
        tx["expected_changes"]["modified"] = json!(changed);
        let result = submit(&tx).unwrap();
        assert_eq!(result["readback_verified"], true);
        let read = DwgReader::from_file(&out).unwrap().read().unwrap();
        assert!(read.get_entity(wall).is_none() && read.get_entity(drop).is_none());
        let Some(EntityType::Hatch(fill)) = read.get_entity(keep) else {
            panic!()
        };
        assert!(fill.is_associative);
        assert_eq!(fill.seed_points.len(), 2);
        assert_eq!(fill.paths.len(), 1);
        assert_eq!(fill.paths[0].edges.len(), 6);
        assert_eq!(fill.area(), Some(16000.));
        for h in boundary(&read, keep) {
            let reactors = &read.get_entity(h).unwrap().common().reactors;
            assert!(reactors.contains(&keep) && !reactors.contains(&drop));
        }
        for h in dims {
            assert_eq!(read.get_entity(h), original.get_entity(h));
        }
        let next = dir.path().join(format!("shift-{}.dwg", key(keep)));
        let right = boundary(&doc, a)[2];
        edit(&out, &next, super::shared::shift(right, 10.)).unwrap();
        let shifted = DwgReader::from_file(&next).unwrap().read().unwrap();
        let Some(EntityType::Hatch(h)) = shifted.get_entity(keep) else {
            panic!()
        };
        assert_eq!(h.area(), Some(16800.));
    }
}

#[test]
fn merge_requires_two_named_compatible_regions_and_an_unconstrained_wall() {
    let dir = tempfile::tempdir().unwrap();
    for case in 0..6 {
        let (mut doc, wall, [a, b], _) = if case == 0 {
            super::shared::rooms(0.)
        } else {
            rooms()
        };
        let src = dir.path().join(format!("{case}.dwg"));
        let out = dir.path().join("rejected.dwg");
        let Some(EntityType::Hatch(fill)) = doc.get_entity_mut(b) else {
            panic!()
        };
        match case {
            1 => fill.seed_points[0].x = 30.,
            2 => fill.common.linetype_scale = 2.,
            3 => {
                fill.paths[0].boundary_handles.pop();
            }
            _ => {}
        }
        let ops = match case {
            4 => merge(wall, a, a),
            5 => merge(wall, b, wall),
            _ => merge(wall, a, b),
        };
        DwgWriter::write_to_file(&src, &doc).unwrap();
        let bytes = std::fs::read(&src).unwrap();
        assert!(edit(&src, &out, ops).is_err());
        assert!(!out.exists());
        assert_eq!(bytes, std::fs::read(&src).unwrap());
    }
}
