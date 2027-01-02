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
            doc.add_entity(EntityType::Insert(Box::new(Insert::new("EDGE", Vector3::ZERO))))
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

fn planar_spec(
    closed: bool,
    raw_vertices: Vec<((f64, f64), f64)>,
) -> cad_kernel::entity_geom::polyline::PlanarPolylineSpec {
    cad_kernel::entity_geom::polyline::PlanarPolylineSpec {
        raw_vertices,
        closed,
        plane: cad_kernel::transform::Mat4::IDENTITY,
    }
}

#[test]
fn compact_keeps_widths_in_lockstep_with_kept_vertices() {
    // Open: the duplicate run at (100, 0) keeps its last vertex, with that vertex's
    // bulge and widths; the open end carries no outgoing edge.
    let mut spec = planar_spec(
        false,
        vec![((0., 0.), 0.), ((100., 0.), 0.8), ((100., 0.), 0.5), ((100., 60.), 0.3)],
    );
    let mut widths = vec![[1., 1.], [7., 7.], [2., 4.], [9., 9.]];
    compact_diff_polyline(&mut spec, &mut widths);
    assert_eq!(spec.raw_vertices, vec![((0., 0.), 0.), ((100., 0.), 0.5), ((100., 60.), 0.)]);
    assert_eq!(widths, vec![[1., 1.], [2., 4.], [0., 0.]]);

    // Closed: a trailing copy of the first vertex is a zero-length closing edge.
    let mut spec = planar_spec(
        true,
        vec![((0., 0.), 0.), ((100., 0.), 0.5), ((100., 60.), 0.), ((0., 0.), 0.2)],
    );
    let mut widths = vec![[1., 1.], [2., 4.], [3., 3.], [5., 5.]];
    compact_diff_polyline(&mut spec, &mut widths);
    assert_eq!(spec.raw_vertices, vec![((0., 0.), 0.), ((100., 0.), 0.5), ((100., 60.), 0.)]);
    assert_eq!(widths, vec![[1., 1.], [2., 4.], [3., 3.]]);

    // Closed and fully collapsed: the position survives without a drawn edge.
    let mut spec = planar_spec(true, vec![((5., 5.), 0.4), ((5., 5.), 0.6)]);
    let mut widths = vec![[1., 1.], [2., 2.]];
    compact_diff_polyline(&mut spec, &mut widths);
    assert_eq!(spec.raw_vertices, vec![((5., 5.), 0.)]);
    assert_eq!(widths, vec![[0., 0.]]);
}

#[test]
fn compact_aligns_absent_widths_to_one_zero_width_per_vertex() {
    let vertices = vec![((0., 0.), 0.), ((100., 0.), 0.8), ((100., 0.), 0.5), ((100., 60.), 0.3)];
    let mut spec = planar_spec(false, vertices.clone());
    let mut widths = Vec::new();
    compact_diff_polyline(&mut spec, &mut widths);
    assert_eq!(spec.raw_vertices, vec![((0., 0.), 0.), ((100., 0.), 0.5), ((100., 60.), 0.)]);
    assert_eq!(widths, vec![[0., 0.]; 3]);

    // The comparison geometry built from it holds one bulge and one width per point,
    // which `DiffGeom::Polyline` matching indexes by.
    for closed in [false, true] {
        let (geom, _) = extract_diff_planar_polyline(
            planar_spec(closed, vertices.clone()),
            Vec::new(),
            &|v: f64| (v * 1e3).round() as i64,
            "P",
        );
        let DiffGeom::Polyline { pts, bulges, widths, .. } = geom else {
            panic!("planar polyline must yield polyline diff geometry");
        };
        assert_eq!(pts.len(), 3, "closed={closed}");
        assert_eq!(bulges.len(), pts.len(), "closed={closed}");
        assert_eq!(widths, vec![[0., 0.]; pts.len()], "closed={closed}");
    }
}
