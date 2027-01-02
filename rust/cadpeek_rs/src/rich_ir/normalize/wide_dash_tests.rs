use super::*;
use acadrust::entities::{polyline::Vertex2D, Polyline2D, PolylineFlags};
use acadrust::tables::LineTypeElement;
use acadrust::Vector2;

#[cfg(test)]
fn dashed_scene(mut entity: EntityType) -> RichSceneIR {
    let mut doc = CadDocument::new();
    let mut lt = LineType::new("TEST_DASH");
    for length in [6.0, -4.0] {
        lt.elements.push(LineTypeElement {
            length,
            complex: None,
        });
    }
    doc.line_types.add(lt).unwrap();
    entity.common_mut().linetype = "TEST_DASH".into();
    entity.common_mut().linetype_scale = 2.0;
    doc.add_entity(entity).unwrap();
    build_rich_scene_ir(&doc, Path::new("wide.dxf"), "Model", false, None).unwrap()
}

#[test]
fn equal_width_encodings_keep_the_same_dashed_stroke() {
    let mut constant = LwPolyline::from_points(vec![Vector2::new(0., 0.), Vector2::new(40., 0.)]);
    let mut per_vertex = constant.clone();
    constant.constant_width = 5.;
    per_vertex.vertices[0].start_width = 5.;
    per_vertex.vertices[0].end_width = 5.;
    let mut classic = Polyline2D::new();
    for x in [0., 40.] {
        classic
            .vertices
            .push(Vertex2D::new(Vector3::new(x, 0., 0.)));
    }
    classic.vertices[0].start_width = 5.;
    classic.vertices[0].end_width = 5.;

    for entity in [
        EntityType::LwPolyline(constant),
        EntityType::LwPolyline(per_vertex),
        EntityType::Polyline2D(Box::new(classic)),
    ] {
        let ir = dashed_scene(entity);
        assert!(ir.canonical_scene().diagnostics.degraded_reasons.is_empty());
        let [RichPrimitive::StrokePolyline {
            style,
            force_solid,
            explicit_dash_px,
            constant_width_world,
            ..
        }] = ir.primitives.as_slice()
        else {
            panic!("expected a single dashed stroke, got {:?}", ir.primitives);
        };
        assert_eq!(*constant_width_world, 5.);
        let dash = crate::render::resolve_ir_dash_vec(
            &ir,
            ir.styles.get(*style).unwrap(),
            *force_solid,
            *explicit_dash_px,
            1.,
            5.,
        );
        assert_eq!(dash, Some(vec![12., 8.]));
    }
}

#[test]
fn tapered_dashes_keep_phase_across_vertices_and_interpolate_at_each_cut() {
    // The first 12-unit dash crosses a vertex. Width increases from 2 to 6 over 40 units.
    let mut lp = LwPolyline::from_points(vec![
        Vector2::new(0., 0.),
        Vector2::new(7., 0.),
        Vector2::new(40., 0.),
    ]);
    lp.vertices[0].start_width = 2.;
    lp.vertices[0].end_width = 2.7;
    lp.vertices[1].start_width = 2.7;
    lp.vertices[1].end_width = 6.;
    let ir = dashed_scene(EntityType::LwPolyline(lp));
    assert!(ir.canonical_scene().diagnostics.degraded_reasons.is_empty());
    let [RichPrimitive::FilledContours { contours, .. }] = ir.primitives.as_slice() else {
        panic!("expected dashed outlines, got {:?}", ir.primitives);
    };
    assert_eq!(contours.len(), 2, "{contours:?}");
    for start in [0., 20.] {
        let ring = contours
            .iter()
            .find(|ring| {
                ring.iter()
                    .all(|p| p[0] >= start - 1e-6 && p[0] <= start + 12. + 1e-6)
            })
            .expect("each dash must leave the next eight units unpainted");
        for x in [start, start + 12.] {
            let half_width = 1. + 0.05 * x;
            for y in [-half_width, half_width] {
                assert!(
                    ring.iter().any(|p| (p[0] - x).hypot(p[1] - y) < 1e-6),
                    "missing edge at ({x}, {y}) in {ring:?}"
                );
            }
        }
    }
}

#[test]
fn tapered_budget_fallback_reports_loss_and_keeps_the_entire_outline() {
    let mut lp = LwPolyline::from_points(vec![Vector2::new(0., 0.), Vector2::new(300_000., 0.)]);
    lp.vertices[0].start_width = 2.;
    lp.vertices[0].end_width = 6.;
    let ir = dashed_scene(EntityType::LwPolyline(lp));
    let [RichPrimitive::FilledContours { contours, .. }] = ir.primitives.as_slice() else {
        panic!("expected fallback outline");
    };
    assert_eq!(contours.len(), 1);
    assert!(contours[0].iter().any(|p| p[0] == 300_000.));
    assert_eq!(
        ir.canonical_scene().diagnostics.degraded_reasons,
        ["wide_dash_cut_budget"]
    );
}

#[test]
fn tapered_solid_definitions_are_distinct_from_an_unknown_linetype() {
    for name in [
        "CONTINUOUS",
        "SOLID",
        "XREF|CONTINUOUS",
        "EMPTY",
        "NO_GAPS",
        "MISSING_1072",
    ] {
        let mut doc = CadDocument::new();
        doc.line_types.add(LineType::new("EMPTY")).unwrap();
        let mut no_gaps = LineType::new("NO_GAPS");
        no_gaps.add_element(LineTypeElement::dash(1.));
        no_gaps.add_element(LineTypeElement::dash(2.));
        doc.line_types.add(no_gaps).unwrap();
        let mut lp = LwPolyline::from_points(vec![Vector2::new(0., 0.), Vector2::new(40., 0.)]);
        lp.vertices[0].start_width = 2.;
        lp.vertices[0].end_width = 6.;
        lp.common.linetype = name.into();
        doc.add_entity(EntityType::LwPolyline(lp)).unwrap();
        let ir = build_rich_scene_ir(&doc, Path::new("wide.dxf"), "Model", false, None).unwrap();
        let reasons = &ir.canonical_scene().diagnostics.degraded_reasons;
        if name == "MISSING_1072" {
            assert_eq!(reasons, &["wide_dash_pattern_unresolved"]);
        } else {
            assert!(reasons.is_empty(), "{name}: {reasons:?}");
        }
    }
}

#[test]
fn uniform_width_ignores_only_the_open_end_vertex() {
    let polyline = |closed: bool, plinegen: bool| {
        let mut lp = LwPolyline::from_points(vec![
            Vector2::new(0., 0.),
            Vector2::new(40., 0.),
            Vector2::new(40., 40.),
        ]);
        lp.is_closed = closed;
        lp.plinegen = plinegen;
        for v in &mut lp.vertices {
            v.start_width = 5.;
            v.end_width = 5.;
        }
        // An open polyline never draws this width; a closed one draws it on the closing edge.
        lp.vertices[2].start_width = 9.;
        lp.vertices[2].end_width = 9.;
        dashed_scene(EntityType::LwPolyline(lp))
    };
    // Open, every drawn segment is 5 wide: one stroke with PLINEGEN on, and one per
    // segment with it off, the pattern restarting at (40, 0) (#1243).
    for (plinegen, strokes) in [(true, 1), (false, 2)] {
        let open = polyline(false, plinegen);
        assert_eq!(open.primitives.len(), strokes, "{:?}", open.primitives);
        assert!(
            open.primitives.iter().all(|p| matches!(
                p,
                RichPrimitive::StrokePolyline { constant_width_world, force_solid: false, .. }
                    if *constant_width_world == 5.
            )),
            "{:?}",
            open.primitives
        );
    }
    let closed = polyline(true, false);
    let [RichPrimitive::FilledContours { contours, .. }] = closed.primitives.as_slice() else {
        panic!("a closed taper must cut its dashes, got {:?}", closed.primitives);
    };
    assert!(contours.len() > 1, "{contours:?}");
    assert!(closed.canonical_scene().diagnostics.degraded_reasons.is_empty());
}

#[test]
fn tapered_dash_phase_continues_around_a_corner() {
    // 7 units along x, then 33 along y. The first dash turns the corner and
    // ends at arc length 12; the second covers 20 to 32.
    let mut lp = LwPolyline::from_points(vec![
        Vector2::new(0., 0.),
        Vector2::new(7., 0.),
        Vector2::new(7., 33.),
    ]);
    lp.vertices[0].start_width = 2.;
    lp.vertices[0].end_width = 2.7;
    lp.vertices[1].start_width = 2.7;
    lp.vertices[1].end_width = 6.;
    let ir = dashed_scene(EntityType::LwPolyline(lp));
    assert!(ir.canonical_scene().diagnostics.degraded_reasons.is_empty());
    let [RichPrimitive::FilledContours { contours, .. }] = ir.primitives.as_slice() else {
        panic!("expected dashed outlines, got {:?}", ir.primitives);
    };
    assert_eq!(contours.len(), 2, "{contours:?}");
    let has = |x: f64, y: f64| {
        contours
            .iter()
            .flatten()
            .any(|p| (p[0] - x).hypot(p[1] - y) < 1e-6)
    };
    // Half width is 1 + s / 20 at arc length s.
    for (x, y) in [(0., -1.), (0., 1.), (5.4, 5.), (8.6, 5.), (5., 13.), (9., 13.), (4.4, 25.), (9.6, 25.)] {
        assert!(has(x, y), "missing edge at ({x}, {y}) in {contours:?}");
    }
    // Nothing is painted in the gap between arc lengths 12 and 20.
    assert!(
        !contours
            .iter()
            .flatten()
            .any(|p| p[1] > 5. + 1e-6 && p[1] < 13. - 1e-6),
        "{contours:?}"
    );
}

#[test]
fn named_solid_linetypes_keep_the_continuous_outline() {
    let kind = |name: &str, constant: bool| {
        let mut doc = CadDocument::new();
        let mut lp = LwPolyline::from_points(vec![Vector2::new(0., 0.), Vector2::new(40., 0.)]);
        if constant {
            lp.constant_width = 5.;
        } else {
            lp.vertices[0].start_width = 5.;
            lp.vertices[0].end_width = 5.;
        }
        lp.common.linetype = name.into();
        doc.add_entity(EntityType::LwPolyline(lp)).unwrap();
        let ir = build_rich_scene_ir(&doc, Path::new("wide.dxf"), "Model", false, None).unwrap();
        assert!(ir.canonical_scene().diagnostics.degraded_reasons.is_empty(), "{name}");
        match ir.primitives.as_slice() {
            [RichPrimitive::FilledContours { contours, .. }] => contours.len(),
            other => panic!("{name}: expected the continuous outline, got {other:?}"),
        }
    };
    for constant in [true, false] {
        let continuous = kind("CONTINUOUS", constant);
        for name in ["SOLID", "Continous", "XREF|CONTINUOUS", "XREF$0$CONTINUOUS", "ByBlock"] {
            assert_eq!(kind(name, constant), continuous, "{name}");
        }
    }
}

#[test]
fn classic_default_widths_follow_the_same_rules_as_vertex_widths() {
    // Groups 40/41 on the POLYLINE apply to every vertex that sets no width.
    let classic = |start: f64, end: f64, plinegen: bool| {
        let mut p = Polyline2D::new();
        for x in [0., 7., 40.] {
            p.vertices.push(Vertex2D::new(Vector3::new(x, 0., 0.)));
        }
        p.start_width = start;
        p.end_width = end;
        if plinegen {
            p.flags = PolylineFlags::LINETYPE_CONTINUOUS;
        }
        dashed_scene(EntityType::Polyline2D(Box::new(p)))
    };
    // Evenly wide: every stroke keeps the default width and the 12/8 pattern. With
    // PLINEGEN on one pattern runs along the whole polyline; off, the pattern restarts
    // at the vertex x = 7 exactly as for vertex widths (#1243).
    for (plinegen, runs) in [
        (true, vec![vec![[0., 0.], [7., 0.], [40., 0.]]]),
        (false, vec![vec![[0., 0.], [7., 0.]], vec![[7., 0.], [40., 0.]]]),
    ] {
        let uniform = classic(5., 5., plinegen);
        assert!(uniform.canonical_scene().diagnostics.degraded_reasons.is_empty());
        let mut got = Vec::new();
        for primitive in &uniform.primitives {
            let RichPrimitive::StrokePolyline {
                pts,
                closed,
                style,
                force_solid,
                explicit_dash_px,
                constant_width_world,
                ..
            } = primitive
            else {
                panic!("expected dashed strokes only, got {:?}", uniform.primitives);
            };
            assert!(!*closed, "{primitive:?}");
            assert_eq!(*constant_width_world, 5., "{primitive:?}");
            let dash = crate::render::resolve_ir_dash_vec(
                &uniform,
                uniform.styles.get(*style).unwrap(),
                *force_solid,
                *explicit_dash_px,
                1.,
                5.,
            );
            assert_eq!(dash, Some(vec![12., 8.]), "{primitive:?}");
            got.push(pts.clone());
        }
        assert_eq!(got, runs, "plinegen = {plinegen}");
    }

    // Each segment tapers from 2 to 6, so the cut dashes restart the width at x = 7.
    // PLINEGEN does not apply to tapered segments: the flag changes nothing.
    let tapered = classic(2., 6., false);
    assert_eq!(
        format!("{:?}", tapered.primitives),
        format!("{:?}", classic(2., 6., true).primitives)
    );
    assert!(tapered.canonical_scene().diagnostics.degraded_reasons.is_empty());
    let [RichPrimitive::FilledContours { contours, .. }] = tapered.primitives.as_slice() else {
        panic!("expected dashed outlines, got {:?}", tapered.primitives);
    };
    assert_eq!(contours.len(), 2, "{contours:?}");
    let has = |x: f64, y: f64| {
        contours
            .iter()
            .flatten()
            .any(|p| (p[0] - x).hypot(p[1] - y) < 1e-6)
    };
    // Half width is 1 + 2 * s / len on a segment of length len, at distance s from its start.
    let half = |x: f64| if x <= 7. { 1. + 2. * x / 7. } else { 1. + 2. * (x - 7.) / 33. };
    for x in [0., 7., 12., 20., 32.] {
        for y in [-half(x), half(x)] {
            assert!(has(x, y), "missing edge at ({x}, {y}) in {contours:?}");
        }
    }
    assert!(
        !contours.iter().flatten().any(|p| p[0] > 12. + 1e-6 && p[0] < 20. - 1e-6),
        "{contours:?}"
    );
}

/// A block's accumulated `INSERT` scale scales its linetype dashes like its geometry:
/// AutoCAD generates dashes in block coordinates and transforms the block as a whole (#1815).
#[test]
fn insert_scale_scales_the_dashes_of_block_members() {
    use acadrust::entities::{Insert, Line};
    use acadrust::tables::BlockRecord;

    let mut doc = CadDocument::new();
    let mut lt = LineType::new("TEST_DASH");
    for length in [10.0, -5.0] {
        lt.elements.push(LineTypeElement {
            length,
            complex: None,
        });
    }
    doc.line_types.add(lt).unwrap();
    let dashed_line = |x1: f64, y: f64, owner: Option<Handle>| {
        let mut line = EntityType::Line(Line::from_coords(0., y, 0., x1, y, 0.));
        line.common_mut().linetype = "TEST_DASH".into();
        if let Some(owner) = owner {
            line.common_mut().owner_handle = owner;
        }
        line
    };
    let insert = |name: &str, y: f64, (sx, sy): (f64, f64), owner: Option<Handle>| {
        let mut ins = Insert::new(name, Vector3::new(0., y, 0.));
        ins.set_x_scale(sx);
        ins.set_y_scale(sy);
        if let Some(owner) = owner {
            ins.common.owner_handle = owner;
        }
        EntityType::Insert(Box::new(ins))
    };
    let mut block = BlockRecord::new("DASHBLK");
    block.handle = doc.allocate_handle();
    let dash_block = block.handle;
    doc.block_records.add(block).unwrap();
    doc.add_entity(dashed_line(30., 0., Some(dash_block))).unwrap();
    let mut outer = BlockRecord::new("OUTER");
    outer.handle = doc.allocate_handle();
    let outer_block = outer.handle;
    doc.block_records.add(outer).unwrap();
    doc.add_entity(insert("DASHBLK", 0., (2., 2.), Some(outer_block))).unwrap();

    // Model-space reference, 10x, unevenly scaled and nested 2x inside 5x.
    doc.add_entity(dashed_line(300., 0., None)).unwrap();
    doc.add_entity(insert("DASHBLK", 50., (10., 10.), None)).unwrap();
    doc.add_entity(insert("DASHBLK", 100., (2., 3.), None)).unwrap();
    doc.add_entity(insert("OUTER", 150., (5., 5.), None)).unwrap();

    let ir = build_rich_scene_ir(&doc, Path::new("scaled_dash.dxf"), "Model", false, None).unwrap();
    let mut got = Vec::new();
    for primitive in &ir.primitives {
        if let RichPrimitive::StrokePolyline {
            pts,
            style,
            force_solid,
            explicit_dash_px,
            ..
        } = primitive
        {
            let entry = ir.styles.get(*style).unwrap();
            let dash = crate::render::resolve_ir_dash_vec(
                &ir,
                entry,
                *force_solid,
                *explicit_dash_px,
                1.,
                5.,
            );
            got.push((pts[0][1].round(), entry.world_lt_scale(), dash));
        }
    }
    got.sort_by(|a, b| a.0.total_cmp(&b.0));
    // A non-uniform INSERT is a known approximation, not AutoCAD's semantics: AutoCAD stretches
    // the dashes along each member's own direction (this horizontal line would dash at 2x), while
    // one style scale can only carry a single factor (the mean of the axes today). Pin only what
    // any faithful model keeps: the factor lies between the smallest and the largest axis scale.
    let uneven = got.iter().position(|g| g.0 == 100.).expect("the unevenly scaled block");
    let (_, uneven_scale, uneven_dash) = got.remove(uneven);
    assert!((2.0..=3.0).contains(&uneven_scale), "{uneven_scale}");
    let uneven_dash = uneven_dash.expect("still dashed");
    assert!((20.0..=30.0).contains(&uneven_dash[0]), "{uneven_dash:?}");
    assert_eq!(
        got,
        vec![
            (0., 1., Some(vec![10., 5.])),
            (50., 10., Some(vec![100., 50.])),
            (150., 10., Some(vec![100., 50.])),
        ],
        "{:?}",
        ir.primitives
    );
}
/// #1815 review: the `INSERT` scale only reaches linetypes that can draw a gap. Solid members
/// (`CONTINUOUS`, or an `LTYPE` pattern with no gap) of blocks inserted at different scales keep
/// sharing the one style of an unscaled solid line instead of splitting it per block scale,
/// while a dashed member still takes one style per scale.
#[test]
fn insert_scale_leaves_solid_block_members_on_one_style() {
    use acadrust::entities::{Insert, Line};
    use acadrust::tables::BlockRecord;
    use std::collections::{BTreeMap, BTreeSet};

    let mut doc = CadDocument::new();
    for (name, lengths) in [("TEST_DASH", &[10.0, -5.0][..]), ("TEST_NOGAP", &[10.0][..])] {
        let mut lt = LineType::new(name);
        for &length in lengths {
            lt.elements.push(LineTypeElement {
                length,
                complex: None,
            });
        }
        doc.line_types.add(lt).unwrap();
    }
    let line = |y: f64, linetype: &str, owner: Option<Handle>| {
        let mut line = EntityType::Line(Line::from_coords(0., y, 0., 30., y, 0.));
        line.common_mut().linetype = linetype.into();
        if let Some(owner) = owner {
            line.common_mut().owner_handle = owner;
        }
        line
    };
    let insert = |name: &str, y: f64, s: f64, owner: Option<Handle>| {
        let mut ins = Insert::new(name, Vector3::new(0., y, 0.));
        ins.set_x_scale(s);
        ins.set_y_scale(s);
        if let Some(owner) = owner {
            ins.common.owner_handle = owner;
        }
        EntityType::Insert(Box::new(ins))
    };
    let mut block = BlockRecord::new("MIXBLK");
    block.handle = doc.allocate_handle();
    let mix_block = block.handle;
    doc.block_records.add(block).unwrap();
    for (y, lt) in [(0., "CONTINUOUS"), (1., "TEST_NOGAP"), (2., "TEST_DASH")] {
        doc.add_entity(line(y, lt, Some(mix_block))).unwrap();
    }
    let mut outer = BlockRecord::new("OUTER");
    outer.handle = doc.allocate_handle();
    let outer_block = outer.handle;
    doc.block_records.add(outer).unwrap();
    doc.add_entity(insert("MIXBLK", 0., 2., Some(outer_block))).unwrap();

    // Unscaled model-space solid lines, then the block at 2x, 10x and nested 2x inside 5x.
    doc.add_entity(line(-50., "CONTINUOUS", None)).unwrap();
    doc.add_entity(line(-60., "TEST_NOGAP", None)).unwrap();
    doc.add_entity(insert("MIXBLK", 50., 2., None)).unwrap();
    doc.add_entity(insert("MIXBLK", 100., 10., None)).unwrap();
    doc.add_entity(insert("OUTER", 200., 5., None)).unwrap();

    let ir = build_rich_scene_ir(&doc, Path::new("solid_members.dxf"), "Model", false, None).unwrap();
    let mut styles: BTreeMap<String, BTreeSet<u32>> = BTreeMap::new();
    let mut scales: BTreeMap<String, BTreeSet<u64>> = BTreeMap::new();
    let mut strokes = 0;
    for primitive in &ir.primitives {
        if let RichPrimitive::StrokePolyline { style, .. } = primitive {
            let entry = ir.styles.get(*style).unwrap();
            styles.entry(entry.linetype_name.clone()).or_default().insert(style.0);
            scales
                .entry(entry.linetype_name.clone())
                .or_default()
                .insert(entry.world_lt_scale().to_bits());
            strokes += 1;
        }
    }
    assert_eq!(strokes, 2 + 3 * 3, "{:?}", ir.primitives);
    for solid in ["continuous", "test_nogap"] {
        assert_eq!(styles[solid].len(), 1, "{solid}: {styles:?}");
        assert_eq!(scales[solid], BTreeSet::from([1.0f64.to_bits()]), "{solid}");
    }
    // 2x and the nested 5 * 2 = 10x share a scale with the 10x block: two styles.
    let dash: BTreeSet<u64> = [2.0f64, 10.0].iter().map(|s| s.to_bits()).collect();
    assert_eq!(scales["test_dash"], dash, "{scales:?}");
    assert_eq!(styles["test_dash"].len(), 2, "{styles:?}");
}
