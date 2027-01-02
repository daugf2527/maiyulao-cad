//! The segments without a width of a polyline that also has wide ones (#984).

use super::*;

/// Whether the segment that starts at `v` has no width, so it is drawn as a line.
pub(super) fn is_thin_segment(v: &acadrust::entities::LwVertex) -> bool {
    !(v.start_width.abs() > THIN_WIDTH || v.end_width.abs() > THIN_WIDTH)
}

/// Each run of consecutive thin segments, as the `(point, bulge)` vertices of an open path.
/// A run of a closed polyline goes on through the first vertex.
fn thin_runs(lp: &LwPolyline, vertices: &[((f64, f64), f64)]) -> Vec<Vec<((f64, f64), f64)>> {
    let n = vertices.len();
    let segments = if lp.is_closed { n } else { n.saturating_sub(1) };
    // A constant width fills every segment. A closed polyline is walked from a wide one,
    // so that no run is cut in two.
    let first = match lp.vertices.iter().position(|v| !is_thin_segment(v)) {
        _ if lp.constant_width.is_finite() && lp.constant_width.abs() > THIN_WIDTH => {
            return Vec::new();
        }
        Some(wide) if lp.is_closed => wide + 1,
        _ => 0,
    };
    let order: Vec<usize> = (0..segments).map(|k| (first + k) % n).collect();
    order
        .split(|&i| !is_thin_segment(&lp.vertices[i]))
        .filter_map(|run| {
            let mut path: Vec<_> = run.iter().map(|&i| vertices[i]).collect();
            path.push(vertices[(run.last()? + 1) % n]);
            // Repeated points between two wide segments have nothing to show.
            path.iter().any(|v| v.0 != path[0].0).then_some(path)
        })
        .collect()
}

impl RichBuildCtx<'_> {
    /// Stroke what the filled outline of a wide polyline leaves out, the way a thin
    /// polyline is stroked.
    pub(super) fn emit_thin_segments(
        &mut self,
        lp: &LwPolyline,
        spec: &crate::entity_geom::polyline::PlanarPolylineSpec,
        ctx: &EmitCtx<'_>,
    ) {
        for raw_vertices in thin_runs(lp, &spec.raw_vertices) {
            let run = crate::entity_geom::polyline::PlanarPolylineSpec {
                raw_vertices,
                closed: false,
                plane: spec.plane,
            };
            let pts = crate::entity_geom::polyline::sample_planar_bulge_world(&run, ctx.px_scale);
            self.emit_polyline_with_linetype(
                pts,
                false,
                PolylineStyle::new(ctx.style_id, &ctx.lt_name, ctx.c.linetype_scale, ctx.clip_id),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use acadrust::entities::{Insert, LwVertex, PolylineFlags, Polyline2D, Vertex2D, VertexFlags};
    use acadrust::tables::BlockRecord;
    use acadrust::types::{Vector2, Vector3};

    /// `(x, y, width of the segment that starts here, bulge)`.
    type Corner = (f64, f64, f64, f64);

    fn lwpolyline(corners: &[Corner], closed: bool) -> LwPolyline {
        let mut lp = LwPolyline::new();
        for &(x, y, width, bulge) in corners {
            let mut v = LwVertex::new(Vector2::new(x, y));
            (v.start_width, v.end_width, v.bulge) = (width, width, bulge);
            lp.vertices.push(v);
        }
        lp.is_closed = closed;
        lp
    }

    /// The stroked paths and the number of filled shapes of a drawing with one object.
    fn drawn(doc: &CadDocument) -> (Vec<Vec<[f64; 2]>>, usize) {
        let ir = crate::rich_ir::build_rich_scene_ir(doc, Path::new("thin.dxf"), "Model", false, None).unwrap();
        let (mut strokes, mut fills, mut styles) = (Vec::new(), 0, HashSet::new());
        for primitive in &ir.primitives {
            styles.insert(primitive.style_id());
            match primitive {
                RichPrimitive::StrokePolyline { pts, constant_width_world, .. } => {
                    assert_eq!(*constant_width_world, 0.0);
                    strokes.push(pts.clone());
                }
                RichPrimitive::FilledContours { .. } => fills += 1,
                _ => panic!("unexpected {primitive:?}"),
            }
        }
        assert_eq!(styles.len(), 1, "thin and wide parts share the style of the object");
        (strokes, fills)
    }

    fn drawn_one(entity: EntityType) -> (Vec<Vec<[f64; 2]>>, usize) {
        let mut doc = CadDocument::new();
        doc.add_entity(entity).unwrap();
        drawn(&doc)
    }

    fn drawn_lw(corners: &[Corner], closed: bool) -> (Vec<Vec<[f64; 2]>>, usize) {
        drawn_one(EntityType::LwPolyline(lwpolyline(corners, closed)))
    }

    #[test]
    fn the_thin_segment_of_a_partly_wide_polyline_is_stroked() {
        let (strokes, fills) = drawn_lw(&[(0., 0., 0., 0.), (100., 0., 5., 0.), (100., 100., 0., 0.)], false);
        assert_eq!((strokes, fills), (vec![vec![[0., 0.], [100., 0.]]], 1));
    }

    #[test]
    fn thin_runs_stay_together_and_pass_the_closing_vertex() {
        let square = [(0., 0., 0., 0.), (100., 0., 5., 0.), (100., 100., 0., 0.), (0., 100., 0., 0.)];
        let (strokes, fills) = drawn_lw(&square, true);
        assert_eq!(strokes, vec![vec![[100., 100.], [0., 100.], [0., 0.], [100., 0.]]]);
        assert_eq!(fills, 1);
        let (strokes, _) = drawn_lw(
            &[(0., 0., 0., 0.), (10., 0., 2., 0.), (20., 0., 0., 0.), (30., 0., 0., 0.)],
            false,
        );
        assert_eq!(strokes, vec![vec![[0., 0.], [10., 0.]], vec![[20., 0.], [30., 0.]]]);
    }

    #[test]
    fn a_thin_segment_keeps_its_bulge() {
        let (strokes, _) = drawn_lw(&[(0., 0., 0., 1.), (100., 0., 5., 0.), (100., 100., 0., 0.)], false);
        let [arc] = strokes.as_slice() else { panic!("{strokes:?}") };
        assert!(arc.len() > 8);
        assert!(arc.iter().all(|p| ((p[0] - 50.).hypot(p[1]) - 50.).abs() < 1e-9), "{arc:?}");
    }

    #[test]
    fn a_classic_2d_polyline_draws_its_thin_segment() {
        let mut p = Polyline2D::new();
        for (x, y, width) in [(0., 0., 0.), (100., 0., 5.), (100., 100., 0.)] {
            let mut v = Vertex2D::new(Vector3::new(x, y, 0.));
            (v.start_width, v.end_width) = (width, width);
            p.vertices.push(v);
        }
        let (strokes, fills) = drawn_one(EntityType::Polyline2D(Box::new(p)));
        assert_eq!((strokes, fills), (vec![vec![[0., 0.], [100., 0.]]], 1));
    }

    #[test]
    fn a_thin_segment_follows_an_unevenly_scaled_block() {
        let mut doc = CadDocument::new();
        let mut block = BlockRecord::new("B");
        block.handle = doc.allocate_handle();
        let mut lp = lwpolyline(&[(0., 0., 0., 0.), (100., 0., 5., 0.), (100., 100., 0., 0.)], false);
        lp.common.owner_handle = block.handle;
        doc.block_records.add(block).unwrap();
        doc.add_entity(EntityType::LwPolyline(lp)).unwrap();
        let mut ins = Insert::new("B", Vector3::new(5., 7., 0.));
        ins.set_x_scale(2.);
        ins.set_y_scale(3.);
        doc.add_entity(EntityType::Insert(Box::new(ins))).unwrap();
        let (strokes, fills) = drawn(&doc);
        assert_eq!((strokes, fills), (vec![vec![[5., 7.], [205., 7.]]], 1));
    }

    #[test]
    fn all_wide_and_all_thin_polylines_get_nothing_added() {
        for width in [5., 0.] {
            let (strokes, fills) =
                drawn_lw(&[(0., 0., width, 0.), (100., 0., width, 0.), (100., 100., 0., 0.)], false);
            assert_eq!((strokes.len(), fills), if width > 0. { (0, 1) } else { (1, 0) });
        }
        // A taper from nothing is wide, and so is every segment under a constant width.
        let mut taper = lwpolyline(&[(0., 0., 0., 0.), (100., 0., 0., 0.)], false);
        taper.vertices[0].end_width = 5.;
        assert_eq!(drawn_one(EntityType::LwPolyline(taper)), (vec![], 1));
        let mut constant = lwpolyline(&[(0., 0., 0., 0.), (100., 0., 0., 0.), (100., 100., 0., 0.)], false);
        constant.constant_width = 5.;
        assert_eq!(drawn_one(EntityType::LwPolyline(constant)), (vec![], 1));
        // A non-finite constant width is ignored like the sibling render guards, so thin segments stay drawn.
        let mut inf_const = lwpolyline(&[(0., 0., 5., 0.), (100., 0., 0., 0.), (100., 100., 0., 0.)], false);
        inf_const.constant_width = f64::INFINITY;
        assert_eq!(drawn_one(EntityType::LwPolyline(inf_const)).0.len(), 1);
        // A width on the last vertex of an open polyline belongs to no segment.
        let (strokes, fills) = drawn_lw(&[(0., 0., 0., 0.), (100., 0., 5., 0.)], false);
        assert_eq!((strokes.len(), fills), (1, 0));
        // A repeated point between two wide segments.
        let repeated = [(0., 0., 5., 0.), (100., 0., 0., 0.), (100., 0., 5., 0.), (100., 100., 0., 0.)];
        assert_eq!(drawn_lw(&repeated, false).0.len(), 0);
    }

    /// A fitted 2D polyline as stored: the frame the user drew (vertex flag 16, only for a
    /// spline fit), then the points of the curve with `width`.
    fn fitted(flags: u16, width: f64) -> Polyline2D {
        let mut p = Polyline2D::new();
        p.flags = PolylineFlags::from_bits(flags);
        let mut push = |(x, y): (f64, f64), width: f64, vertex_flags: VertexFlags| {
            let mut v = Vertex2D::new(Vector3::new(x, y, 0.));
            (v.start_width, v.end_width, v.flags) = (width, width, vertex_flags);
            p.vertices.push(v);
        };
        let spline = flags & 4 != 0;
        if spline {
            for corner in FRAME {
                push(corner, 0., VertexFlags::SPLINE_CONTROL);
            }
        }
        let kind = if spline { VertexFlags::SPLINE_VERTEX } else { VertexFlags::EXTRA_VERTEX };
        for point in FIT {
            push(point, width, kind);
        }
        p
    }

    const FRAME: [(f64, f64); 4] = [(0., 0.), (30., 100.), (70., 100.), (100., 0.)];
    const FIT: [(f64, f64); 5] = [(0., 0.), (25., 60.), (50., 75.), (75., 60.), (100., 0.)];

    #[test]
    fn a_wide_spline_fit_polyline_leaves_out_its_frame() {
        for flags in [4, 5] {
            let drawn = drawn_one(EntityType::Polyline2D(Box::new(fitted(flags, 5.))));
            assert_eq!(drawn, (vec![], 1), "70={flags}");
        }
    }

    /// The hidden frame is not drawn, but a corrupt one still makes the polyline invalid.
    #[test]
    fn a_spline_fit_polyline_with_a_corrupt_frame_is_not_drawn() {
        for width in [0., 5.] {
            let mut p = fitted(4, width);
            p.vertices[0].location.x = f64::NAN;
            let mut doc = CadDocument::new();
            doc.add_entity(EntityType::Polyline2D(Box::new(p))).unwrap();
            let ir = crate::rich_ir::build_rich_scene_ir(&doc, Path::new("thin.dxf"), "Model", false, None).unwrap();
            assert!(ir.primitives.is_empty(), "width {width}: {:?}", ir.primitives);
        }
    }

    #[test]
    fn a_thin_spline_fit_polyline_leaves_out_its_frame() {
        let fit: Vec<[f64; 2]> = FIT.iter().map(|&(x, y)| [x, y]).collect();
        let open = drawn_one(EntityType::Polyline2D(Box::new(fitted(4, 0.))));
        assert_eq!(open, (vec![fit.clone()], 0));
        let (closed, _) = drawn_one(EntityType::Polyline2D(Box::new(fitted(5, 0.))));
        let [path] = closed.as_slice() else { panic!("{closed:?}") };
        assert!(path.starts_with(&fit) && path[fit.len()..].iter().all(|p| *p == fit[0]), "{path:?}");
    }

    #[test]
    fn a_curve_fit_polyline_keeps_all_its_vertices() {
        let (strokes, _) = drawn_one(EntityType::Polyline2D(Box::new(fitted(2, 0.))));
        assert_eq!(strokes, vec![FIT.iter().map(|&(x, y)| [x, y]).collect::<Vec<_>>()]);
    }

    #[test]
    fn a_thin_segment_is_mirrored_with_its_object() {
        let mut lp = lwpolyline(&[(0., 0., 0., 0.), (100., 0., 5., 0.), (100., 100., 0., 0.)], false);
        lp.normal = Vector3::new(0., 0., -1.);
        let (strokes, fills) = drawn_one(EntityType::LwPolyline(lp));
        assert_eq!((strokes, fills), (vec![vec![[0., 0.], [-100., 0.]]], 1));
    }

    /// A dashed polyline has its wide segments cut into dashes; the thin ones are still drawn.
    #[test]
    fn a_thin_segment_of_a_dashed_wide_polyline_is_stroked() {
        let mut doc = CadDocument::new();
        let mut dashed = acadrust::tables::LineType::new("DASHED");
        dashed.pattern_length = 15.;
        dashed.add_element(acadrust::tables::LineTypeElement::dash(10.));
        dashed.add_element(acadrust::tables::LineTypeElement::space(5.));
        dashed.handle = doc.allocate_handle();
        doc.line_types.add(dashed).unwrap();
        // Unequal widths, so the outline is filled and cut, not stroked with a pen.
        let mut lp = lwpolyline(&[(0., 0., 0., 0.), (100., 0., 5., 0.), (100., 100., 0., 0.)], false);
        lp.vertices[1].end_width = 2.;
        lp.common.linetype = "DASHED".into();
        doc.add_entity(EntityType::LwPolyline(lp)).unwrap();
        let (strokes, fills) = drawn(&doc);
        assert_eq!(fills, 1);
        assert!(!strokes.is_empty(), "the thin segment is missing");
        assert!(strokes.iter().flatten().all(|p| p[1] == 0. && (0. ..=100.).contains(&p[0])), "{strokes:?}");
    }
}
