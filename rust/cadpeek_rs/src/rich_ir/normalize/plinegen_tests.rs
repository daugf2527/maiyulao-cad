//! Issue #1243: linetype generation (PLINEGEN, group 70 bit 128) of `LWPOLYLINE`
//! and 2D `POLYLINE`. Off, each segment starts its own pattern at its vertex;
//! on, one pattern runs along the whole polyline.
use super::*;
use acadrust::entities::{polyline::Vertex2D, Line, Polyline2D, PolylineFlags};
use acadrust::tables::LineTypeElement;
use acadrust::Vector2;

const L_SHAPE: [[f64; 2]; 4] = [[0., 0.], [8., 0.], [8., 8.], [16., 8.]];

#[cfg(test)]
fn scene(entities: Vec<EntityType>, linetype: &str) -> RichSceneIR {
    let mut doc = CadDocument::new();
    let mut lt = LineType::new("DASH64");
    for length in [6.0, -4.0] {
        lt.elements.push(LineTypeElement { length, complex: None });
    }
    doc.line_types.add(lt).unwrap();
    for mut entity in entities {
        entity.common_mut().linetype = linetype.into();
        doc.add_entity(entity).unwrap();
    }
    build_rich_scene_ir(&doc, Path::new("plinegen.dxf"), "Model", false, None).unwrap()
}

fn lw(points: &[[f64; 2]], plinegen: bool) -> LwPolyline {
    let mut lp = LwPolyline::from_points(points.iter().map(|&[x, y]| Vector2::new(x, y)).collect());
    lp.plinegen = plinegen;
    lp
}

fn classic(points: &[[f64; 2]], flags: Option<PolylineFlags>) -> Polyline2D {
    let mut p = Polyline2D::new();
    for &[x, y] in points {
        p.vertices.push(Vertex2D::new(Vector3::new(x, y, 0.)));
    }
    if let Some(flags) = flags {
        p.flags = flags;
    }
    p
}

/// `(points, closed, constant width)` of each stroke, failing on any other primitive.
fn strokes(ir: &RichSceneIR) -> Vec<(Vec<[f64; 2]>, bool, f64)> {
    ir.primitives
        .iter()
        .map(|p| match p {
            RichPrimitive::StrokePolyline { pts, closed, constant_width_world, force_solid, .. } => {
                assert!(!force_solid, "the linetype must stay on the stroke: {p:?}");
                (pts.clone(), *closed, *constant_width_world)
            }
            other => panic!("expected strokes only, got {other:?}"),
        })
        .collect()
}

fn open_runs(points: &[[f64; 2]]) -> Vec<(Vec<[f64; 2]>, bool, f64)> {
    points.windows(2).map(|w| (w.to_vec(), false, 0.)).collect()
}

#[test]
fn plinegen_off_restarts_the_pattern_at_every_vertex_like_separate_lines() {
    let polyline = strokes(&scene(vec![EntityType::LwPolyline(lw(&L_SHAPE, false))], "DASH64"));
    assert_eq!(polyline, open_runs(&L_SHAPE));
    let lines = L_SHAPE
        .windows(2)
        .map(|w| {
            let [a, b] = [w[0], w[1]].map(|[x, y]| Vector3::new(x, y, 0.));
            EntityType::Line(Line::from_points(a, b))
        })
        .collect();
    assert_eq!(polyline, strokes(&scene(lines, "DASH64")));
}

#[test]
fn plinegen_on_keeps_one_pattern_along_the_whole_polyline() {
    let ir = scene(vec![EntityType::LwPolyline(lw(&L_SHAPE, true))], "DASH64");
    assert_eq!(strokes(&ir), vec![(L_SHAPE.to_vec(), false, 0.)]);
}

#[test]
fn continuous_linetype_keeps_one_path_and_its_joins_either_way() {
    for plinegen in [false, true] {
        let ir = scene(vec![EntityType::LwPolyline(lw(&L_SHAPE, plinegen))], "CONTINUOUS");
        assert_eq!(strokes(&ir), vec![(L_SHAPE.to_vec(), false, 0.)]);
    }
}

#[test]
fn a_single_segment_is_one_stroke_whatever_the_flag() {
    for plinegen in [false, true] {
        let ir = scene(vec![EntityType::LwPolyline(lw(&L_SHAPE[..2], plinegen))], "DASH64");
        assert_eq!(strokes(&ir), open_runs(&L_SHAPE[..2]));
    }
}

#[test]
fn closed_polyline_restarts_on_the_closing_edge_too() {
    let square = [[0., 0.], [8., 0.], [8., 8.], [0., 8.]];
    let mut lp = lw(&square, false);
    lp.is_closed = true;
    let ring: Vec<_> = square.iter().chain(&square[..1]).copied().collect();
    let split = strokes(&scene(vec![EntityType::LwPolyline(lp.clone())], "DASH64"));
    assert_eq!(split, open_runs(&ring));
    lp.plinegen = true;
    let whole = strokes(&scene(vec![EntityType::LwPolyline(lp)], "DASH64"));
    assert_eq!(whole, vec![(ring, true, 0.)]);
}

#[test]
fn a_bulge_arc_is_one_segment_and_zero_length_segments_draw_nothing() {
    let mut lp = lw(&[[0., 0.], [8., 0.], [8., 0.], [8., 8.]], false);
    lp.vertices[0].bulge = 1.0;
    let runs = strokes(&scene(vec![EntityType::LwPolyline(lp)], "DASH64"));
    assert_eq!(runs.len(), 2, "{runs:?}");
    let (arc, _, _) = &runs[0];
    assert!(arc.len() > 2, "the arc keeps its samples in one run: {arc:?}");
    assert_eq!((arc[0], arc[arc.len() - 1]), ([0., 0.], [8., 0.]));
    assert!(arc.iter().all(|p| p[1] <= 0.), "bulge 1 bends below the chord: {arc:?}");
    assert_eq!(runs[1], (vec![[8., 0.], [8., 8.]], false, 0.));
}

#[test]
fn evenly_wide_polylines_restart_per_vertex_and_keep_their_width() {
    let mut lp = lw(&L_SHAPE, false);
    lp.constant_width = 0.5;
    let width = |runs: Vec<(Vec<[f64; 2]>, bool, f64)>| {
        runs.into_iter().map(|(p, c, _)| (p, c, 0.5)).collect::<Vec<_>>()
    };
    let ir = scene(vec![EntityType::LwPolyline(lp.clone())], "DASH64");
    assert_eq!(strokes(&ir), width(open_runs(&L_SHAPE)));
    lp.plinegen = true;
    let ir = scene(vec![EntityType::LwPolyline(lp)], "DASH64");
    assert_eq!(strokes(&ir), width(vec![(L_SHAPE.to_vec(), false, 0.)]));
}

/// A scene whose entities all carry the linetype `name`, defined in the `LTYPE` table as `pattern`.
#[cfg(test)]
fn scene_with_pattern(entities: Vec<EntityType>, name: &str, pattern: &[f64]) -> RichSceneIR {
    let mut doc = CadDocument::new();
    let mut lt = LineType::new(name);
    for &length in pattern {
        lt.elements.push(LineTypeElement { length, complex: None });
    }
    doc.line_types.add(lt).unwrap();
    for mut entity in entities {
        entity.common_mut().linetype = name.into();
        doc.add_entity(entity).unwrap();
    }
    build_rich_scene_ir(&doc, Path::new("plinegen.dxf"), "Model", false, None).unwrap()
}

#[test]
fn a_pattern_that_never_lifts_the_pen_keeps_one_path_and_its_joins() {
    // Every backend strokes these solid at every scale, exactly like CONTINUOUS: only dots or
    // only dashes, only gaps, or lengths too small to tell apart (#1243).
    let never_dash: [(&str, &[f64]); 5] = [
        ("LT_ZEROS", &[0.0, 0.0]),
        ("LT_NEGZERO", &[0.0, -0.0]),
        ("LT_NEGONLY", &[-5.0, -2.0]),
        ("LT_TINY", &[1e-12, -1e-12]),
        ("LT_DASHONLY", &[6.0]),
    ];
    for (name, pattern) in never_dash {
        for plinegen in [false, true] {
            let ir = scene_with_pattern(vec![EntityType::LwPolyline(lw(&L_SHAPE, plinegen))], name, pattern);
            assert_eq!(strokes(&ir), vec![(L_SHAPE.to_vec(), false, 0.)], "{name}, plinegen {plinegen}");
        }
    }
}

#[test]
fn a_dotted_pattern_still_restarts_at_every_vertex() {
    // A dot followed by a real gap lifts the pen at some scale, even when the gap is too small to
    // show at this one, so PLINEGEN off still restarts it at each vertex.
    let dotted: [(&str, &[f64]); 3] = [
        ("LT_PENUP", &[0.0, -1.0, 0.0, -1.0]),
        ("LT_NEGLEAD", &[-0.0, 0.0, -3.0]),
        ("LT_ZERONEG", &[0.0, -0.0001]),
    ];
    for (name, pattern) in dotted {
        let off = scene_with_pattern(vec![EntityType::LwPolyline(lw(&L_SHAPE, false))], name, pattern);
        assert_eq!(strokes(&off), open_runs(&L_SHAPE), "{name}");
        let on = scene_with_pattern(vec![EntityType::LwPolyline(lw(&L_SHAPE, true))], name, pattern);
        assert_eq!(strokes(&on), vec![(L_SHAPE.to_vec(), false, 0.)], "{name}");
    }
}

#[test]
fn classic_polyline_reads_plinegen_from_flag_bit_128() {
    let off = classic(&L_SHAPE, None);
    assert_eq!(off.flags.bits() & 128, 0);
    let off = scene(vec![EntityType::Polyline2D(Box::new(off))], "DASH64");
    assert_eq!(strokes(&off), open_runs(&L_SHAPE));
    let on = classic(&L_SHAPE, Some(PolylineFlags::LINETYPE_CONTINUOUS));
    assert_eq!(on.flags.bits() & 128, 128);
    let on = scene(vec![EntityType::Polyline2D(Box::new(on))], "DASH64");
    assert_eq!(strokes(&on), vec![(L_SHAPE.to_vec(), false, 0.)]);
}

// #1805. One cached definition can have different effective linetypes per INSERT.
#[cfg(test)]
fn block_scene(
    points: &[[f64; 2]],
    closed: bool,
    plinegen: bool,
    lt: &str,
    inserts: &[(&str, &str)],
) -> RichSceneIR {
    use acadrust::entities::Insert;
    use acadrust::tables::BlockRecord;
    let mut doc = CadDocument::new();
    let mut dash = LineType::new("DASH64");
    for length in [6.0, -4.0] {
        dash.elements.push(LineTypeElement {
            length,
            complex: None,
        });
    }
    doc.line_types.add(dash).unwrap();
    let mut layer = acadrust::tables::Layer::new("PATH");
    layer.line_type = "DASH64".into();
    doc.layers.add(layer).unwrap();
    let mut block = BlockRecord::new("MARK");
    block.handle = doc.allocate_handle();
    let mut lp = lw(points, plinegen);
    lp.is_closed = closed;
    lp.common.owner_handle = block.handle;
    lp.common.linetype = lt.into();
    doc.block_records.add(block).unwrap();
    doc.add_entity(EntityType::LwPolyline(lp)).unwrap();
    for (i, &(name, layer)) in inserts.iter().enumerate() {
        let mut ins = Insert::new("MARK", Vector3::new(i as f64 * 32., 0., 0.));
        ins.common.linetype = name.into();
        ins.common.layer = layer.into();
        doc.add_entity(EntityType::Insert(Box::new(ins))).unwrap();
    }
    // Indexed output tracks origins and bypasses block prototypes. Exercise
    // the paint path used by raster export, with the indexed walk as control.
    let path = Path::new("block.dxf");
    let prepared = PreparedLayout::prepare(&doc, path, "Model", false, false).unwrap();
    let opts = RichBuildOptions::default();
    let painted = build_rich_scene_ir_prepared_with_font(&doc, path, &prepared, &opts, None);
    let indexed = build_rich_scene_ir_prepared(&doc, path, &prepared, &opts);
    assert_eq!(strokes(&painted), strokes(&indexed));
    painted
}

#[test]
fn block_uses_the_insert_linetype_before_deciding_to_restart() {
    let shifted = L_SHAPE.map(|[x, y]| [x + 32., y]);
    for (first, second) in [("DASH64", "CONTINUOUS"), ("CONTINUOUS", "DASH64")] {
        for flag in [false, true] {
            let scene = block_scene(
                &L_SHAPE,
                false,
                flag,
                "BYBLOCK",
                &[(first, "0"), (second, "0")],
            );
            let mut expected = vec![];
            for (lt, pts) in [(first, L_SHAPE), (second, shifted)] {
                if !flag && lt == "DASH64" {
                    expected.extend(open_runs(&pts));
                } else {
                    expected.push((pts.to_vec(), false, 0.0));
                }
            }
            assert_eq!(strokes(&scene), expected);
        }
    }
}

#[test]
fn block_restarts_the_closing_edge_and_skips_empty_segments() {
    let pts = [[0., 0.], [8., 0.], [8., 0.], [8., 8.], [0., 8.]];
    let ir = block_scene(&pts, true, false, "DASH64", &[("CONTINUOUS", "0")]);
    assert_eq!(
        strokes(&ir),
        open_runs(&[[0., 0.], [8., 0.], [8., 8.], [0., 8.], [0., 0.]])
    );
}

#[test]
fn block_layer_zero_inherits_the_insert_layer_pattern() {
    let ir = block_scene(&L_SHAPE, false, false, "BYLAYER", &[("CONTINUOUS", "PATH")]);
    assert_eq!(strokes(&ir), open_runs(&L_SHAPE));
}
