//! Project WIPEOUTs and complete label occurrences into the same, pre-resize
//! pixel space. A handle alone cannot identify a repeated INSERT or a viewport.
use super::{PixelLabelItem, PixelProjector, RichPrimitive, RichSceneIR, SvgViewport};
use crate::scene_ir::{apply_wipeout_occlusion, SceneEntity};
use std::collections::HashMap;

#[derive(Default)]
struct Scope {
    remaining: usize,
    events: Vec<SceneEntity>,
    indices: Vec<usize>,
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

    pub(super) fn push(&mut self, item: PixelLabelItem, clip_id: Option<u32>) {
        // No secondary scene for ordinary drawings or labels above the last mask.
        if let Some(scope) = self.scopes.get_mut(&clip_id).filter(|s| s.remaining > 0) {
            scope.indices.push(self.items.len());
            scope.events.push(SceneEntity {
                bbox: item.pixel_bbox,
                // Only the presence of text is needed by the scene coverage test.
                text: Some(String::new()),
                ..Default::default()
            });
        }
        self.items.push(item);
    }

    pub(super) fn mask(&mut self, polygon: &[[f64; 2]], clip_id: Option<u32>, vp: &SvgViewport) {
        let Some(scope) = self.scopes.get_mut(&clip_id) else {
            return;
        };
        scope.remaining = scope.remaining.saturating_sub(1);
        if scope.indices.is_empty() {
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
            let labels = scope.events.iter().filter(|e| e.text.is_some());
            for (index, label) in scope.indices.into_iter().zip(labels) {
                hidden[index] = label.occluded_by_wipeout;
            }
        }
        let mut flags = hidden.into_iter();
        self.items.retain(|_| !flags.next().unwrap_or(false));
        self.items
    }
}
