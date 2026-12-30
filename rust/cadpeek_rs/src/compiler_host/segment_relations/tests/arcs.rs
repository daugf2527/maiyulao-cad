//! Native arcs follow the same deduplication, pairing and cross-layer rules as lines.
use super::*;
use crate::scene_ir::PolyCurveSeg;
use crate::transform::ProjectedArc;
use acadrust::entities::{Arc, Line, LwPolyline};
use acadrust::types::Vector2;
use acadrust::Vector3;
use acadrust::{CadDocument, EntityType};
use std::f64::consts::{FRAC_PI_2, PI, TAU};

#[cfg(test)]
fn report(doc: &CadDocument, opts: Value) -> Value {
    let scene =
        crate::scene_ir::build_normalized_scene_with_opts(doc, None, "Model", false, &[]).unwrap();
    eval_segment_relations(&scene, opts.as_object()).unwrap()
}

#[cfg(test)]
fn arc(doc: &mut CadDocument, layer: &str, c: [f64; 2], r: f64, a0: f64, a1: f64) {
    let mut e = Arc::from_coords(c[0], c[1], 0., r, a0, a1);
    e.common.layer = layer.into();
    doc.add_entity(EntityType::Arc(e)).unwrap();
}

#[cfg(test)]
fn line(doc: &mut CadDocument, layer: &str, a: [f64; 2], b: [f64; 2]) {
    let mut e = Line::from_points(Vector3::new(a[0], a[1], 0.), Vector3::new(b[0], b[1], 0.));
    e.common.layer = layer.into();
    doc.add_entity(EntityType::Line(e)).unwrap();
}

#[cfg(test)]
fn bulge_path(doc: &mut CadDocument, layer: &str, a: [f64; 2], b: [f64; 2], bulge: f64) {
    let mut path =
        LwPolyline::from_points(vec![Vector2::new(a[0], a[1]), Vector2::new(b[0], b[1])]);
    path.common.layer = layer.to_owned();
    path.vertices[0].bulge = bulge;
    doc.add_entity(EntityType::LwPolyline(path)).unwrap();
}

/// Upper semicircular double-line wall: faces r = 1000 and r = 1240 around the origin.
#[cfg(test)]
fn curved_wall(doc: &mut CadDocument) {
    arc(doc, "W", [0., 0.], 1000., 0., PI);
    arc(doc, "W", [0., 0.], 1240., 0., PI);
}

#[test]
fn duplicate_arcs_count_once_in_any_encoding_and_direction() {
    let mut doc = CadDocument::new();
    arc(&mut doc, "W", [0., 0.], 1000., 0., PI);
    arc(&mut doc, "W", [0., 0.], 1000., 0., PI);
    // The same half circle as a bulge span, drawn in the opposite direction.
    bulge_path(&mut doc, "W", [-1000., 0.], [1000., 0.], -1.);
    let r = report(&doc, json!({"layer": "W"}));
    approx(&r, "main_len", 3000. * PI);
    approx(&r, "unique_len", 1000. * PI);
    approx(&r, "collinear_dup_len", 2000. * PI);
    assert_eq!(r["unique_count"], 1, "{r}");
    approx(&r, "affine_arc_len", 0.);
}

#[test]
fn partially_overlapping_arcs_keep_the_union_and_no_gap() {
    let mut doc = CadDocument::new();
    arc(&mut doc, "W", [0., 0.], 1000., 0., PI);
    arc(&mut doc, "W", [0., 0.], 1000., FRAC_PI_2, 1.5 * PI);
    // Disjoint piece on the same circle: never bridged to the others.
    arc(&mut doc, "W", [0., 0.], 1000., 1.75 * PI, 1.9 * PI);
    let r = report(&doc, json!({"layer": "W"}));
    approx(&r, "unique_len", 1000. * (1.5 * PI + 0.15 * PI));
    approx(&r, "collinear_dup_len", 1000. * FRAC_PI_2);
}

#[test]
fn arcs_outside_collinear_tol_stay_distinct() {
    let mut doc = CadDocument::new();
    arc(&mut doc, "W", [0., 0.], 1000., 0., PI);
    arc(&mut doc, "W", [0., 0.], 1000.5, 0., PI);
    arc(&mut doc, "OTHER", [0., 0.], 1000., 0., PI);
    let r = report(&doc, json!({"collinear_tol": 0.25}));
    approx(&r, "unique_len", 1000. * PI + 1000.5 * PI + 1000. * PI);
    approx(&r, "collinear_dup_len", 0.);
    // Inside the tolerance the offset copy is a duplicate.
    let r = report(&doc, json!({"layer": "W", "collinear_tol": 0.6}));
    approx(&r, "unique_len", 1000.5 * PI);
}

#[test]
fn curved_double_line_wall_pairs_like_a_straight_one() {
    let mut doc = CadDocument::new();
    curved_wall(&mut doc);
    let r = report(&doc, json!({"layer": "W", "parallel_gap": [100., 300.]}));
    approx(&r, "paired_face_len", 2240. * PI);
    approx(&r, "unpaired_len", 0.);
    approx(&r, "paired_centerline_approx_len", 1120. * PI);
    // Band that excludes the 240 thickness: nothing pairs.
    let r = report(&doc, json!({"layer": "W", "parallel_gap": [250., 300.]}));
    approx(&r, "paired_face_len", 0.);
    approx(&r, "unpaired_len", 2240. * PI);
    // Partial angular overlap pairs only where both faces exist.
    let mut doc = CadDocument::new();
    arc(&mut doc, "W", [0., 0.], 1000., 0., PI);
    arc(&mut doc, "W", [0., 0.], 1240., FRAC_PI_2, PI);
    let r = report(&doc, json!({"layer": "W", "parallel_gap": [100., 300.]}));
    approx(&r, "paired_face_len", (1000. + 1240.) * FRAC_PI_2);
}

#[test]
fn same_layer_only_and_cross_layer_pairing_for_arcs() {
    let mut doc = CadDocument::new();
    arc(&mut doc, "A", [0., 0.], 1000., 0., PI);
    arc(&mut doc, "B", [0., 0.], 1240., 0., PI);
    let opts = |same: bool| json!({"parallel_gap": [100., 300.], "same_layer_only": same});
    approx(&report(&doc, opts(false)), "paired_face_len", 2240. * PI);
    approx(&report(&doc, opts(true)), "paired_face_len", 0.);
}

#[test]
fn arcs_match_reference_arcs_and_lines() {
    let mut doc = CadDocument::new();
    arc(&mut doc, "W", [0., 0.], 1000., 0., PI);
    arc(&mut doc, "REF", [0., 0.], 1010., 0., PI);
    let r = report(
        &doc,
        json!({"layer": "W", "against_layers": ["REF"], "against_max_gap": 20.}),
    );
    approx(&r, "against_matched_len", 1000. * PI);
    approx(&r, "against_unmatched_len", 0.);
    assert!(r["by_layer"].get("REF").is_none());
    let r = report(
        &doc,
        json!({"layer": "W", "against_layers": ["REF"], "against_max_gap": 5.}),
    );
    approx(&r, "against_matched_len", 0.);

    // Line y = 1005 over x in [-100, 100] against the top of the circle: the band reaches
    // sin(theta) >= 0.995, the foot |x| <= 100, but the tangent cone limits it to 90 +/- 2 deg.
    let mut doc = CadDocument::new();
    arc(&mut doc, "W", [0., 0.], 1000., 0., PI);
    line(&mut doc, "REF", [-100., 1005.], [100., 1005.]);
    let opts = json!({"layer": "W", "against_layers": ["REF"], "against_max_gap": 10.});
    approx(
        &report(&doc, opts),
        "against_matched_len",
        1000. * 4_f64.to_radians(),
    );
    // Same pair the other way round: |x| <= 1005 tan(2 deg) on the straight side.
    let opts = json!({"layer": "REF", "against_layers": ["W"], "against_max_gap": 10.});
    approx(
        &report(&doc, opts),
        "against_matched_len",
        2. * 1005. * 2_f64.to_radians().tan(),
    );
}

#[test]
fn straight_cap_closing_a_curved_wall_is_bridged() {
    let mut doc = CadDocument::new();
    curved_wall(&mut doc);
    line(&mut doc, "W", [1000., 0.], [1240., 0.]);
    line(&mut doc, "W", [-1240., 0.], [-1000., 0.]);
    // A short line touching nothing: isolated.
    line(&mut doc, "W", [0., 2000.], [100., 2000.]);
    let r = report(
        &doc,
        json!({"layer": "W", "max_cap_len": 300., "parallel_gap": [100., 300.]}),
    );
    assert_eq!(r["short_cap_bridged_count"], 2, "{r}");
    assert_eq!(r["short_cap_isolated_count"], 1, "{r}");
    assert_eq!(r["short_cap_dangling_count"], 0, "{r}");
    approx(&r, "paired_face_len", 2240. * PI);
}

#[test]
fn clipped_arc_pieces_still_deduplicate_and_pair() {
    let mut doc = CadDocument::new();
    curved_wall(&mut doc);
    arc(&mut doc, "W", [0., 0.], 1000., 0., PI);
    // Window x in [0, 2000] keeps the right quarter of both faces; corners given reversed.
    let r = report(
        &doc,
        json!({"layer": "W", "bbox": [2000., 2000., 0., -10.], "parallel_gap": [100., 300.]}),
    );
    approx(&r, "unique_len", 2240. * FRAC_PI_2);
    approx(&r, "collinear_dup_len", 1000. * FRAC_PI_2);
    approx(&r, "paired_face_len", 2240. * FRAC_PI_2);
}

#[test]
fn result_is_independent_of_drawing_order_and_direction() {
    let build = |reverse: bool| {
        let mut doc = CadDocument::new();
        let mut parts: Vec<Box<dyn Fn(&mut CadDocument)>> = vec![
            Box::new(|d| arc(d, "W", [0., 0.], 1000., 0., PI)),
            Box::new(|d| bulge_path(d, "W", [-1240., 0.], [1240., 0.], -1.)),
            Box::new(|d| arc(d, "W", [0., 0.], 1000., 0.25 * PI, 0.75 * PI)),
            Box::new(|d| line(d, "W", [1000., 0.], [1240., 0.])),
        ];
        if reverse {
            parts.reverse();
        }
        for p in parts {
            p(&mut doc);
        }
        report(
            &doc,
            json!({"layer": "W", "max_cap_len": 300., "parallel_gap": [100., 300.]}),
        )
    };
    let (a, b) = (build(false), build(true));
    for key in [
        "unique_len",
        "collinear_dup_len",
        "paired_face_len",
        "short_cap_bridged_len",
    ] {
        assert!((f(&a, key) - f(&b, key)).abs() < 1e-9, "{key}: {a} vs {b}");
    }
    approx(&a, "unique_len", 2240. * PI);
}

#[cfg(test)]
fn ellipse(start: f64, sweep: f64, mirrored: bool) -> SourceArcPart {
    let v = if mirrored { (0., -1000.) } else { (0., 1000.) };
    let start = if mirrored { -start - sweep } else { start };
    SourceArcPart(PolyCurveSeg::Arc(ProjectedArc {
        center: (0., 0.),
        u: (2000., 0.),
        v,
        start,
        sweep,
    }))
}

#[cfg(test)]
struct SourceArcPart(PolyCurveSeg);

#[cfg(test)]
fn affine_report(parts: Vec<SourceArcPart>, cfg: &RelationsCfg) -> Value {
    let src: Vec<curve::SourceArc> = parts
        .into_iter()
        .map(|p| curve::SourceArc {
            layer: "W".into(),
            part: p.0,
        })
        .collect();
    let mut by_layer = BTreeMap::new();
    let arcs = curve::collect(&src, cfg, Some(&mut by_layer));
    let main = collect_seg_vecs(&[], cfg, Some(&mut by_layer), &arcs);
    summarize_spans(
        Spans {
            lines: &main,
            arcs: &arcs.main,
        },
        Spans {
            lines: &[],
            arcs: &[],
        },
        cfg,
        by_layer,
    )
}

#[test]
fn affine_arcs_deduplicate_on_one_support_and_are_reported() {
    let mut cfg = cfg_with(None, 0.);
    cfg.parallel_gap = Some([0., 2000.]);
    let half = PolyCurveSeg::Arc(ProjectedArc {
        center: (0., 0.),
        u: (2000., 0.),
        v: (0., 1000.),
        start: 0.,
        sweep: PI,
    })
    .arc_length(None)
    .unwrap();
    // Same half ellipse three times, once with a mirrored basis.
    let r = affine_report(
        vec![
            ellipse(0., PI, false),
            ellipse(0., PI, false),
            ellipse(0., PI, true),
        ],
        &cfg,
    );
    approx(&r, "unique_len", half);
    approx(&r, "affine_arc_len", half);
    approx(&r, "collinear_dup_len", 2. * half);
    approx(&r, "paired_face_len", 0.);
    // A full turn split at the seam covers the whole ellipse once.
    let r = affine_report(
        vec![ellipse(0., TAU, false), ellipse(1.5 * PI, PI, false)],
        &cfg,
    );
    approx(&r, "unique_len", 2. * half);
    // A different ellipse is not a duplicate.
    let other = SourceArcPart(PolyCurveSeg::Arc(ProjectedArc {
        center: (0., 0.),
        u: (2100., 0.),
        v: (0., 1000.),
        start: 0.,
        sweep: PI,
    }));
    let r = affine_report(vec![ellipse(0., PI, false), other], &cfg);
    approx(&r, "collinear_dup_len", 0.);
}

/// Independent dense-sampling oracle of the relation rule (foot inside the partner, separation
/// in the band, tangents within the cone) for non-concentric circles and lines.
#[test]
fn translated_arcs_agree_with_a_dense_sampling_oracle() {
    #[derive(Clone, Copy)]
    enum S {
        A([f64; 2], f64, f64, f64),
        L([f64; 2], [f64; 2]),
    }
    let target = [
        S::A([1000., 0.], 1000., 0., PI),
        S::L([2000., 0.], [3000., 0.]),
    ];
    let refs = [
        S::A([1000., 100.], 1000., 0., PI),
        S::L([2000., 100.], [3000., 100.]),
    ];
    let (gap, ct) = (120., 2_f64.to_radians().cos());
    let ok = |p: [f64; 2], t: [f64; 2], v: S| match v {
        S::L(a, b) => {
            let l = (b[0] - a[0]).hypot(b[1] - a[1]);
            let d = [(b[0] - a[0]) / l, (b[1] - a[1]) / l];
            let f = (p[0] - a[0]) * d[0] + (p[1] - a[1]) * d[1];
            let dist = (-(p[0] - a[0]) * d[1] + (p[1] - a[1]) * d[0]).abs();
            (0. ..=l).contains(&f) && dist <= gap && (t[0] * d[0] + t[1] * d[1]).abs() >= ct
        }
        S::A(c, r, a0, a1) => {
            let q = [p[0] - c[0], p[1] - c[1]];
            let rho = q[0].hypot(q[1]);
            let ang = q[1].atan2(q[0]).rem_euclid(TAU);
            (a0..=a1).contains(&ang)
                && (rho - r).abs() <= gap
                && ((-t[0] * q[1] + t[1] * q[0]) / rho).abs() >= ct
        }
    };
    let n = 200_000;
    let mut oracle = 0.;
    let mut step_max = 0_f64;
    for s in target {
        let (len, at): (f64, Box<dyn Fn(f64) -> ([f64; 2], [f64; 2])>) = match s {
            S::L(a, b) => {
                let l = (b[0] - a[0]).hypot(b[1] - a[1]);
                let d = [(b[0] - a[0]) / l, (b[1] - a[1]) / l];
                (
                    l,
                    Box::new(move |x: f64| ([a[0] + x * d[0], a[1] + x * d[1]], d)),
                )
            }
            S::A(c, r, a0, a1) => (
                r * (a1 - a0),
                Box::new(move |x: f64| {
                    let th = a0 + x / r;
                    (
                        [c[0] + r * th.cos(), c[1] + r * th.sin()],
                        [-th.sin(), th.cos()],
                    )
                }),
            ),
        };
        let step = len / n as f64;
        step_max = step_max.max(step);
        for i in 0..n {
            let (p, t) = at((i as f64 + 0.5) * step);
            if refs.iter().any(|&v| ok(p, t, v)) {
                oracle += step;
            }
        }
    }
    let mut doc = CadDocument::new();
    arc(&mut doc, "W", [1000., 0.], 1000., 0., PI);
    line(&mut doc, "W", [2000., 0.], [3000., 0.]);
    arc(&mut doc, "REF", [1000., 100.], 1000., 0., PI);
    line(&mut doc, "REF", [2000., 100.], [3000., 100.]);
    let opts = json!({"layer": "W", "against_layers": ["REF"], "against_max_gap": gap, "angle_tol_deg": 2.});
    let got = f(&report(&doc, opts), "against_matched_len");
    // Each predicate boundary costs the oracle at most one sample step.
    assert!(
        (got - oracle).abs() <= 16. * step_max,
        "got {got}, oracle {oracle}"
    );
    // The translated arc only partly matches: neither all nor just the straight run.
    assert!(
        got > 1000. + 100. && got < 1000. * (PI + 1.) - 100.,
        "{got}"
    );
}

#[cfg(test)]
fn zoned_report(lines: &[FlatSegment], parts: &[PolyCurveSeg], bbox: Option<[f64; 4]>) -> Value {
    let src: Vec<curve::SourceArc> = parts
        .iter()
        .map(|&part| curve::SourceArc {
            layer: "W".into(),
            part,
        })
        .collect();
    let mut cfg = cfg_with(bbox, 0.);
    // Mirrors `eval_segment_relations`: ownership comes from lines and arcs before clipping.
    close_far_edges(&mut cfg, lines, &src);
    let mut by_layer = BTreeMap::new();
    let arcs = curve::collect(&src, &cfg, Some(&mut by_layer));
    let main = collect_seg_vecs(lines, &cfg, Some(&mut by_layer), &arcs);
    summarize_spans(
        Spans {
            lines: &main,
            arcs: &arcs.main,
        },
        Spans {
            lines: &[],
            arcs: &[],
        },
        &cfg,
        by_layer,
    )
}

/// #1110 for curves: a conic collapsed onto the seam x = 6000 by a degenerate placement lies
/// on the seam like a straight line and is owned by the max-side zone only; a real arc across
/// the seam splits between the zones. Both partitions add up to the whole.
#[test]
fn seam_ownership_applies_to_curve_pieces() {
    let collapsed = PolyCurveSeg::Arc(ProjectedArc {
        center: (6000., 4000.),
        u: (0., 4000.),
        v: (0., 0.),
        start: 0.,
        sweep: PI,
    });
    let crossing = PolyCurveSeg::Arc(ProjectedArc {
        center: (6000., 0.),
        u: (3000., 0.),
        v: (0., 3000.),
        start: 0.,
        sweep: PI,
    });
    let lines = [mock_flat(1, "W", [0., 0.], [12000., 0.])];
    let zones = [[0., -1., 6000., 8000.], [6000., -1., 12000., 8000.]];
    let whole = zoned_report(&lines, &[collapsed, crossing], None);
    let curved = f(&whole, "affine_arc_len");
    assert!(curved > 7999. && curved < 8001., "collapsed length {curved}");
    approx(&whole, "unique_len", 12000. + curved + 3000. * PI);
    let left = zoned_report(&lines, &[collapsed, crossing], Some(zones[0]));
    let right = zoned_report(&lines, &[collapsed, crossing], Some(zones[1]));
    approx(&left, "affine_arc_len", 0.);
    approx(&left, "unique_len", 6000. + 1500. * PI);
    approx(&right, "affine_arc_len", curved);
    approx(&right, "unique_len", 6000. + curved + 1500. * PI);
    for key in ["raw_len", "main_len", "unique_len"] {
        let sum = f(&left, key) + f(&right, key);
        assert!((sum - f(&whole, key)).abs() < 1e-6, "{key}: {sum} vs {}", f(&whole, key));
    }
}

/// The far extent includes curved geometry: when an arc reaches past the last straight line,
/// that line sits on an interior seam, so the zone starting there owns it and the zone ending
/// there does not; the partition still adds up to the whole.
#[test]
fn far_extent_includes_arcs() {
    let arc = PolyCurveSeg::Arc(ProjectedArc {
        center: (6000., 0.),
        u: (3000., 0.),
        v: (0., 3000.),
        start: 0.,
        sweep: PI,
    });
    let lines = [mock_flat(1, "W", [6000., 0.], [6000., 3000.])];
    let whole = zoned_report(&lines, &[arc], None);
    approx(&whole, "unique_len", 3000. + 3000. * PI);
    let left = zoned_report(&lines, &[arc], Some([3000., -1., 6000., 4000.]));
    let right = zoned_report(&lines, &[arc], Some([6000., -1., 9000., 4000.]));
    approx(&left, "unique_len", 1500. * PI);
    assert_eq!(left["raw_count"], 1, "{left}");
    approx(&right, "unique_len", 3000. + 1500. * PI);
    assert_eq!(right["raw_count"], 2, "{right}");
    // The zone ending at the arc's far edge x = 9000 closes it.
    let past = zoned_report(&lines, &[arc], Some([9000., -1., 12000., 4000.]));
    approx(&past, "unique_len", 0.);
}

/// A shallow bulge (chord-frame evaluation) cut at a seam splits into exactly two owned pieces.
#[test]
fn shallow_bulge_across_a_seam_is_additive() {
    let mut doc = CadDocument::new();
    bulge_path(&mut doc, "W", [0., 0.], [12000., 0.], 1e-4);
    let whole = report(&doc, json!({"layer": "W"}));
    let zone = |x0: f64, x1: f64| report(&doc, json!({"layer": "W", "bbox": [x0, -10., x1, 10.]}));
    let (a, b) = (zone(0., 6000.), zone(6000., 12000.));
    let (ua, ub, uw) = (f(&a, "unique_len"), f(&b, "unique_len"), f(&whole, "unique_len"));
    assert!(uw > 12000., "{whole}");
    assert!((ua + ub - uw).abs() < 1e-6, "{ua} + {ub} vs {uw}");
    assert!((ua - ub).abs() < 1e-6, "symmetric halves {ua} vs {ub}");
}
