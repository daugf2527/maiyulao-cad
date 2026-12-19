//! Kernel 2D polygon Boolean overlay primitives backed by `i_overlay`.
//!
//! Encapsulates single-threaded `i_overlay` solver configuration and safe local-origin
//! coordinate translation inside `scene_ir`, so domain modules never import `i_overlay`
//! directly.

use i_overlay::core::fill_rule::FillRule;
use i_overlay::core::overlay_rule::OverlayRule;
use i_overlay::float::overlay::FloatOverlay;

use super::{contour_signed_area, SINGLE_THREAD_OVERLAY_SOLVER};

/// Outcome of a 2D polygon Boolean difference `subject \ (⋃ clips)`.
#[derive(Debug, Clone)]
pub(crate) struct DifferenceOutcome {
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
pub(crate) fn polygon_difference_net_and_largest_shell(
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
    let mut overlay = FloatOverlay::<[f64; 2], i64>::new_empty(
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
        let mut a = contour_signed_area(&sh[0]).abs();
        for hole in &sh[1..] {
            a -= contour_signed_area(hole).abs();
        }
        let a_pos = a.max(0.0);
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
}
