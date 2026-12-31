//! Project WIPEOUTs and complete label occurrences into the same, pre-resize
//! pixel space. A handle alone cannot identify a repeated INSERT or a viewport.
//!
//! Deleting a label is irreversible for the consumer, so a label is dropped only
//! when an exact Boolean difference proves that later masks leave none of its
//! visible runs uncovered. The scene-level `apply_wipeout_occlusion` heuristic
//! samples text on a 5×5 grid and would erase labels seen through a narrow seam.
use super::{PixelLabelItem, PixelProjector, RichPrimitive, RichSceneIR, SvgViewport};
use crate::render::intersect_polygon_rect_f64;
use crate::scene_ir::polygon_difference_even_odd_clips;
use rstar::primitives::{GeomWithData, Rectangle};
use rstar::{RTree, AABB};
use std::collections::HashMap;

struct Mask {
    ring: Vec<(f64, f64)>,
    bbox: [f64; 4],
}

struct DrawnLabel {
    item: usize,
    /// Masks recorded before the label was drawn sit below it.
    masks_below: usize,
    runs: Vec<[f64; 4]>,
}

#[derive(Default)]
struct Scope {
    remaining: usize,
    masks: Vec<Mask>,
    labels: Vec<DrawnLabel>,
}

pub(super) struct DrawnLabels {
    items: Vec<PixelLabelItem>,
    // A layout can contain multiple views of the same drawing. A mask
    // clipped to one view must never erase a label in another.
    scopes: HashMap<Option<u32>, Scope>,
}

impl DrawnLabels {
    pub(super) fn new(ir: &RichSceneIR) -> Self {
        let mut scopes = HashMap::<_, Scope>::new();
        for prim in &ir.primitives {
            if let RichPrimitive::WipeoutMask { clip_id, .. } = prim {
                scopes.entry(*clip_id).or_default().remaining += 1;
            }
        }
        Self {
            items: Vec::with_capacity(ir.visible_texts),
            scopes,
        }
    }

    pub(super) fn needs_coverage(&self, clip_id: Option<u32>) -> bool {
        self.scopes.get(&clip_id).is_some_and(|s| s.remaining > 0)
    }

    /// `visible_runs` are the unrounded pixel boxes of the label's ink. When no
    /// single run survived clipping, `whole` gives the unrounded box of the
    /// entire label; `pixel_bbox` is rounded to 0.01 px and may shrink. A label
    /// with neither cannot be certified and is always kept.
    pub(super) fn push(
        &mut self,
        item: PixelLabelItem,
        clip_id: Option<u32>,
        visible_runs: &[[f64; 4]],
        whole: impl FnOnce() -> Option<[f64; 4]>,
    ) {
        // No secondary pass for ordinary drawings or labels above the last mask.
        if let Some(scope) = self.scopes.get_mut(&clip_id).filter(|s| s.remaining > 0) {
            let runs = if visible_runs.is_empty() {
                whole().into_iter().collect()
            } else {
                visible_runs.to_vec()
            };
            if !runs.is_empty() {
                scope.labels.push(DrawnLabel {
                    item: self.items.len(),
                    masks_below: scope.masks.len(),
                    runs,
                });
            }
        }
        self.items.push(item);
    }

    pub(super) fn mask(&mut self, polygon: &[[f64; 2]], clip_id: Option<u32>, vp: &SvgViewport) {
        let ring = polygon.iter().map(|p| vp.to_px_f64(p[0], p[1])).collect();
        self.push_mask(ring, clip_id);
    }

    fn push_mask(&mut self, ring: Vec<(f64, f64)>, clip_id: Option<u32>) {
        let Some(scope) = self.scopes.get_mut(&clip_id) else {
            return;
        };
        scope.remaining = scope.remaining.saturating_sub(1);
        // A mask below every label hides none of them. A ring with a
        // non-finite vertex has no exact shape to certify coverage with.
        if scope.labels.is_empty()
            || ring.len() < 3
            || !ring.iter().all(|p| p.0.is_finite() && p.1.is_finite())
        {
            return;
        }
        let bbox = ring.iter().fold(
            [f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY],
            |[x0, y0, x1, y1], &(x, y)| [x0.min(x), y0.min(y), x1.max(x), y1.max(y)],
        );
        scope.masks.push(Mask { ring, bbox });
    }

    pub(super) fn visible(mut self) -> Vec<PixelLabelItem> {
        let mut hidden = vec![false; self.items.len()];
        for scope in self.scopes.values() {
            if scope.masks.is_empty() {
                continue;
            }
            let tree = RTree::bulk_load(
                scope
                    .masks
                    .iter()
                    .enumerate()
                    .map(|(i, m)| {
                        let [x0, y0, x1, y1] = m.bbox;
                        GeomWithData::new(Rectangle::from_corners([x0, y0], [x1, y1]), i)
                    })
                    .collect(),
            );
            let mut above: Vec<&Mask> = Vec::new();
            for label in &scope.labels {
                // `push` records only labels with runs, so `all` is never vacuous.
                // A partially visible group still exports its complete text and original bounds.
                hidden[label.item] = label.runs.iter().all(|&[x0, y0, x1, y1]| {
                    above.clear();
                    let env = AABB::from_corners([x0, y0], [x1, y1]);
                    above.extend(
                        tree.locate_in_envelope_intersecting(env)
                            .filter(|hit| hit.data >= label.masks_below)
                            .map(|hit| &scope.masks[hit.data]),
                    );
                    run_covered([x0, y0, x1, y1], &above)
                });
            }
        }
        let mut flags = hidden.into_iter();
        self.items.retain(|_| !flags.next().unwrap_or(false));
        self.items
    }
}

/// `true` only when `run \ ⋃ masks` is empty.
///
/// Every renderer fills a WIPEOUT mask under the even-odd rule (`emit_wipeout_mask`,
/// `render_vello`, the SVG mask), and `extract_wipeout` keeps self-intersecting boundaries.
/// Each mask therefore covers only its own parity region: the winding-2 core of a one-ring
/// pentagram stays visible and must not certify coverage.
///
/// Each mask is first cut to a window that extends one run size beyond the run.
/// The cut lies outside the run, so it neither opens nor closes any gap inside
/// it, and the overlay's integer grid scales with the label instead of with a
/// sheet-sized mask.
fn run_covered(run: [f64; 4], masks: &[&Mask]) -> bool {
    let [x0, y0, x1, y1] = run;
    if masks.is_empty() || !run.iter().all(|v| v.is_finite()) || x1 <= x0 || y1 <= y0 {
        return false;
    }
    // Necessary condition: the masks together must reach every side of the run.
    let reach = masks.iter().fold(
        [f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY],
        |[a, b, c, d], m| {
            [a.min(m.bbox[0]), b.min(m.bbox[1]), c.max(m.bbox[2]), d.max(m.bbox[3])]
        },
    );
    if reach[0] > x0 || reach[1] > y0 || reach[2] < x1 || reach[3] < y1 {
        return false;
    }
    let pad = (x1 - x0).max(y1 - y0);
    let window = [x0 - pad, y0 - pad, x1 + pad, y1 + pad];
    let rings: Vec<Vec<[f64; 2]>> = masks
        .iter()
        .map(|m| {
            intersect_polygon_rect_f64(&m.ring, window)
                .iter()
                .map(|&(x, y)| [x, y])
                .collect::<Vec<_>>()
        })
        .filter(|ring| ring.len() >= 3)
        .collect();
    if rings.is_empty() {
        return false;
    }
    let clips: Vec<&[[f64; 2]]> = rings.iter().map(Vec::as_slice).collect();
    let rect = [[x0, y0], [x1, y0], [x1, y1], [x0, y1]];
    polygon_difference_even_odd_clips(&rect, &clips, [x0, y0])
        .polygons
        .is_empty()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x0: f64, y0: f64, x1: f64, y1: f64) -> Mask {
        Mask {
            ring: vec![(x0, y0), (x1, y0), (x1, y1), (x0, y1)],
            bbox: [x0, y0, x1, y1],
        }
    }

    fn covered(run: [f64; 4], masks: &[Mask]) -> bool {
        run_covered(run, &masks.iter().collect::<Vec<_>>())
    }

    const RUN: [f64; 4] = [0., 0., 100., 10.];

    #[test]
    fn exact_coverage_hides_tiled_and_overlapping_masks() {
        assert!(covered(RUN, &[rect(-1., -1., 101., 11.)]));
        // Touching tiles share an edge and leave no seam.
        assert!(covered(RUN, &[rect(-1., -1., 40., 11.), rect(40., -1., 101., 11.)]));
        assert!(covered(RUN, &[rect(-1., -1., 101., 5.), rect(-1., 5., 101., 11.)]));
        assert!(covered(RUN, &[rect(-1., -1., 60., 11.), rect(40., -1., 101., 11.)]));
        // A run edge on the mask boundary is still covered.
        assert!(covered(RUN, &[rect(0., 0., 100., 10.)]));
        // A convex, non-rectangular mask containing the whole run.
        let diamond = Mask {
            ring: vec![(50., -60.), (160., 5.), (50., 70.), (-60., 5.)],
            bbox: [-60., -60., 160., 70.],
        };
        assert!(covered(RUN, &[diamond]));
    }

    #[test]
    fn narrow_seams_between_masks_keep_the_run() {
        // The seam lies between the 5×5 sample columns at 30 % and 50 %.
        assert!(!covered(RUN, &[rect(-1., -1., 44.9, 11.), rect(45.1, -1., 101., 11.)]));
        assert!(!covered(RUN, &[rect(-1., -1., 40., 11.), rect(40.001, -1., 101., 11.)]));
        assert!(!covered(RUN, &[rect(-1., -1., 101., 3.9), rect(-1., 4.1, 101., 11.)]));
        // A sheet-sized mask keeps a thin seam resolvable.
        assert!(!covered(RUN, &[rect(-1e9, -1e9, 40., 1e9), rect(40.001, -1e9, 1e9, 1e9)]));
    }

    #[test]
    fn partial_or_missing_coverage_keeps_the_run() {
        assert!(!covered(RUN, &[]));
        assert!(!covered(RUN, &[rect(0.5, -1., 101., 11.)]));
        assert!(!covered(RUN, &[rect(-1., -1., 99.5, 11.)]));
        // A notch cut into an otherwise covering mask.
        let notched = Mask {
            ring: vec![
                (-1., -1.),
                (101., -1.),
                (101., 11.),
                (51., 11.),
                (50., 5.),
                (49., 11.),
                (-1., 11.),
            ],
            bbox: [-1., -1., 101., 11.],
        };
        assert!(!covered(RUN, &[notched]));
        // A run without area cannot be certified.
        assert!(!covered([0., 0., 0., 10.], &[rect(-1., -1., 101., 11.)]));
        assert!(!covered([0., 0., f64::NAN, 10.], &[rect(-1., -1., 101., 11.)]));
    }

    fn star(cx: f64, cy: f64, r: f64) -> Mask {
        let ring: Vec<(f64, f64)> = (0..5)
            .map(|k| {
                let t = std::f64::consts::FRAC_PI_2 + (k as f64) * 4.0 * std::f64::consts::PI / 5.0;
                (cx + r * t.cos(), cy + r * t.sin())
            })
            .collect();
        let bbox = ring.iter().fold(
            [f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY],
            |[x0, y0, x1, y1], &(x, y)| [x0.min(x), y0.min(y), x1.max(x), y1.max(y)],
        );
        Mask { ring, bbox }
    }

    #[test]
    fn even_odd_pentagram_core_keeps_the_run() {
        // The core winds twice and is painted empty; the run inside it stays visible.
        let core = [45., 0., 55., 10.];
        assert!(!covered(core, &[star(50., 5., 100.)]));
        // An arm winds once and hides a run inside it.
        assert!(covered([48., 78., 52., 82.], &[star(50., 5., 100.)]));
        // A second mask over the core closes the hole.
        assert!(covered(core, &[star(50., 5., 100.), rect(40., -5., 60., 15.)]));
        // A bow tie crossing itself covers a run in either lobe, not one above its waist.
        let bow = || Mask {
            ring: vec![(-10., -10.), (10., 10.), (10., -10.), (-10., 10.)],
            bbox: [-10., -10., 10., 10.],
        };
        assert!(covered([5., -1., 8., 1.], &[bow()]));
        assert!(covered([-8., -1., -5., 1.], &[bow()]));
        assert!(!covered([-1., 6., 1., 8.], &[bow()]));
    }

    fn item(text: &str) -> PixelLabelItem {
        PixelLabelItem {
            text: text.into(),
            etype: "TEXT".into(),
            layer: "0".into(),
            handle: None,
            world_xy: [0.; 2],
            pixel_bbox: RUN,
            norm_bbox: [0.; 4],
            height_px: 10.,
        }
    }

    fn labels(masks: &[(Option<u32>, usize)]) -> DrawnLabels {
        let mut scopes = HashMap::<_, Scope>::new();
        for &(clip_id, count) in masks {
            scopes.entry(clip_id).or_default().remaining += count;
        }
        DrawnLabels { items: Vec::new(), scopes }
    }

    fn texts(drawn: DrawnLabels) -> Vec<String> {
        drawn.visible().into_iter().map(|item| item.text).collect()
    }

    fn cover() -> Vec<(f64, f64)> {
        vec![(-1., -1.), (101., -1.), (101., 11.), (-1., 11.)]
    }

    #[test]
    fn only_later_masks_in_the_same_view_hide_a_label() {
        let mut drawn = labels(&[(Some(1), 1), (Some(2), 1)]);
        drawn.push(item("below"), Some(1), &[], || Some(RUN));
        drawn.push(item("other view"), Some(2), &[RUN], || None);
        drawn.push_mask(cover(), Some(1));
        drawn.push(item("above"), Some(1), &[RUN], || None);
        drawn.push_mask(vec![(-1., -1.), (101., -1.), (101., 11.)], Some(2));
        assert_eq!(texts(drawn), ["other view", "above"]);
    }

    #[test]
    fn every_visible_run_of_a_label_must_be_covered() {
        let second = [0., 20., 100., 30.];
        let mut drawn = labels(&[(None, 2)]);
        // The whole-label box is only a fallback for labels without runs.
        drawn.push(item("two lines"), None, &[RUN, second], || Some(RUN));
        drawn.push(item("one line"), None, &[RUN], || None);
        // Labels without certified boxes are never removed.
        drawn.push(item("no runs"), None, &[], || None);
        drawn.push_mask(cover(), None);
        drawn.push_mask(vec![(-1., 19.9), (101., 19.9), (101., 25.), (-1., 25.)], None);
        assert_eq!(texts(drawn), ["two lines", "no runs"]);
    }
}
