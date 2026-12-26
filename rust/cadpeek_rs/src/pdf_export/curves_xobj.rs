//! Analytical `kurbo` cubic Bézier curve helpers and repeated-shape Form XObject hashing
//! for vector PDF export (`pdf_export.rs`).

use std::collections::HashMap;

use krilla::geom::{Path, PathBuilder, Transform};
use krilla::graphic::Graphic;
use krilla::num::NormalizedF32;
use krilla::paint::{Fill, FillRule, LineCap, LineJoin, Stroke};
use krilla::surface::Surface;
use xxhash_rust::xxh3::xxh3_128;

use super::page_points::PagePoints;
use super::{PdfGraphicKey, PdfViewport};

pub(super) const MIN_SHAPE_XOBJECT_REUSE: usize = 4;

/// Transform world-space cubic Béziers into PDF `Path` segments (`"c"` operator),
/// culling sub-cubics completely outside `clip_rect` and applying `PagePoints` rounding.
pub(super) fn build_cubics_path(
    vp: &PdfViewport,
    cubics: &[[[f64; 2]; 4]],
) -> Option<Path> {
    let cr = vp.clip_rect();
    let mut pb = PathBuilder::new();
    let mut last_end: Option<(f64, f64)> = None;
    let mut any = false;
    for c in cubics {
        let p0 = vp.world_to_pt_f64(c[0][0], c[0][1]);
        let p1 = vp.world_to_pt_f64(c[1][0], c[1][1]);
        let p2 = vp.world_to_pt_f64(c[2][0], c[2][1]);
        let p3 = vp.world_to_pt_f64(c[3][0], c[3][1]);
        if !p0.0.is_finite()
            || !p0.1.is_finite()
            || !p1.0.is_finite()
            || !p1.1.is_finite()
            || !p2.0.is_finite()
            || !p2.1.is_finite()
            || !p3.0.is_finite()
            || !p3.1.is_finite()
        {
            last_end = None;
            continue;
        }
        let bx0 = p0.0.min(p1.0).min(p2.0).min(p3.0);
        let by0 = p0.1.min(p1.1).min(p2.1).min(p3.1);
        let bx1 = p0.0.max(p1.0).max(p2.0).max(p3.0);
        let by1 = p0.1.max(p1.1).max(p2.1).max(p3.1);
        if bx1 < cr[0] || bx0 > cr[2] || by1 < cr[1] || by0 > cr[3] {
            last_end = None;
            continue;
        }
        let pts_arr = [p0, p1, p2, p3];
        let mode = vp.stroke_points(&pts_arr);
        let q = |pt: (f64, f64)| -> (f32, f32) {
            match mode {
                PagePoints::Rounded => (
                    ((pt.0 * 1000.0).round() / 1000.0) as f32,
                    ((pt.1 * 1000.0).round() / 1000.0) as f32,
                ),
                PagePoints::Exact => (pt.0 as f32, pt.1 as f32),
            }
        };
        let qp0 = q(p0);
        let qp1 = q(p1);
        let qp2 = q(p2);
        let qp3 = q(p3);
        let need_move = last_end.is_none_or(|prev| (prev.0 - p0.0).hypot(prev.1 - p0.1) > 1e-3);
        if need_move {
            pb.move_to(qp0.0, qp0.1);
        }
        pb.cubic_to(qp1.0, qp1.1, qp2.0, qp2.1, qp3.0, qp3.1);
        last_end = Some(p3);
        any = true;
    }
    any.then(|| pb.finish()).flatten()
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

/// Compute a quantized (`0.01 pt` = `3.5 µm`) Form XObject cache key for a repeated small
/// stroke polyline or single-contour solid fill.
pub(super) fn shape_xobject_key(
    vp: &PdfViewport,
    pts: &[[f64; 2]],
    spec: &ShapeXObjSpec,
) -> Option<(PdfGraphicKey, (f32, f32), Vec<(f32, f32)>)> {
    let page_pts = collect_in_page_pts(vp, pts)?;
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
    let w_q = (spec.width_pt * 100.0).round().clamp(0.0, u16::MAX as f32) as u16;
    buf.extend_from_slice(&w_q.to_le_bytes());
    buf.extend_from_slice(&(page_pts.len() as u32).to_le_bytes());
    let mut rel_pts = Vec::with_capacity(page_pts.len());
    for &(px, py) in &page_pts {
        let dx = px - ox;
        let dy = py - oy;
        let qx = (dx * 100.0).round().clamp(i32::MIN as f64, i32::MAX as f64) as i32;
        let qy = (dy * 100.0).round().clamp(i32::MIN as f64, i32::MAX as f64) as i32;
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
