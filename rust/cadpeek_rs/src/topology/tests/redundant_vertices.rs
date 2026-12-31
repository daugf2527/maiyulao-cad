use super::*;

#[test]
fn diff_ignores_zero_length_edges_but_preserves_outgoing_bulge_and_width() {
    fn drawing(closed: bool, block: bool, duplicate: bool, bulge: f64, width: f64) -> CadDocument {
        let mut doc = CadDocument::new();
        let mut poly = LwPolyline::new();
        poly.is_closed = closed;
        poly.vertices.push(LwVertex::from_coords(0., 0.));
        if duplicate {
            for _ in 0..2 {
                let mut zero = LwVertex::with_bulge(Vector2::new(100., 0.), 0.8);
                zero.start_width = 7.;
                poly.vertices.push(zero);
            }
        }
        let mut arc = LwVertex::with_bulge(Vector2::new(100., 0.), bulge);
        arc.start_width = width;
        arc.end_width = 4.;
        poly.vertices.push(arc);
        poly.vertices.push(LwVertex::from_coords(100., 60.));
        if duplicate {
            poly.vertices.push(if closed {
                LwVertex::from_coords(0., 0.)
            } else {
                LwVertex::from_coords(100., 60.)
            });
        }
        if block {
            let mut record = BlockRecord::new("EDGE");
            record.handle = doc.allocate_handle();
            poly.common.owner_handle = record.handle;
            doc.block_records.add(record).unwrap();
            doc.add_entity(EntityType::Insert(Insert::new("EDGE", Vector3::ZERO)))
                .unwrap();
        }
        doc.add_entity(EntityType::LwPolyline(poly)).unwrap();
        doc
    }

    for closed in [false, true] {
        for block in [false, true] {
            let write = |doc: CadDocument| {
                let path = temp_dxf_path("redundant");
                DxfWriter::new(&doc).write_to_file(&path).unwrap();
                path
            };
            let first = write(drawing(closed, block, true, 0.5, 2.));
            let mut guard = TempGuard(vec![first.clone()]);
            for (bulge, width, same) in [(0.5, 2., true), (0.4, 2., false), (0.5, 3., false)] {
                let other = write(drawing(closed, block, false, bulge, width));
                guard.0.push(other.clone());
                for (a, b) in [(&first, &other), (&other, &first)] {
                    let diff = diff_impl_opts(
                        a.to_str().unwrap(),
                        b.to_str().unwrap(),
                        "Model",
                        false,
                        None,
                        None,
                        None,
                        false,
                    )
                    .unwrap();
                    assert_eq!(
                        diff.changes.is_empty(),
                        same,
                        "closed={closed} block={block} bulge={bulge} width={width} changes={}",
                        diff.changes.len(),
                    );
                }
            }
        }
    }
}
