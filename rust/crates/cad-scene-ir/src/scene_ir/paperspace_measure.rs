//! Extracted from `scene_ir.rs` — pure mechanical move, no behavior change.
use super::*;
use crate::error_classify::CadError;

/// An oblique view has no unique inverse without a source plane and depth.
pub(super) fn viewport_model_clip(vp: &Viewport, paper: &[[f64; 2]]) -> Option<Vec<[f64; 2]>> {
    let [a, b, c, d, tx, ty] = viewport_placement(vp).to_affine2d();
    let inverse = nalgebra::Matrix2::new(a, b, c, d).try_inverse()?;
    paper.iter().map(|&[x, y]| {
        let p = inverse * nalgebra::Vector2::new(x - tx, y - ty);
        (p.x.is_finite() && p.y.is_finite()).then_some([p.x, p.y])
    }).collect()
}

pub(super) fn format_viewport_scale_ratio(ratio: f64) -> String {
    if !ratio.is_finite() || ratio <= 0.0 {
        return "unknown".to_string();
    }
    if ratio <= 1.0 {
        let inv = 1.0 / ratio;
        let rounded = inv.round();
        if rounded >= 1.0 && (inv - rounded).abs() <= 1e-3 * rounded {
            format!("1:{}", rounded as u64)
        } else {
            format!("1:{}", format_cad_num(cad_kernel::round_sig12(inv)))
        }
    } else {
        let rounded = ratio.round();
        if (ratio - rounded).abs() <= 1e-3 * rounded {
            format!("{}:1", rounded as u64)
        } else {
            format!("{}:1", format_cad_num(cad_kernel::round_sig12(ratio)))
        }
    }
}

pub(super) fn shapes_net_area_local(shapes: &[Vec<Vec<[f64; 2]>>]) -> f64 {
    shapes.iter().map(|shape| cad_kernel::geom2d::shape_net_area(shape)).sum()
}

/// Flatten `i_overlay` shapes into oriented contours (CCW outer rings `+1`, CW holes `-1`)
/// shifted by `(dx, dy)` so `FillRule::NonZero` union/difference/intersect is strictly
/// invariant to internal output winding conventions.
pub(super) fn shapes_to_oriented_contours(shapes: &[Vec<Vec<[f64; 2]>>], dx: f64, dy: f64) -> Vec<Vec<[f64; 2]>> {
    let mut out = Vec::new();
    for shape in shapes {
        if shape.is_empty() {
            continue;
        }
        let mut outer: Vec<[f64; 2]> = shape[0].iter().map(|&[x, y]| [x + dx, y + dy]).collect();
        if outer.len() >= 3 {
            if contour_signed_area(&outer) < 0.0 {
                outer.reverse();
            }
            out.push(outer);
        }
        for hole in &shape[1..] {
            let mut h: Vec<[f64; 2]> = hole.iter().map(|&[x, y]| [x + dx, y + dy]).collect();
            if h.len() >= 3 {
                if contour_signed_area(&h) > 0.0 {
                    h.reverse();
                }
                out.push(h);
            }
        }
    }
    out
}

/// Clipped model-space region returned by `evaluate_clipped_model_region`.
pub(super) struct ClippedModelRegion {
    pub(super) gross_area: Option<f64>,
    pub(super) net_area: Option<f64>,
    pub(super) area_certainty: AreaCertainty,
    pub(super) gross_contours_world: Vec<Vec<[f64; 2]>>,
    pub(super) net_contours_world: Vec<Vec<[f64; 2]>>,
    pub(super) has_curved_world_contours: bool,
    pub(super) degraded_reasons: Vec<String>,
}

/// Request-scoped prepared model-space contours for a specific `(layers_filter, frozen_layers,
/// include_nonplot_layers)` visibility set so multiple viewports and `model_visible_union`
/// sharing identical visibility never re-collect or re-stitch open segments.
pub(super) struct PreparedModelRegionContours<C = AreaContour> {
    pub(super) contours: Vec<C>,
    pub(super) source_approx: Vec<bool>,
    pub(super) bboxes: Vec<[f64; 4]>,
    /// Boxes of the REGION instances whose area is missing.
    pub(super) omitted_regions: Vec<[f64; 4]>,
    pub(super) degraded_reasons: Vec<String>,
    pub(super) empty_scene: bool,
}

pub(super) struct RegionPrepOpts<'a> {
    pub(super) frozen_layers: &'a HashSet<String>,
    pub(super) include_nonplot_layers: bool,
    pub(super) gap_tol: Option<f64>,
    pub(super) include_occluded: bool,
}

pub(super) fn prepare_model_region_contours(
    model_scene: &NormalizedScene,
    layers_filter: &[String],
    opts: &RegionPrepOpts<'_>,
    candidate_indices: Option<Vec<usize>>,
) -> PreparedModelRegionContours {
    let RegionPrepOpts {
        frozen_layers,
        include_nonplot_layers,
        gap_tol,
        include_occluded,
    } = *opts;
    let input_degraded = collect_view_input_degradations(model_scene, frozen_layers);
    if !input_degraded.is_empty() {
        return PreparedModelRegionContours {
            contours: Vec::new(),
            source_approx: Vec::new(),
            bboxes: Vec::new(),
            omitted_regions: Vec::new(),
            degraded_reasons: input_degraded,
            empty_scene: model_scene.entities.is_empty(),
        };
    }

    let CollectedSceneAreaInputs { mut by_space, omitted_regions, .. } = collect_scene_area_inputs(
        model_scene,
        candidate_indices,
        (
            &AreaCollectScope {
                layers: layers_filter,
                frozen_layers: Some(frozen_layers),
                norm_bbox: None,
                include_nonplot_layers,
                include_occluded,
            },
            gap_tol,
        ),
    );

    let med_text_h_world = median_text_height_world(model_scene);
    let mut space_names: Vec<String> = by_space.keys().cloned().collect();
    space_names.sort();

    let mut contours: Vec<AreaContour> = Vec::new();
    let mut source_approx: Vec<bool> = Vec::new();
    let mut degraded_reasons: Vec<String> = Vec::new();
    let mut seen_reasons: HashSet<String> = HashSet::new();
    let mut ring_buffer = RingBuffer::default();
    let mut reusable_ov = FloatOverlay::<[f64; 2], i64>::new_empty(
        Default::default(),
        Default::default(),
        64,
    );

    for space_name in space_names {
        let Some(bucket) = by_space.remove(&space_name) else {
            continue;
        };
        let scale = model_scene.space_scale(&space_name);
        let inv_scale = 1.0 / scale;
        let inv_scale2 = inv_scale * inv_scale;

        let region_budget = overlay_budget::has_custom_loop_budget()
            .then(overlay_budget::LoopWorkBudget::from_env);
        if !bucket.open_segments.is_empty() {
            let stitched = stitch_open_segments_for_space(
                model_scene,
                &bucket.open_segments,
                scale,
                med_text_h_world,
                gap_tol,
                false,
                None,
                region_budget.as_ref(),
            );
            for r in stitched.reasons {
                if seen_reasons.insert(r.clone()) {
                    degraded_reasons.push(r);
                }
            }
            if stitched.any_step_trunc
                && seen_reasons.insert("loop_cycle_step_limit_reached".to_string())
            {
                degraded_reasons.push("loop_cycle_step_limit_reached".to_string());
            }
            for cyc in stitched.stitched {
                if cyc.pts.len() >= 3 {
                    let Some(bb) = bbox_from_points(&cyc.pts) else {
                        continue;
                    };
                    let shifted: Vec<[f64; 2]> = cyc
                        .pts
                        .iter()
                        .map(|&[x, y]| [x - bb[0], y - bb[1]])
                        .collect();
                    let poly_a = contour_signed_area(&shifted).abs();
                    let exact_world = cyc.exact_area.map(|a| a * inv_scale2);
                    let cyc_curved = cyc.used_approx
                        || cyc.curve_segments.is_some()
                        || cyc.exact_area.is_some_and(|ea| {
                            poly_a > 0.0 && (ea - poly_a).abs() / ea.max(1e-12) > 1e-7
                        });
                    contours.push((
                        cyc.pts,
                        exact_world,
                        None,
                        cyc.curve_segments,
                        cyc_curved,
                        Default::default(),
                    ));
                    source_approx.push(cyc.used_approx);
                }
            }
        }

        let mut shifted = Vec::new();
        for ci in bucket.closed_contours {
            if let Some(ref lb) = region_budget {
                if !lb.check_contour_count(contours.len() + 1, "contour_preparation")
                    || !lb.charge_work((ci.pts.len() as u64).max(4), "contour_preparation")
                {
                    if let Some(r) = lb.format_exceeded_reason() {
                        if seen_reasons.insert(r.clone()) {
                            degraded_reasons.push(r);
                        }
                    }
                    break;
                }
            }
            let Some(local) = ci.prepare(&mut reusable_ov, &mut ring_buffer, &mut shifted) else {
                continue;
            };
            if local.shapes.is_some() {
                if let Some(ref lb) = region_budget {
                    if !lb.charge_work((ci.pts.len() as u64).saturating_mul(4), "self_intersection_split") {
                        if let Some(r) = lb.format_exceeded_reason() {
                            if seen_reasons.insert(r.clone()) {
                                degraded_reasons.push(r);
                            }
                        }
                        break;
                    }
                }
            }
            let split = local.shapes.is_some();
            let approx = ci.gap_bridged || ci.approximate() || (split && ci.is_curved);
            contours.extend(ci.into_area_contours(local));
            source_approx.resize(contours.len(), approx);
        }
    }

    let mut valid_contours = Vec::with_capacity(contours.len());
    let mut valid_approx = Vec::with_capacity(source_approx.len());
    let mut bboxes = Vec::with_capacity(contours.len());
    for (c, approx) in contours.into_iter().zip(source_approx.into_iter()) {
        if c.0.len() >= 3 {
            if let Some(bb) = area_contour_exact_bbox(&c) {
                bboxes.push(bb);
                valid_contours.push(c);
                valid_approx.push(approx);
            }
        }
    }

    PreparedModelRegionContours {
        contours: valid_contours,
        source_approx: valid_approx,
        bboxes,
        omitted_regions,
        degraded_reasons,
        empty_scene: model_scene.entities.is_empty(),
    }
}

pub(super) fn shift_area_contour(c: &AreaContour, ox: f64, oy: f64) -> AreaContour {
    let (ref pts, exact_a, mut arc, ref segs_opt, is_curved, ref faces) = *c;
    if let Some(a) = &mut arc {
        a.center.0 -= ox;
        a.center.1 -= oy;
    }
    let shifted_segs = segs_opt.as_ref().map(|segs| {
        segs.iter()
            .map(|seg| match *seg {
                PolyCurveSeg::Line(p0, p1) => {
                    PolyCurveSeg::Line([p0[0] - ox, p0[1] - oy], [p1[0] - ox, p1[1] - oy])
                }
                PolyCurveSeg::Shallow(mut a, ends) => {
                    a.center.0 -= ox;
                    a.center.1 -= oy;
                    PolyCurveSeg::Shallow(a, ends.map(|[x, y]| [x - ox, y - oy]))
                }
                PolyCurveSeg::Arc(mut a) => {
                    a.center.0 -= ox;
                    a.center.1 -= oy;
                    PolyCurveSeg::Arc(a)
                }
            })
            .collect()
    });
    let shifted: Vec<[f64; 2]> = pts.iter().map(|&[x, y]| [x - ox, y - oy]).collect();
    (shifted, exact_a, arc, shifted_segs, is_curved, faces.clone())
}

// Disjoint enclosing boxes certify a lower bound on the union. Only used
// when the largest single area would over-allocate tessellation points.
pub(super) fn disjoint_area_floor(nodes: &[&ContourNode]) -> f64 {
    let mut order = nodes.to_vec();
    order.sort_by(|a, b| b.area.total_cmp(&a.area));
    let mut selected = RTree::<Rectangle<[f64; 2]>>::new();
    let mut area = 0.0;
    for node in order {
        let [x0, y0, x1, y1] = node.bbox;
        let bounds = AABB::from_corners([x0, y0], [x1, y1]);
        let overlaps = selected.locate_in_envelope_intersecting(bounds).any(|other| {
            let lo = other.lower();
            let hi = other.upper();
            lo[0] < x1 && hi[0] > x0 && lo[1] < y1 && hi[1] > y0
        });
        if !overlaps {
            selected.insert(Rectangle::from_corners([x0, y0], [x1, y1]));
            area += node.area;
        }
    }
    area
}

pub(super) fn compute_level_overlay_steps(nodes: &[&ContourNode]) -> OverlaySampling {
    overlay_plan(nodes, false)
}

/// The complete same-depth union is at least as large as its largest input.
/// This lower bound does not hold after clipping to a viewport.
pub(super) fn union_overlay_steps(nodes: &[&ContourNode]) -> OverlaySampling {
    overlay_plan(nodes, true)
}

fn overlay_plan(nodes: &[&ContourNode], whole_union: bool) -> OverlaySampling {
    let max_area = nodes.iter().map(|n| n.area).fold(0.0, f64::max);
    let conic_area: f64 = nodes
        .iter()
        .map(|n| {
            if n.arc.is_some() {
                n.area
            } else if let Some(ref segs) = n.curve_segments {
                poly_curve_arc_area(segs).max(n.area)
            } else {
                0.0
            }
        })
        .sum();
    let uniform = overlay_steps(if max_area > 0.0 { conic_area / max_area } else { 1.0 });
    let mut plan = OverlaySampling { uniform, weighted: None, estimated: 0 };
    let mut weight = 0.0;
    for n in nodes {
        if let Some(a) = &n.arc {
            weight += TAU * a.det().abs().cbrt();
        } else if let Some(segs) = &n.curve_segments {
            for seg in segs {
                if let PolyCurveSeg::Arc(a) | PolyCurveSeg::Shallow(a, _) = seg {
                    weight += a.sweep.abs() * a.det().abs().cbrt();
                }
            }
        }
    }
    // Both plans are admitted by the length of the rings they materialize.
    let count = plan.total_samples(nodes);
    plan.estimated = count;
    // The area lost to n chords is bounded by |det| * angle^3 / (12 n^2).
    // Allocate n proportional to the cube root of that coefficient, retaining
    // the same total area tolerance even for short arcs on very large circles.
    let oversized = count > MAX_OVERLAY_CONIC_POINTS;
    if (oversized || whole_union) && max_area.is_finite() && max_area > 0.0
        && weight.is_finite() && weight > 0.0
    {
        // Two overlapping inputs cannot improve on the largest area.
        let area_floor = if oversized || nodes.len() > 2 {
            disjoint_area_floor(nodes).max(max_area)
        } else {
            max_area
        };
        let factor = (weight / (12.0 * AREA_REL_ERROR * area_floor)).sqrt();
        if !factor.is_finite() || factor <= 0. {
            return plan;
        }
        plan.weighted = Some(factor);
        plan.estimated = plan.total_samples(nodes);
        if plan.estimated > MAX_OVERLAY_CONIC_POINTS {
            crate::cad_trace!("area.large_component", "points" => plan.estimated,
                "area_floor" => area_floor, "weight" => weight, "nodes" => nodes.len(),
                "examples" => nodes.iter().take(3).map(|n| (n.bbox, n.area, n.pts.len(),
                    n.curve_segments.as_ref().map(|s| (s.len(), poly_curve_arc_area(s),
                        s.iter().filter_map(|seg| match seg {
                            PolyCurveSeg::Arc(a) | PolyCurveSeg::Shallow(a, _) => Some((a.sweep, a.det())),
                            _ => None,
                        }).take(4).collect::<Vec<_>>())))).collect::<Vec<_>>());
        }
        crate::cad_trace!("area.adaptive_sampling", "nodes" => nodes.len(),
            "uniform_points" => count, "weighted_points" => plan.estimated,
            "area_floor" => area_floor, "conic_allowance" => area_floor * AREA_REL_ERROR);
    }
    plan
}

/// Evaluate exact/high-precision clipped model-space areas and (optionally) world-space oriented
/// contours for `clip_polys_model` against a prepared model-space contour set.
///
/// - Disjoint components strictly inside the normalized clip union reuse the exact ModelSpace
///   analytic/boolean kernel (`area_by_depth`), guaranteeing zero drift
///   between ModelSpace and full/duplicate/complementary viewports.
/// - Strictly-inside certification uses O(1) analytic-bbox check ONLY for a single axis-aligned
///   rectangle without holes; concave, rotated, multi-part, or holed clip windows are verified
///   via `i_overlay` `OverlayRule::Difference` against high-precision curve discretizations.
/// - Partially clipped components discretize curves using the unified `AREA_REL_ERROR = 8e-7`
///   conic/bulge tessellation and mark `AreaCertainty::Approximate` directly from the step that
///   performed discretization.
pub(super) fn evaluate_clipped_model_region(
    prepared: &PreparedModelRegionContours,
    clip_polys_model: &[Vec<[f64; 2]>],
    need_world_contours: bool,
) -> ClippedModelRegion {
    evaluate_region_with_clips(prepared, clip_polys_model, need_world_contours, &[])
}

pub(super) fn evaluate_region_with_clips<C: std::borrow::Borrow<AreaContour>>(
    prepared: &PreparedModelRegionContours<C>,
    clip_polys_model: &[Vec<[f64; 2]>],
    need_world_contours: bool,
    clips: &[(usize, &ActiveClip)],
) -> ClippedModelRegion {
    let withheld = |degraded_reasons| ClippedModelRegion {
        gross_area: None,
        net_area: None,
        area_certainty: if prepared.empty_scene || prepared.contours.is_empty() {
            AreaCertainty::Unavailable
        } else {
            AreaCertainty::Partial
        },
        gross_contours_world: Vec::new(),
        net_contours_world: Vec::new(),
        has_curved_world_contours: false,
        degraded_reasons,
    };
    if !prepared.degraded_reasons.is_empty() {
        return withheld(prepared.degraded_reasons.clone());
    }

    let empty_ok = || ClippedModelRegion {
        gross_area: Some(0.0),
        net_area: Some(0.0),
        area_certainty: AreaCertainty::Exact,
        gross_contours_world: Vec::new(),
        net_contours_world: Vec::new(),
        has_curved_world_contours: false,
        degraded_reasons: Vec::new(),
    };
    if clip_polys_model.is_empty()
        || (prepared.contours.is_empty() && prepared.omitted_regions.is_empty())
    {
        return empty_ok();
    }

    // Normalize `clip_polys_model` into a single NonZero union in clip-local coordinates so
    // duplicate viewports (`twice`) and complementary adjacent viewports (`halves`) fuse cleanly,
    // and concave/holed clip shapes are represented faithfully.
    let mut clip_min_x = f64::INFINITY;
    let mut clip_min_y = f64::INFINITY;
    let mut clip_max_x = f64::NEG_INFINITY;
    let mut clip_max_y = f64::NEG_INFINITY;
    for cp in clip_polys_model {
        if cp.len() < 3 {
            continue;
        }
        for &[x, y] in cp {
            if x.is_finite() && y.is_finite() {
                clip_min_x = clip_min_x.min(x);
                clip_min_y = clip_min_y.min(y);
                clip_max_x = clip_max_x.max(x);
                clip_max_y = clip_max_y.max(y);
            }
        }
    }
    if !clip_min_x.is_finite()
        || !clip_min_y.is_finite()
        || !clip_max_x.is_finite()
        || !clip_max_y.is_finite()
    {
        return empty_ok();
    }
    let clip_diag = (clip_max_x - clip_min_x).hypot(clip_max_y - clip_min_y);
    if !clip_diag.is_finite() || clip_diag <= 0.0 {
        return empty_ok();
    }
    let mut solver = FloatOverlay::<[f64; 2], i64>::new_empty(Default::default(), Default::default(), 0);
    let clip_shifted_raw: Vec<Vec<[f64; 2]>> = clip_polys_model
        .iter()
        .filter(|cp| cp.len() >= 3)
        .map(|cp| {
            let mut v: Vec<[f64; 2]> = cp
                .iter()
                .map(|&[x, y]| [x - clip_min_x, y - clip_min_y])
                .collect();
            if contour_signed_area(&v) < 0.0 {
                v.reverse();
            }
            v
        })
        .collect();
    if clip_shifted_raw.is_empty() {
        return empty_ok();
    }
    solver.reinit_with_subj(&clip_shifted_raw);
    drop(clip_shifted_raw);
    let mut clip_shapes_norm = solver.overlay(OverlayRule::Subject, FillRule::NonZero);
    // Preserve holes in the composed mask. Viewport inputs above are additive.
    for (_, clip) in clips {
        if clip_shapes_norm.is_empty() {
            return empty_ok();
        }
        let boundary: Vec<_> = clip.ring.0.iter()
            .map(|p| [p.x - clip_min_x, p.y - clip_min_y]).collect();
        let rule = if clip.inverted { OverlayRule::Difference } else { OverlayRule::Intersect };
        solver.reinit_with_subj_and_clip(&clip_shapes_norm, &boundary);
        clip_shapes_norm = solver.overlay(rule, FillRule::EvenOdd);
    }
    if clip_shapes_norm.is_empty() {
        return empty_ok();
    }
    let clip_origin = [clip_min_x, clip_min_y];
    if let Some(reason) = region_area::clipped_reason(&prepared.omitted_regions, &clip_shapes_norm, clip_origin) {
        return withheld(vec![reason]);
    }
    let Some(clip_bounds) = clip_shapes_norm.iter()
        .filter_map(|shape| bbox_from_points(shape.first()?))
        .reduce(union_box)
    else {
        return empty_ok();
    };
    let clip_union_bb = [
        clip_bounds[0] + clip_min_x, clip_bounds[1] + clip_min_y,
        clip_bounds[2] + clip_min_x, clip_bounds[3] + clip_min_y,
    ];
    // A nearly rectangular trapezoid can still exclude a measurable strip.
    let rectangular_mask = matches!(clip_shapes_norm.as_slice(), [shape]
        if shape.len() == 1 && shape[0].len() == 4
            && shape[0].iter().zip(shape[0].iter().cycle().skip(1))
                .all(|(a, b)| a[0] == b[0] || a[1] == b[1]));

    let comps = partition_disjoint_bbox_components(&prepared.bboxes, 1e-4);
    let mut total_gross = 0.0_f64;
    let mut total_net = 0.0_f64;
    let mut used_curve_approx = false;
    let mut has_curved_world_contours = false;
    let mut budget_exceeded = false;
    let mut gross_contours_world: Vec<Vec<[f64; 2]>> = Vec::new();
    let mut net_contours_world: Vec<Vec<[f64; 2]>> = Vec::new();

    for comp in comps {
        let mut comp_bb = [f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY];
        for &ci in &comp {
            let bb = prepared.bboxes[ci];
            comp_bb[0] = comp_bb[0].min(bb[0]);
            comp_bb[1] = comp_bb[1].min(bb[1]);
            comp_bb[2] = comp_bb[2].max(bb[2]);
            comp_bb[3] = comp_bb[3].max(bb[3]);
        }
        if !boxes_intersect(comp_bb, clip_union_bb) {
            continue;
        }
        let ox = comp_bb[0];
        let oy = comp_bb[1];
        let comp_diag = (comp_bb[2] - comp_bb[0]).hypot(comp_bb[3] - comp_bb[1]);
        if !comp_diag.is_finite() || comp_diag <= 0.0 {
            continue;
        }
        let eps_len = local_length_tolerance(comp_diag);
        let eps_area = eps_len * eps_len;

        let shifted = comp.iter()
            .map(|&ci| shift_area_contour(prepared.contours[ci].borrow(), ox, oy));
        let comp_source_approx = comp.iter().any(|&ci| prepared.source_approx[ci]);
        let mut unique = deduplicate_area_contours_local(shifted, eps_len, eps_area, |_, _| {}, #[cfg(any(test, feature = "test-probes"))] None);
        let origin_mag = ox.hypot(oy);
        for node in &mut unique {
            node.origin_mag = origin_mag;
        }
        if unique.is_empty() {
            continue;
        }
        let sound = region_area::settle_faces(&mut unique, eps_len, None, |_| ());
        let Some(by_depth) = sound.then(|| contours_by_depth(&unique, eps_len)).flatten() else {
            return ClippedModelRegion {
                gross_area: None, net_area: None, area_certainty: AreaCertainty::Partial,
                degraded_reasons: vec!["unresolved_curve_containment".into()],
                ..empty_ok()
            };
        };

        // A component-scaled tolerance can exceed the width of a real cut.
        // Only certify containment when no outside geometry remains.
        let within_bounds = bbox_contained_in(comp_bb, clip_union_bb, 0.);
        let local_clip = if rectangular_mask && within_bounds {
            Vec::new()
        } else {
            shapes_to_oriented_contours(&clip_shapes_norm, clip_min_x - ox, clip_min_y - oy)
        };
        let inside = if rectangular_mask {
            within_bounds
        } else if within_bounds {
            // Cover the analytic curves between samples with their full bounds.
            // Straight boundaries already have all the vertices we need.
            let mut covers = Vec::with_capacity(unique.len());
            for n in &unique {
                if n.is_curved || n.curve_segments.is_some() {
                    let [x, y, u, v] = n.bbox;
                    covers.push(std::borrow::Cow::Owned(vec![[x, y], [u, y], [u, v], [x, v]]));
                } else {
                    let mut points = std::borrow::Cow::Borrowed(n.pts.as_slice());
                    if contour_signed_area(&points) < 0. {
                        points.to_mut().reverse();
                    }
                    covers.push(points);
                }
            }
            let paths: Vec<&[_]> = covers.iter().map(|ring| ring.as_ref()).collect();
            solver.reinit_with_subj_and_clip(&paths, &local_clip);
            solver.overlay(OverlayRule::Difference, FillRule::NonZero).is_empty()
        } else {
            false
        };

        if inside {
            let Some((net, gross, _, curved)) = area_by_depth(&by_depth, &mut OverlayError::default(), &OverlayBudget::default(), #[cfg(any(test, feature = "test-probes"))] None)
            else {
                budget_exceeded = true;
                break;
            };
            total_net += net;
            total_gross += gross;
            used_curve_approx |= curved || comp_source_approx;
            if !need_world_contours {
                continue;
            }
        }

        // Keep i_overlay's shape hierarchy between levels. Only flatten for
        // consumers that actually need world-space contours.
        let mut pb = MAX_OVERLAY_CONIC_POINTS;
        let mut net_shapes = Vec::new();
        let mut gross = 0.;
        let mut curved = comp_source_approx;
        for (depth, level) in by_depth.iter().enumerate() {
            if level.is_empty() {
                continue;
            }
            let steps = compute_level_overlay_steps(level);
            let mut paths = Vec::with_capacity(level.len());
            for node in level {
                let Some((points, approx)) =
                    materialize_contour_node_for_overlay(node, steps, &mut pb)
                else {
                    budget_exceeded = true;
                    break;
                };
                curved |= approx;
                paths.push(points);
            }
            if budget_exceeded {
                break;
            }
            let paths: Vec<&[_]> = paths.iter().map(|ring| ring.as_ref()).collect();
            let shapes = if inside {
                solver.reinit_with_subj(&paths);
                solver.overlay(OverlayRule::Subject, FillRule::NonZero)
            } else {
                solver.reinit_with_subj_and_clip(&paths, &local_clip);
                solver.overlay(OverlayRule::Intersect, FillRule::NonZero)
            };
            if depth == 0 {
                if !inside {
                    gross = shapes_net_area_local(&shapes);
                }
                if need_world_contours {
                    gross_contours_world.extend(shapes_to_oriented_contours(&shapes, ox, oy));
                }
                net_shapes = shapes;
            } else if !shapes.is_empty() {
                let rule = if depth % 2 == 1 { OverlayRule::Difference } else { OverlayRule::Union };
                solver.reinit_with_subj_and_clip(&net_shapes, &shapes);
                net_shapes = solver.overlay(rule, FillRule::NonZero);
            }
        }
        if budget_exceeded {
            break;
        }
        if !inside {
            let net = shapes_net_area_local(&net_shapes);
            total_gross += gross;
            total_net += net;
            if gross > 0. || net > 0. {
                used_curve_approx |= curved;
            }
        }
        if need_world_contours {
            has_curved_world_contours |= curved && (inside || gross > 0. || !net_shapes.is_empty());
            net_contours_world.extend(shapes_to_oriented_contours(&net_shapes, ox, oy));
        }
    }

    if budget_exceeded {
        return ClippedModelRegion {
            gross_area: None,
            net_area: None,
            area_certainty: AreaCertainty::Partial,
            gross_contours_world: Vec::new(),
            net_contours_world: Vec::new(),
            has_curved_world_contours: false,
            degraded_reasons: vec!["conic_overlay_point_budget".to_string()],
        };
    }

    ClippedModelRegion {
        gross_area: Some(total_gross),
        net_area: Some(total_net),
        area_certainty: if used_curve_approx {
            AreaCertainty::Approximate
        } else {
            AreaCertainty::Exact
        },
        gross_contours_world,
        net_contours_world,
        has_curved_world_contours,
        degraded_reasons: Vec::new(),
    }
}

/// Options bundle for [`paperspace_measure_with_opts`].
#[derive(Debug, Clone, Copy, Default)]
pub struct PaperSpaceMeasureOpts<'a> {
    pub layers_filter: &'a [String],
    pub bbox_filter: Option<[f64; 4]>,
    pub include_nonplot_layers: bool,
    pub include_occluded: bool,
    pub unit_arg: Option<&'a str>,
    pub scale_arg: Option<f64>,
    pub gap_tol: Option<f64>,
}

/// Compatibility wrapper for untouched callers (`topology.rs`); delegates to
/// [`paperspace_measure_with_opts`].
#[allow(clippy::too_many_arguments)]
pub fn paperspace_measure_with_visibility(
    doc: &CadDocument,
    raw_layout: &str,
    scene_ps: &NormalizedScene,
    layers_filter: &[String],
    bbox_filter: Option<[f64; 4]>,
    include_nonplot_layers: bool,
    include_occluded: bool,
    unit_arg: Option<&str>,
    scale_arg: Option<f64>,
    gap_tol: Option<f64>,
) -> Result<(PaperSpaceMeasureBreakdown, LoopOverlaySummary), String> {
    paperspace_measure_with_opts(
        doc,
        raw_layout,
        scene_ps,
        &PaperSpaceMeasureOpts {
            layers_filter,
            bbox_filter,
            include_nonplot_layers,
            include_occluded,
            unit_arg,
            scale_arg,
            gap_tol,
        },
    )
}

fn union_poly_list_bbox(polys: &[Vec<[f64; 2]>]) -> Option<[f64; 4]> {
    polys.iter().filter_map(|p| bbox_from_points(p)).reduce(union_box)
}

/// Precompute model-space clip polygons for every viewport and, when viewports have
/// heterogeneous `VPLAYER` frozen-layer sets, partition `model_scene` area candidates once
/// into stitch-padded connected components so each frozen-layer set only collects and stitches
#[derive(Clone, PartialEq, Eq)]
struct PsBreakdownKey {
    host: PathBuf,
    version: FileVersion,
    raw_layout: String,
    include_nonplot: bool,
    include_occluded: bool,
    unit_arg: Option<String>,
    scale_bits: Option<u64>,
    gap_tol_bits: Option<u64>,
}

struct CachedPsBreakdown {
    key: PsBreakdownKey,
    value: (PaperSpaceMeasureBreakdown, LoopOverlaySummary),
}

static PS_BREAKDOWN_CACHE: OnceLock<Mutex<std::collections::VecDeque<CachedPsBreakdown>>> = OnceLock::new();
const MAX_PS_BREAKDOWN_CACHE: usize = 2;

pub(super) fn clear_ps_breakdown_cache() {
    if let Some(m) = PS_BREAKDOWN_CACHE.get() {
        m.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }
}

fn ps_breakdown_key(
    doc: &CadDocument,
    raw_layout: &str,
    scene_ps: &NormalizedScene,
    opts: &PaperSpaceMeasureOpts<'_>,
) -> Option<PsBreakdownKey> {
    if !opts.layers_filter.is_empty() || opts.bbox_filter.is_some() || scene_ps.path.is_empty() {
        return None;
    }
    if doc.block_records.iter().any(crate::fidelity_ext::is_xref_block) {
        return None;
    }
    let host = scene_host_path(Path::new(&scene_ps.path));
    if !host.is_file() {
        return None;
    }
    let version = FileVersion::read(&host, None).ok()?;
    Some(PsBreakdownKey {
        host,
        version,
        raw_layout: raw_layout.to_owned(),
        include_nonplot: opts.include_nonplot_layers,
        include_occluded: opts.include_occluded,
        unit_arg: opts.unit_arg.map(str::to_owned),
        scale_bits: opts.scale_arg.map(f64::to_bits),
        gap_tol_bits: opts.gap_tol.map(f64::to_bits),
    })
}

fn lookup_ps_breakdown(key: &PsBreakdownKey) -> Option<(PaperSpaceMeasureBreakdown, LoopOverlaySummary)> {
    let m = PS_BREAKDOWN_CACHE.get()?;
    let mut guard = m.lock().unwrap_or_else(|e| e.into_inner());
    let pos = guard.iter().position(|e| e.key == *key)?;
    let hit = guard.remove(pos)?;
    let cloned = hit.value.clone();
    guard.push_back(hit);
    Some(cloned)
}

fn store_ps_breakdown(key: PsBreakdownKey, value: &(PaperSpaceMeasureBreakdown, LoopOverlaySummary)) {
    let m = PS_BREAKDOWN_CACHE.get_or_init(|| Mutex::new(std::collections::VecDeque::with_capacity(MAX_PS_BREAKDOWN_CACHE)));
    let mut guard = m.lock().unwrap_or_else(|e| e.into_inner());
    guard.retain(|e| e.key != key);
    if guard.len() >= MAX_PS_BREAKDOWN_CACHE {
        guard.pop_front();
    }
    guard.push_back(CachedPsBreakdown { key, value: value.clone() });
}

fn resolve_model_scene_for_ps(
    doc: &CadDocument,
    scene_ps: &NormalizedScene,
) -> Result<Arc<NormalizedScene>, CadError> {
    let model = crate::model_layout_name(doc)
        .ok_or_else(|| CadError::invalid_args("Missing model space layout"))?;
    if let Some(sc) = try_cached_model_scene(doc, scene_ps, &model) {
        return Ok(sc);
    }
    // Carry the resolver's per-reference failure reasons into the shared
    // model too, otherwise a cycle becomes an unclassified missing XREF.
    if scene_ps.path.is_empty() {
        return build_normalized_scene_with_opts(doc, None, &model, false, &[])
            .map(Arc::new)
            .map_err(|e| CadError::from_message(&e));
    }
    let host = Path::new(&scene_ps.path);
    build_normalized_scene_exact_tracked(
        doc,
        TrackedSceneOpts {
            host,
            raw_layout: &model,
            auto_rotate: false,
            shx_dirs: &[],
            policy: &crate::fidelity_ext::current_xref_sandbox_policy(host),
        },
        &mut crate::fidelity_ext::XrefDependencies::default(),
    )
    .map(Arc::new)
}

fn try_cached_model_scene(
    doc: &CadDocument, scene_ps: &NormalizedScene, model: &str,
) -> Option<Arc<NormalizedScene>> {
    if scene_ps.path.is_empty() || doc.block_records.iter().any(crate::fidelity_ext::is_xref_block) {
        return None;
    }
    // A single-page PDF snapshot has an empty Model placeholder. Never cache it
    // as the first page when measuring independent sheets in the same process.
    let path = Path::new(&scene_ps.path);
    if !path.is_file() || (path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("pdf"))
        && doc.model_space_entities().next().is_none())
    {
        return None;
    }
    load_or_build_scene_with_rotate(&scene_ps.path, model, false).ok()
}

struct VpCullInput<'a> {
    model_scene: &'a NormalizedScene,
    active_vps_clipped: &'a [(&'a Viewport, Vec<Vec<[f64; 2]>>)],
    vp_frozen_sets: &'a [(HashSet<String>, Vec<String>)],
    layers_filter: &'a [String],
    gap_tol: Option<f64>,
    include_nonplot_layers: bool,
    include_occluded: bool,
}

/// Compute ModelSpace clip polygons and, when viewports have heterogeneous `VPLAYER` freezes,
/// cull disjoint ModelSpace sheets separately per frozen-layer visibility set so frozen or
/// non-plotting cross-sheet bridges never glue disjoint sheets into one stitching component.
fn precompute_vp_clips_and_candidates(
    input: &VpCullInput<'_>,
) -> (Vec<Option<Vec<Vec<[f64; 2]>>>>, HashMap<Vec<String>, Vec<usize>>) {
    let VpCullInput {
        model_scene,
        active_vps_clipped,
        vp_frozen_sets,
        layers_filter,
        gap_tol,
        include_nonplot_layers,
        include_occluded,
    } = *input;
    let vp_model_clips: Vec<Option<Vec<Vec<[f64; 2]>>>> = active_vps_clipped
        .iter()
        .map(|(vp, clip_paper_polys)| {
            let is_non_plan = !cad_kernel::transform::OrthoCamera3D::from_viewport(vp).is_top_down;
            if is_non_plan || vp.status.perspective {
                None
            } else {
                clip_paper_polys
                    .iter()
                    .map(|poly| viewport_model_clip(vp, poly))
                    .collect()
            }
        })
        .collect();
    let all_same_frozen = vp_frozen_sets.windows(2).all(|w| w[0].1 == w[1].1);
    if all_same_frozen
        || active_vps_clipped.len() <= 1
        || !collect_scene_input_degradations(model_scene).is_empty()
    {
        return (vp_model_clips, HashMap::new());
    }
    let mut clips_by_key: HashMap<Vec<String>, (&HashSet<String>, Vec<[f64; 4]>)> = HashMap::new();
    for (vp_idx, clips_opt) in vp_model_clips.iter().enumerate() {
        if let Some(cb) = clips_opt.as_deref().and_then(union_poly_list_bbox) {
            let (ref frozen_set, ref key) = vp_frozen_sets[vp_idx];
            clips_by_key
                .entry(key.clone())
                .or_insert_with(|| (frozen_set, Vec::new()))
                .1
                .push(cb);
        }
    }
    if clips_by_key.is_empty() {
        return (vp_model_clips, HashMap::new());
    }
    let med_text_h_world = median_text_height_world(model_scene);
    // Mirror `collect_scene_area_inputs`: apply the layer filter first, then let an
    // explicit selection override plot flags (`LayerTable::measure_entity`).
    let layer_set: HashSet<String> = layers_filter.iter().map(|s| s.to_ascii_lowercase()).collect();
    let base_rows: Vec<(usize, [f64; 4], String)> = model_scene
        .entities
        .iter()
        .enumerate()
        .filter(|(_, ent)| {
            ent.area_candidate()
                && ent.bbox.iter().all(|v| v.is_finite())
                && (layer_set.is_empty() || layer_set.contains(&ent.layer.to_ascii_lowercase()))
                && model_scene.layers.measure_entity(*ent, include_nonplot_layers, !layer_set.is_empty())
        })
        .map(|(idx, ent)| {
            let sc = model_scene.space_scale(&ent.space);
            let pad = gap_tol
                .filter(|gt| gt.is_finite() && *gt > 0.0)
                .map_or(0.0, |gt| gt * sc)
                .max(med_text_h_world * sc * 1e-2)
                .max(1e-12);
            let b = normalize_bbox(ent.bbox);
            let padded = [b[0] - pad, b[1] - pad, b[2] + pad, b[3] + pad];
            let bb = if padded.iter().all(|v| v.is_finite()) { padded } else { b };
            (idx, bb, ent.layer.to_ascii_lowercase())
        })
        .collect();
    // Keep hidden bridges out of the partition for unrelated layer freezes.
    // Nested masks may be hidden by an ancestor or a qualified XREF layer.
    let mut mask_layers = HashSet::new();
    let mut nested_mask = false;
    if !include_occluded && model_scene.occluded_entities_count != 0 {
        for mask in model_scene.entities.iter().filter(|e| e.etype == "WIPEOUT") {
            if !mask.insert_handle_path.is_empty() || mask.source_document_id != 0 {
                nested_mask = true;
                break;
            }
            mask_layers.insert(mask.layer.to_ascii_lowercase());
        }
    }
    let mut candidates_by_key = HashMap::with_capacity(clips_by_key.len());
    for (key, (frozen_set, clip_bbs)) in clips_by_key {
        let may_reveal = !frozen_set.is_empty() && (nested_mask || !frozen_set.is_disjoint(&mask_layers));
        let vis_rows: Vec<(usize, [f64; 4])> = base_rows
            .iter()
            // An external layer is addressed by its qualified host name. Keep
            // it for the path-aware check when collecting the actual contours.
            .filter(|(idx, _, layer_lower)| {
                let ent = &model_scene.entities[*idx];
                // A frozen mask can reveal a row hidden in the shared ModelSpace scene.
                (include_occluded || !ent.occluded_by_wipeout || may_reveal)
                    && (ent.source_document_id != 0 || !frozen_set.contains(layer_lower))
            })
            .map(|(idx, bb, _)| (*idx, *bb))
            .collect();
        let comps = partition_by_bounds(vis_rows.len(), 1e-4, |i| vis_rows[i].1);
        let mut indices = Vec::new();
        for comp in comps {
            let comp_bb = comp.iter().fold(vis_rows[comp[0]].1, |acc, &ci| union_box(acc, vis_rows[ci].1));
            if clip_bbs.iter().any(|&cb| boxes_intersect(comp_bb, cb)) {
                indices.extend(comp.iter().map(|&ci| vis_rows[ci].0));
            }
        }
        indices.sort_unstable();
        candidates_by_key.insert(key, indices);
    }
    (vp_model_clips, candidates_by_key)
}

// The breakdown owns the rows and visibility diagnostics. Return the remaining
// native overlay statistics alongside it so consumers never rebuild a mixed overlay.
pub fn paperspace_measure_with_opts(
    doc: &CadDocument,
    raw_layout: &str,
    scene_ps: &NormalizedScene,
    opts: &PaperSpaceMeasureOpts<'_>,
) -> Result<(PaperSpaceMeasureBreakdown, LoopOverlaySummary), String> {
    let ps_cache_key = ps_breakdown_key(doc, raw_layout, scene_ps, opts);
    if let Some(ref key) = ps_cache_key {
        if let Some(hit) = lookup_ps_breakdown(key) {
            return Ok(hit);
        }
    }
    let PaperSpaceMeasureOpts {
        layers_filter,
        bbox_filter,
        include_nonplot_layers,
        include_occluded,
        unit_arg,
        scale_arg,
        gap_tol,
    } = *opts;
    let explicit_to_m = cad_kernel::format_units::parse_explicit_unit_to_meters(unit_arg)?;
    let s_mult = match scale_arg {
        Some(s) if s.is_finite() && s > 0.0 => s,
        Some(s) => return Err(format!("InvalidScale: --scale must be finite and > 0 (got {s})")),
        None => 1.0,
    };
    let area_scale = s_mult * s_mult;
    let paper_units = resolve_space_units(doc, raw_layout);
    let model_units = resolve_drawing_units(doc);

    // Locate layout entities & collect viewport clip-boundary handles so clip definitions don't pollute `paper`.
    let layer_states = crate::build_layer_states(doc);
    let (_, _, raw_ps_ents, _) = crate::resolve_active_layout(doc, raw_layout, &layer_states)?;
    let mut vp_clip_handles: HashSet<u64> = HashSet::new();
    let mut active_vps: Vec<&Viewport> = Vec::new();
    for &e in &raw_ps_ents {
        if let EntityType::Viewport(vp) = e {
            if !vp.clip_boundary_handle.is_null() {
                vp_clip_handles.insert(vp.clip_boundary_handle.value());
            }
            if is_renderable_ps_viewport(vp) {
                active_vps.push(vp);
            }
        }
    }

    // 1. Native `paper` space ONLY (exclude projected `Layout:VP*` entities and clip boundary defs).
    let mut paper_rows = Vec::new();
    let mut paper_linear_length = 0.0_f64;
    let layer_set: HashSet<String> = layers_filter
        .iter()
        .map(|s| s.to_ascii_lowercase())
        .collect();
    let norm_bb = bbox_filter.map(normalize_bbox);
    let policy = length::LengthPolicy {
        include_nonplot: include_nonplot_layers,
        explicit_layer: !layer_set.is_empty(),
        include_occluded,
        bounds: norm_bb,
    };
    let mut paper_layer_lengths = HashMap::<String, f64>::new();
    for (index, ent) in scene_ps.entities.iter().enumerate() {
        if !ent.space.eq_ignore_ascii_case(raw_layout) {
            continue;
        }
        if ent.etype == "VIEWPORT" || vp_clip_handles.contains(&ent.handle) {
            continue;
        }
        if !layer_set.is_empty() && !layer_set.contains(&ent.layer.to_ascii_lowercase()) {
            continue;
        }
        if let Some(nb) = norm_bb {
            if !boxes_intersect(ent.bbox, nb) {
                continue;
            }
        }
        let contribution = policy.contribution(&scene_ps.layers, ent);
        if contribution.length > 0.0 {
            paper_linear_length += contribution.length;
            *paper_layer_lengths.entry(ent.layer.clone()).or_default() += contribution.length;
        }
        paper_rows.push(index);
    }
    let mut paper_summary = compute_closed_loops_with_all_opts_budgeted(
        scene_ps, layers_filter, bbox_filter, gap_tol, include_nonplot_layers,
        include_occluded, LoopWork::NativePaper(paper_rows),
    );
    for row in &mut paper_summary.rows {
        row.endpoint_cluster = row.origins.cluster_detail(scene_ps);
    }
    let net_before_rounding = paper_summary.total_net_area.map(|a| a * area_scale);
    let paper_block = PaperNativeMeasure {
        net_before_rounding,
        units: paper_units.name.clone(),
        units_source: paper_units.units_source.clone(),
        total_gross_area: paper_summary
            .total_gross_area
            .map(|a| cad_kernel::round_sig12(a * area_scale)),
        total_net_area: net_before_rounding.map(cad_kernel::round_sig12),
        total_linear_length: cad_kernel::round_sig12(paper_linear_length * s_mult),
        hatch_area: cad_kernel::round_sig12(paper_summary.hatch_area * area_scale),
        area_certainty: paper_summary.area_certainty,
    };

    // 2. ModelSpace scene & W2 unit chain for real-world ModelSpace area inside viewports.
    let model_scene = resolve_model_scene_for_ps(doc, scene_ps).map_err(|e| e.to_string())?;
    let model_unit_mismatch = crate::detect_unit_mismatch_from_texts(
        model_units.insunits_code,
        model_scene.unit_note_texts(include_occluded),
    );
    let model_unit_vote = crate::detect_declared_unit_vote_from_texts(
        model_scene.unit_note_texts(include_occluded),
        false,
    );
    let model_scene_evidence = model_scene.host_scale_evidence(None, include_occluded);
    let (model_to_m, _cal_scale, model_scale_source, model_m2_reason, _emit_warn) =
        crate::scale_consensus::resolve_m_per_cad_with_scene_evidence(
            explicit_to_m,
            scale_arg,
            model_units.insunits_code,
            model_units.to_meters,
            model_unit_mismatch.as_ref(),
            &model_unit_vote,
            &model_scene.dim_samples,
            model_scene.pdf_scale_provenance.as_ref(),
            &model_scene_evidence,
        );

    // Clip each viewport's paper clip polygon against `bbox_filter` (Issue #6.22) so
    // `viewports[]` and `model_visible_union` strictly obey `--bbox`.
    let norm_bbox_filter = bbox_filter.map(normalize_bbox);
    let clip_polygon_with_rect_2d = |poly: &[[f64; 2]], rect: [f64; 4]| -> Vec<Vec<[f64; 2]>> {
        if poly.len() < 3 {
            return Vec::new();
        }
        let mut px0 = f64::INFINITY;
        let mut py0 = f64::INFINITY;
        let mut px1 = f64::NEG_INFINITY;
        let mut py1 = f64::NEG_INFINITY;
        for &[x, y] in poly {
            px0 = px0.min(x);
            py0 = py0.min(y);
            px1 = px1.max(x);
            py1 = py1.max(y);
        }
        if px1 <= rect[0] || px0 >= rect[2] || py1 <= rect[1] || py0 >= rect[3] {
            return Vec::new();
        }
        if px0 >= rect[0] && py0 >= rect[1] && px1 <= rect[2] && py1 <= rect[3] {
            return vec![poly.to_vec()];
        }
        let ox = 0.5 * (rect[0] + rect[2]);
        let oy = 0.5 * (rect[1] + rect[3]);
        let subj: Vec<[f64; 2]> = poly.iter().map(|&[x, y]| [x - ox, y - oy]).collect();
        let clip_rect = vec![
            [rect[0] - ox, rect[1] - oy],
            [rect[2] - ox, rect[1] - oy],
            [rect[2] - ox, rect[3] - oy],
            [rect[0] - ox, rect[3] - oy],
        ];
        let shapes = FloatOverlay::<[f64; 2], i64>::from_subj_and_clip(&[subj], &[clip_rect])
            .overlay(OverlayRule::Intersect, FillRule::EvenOdd);
        let mut out = Vec::new();
        for shape in shapes {
            if let Some(outer) = shape.into_iter().next() {
                if outer.len() >= 3
                    && contour_signed_area(&outer).abs()
                        > cad_kernel::ScaleContext::area_zero_eps(rect)
                {
                    out.push(outer.into_iter().map(|[x, y]| [x + ox, y + oy]).collect());
                }
            }
        }
        out
    };
    let active_vps_clipped: Vec<(&Viewport, Vec<Vec<[f64; 2]>>)> = active_vps
        .into_iter()
        .filter_map(|vp| {
            let clip_paper = extract_vp_clip_polygon_paper(doc, vp).unwrap_or_else(|| {
                let x0 = vp.center.x - 0.5 * vp.width;
                let y0 = vp.center.y - 0.5 * vp.height;
                let x1 = vp.center.x + 0.5 * vp.width;
                let y1 = vp.center.y + 0.5 * vp.height;
                vec![[x0, y0], [x1, y0], [x1, y1], [x0, y1]]
            });
            let polys = if let Some(rect) = norm_bbox_filter {
                clip_polygon_with_rect_2d(&clip_paper, rect)
            } else {
                vec![clip_paper]
            };
            if polys.is_empty() {
                None
            } else {
                Some((vp, polys))
            }
        })
        .collect();

    let mut viewport_entries: Vec<ViewportMeasureEntry> = Vec::with_capacity(active_vps_clipped.len());
    let mut vp_clips = Vec::with_capacity(active_vps_clipped.len());
    let mut vp_gross_contours_world: Vec<Vec<[f64; 2]>> = Vec::new();
    let mut vp_net_contours_world: Vec<Vec<[f64; 2]>> = Vec::new();
    let mut any_vp_noding_degraded = false;
    let mut any_vp_curved_world_contours = false;

    // Precompute per-viewport frozen-layer sets & request-scoped prepared contour cache so
    // multiple viewports and `model_visible_union` sharing identical visibility reuse a single
    // open-segment stitching pass (zero unbounded cross-request caching).
    let vp_frozen_sets: Vec<(HashSet<String>, Vec<String>)> = active_vps_clipped
        .iter()
        .map(|(vp, _)| {
            let set = build_vp_frozen_set(doc, vp);
            let mut key: Vec<String> = set.iter().cloned().collect();
            key.sort();
            (set, key)
        })
        .collect();
    let all_same_frozen = vp_frozen_sets.windows(2).all(|w| w[0].1 == w[1].1);
    let need_world_contours = !all_same_frozen && active_vps_clipped.len() > 1;
    let mut last_use = HashMap::new();
    for (index, (_, key)) in vp_frozen_sets.iter().enumerate() {
        last_use.insert(key, index);
    }
    let mut prepared_cache = HashMap::new();
    let mut preparations = 0usize;
    let mut peak_sets = 0usize;
    let workspace = model_scene.estimate_loops_pre_bytes();
    let (vp_model_clips, mut candidates_by_key) = precompute_vp_clips_and_candidates(&VpCullInput {
        model_scene: &model_scene,
        active_vps_clipped: &active_vps_clipped,
        vp_frozen_sets: &vp_frozen_sets,
        layers_filter,
        gap_tol,
        include_nonplot_layers,
        include_occluded,
    });
    let mut first_vp_raw: Option<(Option<f64>, Option<f64>, AreaCertainty)> = None;

    for (vp_idx, (vp, _clip_paper_polys)) in active_vps_clipped.iter().enumerate() {
        let lambda = if vp.view_height.abs() > 1e-9 {
            (vp.height / vp.view_height).abs()
        } else {
            1.0
        };
        let twist_deg = cad_kernel::round_sig12(vp.twist_angle.to_degrees());

        let (ref vp_frozen, ref frozen_key) = vp_frozen_sets[vp_idx];
        let mut frozen_names: Vec<String> = vp_frozen
            .iter()
            .map(|k| model_scene.layers.canonical_name(k).to_string())
            .collect();
        frozen_names.sort();

        let is_non_plan = !cad_kernel::transform::OrthoCamera3D::from_viewport(vp).is_top_down;
        let is_perspective = vp.status.perspective;
        let mut vp_degraded = Vec::new();
        if is_non_plan {
            vp_degraded.push("non_plan_viewport".to_string());
        }
        if is_perspective {
            vp_degraded.push("perspective_viewport".to_string());
        }
        let clip_model_polys = vp_model_clips[vp_idx].clone();
        if clip_model_polys.as_ref().is_none_or(|v| v.is_empty()) {
            vp_degraded.push("viewport_model_clip_unavailable".to_string());
        }

        let (vp_gross_raw, vp_net_raw, vp_certainty) = if let Some(clips) = clip_model_polys.as_deref().filter(|v| !v.is_empty()) {
            crate::cache_version::check_cancelled()?;
            if !prepared_cache.contains_key(frozen_key) {
                let guard = crate::memory_budget::reserve("viewport contours", workspace)?;
                let cands = candidates_by_key.remove(frozen_key);
                let region = prepare_model_region_contours(
                    &model_scene, layers_filter,
                    &RegionPrepOpts { frozen_layers: vp_frozen, include_nonplot_layers, gap_tol, include_occluded },
                    cands,
                );
                prepared_cache.insert(frozen_key, (region, guard));
                preparations += 1;
                peak_sets = peak_sets.max(prepared_cache.len());
            }
            let vp_region = evaluate_clipped_model_region(
                &prepared_cache[frozen_key].0,
                clips,
                need_world_contours,
            );
            any_vp_curved_world_contours |= vp_region.has_curved_world_contours;
            vp_gross_contours_world.extend(vp_region.gross_contours_world);
            vp_net_contours_world.extend(vp_region.net_contours_world);
            vp_degraded.extend(vp_region.degraded_reasons);
            (vp_region.gross_area, vp_region.net_area, vp_region.area_certainty)
        } else {
            (None, None, AreaCertainty::Partial)
        };
        let clip_model_polys = clip_model_polys.unwrap_or_default();
        if need_world_contours && last_use[frozen_key] == vp_idx {
            prepared_cache.remove(frozen_key);
        }
        if vp_idx == 0 {
            first_vp_raw = Some((vp_gross_raw, vp_net_raw, vp_certainty));
        }
        if vp_gross_raw.is_none() || vp_net_raw.is_none() {
            any_vp_noding_degraded = true;
        }

        let vp_gross = vp_gross_raw.map(|a| cad_kernel::round_sig12(a * area_scale));
        let vp_net = vp_net_raw.map(|a| cad_kernel::round_sig12(a * area_scale));
        let vp_m2 = match (vp_net_raw, model_to_m) {
            (Some(n), Some(m)) => Some(cad_kernel::round_sig12(n * area_scale * m * m)),
            _ => None,
        };
        let vp_m2_reason = if vp_m2.is_none() {
            if vp_net.is_none() {
                Some(crate::derive_area_m2_unavailable_reason(
                    &vp_degraded,
                    model_m2_reason.clone(),
                ))
            } else {
                model_m2_reason.clone()
            }
        } else {
            None
        };

        let scale_ratio = match (paper_units.to_meters, explicit_to_m.or(model_units.to_meters)) {
            (Some(mp), Some(mm)) if mm > 0.0 => format_viewport_scale_ratio(lambda * (mp / mm)),
            _ => "unknown".to_owned(),
        };
        let (paper_proj_gross, paper_proj_net) = if is_non_plan || is_perspective {
            (None, None)
        } else {
            (
                vp_gross_raw.map(|g| cad_kernel::round_sig12(g * lambda * lambda)),
                vp_net_raw.map(|n| cad_kernel::round_sig12(n * lambda * lambda)),
            )
        };

        let clip_model_out: Vec<[f64; 2]> = clip_model_polys
            .first()
            .map(|c| {
                c.iter()
                    .map(|&[x, y]| [cad_kernel::round_sig12(x), cad_kernel::round_sig12(y)])
                    .collect()
            })
            .unwrap_or_default();
        vp_clips.extend(clip_model_polys);

        viewport_entries.push(ViewportMeasureEntry {
            handle: format!("{:X}", vp.common.handle.value()),
            id: vp.id,
            scale_ratio,
            lambda: cad_kernel::round_sig12(lambda),
            twist_deg,
            clip_model_polygon: clip_model_out,
            model: ViewportModelArea {
                units: model_units.name.clone(),
                units_source: model_units.units_source.clone(),
                total_gross_area: vp_gross,
                total_net_area: vp_net,
                total_net_area_m2: vp_m2,
                area_m2_unavailable_reason: vp_m2_reason,
                scale_source: model_scale_source.clone(),
                area_certainty: vp_certainty,
            },
            paper_projected_gross_area: paper_proj_gross,
            paper_projected_net_area: paper_proj_net,
            frozen_layers_in_vp: frozen_names,
            degraded_reasons: vp_degraded,
        });
    }

    // 3. `model_visible_union`: union of all active viewport clip windows in ModelSpace (zero double-counting).
    crate::cad_trace!(
        "area.viewport_summary",
        "viewports" => vp_clips.len(),
        "preparations" => preparations,
        "peak_sets" => peak_sets,
    );
    let (union_gross_raw, union_net_raw, union_certainty) = if viewport_entries.is_empty() {
        (Some(0.0), Some(0.0), AreaCertainty::Exact)
    } else if any_vp_noding_degraded {
        let worst_vp = viewport_entries
            .iter()
            .fold(AreaCertainty::Exact, |acc, vp| acc.combine(vp.model.area_certainty));
        (None, None, worst_vp.combine(AreaCertainty::Partial))
    } else if viewport_entries.len() == 1 {
        first_vp_raw.unwrap_or((Some(0.0), Some(0.0), AreaCertainty::Exact))
    } else if all_same_frozen {
        let prepared = &prepared_cache[&vp_frozen_sets[0].1].0;
        let reg = evaluate_clipped_model_region(prepared, &vp_clips, false);
        (reg.gross_area, reg.net_area, reg.area_certainty)
    } else {
        // Heterogeneous VPLAYER freezes across viewports: union the already-clipped
        // oriented world contours across all viewports using a shared local centroid,
        // guaranteeing zero double-counting even when different VPs freeze overlapping layers.
        let union_oriented_area = |contours: &[Vec<[f64; 2]>]| -> f64 {
            if contours.is_empty() {
                return 0.0;
            }
            let mut sx = 0.0_f64;
            let mut sy = 0.0_f64;
            let mut cnt = 0usize;
            for c in contours {
                for &[x, y] in c {
                    if x.is_finite() && y.is_finite() {
                        sx += x;
                        sy += y;
                        cnt += 1;
                    }
                }
            }
            if cnt == 0 {
                return 0.0;
            }
            let mx = sx / (cnt as f64);
            let my = sy / (cnt as f64);
            let shifted: Vec<Vec<[f64; 2]>> = contours
                .iter()
                .map(|c| c.iter().map(|&[x, y]| [x - mx, y - my]).collect())
                .collect();
            let shapes = FloatOverlay::<[f64; 2], i64>::from_subj(&shifted)
                .overlay(OverlayRule::Subject, FillRule::NonZero);
            shapes_net_area_local(&shapes).max(0.0)
        };
        let mut worst_vp = viewport_entries
            .iter()
            .fold(AreaCertainty::Exact, |acc, vp| acc.combine(vp.model.area_certainty));
        if any_vp_curved_world_contours {
            worst_vp = worst_vp.combine(AreaCertainty::Approximate);
        }
        (
            Some(union_oriented_area(&vp_gross_contours_world)),
            Some(union_oriented_area(&vp_net_contours_world)),
            worst_vp,
        )
    };

    let union_gross = union_gross_raw.map(|a| cad_kernel::round_sig12(a * area_scale));
    let union_net = union_net_raw.map(|a| cad_kernel::round_sig12(a * area_scale));
    let union_m2 = match (union_net_raw, model_to_m) {
        (Some(n), Some(m)) => Some(cad_kernel::round_sig12(n * area_scale * m * m)),
        _ => None,
    };
    let mut combined_degraded_reasons = std::mem::take(&mut paper_summary.degraded_reasons);
    merge_viewport_reasons(
        &mut combined_degraded_reasons,
        viewport_entries.iter().map(|vp| vp.degraded_reasons.as_slice()),
    );
    if any_vp_noding_degraded
        && !combined_degraded_reasons
            .iter()
            .any(|r| crate::DegradedReasonKind::classify(r).m2_unavailable_code().is_some())
    {
        combined_degraded_reasons.push("viewport_model_loops_incomplete".to_string());
    }
    let union_m2_reason = if union_m2.is_none() {
        if union_net.is_none() {
            Some(crate::derive_area_m2_unavailable_reason(
                &combined_degraded_reasons,
                model_m2_reason,
            ))
        } else {
            model_m2_reason
        }
    } else {
        None
    };
    let combined_loops_incomplete = paper_summary.loops_incomplete || any_vp_noding_degraded;
    let combined_degraded =
        paper_summary.degraded || combined_loops_incomplete || !combined_degraded_reasons.is_empty();
    let mut combined_area_certainty = paper_summary.area_certainty;
    for vp in &viewport_entries {
        combined_area_certainty = combined_area_certainty.combine(vp.model.area_certainty);
    }
    if !viewport_entries.is_empty() {
        combined_area_certainty = combined_area_certainty.combine(union_certainty);
    }

    let out = (PaperSpaceMeasureBreakdown {
        paper: paper_block,
        viewports: viewport_entries,
        model_visible_union: ViewportModelArea {
            units: model_units.name,
            units_source: model_units.units_source,
            total_gross_area: union_gross,
            total_net_area: union_net,
            total_net_area_m2: union_m2,
            area_m2_unavailable_reason: union_m2_reason,
            scale_source: model_scale_source,
            area_certainty: union_certainty,
        },
        paper_rows: std::mem::take(&mut paper_summary.rows),
        paper_clip_handles: vp_clip_handles,
        paper_layer_lengths,
        paper_loops_incomplete: combined_loops_incomplete,
        paper_degraded: combined_degraded,
        paper_degraded_reasons: combined_degraded_reasons,
        paper_excluded_nonplot_layers: std::mem::take(&mut paper_summary.excluded_nonplot_layers),
        combined_area_certainty,
    }, paper_summary);
    if let Some(key) = ps_cache_key {
        store_ps_breakdown(key, &out);
    }
    Ok(out)
}

/// Options bundle for [`extract_closed_loops_with_opts`].
#[derive(Debug, Clone, Copy)]
pub struct LoopExtractOpts<'a> {
    pub auto_rotate: bool,
    pub layers: &'a [String],
    pub bbox: Option<[f64; 4]>,
    pub min_area: f64,
    pub include_vertices: bool,
    pub limit: usize,
    pub unit_arg: Option<&'a str>,
    pub scale_arg: Option<f64>,
    pub include_nonplot_layers: bool,
    pub gap_tol: Option<f64>,
    pub include_occluded: bool,
}

impl Default for LoopExtractOpts<'_> {
    fn default() -> Self {
        Self {
            auto_rotate: true,
            layers: &[],
            bbox: None,
            min_area: 0.0,
            include_vertices: false,
            limit: 0,
            unit_arg: None,
            scale_arg: None,
            include_nonplot_layers: false,
            gap_tol: None,
            include_occluded: false,
        }
    }
}

fn finalize_paperspace_loop_rows(
    scene: &NormalizedScene,
    mut loops: Vec<ClosedLoopRow>,
    min_area: f64,
    limit: usize,
    s_mult: f64,
    include_vertices: bool,
) -> (Vec<ClosedLoopRow>, usize, usize, usize) {
    loops.retain(|lp| lp.area >= min_area);
    let (clustered, holes) = loop_evidence_counts(&loops);
    let total = loops.len();
    if limit != 0 {
        loops.truncate(limit);
    }
    let area_scale = s_mult * s_mult;
    for row in &mut loops {
        row.measurement = Some(row.measure_row(scene, s_mult));
        row.touching_hole_candidate = row.origins.hole_detail(scene);
        row.area = cad_kernel::round_sig12(row.area * area_scale);
        row.perimeter = cad_kernel::round_sig12(row.perimeter * s_mult);
        row.area_m2 = None;
        if !include_vertices {
            row.vertices = Vec::new();
        }
    }
    (loops, total, clustered, holes)
}

/// Extract closed loops with structured options (`LoopExtractOpts`).
pub fn extract_closed_loops_with_opts(
    path: &str,
    layout: &str,
    opts: &LoopExtractOpts<'_>,
) -> Result<ClosedLoopsResult, String> {
    let LoopExtractOpts {
        auto_rotate,
        layers,
        bbox,
        min_area,
        include_vertices,
        limit,
        unit_arg,
        scale_arg,
        include_nonplot_layers,
        gap_tol,
        include_occluded,
    } = *opts;
    let gap_tol = crate::error_classify::validate_gap_tol(gap_tol)?;
    let min_area = crate::error_classify::validate_finite_nonneg("--min-area", Some(min_area))?.unwrap_or(0.0);
    let explicit_to_m = cad_kernel::format_units::parse_explicit_unit_to_meters(unit_arg)?;
    let s_mult = match scale_arg {
        Some(s) if s.is_finite() && s > 0.0 => s,
        Some(s) => return Err(format!("InvalidScale: --scale must be finite and > 0 (got {s})")),
        None => 1.0,
    };
    let (cached_doc, _, version) = crate::doc_loader::load_versioned_doc(path, None)?;
    let (effective_layout, layout_selection_reason, active_layout_per_tilemode) = {
        let doc = &cached_doc.doc;
        let layer_states = crate::build_layer_states(doc);
        crate::resolve_measure_layout_with_reason(doc, layout, &layer_states)?
    };
    let scene = load_scene_snapshot(path, &effective_layout, auto_rotate, Some((&cached_doc, version)))?;
    let mut res = if !scene.is_model_space {
        let (bd, native) = paperspace_measure_with_opts(
            &cached_doc.doc,
            &effective_layout,
            &scene,
            &PaperSpaceMeasureOpts {
                layers_filter: layers,
                bbox_filter: bbox,
                include_nonplot_layers,
                include_occluded,
                unit_arg,
                scale_arg,
                gap_tol,
            },
        )?;
        let (loops, total, clustered, holes) =
            finalize_paperspace_loop_rows(&scene, bd.paper_rows, min_area, limit, s_mult, include_vertices);
        ClosedLoopsResult {
            ok: true,
            active_layout: scene.active_layout.clone(),
            layout_selection_reason: String::new(),
            active_layout_per_tilemode: None,
            units: scene.units.clone(),
            units_source: scene.units.units_source.clone(),
            total,
            returned: loops.len(),
            truncated: loops.len() < total,
            loops_incomplete: bd.paper_loops_incomplete,
            degraded: bd.paper_degraded,
            degraded_reasons: bd.paper_degraded_reasons,
            area_certainty: bd.combined_area_certainty,
            net_area_error: NetAreaError::new(
                bd.paper.net_before_rounding, bd.paper.total_net_area, bd.paper.area_certainty,
            ).with_union(native.overlay_error, s_mult),
            excluded_nonplot_layers: bd.paper_excluded_nonplot_layers,
            total_gross_area: bd.paper.total_gross_area,
            total_net_area: bd.paper.total_net_area,
            total_gross_area_lower_bound: None,
            total_net_area_lower_bound: None,
            hatch_area: bd.paper.hatch_area,
            total_net_area_m2: None,
            total_net_area_m2_declared: None,
            total_area_scope: (min_area > 0.0).then(|| "unfiltered_geometry".to_owned()),
            calibrated_scale: None,
            measure_scale: scale_arg,
            scale_source: bd.paper.units_source.clone(),
            header_insunits_area_m2: None,
            area_m2_confidence: "unavailable".to_string(),
            meters_per_scaled_unit: None,
            scale_zones: Vec::new(),
            area_m2_unavailable_reason: Some("paperspace_sheet_units_not_building_m2".to_string()),
            unit_mismatch_warning: None,
            loops,
            clustered_loop_count: clustered,
            touching_hole_candidate_count: std::num::NonZeroUsize::new(holes),
            paper: Some(bd.paper),
            viewports: Some(bd.viewports),
            model_visible_union: Some(bd.model_visible_union),
            gap_tol_applied: native.gap_tol_applied,
            gap_snapped_count: native.gap_tol_applied.map(|_| native.gap_snapped_count),
            partial_reasons: native.partial_reasons,
            loop_work_used: native.loop_work_used,
            loop_work_limit: native.loop_work_limit,
            loop_elapsed_ms: native.loop_elapsed_ms,
        }
    } else {
        drop(cached_doc);
        scaled_closed_loops(
            &scene, layers, bbox, min_area, include_vertices, limit, include_nonplot_layers,
            gap_tol, include_occluded, explicit_to_m, scale_arg,
        )
    };
    res.layout_selection_reason = layout_selection_reason;
    res.active_layout_per_tilemode = active_layout_per_tilemode;
    scene.append_doc_reasons(&mut res.degraded_reasons);
    res.degraded |= !res.degraded_reasons.is_empty();
    if crate::has_doc_completeness_degradation(&res.degraded_reasons) {
        if let Some(g) = res.total_gross_area.take() {
            res.total_gross_area_lower_bound = Some(g);
        }
        res.total_net_area = None;
        res.net_area_error = NetAreaError::new(None, None, AreaCertainty::Unavailable);
        res.total_net_area_lower_bound = None;
        res.total_net_area_m2 = None;
        res.total_net_area_m2_declared = None;
        res.header_insunits_area_m2 = None;
        res.area_m2_confidence = "unavailable".to_string();
        res.area_m2_unavailable_reason = Some(crate::derive_area_m2_unavailable_reason(
            &res.degraded_reasons,
            res.area_m2_unavailable_reason.take(),
        ));
        res.scale_zones.clear();
        res.loops_incomplete = true;
        res.area_certainty = res.area_certainty.combine(if res.total == 0 {
            AreaCertainty::Unavailable
        } else {
            AreaCertainty::Partial
        });
    }

    Ok(res)
}

/// Compatibility wrapper for untouched CLI/MCP/PyO3 callers; delegates to
/// [`extract_closed_loops_with_opts`].
#[allow(clippy::too_many_arguments)]
pub fn extract_closed_loops_rs_with_all_opts(
    path: &str,
    layout: &str,
    auto_rotate: bool,
    layers: &[String],
    bbox: Option<[f64; 4]>,
    min_area: f64,
    include_vertices: bool,
    limit: usize,
    unit_arg: Option<&str>,
    scale_arg: Option<f64>,
    include_nonplot_layers: bool,
    gap_tol: Option<f64>,
    include_occluded: bool,
) -> Result<ClosedLoopsResult, String> {
    extract_closed_loops_with_opts(
        path,
        layout,
        &LoopExtractOpts {
            auto_rotate,
            layers,
            bbox,
            min_area,
            include_vertices,
            limit,
            unit_arg,
            scale_arg,
            include_nonplot_layers,
            gap_tol,
            include_occluded,
        },
    )
}

/// Public API 3: Extract closed polygon loops (`auto_rotate = true`).
pub fn extract_closed_loops_rs(
    path: &str,
    layout: &str,
    layers: &[String],
    bbox: Option<[f64; 4]>,
    min_area: f64,
    include_vertices: bool,
    limit: usize,
) -> Result<ClosedLoopsResult, String> {
    extract_closed_loops_with_opts(
        path,
        layout,
        &LoopExtractOpts {
            auto_rotate: true,
            layers,
            bbox,
            min_area,
            include_vertices,
            limit,
            ..LoopExtractOpts::default()
        },
    )
}

/// Lightweight PaperSpace viewport scope descriptor computed directly from layout entities
/// without stitching ModelSpace closed loops.
#[derive(Debug, Clone, Serialize)]
pub struct PaperViewportDescriptor {
    pub layout: String,
    pub handle: String,
    pub id: i16,
    pub scale_ratio: String,
    pub lambda: f64,
    pub twist_deg: f64,
    pub non_plan: bool,
    pub perspective: bool,
    pub paper_bbox: [f64; 4],
    pub clip_model_polygon: Vec<[f64; 2]>,
    pub clip_model_bbox: Option<[f64; 4]>,
    pub frozen_layers_in_vp: Vec<String>,
}

fn build_layer_canon_map(doc: &CadDocument) -> HashMap<String, String> {
    let mut map = HashMap::with_capacity(doc.layers.len());
    for l in doc.layers.iter() {
        map.entry(l.name.to_ascii_lowercase())
            .or_insert_with(|| l.name.clone());
    }
    map
}

fn collect_layout_viewports(
    doc: &CadDocument,
    layer_states: &HashMap<String, crate::LayerState>,
    canon_layers: &HashMap<String, String>,
    raw_layout: &str,
) -> Result<Vec<PaperViewportDescriptor>, crate::CadError> {
    let (_, block, raw_ents, _) =
        crate::resolve_active_layout(doc, raw_layout, layer_states).map_err(crate::CadError::runtime)?;
    if Some(block) == crate::model_block_handle(doc) {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    for e in raw_ents {
        let EntityType::Viewport(vp_box) = e else {
            continue;
        };
        let vp: &Viewport = vp_box.as_ref();
        if !is_renderable_ps_viewport(vp) {
            continue;
        }
        let clip_paper = extract_vp_clip_polygon_paper(doc, vp).unwrap_or_else(|| {
            let x0 = vp.center.x - 0.5 * vp.width;
            let y0 = vp.center.y - 0.5 * vp.height;
            let x1 = vp.center.x + 0.5 * vp.width;
            let y1 = vp.center.y + 0.5 * vp.height;
            vec![[x0, y0], [x1, y0], [x1, y1], [x0, y1]]
        });
        let paper_bbox = bbox_from_points(&clip_paper).unwrap_or([0.0; 4]);
        let lambda = if vp.view_height.abs() > 1e-9 {
            (vp.height / vp.view_height).abs()
        } else {
            1.0
        };
        let twist_deg = cad_kernel::round_sig12(vp.twist_angle.to_degrees());
        let non_plan = !cad_kernel::transform::OrthoCamera3D::from_viewport(vp).is_top_down;
        let perspective = vp.status.perspective;
        let clip_model_polygon = if non_plan || perspective {
            Vec::new()
        } else {
            viewport_model_clip(vp, &clip_paper).unwrap_or_default()
        };
        let clip_model_bbox = if clip_model_polygon.len() >= 3 {
            bbox_from_points(&clip_model_polygon)
        } else {
            None
        };
        let mut frozen_layers_in_vp: Vec<String> = build_vp_frozen_set(doc, vp)
            .into_iter()
            .map(|low| canon_layers.get(&low).cloned().unwrap_or(low))
            .collect();
        frozen_layers_in_vp.sort();
        out.push(PaperViewportDescriptor {
            layout: raw_layout.to_owned(),
            handle: format!("{:X}", vp.common.handle.value()),
            id: vp.id,
            scale_ratio: format_viewport_scale_ratio(lambda),
            lambda: cad_kernel::round_sig12(lambda),
            twist_deg,
            non_plan,
            perspective,
            paper_bbox,
            clip_model_polygon,
            clip_model_bbox,
            frozen_layers_in_vp,
        });
    }
    Ok(out)
}

/// Extract PaperSpace viewport clip polygons and frozen layer lists for `layout`
/// (or across all non-Model layouts when `layout` equals `"all"`).
pub fn extract_paperspace_viewports(
    doc: &CadDocument,
    layout: &str,
) -> Result<Vec<PaperViewportDescriptor>, crate::CadError> {
    let layer_states = crate::build_layer_states(doc);
    let canon_layers = build_layer_canon_map(doc);
    if layout.eq_ignore_ascii_case("all") {
        let model = crate::model_block_handle(doc);
        let mut all = Vec::new();
        for (raw_name, block) in crate::collect_layouts(doc) {
            if Some(block) != model {
                all.extend(collect_layout_viewports(
                    doc,
                    &layer_states,
                    &canon_layers,
                    &raw_name,
                )?);
            }
        }
        return Ok(all);
    }
    let (active_layout, _, _, _) =
        crate::resolve_active_layout(doc, layout, &layer_states).map_err(crate::CadError::runtime)?;
    collect_layout_viewports(doc, &layer_states, &canon_layers, &active_layout)
}

/// Name of a counted reason such as `unresolved_block_refs` in `unresolved_block_refs(2)`.
fn counted_reason_name(reason: &str) -> Option<&str> {
    let (name, rest) = reason.split_once('(')?;
    let count = rest.strip_suffix(')')?;
    (!name.is_empty() && !count.is_empty() && count.bytes().all(|b| b.is_ascii_digit()))
        .then_some(name)
}

/// Fold every viewport's reasons into the layout's reasons.
///
/// The paper scene walks the ModelSpace once per viewport, so its counted reasons
/// (`unresolved_block_refs(N)`, `missing_xrefs(N)`, `block_cycle_refs(N)`, ...) already total
/// every viewport. A viewport's model region does not walk on its own: its input reasons come
/// from the single ModelSpace scene shared by every viewport (`prepare_model_region_contours`
/// via `collect_view_input_degradations`), so each viewport repeats that one walk's count, less
/// what it freezes. Adding it beside the layout's total would publish two different counts for
/// one cause, so the layout's count wins. A counted kind the layout lacks (the paper walk never
/// reached it) is published once with the largest viewport count at the position it first
/// appeared; summing would multiply the one ModelSpace walk by the viewport count. Every other
/// reason is added once.
fn merge_viewport_reasons<'a>(
    layout: &mut Vec<String>,
    viewports: impl IntoIterator<Item = &'a [String]>,
) {
    let layout_kinds: std::collections::HashSet<String> = layout
        .iter()
        .filter_map(|r| counted_reason_name(r).map(str::to_owned))
        .collect();
    // Viewport-only counted kind -> (index in `layout`, largest viewport count).
    let mut largest: std::collections::HashMap<String, (usize, usize)> = Default::default();
    for reason in viewports.into_iter().flatten() {
        match counted_reason_name(reason) {
            Some(name) if layout_kinds.contains(name) => {}
            Some(name) => {
                // `counted_reason_name` admits only ASCII digits, so a failed parse is overflow.
                let count = reason[name.len() + 1..reason.len() - 1]
                    .parse::<usize>()
                    .unwrap_or(usize::MAX);
                if let Some((_, max)) = largest.get_mut(name) {
                    *max = (*max).max(count);
                } else {
                    largest.insert(name.to_owned(), (layout.len(), count));
                    layout.push(String::new());
                }
            }
            None if layout.contains(reason) => {}
            None => layout.push(reason.clone()),
        }
    }
    for (name, (index, max)) in largest {
        layout[index] = format!("{name}({max})");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use acadrust::entities::{LwPolyline, LwVertex};
    use acadrust::tables::Layer;

    fn add_rect(doc: &mut CadDocument, layer: &str, x0: f64, y0: f64, w: f64, h: f64) -> acadrust::Handle {
        let mut p = LwPolyline::new();
        p.common.layer = layer.to_string();
        p.is_closed = true;
        p.vertices = vec![
            LwVertex::from_coords(x0, y0),
            LwVertex::from_coords(x0 + w, y0),
            LwVertex::from_coords(x0 + w, y0 + h),
            LwVertex::from_coords(x0, y0 + h),
        ];
        doc.add_entity(EntityType::LwPolyline(p)).unwrap()
    }

    #[test]
    fn counted_reason_name_accepts_only_whole_decimal_counts() {
        assert_eq!(counted_reason_name("unresolved_block_refs(2)"), Some("unresolved_block_refs"));
        assert_eq!(counted_reason_name("missing_xrefs(0)"), Some("missing_xrefs"));
        assert_eq!(
            counted_reason_name(&format!("block_cycle_refs({})", usize::MAX)),
            Some("block_cycle_refs"),
        );
        for raw in [
            "unresolved_block_refs",
            "unresolved_block_refs()",
            "unresolved_block_refs(-1)",
            "unresolved_block_refs(2",
            "unresolved_block_refs(2) ",
            "(2)",
            "ctb_unreadable(a.ctb: 404)",
            "unresolved_block_refs(1e3)",
            "viewport_model_loops_incomplete",
        ] {
            assert_eq!(counted_reason_name(raw), None, "{raw}");
        }
    }

    #[test]
    fn viewport_reasons_keep_the_layout_count_of_each_counted_kind() {
        let mut layout = vec!["unresolved_block_refs(2)".to_string(), "missing_xrefs(4)".to_string()];
        let first = [
            "unresolved_block_refs(1)".to_string(),
            "missing_xrefs(2)".to_string(),
            "block_cycle_refs(1)".to_string(),
            "unresolved_curve_containment".to_string(),
        ];
        let third = ["block_cycle_refs(3)".to_string()];
        merge_viewport_reasons(&mut layout, [&first[..], &first[..], &third[..]]);
        // The layout's counted kinds keep its own totals; a kind only the viewports report takes
        // the largest viewport count (max(1, 1, 3)), never the first one and never a sum.
        assert_eq!(
            layout,
            [
                "unresolved_block_refs(2)",
                "missing_xrefs(4)",
                "block_cycle_refs(3)",
                "unresolved_curve_containment",
            ],
        );

        // Nothing from the paper scene: a single viewport's reasons are published once as-is.
        let mut empty = Vec::new();
        merge_viewport_reasons(&mut empty, [&first[..], &[][..]]);
        assert_eq!(empty, first);

        // No viewports at all leaves the layout untouched.
        let mut untouched = vec!["unresolved_block_refs(2)".to_string()];
        merge_viewport_reasons(&mut untouched, std::iter::empty::<&[String]>());
        assert_eq!(untouched, ["unresolved_block_refs(2)"]);
    }

    #[test]
    fn viewport_only_counted_kinds_are_never_multiplied_by_the_viewport_count() {
        // Every viewport repeats the one ModelSpace walk's reasons: N identical copies publish
        // the count once, exactly as when there is a single viewport.
        let shared = ["unresolved_block_refs(1)".to_string(), "missing_xrefs(2)".to_string()];
        for n in [1, 2, 5] {
            let mut layout = Vec::new();
            merge_viewport_reasons(&mut layout, std::iter::repeat(&shared[..]).take(n));
            assert_eq!(layout, shared, "{n} viewports");
        }

        // Two different viewport-only kinds interleaved with plain reasons keep first-seen order.
        let mut layout = vec!["unresolved_curve_containment".to_string()];
        merge_viewport_reasons(
            &mut layout,
            [
                &["missing_xrefs(2)".to_string(), "unresolved_curve_containment".to_string()][..],
                &["block_cycle_refs(1)".to_string(), "missing_xrefs(3)".to_string()][..],
                &["conic_overlay_point_budget".to_string(), "block_cycle_refs(4)".to_string()][..],
            ],
        );
        assert_eq!(
            layout,
            [
                "unresolved_curve_containment",
                "missing_xrefs(3)",
                "block_cycle_refs(4)",
                "conic_overlay_point_budget",
            ],
        );

        // The largest count wins at the extremes, and an over-long digit run counts as usize::MAX.
        let mut huge = Vec::new();
        let max = format!("missing_xrefs({})", usize::MAX);
        merge_viewport_reasons(
            &mut huge,
            [
                &[max.clone()][..],
                &["missing_xrefs(7)".to_string()][..],
                &["block_cycle_refs(99999999999999999999999999)".to_string()][..],
            ],
        );
        assert_eq!(huge, [max, format!("block_cycle_refs({})", usize::MAX)]);
    }

    fn ensure_layer(doc: &mut CadDocument, name: &str) -> acadrust::Handle {
        if let Some(l) = doc.layers.get(name) {
            return l.handle;
        }
        let mut l = Layer::new(name);
        l.handle = doc.allocate_handle();
        let h = l.handle;
        doc.layers.add(l).unwrap();
        h
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum GhostRef {
        /// A missing block definition inserted on GHOST.
        Missing,
        /// A missing block definition inserted on explicit layer DOORS inside block OUTER, whose
        /// INSERT sits on GHOST: freezing GHOST skips OUTER and everything in it.
        NestedMissing,
        /// An unresolved XREF inserted on GHOST, directly or through a block.
        Xref,
        NestedXref,
        /// A chain reaching the walker's depth guard before its final lookup.
        Depth,
    }

    /// A 10x10 square on layer 0 plus a dangling reference reached through layer GHOST, seen
    /// through two viewports over the same model window; `frozen[i]` freezes GHOST in viewport
    /// `i`. `kind` picks the dangling reference.
    fn ghost_reference_case(
        frozen: [bool; 2],
        kind: GhostRef,
    ) -> (CadDocument, NormalizedScene, PaperSpaceMeasureBreakdown) {
        let doc = ghost_document(frozen, kind);
        let paper = build_normalized_scene_with_opts(&doc, None, "Layout1", false, &[]).unwrap();
        let (bd, _) =
            paperspace_measure_with_opts(&doc, "Layout1", &paper, &Default::default()).unwrap();
        (doc, paper, bd)
    }

    fn ghost_document(frozen: [bool; 2], kind: GhostRef) -> CadDocument {
        let mut doc = CadDocument::new();
        let ghost = ensure_layer(&mut doc, "GHOST");
        add_rect(&mut doc, "0", 0., 0., 10., 10.);
        if matches!(kind, GhostRef::Xref | GhostRef::NestedXref) {
            let mut xr = acadrust::tables::BlockRecord::new("XR");
            xr.handle = doc.allocate_handle();
            xr.flags.is_xref = true;
            doc.block_records.add(xr).unwrap();
        }
        let mut name = match kind {
            GhostRef::Xref | GhostRef::NestedXref => "XR".to_owned(),
            _ => "MISSING".to_owned(),
        };
        let levels = match kind {
            GhostRef::NestedMissing | GhostRef::NestedXref => 1,
            GhostRef::Depth => MAX_BLOCK_DEPTH,
            _ => 0,
        };
        if levels > 0 {
            ensure_layer(&mut doc, "DOORS");
        }
        for i in 0..levels {
            let mut inner = acadrust::entities::Insert::new(&name, acadrust::Vector3::ZERO);
            inner.common.layer = "Doors".into();
            let h = doc.add_entity(EntityType::Insert(Box::new(inner))).unwrap();
            // A sibling on a different layer must not inflate the recovered
            // area from 100 to 104 when the enclosing INSERT is frozen.
            let sibling = (kind == GhostRef::NestedXref)
                .then(|| add_rect(&mut doc, "DOORS", 7., 0., 2., 2.));
            if let Some(ms) = doc.block_records.get_mut("*Model_Space") {
                ms.entity_handles.retain(|e| *e != h && Some(*e) != sibling);
            }
            name = format!("OUTER{i}");
            let mut outer = acadrust::tables::BlockRecord::new(&name);
            outer.handle = doc.allocate_handle();
            outer.entity_handles.push(h);
            outer.entity_handles.extend(sibling);
            doc.block_records.add(outer).unwrap();
        }
        let mut ins = acadrust::entities::Insert::new(&name, acadrust::Vector3::new(5., 5., 0.));
        // The INSERT names the layer in another case than the layer table does.
        ins.common.layer = "Ghost".into();
        doc.add_entity(EntityType::Insert(Box::new(ins))).unwrap();
        for (i, (id, px)) in [(2, 50.0), (3, 150.0)].into_iter().enumerate() {
            let mut vp = Viewport::new();
            vp.id = id;
            vp.width = 40.;
            vp.height = 40.;
            vp.view_height = 40.;
            vp.center = acadrust::Vector3::new(px, 50., 0.);
            vp.view_center = acadrust::Vector3::new(5., 5., 0.);
            if frozen[i] {
                vp.frozen_layers.push(ghost);
            }
            doc.add_entity_to_layout(EntityType::Viewport(Box::new(vp)), "Layout1").unwrap();
        }
        doc
    }

    fn reasons_of_kind(reasons: &[String], kind: &str) -> Vec<String> {
        reasons.iter().filter(|r| counted_reason_name(r) == Some(kind)).cloned().collect()
    }

    #[test]
    fn missing_definition_on_a_layer_every_viewport_freezes_is_reported_nowhere() {
        for kind in [GhostRef::Missing, GhostRef::NestedMissing] {
            missing_definition_frozen_in_every_viewport(kind);
        }
    }

    fn missing_definition_frozen_in_every_viewport(kind: GhostRef) {
        let (doc, paper, bd) = ghost_reference_case([true, true], kind);
        // The ModelSpace itself still holds the dangling reference ...
        let model = resolve_model_scene_for_ps(&doc, &paper).unwrap();
        assert_eq!(model.unresolved_blocks.count, 1, "{kind:?}");
        let gates: &[&str] = match kind {
            GhostRef::NestedMissing => &["doors", "ghost"],
            _ => &["ghost"],
        };
        let key: Vec<String> = gates.iter().map(|g| g.to_string()).collect();
        assert_eq!(model.unresolved_blocks.gate_layers.get(&key), Some(&1), "{kind:?}");
        // ... but no viewport reaches it, so stats, viewports and the layout all agree on zero.
        assert_eq!(paper.unresolved_blocks.count, 0);
        assert!(reasons_of_kind(&paper.degraded_reasons(), "unresolved_block_refs").is_empty());
        assert_eq!(bd.viewports.len(), 2);
        for vp in &bd.viewports {
            assert!(
                reasons_of_kind(&vp.degraded_reasons, "unresolved_block_refs").is_empty(),
                "vp {}: {:?}",
                vp.id,
                vp.degraded_reasons
            );
            let net = vp.model.total_net_area.expect("frozen reference keeps the area");
            assert!((net - 100.0).abs() < 1e-9, "vp {} net={net}", vp.id);
        }
        assert!(
            reasons_of_kind(&bd.paper_degraded_reasons, "unresolved_block_refs").is_empty(),
            "{:?}",
            bd.paper_degraded_reasons
        );
        let union = bd.model_visible_union.total_net_area.expect("union area");
        assert!((union - 100.0).abs() < 1e-9, "union net={union}");
    }

    #[test]
    fn missing_definition_counts_only_in_the_viewports_that_show_its_layer() {
        for kind in [GhostRef::Missing, GhostRef::NestedMissing] {
            missing_definition_shown_in_some_viewports(kind);
        }
    }

    fn missing_definition_shown_in_some_viewports(kind: GhostRef) {
        for frozen in [[true, false], [false, true]] {
            let (_, paper, bd) = ghost_reference_case(frozen, kind);
            let case = format!("{kind:?} frozen={frozen:?}");
            // One viewport walk reaches the reference.
            assert_eq!(paper.unresolved_blocks.count, 1, "{case}");
            for (vp, hidden) in bd.viewports.iter().zip(frozen) {
                let refs = reasons_of_kind(&vp.degraded_reasons, "unresolved_block_refs");
                if hidden {
                    assert!(refs.is_empty(), "{case} vp {}: {refs:?}", vp.id);
                    let net = vp.model.total_net_area.expect("hidden reference keeps the area");
                    assert!((net - 100.0).abs() < 1e-9, "{case} vp {} net={net}", vp.id);
                } else {
                    assert_eq!(refs, ["unresolved_block_refs(1)"], "{case} vp {}", vp.id);
                    assert_eq!(vp.model.total_net_area, None, "{case} vp {}", vp.id);
                }
            }
            assert_eq!(
                reasons_of_kind(&bd.paper_degraded_reasons, "unresolved_block_refs"),
                ["unresolved_block_refs(1)"],
                "{case}"
            );
        }

        // Shown in both viewports: each walk counts it once and the layout total is published once.
        let (_, paper, bd) = ghost_reference_case([false, false], kind);
        assert_eq!(paper.unresolved_blocks.count, 2);
        for vp in &bd.viewports {
            assert_eq!(
                reasons_of_kind(&vp.degraded_reasons, "unresolved_block_refs"),
                ["unresolved_block_refs(1)"],
                "vp {}",
                vp.id
            );
        }
        assert_eq!(
            reasons_of_kind(&bd.paper_degraded_reasons, "unresolved_block_refs"),
            ["unresolved_block_refs(2)"]
        );
    }

    #[test]
    fn missing_xrefs_follow_viewport_freezes_including_ancestor_inserts() {
        for kind in [GhostRef::Xref, GhostRef::NestedXref] {
            for frozen in [[true, true], [true, false], [false, true], [false, false]] {
                let (doc, paper, bd) = ghost_reference_case(frozen, kind);
                let model = resolve_model_scene_for_ps(&doc, &paper).unwrap();
                assert_eq!(model.missing_xrefs_count, 1);
                let visible = frozen.iter().filter(|&&v| !v).count();
                assert_eq!(paper.missing_xrefs_count, visible);
                assert_eq!(bd.viewports.len(), 2);
                for (vp, hidden) in bd.viewports.iter().zip(frozen) {
                    let reasons = reasons_of_kind(&vp.degraded_reasons, "missing_xrefs");
                    if hidden {
                        assert!(reasons.is_empty(), "{kind:?} vp {}: {reasons:?}", vp.id);
                        assert_eq!(vp.model.total_net_area, Some(100.0));
                    } else {
                        assert_eq!(reasons, ["missing_xrefs(1)"]);
                        assert_eq!(vp.model.total_net_area, None);
                    }
                }
                let reasons = reasons_of_kind(&bd.paper_degraded_reasons, "missing_xrefs");
                if visible == 0 {
                    assert!(reasons.is_empty());
                    assert_eq!(bd.model_visible_union.total_net_area, Some(100.0));
                } else {
                    assert_eq!(reasons, [format!("missing_xrefs({visible})")]);
                }
            }
        }
    }

    #[test]
    fn restoring_viewport_area_respects_frozen_and_remaining_wipeouts() {
        for (missing, second_mask, expected) in [
            (true, false, [Some(100.0), None]),
            (true, true, [Some(0.0), None]),
            (false, false, [Some(100.0), Some(0.0)]),
        ] {
            let mut doc = ghost_document([true, false], GhostRef::Xref);
            if !missing {
                doc.block_records.get_mut("XR").unwrap().flags.is_xref = false;
            }
            let cover = [[-1., -1.], [11., -1.], [11., 11.], [-1., 11.]]
                .map(|[x, y]| acadrust::types::Vector2::new(x, y));
            let mut mask = acadrust::entities::Wipeout::polygonal(&cover, 0.);
            mask.common.layer = "GHOST".into();
            doc.add_entity(EntityType::Wipeout(Box::new(mask))).unwrap();
            if second_mask {
                let visible = acadrust::entities::Wipeout::polygonal(&cover, 0.);
                doc.add_entity(EntityType::Wipeout(Box::new(visible))).unwrap();
            }
            let paper = build_normalized_scene_with_opts(&doc, None, "Layout1", false, &[]).unwrap();
            let (bd, _) = paperspace_measure_with_opts(&doc, "Layout1", &paper, &Default::default()).unwrap();
            let net: Vec<_> = bd.viewports.iter().map(|v| v.model.total_net_area).collect();
            assert_eq!(net, expected, "missing={missing}, second_mask={second_mask}");
        }
    }

    #[test]
    fn xref_cycle_counts_are_scoped_before_aggregation_by_name() {
        let mut doc = ghost_document([true, false], GhostRef::NestedXref);
        // The same cyclic reference also occurs on a path that neither viewport freezes.
        let dir = tempfile::tempdir().unwrap();
        let host = dir.path().join("host.dxf");
        std::fs::write(&host, []).unwrap();
        doc.block_records.get_mut("XR").unwrap().xref_path = "host.dxf".into();
        let visible = acadrust::entities::Insert::new("XR", acadrust::Vector3::ZERO);
        doc.add_entity(EntityType::Insert(Box::new(visible))).unwrap();
        let mut paper = build_normalized_scene_tracked(
            &doc,
            &host,
            "Layout1",
            false,
            &[],
            &crate::fidelity_ext::XrefSandboxPolicy::StrictDir(dir.path().to_owned()),
            &mut Default::default(),
        )
        .unwrap();
        // File-backed scenes get the host path when the cache publishes them.
        paper.path = host.to_string_lossy().into_owned();
        assert_eq!(paper.xref_cycle_count(), 3);
        let model = resolve_model_scene_for_ps(&doc, &paper).unwrap();
        assert_eq!(model.xref_cycle_count(), 2);
        let (bd, _) = paperspace_measure_with_opts(&doc, "Layout1", &paper, &Default::default()).unwrap();
        assert_eq!(bd.viewports.len(), 2);
        for kind in ["missing_xrefs", "xref_cycle_truncated"] {
            for (vp, n) in bd.viewports.iter().zip([1, 2]) {
                assert_eq!(
                    reasons_of_kind(&vp.degraded_reasons, kind),
                    [format!("{kind}({n})")]
                );
                assert_eq!(vp.model.total_net_area, None);
            }
            assert_eq!(
                reasons_of_kind(&bd.paper_degraded_reasons, kind),
                [format!("{kind}(3)")]
            );
        }
    }

    #[test]
    fn hidden_depth_limit_keeps_area_but_does_not_mask_other_truncation() {
        // Exercise the actual recursion guard with room for debug walker frames.
        std::thread::Builder::new()
            .stack_size(8 * 1024 * 1024)
            .spawn(|| {
                let (doc, paper, bd) = ghost_reference_case([true, false], GhostRef::Depth);
                assert_eq!(bd.viewports.len(), 2);
                assert_eq!(bd.viewports[0].model.total_net_area, Some(100.0));
                assert_eq!(bd.viewports[1].model.total_net_area, None);
                let kind = "block_depth_truncated";
                assert_eq!(
                    reasons_of_kind(&bd.viewports[1].degraded_reasons, kind),
                    ["block_depth_truncated(1)"]
                );
                let mut model = build_normalized_scene_with_opts(&doc, None, "Model", false, &[]).unwrap();
                assert_eq!(model.depth_truncated_count, 1);
                assert_eq!(paper.depth_truncated_count, 1);
                let frozen = HashSet::from(["ghost".to_owned()]);
                assert!(collect_view_input_degradations(&model, &frozen).is_empty());
                model.view_inputs.budget_truncated = true;
                assert_eq!(
                    collect_view_input_degradations(&model, &frozen),
                    ["scene_entity_limit_truncated"]
                );
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn paper_model_scene_ignores_unused_shx_styles() {
        let mut doc = CadDocument::new();
        add_rect(&mut doc, "0", 0., 0., 10., 10.);
        let mut style = acadrust::tables::TextStyle::new("UNUSED");
        style.font_file = "unused_model_1077.shx".into();
        doc.text_styles.add(style).unwrap();

        // No file path forces a fresh model scene for the paper-space measurement.
        let paper = build_normalized_scene_with_opts(&doc, None, "Layout1", false, &[]).unwrap();
        let model = resolve_model_scene_for_ps(&doc, &paper).unwrap();
        assert!(model.missing_shx_fonts.is_empty(), "{:?}", model.missing_shx_fonts);
        assert!(paper.missing_shx_fonts.is_empty());
    }

    #[test]
    fn heterogeneous_viewport_culling_matches_unculled_areas() {
        let mut doc = CadDocument::new();
        let la = ensure_layer(&mut doc, "A");
        let lb = ensure_layer(&mut doc, "B");
        let lc = ensure_layer(&mut doc, "C");

        // Three disjoint model sheets, each with a visible square (100) and a frozen-in-its-own-VP decoy (400).
        for (ox, main_l, decoy_l) in [(0.0, "A", "B"), (1000.0, "B", "C"), (2000.0, "C", "A")] {
            add_rect(&mut doc, main_l, ox, 0.0, 10.0, 10.0);
            add_rect(&mut doc, decoy_l, ox + 20.0, 0.0, 20.0, 20.0);
        }

        for (id, ox, frozen_h, px) in [(2, 20.0, lb, 50.0), (3, 1020.0, lc, 200.0), (4, 2020.0, la, 350.0)] {
            let mut vp = Viewport::new();
            vp.id = id;
            vp.width = 60.0;
            vp.height = 40.0;
            vp.view_height = 40.0;
            vp.center = acadrust::Vector3::new(px, 50.0, 0.0);
            vp.view_center = acadrust::Vector3::new(ox, 10.0, 0.0);
            vp.frozen_layers.push(frozen_h);
            doc.add_entity_to_layout(EntityType::Viewport(Box::new(vp)), "Layout1").unwrap();
        }

        let scene_ps = build_normalized_scene_with_opts(&doc, None, "Layout1", false, &[]).unwrap();
        let opts = PaperSpaceMeasureOpts {
            layers_filter: &[],
            bbox_filter: None,
            include_nonplot_layers: false,
            include_occluded: false,
            unit_arg: None,
            scale_arg: None,
            gap_tol: None,
        };
        let (bd, _) = paperspace_measure_with_opts(&doc, "Layout1", &scene_ps, &opts).unwrap();
        assert_eq!(bd.viewports.len(), 3);
        for vp in &bd.viewports {
            let net = vp.model.total_net_area.unwrap();
            assert!((net - 100.0).abs() < 1e-6, "vp {} net={net}, expected 100.0", vp.id);
        }
        let union_net = bd.model_visible_union.total_net_area.unwrap();
        assert!((union_net - 300.0).abs() < 1e-6, "union net={union_net}, expected 300.0");

        // Compare directly against unculled prepare_model_region_contours for each viewport.
        let model_scene = build_scene_with_references(&doc, None, "Model", false, &[], &[]).unwrap();
        let layer_states = crate::build_layer_states(&doc);
        let (_, _, raw_ps_ents, _) = crate::resolve_active_layout(&doc, "Layout1", &layer_states).unwrap();
        for (vp_ent, entry) in raw_ps_ents.iter().filter_map(|e| match e {
            EntityType::Viewport(v) if is_renderable_ps_viewport(v) => Some(v.as_ref()),
            _ => None,
        }).zip(bd.viewports.iter()) {
            let frozen = build_vp_frozen_set(&doc, vp_ent);
            let unculled = prepare_model_region_contours(
                &model_scene,
                &[],
                &RegionPrepOpts {
                    frozen_layers: &frozen,
                    include_nonplot_layers: false,
                    gap_tol: None,
                    include_occluded: false,
                },
                None,
            );
            let clip_paper = extract_vp_clip_polygon_paper(&doc, vp_ent).unwrap_or_else(|| {
                let (x0, y0) = (vp_ent.center.x - 0.5 * vp_ent.width, vp_ent.center.y - 0.5 * vp_ent.height);
                vec![[x0, y0], [x0 + vp_ent.width, y0], [x0 + vp_ent.width, y0 + vp_ent.height], [x0, y0 + vp_ent.height]]
            });
            let clip_model = viewport_model_clip(vp_ent, &clip_paper).unwrap();
            let reg = evaluate_clipped_model_region(&unculled, &[clip_model], false);
            assert!((reg.net_area.unwrap() - entry.model.total_net_area.unwrap()).abs() < 1e-9);
        }
    }

    #[test]
    fn paper_named_model_keeps_its_viewport_bound_to_the_model_record() {
        let mut doc = CadDocument::new();
        add_rect(&mut doc, "0", 0., 0., 100., 50.);
        let mut vp = Viewport::new();
        vp.id = 2;
        vp.width = 120.;
        vp.height = 80.;
        vp.view_height = 80.;
        vp.view_center = acadrust::Vector3::new(50., 25., 0.);
        doc.add_paper_space_entity(EntityType::Viewport(Box::new(vp))).unwrap();

        // Simulate a missing reverse link: only LAYOUT identifies its owning record.
        let model = doc.block_records.get_mut("*Model_Space").unwrap();
        model.layout = Handle::NULL;
        for obj in doc.objects.values_mut() {
            if let acadrust::objects::ObjectType::Layout(layout) = obj {
                layout.name = if layout.block_record == model.handle { "Modelo" } else { "Model" }.into();
            }
        }
        doc.header.show_model_space = false;
        let states = crate::build_layer_states(&doc);
        let (name, reason, active) = crate::resolve_measure_layout_with_reason(&doc, "auto", &states).unwrap();
        assert_eq!(name, "Modelo");
        assert_eq!(reason, "measure_defaults_to_model_space");
        assert_eq!(active.as_deref(), Some("Model"));
        assert!(crate::resolve_measure_layout_with_reason(&doc, "missing", &states).is_err());

        let paper = build_normalized_scene_with_opts(&doc, None, "Model", false, &[]).unwrap();
        assert!(!paper.is_model_space);
        assert_eq!(paper.units.units_source, "plot_settings");
        let (bd, _) = paperspace_measure_with_opts(&doc, "Model", &paper, &Default::default()).unwrap();
        assert_eq!(bd.viewports.len(), 1);
        assert_eq!(bd.model_visible_union.total_net_area, Some(5000.));
        assert_eq!(bd.model_visible_union.units_source, "insunits");
        assert_eq!(extract_paperspace_viewports(&doc, "all").unwrap().len(), 1);
    }

    #[test]
    fn frozen_cross_sheet_bridge_does_not_merge_disjoint_viewports() {
        let mut doc = CadDocument::new();
        let la = ensure_layer(&mut doc, "A");
        let lb = ensure_layer(&mut doc, "B");
        let lbridge = ensure_layer(&mut doc, "BRIDGE");
        add_rect(&mut doc, "A", 0.0, 0.0, 10.0, 10.0);
        add_rect(&mut doc, "B", 1000.0, 0.0, 10.0, 10.0);
        // Giant frame on BRIDGE spans both sheets; frozen in VP2 so VP2 must only see sheet A.
        add_rect(&mut doc, "BRIDGE", -50.0, -50.0, 1200.0, 120.0);
        for (id, ox, frozen_h, px) in [(2, 5.0, lbridge, 50.0), (3, 1005.0, la, 200.0)] {
            let mut vp = Viewport::new();
            vp.id = id;
            vp.width = 40.0;
            vp.height = 40.0;
            vp.view_height = 40.0;
            vp.center = acadrust::Vector3::new(px, 50.0, 0.0);
            vp.view_center = acadrust::Vector3::new(ox, 5.0, 0.0);
            vp.frozen_layers.push(frozen_h);
            doc.add_entity_to_layout(EntityType::Viewport(Box::new(vp)), "Layout1").unwrap();
        }
        let model_scene = build_scene_with_references(&doc, None, "Model", false, &[], &[]).unwrap();
        let layer_states = crate::build_layer_states(&doc);
        let (_, _, raw_ps_ents, _) = crate::resolve_active_layout(&doc, "Layout1", &layer_states).unwrap();
        let vps: Vec<(&Viewport, Vec<Vec<[f64; 2]>>)> = raw_ps_ents
            .iter()
            .filter_map(|e| match e {
                EntityType::Viewport(v) if is_renderable_ps_viewport(v) => {
                    let (x0, y0) = (v.center.x - 0.5 * v.width, v.center.y - 0.5 * v.height);
                    Some((v.as_ref(), vec![vec![[x0, y0], [x0 + v.width, y0], [x0 + v.width, y0 + v.height], [x0, y0 + v.height]]]))
                }
                _ => None,
            })
            .collect();
        let frozen_sets: Vec<(HashSet<String>, Vec<String>)> = vps
            .iter()
            .map(|(vp, _)| {
                let set = build_vp_frozen_set(&doc, vp);
                let mut key: Vec<String> = set.iter().cloned().collect();
                key.sort();
                (set, key)
            })
            .collect();
        let (_, cands) = precompute_vp_clips_and_candidates(&VpCullInput {
            model_scene: &model_scene,
            active_vps_clipped: &vps,
            vp_frozen_sets: &frozen_sets,
            layers_filter: &[],
            gap_tol: None,
            include_nonplot_layers: false,
            include_occluded: false,
        });
        let vp2_cands = &cands[&frozen_sets[0].1];
        let vp3_cands = &cands[&frozen_sets[1].1];
        assert_eq!(vp2_cands.len(), 1, "VP2 should exclude sheet B once BRIDGE is frozen");
        assert!(vp3_cands.len() >= 2, "VP3 sees BRIDGE and sheet B");
        let _ = lb;
    }

    #[test]
    fn explicit_nonplot_layer_survives_heterogeneous_viewport_culling() {
        // #1768: a second viewport freezing an unrelated layer must not drop an explicitly
        // selected non-plotting layer from every viewport.
        let mut doc = CadDocument::new();
        ensure_layer(&mut doc, "AREA_NP");
        doc.layers.get_mut("AREA_NP").unwrap().is_plottable = false;
        let ldummy = ensure_layer(&mut doc, "DUMMY");
        add_rect(&mut doc, "AREA_NP", 0.0, 0.0, 100.0, 100.0);
        add_rect(&mut doc, "DUMMY", 500.0, 0.0, 50.0, 50.0);
        for (id, size, px, vc, frozen) in [(2, 150.0, 100.0, (50.0, 50.0), None), (3, 100.0, 300.0, (525.0, 25.0), Some(ldummy))] {
            let mut vp = Viewport::new();
            vp.id = id;
            vp.width = size;
            vp.height = size;
            vp.view_height = size;
            vp.center = acadrust::Vector3::new(px, 100.0, 0.0);
            vp.view_center = acadrust::Vector3::new(vc.0, vc.1, 0.0);
            vp.frozen_layers.extend(frozen);
            doc.add_entity_to_layout(EntityType::Viewport(Box::new(vp)), "Layout1").unwrap();
        }
        let scene_ps = build_normalized_scene_with_opts(&doc, None, "Layout1", false, &[]).unwrap();
        let layers = vec!["AREA_NP".to_string()];
        let mut opts = PaperSpaceMeasureOpts {
            layers_filter: &layers,
            bbox_filter: None,
            include_nonplot_layers: false,
            include_occluded: false,
            unit_arg: None,
            scale_arg: None,
            gap_tol: None,
        };
        let (bd, _) = paperspace_measure_with_opts(&doc, "Layout1", &scene_ps, &opts).unwrap();
        let net = |a: Option<f64>| a.unwrap_or(0.0);
        assert_eq!(bd.viewports.len(), 2);
        assert!((net(bd.viewports[0].model.total_net_area) - 10000.0).abs() < 1e-6, "{:?}", bd.viewports[0].model.total_net_area);
        assert!(net(bd.viewports[1].model.total_net_area).abs() < 1e-6);
        assert!((net(bd.model_visible_union.total_net_area) - 10000.0).abs() < 1e-6);

        // Without the explicit selection the non-plotting layer stays excluded.
        opts.layers_filter = &[];
        let (bd, _) = paperspace_measure_with_opts(&doc, "Layout1", &scene_ps, &opts).unwrap();
        assert!(net(bd.viewports[0].model.total_net_area).abs() < 1e-6);
    }
}

