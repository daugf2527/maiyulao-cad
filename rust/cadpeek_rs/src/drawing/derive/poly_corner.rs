//! Single-`LWPOLYLINE` fillet and chamfer on straight adjacent corners.
use super::super::geometry::{crossing, translated};
use super::{cut, replace, Batch, Path, Point};
use acadrust::{CadDocument, EntityType, Handle, LwPolyline, Vector2};
use cad_kernel::curves::biarc::arc_sweep_to_bulge;
use kurbo::{Line, Point as P, Vec2};

pub(super) struct PolyCornerOpts {
    pub(super) picks: Option<[Point; 2]>,
    pub(super) radius: f64,
    pub(super) bevel: Option<f64>,
    pub(super) all: bool,
}

struct CornerReplacement {
    vertex: usize,
    t_in: P,
    t_out: P,
    bulge: f64,
    trim_in: f64,
    trim_out: f64,
    prev_seg: usize,
    next_seg: usize,
}

fn select_corners(
    path: &Path,
    closed: bool,
    n: usize,
    opts: &PolyCornerOpts,
) -> Result<Vec<usize>, crate::CadError> {
    if opts.all && opts.picks.is_some() {
        return Err(crate::CadError::invalid_args(
            "specify either all=true or picks, not both",
        ));
    }
    if opts.all {
        let corners: Vec<usize> = if closed {
            (0..n).collect()
        } else {
            (1..n - 1).collect()
        };
        if corners.is_empty() {
            return Err(crate::CadError::invalid_args(
                "polyline has no interior corners to fillet or chamfer",
            ));
        }
        return Ok(corners);
    }
    let Some(picks) = opts.picks else {
        return Err(crate::CadError::invalid_args(
            "polyline fillet/chamfer requires picks=[p1, p2] or all=true",
        ));
    };
    let segment = |pick: Point| {
        path.nearest(P::new(pick[0], pick[1]))
            .map(|(t, _)| path.segment(t))
            .map_err(crate::CadError::invalid_args)
    };
    let (s0, s1) = (segment(picks[0])?, segment(picks[1])?);
    let v = if closed && (s0 + 1) % n == s1 {
        s1
    } else if closed && (s1 + 1) % n == s0 {
        s0
    } else if !closed && (s0 + 1 == s1 || s1 + 1 == s0) {
        s0.max(s1)
    } else {
        return Err(crate::CadError::invalid_args(
            "picks must select two neighbouring polyline segments",
        ));
    };
    Ok(vec![v])
}

/// The piece that replaces a sharp corner, in the direction of travel.
pub(super) struct CornerCut {
    pub(super) t_in: P,
    pub(super) t_out: P,
    pub(super) bulge: f64,
    pub(super) trim_in: f64,
    pub(super) trim_out: f64,
}

/// The unit directions from the corner `p_v` back to `p_prev` and on to `p_next`, and their cross
/// product. Zero-length, non-finite or (near-)collinear legs have no corner; NaN fails every check.
pub(super) fn corner_frame(
    [p_prev, p_v, p_next]: [P; 3],
) -> Result<(Vec2, Vec2, f64), crate::CadError> {
    let d_prev = p_prev - p_v;
    let d_next = p_next - p_v;
    let (len_prev, len_next) = (d_prev.hypot(), d_next.hypot());
    let usable = |len: f64| len > 64.0 * f64::EPSILON && len.is_finite();
    if !(usable(len_prev) && usable(len_next)) {
        return Err(crate::CadError::invalid_args(
            "degenerate polyline segment at corner",
        ));
    }
    let u = d_prev / len_prev;
    let w = d_next / len_next;
    let cross = u.cross(w);
    if !(cross.abs() > 64.0 * f64::EPSILON) {
        return Err(crate::CadError::invalid_args(
            "collinear polyline segments have no corner",
        ));
    }
    Ok((u, w, cross))
}

/// Cut the corner `p_v` of a path from `p_prev` to `p_next`. With `bevel` the cut is a chamfer:
/// `radius` is then its distance on the way in and `bevel` the one on the way out.
pub(super) fn cut_corner(
    [p_prev, p_v, p_next]: [P; 3],
    radius: f64,
    bevel: Option<f64>,
) -> Result<CornerCut, crate::CadError> {
    let (u, w, cross) = corner_frame([p_prev, p_v, p_next])?;
    if let Some(d2) = bevel {
        return Ok(CornerCut {
            t_in: p_v + u * radius,
            t_out: p_v + w * d2,
            bulge: 0.0,
            trim_in: radius,
            trim_out: d2,
        });
    }
    let l_prev = Line::new(p_prev, p_v);
    let l_next = Line::new(p_v, p_next);
    let a = u.turn_90() * (radius * cross.signum());
    let b = w.turn_90() * (-radius * cross.signum());
    let center = crossing(translated(l_prev, a), translated(l_next, b))
        .ok_or_else(|| crate::CadError::invalid_args("unrepresentable fillet center"))?;
    let t_in = center - a;
    let t_out = center - b;
    let trim_in = (t_in - p_v).dot(u);
    let trim_out = (t_out - p_v).dot(w);
    let r_in = t_in - center;
    let r_out = t_out - center;
    let sweep_mag = r_in.cross(r_out).abs().atan2(r_in.dot(r_out));
    let signed_sweep = sweep_mag * (-cross.signum());
    let bulge = arc_sweep_to_bulge(signed_sweep);
    Ok(CornerCut { t_in, t_out, bulge, trim_in, trim_out })
}

fn compute_corner(
    poly: &LwPolyline,
    vertex: usize,
    seg_count: usize,
    radius: f64,
    bevel: Option<f64>,
) -> Result<CornerReplacement, crate::CadError> {
    let n = poly.vertices.len();
    let prev_seg = (vertex + seg_count - 1) % seg_count;
    let next_seg = vertex;
    if poly.vertices[prev_seg].bulge != 0.0 || poly.vertices[next_seg].bulge != 0.0 {
        return Err(crate::CadError::invalid_args(
            "polyline fillet/chamfer requires straight adjacent segments",
        ));
    }
    let pt_of = |idx: usize| {
        let v = poly.vertices[idx % n].location;
        P::new(v.x, v.y)
    };
    let p_prev = pt_of(prev_seg);
    let p_v = pt_of(vertex);
    let p_next = pt_of(vertex + 1);
    let cut = cut_corner([p_prev, p_v, p_next], radius, bevel)?;
    Ok(CornerReplacement {
        vertex,
        t_in: cut.t_in,
        t_out: cut.t_out,
        bulge: cut.bulge,
        trim_in: cut.trim_in,
        trim_out: cut.trim_out,
        prev_seg,
        next_seg,
    })
}

pub(super) fn apply_polyline_corner(
    doc: &mut CadDocument,
    batch: &mut Batch,
    h: Handle,
    opts: &PolyCornerOpts,
) -> Result<(), crate::CadError> {
    if !opts.radius.is_finite()
        || opts.radius < 0.0
        || opts.bevel.is_some_and(|d| !d.is_finite() || d <= 0.0 || opts.radius <= 0.0)
    {
        return Err(crate::CadError::invalid_args(
            "invalid corner radius or chamfer distance",
        ));
    }
    let source = super::target(doc, h).map_err(crate::CadError::invalid_args)?;
    let EntityType::LwPolyline(poly) = source else {
        return Err(crate::CadError::invalid_args(
            "single-entity fillet/chamfer requires an XY LWPOLYLINE",
        ));
    };
    cut::simple(poly).map_err(crate::CadError::invalid_args)?;
    let path = Path::new(source).map_err(crate::CadError::invalid_args)?;
    let n = poly.vertices.len();
    let closed = poly.is_closed;
    let seg_count = if closed { n } else { n - 1 };
    let corners = select_corners(&path, closed, n, opts)?;
    if opts.radius == 0.0 {
        return Ok(());
    }
    let mut replacements = Vec::with_capacity(corners.len());
    for v in corners {
        replacements.push(compute_corner(poly, v, seg_count, opts.radius, opts.bevel)?);
    }
    let mut trim_end = vec![0.0_f64; seg_count];
    let mut trim_start = vec![0.0_f64; seg_count];
    for rep in &replacements {
        trim_end[rep.prev_seg] += rep.trim_in;
        trim_start[rep.next_seg] += rep.trim_out;
    }
    for s in 0..seg_count {
        let len = path.spans[s].chord.length();
        if !trim_start[s].is_finite()
            || !trim_end[s].is_finite()
            || trim_start[s] + trim_end[s] >= len - 64.0 * f64::EPSILON * len
        {
            return Err(crate::CadError::invalid_args(
                "corner exceeds available polyline segment length",
            ));
        }
    }
    let mut by_vertex = vec![None; n];
    for rep in &replacements {
        by_vertex[rep.vertex] = Some(rep);
    }
    let mut next = poly.clone();
    next.vertices.clear();
    for i in 0..n {
        if let Some(rep) = by_vertex[i] {
            next.add_point_with_bulge(Vector2::new(rep.t_in.x, rep.t_in.y), rep.bulge);
            next.add_point_with_bulge(Vector2::new(rep.t_out.x, rep.t_out.y), 0.0);
        } else {
            next.vertices.push(poly.vertices[i].clone());
        }
    }
    next.common.raw_record = None;
    replace(doc, h, EntityType::LwPolyline(next)).map_err(crate::CadError::invalid_args)?;
    batch.modified.insert(h);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{corner_frame, cut_corner};
    use kurbo::Point as P;

    #[test]
    fn a_corner_needs_two_legs_with_length_and_an_angle() {
        let v = P::new(60., 0.);
        let (a, b) = (P::new(0., 0.), P::new(60., 40.));
        let (u, w, cross) = corner_frame([a, v, b]).expect("a right angle is a corner");
        assert_eq!((u.x, u.y, w.x, w.y, cross), (-1., 0., 0., 1., -1.));
        let refused = [
            ([v, v, b], "degenerate"),
            ([a, v, v], "degenerate"),
            ([P::new(f64::NAN, 0.), v, b], "degenerate"),
            ([a, v, P::new(60., f64::INFINITY)], "degenerate"),
            ([a, v, P::new(120., 0.)], "collinear"),
            ([a, v, P::new(0., 0.)], "collinear"),
            // About 1e-15 rad from the straight continuation.
            ([P::new(0., 0.), P::new(1., 0.), P::new(2., 1e-15)], "collinear"),
        ];
        for (way, reason) in refused {
            let message = corner_frame(way).map(|_| ()).expect_err("refused").message().to_owned();
            assert!(message.contains(reason), "{way:?}: {message}");
            for bevel in [None, Some(1.)] {
                assert!(cut_corner(way, 1., bevel).is_err(), "{way:?} {bevel:?}");
            }
        }
    }
}
