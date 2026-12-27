//! Offsets keep circular spans native, including major-arc polyline segments.
use super::{Span, EPS};
use cad_kernel::curves::biarc::arc_sweep_to_bulge;
use cavalier_contours::polyline::{PlineOffsetOptions, PlineSource, PlineSourceMut, Polyline};
use kurbo::{Line, Vec2};
use std::f64::consts::PI;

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
