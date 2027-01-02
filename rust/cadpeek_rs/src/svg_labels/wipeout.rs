//! Project WIPEOUTs and complete label occurrences into the same, pre-resize
//! pixel space. A handle alone cannot identify a repeated INSERT or a viewport.
//!
//! Deleting a label is irreversible for the consumer, so a label is dropped only
//! when an exact Boolean difference proves that later masks leave none of its
//! visible runs uncovered. The scene-level `apply_wipeout_occlusion` heuristic
//! samples text on a 5×5 grid and would erase labels seen through a narrow seam.
use super::{PixelLabelItem, PixelProjector, RichPrimitive, RichSceneIR, SvgViewport};
use crate::render::intersect_polygon_rect_f64;
use crate::rich_ir::{clip_chain, ClipRegion};
use crate::scene_ir::{polygon_difference_painted_components, PathFillRule};
use rstar::primitives::{GeomWithData, Rectangle};
use rstar::{RTree, AABB};
use std::collections::HashMap;

struct Mask {
    order: usize,
    clip_id: Option<u32>,
    ring: Vec<(f64, f64)>,
    bbox: [f64; 4],
}

struct DrawnLabel {
    item: usize,
    order: usize,
    clip_id: Option<u32>,
    runs: Vec<[f64; 4]>,
}

/// True when a mask clipped to `mask_clip` covers the full clip region of `label_clip`.
///
/// Each label's `visible_runs` are already intersected with `clip_chain(clips, label_clip)`.
/// Therefore an unclipped mask (`None`) or a mask in any ancestor clip along that chain
/// applies across every visible run, while sibling viewports and sibling `XCLIP` regions
/// remain strictly isolated.
#[inline]
fn mask_clip_covers_label(
    clips: &[ClipRegion],
    mask_clip: Option<u32>,
    label_clip: Option<u32>,
) -> bool {
    if mask_clip == label_clip {
        return true;
    }
    match mask_clip {
        None => true,
        Some(m_id) => clip_chain(clips, label_clip).any(|id| id == m_id),
    }
}

pub(super) struct DrawnLabels {
    clips: Vec<ClipRegion>,
    remaining_by_clip: HashMap<Option<u32>, usize>,
    seq: usize,
    items: Vec<PixelLabelItem>,
    masks: Vec<Mask>,
    labels: Vec<DrawnLabel>,
}

impl DrawnLabels {
    pub(super) fn new(ir: &RichSceneIR) -> Self {
        let mut remaining_by_clip = HashMap::<Option<u32>, usize>::new();
        for prim in &ir.primitives {
            if let RichPrimitive::WipeoutMask { clip_id, .. } = prim {
                *remaining_by_clip.entry(*clip_id).or_default() += 1;
            }
        }
        Self {
            clips: if remaining_by_clip.is_empty() {
                Vec::new()
            } else {
                ir.clips.clone()
            },
            remaining_by_clip,
            seq: 0,
            items: Vec::with_capacity(ir.visible_texts),
            masks: Vec::new(),
            labels: Vec::new(),
        }
    }

    pub(super) fn needs_coverage(&self, clip_id: Option<u32>) -> bool {
        self.remaining_by_clip
            .iter()
            .any(|(&m_clip, &rem)| rem > 0 && mask_clip_covers_label(&self.clips, m_clip, clip_id))
    }

    /// `visible_runs` are the unrounded pixel boxes of the label's ink, including
    /// runs clipped to slivers too thin to export as labels. When no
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
        let order = self.seq;
        self.seq = self.seq.saturating_add(1);
        // No secondary pass for ordinary drawings or labels above every covering mask.
        if self.needs_coverage(clip_id) {
            let runs = if visible_runs.is_empty() {
                whole().into_iter().collect()
            } else {
                visible_runs.to_vec()
            };
            if !runs.is_empty() {
                self.labels.push(DrawnLabel {
                    item: self.items.len(),
                    order,
                    clip_id,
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
        let order = self.seq;
        self.seq = self.seq.saturating_add(1);
        if let Some(rem) = self.remaining_by_clip.get_mut(&clip_id) {
            *rem = rem.saturating_sub(1);
        } else {
            return;
        }
        // A mask below every covering label hides none of them. A ring with a
        // non-finite vertex has no exact shape to certify coverage with.
        // Self-overlapping rings are kept verbatim: `run_covered` reads each
        // ring by the even-odd rule the renderers fill it with.
        let has_target = self
            .labels
            .iter()
            .any(|l| mask_clip_covers_label(&self.clips, clip_id, l.clip_id));
        if !has_target
            || ring.len() < 3
            || !ring.iter().all(|p| p.0.is_finite() && p.1.is_finite())
        {
            return;
        }
        let bbox = ring.iter().fold(
            [f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY],
            |[x0, y0, x1, y1], &(x, y)| [x0.min(x), y0.min(y), x1.max(x), y1.max(y)],
        );
        self.masks.push(Mask {
            order,
            clip_id,
            ring,
            bbox,
        });
    }

    pub(super) fn visible(mut self) -> Vec<PixelLabelItem> {
        if !self.masks.is_empty() && !self.labels.is_empty() {
            let tree = RTree::bulk_load(
                self.masks
                    .iter()
                    .enumerate()
                    .map(|(i, m)| {
                        let [x0, y0, x1, y1] = m.bbox;
                        GeomWithData::new(Rectangle::from_corners([x0, y0], [x1, y1]), i)
                    })
                    .collect(),
            );
            let mut hidden = vec![false; self.items.len()];
            let mut above: Vec<&Mask> = Vec::new();
            for label in &self.labels {
                // `push` records only labels with runs, so `all` is never vacuous.
                // A partially visible group still exports its complete text and original bounds.
                hidden[label.item] = label.runs.iter().all(|&[x0, y0, x1, y1]| {
                    above.clear();
                    let env = AABB::from_corners([x0, y0], [x1, y1]);
                    above.extend(
                        tree.locate_in_envelope_intersecting(env)
                            .map(|hit| &self.masks[hit.data])
                            .filter(|m| {
                                m.order > label.order
                                    && mask_clip_covers_label(&self.clips, m.clip_id, label.clip_id)
                            }),
                    );
                    run_covered([x0, y0, x1, y1], &above)
                });
            }
            let mut flags = hidden.into_iter();
            self.items.retain(|_| !flags.next().unwrap_or(false));
        }
        self.items
    }
}

/// `true` only when `run \ ⋃ masks` is empty.
///
/// Each mask covers what its ring paints alone under `EvenOdd`, the rule the
/// SVG, vello and raster paths fill a `WipeoutMask` with. Where a ring overlaps
/// itself (a pentagram's core, a boundary traced twice) the winding is even and
/// nothing is painted, so the text there stays visible. For one ring the
/// even-odd region lies inside the non-zero one, so this never claims coverage
/// that a non-zero fill would not paint either.
///
/// Each mask is first cut to a window that extends one run size beyond the run.
/// The cut lies outside the run, so it neither opens nor closes any gap inside
/// it and keeps every winding number inside the window, and the overlay's
/// integer grid scales with the label instead of with a sheet-sized mask.
fn run_covered(run: [f64; 4], masks: &[&Mask]) -> bool {
    let [x0, y0, x1, y1] = run;
    let (w, h) = (x1 - x0, y1 - y0);
    if masks.is_empty()
        || !run.iter().all(|v| v.is_finite())
        || !(w.is_finite() && h.is_finite() && w > 0.0 && h > 0.0)
    {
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
    // Clip each mask to a per-axis padded window and map the run to the unit square [0, 1]^2.
    // An invertible positive affine transform preserves Boolean coverage and EvenOdd winding
    // while preventing f64 area underflow on tiny runs and i32 snap collapse on thin slivers.
    let window = [x0 - w, y0 - h, x1 + w, y1 + h];
    if !window.iter().all(|v| v.is_finite())
        || window[0] >= x0
        || window[1] >= y0
        || window[2] <= x1
        || window[3] <= y1
    {
        return false;
    }
    let inv_w = 1.0 / w;
    let inv_h = 1.0 / h;
    if !(inv_w.is_finite() && inv_h.is_finite()) {
        return false;
    }
    let rings: Vec<Vec<[f64; 2]>> = masks
        .iter()
        .map(|m| {
            intersect_polygon_rect_f64(&m.ring, window)
                .iter()
                .map(|&(x, y)| [(x - x0) * inv_w, (y - y0) * inv_h])
                .collect::<Vec<_>>()
        })
        .filter(|ring| ring.len() >= 3)
        .collect();
    if rings.is_empty()
        || rings
            .iter()
            .any(|r| r.iter().any(|p| !p[0].is_finite() || !p[1].is_finite()))
    {
        return false;
    }
    let clips: Vec<&[[f64; 2]]> = rings.iter().map(Vec::as_slice).collect();
    let unit = [[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]];
    polygon_difference_painted_components(&unit, &clips, PathFillRule::EvenOdd, [0.0, 0.0])
        .polygons
        .is_empty()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x0: f64, y0: f64, x1: f64, y1: f64) -> Mask {
        Mask {
            order: 0,
            clip_id: None,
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
            order: 0,
            clip_id: None,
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
    fn sliver_runs_are_certified_like_any_other() {
        // A run clipped to 0.3 px at a viewport edge.
        let sliver = [0., 20., 100., 20.3];
        assert!(covered(sliver, &[rect(-1., 19., 101., 21.)]));
        assert!(!covered(sliver, &[rect(-1., 20.1, 101., 21.)]));
        assert!(!covered(sliver, &[rect(-1., 19., 101., 20.29)]));
        assert!(!covered(sliver, &[rect(-1., -1., 101., 11.)]));
    }

    #[test]
    fn partial_or_missing_coverage_keeps_the_run() {
        assert!(!covered(RUN, &[]));
        assert!(!covered(RUN, &[rect(0.5, -1., 101., 11.)]));
        assert!(!covered(RUN, &[rect(-1., -1., 99.5, 11.)]));
        // A notch cut into an otherwise covering mask.
        let notched = Mask {
            order: 0,
            clip_id: None,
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
        // A run without representable extent cannot be certified; tiny representable slivers
        // preserve coverage and seams via unit-square affine mapping.
        assert!(!covered([0., 0., 0., 10.], &[rect(-1., -1., 101., 11.)]));
        assert!(!covered([0., 0., f64::NAN, 10.], &[rect(-1., -1., 101., 11.)]));
        assert!(!covered([0., 0., 1e-200, 1e-200], &[rect(0.5e-200, -1., 1., 1.)]));
        assert!(covered([0., 0., 1e-200, 1e-200], &[rect(-1., -1., 1., 1.)]));
        assert!(!covered([0., 0., 1e-12, 1.], &[rect(-1., -1., 0.2e-12, 2.), rect(0.5e-12, -1., 2., 2.)]));
        assert!(covered([0., 0., 1e-12, 1.], &[rect(-1., -1., 2., 2.)]));
        // Run where x0 + w loses precision in f64 cannot be certified safely.
        assert!(!covered([1e20, 0., 1e20 + 1e3, 10.], &[rect(0., -1., 2e20, 11.)]));
    }

    fn ring(points: &[(f64, f64)]) -> Mask {
        let bbox = points.iter().fold(
            [f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY],
            |[x0, y0, x1, y1], &(x, y)| [x0.min(x), y0.min(y), x1.max(x), y1.max(y)],
        );
        Mask {
            order: 0,
            clip_id: None,
            ring: points.to_vec(),
            bbox,
        }
    }

    /// A pentagram around the run's centre; its core pentagon (winding 2)
    /// contains the whole run.
    fn pentagram(radius: f64) -> Vec<(f64, f64)> {
        (0..5_u32)
            .map(|k| {
                let t = std::f64::consts::FRAC_PI_2 + f64::from(k) * 4.0 * std::f64::consts::PI / 5.0;
                (50. + radius * t.cos(), 5. + radius * t.sin())
            })
            .collect()
    }

    #[test]
    fn self_overlapping_masks_cover_only_what_even_odd_paints() {
        // Renderers leave the pentagram's core unpainted, so the text shows.
        assert!(!covered(RUN, &[ring(&pentagram(1000.))]));
        // The same outline as a simple decagon paints the core.
        let star = pentagram(1000.);
        let inner = 1000. * (0.4 * std::f64::consts::PI).cos() / (0.2 * std::f64::consts::PI).cos();
        let decagon: Vec<(f64, f64)> = (0..10_u32)
            .map(|k| {
                let r = if k % 2 == 0 { 1000. } else { inner };
                let t = std::f64::consts::FRAC_PI_2 + f64::from(k) * std::f64::consts::PI / 5.0;
                (50. + r * t.cos(), 5. + r * t.sin())
            })
            .collect();
        assert!((decagon[0].0 - star[0].0).abs() < 1e-9 && (decagon[0].1 - star[0].1).abs() < 1e-9);
        assert!(covered(RUN, &[ring(&decagon)]));

        // A covering rectangle traced twice, in either direction, paints nothing.
        let mut twice = cover();
        twice.extend(cover());
        assert!(!covered(RUN, &[ring(&twice)]));
        twice.reverse();
        assert!(!covered(RUN, &[ring(&twice)]));
        // Masks still union: a later simple mask covers what the doubled one leaves.
        assert!(covered(RUN, &[ring(&twice), rect(-1., -1., 101., 11.)]));
        assert!(!covered(RUN, &[ring(&twice), rect(-1., -1., 60., 11.)]));

        // A self-crossing bow-tie whose left lobe (winding 1) holds the run
        // covers it: crossing rings are read, not rejected.
        let bow_tie = [(-1., -1.), (101., -1.), (300., 50.), (300., -40.), (101., 11.), (-1., 11.)];
        assert!(covered(RUN, &[ring(&bow_tie)]));
        // A sheet-sized pentagram still keeps the run through its core.
        assert!(!covered(RUN, &[ring(&pentagram(1e9))]));
    }

    #[test]
    fn labels_under_unpainted_self_overlaps_survive() {
        let mut twice = cover();
        twice.extend(cover());
        let mut drawn = labels(&[(None, 2)]);
        drawn.push(item("in the core"), None, &[RUN], || None);
        drawn.push(item("doubled"), None, &[[0., 2000., 100., 2010.]], || None);
        drawn.push_mask(pentagram(1000.), None);
        drawn.push_mask(twice.into_iter().map(|(x, y)| (x, y + 2000.)).collect(), None);
        assert_eq!(texts(drawn), ["in the core", "doubled"]);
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

    fn labels_with_clips(masks: &[(Option<u32>, usize)], clips: Vec<ClipRegion>) -> DrawnLabels {
        let mut remaining_by_clip = HashMap::<Option<u32>, usize>::new();
        for &(clip_id, count) in masks {
            *remaining_by_clip.entry(clip_id).or_default() += count;
        }
        DrawnLabels {
            clips,
            remaining_by_clip,
            seq: 0,
            items: Vec::new(),
            masks: Vec::new(),
            labels: Vec::new(),
        }
    }

    fn labels(masks: &[(Option<u32>, usize)]) -> DrawnLabels {
        labels_with_clips(masks, Vec::new())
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
    fn unclipped_and_ancestor_masks_cover_nested_clips_without_crossing_siblings() {
        let region = |parent_clip: Option<u32>| ClipRegion {
            polygon_world: vec![[0., 0.], [100., 0.], [100., 100.], [0., 100.]],
            inverted: false,
            parent_clip,
        };
        let clips = vec![region(None), region(Some(0)), region(None)];
        let mut drawn = labels_with_clips(&[(None, 1), (Some(0), 1)], clips);
        drawn.push(item("nested_under_none"), Some(1), &[RUN], || None);
        drawn.push_mask(cover(), None);
        drawn.push(item("drawn_after_none"), Some(1), &[RUN], || None);
        drawn.push(item("sibling_after_none"), Some(2), &[RUN], || None);
        drawn.push_mask(cover(), Some(0));
        assert_eq!(texts(drawn), ["sibling_after_none"]);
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

    #[test]
    fn a_sliver_of_a_covered_label_keeps_it() {
        // Line one is fully masked; line two shows 0.3 px at the viewport edge.
        let sliver = [0., 20., 100., 20.3];
        let mut peeking = labels(&[(Some(1), 1)]);
        peeking.push(item("peeking"), Some(1), &[RUN, sliver], || Some(RUN));
        peeking.push_mask(cover(), Some(1));
        assert_eq!(texts(peeking), ["peeking"]);
        // Once the sliver is masked as well, nothing of the label is left.
        let mut masked = labels(&[(Some(1), 2)]);
        masked.push(item("masked"), Some(1), &[RUN, sliver], || Some(RUN));
        masked.push_mask(cover(), Some(1));
        masked.push_mask(vec![(-1., 19.), (101., 19.), (101., 21.), (-1., 21.)], Some(1));
        assert!(texts(masked).is_empty());
    }
}
