//! `canonical_fill_metrics`: a fill is measured as the region both painters draw from
//! `cad_kernel::canonical_fill_rings` under the fill's own rule (#1030, #1156), resolved by
//! `i_overlay` rather than by a hand-rolled solver in `cad-kernel`. Which primitives count as
//! fills is decided by `RichPrimitive::canonical_metrics` in `cadpeek_rs`, whose tests cover the
//! real closed-polyline and wipeout projections.

use super::*;
use cad_kernel::{
    canonical_fill_rings, canonical_geometry_metrics, canonical_polygons_area, canonical_polygons_from_rings,
    CanonicalGeometry, CanonicalPolygon,
};

/// Absolute bound of the `i_overlay` integer snap for these small fixtures; the same bound the
/// other overlay tests in this module use.
const SNAP: f64 = 1e-6;

fn square(x: f64, y: f64, s: f64) -> Vec<[f64; 2]> {
    vec![[x, y], [x + s, y], [x + s, y + s], [x, y + s]]
}

fn fill(rings: &[Vec<[f64; 2]>]) -> CanonicalGeometry {
    CanonicalGeometry::Polygons { polygons: canonical_polygons_from_rings(rings) }
}

#[track_caller]
fn assert_area(got: f64, want: f64, what: &str) {
    assert!((got - want).abs() < SNAP, "{what}: area {got}, expected {want}");
}

/// The rings of #1030: P crosses the notch of A, and C lies in the part of P outside A, so C
/// nests only in P and both P and C are classified as holes of A.
fn crossing_notch_rings() -> [Vec<[f64; 2]>; 3] {
    [
        vec![[0., 0.], [10., 0.], [10., 6.], [4., 6.], [4., 10.], [0., 10.]],
        vec![[5., 1.], [9., 1.], [9., 9.], [5., 9.]],
        vec![[6., 7.], [8., 7.], [8., 8.], [6., 8.]],
    ]
}

#[test]
fn crossing_hole_chain_is_measured_by_parity_in_every_order() {
    let source = crossing_notch_rings();
    for order in [[0, 1, 2], [0, 2, 1], [1, 0, 2], [1, 2, 0], [2, 0, 1], [2, 1, 0]] {
        let rings: Vec<_> = order.iter().map(|&i| source[i].clone()).collect();
        let geometry = fill(&rings);
        let CanonicalGeometry::Polygons { polygons } = &geometry else { unreachable!() };
        // Shell minus holes (76 - 32 - 2) no longer describes the painted region.
        assert_eq!(canonical_polygons_area(polygons), 42., "{order:?}");
        let (length, area) = canonical_fill_metrics(&geometry, PathFillRule::EvenOdd);
        assert_eq!(length, 40. + 24. + 6., "{order:?}");
        // Even-odd parity: A 76, less the 20 of P inside A, plus the 12 of P beyond A, less C's 2.
        assert_area(area, 66., &format!("{order:?}"));
    }
}

#[test]
fn rings_crossing_through_shared_points_are_measured_by_parity() {
    // No proper crossing in any of these; shell minus holes gave 160, 28 and 200.
    let sliver = [square(0., 0., 10.), vec![[0., 0.], [10., 10.], [12., 0.]]];
    let wedge = [square(0., 0., 4.), vec![[0., 0.], [4., 4.], [5., -1.]]];
    let copies = [square(0., 0., 10.), square(0., 0., 10.)];
    for (rings, parity) in [(&sliver, 60.), (&wedge, 12.), (&copies, 0.)] {
        for order in [[0, 1], [1, 0]] {
            let rings: Vec<_> = order.iter().map(|&i| rings[i].clone()).collect();
            let geometry = fill(&rings);
            assert_eq!(canonical_fill_rings(&geometry).len(), 2, "{rings:?}");
            assert_area(canonical_fill_metrics(&geometry, PathFillRule::EvenOdd).1, parity, &format!("{rings:?}"));
        }
    }
}

#[test]
fn every_lobe_of_a_self_crossing_ring_is_filled() {
    // #1156: |signed area| gives 0 for the bow tie and 48 - 16 = 32 for the figure eight, while
    // the painters fill both lobes of each by even-odd parity.
    let bow_tie = vec![[0., 0.], [10., 10.], [10., 0.], [0., 10.]];
    let figure_eight = vec![[0., 0.], [16., 16.], [8., 0.], [0., 8.]];
    let far: Vec<[f64; 2]> = bow_tie.iter().map(|&[x, y]| [x + 1.0e7, y - 3.0e6]).collect();
    for (ring, parity) in [(bow_tie, 50.), (figure_eight, 64.), (far, 50.)] {
        let geometry = fill(std::slice::from_ref(&ring));
        let CanonicalGeometry::Polygons { polygons } = &geometry else { unreachable!() };
        assert_eq!(polygons, &[CanonicalPolygon { exterior: ring.clone(), holes: Vec::new() }]);
        assert_eq!(canonical_fill_rings(&geometry), [ring.clone()]);
        // Each lobe winds once, one way or the other, so non-zero fills them both as well.
        for rule in [PathFillRule::EvenOdd, PathFillRule::NonZero] {
            let (length, area) = canonical_fill_metrics(&geometry, rule);
            assert_eq!(length, canonical_geometry_metrics(&geometry).0, "{ring:?}");
            assert_area(area, parity, &format!("{rule:?} {ring:?}"));
        }
    }
}

#[test]
fn nested_rings_crossing_a_notch_keep_every_ring_and_measure_by_parity() {
    // Concentric squares alternate hole and island inside the L shape, and every one of them
    // crosses its notch, so the parity area differs from shell minus holes.
    let l_shape = vec![[0., 0.], [100., 0.], [100., 60.], [40., 60.], [40., 100.], [0., 100.]];
    let mut rings = vec![l_shape];
    for k in 0..4_u8 {
        let d = 2. * f64::from(k);
        rings.push(vec![[50. + d, 10. + d], [90. - d, 10. + d], [90. - d, 90. - d], [50. + d, 90. - d]]);
    }
    let geometry = fill(&rings);
    let painted = canonical_fill_rings(&geometry);
    assert_eq!(painted.len(), rings.len());
    assert!(rings.iter().all(|ring| painted.contains(ring)));
    assert_area(canonical_fill_metrics(&geometry, PathFillRule::EvenOdd).1, 7440., "notch chain");
}

#[test]
fn boundary_disjoint_fills_and_non_polygon_geometry_keep_the_kernel_metrics_exactly() {
    // Controls never reach the overlay: a square, a square with a hole, an island in a hole
    // beside a separate piece, and geometry that is not `Polygons` at all.
    let island = [square(0., 0., 10.), square(2., 2., 6.), square(4., 4., 2.), square(20., 0., 3.)];
    for (geometry, area) in [
        (fill(&[square(0., 0., 10.)]), 100.),
        (fill(&[square(0., 0., 10.), square(2., 2., 6.)]), 64.),
        (fill(&island), 77.),
        (CanonicalGeometry::Polyline { points: square(0., 0., 10.), closed: true }, 100.),
        (fill(&[]), 0.),
    ] {
        let kernel = canonical_geometry_metrics(&geometry);
        assert_eq!(canonical_fill_metrics(&geometry, PathFillRule::EvenOdd), kernel, "{geometry:?}");
        assert_eq!(kernel.1, area, "{geometry:?}");
    }
}

#[test]
fn touching_rings_measure_the_same_area_either_way() {
    // Holes against a corner, hanging from an edge, or lying along half the shell's edge, and two
    // squares meeting at a corner, only touch: parity and shell minus holes agree.
    let half = vec![[0., 0.], [10., 0.], [10., 5.], [0., 5.]];
    for (rings, area) in [
        (vec![square(0., 0., 10.), square(0., 0., 3.), vec![[5., 10.], [4., 8.], [6., 8.]]], 89.),
        (vec![square(0., 0., 10.), half], 50.),
        (vec![square(0., 0., 5.), square(5., 5., 5.)], 50.),
    ] {
        let geometry = fill(&rings);
        assert_eq!(canonical_geometry_metrics(&geometry).1, area, "{rings:?}");
        assert_area(canonical_fill_metrics(&geometry, PathFillRule::EvenOdd).1, area, &format!("{rings:?}"));
    }
}

#[test]
fn non_finite_rings_are_left_out_of_the_parity_region() {
    // A ring without a finite box never becomes a fill ring, so the bow tie beside it still
    // fills both lobes instead of falling back to its netted signed area.
    let bow_tie = vec![[0., 0.], [10., 10.], [10., 0.], [0., 10.]];
    let geometry = fill(&[vec![[f64::NAN, f64::INFINITY]], bow_tie.clone(), Vec::new()]);
    assert_eq!(canonical_fill_rings(&geometry), [bow_tie]);
    assert_area(canonical_fill_metrics(&geometry, PathFillRule::EvenOdd).1, 50., "bow tie beside non-finite rings");
}

#[test]
fn non_zero_fills_measure_their_winding_region_not_parity() {
    // Same-direction nesting winds twice inside the inner square and overlapping squares paint
    // their union under non-zero, so shell minus holes (64, 200) and even-odd (64, 150) both
    // miss the painted 100 and 175.
    let nested = [square(0., 0., 10.), square(2., 2., 6.)];
    let overlapping = [square(0., 0., 10.), square(5., 5., 10.)];
    for (rings, kernel, even_odd, non_zero) in [(&nested, 64., 64., 100.), (&overlapping, 200., 150., 175.)] {
        let geometry = fill(rings);
        assert_eq!(canonical_geometry_metrics(&geometry).1, kernel, "{rings:?}");
        assert_area(canonical_fill_metrics(&geometry, PathFillRule::EvenOdd).1, even_odd, &format!("{rings:?}"));
        assert_area(canonical_fill_metrics(&geometry, PathFillRule::NonZero).1, non_zero, &format!("{rings:?}"));
    }
}

#[test]
fn non_zero_fills_with_alternating_nesting_keep_the_kernel_metrics_exactly() {
    // A clockwise hole in a counter-clockwise shell (and a counter-clockwise island inside it)
    // alternate with depth, so non-zero agrees with shell minus holes and skips the overlay.
    let mut hole = square(2., 2., 6.);
    hole.reverse();
    let geometry = fill(&[square(0., 0., 10.), hole, square(4., 4., 2.)]);
    let kernel = canonical_geometry_metrics(&geometry);
    assert_eq!(kernel.1, 68.);
    assert_eq!(canonical_fill_metrics(&geometry, PathFillRule::NonZero), kernel);
    assert_eq!(canonical_fill_metrics(&geometry, PathFillRule::EvenOdd), kernel);
}

#[test]
fn overlay_grid_failure_reports_fallback_for_self_crossing_fill() {
    // Coordinates are finite so they pass ring filtering, yet exceed MAX_OVERLAY_ABS_COORD so
    // `overlay_fill_rule_polygons` returns `None`. A self-crossing bow-tie must flag the fallback
    // instead of silently presenting kernel signed area (0) as a verified painted area.
    let m = 2e12_f64;
    let bowtie = vec![[m, m], [m + 10., m + 10.], [m + 10., m], [m, m + 10.]];
    let geometry = fill(&[bowtie]);
    let kernel = canonical_geometry_metrics(&geometry);
    let (length, area, overlay_fallback) =
        canonical_fill_metrics_checked(&geometry, PathFillRule::EvenOdd);
    assert!(overlay_fallback, "expected overlay_fallback=true when coords exceed overlay grid");
    assert_eq!((length, area), kernel);
}
