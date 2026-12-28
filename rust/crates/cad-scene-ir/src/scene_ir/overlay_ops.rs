//! Kernel 2D polygon Boolean overlay primitives backed by `i_overlay`.
//!
//! Encapsulates single-threaded `i_overlay` solver configuration and safe local-origin
//! coordinate translation inside `scene_ir`, so domain modules never import `i_overlay`
//! directly.

use crate::CadError;
use i_overlay::core::fill_rule::FillRule;
use i_overlay::core::overlay_rule::OverlayRule;
use i_overlay::float::overlay::FloatOverlay;
use i_overlay::mesh::float::style::{LineJoin, OutlineStyle};

use super::{contour_signed_area, SINGLE_THREAD_OVERLAY_SOLVER};

/// Safe coordinate magnitude ceiling before invoking `i_overlay` integer adapters.
const MAX_OVERLAY_ABS_COORD: f64 = 1e12;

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
#[derive(Debug, Clone, PartialEq)]
pub struct OverlayPolygon {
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
/// local frame shifted by `-origin`, returning total net area and the largest resulting
/// shape (re-translated back to world coordinates).
///
/// Both `subj_ccw` and `clips` are automatically oriented CCW in the local frame before
/// running `OverlayRule::Difference` under `FillRule::NonZero`.
pub fn polygon_difference_net_and_largest_shell(
    subj_ccw: &[[f64; 2]],
    clips: &[&[[f64; 2]]],
    origin: [f64; 2],
) -> DifferenceOutcome {
    if !origin[0].is_finite() || !origin[1].is_finite() || !ring_is_finite(subj_ccw) {
        return DifferenceOutcome {
            net_area: 0.0,
            largest_shell: None,
        };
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
        return DifferenceOutcome {
            net_area: 0.0,
            largest_shell: None,
        };
    }

    let raw_clips: Vec<Vec<[f64; 2]>> = clips
        .iter()
        .filter(|c| ring_is_finite(c))
        .map(|c| {
            let mut v: Vec<[f64; 2]> = c.iter().map(|p| [p[0] - ox, p[1] - oy]).collect();
            if contour_signed_area(&v) < 0.0 {
                v.reverse();
            }
            v
        })
        .collect();
    if raw_clips.is_empty() {
        let world_subj: Vec<[f64; 2]> = subj_local
            .into_iter()
            .map(|p| [p[0] + ox, p[1] + oy])
            .collect();
        return DifferenceOutcome {
            net_area: subj_area,
            largest_shell: Some(vec![world_subj]),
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
        Default::default(),
        SINGLE_THREAD_OVERLAY_SOLVER,
        0,
    );
    overlay.reinit_with_subj_and_clip(&subj, &raw_clips);
    let shapes = overlay.overlay(OverlayRule::Difference, FillRule::NonZero);

    let mut sum_net = 0.0_f64;
    let mut best_shell: Option<(f64, Vec<Vec<[f64; 2]>>)> = None;
    for sh in shapes {
        if sh.is_empty() {
            continue;
        }
        let a_pos = cad_kernel::geom2d::shape_net_area(&sh);
        sum_net += a_pos;
        if a_pos > best_shell.as_ref().map_or(0.0, |(area, _)| *area) && sh[0].len() >= 3 {
            best_shell = Some((a_pos, sh));
        }
    }

    let largest_shell = best_shell.map(|(_, shape)| {
        shape
            .into_iter()
            .map(|ring| ring.into_iter().map(|p| [p[0] + ox, p[1] + oy]).collect())
            .collect()
    });

    DifferenceOutcome {
        net_area: sum_net,
        largest_shell,
    }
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

fn clean_local_ring(ring: &[[f64; 2]], origin: [f64; 2], eps: f64, want_ccw: bool) -> Vec<[f64; 2]> {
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
    let signed = contour_signed_area(&local);
    if want_ccw && signed < 0.0 {
        local.reverse();
    } else if !want_ccw && signed > 0.0 {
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
    let mut total_area = 0.0_f64;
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
        total_area += net_pos;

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
    let polygons = scored.into_iter().map(|(_, p)| p).collect();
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
    let local = clean_local_ring(ring, origin, eps, true);
    if local.len() < 3 {
        return Ok(OffsetContoursResult {
            contours: Vec::new(),
            polygons: Vec::new(),
            area: 0.0,
        });
    }

    // Normalize & remove input self-intersections via i_overlay before offsetting.
    let mut clean_overlay = FloatOverlay::<[f64; 2], i64>::new_empty(
        Default::default(),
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
            Default::default(),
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

    let mut subj_rings: Vec<Vec<[f64; 2]>> = Vec::new();
    for p in subjects {
        let ext = clean_local_ring(&p.exterior, origin, eps, true);
        if ext.len() >= 3 {
            subj_rings.push(ext);
            for h in &p.holes {
                let hole = clean_local_ring(h, origin, eps, false);
                if hole.len() >= 3 {
                    subj_rings.push(hole);
                }
            }
        }
    }
    let mut clip_rings: Vec<Vec<[f64; 2]>> = Vec::new();
    for p in clips {
        let ext = clean_local_ring(&p.exterior, origin, eps, true);
        if ext.len() >= 3 {
            clip_rings.push(ext);
            for h in &p.holes {
                let hole = clean_local_ring(h, origin, eps, false);
                if hole.len() >= 3 {
                    clip_rings.push(hole);
                }
            }
        }
    }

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
        Default::default(),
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

#[cfg(test)]
mod tests {
    use super::*;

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
    }
}
