use super::*;

#[test]
fn test_diff_auto_align_45deg_rigid_keeps_hatch_and_dimension_boxes_tight() {
    // #1723: a 45° rigid turn plus shift must leave untouched HATCH and DIMENSION unchanged.
    // Boxing the unturned box again after the turn widened the radius-200 circle hatch from
    // 400 to 565.69, so both hatches and the dimension came back as modified.
    use acadrust::entities::hatch::{BoundaryEdge, BoundaryPath, CircularArcEdge, PolylineEdge};
    let build = |deg: f64, tx: f64, ty: f64| {
        let (s, c) = deg.to_radians().sin_cos();
        let xf = |x: f64, y: f64| (c * x - s * y + tx, s * x + c * y + ty);
        let v2 = |x: f64, y: f64| {
            let (x, y) = xf(x, y);
            Vector2::new(x, y)
        };
        let v3 = |x: f64, y: f64| {
            let (x, y) = xf(x, y);
            Vector3::new(x, y, 0.0)
        };
        let mut doc = CadDocument::new();
        doc.header.insertion_units = 4;
        for (label, x, y) in [("LM1", 0.0, 0.0), ("LM2", 2000.0, 0.0), ("LM3", 2000.0, 1500.0), ("LM4", 0.0, 1500.0)] {
            let mut t = Text::with_value(label.to_string(), v3(x, y)).with_height(20.0);
            t.rotation = deg.to_radians();
            doc.add_entity(EntityType::Text(Box::new(t))).unwrap();
        }
        let mut disc = acadrust::entities::Hatch::new();
        let mut ring = BoundaryPath::new();
        ring.edges.push(BoundaryEdge::CircularArc(CircularArcEdge {
            center: v2(500.0, 500.0),
            radius: 200.0,
            start_angle: 0.0,
            end_angle: std::f64::consts::TAU,
            counter_clockwise: true,
        }));
        disc.paths.push(ring);
        doc.add_entity(EntityType::Hatch(Box::new(disc))).unwrap();
        let mut tri = acadrust::entities::Hatch::new();
        // A polyline loop needs the POLYLINE flag, or the DXF writes it as an edge loop that
        // reads back empty and the triangle hatch drops out of both drawings.
        let mut loop3 = BoundaryPath::with_flags(acadrust::entities::BoundaryPathFlags::POLYLINE);
        loop3.edges.push(BoundaryEdge::Polyline(PolylineEdge::new(
            vec![v2(1000.0, 200.0), v2(1400.0, 200.0), v2(1000.0, 600.0)],
            true,
        )));
        tri.paths.push(loop3);
        doc.add_entity(EntityType::Hatch(Box::new(tri))).unwrap();
        let mut dim = DimensionAligned::new(v3(200.0, 900.0), v3(1200.0, 1200.0));
        dim.definition_point = v3(1171.27, 1295.79);
        dim.base.text_middle_point = v3(671.27, 1145.79);
        doc.add_entity(EntityType::Dimension(Box::new(Dimension::Aligned(dim)))).unwrap();
        doc
    };
    let base = temp_dxf_path("align45_base");
    let rot90 = temp_dxf_path("align45_rot90");
    let rot45 = temp_dxf_path("align45_rot45");
    let _guard = TempGuard(vec![base.clone(), rot90.clone(), rot45.clone()]);
    let doc_a = build(0.0, 0.0, 0.0);
    let doc_b = build(45.0, 2000.0, 1000.0);
    DxfWriter::new(&doc_a).write_to_file(&base).unwrap();
    DxfWriter::new(&build(90.0, 2000.0, 1000.0)).write_to_file(&rot90).unwrap();
    DxfWriter::new(&doc_b).write_to_file(&rot45).unwrap();
    for (deg, other) in [(90.0, &rot90), (45.0, &rot45)] {
        let out = diff_impl_with_opts(
            base.to_str().unwrap(),
            other.to_str().unwrap(),
            "Model",
            false,
            1.0,
            None,
            None,
            true,
        )
        .unwrap();
        let info = out.alignment.as_ref().expect("alignment info present");
        assert!(info.applied, "{deg}°: {info:?}");
        assert!((info.rotation_deg - deg).abs() < 1e-6, "{deg}°: rot={}", info.rotation_deg);
        assert!((info.scale - 1.0).abs() < 1e-9, "{deg}°: scale={}", info.scale);
        let changes: Vec<_> =
            out.changes.iter().map(|c| (&c.status, &c.entity_type, &c.detail)).collect();
        assert_eq!((out.total_a, out.total_b), (7, 7), "{deg}°: every fixture entity must load");
        assert_eq!((out.unchanged, out.modified, out.added, out.removed), (7, 0, 0, 0), "{deg}°: {changes:?}");
    }

    // The aligned boxes are the tight boxes of the turned drawing, not √2 wider.
    let (s, c) = 45f64.to_radians().sin_cos();
    let sim = Similarity2D::from_ab_t(c, s, 2000.0, 1000.0).unwrap();
    let (_, ents_a, _, _) =
        extract_diff_entities_aligned(&doc_a, None, "Model", false, Some(sim), 1000.0).unwrap();
    let (_, ents_b, _, _) =
        extract_diff_entities_aligned(&doc_b, None, "Model", false, None, 1000.0).unwrap();
    assert_eq!(ents_a.len(), ents_b.len());
    for (ea, eb) in ents_a.iter().zip(&ents_b) {
        let gap = [ea.bbox.0 - eb.bbox.0, ea.bbox.1 - eb.bbox.1, ea.bbox.2 - eb.bbox.2, ea.bbox.3 - eb.bbox.3]
            .into_iter()
            .fold(0.0f64, |m, d| m.max(d.abs()));
        assert!(gap < 1e-6, "{}: aligned {:?} vs {:?}", ea.etype, ea.bbox, eb.bbox);
    }
    let disc = ents_a.iter().find(|e| e.etype == "HATCH").unwrap();
    assert!((disc.bbox.2 - disc.bbox.0 - 400.0).abs() < 1e-6, "disc box {:?}", disc.bbox);
}

#[test]
fn test_diff_auto_align_scaled_30deg_boxes_follow_scale_times_turned_box() {
    // #1723 review: lock the `scale·bb + t` branch of `turned_diff_bbox` with a scaled,
    // non-right-angle similarity. A 2× turn by 30° plus shift must give each aligned box the
    // tight box of the drawing built directly under that similarity. Re-boxing the 2×-scaled
    // unturned box after the turn widened the radius-200 disc from 800 to about 1092.82.
    use acadrust::entities::hatch::{BoundaryEdge, BoundaryPath, CircularArcEdge, PolylineEdge};
    let build = |k: f64, deg: f64, tx: f64, ty: f64| {
        let (s, c) = deg.to_radians().sin_cos();
        let xf = |x: f64, y: f64| (k * (c * x - s * y) + tx, k * (s * x + c * y) + ty);
        let v2 = |x: f64, y: f64| {
            let (x, y) = xf(x, y);
            Vector2::new(x, y)
        };
        let mut doc = CadDocument::new();
        doc.header.insertion_units = 4;
        let mut disc = acadrust::entities::Hatch::new();
        let mut ring = BoundaryPath::new();
        ring.edges.push(BoundaryEdge::CircularArc(CircularArcEdge {
            center: v2(500.0, 500.0),
            radius: k * 200.0,
            start_angle: 0.0,
            end_angle: std::f64::consts::TAU,
            counter_clockwise: true,
        }));
        disc.paths.push(ring);
        doc.add_entity(EntityType::Hatch(Box::new(disc))).unwrap();
        let mut tri = acadrust::entities::Hatch::new();
        let mut loop3 = BoundaryPath::with_flags(acadrust::entities::BoundaryPathFlags::POLYLINE);
        loop3.edges.push(BoundaryEdge::Polyline(PolylineEdge::new(
            vec![v2(1000.0, 200.0), v2(1400.0, 200.0), v2(1000.0, 600.0)],
            true,
        )));
        tri.paths.push(loop3);
        doc.add_entity(EntityType::Hatch(Box::new(tri))).unwrap();
        let mut frame = LwPolyline::new();
        frame.is_closed = true;
        for (x, y) in [(0.0, 0.0), (2000.0, 0.0), (2000.0, 1500.0), (0.0, 1500.0)] {
            let p = v2(x, y);
            frame.vertices.push(LwVertex::from_coords(p.x, p.y));
        }
        doc.add_entity(EntityType::LwPolyline(Box::new(frame))).unwrap();
        doc
    };
    let (k, deg, tx, ty) = (2.0, 30.0, 3000.0, -500.0);
    let doc_a = build(1.0, 0.0, 0.0, 0.0);
    let doc_b = build(k, deg, tx, ty);
    let (s, c) = f64::to_radians(deg).sin_cos();
    let sim = Similarity2D::from_ab_t(k * c, k * s, tx, ty).unwrap();
    assert!((sim.scale - k).abs() < 1e-12 && (sim.rot_rad - f64::to_radians(deg)).abs() < 1e-12);
    let (_, ents_a, _, _) =
        extract_diff_entities_aligned(&doc_a, None, "Model", false, Some(sim), 1000.0).unwrap();
    let (_, ents_b, _, _) =
        extract_diff_entities_aligned(&doc_b, None, "Model", false, None, 1000.0).unwrap();
    assert_eq!((ents_a.len(), ents_b.len()), (3, 3), "every fixture entity must box");
    for (ea, eb) in ents_a.iter().zip(&ents_b) {
        assert_eq!(ea.etype, eb.etype);
        let gap = [ea.bbox.0 - eb.bbox.0, ea.bbox.1 - eb.bbox.1, ea.bbox.2 - eb.bbox.2, ea.bbox.3 - eb.bbox.3]
            .into_iter()
            .fold(0.0f64, |m, d| m.max(d.abs()));
        assert!(gap < 1e-6, "{}: aligned {:?} vs {:?}", ea.etype, ea.bbox, eb.bbox);
    }
    let disc = ents_a.iter().find(|e| e.etype == "HATCH").unwrap();
    let (dw, dh) = (disc.bbox.2 - disc.bbox.0, disc.bbox.3 - disc.bbox.1);
    assert!((dw - 800.0).abs() < 1e-6 && (dh - 800.0).abs() < 1e-6, "disc box {:?}", disc.bbox);
    // The disc centre lands on sim(500, 500), so the shift is applied once, after the scale.
    let (cx, cy) = sim.apply_pt(500.0, 500.0);
    assert!(((disc.bbox.0 + disc.bbox.2) / 2.0 - cx).abs() < 1e-6, "disc box {:?}", disc.bbox);
    assert!(((disc.bbox.1 + disc.bbox.3) / 2.0 - cy).abs() < 1e-6, "disc box {:?}", disc.bbox);
}
