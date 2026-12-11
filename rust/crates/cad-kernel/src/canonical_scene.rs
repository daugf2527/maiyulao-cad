//! Unified `CanonicalScene` IR contract (`cad-kernel`).
//!
//! Combines geometric leaf primitives, compact 8-byte visual style/clip indices
//! (`style_id: u32, clip_id: u16, flags: u16`), deterministic draw-order sequence,
//! and R*-Tree spatial indexing in a single domain-agnostic data structure shared
//! by `inspect`, `query`, `measure`, `render`, `audit`, and `diff`.

use rstar::primitives::{GeomWithData, Rectangle};
use rstar::{RTree, AABB};
use serde::{Deserialize, Serialize};

/// Deduplicated visual style entry (ACI/TrueColor RGB, physical lineweight mm, linetype).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CanonicalVisualStyle {
    pub layer_name: String,
    pub aci: Option<u8>,
    pub rgb: [u8; 3],
    pub lineweight_mm: Option<f64>,
    pub linetype_name: String,
    pub world_lt_scale: f64,
}

/// Active viewport or `XCLIP` polygon clipping region.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CanonicalClipRegion {
    pub polygon: Vec<[f64; 2]>,
    pub inverted: bool,
}

/// Compact 8-byte visual & visibility flags attached to each [`CanonicalEntity`].
pub const FLAG_CLOSED: u16 = 1 << 0;
pub const FLAG_OCCLUDED: u16 = 1 << 1;
pub const FLAG_NONPLOT: u16 = 1 << 2;
pub const FLAG_IS_TEXT: u16 = 1 << 3;

/// Single canonical world-space leaf entity in [`CanonicalScene`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CanonicalEntity {
    pub handle: u64,
    pub etype: String,
    pub layer: String,
    pub bbox: [f64; 4],
    pub length: f64,
    pub area: f64,
    pub text: Option<String>,
    pub block_path: Vec<String>,
    /// Compact 8-byte rendering/clipping index (`style_id` + `clip_id` + `flags`).
    pub style_id: u32,
    pub clip_id: u16,
    pub flags: u16,
}

impl CanonicalEntity {
    #[inline]
    pub fn is_closed(&self) -> bool {
        (self.flags & FLAG_CLOSED) != 0
    }

    #[inline]
    pub fn is_occluded(&self) -> bool {
        (self.flags & FLAG_OCCLUDED) != 0
    }

    #[inline]
    pub fn is_nonplot(&self) -> bool {
        (self.flags & FLAG_NONPLOT) != 0
    }
}

/// Unified diagnostic & degradation counters recorded during canonical scene expansion.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct CanonicalDiagnostics {
    pub depth_truncated_count: usize,
    pub cycle_refs_count: usize,
    pub invalid_entities_skipped: usize,
    pub occluded_entities_count: usize,
    pub bbox_outliers_excluded: usize,
    pub degraded_reasons: Vec<String>,
}

/// Unified domain-agnostic CAD scene representation (`CanonicalScene`).
pub struct CanonicalScene {
    pub path: String,
    pub active_layout: String,
    pub ucs_deg: f64,
    pub visual_styles: Vec<CanonicalVisualStyle>,
    pub clip_regions: Vec<CanonicalClipRegion>,
    pub entities: Vec<CanonicalEntity>,
    pub entity_rtree: RTree<GeomWithData<Rectangle<[f64; 2]>, usize>>,
    pub extents_bbox: Option<[f64; 4]>,
    pub sheet_bbox: Option<[f64; 4]>,
    pub diagnostics: CanonicalDiagnostics,
}

impl CanonicalScene {
    /// Build a [`CanonicalScene`] with bulk-loaded R*-Tree and unified finite extents bbox.
    pub fn from_entities(
        path: String,
        active_layout: String,
        ucs_deg: f64,
        visual_styles: Vec<CanonicalVisualStyle>,
        clip_regions: Vec<CanonicalClipRegion>,
        entities: Vec<CanonicalEntity>,
        diagnostics: CanonicalDiagnostics,
    ) -> Self {
        let mut xmin = f64::INFINITY;
        let mut ymin = f64::INFINITY;
        let mut xmax = f64::NEG_INFINITY;
        let mut ymax = f64::NEG_INFINITY;
        let mut items = Vec::with_capacity(entities.len());

        for (idx, e) in entities.iter().enumerate() {
            if e.bbox.iter().all(|v| v.is_finite()) {
                let x0 = e.bbox[0].min(e.bbox[2]);
                let y0 = e.bbox[1].min(e.bbox[3]);
                let x1 = e.bbox[0].max(e.bbox[2]);
                let y1 = e.bbox[1].max(e.bbox[3]);
                xmin = xmin.min(x0);
                ymin = ymin.min(y0);
                xmax = xmax.max(x1);
                ymax = ymax.max(y1);
                items.push(GeomWithData::new(
                    Rectangle::from_corners([x0, y0], [x1, y1]),
                    idx,
                ));
            }
        }

        let extents_bbox = if xmin.is_finite() && xmax.is_finite() {
            Some([xmin, ymin, xmax, ymax])
        } else {
            None
        };

        Self {
            path,
            active_layout,
            ucs_deg,
            visual_styles,
            clip_regions,
            entities,
            entity_rtree: RTree::bulk_load(items),
            extents_bbox,
            sheet_bbox: extents_bbox,
            diagnostics,
        }
    }

    /// Query entity indices intersecting a world-space bounding box `[xmin, ymin, xmax, ymax]`.
    pub fn query_bbox(&self, bbox: [f64; 4]) -> Vec<usize> {
        let env = AABB::from_corners(
            [bbox[0].min(bbox[2]), bbox[1].min(bbox[3])],
            [bbox[0].max(bbox[2]), bbox[1].max(bbox[3])],
        );
        let mut hits: Vec<usize> = self
            .entity_rtree
            .locate_in_envelope_intersecting(env)
            .map(|h| h.data)
            .collect();
        hits.sort_unstable();
        hits
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_canonical_scene_rtree_query_and_extents_conservation() {
        let entities = vec![
            CanonicalEntity {
                handle: 1,
                etype: "LINE".into(),
                layer: "0".into(),
                bbox: [0.0, 0.0, 100.0, 50.0],
                length: 111.8,
                area: 0.0,
                text: None,
                block_path: vec![],
                style_id: 0,
                clip_id: 0,
                flags: 0,
            },
            CanonicalEntity {
                handle: 2,
                etype: "LWPOLYLINE".into(),
                layer: "WALL".into(),
                bbox: [200.0, 200.0, 300.0, 300.0],
                length: 400.0,
                area: 10000.0,
                text: None,
                block_path: vec!["ROOM_A".into()],
                style_id: 1,
                clip_id: 0,
                flags: FLAG_CLOSED,
            },
        ];
        let scene = CanonicalScene::from_entities(
            "test.dxf".into(),
            "Model".into(),
            0.0,
            vec![],
            vec![],
            entities,
            CanonicalDiagnostics::default(),
        );
        assert_eq!(scene.extents_bbox, Some([0.0, 0.0, 300.0, 300.0]));
        assert_eq!(scene.query_bbox([180.0, 180.0, 250.0, 250.0]), vec![1]);
        assert!(scene.entities[1].is_closed());
        assert!(!scene.entities[1].is_occluded());
    }
}
