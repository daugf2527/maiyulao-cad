//! Single-source circular bulge geometry, shallow-stabilized tessellation, and analytic XY bounds.

use acadrust::types::Vector3;
use kurbo::{Point, Rect, Vec2};

use crate::curves::{shallow, ArcStepPolicy};
use crate::transform::{Mat4, ProjectedArc};

/// Convert the signed DXF bulge to a circular arc in object coordinates.
pub fn bulge_arc(p0: [f64; 2], p1: [f64; 2], bulge: f64) -> Option<kurbo::Arc> {
    if bulge == 0.0 || !bulge.is_finite() {
        return None;
    }
    let (a, b) = (Point::new(p0[0], p0[1]), Point::new(p1[0], p1[1]));
    let delta = b - a;
    let offset = 0.25 * (bulge.recip() - bulge);
    let center = a.midpoint(b) + Vec2::new(-delta.y, delta.x) * offset;
    let radius = delta.hypot() * 0.25 * (bulge.abs() + bulge.abs().recip());
    if !center.is_finite() || !radius.is_finite() || radius <= 0.0 {
        return None;
    }
    // Evaluate `(a - center)` directly from `delta` and `offset` to stay translation-invariant
    // even when coordinates are large and `bulge` is very shallow.
    let rel_a = Vec2::new(
        -0.5 * delta.x + delta.y * offset,
        -0.5 * delta.y - delta.x * offset,
    );
    Some(kurbo::Arc::new(
        center,
        (radius, radius),
        rel_a.atan2(),
        4.0 * bulge.atan(),
        0.0,
    ))
}

/// Shared chord cutoff for scene subdivision and drawing. Preserve native
/// geometry separately when the display chord is too short to tessellate.
pub fn drawable_bulge_arc(a: [f64; 2], b: [f64; 2], bulge: f64) -> Option<kurbo::Arc> {
    placed_bulge_arc(a, b, bulge, [1.0, 0.0, 0.0, 1.0])
}

/// Return local geometry. A block can enlarge a sub-threshold chord.
pub fn placed_bulge_arc(
    a: [f64; 2],
    b: [f64; 2],
    bulge: f64,
    [xx, xy, yx, yy]: [f64; 4],
) -> Option<kurbo::Arc> {
    let d = Vec2::new(b[0] - a[0], b[1] - a[1]);
    if d.hypot2() < 1e-18 {
        let placed = Vec2::new(xx * d.x + xy * d.y, yx * d.x + yy * d.y);
        if placed.hypot2() < 1e-18 {
            return None;
        }
    }
    bulge_arc(a, b, bulge)
}

/// Emit interior samples (excluding `p0` and `p1`) of a circular bulge arc using `policy`
/// and optional chord-frame stabilization (`shallow::ChordArc`) for shallow sweeps.
///
/// Returns the chosen step count `n >= 1` (`n - 1` interior points emitted).
pub fn emit_bulge_arc_interior(
    p0: [f64; 2],
    p1: [f64; 2],
    arc: kurbo::Arc,
    policy: ArcStepPolicy,
    shallow_stabilize: bool,
    mut emit: impl FnMut([f64; 2]),
) -> usize {
    let theta = arc.sweep_angle;
    let r = arc.radii.x;
    let steps = policy.steps(theta.abs(), r).max(1);
    if steps <= 1 {
        return steps;
    }
    let (cx, cy) = (arc.center.x, arc.center.y);
    if shallow_stabilize && shallow::use_chord(theta) {
        let local = ProjectedArc {
            center: (cx, cy),
            u: (r, 0.0),
            v: (0.0, r),
            start: arc.start_angle,
            sweep: theta,
        };
        let chord = shallow::ChordArc::new(local, [p0, p1]);
        for i in 1..steps {
            emit(chord.sample(i as f64 / steps as f64));
        }
        return steps;
    }
    // Exact 2D rotation recurrence `(rx, ry) -> (rx*cd - ry*sd, rx*sd + ry*cd)`:
    // replaces `steps` calls to `sin`/`cos` with 1 `sin_cos` + 4 muls per vertex.
    let (sd, cd) = (theta / (steps as f64)).sin_cos();
    let mut rx = p0[0] - cx;
    let mut ry = p0[1] - cy;
    for _ in 1..steps {
        let nx = rx * cd - ry * sd;
        let ny = rx * sd + ry * cd;
        rx = nx;
        ry = ny;
        emit([cx + rx, cy + ry]);
    }
    steps
}

/// Exact analytic XY bounding box `[xmin, ymin, xmax, ymax]` of a planar bulge polyline
/// mapped by `plane` (which already encodes parent transform, OCS arbitrary axis, and elevation).
///
/// Includes both source endpoints and exact projected extrema of every circular bulge segment
/// (using [`shallow::bounds`] for shallow sweeps so affine shear/mirror and extreme radii stay exact).
pub fn bulge_poly_bbox_xy(
    mut vertices: impl Iterator<Item = ([f64; 2], f64)>,
    closed: bool,
    plane: &Mat4,
) -> Option<[f64; 4]> {
    let first = vertices.next()?;
    let project_pt = |[x, y]: [f64; 2]| {
        let (wx, wy) = plane.apply_xy(x, y);
        Point::new(wx, wy)
    };
    let p_first = project_pt(first.0);
    if !p_first.x.is_finite() || !p_first.y.is_finite() {
        return None;
    }
    let mut bounds = Rect::from_points(p_first, p_first);
    let mut prev = first;
    let mut prev_pt = p_first;
    for next in vertices.chain(closed.then_some(first)) {
        let next_pt = project_pt(next.0);
        if !next_pt.x.is_finite() || !next_pt.y.is_finite() {
            return None;
        }
        bounds = bounds.union_pt(next_pt);
        if let Some(arc) = bulge_arc(prev.0, next.0, prev.1) {
            let r = arc.radii.x;
            let projected = ProjectedArc {
                center: plane.apply_xy(arc.center.x, arc.center.y),
                u: (plane.0[0] * r, plane.0[4] * r),
                v: (plane.0[1] * r, plane.0[5] * r),
                start: arc.start_angle,
                sweep: arc.sweep_angle,
            };
            let ends = [[prev_pt.x, prev_pt.y], [next_pt.x, next_pt.y]];
            if let Some([x0, y0, x1, y1]) = shallow::bounds(projected, ends) {
                if x0.is_finite() && y0.is_finite() && x1.is_finite() && y1.is_finite() {
                    bounds = bounds.union(Rect::new(x0, y0, x1, y1));
                }
            }
        }
        prev = next;
        prev_pt = next_pt;
    }
    let b = [bounds.x0, bounds.y0, bounds.x1, bounds.y1];
    b.iter().all(|v| v.is_finite()).then_some(b)
}

/// Emit only interior samples and the exact source endpoint.
pub fn visit_bulge_segment(
    a: [f64; 2],
    b: [f64; 2],
    bulge: f64,
    steps: impl FnOnce(f64, f64) -> usize,
    emit: impl FnMut([f64; 2]),
) {
    visit_placed_segment(a, b, bulge, [1.0, 0.0, 0.0, 1.0], true, steps, emit);
}

fn visit_placed_segment(
    a: [f64; 2],
    b: [f64; 2],
    bulge: f64,
    axes: [f64; 4],
    shallow_stabilize: bool,
    steps: impl FnOnce(f64, f64) -> usize,
    mut emit: impl FnMut([f64; 2]),
) {
    if bulge.abs() >= 1e-6 {
        if let Some(arc) = placed_bulge_arc(a, b, bulge, axes) {
            let n = steps(arc.sweep_angle.abs(), arc.radii.x).max(1);
            emit_bulge_arc_interior(
                a,
                b,
                arc,
                ArcStepPolicy::Fixed(n),
                shallow_stabilize,
                &mut emit,
            );
        }
    }
    emit(b);
}

#[inline]
pub fn display_arc_steps(angle: f64, radius: f64) -> usize {
    ArcStepPolicy::DISPLAY.steps(angle, radius)
}

#[inline]
fn viewport_steps(angle: f64, radius: f64) -> usize {
    ArcStepPolicy::VIEWPORT.steps(angle, radius)
}

pub fn append_bulge_arc_pts(pts: &mut Vec<[f64; 2]>, p0: [f64; 2], p1: [f64; 2], bulge: f64) {
    visit_bulge_segment(p0, p1, bulge, viewport_steps, |p| pts.push(p));
}

pub fn append_bulge_arc_pts_policy(
    pts: &mut Vec<[f64; 2]>,
    p0: [f64; 2],
    p1: [f64; 2],
    bulge: f64,
    policy: ArcStepPolicy,
) {
    visit_bulge_segment(p0, p1, bulge, |a, r| policy.steps(a, r), |p| pts.push(p));
}

/// Stream borrowed vertices, including the closing segment when requested.
pub fn visit_bulge_poly(
    vertices: impl Iterator<Item = ([f64; 2], f64)>,
    closed: bool,
    steps: impl Fn(f64, f64) -> usize,
    emit: impl FnMut([f64; 2]),
) {
    visit_placed_bulge_poly(vertices, closed, &Mat4::IDENTITY, steps, emit);
}

pub fn visit_placed_bulge_poly(
    mut vertices: impl Iterator<Item = ([f64; 2], f64)>,
    closed: bool,
    plane: &Mat4,
    steps: impl Fn(f64, f64) -> usize,
    mut emit: impl FnMut([f64; 2]),
) {
    let [a, b, c, d, _, _] = plane.to_affine2d();
    let Some(first) = vertices.next() else { return };
    emit(first.0);
    let mut prev = first;
    for next in vertices.chain(closed.then_some(first)) {
        visit_placed_segment(prev.0, next.0, prev.1, [a, b, c, d], true, &steps, &mut emit);
        prev = next;
    }
}

/// Stream a placed bulge polyline using an explicit [`ArcStepPolicy`] and shallow stabilization flag.
pub fn visit_placed_bulge_poly_policy(
    mut vertices: impl Iterator<Item = ([f64; 2], f64)>,
    closed: bool,
    plane: &Mat4,
    policy: ArcStepPolicy,
    shallow_stabilize: bool,
    mut emit: impl FnMut([f64; 2]),
) {
    let [a, b, c, d, _, _] = plane.to_affine2d();
    let Some(first) = vertices.next() else { return };
    emit(first.0);
    let mut prev = first;
    for next in vertices.chain(closed.then_some(first)) {
        visit_placed_segment(
            prev.0,
            next.0,
            prev.1,
            [a, b, c, d],
            shallow_stabilize,
            |sw, r| policy.steps(sw, r),
            &mut emit,
        );
        prev = next;
    }
}

/// Apply the object transform once per polyline, projecting directly to the output.
pub fn project_bulge_poly(
    vertices: impl ExactSizeIterator<Item = ([f64; 2], f64)>,
    closed: bool,
    elevation: f64,
    normal: Vector3,
    steps: impl Fn(f64, f64) -> usize,
    mut project: impl FnMut(Vector3) -> Option<[f64; 2]>,
) -> Vec<[f64; 2]> {
    if vertices.len() < 2 {
        return Vec::new();
    }
    let mut pts = Vec::with_capacity(vertices.len() + 8);
    let to_wcs = Mat4::from_ocs_arbitrary_axis(normal);
    visit_bulge_poly(vertices, closed, steps, |[x, y]| {
        if let Some(p) = project(to_wcs.transform_point(Vector3::new(x, y, elevation))) {
            pts.push(p);
        }
    });
    if closed && pts.len() > 2 && pts.first() == pts.last() {
        pts.pop();
    }
    pts
}

pub fn viewport_bulge_poly(
    vertices: impl ExactSizeIterator<Item = ([f64; 2], f64)>,
    closed: bool,
    elevation: f64,
    normal: Vector3,
) -> Vec<[f64; 2]> {
    project_bulge_poly(vertices, closed, elevation, normal, viewport_steps, |p| {
        (p.x.is_finite() && p.y.is_finite()).then_some([p.x, p.y])
    })
}

pub fn tessellate_ocs_bulge_poly(
    verts: &[([f64; 2], f64)],
    closed: bool,
    elevation: f64,
    normal: Vector3,
) -> Vec<[f64; 2]> {
    viewport_bulge_poly(verts.iter().copied(), closed, elevation, normal)
}
