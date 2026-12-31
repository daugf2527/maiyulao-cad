use super::*;

#[test]
fn picked_closed_chain_uses_wraparound_and_preserves_unused_curves() {
    for (rotation, arc) in [(0, false), (1, false), (2, true)] {
        let (mut doc, driver, side, owner) = fixed_polyline_room();
        let Some(EntityType::LwPolyline(poly)) = doc.get_entity_mut(side) else {
            panic!()
        };
        poly.close();
        if arc {
            // The arc runs below the visible cut. Its chord is not a support.
            poly.vertices[3].bulge = -0.25;
        }
        poly.vertices.rotate_left(rotation);
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("src.dwg");
        let out = dir.path().join("out.dwg");
        let back = dir.path().join("back.dwg");
        DwgWriter::write_to_file(&src, &doc).unwrap();
        let before = DwgReader::from_file(&src).unwrap().read().unwrap();
        edit(&src, &out, request(driver, [0., -5.])).unwrap();
        let saved = DwgReader::from_file(&out).unwrap().read().unwrap();
        assert_eq!(saved.get_entity(side), before.get_entity(side));
        let Some(EntityType::Hatch(fill)) = saved.get_entity(owner) else {
            panic!()
        };
        assert!(fill.is_associative);
        assert_eq!(fill.paths[0].boundary_handles, [side, driver]);
        let [BoundaryEdge::Polyline(p)] = fill.paths[0].edges.as_slice() else {
            panic!()
        };
        assert_eq!(p.vertices[0], Vector3::new(0., -5., 0.));
        assert_eq!(p.vertices[1], Vector3::new(100., -5., 0.));
        edit(&out, &back, request(driver, [0., 5.])).unwrap();
        let restored = DwgReader::from_file(&back).unwrap().read().unwrap();
        for e in before.entities() {
            assert_eq!(restored.get_entity(e.common().handle), Some(e));
        }
    }
}

#[test]
fn no_implicit_closure_or_crossing_unused_polyline_spans() {
    for case in ["open", "curved", "crossing", "arc_crossing"] {
        let (mut doc, driver, side, _) = fixed_polyline_room();
        let Some(EntityType::LwPolyline(poly)) = doc.get_entity_mut(side) else {
            panic!()
        };
        poly.close();
        match case {
            "open" => {
                poly.vertices.rotate_left(1);
                poly.is_closed = false;
            }
            "curved" => {
                poly.vertices.rotate_left(1);
                poly.vertices[3].bulge = 0.5;
            }
            "crossing" => poly.add_point(Vector2::new(50., -2.)),
            "arc_crossing" => poly.vertices[3].bulge = 0.15,
            _ => unreachable!(),
        }
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("src.dwg");
        let out = dir.path().join("out.dwg");
        DwgWriter::write_to_file(&src, &doc).unwrap();
        assert!(
            edit(&src, &out, request(driver, [0., -5.])).is_err(),
            "{case}"
        );
        assert!(!out.exists());
    }
}

#[test]
fn reconnect_in_one_elevated_plane_restores_z_and_rejects_mixed_sources() {
    let z = -10.625_f64;
    for side_z in [z, z.next_up(), 0.] {
        let (mut doc, driver, side, owner) = fixed_polyline_room();
        let Some(EntityType::Line(line)) = doc.get_entity_mut(driver) else {
            panic!()
        };
        line.start.z = z;
        line.end.z = z;
        let Some(EntityType::LwPolyline(p)) = doc.get_entity_mut(side) else {
            panic!()
        };
        p.elevation = side_z;
        let Some(EntityType::Hatch(fill)) = doc.get_entity_mut(owner) else {
            panic!()
        };
        fill.elevation = z;
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("src.dwg");
        let out = dir.path().join("out.dwg");
        let back = dir.path().join("back.dwg");
        DwgWriter::write_to_file(&src, &doc).unwrap();
        let before = DwgReader::from_file(&src).unwrap().read().unwrap();
        let moved = edit(&src, &out, request(driver, [0., -5.]));
        if side_z != z {
            assert!(moved.is_err());
            assert!(!out.exists());
            continue;
        }
        moved.unwrap();
        let saved = DwgReader::from_file(&out).unwrap().read().unwrap();
        assert_eq!(saved.get_entity(side), before.get_entity(side));
        let Some(EntityType::Line(l)) = saved.get_entity(driver) else {
            panic!()
        };
        assert_eq!((l.start.z, l.end.z, l.start.y, l.end.y), (z, z, -5., -5.));
        let Some(EntityType::Hatch(f)) = saved.get_entity(owner) else {
            panic!()
        };
        assert_eq!(f.elevation, z);
        edit(&out, &back, request(driver, [0., 5.])).unwrap();
        let restored = DwgReader::from_file(&back).unwrap().read().unwrap();
        for e in before.entities() {
            assert_eq!(restored.get_entity(e.common().handle), Some(e));
        }
    }
}

#[test]
fn closed_support_keeps_single_vertex_dimension_and_rejects_a_stale_witness() {
    for (x, invert) in [(100., false), (100.0_f64.next_up(), false), (100., true)] {
        let (mut doc, wall, side, _) = fixed_polyline_room();
        let Some(EntityType::LwPolyline(poly)) = doc.get_entity_mut(side) else {
            panic!()
        };
        if !invert {
            poly.close();
        }
        let mut dim = DimensionAligned::new(Vector3::new(0., 50., 0.), Vector3::new(x, 50., 0.));
        if invert {
            dim.base.normal = Vector3::new(0., 0., -1.);
        }
        dim.set_offset(10.);
        dim.base.definition_point = dim.definition_point;
        let label = doc
            .add_entity(EntityType::Dimension(Box::new(Dimension::Aligned(dim))))
            .unwrap();
        doc.build_dimension_block(label).unwrap();
        let snap = doc.associate_dimension_vertex(label, 1, side, 2).unwrap();
        doc.get_entity_mut(label)
            .unwrap()
            .common_mut()
            .reactors
            .push(snap);
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("source.dwg");
        let out = dir.path().join("saved.dwg");
        DwgWriter::write_to_file(&src, &doc).unwrap();
        let before = DwgReader::from_file(&src).unwrap().read().unwrap();
        let moved = edit(&src, &out, request(wall, [0., -5.]));
        if x != 100. || invert {
            assert!(moved.is_err());
            assert!(!out.exists());
        } else {
            moved.unwrap();
            let after = DwgReader::from_file(&out).unwrap().read().unwrap();
            assert_eq!(before.objects.get(&snap), after.objects.get(&snap));
            for h in [label, side] {
                assert_eq!(before.get_entity(h), after.get_entity(h));
            }
        }
    }
}
