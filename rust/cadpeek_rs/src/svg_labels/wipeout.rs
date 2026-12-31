//! Project WIPEOUTs and complete label occurrences into the same, pre-resize
//! pixel space. A handle alone cannot identify a repeated INSERT or a viewport.
use super::{PixelLabelItem, PixelProjector, RichPrimitive, RichSceneIR, SvgViewport};
use crate::scene_ir::{apply_wipeout_occlusion, SceneEntity};
use std::collections::HashMap;

#[derive(Default)]
struct Scope {
    remaining: usize,
    events: Vec<SceneEntity>,
    labels: Vec<(usize, std::ops::Range<usize>)>,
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

    pub(super) fn push(
        &mut self,
        item: PixelLabelItem,
        clip_id: Option<u32>,
        visible_runs: &[[f64; 4]],
    ) {
        // No secondary scene for ordinary drawings or labels above the last mask.
        if let Some(scope) = self.scopes.get_mut(&clip_id).filter(|s| s.remaining > 0) {
            let boxes = if visible_runs.is_empty() {
                std::slice::from_ref(&item.pixel_bbox)
            } else {
                visible_runs
            };
            let start = scope.events.len();
            scope.events.extend(boxes.iter().map(|&bbox| SceneEntity {
                bbox,
                // Only the presence of text is needed by the scene coverage test.
                text: Some(String::new()),
                ..Default::default()
            }));
            scope
                .labels
                .push((self.items.len(), start..scope.events.len()));
        }
        self.items.push(item);
    }

    pub(super) fn mask(&mut self, polygon: &[[f64; 2]], clip_id: Option<u32>, vp: &SvgViewport) {
        let Some(scope) = self.scopes.get_mut(&clip_id) else {
            return;
        };
        scope.remaining = scope.remaining.saturating_sub(1);
        if scope.labels.is_empty() {
            return;
        }
        let points: Vec<[f64; 2]> = polygon
            .iter()
            .map(|p| vp.to_px_f64(p[0], p[1]).into())
            .collect();
        if let Some(bbox) = cad_kernel::geom2d::bbox_from_points(&points) {
            scope.events.push(SceneEntity {
                etype: "WIPEOUT".into(),
                points,
                bbox,
                ..Default::default()
            });
        }
    }

    pub(super) fn visible(mut self) -> Vec<PixelLabelItem> {
        if self.scopes.is_empty() {
            return self.items;
        }
        let mut hidden = vec![false; self.items.len()];
        for mut scope in self.scopes.into_values() {
            if apply_wipeout_occlusion(&mut scope.events) == 0 {
                continue;
            }
            // A partially visible group still exports its complete text and original bounds.
            for (index, runs) in scope.labels {
                hidden[index] = scope.events[runs].iter().all(|run| run.occluded_by_wipeout);
            }
        }
        let mut flags = hidden.into_iter();
        self.items.retain(|_| !flags.next().unwrap_or(false));
        self.items
    }
}
