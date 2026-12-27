//! Offsets keep circular spans native, including major-arc polyline segments.
use super::{Span, EPS};
use cad_kernel::curves::biarc::arc_sweep_to_bulge;
use crate::CadError;
use cavalier_contours::polyline::{
    PlineOffsetOptions, PlineSelfIntersectOptions, PlineSource, PlineSourceMut, Polyline,
};
use kurbo::{Line, Point as P, Vec2};
use std::f64::consts::{PI, TAU};

pub(in crate::drawing) fn translated(l: Line, v: Vec2) -> Line {
    Line::new(l.p0 + v, l.p1 + v)
}

impl Span {
    // CavalierContours accepts at most a semicircle per segment. Share this
    // exact subdivision between offsets and mixed HATCH topology checks.
    pub(in crate::drawing) fn bulge_vertices(self) -> impl Iterator<Item = (kurbo::Point, f64)> {
        let parts = if self.arc.is_some_and(|a| a.sweep_angle.abs() > PI) {
            2
        } else {
            1
        };
        let bulge = self
            .arc
            .map_or(0., |a| arc_sweep_to_bulge(a.sweep_angle / parts as f64));
        (0..parts).map(move |i| (self.at(i as f64 / parts as f64), bulge))
    }
}

pub(crate) fn sanitize_bulge_polyline(
    pline: &Polyline<f64>,
    eps: f64,
) -> Polyline<f64> {
    let closed = pline.is_closed();
    let n = pline.vertex_count();
    if n == 0 {
        return pline.clone();
    }
    let mut verts: Vec<(f64, f64, f64)> = Vec::with_capacity(n);
    for i in 0..n {
        let v = pline.at(i);
        let b = if v.bulge.is_finite() && v.bulge.abs() > 1e-12 {
            v.bulge
        } else {
            0.0
        };
        if let Some(prev) = verts.last_mut() {
            if (v.x - prev.0).hypot(v.y - prev.1) <= eps {
                prev.2 = b;
                continue;
            }
        }
        verts.push((v.x, v.y, b));
    }
    if closed {
        while verts.len() > 2 {
            let first = verts[0];
            let last = verts[verts.len() - 1];
            if (first.0 - last.0).hypot(first.1 - last.1) <= eps {
                verts.pop();
            } else {
                break;
            }
        }
    }
    // Collapse zero-bulge 180-degree foldback hairpins (A -> B -> C with backtrack <= eps).
    let mut changed = true;
    while changed && verts.len() >= 3 {
        changed = false;
        let mut i = 0usize;
        while verts.len() >= 3 && i < if closed { verts.len() } else { verts.len() - 2 } {
            let ia = i % verts.len();
            let ib = (i + 1) % verts.len();
            let ic = (i + 2) % verts.len();
            let (a, b, c) = (verts[ia], verts[ib], verts[ic]);
            if a.2 == 0.0 && b.2 == 0.0 {
                let ux = b.0 - a.0;
                let uy = b.1 - a.1;
                let vx = c.0 - b.0;
                let vy = c.1 - b.1;
                let lu = ux.hypot(uy);
                let lv = vx.hypot(vy);
                if lu > eps && lv > eps {
                    let dot = (ux * vx + uy * vy) / (lu * lv);
                    let cross = (ux * vy - uy * vx).abs() / (lu * lv);
                    if dot < -1.0 + 1e-9 && cross <= 1e-6 {
                        let c_on_ab = ((c.0 - a.0) * uy - (c.1 - a.1) * ux).abs() / lu <= eps;
                        let a_on_bc = ((a.0 - b.0) * vy - (a.1 - b.1) * vx).abs() / lv <= eps;
                        if c_on_ab || a_on_bc {
                            verts.remove(ib);
                            changed = true;
                            continue;
                        }
                    }
                }
            }
            i += 1;
        }
    }
    let mut out = Polyline::new();
    out.set_is_closed(closed);
    for (x, y, b) in verts {
        out.add(x, y, b);
    }
    out
}

pub(in crate::drawing) fn offset_polyline(
    spans: &[Span],
    closed: bool,
    delta: f64,
) -> Result<Polyline, String> {
    let d = delta.abs();
    let mut input = Polyline::new();
    input.set_is_closed(closed);
    let mut scale = d;
    for s in spans {
        scale = scale.max(s.length());
        for (q, bulge) in s.bulge_vertices() {
            input.add(q.x, q.y, bulge)
        }
    }
    if !closed {
        let q = spans.last().ok_or("empty polyline path")?.chord.p1;
        input.add(q.x, q.y, 0.)
    }
    let eps = EPS * scale;
    if d <= eps * 16. {
        return Err("offset below coordinate resolution".into());
    }
    let input = sanitize_bulge_polyline(&input, eps);
    if input.vertex_count() < if closed { 3 } else { 2 } {
        return Err("offset input collapsed after sanitization".into());
    }
    // A single circular span has no joins or crossings to trim. Keep
    // Cavalier’s native bulges and scale about the original arc centre.
    // Running the open-path end cap intersection on the two halves of a
    // major arc can otherwise introduce a spurious third arc at tangency.
    if let [Span { arc: Some(arc), .. }] = spans {
        let r = arc.radii.x;
        let next = r - delta * arc.sweep_angle.signum();
        if !next.is_finite() || next <= 0. || next == r {
            return Err("offset collapsed or below coordinate resolution".into());
        }
        let mut scaled = input;
        scaled.translate_mut(-arc.center.x, -arc.center.y);
        scaled.scale_mut(next / r);
        scaled.translate_mut(arc.center.x, arc.center.y);
        return Ok(scaled);
    }
    let input_area = if closed { input.area() } else { 0.0 };
    let result = input.parallel_offset_opt(
        delta,
        &PlineOffsetOptions {
            handle_self_intersects: true,
            pos_equal_eps: eps,
            offset_dist_eps: eps * 16.,
            ..Default::default()
        },
    );
    let mut parts = result.into_iter();
    let (Some(out), None) = (parts.next(), parts.next()) else {
        return Err("offset collapsed or produced multiple paths".into());
    };
    let out = sanitize_bulge_polyline(&out, eps);
    if out.is_closed() != closed {
        return Err("offset changed closure".into());
    }
    if closed && input_area.abs() > eps * eps {
        let out_area = out.area();
        if !out_area.is_finite()
            || out_area.abs() <= eps * eps
            || out_area.signum() != input_area.signum()
        {
            return Err("offset collapsed or inverted loop orientation".into());
        }
    }

    Ok(out)
}

fn shift_span(span: Span, delta: f64, eps: f64) -> Result<Span, CadError> {
    let Some(arc) = span.arc else {
        let dir = span.chord.p1 - span.chord.p0;
        let len = dir.hypot();
        if !len.is_finite() || len <= eps {
            return Err(CadError::invalid_args("degenerate polyline segment"));
        }
        let v = (dir / len).turn_90() * delta;
        let chord = translated(span.chord, v);
        return Ok(Span { chord, arc: None });
    };
    let next_r = arc.radii.x - delta * arc.sweep_angle.signum();
    if !next_r.is_finite() || next_r <= eps * 16.0 {
        return Err(CadError::invalid_args("offset collapsed an arc segment"));
    }
    let shifted = kurbo::Arc::new(arc.center, (next_r, next_r), arc.start_angle, arc.sweep_angle, 0.0);
    let a = arc.center + Vec2::from_angle(arc.start_angle) * next_r;
    let b = arc.center + Vec2::from_angle(arc.start_angle + arc.sweep_angle) * next_r;
    Ok(Span {
        chord: Line::new(a, b),
        arc: Some(shifted),
    })
}

fn sharp_corner(prev: Span, curr: Span, orig_corner: P, eps: f64) -> Result<P, CadError> {
    let p_end = prev.at(1.0);
    let c_start = curr.at(0.0);
    if p_end.distance(c_start) <= eps {
        return Ok(p_end);
    }
    let mut pts = prev
        .support_intersections(curr, true)
        .map_err(CadError::invalid_args)?;
    pts.retain(|p| p.is_finite());
    if pts.is_empty() {
        return Err(CadError::invalid_args(
            "offset segments do not intersect at a sharp corner",
        ));
    }
    pts.sort_by(|a, b| a.distance(orig_corner).total_cmp(&b.distance(orig_corner)));
    let chosen = pts[0];
    let d0 = chosen.distance(orig_corner);
    if pts.iter().skip(1).any(|b| {
        b.distance(chosen) > eps && (b.distance(orig_corner) - d0).abs() <= eps * d0.max(1.0)
    }) {
        return Err(CadError::invalid_args(
            "AMBIGUOUS_SNAP: offset corner has equidistant intersections",
        ));
    }
    Ok(chosen)
}

fn retrim_span(orig: Span, shifted: Span, start: P, end: P, eps: f64) -> Result<Span, CadError> {
    let Some(arc) = shifted.arc else {
        let orig_dir = orig.chord.p1 - orig.chord.p0;
        let new_dir = end - start;
        if new_dir.hypot() <= eps || new_dir.dot(orig_dir) <= 0.0 {
            return Err(CadError::invalid_args(
                "offset collapsed or inverted a polyline segment",
            ));
        }
        return Ok(Span {
            chord: Line::new(start, end),
            arc: None,
        });
    };
    let sign = arc.sweep_angle.signum();
    let start_angle = (start - arc.center).angle();
    let raw_sweep = ((end - arc.center).angle() - start_angle) * sign;
    let sweep = raw_sweep.rem_euclid(TAU) * sign;
    if !sweep.is_finite() || sweep.abs() <= eps || sweep.abs() >= TAU - eps {
        return Err(CadError::invalid_args(
            "offset collapsed or wrapped an arc segment",
        ));
    }
    Ok(Span {
        chord: Line::new(start, end),
        arc: Some(kurbo::Arc::new(
            arc.center,
            arc.radii,
            start_angle,
            sweep,
            0.0,
        )),
    })
}

/// Exact per-span sharp-corner (`OFFSETGAPTYPE=0`) offset for open or closed
/// `LWPOLYLINE` paths, preserving source circular arcs without rounding corners.
pub(in crate::drawing) fn offset_polyline_sharp(
    spans: &[Span],
    closed: bool,
    delta: f64,
) -> Result<Polyline, CadError> {
    if spans.is_empty() {
        return Err(CadError::invalid_args("empty polyline path"));
    }
    if spans.len() == 1 {
        return offset_polyline(spans, closed, delta).map_err(CadError::invalid_args);
    }
    let d = delta.abs();
    let mut scale = d;
    let mut input = Polyline::new();
    input.set_is_closed(closed);
    for s in spans {
        scale = scale.max(s.length());
        for (q, bulge) in s.bulge_vertices() {
            input.add(q.x, q.y, bulge);
        }
    }
    if !closed {
        input.add(spans[spans.len() - 1].chord.p1.x, spans[spans.len() - 1].chord.p1.y, 0.0);
    }
    let eps = EPS * scale;
    if d <= eps * 16.0 {
        return Err(CadError::invalid_args("offset below coordinate resolution"));
    }
    let shifted: Vec<Span> = spans
        .iter()
        .map(|&s| shift_span(s, delta, eps))
        .collect::<Result<_, _>>()?;
    let n = shifted.len();
    let mut starts = vec![P::ZERO; n];
    let mut ends = vec![P::ZERO; n];
    if closed {
        for i in 0..n {
            let prev = (i + n - 1) % n;
            let c = sharp_corner(shifted[prev], shifted[i], spans[i].at(0.0), eps)?;
            ends[prev] = c;
            starts[i] = c;
        }
    } else {
        starts[0] = shifted[0].at(0.0);
        ends[n - 1] = shifted[n - 1].at(1.0);
        for i in 1..n {
            let c = sharp_corner(shifted[i - 1], shifted[i], spans[i].at(0.0), eps)?;
            ends[i - 1] = c;
            starts[i] = c;
        }
    }
    let mut out = Polyline::new();
    out.set_is_closed(closed);
    let mut last_end = P::ZERO;
    for i in 0..n {
        let s = retrim_span(spans[i], shifted[i], starts[i], ends[i], eps)?;
        last_end = s.chord.p1;
        for (q, bulge) in s.bulge_vertices() {
            out.add(q.x, q.y, bulge);
        }
    }
    if !closed {
        out.add(last_end.x, last_end.y, 0.0);
    }
    let out = sanitize_bulge_polyline(&out, eps);
    if out.vertex_count() < if closed { 3 } else { 2 }
        || out.scan_for_self_intersect_opt(&PlineSelfIntersectOptions {
            pos_equal_eps: eps,
            ..Default::default()
        })
    {
        return Err(CadError::invalid_args(
            "sharp offset collapsed or self-intersected",
        ));
    }
    if closed {
        let input_area = input.area();
        let out_area = out.area();
        if input_area.abs() > eps * eps
            && (!out_area.is_finite()
                || out_area.abs() <= eps * eps
                || out_area.signum() != input_area.signum())
        {
            return Err(CadError::invalid_args(
                "offset collapsed or inverted loop orientation",
            ));
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_strips_micro_segments_and_foldback_hairpins() {
        let mut pl = Polyline::new();
        pl.set_is_closed(false);
        pl.add(0.0, 0.0, 0.0);
        pl.add(50.0, 0.0, 1e-15);
        pl.add(50.0 + 1e-9, 0.0, 0.0);
        pl.add(20.0, 0.0, 0.0);
        pl.add(80.0, 0.0, 0.0);
        let clean = sanitize_bulge_polyline(&pl, 1e-6);
        assert_eq!(clean.vertex_count(), 3);
        assert_eq!(clean.at(0).bulge, 0.0);
        assert_eq!(clean.at(1).bulge, 0.0);
        assert!((clean.at(1).x - 20.0).abs() < 1e-9);
        assert!((clean.at(2).x - 80.0).abs() < 1e-9);
    }

    #[test]
    fn closed_arc_box_overshrink_is_rejected() {
        let make = |p0: (f64, f64), p1: (f64, f64)| Span {
            chord: Line::new(kurbo::Point::new(p0.0, p0.1), kurbo::Point::new(p1.0, p1.1)),
            arc: None,
        };
        let spans = vec![
            make((0.0, 0.0), (10.0, 0.0)),
            make((10.0, 0.0), (10.0, 10.0)),
            make((10.0, 10.0), (0.0, 10.0)),
            make((0.0, 10.0), (0.0, 0.0)),
        ];
        assert!(offset_polyline(&spans, true, 6.0).is_err());
        let ok = offset_polyline(&spans, true, 1.0).expect("valid inward offset");
        assert!(ok.area() > 0.0);
        assert!((ok.area() - 64.0).abs() < 1e-6);
    }
}
