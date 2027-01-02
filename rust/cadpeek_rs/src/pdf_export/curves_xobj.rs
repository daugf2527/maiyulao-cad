//! Analytical `kurbo` cubic Bézier curve helpers and repeated-shape Form XObject hashing
//! for vector PDF export (`pdf_export.rs`).

use std::collections::HashMap;

use krilla::geom::{Path, PathBuilder, Transform};
use krilla::graphic::Graphic;
use krilla::num::NormalizedF32;
use krilla::paint::{Fill, FillRule, LineCap, LineJoin, Stroke};
use krilla::surface::Surface;
use kurbo::{CubicBez, ParamCurve};
use xxhash_rust::xxh3::xxh3_128;

use super::page_points::{ClosedPoints, STEPS_PER_PT};
use super::{PdfGraphicKey, PdfViewport};

pub(super) const MIN_SHAPE_XOBJECT_REUSE: usize = 4;

/// Transform world-space cubic Béziers into PDF `Path` segments (`"c"` operator). Like the points
/// of a polyline, parts outside `clip_rect` are left out and the rest has `PagePoints` rounding.
/// A closed chain keeps its area (#894): draw the path inside `transform`, and report the shape
/// as lossy when `keeps_area` is false.
pub(super) fn build_cubics_path(
    vp: &PdfViewport,
    cubics: &[[[f64; 2]; 4]],
) -> Option<CubicsPath> {
    let page: Vec<[(f64, f64); 4]> = cubics
        .iter()
        .map(|c| c.map(|p| vp.world_to_pt_f64(p[0], p[1])))
        .collect();
    let closed = page.first().zip(page.last()).is_some_and(|(first, last)| {
        let gap = (first[0].0 - last[3].0).hypot(first[0].1 - last[3].1);
        gap < 1. / STEPS_PER_PT
    });
    let ClosedPoints { points, keeps_area } = if closed {
        vp.closed_cubics_points(&page)
    } else {
        ClosedPoints { points: vp.stroke_points(page.as_flattened()), keeps_area: true }
    };
    let mut pb = PathBuilder::new();
    let mut last_end: Option<(f64, f64)> = None;
    let mut any = false;
    let mut todo = Vec::new();
    for &c in &page {
        todo.push(CubicBez::new(c[0], c[1], c[2], c[3]));
        while let Some(part) = todo.pop() {
            match place(&part, vp.clip_rect()) {
                Place::Outside => last_end = None,
                Place::Halve => {
                    let (first, second) = part.subdivide();
                    todo.extend([second, first]);
                }
                Place::Draw => {
                    let [p0, p1, p2, p3] = [part.p0, part.p1, part.p2, part.p3].map(|p| (p.x, p.y));
                    if last_end.is_none_or(|prev| (prev.0 - p0.0).hypot(prev.1 - p0.1) > 1e-3) {
                        let (x, y) = points.at(p0);
                        pb.move_to(x, y);
                    }
                    let [a, b, end] = [p1, p2, p3].map(|p| points.at(p));
                    pb.cubic_to(a.0, a.1, b.0, b.1, end.0, end.1);
                    last_end = Some(p3);
                    any = true;
                }
            }
        }
    }
    let path = any.then(|| pb.finish()).flatten()?;
    Some(CubicsPath { path, transform: points.transform(), keeps_area })
}

/// A path of cubic curves with the frame its points are in.
pub(super) struct CubicsPath {
    pub path: Path,
    pub transform: Option<Transform>,
    pub keeps_area: bool,
}

enum Place {
    Outside,
    Halve,
    Draw,
}

/// One span of a spline can be much longer than the page. Halve it until a part is outside or
/// not larger than the page, so that no far point gets into the PDF.
fn place(part: &CubicBez, [x0, y0, x1, y1]: [f64; 4]) -> Place {
    let xs = [part.p0.x, part.p1.x, part.p2.x, part.p3.x];
    let ys = [part.p0.y, part.p1.y, part.p2.y, part.p3.y];
    let min = |v: [f64; 4]| v.into_iter().fold(f64::INFINITY, f64::min);
    let max = |v: [f64; 4]| v.into_iter().fold(f64::NEG_INFINITY, f64::max);
    let (left, top, right, bottom) = (min(xs), min(ys), max(xs), max(ys));
    let finite = xs.iter().chain(&ys).all(|v| v.is_finite());
    if !finite || right < x0 || left > x1 || bottom < y0 || top > y1 {
        Place::Outside
    } else if right - left > x1 - x0 || bottom - top > y1 - y0 {
        Place::Halve
    } else {
        Place::Draw
    }
}

pub(super) struct ShapeXObjSpec {
    pub is_fill: bool,
    pub fill_rule: FillRule,
    pub closed: bool,
    pub rgb_col: (u8, u8, u8),
    pub width_pt: f32,
    pub alpha_u8: u8,
}

fn collect_in_page_pts(vp: &PdfViewport, pts: &[[f64; 2]]) -> Option<Vec<(f64, f64)>> {
    if !(3..=32).contains(&pts.len()) {
        return None;
    }
    let cr = vp.clip_rect();
    let mut out = Vec::with_capacity(pts.len());
    let (mut x0, mut y0, mut x1, mut y1) =
        (f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY);
    for p in pts {
        let q = vp.world_to_pt_f64(p[0], p[1]);
        if !q.0.is_finite() || !q.1.is_finite() {
            return None;
        }
        if q.0 < cr[0] || q.0 > cr[2] || q.1 < cr[1] || q.1 > cr[3] {
            return None;
        }
        x0 = x0.min(q.0);
        y0 = y0.min(q.1);
        x1 = x1.max(q.0);
        y1 = y1.max(q.1);
        out.push(q);
    }
    let span = (x1 - x0).max(y1 - y0);
    (0.5..=180.0).contains(&span).then_some(out)
}

/// Compute a Form XObject cache key at emitted precision for a repeated small
/// stroke polyline or single-contour solid fill.
pub(super) fn shape_xobject_key(
    vp: &PdfViewport,
    pts: &[[f64; 2]],
    spec: &ShapeXObjSpec,
) -> Option<(PdfGraphicKey, (f32, f32), Vec<(f32, f32)>)> {
    let page_pts = collect_in_page_pts(vp, pts)?;
    // The cached path only translates. Let the ordinary path handle fills
    // whose narrow dimension needs a rotated local frame.
    if spec.is_fill && vp.closed_polyline_points(&page_pts).points.transform().is_some() {
        return None;
    }
    let ox = page_pts[0].0;
    let oy = page_pts[0].1;
    let mut buf = Vec::with_capacity(16 + page_pts.len() * 8);
    buf.push(u8::from(spec.is_fill));
    buf.push(match spec.fill_rule {
        FillRule::NonZero => 0,
        FillRule::EvenOdd => 1,
    });
    buf.push(u8::from(spec.closed));
    buf.extend_from_slice(&[spec.rgb_col.0, spec.rgb_col.1, spec.rgb_col.2, spec.alpha_u8]);
    buf.extend_from_slice(&spec.width_pt.to_le_bytes());
    buf.extend_from_slice(&(page_pts.len() as u32).to_le_bytes());
    let mut rel_pts = Vec::with_capacity(page_pts.len());
    for &(px, py) in &page_pts {
        let dx = px - ox;
        let dy = py - oy;
        let (qx, qy) = (dx as f32, dy as f32);
        buf.extend_from_slice(&qx.to_le_bytes());
        buf.extend_from_slice(&qy.to_le_bytes());
        rel_pts.push((dx as f32, dy as f32));
    }
    Some((PdfGraphicKey::RepeatedShape(xxh3_128(&buf)), (ox as f32, oy as f32), rel_pts))
}

/// Emit a repeated shape via a cached `krilla::graphic::Graphic` (`Form XObject`),
/// returning `true` when emitted through the cache.
pub(super) fn emit_cached_shape(
    surface: &mut Surface<'_>,
    cache: &mut HashMap<PdfGraphicKey, Graphic>,
    key_origin_pts: (PdfGraphicKey, (f32, f32), Vec<(f32, f32)>),
    spec: &ShapeXObjSpec,
    has_pen: bool,
) -> bool {
    let (key, (ox, oy), rel_pts) = key_origin_pts;
    let graphic = if let Some(g) = cache.get(&key) {
        g.clone()
    } else {
        let Some((first, rest)) = rel_pts.split_first() else {
            return false;
        };
        let mut pb = PathBuilder::new();
        pb.move_to(first.0, first.1);
        for &(x, y) in rest {
            pb.line_to(x, y);
        }
        if spec.closed || spec.is_fill {
            pb.close();
        }
        let Some(path) = pb.finish() else {
            return false;
        };
        let alpha = (spec.alpha_u8 as f32 / 255.0).clamp(0.02, 1.0);
        let paint = krilla::color::rgb::Color::new(spec.rgb_col.0, spec.rgb_col.1, spec.rgb_col.2)
            .into();
        let mut sb = surface.stream_builder();
        {
            let mut sub = sb.surface();
            if spec.is_fill {
                sub.set_stroke(None);
                sub.set_fill(Some(Fill {
                    paint,
                    opacity: NormalizedF32::new(alpha).unwrap_or(NormalizedF32::ONE),
                    rule: spec.fill_rule,
                }));
            } else {
                sub.set_fill(None);
                sub.set_stroke(Some(Stroke {
                    paint,
                    width: if has_pen {
                        spec.width_pt
                    } else {
                        spec.width_pt.max(0.15)
                    },
                    miter_limit: 4.0,
                    line_cap: LineCap::Round,
                    line_join: LineJoin::Round,
                    opacity: NormalizedF32::new(alpha).unwrap_or(NormalizedF32::ONE),
                    dash: None,
                }));
            }
            sub.draw_path(&path);
            sub.finish();
        }
        let g = Graphic::new(sb.finish(), false);
        if cache.len() < 4096 {
            cache.insert(key, g.clone());
        }
        g
    };
    surface.push_transform(&Transform::from_translate(ox, oy));
    surface.draw_graphic(graphic);
    surface.pop();
    true
}

#[cfg(test)]
mod tests {
    use super::super::{export_pdf_impl, PdfExportOutcome, PdfViewport};
    use acadrust::{
        entities::{Ellipse, Spline},
        types::Vector3,
        CadDocument, DxfWriter, EntityType,
    };
    use cad_kernel::curves::SplinePlans;
    use kurbo::{Affine, CubicBez, ParamCurveArea, ParamCurveNearest, Point};

    const VIEW: (f64, f64, f64, f64) = (0., 0., 100., 80.);

    /// The curves in the PDF of one spline, with y up.
    fn exported(spline: Spline) -> Vec<CubicBez> {
        let mut doc = CadDocument::new();
        doc.add_entity(EntityType::Spline(Box::new(spline))).unwrap();
        exported_doc(&doc, Some(VIEW)).0
    }

    /// The curves in the PDF of a drawing, with y up and every `cm` applied, and the outcome.
    fn exported_doc(doc: &CadDocument, view: Option<(f64, f64, f64, f64)>) -> (Vec<CubicBez>, PdfExportOutcome) {
        let dir = tempfile::tempdir().unwrap();
        let [dxf, pdf] = ["a.dxf", "a.pdf"].map(|name| dir.path().join(name));
        DxfWriter::new(doc).write_to_file(&dxf).unwrap();
        let outcome = export_pdf_impl(
            dxf.to_str().unwrap(), pdf.to_str().unwrap(), "Model", false, "bw", view, None, None, false,
        )
        .unwrap();
        let pdf = lopdf::Document::load(&pdf).unwrap();
        let ops = pdf.get_and_decode_page_content(pdf.get_pages()[&1]).unwrap().operations;
        let (mut at, mut saved) = (Affine::IDENTITY, Vec::new());
        let (mut curves, mut pen) = (Vec::new(), Point::ZERO);
        for op in ops {
            let v: Vec<f64> = op.operands.iter().filter_map(|o| o.as_float().ok()).map(f64::from).collect();
            let p = |i: usize| at * Point::new(v[i], v[i + 1]);
            match op.operator.as_str() {
                "q" => saved.push(at),
                "Q" => at = saved.pop().unwrap(),
                "cm" => at *= Affine::new([v[0], v[1], v[2], v[3], v[4], v[5]]),
                "m" | "l" => pen = p(0),
                "c" => {
                    curves.push(CubicBez::new(pen, p(0), p(2), p(4)));
                    pen = p(4);
                }
                _ => {}
            }
        }
        (curves, outcome)
    }

    fn on_page(p: Point) -> Point {
        let page = PdfViewport::from_bbox(VIEW, 0.);
        let (x, y) = page.world_to_pt_f64(p.x, p.y);
        Point::new(x, f64::from(page.height_pt) - y)
    }

    fn vectors(points: &[(f64, f64)]) -> Vec<Vector3> {
        points.iter().map(|&(x, y)| Vector3::new(x, y, 0.)).collect()
    }

    #[test]
    fn a_spline_has_one_curve_for_each_span() {
        let points = [(5., 5.), (15., 70.), (30., 60.), (55., 5.), (70., 75.), (85., 40.), (95., 10.)];
        let spline = Spline::from_control_points(3, vectors(&points));
        let parts = SplinePlans::new(1 << 20).display_parts(&spline, true, |p| p).unwrap();
        let exact = parts[0].cubics().unwrap();
        let curves = exported(spline);
        assert_eq!((curves.len(), exact.len()), (4, 4));
        for (c, e) in curves.iter().zip(exact) {
            for (shown, p) in [(c.p0, e.p0), (c.p1, e.p1), (c.p2, e.p2), (c.p3, e.p3)] {
                assert!(shown.distance(on_page(p)) < 0.001, "{shown:?} is not {p:?}");
            }
        }
        // At a knot between equal intervals, a cubic B-spline is at (a + 4b + c) / 6.
        let middle = Point::new((30. + 4. * 55. + 70.) / 6., (60. + 4. * 5. + 75.) / 6.);
        assert!(curves[1].p3.distance(on_page(middle)) < 0.001);
    }

    /// #894: `d.ellipse([0,0],100,m)` in millimetres, with the major axis along x or along y.
    fn ellipse(minor: f64, along_y: bool) -> CadDocument {
        let mut doc = CadDocument::new();
        doc.header.insertion_units = 4;
        let mut el = Ellipse::default();
        el.major_axis = if along_y { Vector3::new(0., 100., 0.) } else { Vector3::new(100., 0., 0.) };
        el.minor_axis_ratio = minor / 100.;
        el.start_parameter = 0.;
        el.end_parameter = std::f64::consts::TAU;
        doc.add_entity(EntityType::Ellipse(Box::new(el))).unwrap();
        doc
    }

    #[test]
    fn a_flat_ellipse_keeps_its_area_in_the_pdf() {
        for along_y in [false, true] {
            for minor in [10., 0.01, 0.001, 0.0002, 0.000_05, 0.000_01] {
                let (curves, outcome) = exported_doc(&ellipse(minor, along_y), None);
                let page = &outcome.pages[0];
                let mm_per_pt = page.model_mm_per_paper_mm.unwrap() * 25.4 / 72.;
                let area: f64 = curves.iter().map(ParamCurveArea::signed_area).sum();
                let area = area.abs() * mm_per_pt * mm_per_pt;
                let exact = std::f64::consts::PI * 100. * minor;
                assert!((area - exact).abs() <= 2e-3 * exact, "m={minor} along_y={along_y}: {area} is not {exact}");
                assert!(
                    !outcome.degraded_reasons.iter().any(|r| r.starts_with("pdf_closed_shape_area_lossy")),
                    "{:?}",
                    outcome.degraded_reasons
                );
            }
        }
    }

    #[test]
    fn a_long_span_leaves_no_far_points_in_the_pdf() {
        let curves = exported(Spline::from_fit_points(vectors(&[(10., 10.), (50., 40.), (2e7, 3e7)])));
        for p in curves.iter().flat_map(|c| [c.p0, c.p1, c.p2, c.p3]) {
            assert!(p.x.abs() < 4000. && p.y.abs() < 4000., "{p:?}");
        }
        for p in [(10., 10.), (50., 40.)].map(|p| on_page(p.into())) {
            assert!(curves.iter().any(|c| c.nearest(p, 1e-9).distance_sq.sqrt() < 0.01), "{p:?}");
        }
    }
}
