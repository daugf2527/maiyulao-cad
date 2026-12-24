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
        input.translate_mut(-arc.center.x, -arc.center.y);
        input.scale_mut(next / r);
        input.translate_mut(arc.center.x, arc.center.y);
        return Ok(input);
    }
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
    if out.is_closed() != closed {
        return Err("offset changed closure".into());
    }

    Ok(out)
}
