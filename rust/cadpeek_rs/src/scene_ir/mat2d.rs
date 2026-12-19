//! Extracted from `scene_ir.rs` — pure mechanical move, no behavior change.
#![allow(clippy::all)]
use super::*;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SceneMat2D {
    pub a: f64,
    pub b: f64,
    pub c: f64,
    pub d: f64,
    pub tx: f64,
    pub ty: f64,
}


impl SceneMat2D {
    pub(crate) fn projected(m: Mat4) -> Self {
        let [a, b, c, d, tx, ty] = m.to_affine2d();
        Self { a, b, c, d, tx, ty }
    }

    pub(crate) fn embedded(self) -> Mat4 {
        Mat4::from_affine2d([self.a, self.b, self.c, self.d, self.tx, self.ty])
    }
    pub fn identity() -> Self {
        Self {
            a: 1.0,
            b: 0.0,
            c: 0.0,
            d: 1.0,
            tx: 0.0,
            ty: 0.0,
        }
    }

    #[inline]
    pub fn is_identity(&self) -> bool {
        (self.a - 1.0).abs() <= 1e-12
            && self.b.abs() <= 1e-12
            && self.c.abs() <= 1e-12
            && (self.d - 1.0).abs() <= 1e-12
            && self.tx.abs() <= 1e-12
            && self.ty.abs() <= 1e-12
    }

    #[inline]
    pub fn det(&self) -> f64 {
        self.a * self.d - self.b * self.c
    }

    #[inline]
    pub fn is_mirrored(&self) -> bool {
        self.det() < 0.0
    }

    #[inline]
    pub fn rotation_rad(&self) -> f64 {
        self.c.atan2(self.a)
    }

    #[inline]
    pub fn scale_est(&self) -> f64 {
        0.5 * (self.a.hypot(self.c) + self.b.hypot(self.d))
    }

    #[inline]
    pub fn is_conformal(&self) -> bool {
        ArcMetric::xy((self.a, self.c), (self.b, self.d)).circle.is_some()
    }

    #[inline]
    pub fn apply(&self, x: f64, y: f64) -> (f64, f64) {
        (
            self.a * x + self.b * y + self.tx,
            self.c * x + self.d * y + self.ty,
        )
    }

    pub fn mul(&self, other: &SceneMat2D) -> SceneMat2D {
        SceneMat2D {
            a: self.a * other.a + self.b * other.c,
            b: self.a * other.b + self.b * other.d,
            c: self.c * other.a + self.d * other.c,
            d: self.c * other.b + self.d * other.d,
            tx: self.a * other.tx + self.b * other.ty + self.tx,
            ty: self.c * other.tx + self.d * other.ty + self.ty,
        }
    }

    /// Build block-definition -> parent transform for an `Insert` via the canonical SE(3) `Mat4`
    /// chain (Arbitrary Axis OCS, `base_pt` offset, and `MINSERT` `(row_idx, col_idx)` grid spacing).
    pub fn from_insert(ins: &Insert, base_pt: (f64, f64), row_idx: u16, col_idx: u16) -> Self {
        let m4 = crate::transform::Mat4::from_insert_cell(
            ins,
            acadrust::types::Vector3::new(base_pt.0, base_pt.1, 0.0),
            row_idx,
            col_idx,
            None,
        );
        let a = m4.to_affine2d();
        Self {
            a: a[0],
            b: a[1],
            c: a[2],
            d: a[3],
            tx: a[4],
            ty: a[5],
        }
    }

    pub fn from_insert_with_xref(
        ins: &Insert,
        base_pt: acadrust::types::Vector3,
        row_idx: u16,
        col_idx: u16,
        xref_insbase: Option<acadrust::types::Vector3>,
    ) -> Self {
        let m4 = crate::transform::Mat4::from_insert_cell(ins, base_pt, row_idx, col_idx, xref_insbase);
        let a = m4.to_affine2d();
        Self {
            a: a[0],
            b: a[1],
            c: a[2],
            d: a[3],
            tx: a[4],
            ty: a[5],
        }
    }
}

#[inline]
pub fn ocs_xy(normal_z: f64, x: f64, y: f64) -> (f64, f64) {
    crate::ocs_xy(normal_z, x, y)
}

/// Negate polyline bulge under reflection so arc curvature stays on the mirrored side.
#[inline]
pub fn effective_bulge(bulge: f64, mirrored: bool) -> f64 {
    if mirrored {
        -bulge
    } else {
        bulge
    }
}

/// Compute exact world baseline text angle (radians) under full 3D entity OCS `ent_normal`
/// (`cad_kernel::transform::ocs_to_wcs_2d`) and parent `SceneMat2D`.
pub fn effective_text_rotation_wcs_rad(
    mat: &SceneMat2D,
    ent_normal: acadrust::types::Vector3,
    local_rot: f64,
) -> f64 {
    let (ux, uy) =
        cad_kernel::transform::ocs_to_wcs_2d(ent_normal, local_rot.cos(), local_rot.sin(), 0.0);
    let wx = mat.a * ux + mat.b * uy;
    let wy = mat.c * ux + mat.d * uy;
    if wx.hypot(wy) < 1e-12 {
        0.0
    } else {
        wy.atan2(wx)
    }
}

/// Transitional Z-only wrapper delegating to [`effective_text_rotation_wcs_rad`].
pub fn effective_text_rotation_rad(mat: &SceneMat2D, ent_normal_z: f64, local_rot: f64) -> f64 {
    effective_text_rotation_wcs_rad(
        mat,
        acadrust::types::Vector3::new(0.0, 0.0, ent_normal_z),
        local_rot,
    )
}

/// Angular sampling for the scene, including the bulge interval iterator.
#[inline]
pub(crate) fn adaptive_arc_steps(sweep_abs: f64, _radius: f64) -> usize {
    const DTHETA: f64 = std::f64::consts::PI / 32.0;
    if !sweep_abs.is_finite() || sweep_abs <= 0.0 {
        return 4;
    }
    // Angle conversion and subtracting two endpoints near a full turn can put
    // identical arcs on opposite sides of ceil(). Stabilize only the count.
    let steps = sweep_abs / DTHETA;
    let nearest = steps.round();
    let roundoff = 8.0 * f64::EPSILON * (2.0 * PI / DTHETA);
    let count = if (steps - nearest).abs() <= roundoff { nearest } else { steps.ceil() };
    (count as usize).clamp(4, 128)
}

/// Exact geometric segment of a closed bulge polyline in scene coordinates so polygonal Boolean
/// overlays refine bulge arcs to the exact same `AREA_REL_ERROR` bound as native `CIRCLE`/`ELLIPSE`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PolyCurveSeg {
    Line([f64; 2], [f64; 2]),
    Arc(crate::transform::ProjectedArc),
    Shallow(crate::transform::ProjectedArc, [[f64; 2]; 2]),
}

pub(crate) fn build_poly_curve_segments(
    raw_pts: &[((f64, f64), f64)],
    closed: bool,
    mat: &SceneMat2D,
) -> Option<Box<Vec<PolyCurveSeg>>> {
    let n = raw_pts.len();
    let seg_count = if closed { n } else { n.saturating_sub(1) };
    if seg_count == 0 || !raw_pts.iter().take(seg_count).any(|&(_, b)| b != 0.) {
        return None;
    }
    let mut segs = Vec::with_capacity(seg_count);
    for i in 0..seg_count {
        let ((x0, y0), b0) = raw_pts[i];
        let ((x1, y1), _) = raw_pts[(i + 1) % n];
        if b0 == 0. {
            let w0 = mat.apply(x0, y0);
            let w1 = mat.apply(x1, y1);
            if !closed
                || (w1.0 - w0.0).hypot(w1.1 - w0.1)
                    > cad_kernel::ScaleContext::segment_zero_eps([w0.0, w0.1], [w1.0, w1.1])
            {
                segs.push(PolyCurveSeg::Line([w0.0, w0.1], [w1.0, w1.1]));
            }
            continue;
        }
        let Some((cx, cy, r, start, sweep)) = bulge_parameters((x0, y0), (x1, y1), b0, mat) else {
            if !closed {
                // Even a duplicate vertex occupies one tessellation slot.
                let a = mat.apply(x0, y0);
                let b = mat.apply(x1, y1);
                segs.push(PolyCurveSeg::Line([a.0, a.1], [b.0, b.1]));
            }
            continue;
        };
        let center = mat.apply(cx, cy);
        let u = (mat.a * r, mat.c * r);
        let v = (mat.b * r, mat.d * r);
        let arc = crate::transform::ProjectedArc { center, u, v, start, sweep };
        segs.push(if shallow::use_chord(sweep) {
            PolyCurveSeg::Shallow(arc, [mat.apply(x0, y0).into(), mat.apply(x1, y1).into()])
        } else {
            PolyCurveSeg::Arc(arc)
        });
    }
    if segs.is_empty() {
        None
    } else {
        Some(Box::new(segs))
    }
}

pub(crate) fn bulge_parameters(p0: (f64, f64), p1: (f64, f64), bulge: f64, mat: &SceneMat2D) -> Option<(f64, f64, f64, f64, f64)> {
    let arc = crate::curves::placed_bulge_arc(p0.into(), p1.into(), bulge, [mat.a, mat.b, mat.c, mat.d])?;
    Some((arc.center.x, arc.center.y, arc.radii.x, arc.start_angle, arc.sweep_angle))
}

pub(crate) fn append_bulge_arc_world(
    pts: &mut Vec<[f64; 2]>, p0: (f64, f64), p1: (f64, f64),
    arc: Option<(f64, f64, f64, f64, f64)>,
) {
    let Some((cx, cy, r, start, theta)) = arc else {
        pts.push([p1.0, p1.1]);
        return;
    };
    let steps = adaptive_arc_steps(theta.abs(), r);
    if shallow::use_chord(theta) {
        let local = crate::transform::ProjectedArc {
            center: (cx, cy), u: (r, 0.), v: (0., r), start, sweep: theta,
        };
        let chord = shallow::ChordArc::new(local, [p0.into(), p1.into()]);
        pts.extend((1..steps).map(|i| chord.sample(i as f64 / steps as f64)));
        pts.push(p1.into());
        return;
    }
    // Exact 2D rotation recurrence `(rx, ry) -> (rx*cd - ry*sd, rx*sd + ry*cd)`:
    // replaces `steps` calls to `sin`/`cos` with 1 `sin_cos` + 4 muls per vertex!
    let (sd, cd) = (theta / (steps as f64)).sin_cos();
    let mut rx = p0.0 - cx;
    let mut ry = p0.1 - cy;
    for _ in 1..steps {
        let nx = rx * cd - ry * sd;
        let ny = rx * sd + ry * cd;
        rx = nx;
        ry = ny;
        pts.push([cx + rx, cy + ry]);
    }
    pts.push([p1.0, p1.1]);
}

/// Exact Green's Theorem closed-form circular-segment length & signed area for a bulge edge:
/// `Delta A = (c^2 / 8) * (theta / sin^2(theta/2) - 2 cot(theta/2))`
/// with numerically stable Taylor expansion `(c^2 / 3) * b * (1 + b^2/5 - b^4/35)` for `|b| < 1e-3`.
pub(crate) fn bulge_segment_length_and_area(p0: (f64, f64), p1: (f64, f64), bulge: f64) -> (f64, f64) {
    let chord = (p1.0 - p0.0).hypot(p1.1 - p0.1);
    if chord == 0.0 {
        return (0.0, 0.0);
    }
    let ab = bulge.abs();
    if ab == 0. {
        return (chord, 0.0);
    }
    if ab < 1e-3 {
        let b2 = bulge * bulge;
        let b4 = b2 * b2;
        let arc_len = chord * (1.0 + (2.0 / 3.0) * b2 - (2.0 / 15.0) * b4);
        let seg_area = (chord * chord / 3.0) * bulge * (1.0 + 0.2 * b2 - (1.0 / 35.0) * b4);
        return (arc_len, seg_area);
    }
    let Some(arc) = crate::curves::bulge_arc(p0.into(), p1.into(), bulge) else {
        return (chord, 0.0);
    };
    let theta = arc.sweep_angle;
    let r = arc.radii.x;
    let arc_len = r * theta.abs();
    let seg_area = shallow::segment_area(r * r, theta);
    (arc_len, seg_area)
}

pub(crate) fn poly_length_and_area(pts: &[((f64, f64), f64)], closed: bool) -> (f64, f64) {
    let n = pts.len();
    if n < 2 {
        return (0.0, 0.0);
    }
    let segs = if closed { n } else { n - 1 };
    let mut total_len = 0.0;
    let mut bulge_area = 0.0;
    for i in 0..segs {
        let (p0, bulge) = pts[i];
        let (p1, _) = pts[(i + 1) % n];
        let (sl, sa) = bulge_segment_length_and_area(p0, p1, bulge);
        total_len += sl;
        if closed {
            bulge_area += sa;
        }
    }
    let area = if closed {
        (signed_walk_area(pts.iter().map(|&(p, _)| p.into())) + bulge_area).abs()
    } else {
        0.0
    };
    (total_len, area)
}

/// Exact analytic bbox of a 2D polyline (including circular bulge arc extrema) under `mat`.
pub(crate) fn exact_bulge_poly_bbox_world(
    raw_pts: &[((f64, f64), f64)],
    closed: bool,
    normal: acadrust::types::Vector3,
    mat: &SceneMat2D,
) -> Option<[f64; 4]> {
    let n = raw_pts.len();
    if n == 0 {
        return None;
    }
    let ocs_mir = Mat4::from_ocs_arbitrary_axis(normal).is_mirrored_2d();
    let mut xmin = f64::INFINITY;
    let mut ymin = f64::INFINITY;
    let mut xmax = f64::NEG_INFINITY;
    let mut ymax = f64::NEG_INFINITY;
    let mut include_pt = |x: f64, y: f64| {
        if x.is_finite() && y.is_finite() {
            xmin = xmin.min(x);
            xmax = xmax.max(x);
            ymin = ymin.min(y);
            ymax = ymax.max(y);
        }
    };
    for &((x, y), _) in raw_pts {
        let (ox, oy) = cad_kernel::transform::ocs_to_wcs_2d(normal, x, y, 0.0);
        let (wx, wy) = mat.apply(ox, oy);
        include_pt(wx, wy);
    }
    let segs = if closed && n >= 2 { n } else { n.saturating_sub(1) };
    for i in 0..segs {
        let ((x0, y0), b0) = raw_pts[i];
        let eff_b = effective_bulge(b0, ocs_mir);
        if eff_b == 0. {
            continue;
        }
        let ((x1, y1), _) = raw_pts[(i + 1) % n];
        let p0 = cad_kernel::transform::ocs_to_wcs_2d(normal, x0, y0, 0.0);
        let p1 = cad_kernel::transform::ocs_to_wcs_2d(normal, x1, y1, 0.0);
        let Some(arc) = crate::curves::bulge_arc(p0.into(), p1.into(), eff_b) else {
            continue;
        };
        let r = arc.radii.x;
        let cw = mat.apply(arc.center.x, arc.center.y);
        let u = (mat.a * r, mat.c * r);
        let v = (mat.b * r, mat.d * r);
        let projected = crate::transform::ProjectedArc {
            center: cw, u, v, start: arc.start_angle, sweep: arc.sweep_angle,
        };
        let ends = [mat.apply(p0.0, p0.1).into(), mat.apply(p1.0, p1.1).into()];
        if let Some(ab) = shallow::bounds(projected, ends) {
            include_pt(ab[0], ab[1]);
            include_pt(ab[2], ab[3]);
        }
    }
    if xmin.is_finite() && ymin.is_finite() && xmax.is_finite() && ymax.is_finite() {
        Some([xmin, ymin, xmax, ymax])
    } else {
        None
    }
}

/// Use each connected group's own coordinate origin before evaluating fill.
pub(crate) fn compute_hatch_area_by_style(
    loops: &[Vec<[f64; 2]>],
    style: acadrust::entities::HatchStyleType,
) -> f64 {
    let rings = loops.iter().filter(|l| l.len() >= 3)
        .map(|l| std::borrow::Cow::Borrowed(l.as_slice())).collect();
    overlay_components(rings, style).0
}

pub(crate) fn conic_geometry(arc: crate::transform::ProjectedArc, cache: &mut crate::curve_cache::CurveCache) -> Option<SceneEntity> {
    let (x0, y0, x1, y1) = arc.bbox()?;
    let bbox = [x0, y0, x1, y1];
    let radius = arc.u.0.hypot(arc.u.1).max(arc.v.0.hypot(arc.v.1));
    if !radius.is_finite() || radius <= 0.0 {
        return None;
    }
    let closed = arc.full();
    let steps = adaptive_arc_steps(arc.sweep, radius);
    let pts = cache.samples(arc, steps, !closed);
    let (length, area, seg_curvatures) = cache.metrics(arc, steps, || {
        let metric = ArcMetric::xy(arc.u, arc.v);
        if closed {
            (metric.length(arc.start, TAU), PI * arc.det().abs(), Vec::new())
        } else {
            let dt = arc.sweep / steps as f64;
            let delta = shallow::segment_area(arc.det(), dt);
            let segs: Vec<_> = (0..steps).map(|i| {
                (delta, metric.length(arc.start + dt * i as f64, dt))
            }).collect();
            (segs.iter().map(|s| s.1).sum(), 0.0, segs)
        }
    });
    Some(SceneEntity {
        bbox, points: pts, length, area, closed, seg_curvatures,
        projected_arc: Some(Box::new(arc)), ..Default::default()
    })
}

pub(crate) fn length_in_rect(ent: &SceneEntity, nb: [f64; 4]) -> f64 {
    if ent.length == 0.0 {
        return 0.0;
    }
    if bbox_contained_in(ent.bbox, nb, 0.0) || ent.points.len() < 2 {
        return ent.length;
    }
    if let Some(arc) = &ent.projected_arc {
        return arc.intervals_in_rect(nb).into_iter()
            .map(|(start, sweep)| ArcMetric::xy(arc.u, arc.v).length(start, sweep))
            .sum();
    }
    let contour = [[nb[0], nb[1]], [nb[2], nb[1]], [nb[2], nb[3]], [nb[0], nb[3]]];
    if let Some(segs) = &ent.curve_segments {
        let mut total = 0.0_f64;
        for seg in segs.iter() {
            match seg {
                PolyCurveSeg::Shallow(arc, ends) => {
                    total += shallow::ChordArc::new(*arc, *ends).length_in_rect(nb);
                }
                PolyCurveSeg::Arc(arc) => {
                    for (start, sweep) in arc.intervals_in_rect(nb) {
                        total += ArcMetric::xy(arc.u, arc.v).length(start, sweep);
                    }
                }
                PolyCurveSeg::Line(p0, p1) => {
                    let line = [*p0, *p1];
                    for clipped in clip_open_polyline_by_contour(&line, &contour) {
                        total += polyline_perimeter(&clipped, false);
                    }
                }
            }
        }
        return total;
    }
    let mut closed;
    // A closed two-vertex polyline has a return leg even though it encloses no area.
    let points = if ent.closed
        && (ent.points.len() >= 3 || matches!(ent.etype.as_str(), "LWPOLYLINE" | "POLYLINE"))
        && ent.points.first() != ent.points.last()
    {
        closed = ent.points.clone();
        closed.push(closed[0]);
        &closed
    } else {
        &ent.points
    };
    clip_open_polyline_by_contour(points, &contour).iter()
        .map(|c| polyline_perimeter(c, false)).sum()
}


pub(crate) fn tessellate_poly_world_with_curvatures(
    raw_pts: &[((f64, f64), f64)],
    closed: bool,
    normal: acadrust::types::Vector3,
    mat: &SceneMat2D,
) -> (Vec<[f64; 2]>, f64, f64, Vec<(f64, f64)>) {
    let n = raw_pts.len();
    if n < 2 {
        let pts = raw_pts
            .iter()
            .map(|&((x, y), _)| {
                let (ox, oy) = cad_kernel::transform::ocs_to_wcs_2d(normal, x, y, 0.0);
                let (wx, wy) = mat.apply(ox, oy);
                [wx, wy]
            })
            .collect();
        return (pts, 0.0, 0.0, Vec::new());
    }
    let ocs_mir = Mat4::from_ocs_arbitrary_axis(normal).is_mirrored_2d();
    let segs = if closed { n } else { n - 1 };
    let want_curv = !closed && raw_pts.iter().take(segs).any(|&(_, b)| b != 0.);
    let mut seg_curvatures: Vec<(f64, f64)> = if want_curv {
        Vec::with_capacity(n + 8)
    } else {
        Vec::new()
    };
    let mut ocs_pts = Vec::with_capacity(n + 8);
    let p_first = cad_kernel::transform::ocs_to_wcs_2d(normal, raw_pts[0].0 .0, raw_pts[0].0 .1, 0.0);
    ocs_pts.push([p_first.0, p_first.1]);
    let det_mat = mat.det();
    let metric = ArcMetric::xy((mat.a, mat.c), (mat.b, mat.d));
    let conformal = metric.circle.is_some();
    let mut affine_length = 0.;
    for i in 0..segs {
        let ((x0, y0), b0) = raw_pts[i];
        let ((x1, y1), _) = raw_pts[(i + 1) % n];
        let p0 = cad_kernel::transform::ocs_to_wcs_2d(normal, x0, y0, 0.0);
        let p1 = cad_kernel::transform::ocs_to_wcs_2d(normal, x1, y1, 0.0);
        let eff_b = effective_bulge(b0, ocs_mir);
        let before = ocs_pts.len();
        let arc = if eff_b != 0. {
            bulge_parameters(p0, p1, eff_b, mat)
        } else {
            None
        };
        append_bulge_arc_world(&mut ocs_pts, p0, p1, arc);
        let added = ocs_pts.len() - before;
        if let Some((_, _, r, start, sweep)) = arc {
            if want_curv {
                let dt = sweep / added as f64;
                let delta = shallow::segment_area(r * r * det_mat, dt);
                for j in 0..added {
                    let len = r * metric.length(start + j as f64 * dt, dt);
                    seg_curvatures.push((delta, len));
                    affine_length += len;
                }
            } else if !conformal {
                affine_length += r * metric.length(start, sweep);
            }
        } else {
            if !conformal {
                let (dx, dy) = (p1.0 - p0.0, p1.1 - p0.1);
                affine_length += (mat.a * dx + mat.b * dy).hypot(mat.c * dx + mat.d * dy);
            }
            if want_curv {
                seg_curvatures.resize(seg_curvatures.len() + added, (0., 0.));
            }
        }
    }
    // Remove duplicated closing endpoint if closed (points ring kept distinct)
    if closed && ocs_pts.len() > 2 {
        let first = ocs_pts[0];
        let last = ocs_pts[ocs_pts.len() - 1];
        if (first[0] - last[0]).hypot(first[1] - last[1])
            < cad_kernel::ScaleContext::ring_close_eps(&ocs_pts)
        {
            ocs_pts.pop();
        }
    }
    for p in &mut ocs_pts {
        let (wx, wy) = mat.apply(p[0], p[1]);
        *p = [wx, wy];
    }

    let (len, area) = if let Some(s_lin) = metric.circle {
        let (l0, a0) = poly_length_and_area(raw_pts, closed);
        (l0 * s_lin, a0 * s_lin * s_lin)
    } else {
        // Affine Jacobian Theorem (`V6-09a`): for ANY 2D affine map `M`, exact transformed
        // enclosed area equals `|det(M)| * A_local` (preserving curved bulge segments to 1e-15).
        crate::cad_trace!(
            "affine.non_conformal",
            "entity_type" => "POLYLINE",
            "det" => det_mat,
            "closed" => closed
        );
        let a = if closed { poly_length_and_area(raw_pts, true).1 * det_mat.abs() } else { 0.0 };
        (affine_length, a)
    };
    (ocs_pts, len, area, seg_curvatures)
}

pub(crate) fn tessellate_poly_world(
    raw_pts: &[((f64, f64), f64)],
    closed: bool,
    normal: acadrust::types::Vector3,
    mat: &SceneMat2D,
) -> (Vec<[f64; 2]>, f64, f64) {
    let (pts, len, area, _) = tessellate_poly_world_with_curvatures(raw_pts, closed, normal, mat);
    (pts, len, area)
}

#[cfg(test)]
mod tests {
    use super::*;
    use acadrust::types::Vector3;

    fn assert_close(actual: f64, expected: f64, tol: f64, label: &str) {
        assert!(
            (actual - expected).abs() <= tol,
            "{label}: actual={actual}, expected={expected}, diff={}",
            (actual - expected).abs()
        );
    }

    fn assert_mat_close(lhs: SceneMat2D, rhs: SceneMat2D, tol: f64, label: &str) {
        assert_close(lhs.a, rhs.a, tol, &format!("{label}.a"));
        assert_close(lhs.b, rhs.b, tol, &format!("{label}.b"));
        assert_close(lhs.c, rhs.c, tol, &format!("{label}.c"));
        assert_close(lhs.d, rhs.d, tol, &format!("{label}.d"));
        assert_close(lhs.tx, rhs.tx, tol, &format!("{label}.tx"));
        assert_close(lhs.ty, rhs.ty, tol, &format!("{label}.ty"));
    }

    fn rotation_mat(theta: f64) -> SceneMat2D {
        let (s, c) = theta.sin_cos();
        SceneMat2D {
            a: c,
            b: -s,
            c: s,
            d: c,
            tx: 0.0,
            ty: 0.0,
        }
    }

    #[test]
    fn identity_and_translation() {
        let id = SceneMat2D::identity();
        assert!(id.is_identity());
        assert_close(id.det(), 1.0, 1e-12, "id.det");
        assert!(!id.is_mirrored());
        assert!(id.is_conformal());
        assert_close(id.scale_est(), 1.0, 1e-12, "id.scale_est");
        assert_close(id.rotation_rad(), 0.0, 1e-12, "id.rotation");
        assert_eq!(id.apply(3.5, -7.25), (3.5, -7.25));

        let tr = SceneMat2D {
            tx: 12.5,
            ty: -4.25,
            ..SceneMat2D::identity()
        };
        assert!(!tr.is_identity());
        assert_close(tr.det(), 1.0, 1e-12, "tr.det");
        assert!(!tr.is_mirrored());
        assert!(tr.is_conformal());
        assert_close(tr.scale_est(), 1.0, 1e-12, "tr.scale_est");
        let (x, y) = tr.apply(2.0, 3.0);
        assert_close(x, 14.5, 1e-12, "tr.apply.x");
        assert_close(y, -1.25, 1e-12, "tr.apply.y");
    }

    #[test]
    fn rotation_preserves_conformal_and_angle() {
        for deg in [30.0_f64, 90.0, -135.0, 180.0] {
            let rad = deg.to_radians();
            let r = rotation_mat(rad);
            assert!(!r.is_identity());
            assert_close(r.det(), 1.0, 1e-12, "rot.det");
            assert!(!r.is_mirrored());
            assert!(r.is_conformal());
            assert_close(r.scale_est(), 1.0, 1e-12, "rot.scale_est");
            // `atan2` wraps 180 deg as +PI; compare via cos/sin.
            let got = r.rotation_rad();
            assert_close(got.cos(), rad.cos(), 1e-12, "rot.cos");
            assert_close(got.sin(), rad.sin(), 1e-12, "rot.sin");

            let (px, py) = r.apply(4.0, -2.0);
            let ex = 4.0 * rad.cos() + 2.0 * rad.sin();
            let ey = 4.0 * rad.sin() - 2.0 * rad.cos();
            assert_close(px, ex, 1e-12, "rot.apply.x");
            assert_close(py, ey, 1e-12, "rot.apply.y");
        }
    }

    #[test]
    fn non_uniform_scale_metrics() {
        let m = SceneMat2D {
            a: 2.5,
            b: 0.0,
            c: 0.0,
            d: 4.0,
            tx: -10.0,
            ty: 20.0,
        };
        assert_close(m.det(), 10.0, 1e-12, "scale.det");
        assert!(!m.is_mirrored());
        assert!(!m.is_conformal());
        assert_close(m.scale_est(), 3.25, 1e-12, "scale.scale_est");
        let (x, y) = m.apply(2.0, -3.0);
        assert_close(x, -5.0, 1e-12, "scale.apply.x");
        assert_close(y, 8.0, 1e-12, "scale.apply.y");
    }

    #[test]
    fn mirror_reflection_and_double_reflection() {
        let mx = SceneMat2D {
            a: -1.0,
            b: 0.0,
            c: 0.0,
            d: 1.0,
            tx: 5.0,
            ty: 0.0,
        };
        assert_close(mx.det(), -1.0, 1e-12, "mx.det");
        assert!(mx.is_mirrored());
        assert_close(effective_bulge(0.4, mx.is_mirrored()), -0.4, 1e-12, "bulge.mir");
        assert_close(effective_bulge(0.4, false), 0.4, 1e-12, "bulge.nomir");

        let diag = SceneMat2D {
            a: 0.0,
            b: 1.0,
            c: 1.0,
            d: 0.0,
            tx: 0.0,
            ty: 0.0,
        };
        assert!(diag.is_mirrored());
        assert_eq!(diag.apply(3.0, 7.0), (7.0, 3.0));

        // Product of two reflections is a proper rotation (det > 0).
        let composed = mx.mul(&diag);
        assert!(!composed.is_mirrored());
        assert_close(composed.det(), 1.0, 1e-12, "double_mirror.det");
    }

    #[test]
    fn ocs_projection_embedded_roundtrip_and_from_insert() {
        // +Z OCS is identity; -Z OCS mirrors X in XY projection.
        let ocs_pos = SceneMat2D::projected(Mat4::from_ocs_arbitrary_axis(Vector3::UNIT_Z));
        assert!(ocs_pos.is_identity());

        let ocs_neg = SceneMat2D::projected(Mat4::from_ocs_arbitrary_axis(Vector3::new(0.0, 0.0, -1.0)));
        assert!(ocs_neg.is_mirrored());
        assert_close(ocs_neg.det(), -1.0, 1e-12, "ocs_neg.det");
        let (nx, ny) = ocs_neg.apply(5.0, 2.0);
        assert_close(nx, -5.0, 1e-12, "ocs_neg.x");
        assert_close(ny, 2.0, 1e-12, "ocs_neg.y");

        // Arbitrary tilted normal projection matches Mat4::to_affine2d and round-trips through embedded().
        let tilted = Mat4::from_ocs_arbitrary_axis(Vector3::new(1.0, 2.0, 3.0));
        let proj = SceneMat2D::projected(tilted);
        let roundtrip = SceneMat2D::projected(proj.embedded());
        assert_mat_close(proj, roundtrip, 1e-12, "ocs.roundtrip");

        // Text rotation under -Z OCS flips the local angle across the Y axis.
        let rot_neg = effective_text_rotation_wcs_rad(
            &SceneMat2D::identity(),
            Vector3::new(0.0, 0.0, -1.0),
            30.0_f64.to_radians(),
        );
        assert_close(rot_neg.to_degrees(), 150.0, 1e-9, "text_rot.ocs_neg_z");

        // `from_insert` matches `Mat4::from_insert_cell` for MINSERT grid with scale, rotation & base_pt.
        let mut ins = Insert::new("BLK", Vector3::new(100.0, 50.0, 0.0));
        ins.set_x_scale(-2.0);
        ins.set_y_scale(3.0);
        ins.rotation = 45.0_f64.to_radians();
        ins.row_count = 3;
        ins.column_count = 2;
        ins.row_spacing = 10.0;
        ins.column_spacing = 25.0;
        let base_pt = (4.0, -2.0);
        let from_ins = SceneMat2D::from_insert(&ins, base_pt, 2, 1);
        let from_m4 = SceneMat2D::projected(Mat4::from_insert_cell(
            &ins,
            Vector3::new(base_pt.0, base_pt.1, 0.0),
            2,
            1,
            None,
        ));
        assert_mat_close(from_ins, from_m4, 1e-12, "from_insert.minsert");
        assert!(from_ins.is_mirrored());
    }

    #[test]
    fn mul_associativity_and_point_composition() {
        let a = SceneMat2D {
            a: 1.5,
            b: -0.7,
            c: 0.4,
            d: 2.1,
            tx: 10.0,
            ty: -5.5,
        };
        let b = rotation_mat(37.0_f64.to_radians()).mul(&SceneMat2D {
            a: -2.0,
            b: 0.3,
            c: 0.0,
            d: 0.8,
            tx: -3.25,
            ty: 7.75,
        });
        let c = SceneMat2D {
            a: 0.6,
            b: 1.2,
            c: -0.9,
            d: 1.4,
            tx: 4.5,
            ty: -9.0,
        };

        let left = a.mul(&b).mul(&c);
        let right = a.mul(&b.mul(&c));
        assert_mat_close(left, right, 1e-11, "mul.assoc");

        assert_close(a.mul(&b).det(), a.det() * b.det(), 1e-11, "mul.det");

        for &(x, y) in &[(0.0, 0.0), (1.0, 0.0), (0.0, 1.0), (-3.5, 8.25)] {
            let (bx, by) = b.apply(x, y);
            let (abx, aby) = a.apply(bx, by);
            let (cx, cy) = a.mul(&b).apply(x, y);
            assert_close(cx, abx, 1e-11, "mul.apply.x");
            assert_close(cy, aby, 1e-11, "mul.apply.y");
        }
    }
}


