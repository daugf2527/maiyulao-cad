//! Kernel 2D polygon Boolean overlay primitives backed by `i_overlay`.
//!
//! Encapsulates single-threaded `i_overlay` solver configuration and safe local-origin
//! coordinate translation inside `scene_ir`, so domain modules never import `i_overlay`
//! directly.

use crate::CadError;
use i_overlay::core::fill_rule::FillRule;
use i_overlay::core::overlay_rule::OverlayRule;
use i_overlay::float::overlay::{FloatOverlay, OverlayOptions};
use i_overlay::mesh::float::style::{LineJoin, OutlineStyle};

use super::{contour_signed_area, SINGLE_THREAD_OVERLAY_SOLVER};

/// Safe coordinate magnitude ceiling before invoking `i_overlay` integer adapters.
const MAX_OVERLAY_ABS_COORD: f64 = 1e12;

/// Extraction options for every solver whose shapes become [`OverlayPolygon`]s
/// (exterior + holes) or HATCH parity rings.
///
/// The default extractor may close a hole that touches its shell at one vertex into the
/// shell itself, emitting one self-touching exterior and no hole (#1230). OGC Simple
/// Features (06-103r4 §6.1.11.1) rejects such a ring, and so do `geo::Validation` and every
/// downstream consumer of `polygons`. `ogc` extraction emits the same region as a simple
/// shell plus a hole tangent to it, or as separate shells when the touch disconnects the
/// interior; area, perimeter and the fill under either rule are unchanged.
fn polygon_output_options<I: i_overlay::core::integer::OverlayInt>() -> OverlayOptions<f64, I> {
    OverlayOptions::ogc()
}

/// Supported 2D polygon Boolean operations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PolygonBoolOp {
    Union,
    Difference,
    Intersection,
    Xor,
}

/// Join corner style for closed-polygon offsetting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OffsetJoinStyle {
    Miter,
    Round,
    Bevel,
}

/// Options for closed-polygon offsetting via `i_overlay 9.4`.
#[derive(Debug, Clone, Copy)]
pub struct PolygonOffsetOptions {
    pub join: OffsetJoinStyle,
    /// Classic miter ratio limit (`>= 1.0`, default `10.0`).
    pub miter_limit: f64,
    /// Maximum arc step angle in radians for `Round` joins (default `PI / 16`).
    pub round_step_rad: f64,
}

impl Default for PolygonOffsetOptions {
    fn default() -> Self {
        Self {
            join: OffsetJoinStyle::Miter,
            miter_limit: 10.0,
            round_step_rad: std::f64::consts::PI / 16.0,
        }
    }
}

/// One 2D polygon with an oriented CCW exterior ring and zero or more CW hole rings.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct OverlayPolygon {
    #[serde(rename = "points")]
    pub exterior: Vec<[f64; 2]>,
    pub holes: Vec<Vec<[f64; 2]>>,
}

/// Result of offsetting a closed polygon via `i_overlay 9.4`.
#[derive(Debug, Clone)]
pub struct OffsetContoursResult {
    /// Resulting closed contours (CCW exterior rings and any CW interior holes).
    pub contours: Vec<Vec<[f64; 2]>>,
    /// Resulting polygons grouped into exterior + holes.
    pub polygons: Vec<OverlayPolygon>,
    /// Total net positive area in CAD drawing units squared.
    pub area: f64,
}

/// Result of a 2D polygon Boolean operation via `i_overlay 9.4`.
#[derive(Debug, Clone)]
pub struct BooleanPolygonsResult {
    /// Resulting polygons (each has CCW `exterior` and CW `holes`).
    pub polygons: Vec<OverlayPolygon>,
    /// Total net positive area in CAD drawing units squared.
    pub area: f64,
    /// Total closed perimeter across all exterior and hole rings in CAD drawing units.
    pub perimeter: f64,
}

fn overlay_polygons_perimeter(polys: &[OverlayPolygon]) -> f64 {
    polys
        .iter()
        .map(|p| {
            let ext = super::polyline_perimeter(&p.exterior, true);
            let holes: f64 = p
                .holes
                .iter()
                .map(|h| super::polyline_perimeter(h, true))
                .sum();
            ext + holes
        })
        .sum()
}

fn overlay_polygons_area(polys: &[OverlayPolygon]) -> f64 {
    polys
        .iter()
        .map(|polygon| {
            let exterior = contour_signed_area(&polygon.exterior).abs();
            let holes = polygon
                .holes
                .iter()
                .map(|hole| contour_signed_area(hole).abs())
                .sum::<f64>();
            (exterior - holes).max(0.0)
        })
        .sum()
}

/// Outcome of a 2D polygon Boolean difference `subject \ (⋃ clips)`.
#[derive(Debug, Clone)]
pub struct DifferenceOutcome {
    /// Total net positive area of all resulting shapes in CAD drawing units².
    pub net_area: f64,
    /// Largest resulting shape (`rings[0]` outer ring + `rings[1..]` holes)
    /// expressed in world coordinates (re-translated by `+origin` after local-frame overlay).
    pub largest_shell: Option<Vec<Vec<[f64; 2]>>>,
}

#[inline]
fn ring_is_finite(ring: &[[f64; 2]]) -> bool {
    ring.len() >= 3
        && ring
            .iter()
            .all(|p| p[0].is_finite() && p[1].is_finite())
}

/// Compute `subject \ (⋃ clips)` via single-threaded `i_overlay::FloatOverlay` in a
/// local frame shifted by `-origin`, returning all net components in descending area order
/// (re-translated back to world coordinates).
///
/// Both `subj_ccw` and `clips` are automatically oriented CCW in the local frame before
/// running `OverlayRule::Difference` under `FillRule::NonZero`.
pub fn polygon_difference_components(
    subj_ccw: &[[f64; 2]],
    clips: &[&[[f64; 2]]],
    origin: [f64; 2],
) -> BooleanPolygonsResult {
    difference_in_local_frame(subj_ccw, origin, |[ox, oy]| {
        clips
            .iter()
            .filter(|c| ring_is_finite(c))
            .map(|c| {
                let mut v: Vec<[f64; 2]> = c.iter().map(|p| [p[0] - ox, p[1] - oy]).collect();
                if contour_signed_area(&v) < 0.0 {
                    v.reverse();
                }
                v
            })
            .collect()
    })
}

/// Compute `subject \ (⋃ clips)` where each clip removes exactly the region that its ring,
/// filled on its own, paints under `clip_rule`.
///
/// The rules differ only where a ring overlaps itself: the core of a pentagram, or a
/// rectangle traced twice, has winding number 2 and stays unpainted under `EvenOdd`. Each
/// clip is therefore resolved alone before the union, so clips never cancel one another.
/// For a simple ring both rules paint its interior and the result equals
/// [`polygon_difference_components`].
pub fn polygon_difference_painted_components(
    subj_ccw: &[[f64; 2]],
    clips: &[&[[f64; 2]]],
    clip_rule: PathFillRule,
    origin: [f64; 2],
) -> BooleanPolygonsResult {
    difference_in_local_frame(subj_ccw, origin, |[ox, oy]| {
        clips
            .iter()
            .filter(|c| ring_is_finite(c))
            .flat_map(|c| {
                let local = c.iter().map(|p| [p[0] - ox, p[1] - oy]).collect();
                painted_material_rings(local, clip_rule)
            })
            .collect()
    })
}

/// CCW shells and CW holes of the region `ring` paints alone under `rule`. Their winding is
/// 1 on that region and 0 elsewhere, so a `NonZero` sum over several clips is their union.
fn painted_material_rings(mut ring: Vec<[f64; 2]>, rule: PathFillRule) -> Vec<Vec<[f64; 2]>> {
    if ring.len() <= FILL_RULE_EXACT_SCAN_MAX_EDGES && !ring_self_touches(&ring) {
        if contour_signed_area(&ring) < 0.0 {
            ring.reverse();
        }
        return vec![ring];
    }
    // A ring that cannot be snapped onto the overlay grid removes nothing.
    if validate_ring_coords(&ring, "clip ring").is_err() {
        return Vec::new();
    }
    // `i32` in the origin-shifted local frame: see `polygon_difference_components`.
    let mut overlay = FloatOverlay::<[f64; 2], i32>::new_empty(
        polygon_output_options(),
        SINGLE_THREAD_OVERLAY_SOLVER,
        0,
    );
    let subj = vec![ring];
    overlay.reinit_with_subj(&subj);
    overlay
        .overlay(OverlayRule::Subject, overlay_fill_rule(rule))
        .into_iter()
        .flatten()
        .collect()
}

/// Shared tail of the difference entry points. `local_clips` receives `origin` and returns
/// the clip rings already shifted into the local frame, wound so `NonZero` reads them.
fn difference_in_local_frame(
    subj_ccw: &[[f64; 2]],
    origin: [f64; 2],
    local_clips: impl FnOnce([f64; 2]) -> Vec<Vec<[f64; 2]>>,
) -> BooleanPolygonsResult {
    if !origin[0].is_finite() || !origin[1].is_finite() || !ring_is_finite(subj_ccw) {
        return BooleanPolygonsResult { polygons: Vec::new(), area: 0., perimeter: 0. };
    }
    let [ox, oy] = origin;
    let mut subj_local: Vec<[f64; 2]> = subj_ccw
        .iter()
        .map(|p| [p[0] - ox, p[1] - oy])
        .collect();
    if contour_signed_area(&subj_local) < 0.0 {
        subj_local.reverse();
    }
    let subj_area = contour_signed_area(&subj_local).abs();
    if !(subj_area > 0.0 && subj_area.is_finite()) {
        return BooleanPolygonsResult { polygons: Vec::new(), area: 0., perimeter: 0. };
    }

    let raw_clips = local_clips(origin);
    if raw_clips.is_empty() {
        let world_subj: Vec<[f64; 2]> = subj_local
            .into_iter()
            .map(|p| [p[0] + ox, p[1] + oy])
            .collect();
        return BooleanPolygonsResult {
            area: subj_area,
            perimeter: super::polyline_perimeter(&world_subj, true),
            polygons: vec![OverlayPolygon { exterior: world_subj, holes: Vec::new() }],
        };
    }

    let subj: Vec<Vec<[f64; 2]>> = vec![subj_local];
    // Use `i_overlay`'s default `i32` engine in the origin-shifted local frame:
    // on `i64`, `FloatPointAdapter::with_iter_conservative` scales local spans up
    // past `f64`'s 53-bit mantissa and can enter an unbounded snap-rounding loop on
    // clusters of nearly-collinear slightly-skewed overlapping clips (real CAD walls).
    // `i32` preserves 28+ bits of relative precision across the local bbox (~60 nm on
    // a 16.5 m room) while converging in milliseconds.
    let mut overlay = FloatOverlay::<[f64; 2], i32>::new_empty(
        polygon_output_options(),
        SINGLE_THREAD_OVERLAY_SOLVER,
        0,
    );
    overlay.reinit_with_subj_and_clip(&subj, &raw_clips);
    let shapes = overlay.overlay(OverlayRule::Difference, FillRule::NonZero);

    let (polygons, area) = shapes_to_overlay_polygons(shapes, origin);
    let perimeter = overlay_polygons_perimeter(&polygons);
    BooleanPolygonsResult { polygons, area, perimeter }
}

/// Compatibility view for callers that only need a representative interior point.
pub fn polygon_difference_net_and_largest_shell(
    subj_ccw: &[[f64; 2]],
    clips: &[&[[f64; 2]]],
    origin: [f64; 2],
) -> DifferenceOutcome {
    let result = polygon_difference_components(subj_ccw, clips, origin);
    DifferenceOutcome {
        net_area: result.area,
        largest_shell: result.polygons.into_iter().next().map(|polygon| {
            std::iter::once(polygon.exterior).chain(polygon.holes).collect()
        }),
    }
}

/// Outcome of a 2D polygon Boolean intersection `subject ∩ clip`.
#[derive(Debug, Clone, Default)]
pub struct IntersectionOutcome {
    /// Total net positive area of all resulting shapes in CAD drawing units².
    pub net_area: f64,
    /// Every resulting shape (`rings[0]` CCW outer ring + `rings[1..]` holes) in world
    /// coordinates (re-translated by `+origin` after the local-frame overlay).
    pub shapes: Vec<Vec<Vec<[f64; 2]>>>,
}

/// Compute `subject ∩ clip` with the same single-threaded `i32` `FloatOverlay` in a local
/// frame shifted by `-origin` as [`polygon_difference_net_and_largest_shell`], so clipping a
/// column outline to a room ring shares the difference pass's precision and convergence
/// guarantees on real (near-collinear, far-from-origin) CAD rings.
pub fn polygon_intersection_shapes(
    subj: &[[f64; 2]],
    clip: &[[f64; 2]],
    origin: [f64; 2],
) -> IntersectionOutcome {
    if !origin[0].is_finite()
        || !origin[1].is_finite()
        || !ring_is_finite(subj)
        || !ring_is_finite(clip)
    {
        return IntersectionOutcome::default();
    }
    let [ox, oy] = origin;
    let to_local_ccw = |ring: &[[f64; 2]]| -> Vec<[f64; 2]> {
        let mut v: Vec<[f64; 2]> = ring.iter().map(|p| [p[0] - ox, p[1] - oy]).collect();
        if contour_signed_area(&v) < 0.0 {
            v.reverse();
        }
        v
    };
    let subj_local = to_local_ccw(subj);
    let clip_local = to_local_ccw(clip);
    let positive = |r: &[[f64; 2]]| {
        let a = contour_signed_area(r).abs();
        a > 0.0 && a.is_finite()
    };
    if !positive(&subj_local) || !positive(&clip_local) {
        return IntersectionOutcome::default();
    }
    let mut overlay = FloatOverlay::<[f64; 2], i32>::new_empty(
        polygon_output_options(),
        SINGLE_THREAD_OVERLAY_SOLVER,
        0,
    );
    overlay.reinit_with_subj_and_clip(&subj_local, &clip_local);
    let mut net_area = 0.0_f64;
    let mut shapes: Vec<Vec<Vec<[f64; 2]>>> = Vec::new();
    for sh in overlay.overlay(OverlayRule::Intersect, FillRule::NonZero) {
        if sh.is_empty() || sh[0].len() < 3 {
            continue;
        }
        let a = cad_kernel::geom2d::shape_net_area(&sh);
        if !(a > 0.0) {
            continue;
        }
        net_area += a;
        shapes.push(
            sh.into_iter()
                .map(|ring| ring.into_iter().map(|p| [p[0] + ox, p[1] + oy]).collect())
                .collect(),
        );
    }
    IntersectionOutcome { net_area, shapes }
}

fn validate_ring_coords(ring: &[[f64; 2]], label: &str) -> Result<(), CadError> {
    for (idx, p) in ring.iter().enumerate() {
        if !p[0].is_finite()
            || !p[1].is_finite()
            || p[0].abs() > MAX_OVERLAY_ABS_COORD
            || p[1].abs() > MAX_OVERLAY_ABS_COORD
        {
            return Err(CadError::invalid_point(format!(
                "{label}[{idx}] must be finite and within +/-{MAX_OVERLAY_ABS_COORD:.0e}"
            )));
        }
    }
    Ok(())
}

fn bbox_center_of_points<'a>(pts: impl Iterator<Item = &'a [f64; 2]>) -> Option<([f64; 2], f64)> {
    let mut min_x = f64::INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    let mut any = false;
    for &[x, y] in pts {
        any = true;
        min_x = min_x.min(x);
        min_y = min_y.min(y);
        max_x = max_x.max(x);
        max_y = max_y.max(y);
    }
    if !any {
        return None;
    }
    let origin = [0.5 * (min_x + max_x), 0.5 * (min_y + max_y)];
    let diag = (max_x - min_x).hypot(max_y - min_y);
    Some((origin, diag))
}

fn clean_local_ccw_ring(ring: &[[f64; 2]], origin: [f64; 2], eps: f64) -> Vec<[f64; 2]> {
    let [ox, oy] = origin;
    let mut local: Vec<[f64; 2]> = Vec::with_capacity(ring.len());
    for &[x, y] in ring {
        let lp = [x - ox, y - oy];
        if let Some(prev) = local.last() {
            if (lp[0] - prev[0]).hypot(lp[1] - prev[1]) <= eps {
                continue;
            }
        }
        local.push(lp);
    }
    while local.len() >= 2 {
        let first = local[0];
        let Some(last) = local.last().copied() else {
            break;
        };
        if (first[0] - last[0]).hypot(first[1] - last[1]) <= eps {
            local.pop();
        } else {
            break;
        }
    }
    if local.len() < 3 {
        return Vec::new();
    }
    if contour_signed_area(&local) < 0.0 {
        local.reverse();
    }
    local
}

fn shapes_to_overlay_polygons(
    shapes: Vec<Vec<Vec<[f64; 2]>>>,
    origin: [f64; 2],
) -> (Vec<OverlayPolygon>, f64) {
    let [ox, oy] = origin;
    let mut scored: Vec<(f64, OverlayPolygon)> = Vec::with_capacity(shapes.len());
    for shape in shapes {
        let Some(first_ring) = shape.first() else {
            continue;
        };
        if first_ring.len() < 3 {
            continue;
        }
        let net_pos = cad_kernel::geom2d::shape_net_area(&shape);
        if net_pos <= 0.0 || !net_pos.is_finite() {
            continue;
        }
        let mut ext: Vec<[f64; 2]> = first_ring.iter().map(|p| [p[0] + ox, p[1] + oy]).collect();
        if contour_signed_area(first_ring) < 0.0 {
            ext.reverse();
        }
        let mut holes: Vec<Vec<[f64; 2]>> = Vec::with_capacity(shape.len().saturating_sub(1));
        for hole in &shape[1..] {
            if hole.len() < 3 {
                continue;
            }
            let mut h: Vec<[f64; 2]> = hole.iter().map(|p| [p[0] + ox, p[1] + oy]).collect();
            if contour_signed_area(hole) > 0.0 {
                h.reverse();
            }
            holes.push(h);
        }
        scored.push((net_pos, OverlayPolygon { exterior: ext, holes }));
    }
    scored.sort_by(|a, b| b.0.total_cmp(&a.0));
    let polygons: Vec<OverlayPolygon> = scored.into_iter().map(|(_, p)| p).collect();
    let total_area = overlay_polygons_area(&polygons);
    (polygons, total_area)
}

fn build_outline_style(delta: f64, opts: &PolygonOffsetOptions) -> OutlineStyle<f64> {
    let join = match opts.join {
        OffsetJoinStyle::Bevel => LineJoin::Bevel,
        OffsetJoinStyle::Round => LineJoin::Round(
            opts.round_step_rad
                .clamp(0.02 * std::f64::consts::PI, 0.25 * std::f64::consts::PI),
        ),
        OffsetJoinStyle::Miter => {
            let ml = if opts.miter_limit.is_finite() {
                opts.miter_limit.max(1.0)
            } else {
                10.0
            };
            let min_angle = (2.0 * (1.0 / ml).asin()).clamp(0.05, 0.95 * std::f64::consts::PI);
            LineJoin::Miter(min_angle)
        }
    };
    OutlineStyle::new(delta).line_join(join)
}

/// Offset a closed 2D polygon using `i_overlay 9.4` (`i64` integer-snap engine) in a
/// local-origin coordinate frame.
///
/// Handles concave polygons, self-intersecting inputs, negative inset splitting into
/// multiple disconnected islands, and complete collapse to an empty contour list.
pub fn offset_closed_polygon_i_overlay(
    ring: &[[f64; 2]],
    delta: f64,
    opts: &PolygonOffsetOptions,
) -> Result<OffsetContoursResult, CadError> {
    if ring.len() < 3 {
        return Err(CadError::invalid_args(
            "offset_closed_polygon requires at least 3 vertices",
        ));
    }
    if !delta.is_finite() || delta.abs() > MAX_OVERLAY_ABS_COORD * 0.1 {
        return Err(CadError::invalid_args(
            "offset delta must be finite and within safe geometric bounds",
        ));
    }
    validate_ring_coords(ring, "ring")?;

    let Some((origin, diag)) = bbox_center_of_points(ring.iter()) else {
        return Ok(OffsetContoursResult {
            contours: Vec::new(),
            polygons: Vec::new(),
            area: 0.0,
        });
    };
    let eps = (diag * 1e-11).max(1e-12);
    let local = clean_local_ccw_ring(ring, origin, eps);
    if local.len() < 3 {
        return Ok(OffsetContoursResult {
            contours: Vec::new(),
            polygons: Vec::new(),
            area: 0.0,
        });
    }

    // Normalize & remove input self-intersections via i_overlay before offsetting.
    let mut clean_overlay = FloatOverlay::<[f64; 2], i64>::new_empty(
        polygon_output_options(),
        SINGLE_THREAD_OVERLAY_SOLVER,
        0,
    );
    let subj = vec![local];
    clean_overlay.reinit_with_subj(&subj);
    let cleaned_shapes = clean_overlay.overlay(OverlayRule::Subject, FillRule::NonZero);
    if cleaned_shapes.is_empty() {
        return Ok(OffsetContoursResult {
            contours: Vec::new(),
            polygons: Vec::new(),
            area: 0.0,
        });
    }

    let result_shapes = if delta.abs() <= eps {
        cleaned_shapes
    } else {
        let style = build_outline_style(delta, opts);
        let mut out_overlay = FloatOverlay::<[f64; 2], i64>::new_empty(
            polygon_output_options(),
            SINGLE_THREAD_OVERLAY_SOLVER,
            0,
        );
        out_overlay.outline(&cleaned_shapes, &style)
    };

    let (polygons, area) = shapes_to_overlay_polygons(result_shapes, origin);
    let mut contours = Vec::with_capacity(polygons.len());
    for poly in &polygons {
        contours.push(poly.exterior.clone());
        for hole in &poly.holes {
            contours.push(hole.clone());
        }
    }
    Ok(OffsetContoursResult {
        contours,
        polygons,
        area,
    })
}

/// Resolve one hatch before combining it with other Boolean inputs. Keep the
/// solver's grouping of shells and holes when restoring each local origin.
pub fn hatch_fill_polygons(
    rings: Vec<std::borrow::Cow<'_, [[f64; 2]]>>,
    style: acadrust::entities::HatchStyleType,
) -> Result<Vec<OverlayPolygon>, CadError> {
    for ring in &rings {
        validate_ring_coords(ring, "hatch ring")?;
    }
    let mut polygons = Vec::new();
    super::solve_components(rings, style, |bb, shapes| {
        let (group, _) = shapes_to_overlay_polygons(shapes, [bb[0], bb[1]]);
        polygons.extend(group);
    });
    Ok(polygons)
}

/// Run a 2D polygon Boolean operation (`Union`, `Difference`, `Intersection`, `Xor`) via
/// `i_overlay 9.4` (`i64` integer-snap engine) in a shared local-origin coordinate frame.
pub fn boolean_polygons_i_overlay(
    op: PolygonBoolOp,
    subjects: &[OverlayPolygon],
    clips: &[OverlayPolygon],
) -> Result<BooleanPolygonsResult, CadError> {
    for (i, p) in subjects.iter().enumerate() {
        validate_ring_coords(&p.exterior, &format!("subject[{i}].exterior"))?;
        for (h_idx, h) in p.holes.iter().enumerate() {
            validate_ring_coords(h, &format!("subject[{i}].holes[{h_idx}]"))?;
        }
    }
    for (i, p) in clips.iter().enumerate() {
        validate_ring_coords(&p.exterior, &format!("clip[{i}].exterior"))?;
        for (h_idx, h) in p.holes.iter().enumerate() {
            validate_ring_coords(h, &format!("clip[{i}].holes[{h_idx}]"))?;
        }
    }

    let all_pts = subjects
        .iter()
        .chain(clips.iter())
        .flat_map(|p| {
            p.exterior
                .iter()
                .chain(p.holes.iter().flat_map(|h| h.iter()))
        });
    let Some((origin, diag)) = bbox_center_of_points(all_pts) else {
        return Ok(BooleanPolygonsResult {
            polygons: Vec::new(),
            area: 0.0,
            perimeter: 0.0,
        });
    };
    let eps = (diag * 1e-11).max(1e-12);

    let subj_rings = material_rings(subjects, origin, eps)?;
    let clip_rings = material_rings(clips, origin, eps)?;
    let empty = match op {
        PolygonBoolOp::Intersection => subj_rings.is_empty() || clip_rings.is_empty(),
        PolygonBoolOp::Difference => subj_rings.is_empty(),
        PolygonBoolOp::Union | PolygonBoolOp::Xor => subj_rings.is_empty() && clip_rings.is_empty(),
    };
    if empty {
        return Ok(BooleanPolygonsResult {
            polygons: Vec::new(),
            area: 0.0,
            perimeter: 0.0,
        });
    }

    let rule = match op {
        PolygonBoolOp::Union => OverlayRule::Union,
        PolygonBoolOp::Difference => OverlayRule::Difference,
        PolygonBoolOp::Intersection => OverlayRule::Intersect,
        PolygonBoolOp::Xor => OverlayRule::Xor,
    };
    let mut overlay = FloatOverlay::<[f64; 2], i64>::new_empty(
        polygon_output_options(),
        SINGLE_THREAD_OVERLAY_SOLVER,
        0,
    );
    overlay.reinit_with_subj_and_clip(&subj_rings, &clip_rings);
    let shapes = overlay.overlay(rule, FillRule::NonZero);
    let (polygons, area) = shapes_to_overlay_polygons(shapes, origin);
    let perimeter = overlay_polygons_perimeter(&polygons);
    Ok(BooleanPolygonsResult {
        polygons,
        area,
        perimeter,
    })
}

/// Resolve each exterior against the union of its own holes. Flattening raw
/// holes first lets negative winding become material or cancel a sibling.
fn material_rings(
    polygons: &[OverlayPolygon],
    origin: [f64; 2],
    eps: f64,
) -> Result<Vec<Vec<[f64; 2]>>, CadError> {
    let mut rings = Vec::with_capacity(polygons.len());
    for polygon in polygons {
        let exterior = clean_local_ccw_ring(&polygon.exterior, origin, eps);
        if exterior.is_empty() {
            continue;
        }
        let holes: Vec<_> = polygon.holes.iter()
            .map(|h| clean_local_ccw_ring(h, origin, eps))
            .filter(|h| !h.is_empty())
            .collect();
        if holes.is_empty() {
            rings.push(exterior);
            continue;
        }
        // All clips wind alike. Difference emits CCW shells and CW holes,
        // including every component when a cut splits the exterior.
        // Keep the grid within the existing cleanup tolerance. A full
        // i64 grid can stall on near-collinear clips, while i32 loses thin cuts.
        let scale = 2_f64.powf(-eps.log2().floor());
        let mut overlay = FloatOverlay::<[f64; 2], i64>::from_subj_and_clip_fixed_scale_custom(
            &exterior, &holes, polygon_output_options(), SINGLE_THREAD_OVERLAY_SOLVER, scale,
        ).map_err(|e| CadError::runtime(format!("Cannot scale polygon holes: {e:?}")))?;
        let shapes = overlay.overlay(OverlayRule::Difference, FillRule::NonZero);
        rings.extend(shapes.into_iter().flatten());
    }
    Ok(rings)
}

/// PDF path-painting fill rule (ISO 32000-2:2020 §8.5.3.3).
///
/// `NonZero` is selected by `f`/`F`/`B`/`b`/`W`; `EvenOdd` by `f*`/`B*`/`b*`/`W*`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PathFillRule {
    NonZero,
    EvenOdd,
}

fn overlay_fill_rule(rule: PathFillRule) -> FillRule {
    match rule {
        PathFillRule::NonZero => FillRule::NonZero,
        PathFillRule::EvenOdd => FillRule::EvenOdd,
    }
}

/// Above this many ring edges the exact `O(E²)` parity-equivalence scan is skipped and the
/// rings always go through the `O(E log E)` sweep of `i_overlay`.
const FILL_RULE_EXACT_SCAN_MAX_EDGES: usize = 4096;

/// Convert oriented closed rings painted under `rule` into rings whose **even-odd parity**
/// region is exactly the painted region, so a DWG `HATCH` with `HatchStyleType::Normal`
/// (odd-parity island detection) reproduces what a conforming PDF renderer paints.
///
/// Ring orientation is semantic under `NonZero` (two same-direction nested rings have winding
/// number 2 in the inner ring and must stay filled), so input orientation is never normalized
/// before the overlay. When the parity reading of the input already equals `rule` (a single
/// simple ring, disjoint simple rings, or properly nested simple rings whose orientation
/// alternates with depth under `NonZero`) the rings are returned unchanged. Otherwise the
/// region is resolved by `i_overlay` (`OverlayRule::Subject` under the matching `FillRule`) and
/// returned as non-overlapping polygons: each CCW exterior followed by its CW holes.
pub fn resolve_fill_rule_rings(
    rings: Vec<Vec<[f64; 2]>>,
    rule: PathFillRule,
) -> Vec<Vec<[f64; 2]>> {
    if !fill_rule_resolution_required(&rings, rule) {
        return rings;
    }
    if rings
        .iter()
        .any(|r| validate_ring_coords(r, "ring").is_err())
    {
        // Non-finite or out-of-range coordinates cannot be snapped onto the overlay grid;
        // callers only pass finite page-space rings, so this keeps the input verbatim.
        return rings;
    }
    let Some((polygons, _)) = overlay_fill_rule_polygons(&rings, rule) else {
        return rings;
    };
    let mut out = Vec::with_capacity(polygons.iter().map(|p| 1 + p.holes.len()).sum());
    for poly in polygons {
        out.push(poly.exterior);
        out.extend(poly.holes);
    }
    out
}

/// Resolve finite closed `rings` painted under `rule` with `i_overlay` (`OverlayRule::Subject`)
/// into non-overlapping polygons and their net area, in the rings' own origin-shifted frame.
/// `None` when a coordinate cannot be snapped onto the overlay grid.
fn overlay_fill_rule_polygons(
    rings: &[Vec<[f64; 2]>],
    rule: PathFillRule,
) -> Option<(Vec<OverlayPolygon>, f64)> {
    if rings.iter().any(|r| validate_ring_coords(r, "ring").is_err()) {
        return None;
    }
    let (origin, _) = bbox_center_of_points(rings.iter().flatten())?;
    let [ox, oy] = origin;
    let local: Vec<Vec<[f64; 2]>> = rings
        .iter()
        .filter(|r| r.len() >= 3)
        .map(|r| r.iter().map(|p| [p[0] - ox, p[1] - oy]).collect())
        .collect();
    // `i32` in the origin-shifted local frame: see `polygon_difference_net_and_largest_shell`.
    let mut overlay = FloatOverlay::<[f64; 2], i32>::new_empty(
        polygon_output_options(),
        SINGLE_THREAD_OVERLAY_SOLVER,
        0,
    );
    overlay.reinit_with_subj(&local);
    let shapes = overlay.overlay(OverlayRule::Subject, overlay_fill_rule(rule));
    Some(shapes_to_overlay_polygons(shapes, origin))
}

/// Shared 2D length and net area of the canonical geometry of a **fill** painted under `rule`,
/// measured as the region both painters fill from [`cad_kernel::canonical_fill_rings`].
///
/// Only call this for geometry that is painted as a fill (a `FilledContours` primitive, with its
/// own rule). A closed stroke polyline or a wipeout also projects to `Polygons`, but it is not a
/// fill: it keeps [`cad_kernel::canonical_geometry_metrics`], the `|signed area|` SceneIR
/// measures, and must not be routed here (#1156 review).
///
/// [`cad_kernel::canonical_geometry_metrics`] measures polygons as shell minus holes, which is
/// exact while every ring is simple, the rings are nested or disjoint, and (under `NonZero`)
/// nested rings alternate orientation. Once a ring crosses or touches itself (a bow tie or a
/// figure eight, #1156) or another ring of the same fill (#1030), or same-direction nested rings
/// raise the winding number under `NonZero`, that formula no longer describes the painted
/// region, so the area is resolved by `i_overlay` under the painter's own `rule` over every
/// drawable ring instead. Fills whose rings cannot be snapped onto the overlay grid keep the
/// kernel metrics unchanged, and so does geometry that is not `Polygons`.
pub fn canonical_fill_metrics_checked(
    geometry: &cad_kernel::CanonicalGeometry,
    rule: PathFillRule,
) -> (f64, f64, bool) {
    let (length, area) = cad_kernel::canonical_geometry_metrics(geometry);
    if !matches!(geometry, cad_kernel::CanonicalGeometry::Polygons { .. }) {
        return (length, area, false);
    }
    let rings: Vec<Vec<[f64; 2]>> = cad_kernel::canonical_fill_rings(geometry)
        .into_iter()
        .filter(|ring| ring.len() >= 3 && ring.iter().all(|p| p[0].is_finite() && p[1].is_finite()))
        .collect();
    // `fill_rule_resolution_required` skips a lone ring under even-odd, where the painted region
    // equals the parity reading of the ring itself, but shell minus holes still nets the lobes of
    // a self-crossing ring; under `NonZero` it also flags same-direction nesting.
    let kernel_differs = rings.iter().any(|ring| ring_self_touches(ring))
        || fill_rule_resolution_required(&rings, rule);
    if !kernel_differs {
        return (length, area, false);
    }
    match overlay_fill_rule_polygons(&rings, rule) {
        Some((_, net)) => (length, net, false),
        None => (length, area, true),
    }
}

pub fn canonical_fill_metrics(geometry: &cad_kernel::CanonicalGeometry, rule: PathFillRule) -> (f64, f64) {
    let (length, area, _) = canonical_fill_metrics_checked(geometry, rule);
    (length, area)
}

/// True when the even-odd parity reading of `rings` may differ from `rule`.
fn fill_rule_resolution_required(rings: &[Vec<[f64; 2]>], rule: PathFillRule) -> bool {
    if rings.is_empty() || (rings.len() == 1 && rule == PathFillRule::EvenOdd) {
        return false;
    }
    if rings.iter().map(Vec::len).sum::<usize>() > FILL_RULE_EXACT_SCAN_MAX_EDGES {
        return true;
    }
    let boxes: Vec<[f64; 4]> = rings.iter().map(|r| ring_bbox(r)).collect();
    for (i, ring) in rings.iter().enumerate() {
        if ring_self_touches(ring) {
            return true;
        }
        for j in (i + 1)..rings.len() {
            if bboxes_overlap(boxes[i], boxes[j]) && rings_touch(ring, &rings[j]) {
                return true;
            }
        }
    }
    // Pairwise boundary-disjoint simple rings form a nesting forest: parity equals even-odd,
    // and equals non-zero iff every ring winds opposite to its immediate container.
    rule == PathFillRule::NonZero && !nested_orientation_alternates(rings, &boxes)
}

fn ring_bbox(ring: &[[f64; 2]]) -> [f64; 4] {
    ring.iter().fold(
        [f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY],
        |b, p| [b[0].min(p[0]), b[1].min(p[1]), b[2].max(p[0]), b[3].max(p[1])],
    )
}

fn bboxes_overlap(a: [f64; 4], b: [f64; 4]) -> bool {
    a[0] <= b[2] && b[0] <= a[2] && a[1] <= b[3] && b[1] <= a[3]
}

fn bbox_contains(outer: [f64; 4], inner: [f64; 4]) -> bool {
    outer[0] <= inner[0] && outer[1] <= inner[1] && inner[2] <= outer[2] && inner[3] <= outer[3]
}

#[inline]
fn orient2d(a: [f64; 2], b: [f64; 2], c: [f64; 2]) -> f64 {
    (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0])
}

#[inline]
fn within_segment_box(a: [f64; 2], b: [f64; 2], p: [f64; 2]) -> bool {
    a[0].min(b[0]) <= p[0] && p[0] <= a[0].max(b[0]) && a[1].min(b[1]) <= p[1] && p[1] <= a[1].max(b[1])
}

/// Closed-segment intersection test (proper crossings and every kind of touching).
fn segments_touch(a: [f64; 2], b: [f64; 2], c: [f64; 2], d: [f64; 2]) -> bool {
    let (o1, o2) = (orient2d(a, b, c), orient2d(a, b, d));
    let (o3, o4) = (orient2d(c, d, a), orient2d(c, d, b));
    if o1 * o2 < 0.0 && o3 * o4 < 0.0 {
        return true;
    }
    (o1 == 0.0 && within_segment_box(a, b, c))
        || (o2 == 0.0 && within_segment_box(a, b, d))
        || (o3 == 0.0 && within_segment_box(c, d, a))
        || (o4 == 0.0 && within_segment_box(c, d, b))
}

fn ring_edges(ring: &[[f64; 2]]) -> impl Iterator<Item = ([f64; 2], [f64; 2])> + '_ {
    (0..ring.len()).map(move |i| (ring[i], ring[(i + 1) % ring.len()]))
}

/// True when two non-adjacent edges of one closed ring touch or cross.
/// Uses an x-sorted AABB sweep so simple high-vertex rings avoid `O(E²)` pairwise scans.
fn ring_self_touches(ring: &[[f64; 2]]) -> bool {
    let n = ring.len();
    if n < 4 {
        return false;
    }
    let mut edges: Vec<(usize, f64, f64, f64, f64)> = (0..n)
        .map(|i| {
            let (a, b) = (ring[i], ring[(i + 1) % n]);
            (i, a[0].min(b[0]), a[0].max(b[0]), a[1].min(b[1]), a[1].max(b[1]))
        })
        .collect();
    edges.sort_unstable_by(|u, v| u.1.total_cmp(&v.1));
    for pos in 0..n {
        let (i, _, max_x_i, min_y_i, max_y_i) = edges[pos];
        let (a, b) = (ring[i], ring[(i + 1) % n]);
        for &(j, min_x_j, _, min_y_j, max_y_j) in &edges[(pos + 1)..] {
            if min_x_j > max_x_i {
                break;
            }
            if max_y_j < min_y_i || min_y_j > max_y_i {
                continue;
            }
            if (i + 1) % n == j || (j + 1) % n == i {
                continue;
            }
            if segments_touch(a, b, ring[j], ring[(j + 1) % n]) {
                return true;
            }
        }
    }
    false
}

fn rings_touch(a: &[[f64; 2]], b: &[[f64; 2]]) -> bool {
    ring_edges(a).any(|(p, q)| ring_edges(b).any(|(r, s)| segments_touch(p, q, r, s)))
}

/// Crossing-number point-in-ring test (the point is known not to lie on the boundary).
fn point_in_ring(p: [f64; 2], ring: &[[f64; 2]]) -> bool {
    let mut inside = false;
    for (a, b) in ring_edges(ring) {
        if (a[1] > p[1]) != (b[1] > p[1]) {
            let x = a[0] + (p[1] - a[1]) * (b[0] - a[0]) / (b[1] - a[1]);
            if p[0] < x {
                inside = !inside;
            }
        }
    }
    inside
}

/// For boundary-disjoint simple rings: every ring with a container winds opposite to its
/// immediate (smallest-area) container.
fn nested_orientation_alternates(rings: &[Vec<[f64; 2]>], boxes: &[[f64; 4]]) -> bool {
    let areas: Vec<f64> = rings.iter().map(|r| contour_signed_area(r)).collect();
    for (i, ring) in rings.iter().enumerate() {
        let Some(&probe) = ring.first() else {
            continue;
        };
        let parent = (0..rings.len())
            .filter(|&j| {
                j != i
                    && areas[j].abs() > areas[i].abs()
                    && bbox_contains(boxes[j], boxes[i])
                    && point_in_ring(probe, &rings[j])
            })
            .min_by(|&x, &y| areas[x].abs().total_cmp(&areas[y].abs()));
        if parent.is_some_and(|j| areas[j].signum() == areas[i].signum()) {
            return false;
        }
    }
    true
}

#[cfg(test)]
mod hole_tests;

#[cfg(test)]
mod canonical_fill_tests;

#[cfg(test)]
mod tests {
    use super::*;

    fn rect_ccw(x0: f64, y0: f64, w: f64, h: f64) -> Vec<[f64; 2]> {
        vec![[x0, y0], [x0 + w, y0], [x0 + w, y0 + h], [x0, y0 + h]]
    }

    fn rect_cw(x0: f64, y0: f64, w: f64, h: f64) -> Vec<[f64; 2]> {
        let mut r = rect_ccw(x0, y0, w, h);
        r.reverse();
        r
    }

    /// Even-odd (HATCH `Normal`) area of rings with integer-aligned edges, counted exactly on
    /// the half-integer lattice (no lattice point can sit on such a boundary).
    fn parity_area(rings: &[Vec<[f64; 2]>]) -> f64 {
        let b = rings.iter().fold(
            [f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY],
            |b, r| {
                let rb = ring_bbox(r);
                [b[0].min(rb[0]), b[1].min(rb[1]), b[2].max(rb[2]), b[3].max(rb[3])]
            },
        );
        let (x0, y0) = (b[0].floor() as i64, b[1].floor() as i64);
        let (x1, y1) = (b[2].ceil() as i64, b[3].ceil() as i64);
        let mut hits = 0usize;
        for y in y0..y1 {
            for x in x0..x1 {
                if parity_hit(rings, [x as f64 + 0.5, y as f64 + 0.5]) {
                    hits += 1;
                }
            }
        }
        hits as f64
    }

    fn parity_hit(rings: &[Vec<[f64; 2]>], p: [f64; 2]) -> bool {
        rings.iter().filter(|r| point_in_ring(p, r)).count() % 2 == 1
    }

    #[test]
    fn fill_rule_same_direction_nested_rings_union_under_nonzero_issue_897() {
        // `36 36 216 108 re 108 54 72 72 re f` — both rings CCW, winding 2 inside the inner one.
        for mirror in [false, true] {
            let (outer, inner) = if mirror {
                (rect_cw(36.0, 36.0, 216.0, 108.0), rect_cw(108.0, 54.0, 72.0, 72.0))
            } else {
                (rect_ccw(36.0, 36.0, 216.0, 108.0), rect_ccw(108.0, 54.0, 72.0, 72.0))
            };
            let nz = resolve_fill_rule_rings(vec![outer.clone(), inner.clone()], PathFillRule::NonZero);
            assert_eq!(nz.len(), 1, "mirror={mirror}: inner ring must be absorbed: {nz:?}");
            assert!((parity_area(&nz) - 23328.0).abs() < 1e-6, "mirror={mirror}");
            assert!(parity_hit(&nz, [144.0, 90.0]), "inner ring must stay filled");

            let eo = resolve_fill_rule_rings(vec![outer.clone(), inner.clone()], PathFillRule::EvenOdd);
            assert_eq!(eo, vec![outer, inner], "even-odd nesting is already parity-exact");
            assert!((parity_area(&eo) - (23328.0 - 5184.0)).abs() < 1e-6);
            assert!(!parity_hit(&eo, [144.0, 90.0]));
        }
    }

    #[test]
    fn fill_rule_opposite_direction_nested_rings_keep_hole_for_both_rules() {
        let outer = rect_ccw(36.0, 36.0, 216.0, 108.0);
        let inner = rect_cw(108.0, 54.0, 72.0, 72.0);
        for rule in [PathFillRule::NonZero, PathFillRule::EvenOdd] {
            let out = resolve_fill_rule_rings(vec![outer.clone(), inner.clone()], rule);
            assert_eq!(out, vec![outer.clone(), inner.clone()], "{rule:?} must keep the input verbatim");
            assert!((parity_area(&out) - 18144.0).abs() < 1e-6);
            assert!(!parity_hit(&out, [144.0, 90.0]));
            assert!(parity_hit(&out, [50.0, 50.0]));
        }
        // Three levels, alternating: island inside the hole stays filled under both rules.
        let island = rect_ccw(126.0, 72.0, 36.0, 36.0);
        let rings = vec![outer, inner, island];
        for rule in [PathFillRule::NonZero, PathFillRule::EvenOdd] {
            assert_eq!(resolve_fill_rule_rings(rings.clone(), rule), rings);
        }
    }

    #[test]
    fn fill_rule_crossing_rings_resolve_to_union_or_xor() {
        // Overlap 72 x 72 = 5184 between 144x108 and 144x72 rectangles.
        let a = rect_ccw(36.0, 36.0, 144.0, 108.0);
        let b = rect_ccw(108.0, 54.0, 144.0, 72.0);
        let nz = resolve_fill_rule_rings(vec![a.clone(), b.clone()], PathFillRule::NonZero);
        assert!((parity_area(&nz) - 20736.0).abs() < 1e-6, "union area {}", parity_area(&nz));
        assert!(parity_hit(&nz, [144.0, 90.0]));
        let eo = resolve_fill_rule_rings(vec![a.clone(), b.clone()], PathFillRule::EvenOdd);
        assert!((parity_area(&eo) - 15552.0).abs() < 1e-6, "xor area {}", parity_area(&eo));
        assert!(!parity_hit(&eo, [144.0, 90.0]));
        assert!(parity_hit(&eo, [50.0, 50.0]) && parity_hit(&eo, [240.0, 90.0]));
        // Opposite directions: winding 0 in the overlap, so NonZero also leaves it empty.
        let mut b_cw = b;
        b_cw.reverse();
        let nz_rev = resolve_fill_rule_rings(vec![a, b_cw], PathFillRule::NonZero);
        assert!((parity_area(&nz_rev) - 15552.0).abs() < 1e-6);
        assert!(!parity_hit(&nz_rev, [144.0, 90.0]));
    }

    #[test]
    fn fill_rule_self_intersecting_single_ring_and_disjoint_rings() {
        // Pentagram drawn as one ring: NonZero fills the pentagon core, EvenOdd leaves it empty.
        let star: Vec<[f64; 2]> = (0..5)
            .map(|k| {
                let t = std::f64::consts::FRAC_PI_2 + (k as f64) * 4.0 * std::f64::consts::PI / 5.0;
                [100.0 * t.cos(), 100.0 * t.sin()]
            })
            .collect();
        let eo = resolve_fill_rule_rings(vec![star.clone()], PathFillRule::EvenOdd);
        assert_eq!(eo, vec![star.clone()], "single ring parity equals even-odd");
        let nz = resolve_fill_rule_rings(vec![star], PathFillRule::NonZero);
        assert_eq!(nz.len(), 1, "NonZero pentagram is one simple decagon: {nz:?}");
        assert!(parity_hit(&nz, [0.0, 0.0]), "core must be filled under NonZero");

        // Disjoint rings with mixed orientation are parity-exact under both rules.
        let rings = vec![rect_ccw(0.0, 0.0, 10.0, 10.0), rect_cw(20.0, 0.0, 10.0, 10.0)];
        for rule in [PathFillRule::NonZero, PathFillRule::EvenOdd] {
            assert_eq!(resolve_fill_rule_rings(rings.clone(), rule), rings);
        }
        // A simple concave single ring is untouched (no vertex re-ordering or snapping).
        let l_shape = vec![[0.0, 0.0], [20.0, 0.0], [20.0, 5.0], [5.0, 5.0], [5.0, 20.0], [0.0, 20.0]];
        assert_eq!(resolve_fill_rule_rings(vec![l_shape.clone()], PathFillRule::NonZero), vec![l_shape]);
    }

    #[test]
    fn painted_difference_removes_only_what_each_clip_paints_alone() {
        let star: Vec<[f64; 2]> = (0..5)
            .map(|k| {
                let t = std::f64::consts::FRAC_PI_2 + (k as f64) * 4.0 * std::f64::consts::PI / 5.0;
                [100.0 * t.cos(), 100.0 * t.sin()]
            })
            .collect();
        // The square sits inside the pentagram's winding-2 core.
        let core = rect_ccw(-10.0, -10.0, 20.0, 20.0);
        let eo = polygon_difference_painted_components(&core, &[&star], PathFillRule::EvenOdd, [0.0, 0.0]);
        assert!((eo.area - 400.0).abs() < 1e-6, "even-odd leaves the core: {}", eo.area);
        let nz = polygon_difference_painted_components(&core, &[&star], PathFillRule::NonZero, [0.0, 0.0]);
        assert!(nz.polygons.is_empty(), "non-zero paints the core: {nz:?}");
        // A tip (winding 1) is painted under both rules.
        let tip = rect_ccw(-2.0, 70.0, 4.0, 4.0);
        for rule in [PathFillRule::EvenOdd, PathFillRule::NonZero] {
            let out = polygon_difference_painted_components(&tip, &[&star], rule, [0.0, 0.0]);
            assert!(out.polygons.is_empty(), "{rule:?}: {out:?}");
        }

        // A square traced twice, in either direction, paints nothing under even-odd,
        // but a second clip still adds to the union instead of cancelling it.
        let sq = rect_ccw(-20.0, -20.0, 40.0, 40.0);
        let mut sq_cw = sq.clone();
        sq_cw.reverse();
        for twice in [[sq.clone(), sq.clone()].concat(), [sq_cw.clone(), sq_cw].concat()] {
            let out = polygon_difference_painted_components(&core, &[&twice], PathFillRule::EvenOdd, [0.0, 0.0]);
            assert!((out.area - 400.0).abs() < 1e-9, "{twice:?}: {}", out.area);
            let out = polygon_difference_painted_components(&core, &[&twice, &sq], PathFillRule::EvenOdd, [0.0, 0.0]);
            assert!(out.polygons.is_empty(), "{out:?}");
            let out = polygon_difference_painted_components(&core, &[&twice], PathFillRule::NonZero, [0.0, 0.0]);
            assert!(out.polygons.is_empty(), "{out:?}");
        }

        // Simple clips of either orientation match `polygon_difference_components` exactly,
        // also far from the origin.
        for offset in [0.0, 1e9] {
            let shift = |r: Vec<[f64; 2]>| -> Vec<[f64; 2]> { r.into_iter().map(|[x, y]| [x + offset, y + offset]).collect() };
            let subject = shift(rect_ccw(0.0, 0.0, 10.0, 10.0));
            let left = shift(rect_cw(-1.0, -1.0, 5.0, 12.0));
            let notch = shift(vec![[6.0, -1.0], [11.0, -1.0], [11.0, 11.0], [6.0, 11.0], [8.0, 5.0]]);
            let plain = polygon_difference_components(&subject, &[&left, &notch], [offset, offset]);
            let painted = polygon_difference_painted_components(
                &subject, &[&left, &notch], PathFillRule::EvenOdd, [offset, offset],
            );
            assert!((plain.area - painted.area).abs() < 1e-6, "offset={offset}");
            assert!(plain.area > 0.0);
        }
        // Non-finite clips are ignored; a non-finite subject yields nothing.
        let nan = [[f64::NAN, 0.0], [1.0, 0.0], [1.0, 1.0]];
        let out = polygon_difference_painted_components(&core, &[&nan], PathFillRule::EvenOdd, [0.0, 0.0]);
        assert!((out.area - 400.0).abs() < 1e-9);
        let out = polygon_difference_painted_components(&nan, &[&core], PathFillRule::EvenOdd, [0.0, 0.0]);
        assert!(out.polygons.is_empty());
    }

    #[test]
    fn fill_rule_tangent_hole_resolves_to_simple_shell_and_hole_issue_1230() {
        // The CW diamond touches the CCW square only at (50, 0): the rings touch, so the
        // overlay runs, and it must not merge the hole into one self-touching shell.
        let outer = rect_ccw(0.0, 0.0, 100.0, 100.0);
        let diamond = vec![[50.0, 0.0], [40.0, 10.0], [50.0, 20.0], [60.0, 10.0]];
        for rule in [PathFillRule::NonZero, PathFillRule::EvenOdd] {
            let out = resolve_fill_rule_rings(vec![outer.clone(), diamond.clone()], rule);
            assert_eq!(out.len(), 2, "{rule:?}: {out:?}");
            assert!(out.iter().all(|r| !ring_self_touches(r)), "{rule:?}: {out:?}");
            let areas: Vec<f64> = out.iter().map(|r| contour_signed_area(r)).collect();
            assert_eq!(areas, vec![10000.0, -200.0], "{rule:?}");
        }
    }

    #[test]
    fn difference_net_area_and_shell_preserve_large_origin_precision() {
        let base_outer = [[0.0, 0.0], [10.0, 0.0], [10.0, 10.0], [0.0, 10.0]];
        let base_hole_cw = [[3.0, 3.0], [3.0, 7.0], [7.0, 7.0], [7.0, 3.0]];
        for offset in [0.0, 1e9] {
            let shift = |[x, y]: [f64; 2]| [x + offset, y + offset];
            let outer = base_outer.map(shift);
            let hole = base_hole_cw.map(shift);
            let out = polygon_difference_net_and_largest_shell(&outer, &[&hole], [offset, offset]);
            assert!((out.net_area - 84.0).abs() < 1e-6, "offset={offset} area={}", out.net_area);
            let shell = out.largest_shell.expect("largest shell");
            assert_eq!(shell.len(), 2, "expected outer + 1 hole ring");
            assert!((shell[0][0][0] - offset).abs() <= 10.0 + 1e-4);
        }
    }

    #[test]
    fn intersection_clips_straddling_ring_and_rejects_tangent_or_degenerate_inputs() {
        let room = [[0.0, 0.0], [10000.0, 0.0], [10000.0, 8000.0], [0.0, 8000.0]];
        for offset in [0.0, 1e9] {
            let sh = |[x, y]: [f64; 2]| [x + offset, y + offset];
            let room_s = room.map(sh);
            // Wall-straddling column (CW on purpose): only the interior half survives.
            let col = [[-300.0, 3000.0], [-300.0, 3600.0], [300.0, 3600.0], [300.0, 3000.0]].map(sh);
            let out = polygon_intersection_shapes(&col, &room_s, [offset, offset]);
            assert!((out.net_area - 300.0 * 600.0).abs() < 1e-3, "offset={offset} area={}", out.net_area);
            assert_eq!(out.shapes.len(), 1);
            assert_eq!(out.shapes[0].len(), 1, "a clipped rectangle has no hole ring");
            assert!(out.shapes[0][0].iter().all(|p| p[0] >= offset - 1e-6));
            // Exterior-tangent column (shares the wall face only) has no interior overlap.
            let tangent = [[-600.0, 3000.0], [0.0, 3000.0], [0.0, 3600.0], [-600.0, 3600.0]].map(sh);
            let t = polygon_intersection_shapes(&tangent, &room_s, [offset, offset]);
            assert!(t.net_area.abs() < 1e-6 && t.shapes.is_empty(), "tangent={t:?}");
        }
        let nan = [[f64::NAN, 0.0], [1.0, 0.0], [1.0, 1.0]];
        assert!(polygon_intersection_shapes(&nan, &room, [0.0, 0.0]).shapes.is_empty());
        let flat = [[0.0, 0.0], [1.0, 0.0], [2.0, 0.0]];
        assert_eq!(polygon_intersection_shapes(&flat, &room, [0.0, 0.0]).net_area, 0.0);
        assert!(polygon_intersection_shapes(&room, &room, [f64::INFINITY, 0.0]).shapes.is_empty());
    }

    #[test]
    fn difference_handles_empty_clips_and_non_finite_inputs() {
        let sq = [[0.0, 0.0], [4.0, 0.0], [4.0, 5.0], [0.0, 5.0]];
        let empty = polygon_difference_net_and_largest_shell(&sq, &[], [0.0, 0.0]);
        assert!((empty.net_area - 20.0).abs() < 1e-9);
        assert!(empty.largest_shell.is_some());

        let nan_origin = polygon_difference_net_and_largest_shell(&sq, &[], [f64::NAN, 0.0]);
        assert_eq!(nan_origin.net_area, 0.0);
        assert!(nan_origin.largest_shell.is_none());

        let full_cover = [[0.0, 0.0], [4.0, 0.0], [4.0, 5.0], [0.0, 5.0]];
        let wiped = polygon_difference_net_and_largest_shell(&sq, &[&full_cover], [0.0, 0.0]);
        assert_eq!(wiped.net_area, 0.0);
        assert!(wiped.largest_shell.is_none());
    }

    #[test]
    fn offset_and_boolean_preserve_large_coordinates_and_handle_collapse() {
        let shift = 1e8_f64;
        let rect = [
            [shift, shift],
            [shift + 100.0, shift],
            [shift + 100.0, shift + 60.0],
            [shift, shift + 60.0],
        ];
        let exp = offset_closed_polygon_i_overlay(&rect, 10.0, &PolygonOffsetOptions::default())
            .expect("expand shifted rect");
        assert_eq!(exp.contours.len(), 1);
        assert!((exp.area - 120.0 * 80.0).abs() < 1e-2, "area={}", exp.area);

        let vanished =
            offset_closed_polygon_i_overlay(&rect, -40.0, &PolygonOffsetOptions::default())
                .expect("collapse shifted rect");
        assert!(vanished.contours.is_empty());
        assert_eq!(vanished.area, 0.0);

        let a = OverlayPolygon {
            exterior: rect.to_vec(),
            holes: Vec::new(),
        };
        let b = OverlayPolygon {
            exterior: vec![
                [shift + 50.0, shift],
                [shift + 150.0, shift],
                [shift + 150.0, shift + 60.0],
                [shift + 50.0, shift + 60.0],
            ],
            holes: Vec::new(),
        };
        let u = boolean_polygons_i_overlay(PolygonBoolOp::Union, &[a.clone()], &[b.clone()])
            .expect("union");
        assert!((u.area - 150.0 * 60.0).abs() < 1e-2);
        assert!((u.perimeter - 420.0).abs() < 1e-2, "perim={}", u.perimeter);
        let inter = boolean_polygons_i_overlay(PolygonBoolOp::Intersection, &[a], &[b])
            .expect("intersection");
        assert!((inter.area - 50.0 * 60.0).abs() < 1e-2);
        assert!((inter.perimeter - 220.0).abs() < 1e-2, "inter perim={}", inter.perimeter);
    }

    #[test]
    fn difference_near_collinear_skewed_clips_converges_fast() {
        let subj: Vec<[f64; 2]> = vec![
            [21300.0, -249.99938803352416], [27500.0, -249.99920990131795],
            [27500.000000279397, -100.03278680890799], [27200.000126929954, -100.02059439010918],
            [24200.03039402142, -100.0069342944771], [24100.0, -99.9999981969595],
            [23800.000109706074, -99.99999676086009], [23600.0, -99.99999089166522],
            [21300.0, -99.99998290650547],
        ];
        let clips: Vec<Vec<[f64; 2]>> = vec![
            vec![[24200.00000463195, -249.9993047134589], [27600.000004631944, -249.99920702857304], [27600.000000322336, -99.99995106605465], [24200.000000322343, -100.00004875094052]],
            vec![[24200.00001180073, -249.9993047134587], [27600.000011800723, -249.99920702857284], [27600.000000308406, 150.00004893394538], [24200.000000308413, 149.9999512490595]],
            vec![[24100.000011492328, -249.99930758654358], [27500.00001149232, -249.99920990165774], [27500.0, 150.0001172089705], [24100.000000000007, 150.00001952408465]],
            vec![[24100.000004309615, -249.9993075865438], [27500.000004309608, -249.99920990165793], [27500.0, -99.99988279102953], [24100.000000000007, -100.0000804759154]],
            vec![[23800.00013807769, -249.9993162057946], [27200.00013807769, -249.99921852090873], [27200.00012658537, 150.00002914310784], [23800.00012658537, 149.99993145822197]],
            vec![[23800.000130894976, -249.9993162057948], [27200.000130894976, -249.99921852090893], [27200.000126585368, -99.99997085689219], [23800.000126585368, -100.00006854177806]],
            vec![[23600.0000100558, -249.99932195196803], [30300.00001005579, -249.99912945528118], [30300.00000000002, 100.00009624834345], [23600.000000000025, 99.99990375165659]],
            vec![[23600.000004309626, -249.9993219519682], [30300.00000430962, -249.99912945528135], [30300.000000000015, -99.9999037516566], [23600.000000000022, -100.00009624834345]],
            vec![[21200.0000115087, -249.99939090600506], [24200.000011483902, -249.9993047134587], [24199.99999999158, 150.00004309318817], [21200.000000016378, 149.99995690064182]],
            vec![[21200.000004325877, -249.99939090600526], [24200.000004626345, -249.9993047134589], [24200.000000316737, -99.99995690652082], [21200.00000001627, -100.00004309906718]],
            vec![[21200.0000100559, -249.9993909060051], [27600.000010055894, -249.9992070285729], [27600.000000000116, 100.00009193871614], [21200.000000000124, 99.99990806128392]],
            vec![[21200.000004309728, -249.99939090600526], [27600.00000430972, -249.99920702857304], [27600.000000000113, -99.99990806128392], [21200.00000000012, -100.00009193871614]],
            vec![[20400.000011492328, -249.99941389068408], [23800.000011492328, -249.99931620579824], [23800.000000000004, 150.0001172089705], [20400.000000000004, 150.00001952408465]],
            vec![[20400.000004309615, -249.9994138906843], [23800.000004309615, -249.99931620579844], [23800.000000000004, -99.99988279102953], [20400.000000000004, -100.0000804759154]],
            vec![[13800.000004309733, -249.99960351428626], [27600.000004309837, -249.99920702857304], [27600.000000000226, -99.99980175714342], [13800.000000000124, -100.00019824285663]],
        ];
        let clip_refs: Vec<&[[f64; 2]]> = clips.iter().map(Vec::as_slice).collect();
        let t0 = std::time::Instant::now();
        let out = polygon_difference_net_and_largest_shell(
            &subj,
            &clip_refs,
            [21300.0, -249.99938803352416],
        );
        assert!(t0.elapsed() < std::time::Duration::from_secs(1), "took {:?}", t0.elapsed());
        assert!(out.net_area.is_finite());

        let polygon = OverlayPolygon { exterior: subj, holes: clips };
        let cut = boolean_polygons_i_overlay(PolygonBoolOp::Union, &[polygon], &[]).unwrap();
        assert!(cut.area.is_finite());
    }
}
