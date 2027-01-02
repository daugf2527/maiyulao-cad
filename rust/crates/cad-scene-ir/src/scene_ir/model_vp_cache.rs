//! Multi-viewport ModelSpace spatial pruning & same-signature expansion cache (Wave 3 B9).
//!
//! Eliminates the `O(V * N)` redundant ModelSpace expansion when a PaperSpace layout contains
//! multiple `VIEWPORT`s (`V >= 2`), while guaranteeing 100% geometric, layer (`VPFROZEN`),
//! annotative-scale, `VPCLIP`, and 3D-camera conservation:
//!
//! 1. **Layer 1 (`ModelBBoxIndex` + `ViewportSpatialFilter`)**:
//!    Precomputes mathematically conservative local AABBs for every `BlockRecord` and top-level
//!    entity once per layout (O(N), zero `i_overlay`, zero SHX decoding). For every planar 2D
//!    viewport, inverse-projects `vp_box` into ModelSpace (`vp_model_aabb`) and prunes any
//!    entity or entire `INSERT`/`MINSERT` subtree guaranteed disjoint from `vp_model_aabb`
//!    **before** entering leaf tessellation or block recursion. Uncertain/unbounded entities
//!    (`Ray`, `XLine`, `Spline`, `Dimension`, `Solid3D`, `Unknown`, XREFs, FIELD texts,
//!    truncated MINSERTs, cyclic blocks, and 3D non-planar viewports) are **never** pruned.
//! 2. **Layer 2 (`VpExpandSignature` + `CachedViewportModelSnapshot`)**:
//!    When `>= 2` viewports share the exact same `(vp_frozen_sorted, anno_scale, vp_mat_linear_bits)`
//!    (differing only by a pure 2D PaperSpace translation `(dx, dy)`), expands `*Model_Space`
//!    **once** against the union of their `vp_model_aabb`s and materializes each viewport's
//!    entities/blocks/dim-samples via exact `(dx, dy)` translation prior to per-viewport
//!    `VPCLIP` and Jacobian rescaling.

use super::*;
use acadrust::entities::BoundaryEdge;
use cad_kernel::expander::{
    as_insert, block_base_point, check_block_expand, expand_insert_corner_cells_se3,
    minsert_grid_dims, resolve_block_record, BlockExpandGuard, LayerState,
};
use std::collections::HashMap;

/// Conservative 2D AABB classification for an entity or block definition.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ConservativeBounds {
    /// Guaranteed to emit zero geometry/instances (e.g. hidden by annotative scale or empty poly).
    Empty,
    /// Guaranteed superset `[min_x, min_y, max_x, max_y]` of all emitted geometry, text & attribs.
    Finite([f64; 4]),
    /// Uncertain, infinite, or diagnostic-bearing (XREF, cycle, Spline, Dimension, 3D, Proxy):
    /// MUST NEVER be spatially pruned.
    Unbounded,
}

impl ConservativeBounds {
    #[inline]
    fn merge(self, other: Self) -> Self {
        match (self, other) {
            (Self::Unbounded, _) | (_, Self::Unbounded) => Self::Unbounded,
            (Self::Empty, x) | (x, Self::Empty) => x,
            (Self::Finite(a), Self::Finite(b)) => Self::Finite(union_box(a, b)),
        }
    }
}

#[inline]
fn extend_bb(bb: &mut Option<[f64; 4]>, x: f64, y: f64) -> bool {
    if !x.is_finite() || !y.is_finite() {
        return false;
    }
    *bb = Some(match *bb {
        Some([x0, y0, x1, y1]) => [x0.min(x), y0.min(y), x1.max(x), y1.max(y)],
        None => [x, y, x, y],
    });
    true
}

#[inline]
fn extend_bb_rect(bb: &mut Option<[f64; 4]>, rect: [f64; 4]) -> bool {
    if !rect.iter().all(|v| v.is_finite()) {
        return false;
    }
    *bb = Some(match *bb {
        Some(cur) => union_box(cur, rect),
        None => rect,
    });
    true
}

/// True iff `vp_mat` is a finite planar 2D projection (zero Z-to-XY coupling) with invertible 2x2 part.
#[inline]
pub fn is_planar_2d_viewport(vp_mat: &Mat4) -> bool {
    if !vp_mat.0.iter().all(|v| v.is_finite()) {
        return false;
    }
    if vp_mat.0[2].abs() > 1e-12 || vp_mat.0[6].abs() > 1e-12 {
        return false;
    }
    let m = SceneMat2D::projected(*vp_mat);
    let det = m.det();
    det.is_finite() && det.abs() > 1e-18
}

/// Active ModelSpace spatial filter attached to a [`cad_kernel::expander::WalkHooks`] pass.
///
/// Represents one or more PaperSpace clip AABBs (`paper_boxes`, in the walker's current
/// `vp_mat` coordinate frame) or inverse-projected ModelSpace AABBs. When an entity's
/// conservative PaperSpace AABB (transformed by the current `mat`) is disjoint from ALL
/// target boxes, the entity and its entire subtree are skipped in O(1).
#[derive(Clone, Debug)]
pub struct PaperSpaceCullBoxes {
    pub boxes: Vec<[f64; 4]>,
}

impl PaperSpaceCullBoxes {
    pub fn single(vp_box: [f64; 4]) -> Self {
        let diag = (vp_box[2] - vp_box[0]).hypot(vp_box[3] - vp_box[1]);
        let pad = (diag * 1e-5).max(1e-5);
        Self {
            boxes: vec![[
                vp_box[0] - pad,
                vp_box[1] - pad,
                vp_box[2] + pad,
                vp_box[3] + pad,
            ]],
        }
    }

    pub fn from_boxes(raw_boxes: Vec<[f64; 4]>) -> Self {
        let boxes = raw_boxes
            .into_iter()
            .map(|b| {
                let diag = (b[2] - b[0]).hypot(b[3] - b[1]);
                let pad = (diag * 1e-5).max(1e-5);
                [b[0] - pad, b[1] - pad, b[2] + pad, b[3] + pad]
            })
            .collect();
        Self { boxes }
    }

    #[inline]
    pub fn intersects(&self, bb: [f64; 4]) -> bool {
        self.boxes.iter().any(|&tb| boxes_intersect(bb, tb))
    }
}

/// Cached block summary entry: conservative local AABB, whether every transitive child is
/// eligible for sub-pixel culling (excludes `Point`/`Text`/`Dimension`/`Ray`/`XLine`/etc.),
/// and conservative leaf entity count for downstream HLOD proxies.
#[derive(Debug, Clone, Copy, PartialEq)]
struct BlockBoundsEntry {
    bounds: ConservativeBounds,
    subpixel_safe: bool,
    leaf_count: usize,
}

/// Screen-space sub-pixel culling threshold passed into [`ModelBBoxIndex::should_visit_rich`].
#[derive(Debug, Clone, Copy)]
pub struct SubpixelCullSpec {
    pub px_per_unit: f64,
    pub threshold_px: f64,
    pub rot_cos: f64,
    pub rot_sin: f64,
    pub do_rot: bool,
}

/// Spatial + sub-pixel culling policy shared by top-level and PaperSpace rich traversals.
#[derive(Debug, Clone, Copy, Default)]
pub struct RichVisitCull<'a> {
    pub boxes: Option<&'a PaperSpaceCullBoxes>,
    pub subpixel: Option<SubpixelCullSpec>,
}

/// True iff `entity` as a standalone leaf may be skipped when its projected AABB is `< 0.35px`
/// (protects markers like `POINT`, text/missing-glyph diagnostics, dimensions, and infinite rays).
#[inline]
pub fn is_subpixel_cullable_entity(entity: &EntityType) -> bool {
    !matches!(
        entity,
        EntityType::Text(_)
            | EntityType::MText(_)
            | EntityType::AttributeEntity(_)
            | EntityType::AttributeDefinition(_)
            | EntityType::Tolerance(_)
            | EntityType::Table(_)
            | EntityType::Dimension(_)
            | EntityType::MultiLeader(_)
            | EntityType::Point(_)
            | EntityType::Ray(_)
            | EntityType::XLine(_)
    )
}

/// Parameters for building a draw-order-preserving [`SpatialOrderIndex`].
pub struct SpatialBuildConfig<'a> {
    pub doc: &'a CadDocument,
    pub bbox_index: &'a ModelBBoxIndex,
    pub anno_scale_name: &'a str,
    pub eval_mat: &'a Mat4,
    pub xref_names_lower: Option<&'a HashSet<String>>,
}

/// Draw-order-preserving `rstar::RTree` spatial index over bounded entities plus an explicit list
/// of unbounded/XREF entity indices that must always be visited.
pub struct SpatialOrderIndex {
    rtree: RTree<GeomWithData<Rectangle<[f64; 2]>, usize>>,
    unbounded_indices: Vec<usize>,
}

impl SpatialOrderIndex {
    /// Bulk-load a spatial index preserving the iteration order index (`0..N`) of `ents`.
    pub fn build_for_entities<'a>(
        cfg: &SpatialBuildConfig<'_>,
        ents: impl Iterator<Item = &'a EntityType>,
    ) -> Self {
        let mut bounded = Vec::new();
        let mut unbounded_indices = Vec::new();
        for (idx, ent) in ents.enumerate() {
            if let Some(ins) = as_insert(ent) {
                if cfg
                    .xref_names_lower
                    .is_some_and(|xs| xs.contains(&ins.block_name.to_ascii_lowercase()))
                {
                    unbounded_indices.push(idx);
                    continue;
                }
            }
            match cfg.bbox_index.entity_bounds_under_rich(
                cfg.doc,
                ent,
                cfg.eval_mat,
                cfg.anno_scale_name,
            ) {
                ConservativeBounds::Empty => {}
                ConservativeBounds::Unbounded => unbounded_indices.push(idx),
                ConservativeBounds::Finite([x0, y0, x1, y1]) => {
                    bounded.push(GeomWithData::new(
                        Rectangle::from_corners([x0, y0], [x1, y1]),
                        idx,
                    ));
                }
            }
        }
        Self {
            rtree: RTree::bulk_load(bounded),
            unbounded_indices,
        }
    }

    /// Query surviving sorted indices intersecting any box in `boxes`, merged with unbounded entries.
    pub fn query_indices(&self, boxes: &[[f64; 4]]) -> Vec<usize> {
        let mut hits = self.unbounded_indices.clone();
        for &b in boxes {
            if !b.iter().all(|v| v.is_finite()) {
                continue;
            }
            let env = AABB::from_corners([b[0], b[1]], [b[2], b[3]]);
            hits.extend(self.rtree.locate_in_envelope_intersecting(env).map(|it| it.data));
        }
        hits.sort_unstable();
        if boxes.len() > 1 {
            hits.dedup();
        }
        hits
    }

    /// Inverse-project PaperSpace `cull_boxes` through planar `vp_mat` and return the matching
    /// ModelSpace handles in their exact draw order (`None` when `vp_mat` is singular).
    pub fn query_handles_for_viewport(
        &self,
        ordered_handles: &[Handle],
        vp_mat: &Mat4,
        cull_boxes: &PaperSpaceCullBoxes,
    ) -> Option<Vec<Handle>> {
        let inv = SceneMat2D::projected(*vp_mat).try_inverse()?;
        let mut model_boxes = Vec::with_capacity(cull_boxes.boxes.len());
        for &[x0, y0, x1, y1] in &cull_boxes.boxes {
            let mut bb: Option<[f64; 4]> = None;
            for (cx, cy) in [(x0, y0), (x1, y0), (x1, y1), (x0, y1)] {
                let (wx, wy) = inv.apply(cx, cy);
                if !extend_bb(&mut bb, wx, wy) {
                    return None;
                }
            }
            if let Some([mx0, my0, mx1, my1]) = bb {
                let diag = (mx1 - mx0).hypot(my1 - my0);
                let pad = (diag * 1e-4).max(1e-4);
                model_boxes.push([mx0 - pad, my0 - pad, mx1 + pad, my1 + pad]);
            }
        }
        let idxs = self.query_indices(&model_boxes);
        Some(
            idxs.into_iter()
                .filter_map(|i| ordered_handles.get(i).copied())
                .collect(),
        )
    }
}

/// Precomputed conservative local bounding boxes for all non-space `BlockRecord`s in a document.
///
/// Built once per PaperSpace layout in O(N) arithmetic (zero `i_overlay`, zero font decoding)
/// and shared read-only across all viewports in both `scene_ir` and `rich_ir`.
pub struct ModelBBoxIndex {
    attribute_visibility: i16,
    block_bounds: HashMap<String, BlockBoundsEntry>,
}

impl ModelBBoxIndex {
    /// Build the conservative block-bounds table once for `doc`.
    pub fn build(
        doc: &CadDocument,
        layer_states: &HashMap<String, LayerState>,
        anno_scale_name: &str,
    ) -> Self {
        let mut memo: HashMap<String, BlockBoundsEntry> =
            HashMap::with_capacity(doc.block_records.len());
        let mut stack: Vec<String> = Vec::with_capacity(MAX_BLOCK_DEPTH + 2);
        for br in doc.block_records.iter() {
            let low = br.name.to_ascii_lowercase();
            if low.starts_with("*model_space") || low.starts_with("*paper_space") {
                continue;
            }
            if !memo.contains_key(&low) {
                compute_block_bounds_rec(
                    doc,
                    layer_states,
                    anno_scale_name,
                    &br.name,
                    0,
                    &mut stack,
                    &mut memo,
                );
            }
        }
        Self {
            block_bounds: memo,
            attribute_visibility: doc.header.attribute_visibility,
        }
    }

    /// Return conservative bounds, sub-pixel safety, and leaf count for a named block definition.
    #[inline]
    pub fn block_info(&self, block_name: &str) -> Option<(ConservativeBounds, bool, usize)> {
        self.block_bounds
            .get(&block_name.to_ascii_lowercase())
            .map(|e| (e.bounds, e.subpixel_safe, e.leaf_count))
    }

    /// True iff `entity` (including transitive `INSERT` children & visible attributes) contains
    /// zero protected primitives (`POINT`, text, `DIMENSION`, `TABLE`, `RAY`, `XLINE`, `XREF`).
    #[inline]
    pub fn entity_subpixel_safe(&self, entity: &EntityType) -> bool {
        if let Some(ins) = as_insert(entity) {
            let has_visible_attr = ins
                .attributes
                .iter()
                .any(|a| cad_kernel::attrib_display_visible(a, self.attribute_visibility));
            if has_visible_attr {
                return false;
            }
            return self
                .block_bounds
                .get(&ins.block_name.to_ascii_lowercase())
                .is_some_and(|e| e.subpixel_safe);
        }
        is_subpixel_cullable_entity(entity)
    }

    /// Evaluate a guaranteed-conservative XY AABB for `entity` under `parent_mat` (e.g. `vp_mat`
    /// composed with any enclosing block transforms).
    ///
    /// Returns [`ConservativeBounds::Unbounded`] whenever an exact superset cannot be proven
    /// cheaply in O(1)/O(V) (ensuring **zero** false culls).
    pub fn entity_bounds_under(
        &self,
        doc: &CadDocument,
        entity: &EntityType,
        parent_mat: &Mat4,
        anno_scale_name: &str,
    ) -> ConservativeBounds {
        match resolve_entity_eval_mat(doc, entity, parent_mat, anno_scale_name) {
            Ok(eff_mat) => {
                conservative_entity_bounds_mat(doc, entity, &eff_mat, &self.block_bounds, true)
            }
            Err(early) => early,
        }
    }

    /// Geometry-tight conservative XY AABB for rich rendering/PDF R-Tree pruning: omits empty
    /// cell origins so `INSERT`s placed at `(0,0)` whose block geometry sits elsewhere are culled.
    pub(crate) fn entity_bounds_under_rich(
        &self,
        doc: &CadDocument,
        entity: &EntityType,
        parent_mat: &Mat4,
        anno_scale_name: &str,
    ) -> ConservativeBounds {
        match resolve_entity_eval_mat(doc, entity, parent_mat, anno_scale_name) {
            Ok(eff_mat) => {
                conservative_entity_bounds_mat(doc, entity, &eff_mat, &self.block_bounds, false)
            }
            Err(early) => early,
        }
    }

    /// Return `false` ONLY when `entity` is mathematically guaranteed to fall completely outside
    /// every target box in `cull_boxes` under `parent_mat`.
    #[inline]
    pub fn should_visit_under(
        &self,
        doc: &CadDocument,
        entity: &EntityType,
        parent_mat: &Mat4,
        anno_scale_name: &str,
        cull_boxes: &PaperSpaceCullBoxes,
    ) -> bool {
        match self.entity_bounds_under(doc, entity, parent_mat, anno_scale_name) {
            ConservativeBounds::Unbounded => true,
            ConservativeBounds::Empty => false,
            ConservativeBounds::Finite(bb) => cull_boxes.intersects(bb),
        }
    }

    /// Return `false` ONLY when every visible attached `ATTRIB` one `INSERT` / `MINSERT` cell
    /// shows under `cell_mat` (the parent matrix moved by the cell offset, #1371) is
    /// guaranteed to fall outside every target box in `cull_boxes`.
    pub fn should_visit_attribs_under(
        &self,
        ins: &Insert,
        cell_mat: &Mat4,
        cull_boxes: &PaperSpaceCullBoxes,
    ) -> bool {
        if !cell_mat.0.iter().all(|v| v.is_finite())
            || cell_mat.0[2].abs() > 1e-12
            || cell_mat.0[6].abs() > 1e-12
        {
            return true;
        }
        match conservative_attribs_bounds(ins, self.attribute_visibility, cell_mat) {
            ConservativeBounds::Unbounded => true,
            ConservativeBounds::Empty => false,
            ConservativeBounds::Finite(bb) => cull_boxes.intersects(bb),
        }
    }

    /// Unified rich-IR visibility predicate combining conservative box clipping and optional
    /// sub-pixel pruning across arbitrary nesting depths.
    #[inline]
    pub fn should_visit_rich(
        &self,
        doc: &CadDocument,
        entity: &EntityType,
        eval_mat: &Mat4,
        anno_scale_name: &str,
        cull: &RichVisitCull<'_>,
    ) -> bool {
        match self.entity_bounds_under_rich(doc, entity, eval_mat, anno_scale_name) {
            ConservativeBounds::Unbounded => true,
            ConservativeBounds::Empty => false,
            ConservativeBounds::Finite(bb) => {
                if let Some(boxes) = cull.boxes {
                    if !boxes.intersects(bb) {
                        return false;
                    }
                }
                if let Some(sp) = cull.subpixel {
                    if self.entity_subpixel_safe(entity) {
                        let raw_w = bb[2] - bb[0];
                        let raw_h = bb[3] - bb[1];
                        let (w, h) = if sp.do_rot {
                            let ca = sp.rot_cos.abs();
                            let sa = sp.rot_sin.abs();
                            (raw_w * ca + raw_h * sa, raw_w * sa + raw_h * ca)
                        } else {
                            (raw_w, raw_h)
                        };
                        if w * sp.px_per_unit < sp.threshold_px
                            && h * sp.px_per_unit < sp.threshold_px
                        {
                            return false;
                        }
                    }
                }
                true
            }
        }
    }
}

fn compute_block_bounds_rec(
    doc: &CadDocument,
    layer_states: &HashMap<String, LayerState>,
    anno_scale_name: &str,
    block_name: &str,
    depth: usize,
    stack: &mut Vec<String>,
    memo: &mut HashMap<String, BlockBoundsEntry>,
) -> BlockBoundsEntry {
    let key = block_name.to_ascii_lowercase();
    if let Some(&cached) = memo.get(&key) {
        return cached;
    }
    match check_block_expand(depth, block_name, stack) {
        BlockExpandGuard::Allow => {}
        BlockExpandGuard::EmptyName => {
            return BlockBoundsEntry {
                bounds: ConservativeBounds::Empty,
                subpixel_safe: true,
                leaf_count: 0,
            };
        }
        BlockExpandGuard::DepthExceeded | BlockExpandGuard::CycleDetected => {
            return BlockBoundsEntry {
                bounds: ConservativeBounds::Unbounded,
                subpixel_safe: false,
                leaf_count: 0,
            };
        }
    }
    let Some(br) = resolve_block_record(doc, block_name) else {
        return BlockBoundsEntry {
            bounds: ConservativeBounds::Unbounded,
            subpixel_safe: false,
            leaf_count: 0,
        };
    };
    if br.flags.is_xref || br.flags.is_xref_overlay {
        let entry = BlockBoundsEntry {
            bounds: ConservativeBounds::Unbounded,
            subpixel_safe: false,
            leaf_count: 0,
        };
        memo.insert(key, entry);
        return entry;
    }
    if br.entity_handles.is_empty() {
        let entry = BlockBoundsEntry {
            bounds: ConservativeBounds::Empty,
            subpixel_safe: true,
            leaf_count: 0,
        };
        memo.insert(key, entry);
        return entry;
    }

    stack.push(block_name.to_string());
    let mut acc = ConservativeBounds::Empty;
    let mut subpixel_safe = true;
    let mut leaf_count = 0usize;
    for &eh in &br.entity_handles {
        let Some(child) = doc.get_entity(eh) else {
            continue;
        };
        let cc = child.common();
        if cc.invisible {
            continue;
        }
        // Globally hidden non-"0" layers are invisible in EVERY viewport regardless of VPFROZEN.
        // An insert on a layer that is off still shows its children on visible layers (#1452).
        if !cc.layer.is_empty() && cc.layer != "0" {
            if cad_kernel::layer_table::get_ascii_ci(layer_states, &cc.layer).is_some_and(|ls| {
                !ls.visible && (as_insert(child).is_none() || cad_kernel::expander::layer_blocks_container(ls))
            }) {
                continue;
            }
        }
        let child_mat = if cc.xdictionary_handle.is_some() {
            // Text-like entities with xdictionary may contain FIELD expressions whose resolved
            // string length differs from raw `value`.
            if matches!(
                child,
                EntityType::Text(_)
                    | EntityType::MText(_)
                    | EntityType::AttributeEntity(_)
                    | EntityType::AttributeDefinition(_)
            ) {
                acc = ConservativeBounds::Unbounded;
                subpixel_safe = false;
                break;
            }
            match evaluate_entity_annotative_mat2d(doc, child, anno_scale_name) {
                None => continue,
                Some(am) if am.is_identity() => Mat4::IDENTITY,
                Some(am) => am.embedded(),
            }
        } else {
            Mat4::IDENTITY
        };
        let child_bounds = if let Some(sub_ins) = as_insert(child) {
            let has_visible_attr = sub_ins
                .attributes
                .iter()
                .any(|a| cad_kernel::attrib_display_visible(a, doc.header.attribute_visibility));
            if has_visible_attr {
                subpixel_safe = false;
            }
            let (rx, cy, grid_trunc) = minsert_grid_dims(sub_ins, MAX_MINSERT_DIM);
            if grid_trunc {
                subpixel_safe = false;
                ConservativeBounds::Unbounded
            } else {
                let sub_entry = compute_block_bounds_rec(
                    doc,
                    layer_states,
                    anno_scale_name,
                    &sub_ins.block_name,
                    depth + 1,
                    stack,
                    memo,
                );
                subpixel_safe &= sub_entry.subpixel_safe;
                let cells = (rx as usize).saturating_mul(cy as usize);
                leaf_count = leaf_count.saturating_add(sub_entry.leaf_count.saturating_mul(cells));
                transform_insert_conservative(doc, sub_ins, &child_mat, sub_entry.bounds, true)
            }
        } else {
            if !is_subpixel_cullable_entity(child) {
                subpixel_safe = false;
            }
            leaf_count = leaf_count.saturating_add(1);
            conservative_leaf_bounds(child, &child_mat)
        };
        acc = acc.merge(child_bounds);
        if matches!(acc, ConservativeBounds::Unbounded) {
            subpixel_safe = false;
            break;
        }
    }
    stack.pop();
    let entry = BlockBoundsEntry {
        bounds: acc,
        subpixel_safe,
        leaf_count,
    };
    memo.insert(key, entry);
    entry
}

fn resolve_entity_eval_mat(
    doc: &CadDocument,
    entity: &EntityType,
    parent_mat: &Mat4,
    anno_scale_name: &str,
) -> Result<Mat4, ConservativeBounds> {
    if !parent_mat.0.iter().all(|v| v.is_finite()) {
        return Err(ConservativeBounds::Unbounded);
    }
    // Only prune under planar 2D-compatible matrices (no Z-to-XY projection coupling).
    if parent_mat.0[2].abs() > 1e-12 || parent_mat.0[6].abs() > 1e-12 {
        return Err(ConservativeBounds::Unbounded);
    }
    let c = entity.common();
    if c.xdictionary_handle.is_some() {
        // Text-like entities with xdictionary may host FIELD text whose resolved string
        // differs in length from raw `value`: never risk pruning them.
        if matches!(
            entity,
            EntityType::Text(_)
                | EntityType::MText(_)
                | EntityType::AttributeEntity(_)
                | EntityType::AttributeDefinition(_)
        ) {
            return Err(ConservativeBounds::Unbounded);
        }
        let Some(anno_mat) = evaluate_entity_annotative_mat2d(doc, entity, anno_scale_name) else {
            return Err(ConservativeBounds::Empty);
        };
        return Ok(if anno_mat.is_identity() {
            *parent_mat
        } else {
            parent_mat.mul(&anno_mat.embedded())
        });
    }
    Ok(*parent_mat)
}

fn conservative_entity_bounds_mat(
    doc: &CadDocument,
    entity: &EntityType,
    mat: &Mat4,
    block_bounds: &HashMap<String, BlockBoundsEntry>,
    include_cell_origin: bool,
) -> ConservativeBounds {
    if let Some(ins) = as_insert(entity) {
        let (_, _, grid_trunc) = minsert_grid_dims(ins, MAX_MINSERT_DIM);
        if grid_trunc {
            return ConservativeBounds::Unbounded;
        }
        let key = ins.block_name.to_ascii_lowercase();
        let Some(&sub_entry) = block_bounds.get(&key) else {
            return ConservativeBounds::Unbounded;
        };
        return transform_insert_conservative(doc, ins, mat, sub_entry.bounds, include_cell_origin);
    }
    conservative_leaf_bounds(entity, mat)
}

fn transform_insert_conservative(
    doc: &CadDocument,
    ins: &Insert,
    parent_mat: &Mat4,
    block_local: ConservativeBounds,
    include_cell_origin: bool,
) -> ConservativeBounds {
    if matches!(block_local, ConservativeBounds::Unbounded) {
        return ConservativeBounds::Unbounded;
    }
    let base_pt = block_base_point(doc, &ins.block_name);
    let (corners, truncated) = expand_insert_corner_cells_se3(ins, base_pt, None, MAX_MINSERT_DIM);
    if truncated || corners.is_empty() {
        return ConservativeBounds::Unbounded;
    }
    let mut bb: Option<[f64; 4]> = None;
    for cell in &corners {
        let child_world = parent_mat.mul(&cell.mat4);
        // 2D `block_local` drops Z elevations; any 3D Z-to-XY coupling invalidates XY projection at z=0.
        if child_world.0[2].abs() > 1e-12 || child_world.0[6].abs() > 1e-12 {
            return ConservativeBounds::Unbounded;
        }
        if include_cell_origin {
            // Keep cell origin in `scene_ir` so BlockInstanceRow for an empty block is never pruned.
            let (ox, oy) = child_world.apply_xyz_xy(base_pt.x, base_pt.y, base_pt.z);
            if !extend_bb(&mut bb, ox, oy) {
                return ConservativeBounds::Unbounded;
            }
        }
        if let ConservativeBounds::Finite(lbb) = block_local {
            for &(lx, ly) in &[
                (lbb[0], lbb[1]),
                (lbb[2], lbb[1]),
                (lbb[2], lbb[3]),
                (lbb[0], lbb[3]),
            ] {
                let (wx, wy) = child_world.apply_xy(lx, ly);
                if !extend_bb(&mut bb, wx, wy) {
                    return ConservativeBounds::Unbounded;
                }
            }
        }
    }
    // Attached ATTRIB entities live in parent coordinates and may lie outside the block body.
    // A MINSERT shows them in every cell moved by the cell offset (#1371); the offset is affine
    // in (row, col), so the copies of the corner cells bound every cell's copy.
    for cell in &corners {
        let cell_mat = parent_mat.minsert_cell_attrib_matrix(ins, cell.row, cell.col);
        match conservative_attribs_bounds(ins, doc.header.attribute_visibility, &cell_mat) {
            ConservativeBounds::Unbounded => return ConservativeBounds::Unbounded,
            ConservativeBounds::Empty => {}
            ConservativeBounds::Finite(abb) => {
                if !extend_bb_rect(&mut bb, abb) {
                    return ConservativeBounds::Unbounded;
                }
            }
        }
    }
    match bb {
        Some(rect) => ConservativeBounds::Finite(rect),
        None => ConservativeBounds::Empty,
    }
}

#[inline]
fn mat_xy_l1_norms(m: &Mat4) -> (f64, f64) {
    let sx = m.0[0].abs() + m.0[1].abs();
    let sy = m.0[4].abs() + m.0[5].abs();
    (sx, sy)
}

#[inline]
fn mat_xyz_l1_norms(m: &Mat4) -> (f64, f64) {
    let sx = m.0[0].abs() + m.0[1].abs() + m.0[2].abs();
    let sy = m.0[4].abs() + m.0[5].abs() + m.0[6].abs();
    (sx, sy)
}

/// Conservative O(V) bulge-aware polyline bounding box under `plane`.
///
/// For any circular arc segment with half-chord `h` and bulge `b`, every point on the arc
/// lies within Euclidean distance `R = h * max(1.0, |b|)` of the chord midpoint.
fn conservative_bulge_poly_bounds<I>(
    verts: I,
    closed: bool,
    plane: &Mat4,
    extra_pad_local: f64,
) -> ConservativeBounds
where
    I: ExactSizeIterator<Item = (f64, f64, f64, f64)>,
{
    let n = verts.len();
    if n == 0 {
        return ConservativeBounds::Empty;
    }
    let pts: Vec<(f64, f64, f64, f64)> = verts.collect();
    let (sx, sy) = mat_xy_l1_norms(plane);
    if !sx.is_finite() || !sy.is_finite() || !extra_pad_local.is_finite() {
        return ConservativeBounds::Unbounded;
    }
    let mut bb: Option<[f64; 4]> = None;
    for &(x, y, z, _) in &pts {
        let (wx, wy) = plane.apply_xyz_xy(x, y, z);
        if !extend_bb(&mut bb, wx, wy) {
            return ConservativeBounds::Unbounded;
        }
    }
    let segs = if closed && n >= 2 { n } else { n.saturating_sub(1) };
    for i in 0..segs {
        let (x0, y0, z0, b0) = pts[i];
        if b0 == 0.0 {
            continue;
        }
        if !b0.is_finite() {
            return ConservativeBounds::Unbounded;
        }
        let (x1, y1, z1, _) = pts[(i + 1) % n];
        let h = 0.5 * (x1 - x0).hypot(y1 - y0);
        if !h.is_finite() {
            return ConservativeBounds::Unbounded;
        }
        let rad = h * b0.abs().max(1.0);
        let (mx, my) = plane.apply_xyz_xy(0.5 * (x0 + x1), 0.5 * (y0 + y1), 0.5 * (z0 + z1));
        let rx = rad * sx;
        let ry = rad * sy;
        if !extend_bb_rect(&mut bb, [mx - rx, my - ry, mx + rx, my + ry]) {
            return ConservativeBounds::Unbounded;
        }
    }
    match bb {
        Some([x0, y0, x1, y1]) => {
            if extra_pad_local > 0.0 {
                let px = extra_pad_local * sx;
                let py = extra_pad_local * sy;
                let padded = [x0 - px, y0 - py, x1 + px, y1 + py];
                if padded.iter().all(|v| v.is_finite()) {
                    ConservativeBounds::Finite(padded)
                } else {
                    ConservativeBounds::Unbounded
                }
            } else {
                ConservativeBounds::Finite([x0, y0, x1, y1])
            }
        }
        None => ConservativeBounds::Empty,
    }
}

/// Conservative union of the visible attached `ATTRIB`s one `INSERT` / `MINSERT` cell shows,
/// placed by `cell_mat` (the parent matrix moved by the cell offset).
/// `attribute_visibility` is the drawing's `$ATTMODE`: the copies bounded here are exactly the
/// ATTRIBs the walker draws, so `ATTMODE=2` attributes flagged invisible still count.
fn conservative_attribs_bounds(
    ins: &Insert,
    attribute_visibility: i16,
    cell_mat: &Mat4,
) -> ConservativeBounds {
    let mut acc = ConservativeBounds::Empty;
    for att in &ins.attributes {
        if !cad_kernel::attrib_display_visible(att, attribute_visibility) {
            continue;
        }
        if att.common.xdictionary_handle.is_some() {
            return ConservativeBounds::Unbounded;
        }
        acc = acc.merge(conservative_attrib_bounds(att, cell_mat));
        if matches!(acc, ConservativeBounds::Unbounded) {
            break;
        }
    }
    acc
}

struct AttributeTextBoundsInput {
    insertion: acadrust::types::Vector3,
    alignment: acadrust::types::Vector3,
    normal: acadrust::types::Vector3,
    h_align: acadrust::entities::HorizontalAlignment,
    v_align: acadrust::entities::VerticalAlignment,
    height: f64,
    width_factor: f64,
    text_len: usize,
}

fn conservative_attrib_bounds(
    att: &acadrust::entities::AttributeEntity,
    mat: &Mat4,
) -> ConservativeBounds {
    conservative_attribute_text_bounds(
        &AttributeTextBoundsInput {
            insertion: att.insertion_point,
            alignment: att.alignment_point,
            normal: att.normal,
            h_align: att.horizontal_alignment,
            v_align: att.vertical_alignment,
            height: att.height,
            width_factor: att.width_factor,
            text_len: att.value.len(),
        },
        mat,
    )
}

/// Conservative cull box of an ATTRIB or ATTDEF: the insertion point (plus the alignment
/// point whenever DXF groups 72/74 make it meaningful) grown by a generous glyph run.
/// The alignment point is the anchor of every justified attribute and the far end of an
/// Aligned/Fit one, and an explicit origin is as real as any other value, so it is included
/// when `h_align != Left || v_align != Baseline` and all coordinates are finite (#1233).
/// Left/baseline attributes ignore group 11 (often left at `(0, 0)`), avoiding stretched bounds.
fn conservative_attribute_text_bounds(
    input: &AttributeTextBoundsInput,
    mat: &Mat4,
) -> ConservativeBounds {
    if !input.height.is_finite() || !input.width_factor.is_finite() {
        return ConservativeBounds::Unbounded;
    }
    let ocs = mat.mul(&Mat4::from_ocs_arbitrary_axis(input.normal));
    let (sx, sy) = mat_xy_l1_norms(&ocs);
    let mut bb: Option<[f64; 4]> = None;
    let (ix, iy) = ocs.apply_xyz_xy(input.insertion.x, input.insertion.y, input.insertion.z);
    if !extend_bb(&mut bb, ix, iy) {
        return ConservativeBounds::Unbounded;
    }
    let justification = crate::geometry_core::attrib_justification(input.h_align, input.v_align);
    if justification.stores_alignment_point
        && input.alignment.x.is_finite()
        && input.alignment.y.is_finite()
    {
        if !input.alignment.z.is_finite() {
            // Aligned and Fit take their span from finite XY even if Z is non-finite.
            if !justification.anchor_is_alignment_point {
                return ConservativeBounds::Unbounded;
            }
        } else {
            let (ax, ay) = ocs.apply_xyz_xy(input.alignment.x, input.alignment.y, input.alignment.z);
            if !extend_bb(&mut bb, ax, ay) {
                return ConservativeBounds::Unbounded;
            }
        }
    }
    let h = input.height.abs();
    let max_chars = input.text_len.max(1) as f64;
    let span = max_chars * h * input.width_factor.abs().max(1.0) * 2.5 + h * 4.0;
    let Some([x0, y0, x1, y1]) = bb else {
        return ConservativeBounds::Empty;
    };
    let rx = span * sx;
    let ry = span * sy;
    let out = [x0 - rx, y0 - ry, x1 + rx, y1 + ry];
    if out.iter().all(|v| v.is_finite()) {
        ConservativeBounds::Finite(out)
    } else {
        ConservativeBounds::Unbounded
    }
}

fn conservative_leaf_bounds(entity: &EntityType, mat: &Mat4) -> ConservativeBounds {
    match entity {
        EntityType::Line(ln) => {
            let mut bb = None;
            let (x0, y0) = mat.apply_xyz_xy(ln.start.x, ln.start.y, ln.start.z);
            let (x1, y1) = mat.apply_xyz_xy(ln.end.x, ln.end.y, ln.end.z);
            if extend_bb(&mut bb, x0, y0) && extend_bb(&mut bb, x1, y1) {
                bb.map_or(ConservativeBounds::Empty, ConservativeBounds::Finite)
            } else {
                ConservativeBounds::Unbounded
            }
        }
        EntityType::Point(pt) => {
            let (x, y) = mat.apply_xyz_xy(pt.location.x, pt.location.y, pt.location.z);
            if x.is_finite() && y.is_finite() {
                ConservativeBounds::Finite([x, y, x, y])
            } else {
                ConservativeBounds::Unbounded
            }
        }
        EntityType::Circle(c) => {
            let ocs = mat.mul(&Mat4::from_ocs_arbitrary_axis(c.normal));
            let (cx, cy) = ocs.apply_xyz_xy(c.center.x, c.center.y, c.center.z);
            let r = c.radius.abs();
            let (sx, sy) = mat_xy_l1_norms(&ocs);
            let rx = r * sx;
            let ry = r * sy;
            let out = [cx - rx, cy - ry, cx + rx, cy + ry];
            if out.iter().all(|v| v.is_finite()) {
                ConservativeBounds::Finite(out)
            } else {
                ConservativeBounds::Unbounded
            }
        }
        EntityType::Arc(a) => {
            let ocs = mat.mul(&Mat4::from_ocs_arbitrary_axis(a.normal));
            let (cx, cy) = ocs.apply_xyz_xy(a.center.x, a.center.y, a.center.z);
            let r = a.radius.abs();
            let (sx, sy) = mat_xy_l1_norms(&ocs);
            let rx = r * sx;
            let ry = r * sy;
            let out = [cx - rx, cy - ry, cx + rx, cy + ry];
            if out.iter().all(|v| v.is_finite()) {
                ConservativeBounds::Finite(out)
            } else {
                ConservativeBounds::Unbounded
            }
        }
        EntityType::Ellipse(el) => {
            let (cx, cy) = mat.apply_xyz_xy(el.center.x, el.center.y, el.center.z);
            let major = el.major_axis.x.hypot(el.major_axis.y).hypot(el.major_axis.z);
            let r = major * el.minor_axis_ratio.abs().max(1.0);
            let (sx, sy) = mat_xyz_l1_norms(mat);
            let rx = r * sx;
            let ry = r * sy;
            let out = [cx - rx, cy - ry, cx + rx, cy + ry];
            if out.iter().all(|v| v.is_finite()) {
                ConservativeBounds::Finite(out)
            } else {
                ConservativeBounds::Unbounded
            }
        }
        EntityType::LwPolyline(lp) => {
            let plane = mat.mul(&Mat4::from_ocs_arbitrary_axis(lp.normal));
            let max_w = lp
                .vertices
                .iter()
                .fold(lp.constant_width.abs(), |acc, v| {
                    acc.max(v.start_width.abs()).max(v.end_width.abs())
                });
            // Pad by 2x max vertex width so filled wide polylines & miter joins in rich_ir
            // are also 100% enclosed.
            conservative_bulge_poly_bounds(
                lp.vertices
                    .iter()
                    .map(|v| (v.location.x, v.location.y, lp.elevation, v.bulge)),
                lp.is_closed,
                &plane,
                max_w * 2.0,
            )
        }
        EntityType::Polyline2D(p2) => {
            let plane = mat.mul(&Mat4::from_ocs_arbitrary_axis(p2.normal));
            let max_w = p2.vertices.iter().fold(0.0_f64, |acc, v| {
                let (sw, ew) = if v.start_width == 0.0 && v.end_width == 0.0 {
                    (p2.start_width, p2.end_width)
                } else {
                    (v.start_width, v.end_width)
                };
                acc.max(sw.abs()).max(ew.abs())
            });
            conservative_bulge_poly_bounds(
                p2.vertices
                    .iter()
                    .map(|v| (v.location.x, v.location.y, p2.elevation, v.bulge)),
                p2.flags.is_closed(),
                &plane,
                crate::hatch_table::vertex_width_stroke_pad(max_w),
            )
        }
        EntityType::Polyline(p) => {
            if p.vertices.is_empty() {
                return ConservativeBounds::Empty;
            }
            let mut bb = None;
            for v in &p.vertices {
                let (wx, wy) = mat.apply_xy(v.location.x, v.location.y);
                if !extend_bb(&mut bb, wx, wy) {
                    return ConservativeBounds::Unbounded;
                }
            }
            bb.map_or(ConservativeBounds::Empty, ConservativeBounds::Finite)
        }
        EntityType::Polyline3D(p3) => {
            if p3.vertices.is_empty() {
                return ConservativeBounds::Empty;
            }
            let mut bb = None;
            for v in &p3.vertices {
                let (wx, wy) = mat.apply_xyz_xy(v.position.x, v.position.y, v.position.z);
                if !extend_bb(&mut bb, wx, wy) {
                    return ConservativeBounds::Unbounded;
                }
            }
            bb.map_or(ConservativeBounds::Empty, ConservativeBounds::Finite)
        }
        EntityType::Leader(ld) => {
            if ld.vertices.is_empty() {
                return ConservativeBounds::Empty;
            }
            let mut bb = None;
            for v in &ld.vertices {
                let (wx, wy) = mat.apply_xyz_xy(v.x, v.y, v.z);
                if !extend_bb(&mut bb, wx, wy) {
                    return ConservativeBounds::Unbounded;
                }
            }
            bb.map_or(ConservativeBounds::Empty, ConservativeBounds::Finite)
        }
        EntityType::Solid(so) => {
            let ocs = mat.mul(&Mat4::from_ocs_arbitrary_axis(so.normal));
            let mut bb = None;
            for pt in [
                so.first_corner,
                so.second_corner,
                so.third_corner,
                so.fourth_corner,
            ] {
                let (wx, wy) = ocs.apply_xyz_xy(pt.x, pt.y, pt.z);
                if !extend_bb(&mut bb, wx, wy) {
                    return ConservativeBounds::Unbounded;
                }
            }
            bb.map_or(ConservativeBounds::Empty, ConservativeBounds::Finite)
        }
        EntityType::Hatch(h) => conservative_hatch_bounds(h, mat),
        EntityType::Text(t) => {
            if !t.height.is_finite() || !t.width_factor.is_finite() {
                return ConservativeBounds::Unbounded;
            }
            let ocs = mat.mul(&Mat4::from_ocs_arbitrary_axis(t.normal));
            let (sx, sy) = mat_xy_l1_norms(&ocs);
            let mut bb = None;
            let (ix, iy) = ocs.apply_xyz_xy(
                t.insertion_point.x,
                t.insertion_point.y,
                t.insertion_point.z,
            );
            if !extend_bb(&mut bb, ix, iy) {
                return ConservativeBounds::Unbounded;
            }
            if let Some(ap) = crate::text_decode::text_alignment_point(t) {
                let (ax, ay) = ocs.apply_xyz_xy(ap.x, ap.y, ap.z);
                if !extend_bb(&mut bb, ax, ay) {
                    return ConservativeBounds::Unbounded;
                }
            }
            let h = t.height.abs();
            let max_chars = t.value.len().max(1) as f64;
            let span = max_chars * h * t.width_factor.abs().max(1.0) * 2.5 + h * 4.0;
            let Some([x0, y0, x1, y1]) = bb else {
                return ConservativeBounds::Empty;
            };
            let rx = span * sx;
            let ry = span * sy;
            let out = [x0 - rx, y0 - ry, x1 + rx, y1 + ry];
            if out.iter().all(|v| v.is_finite()) {
                ConservativeBounds::Finite(out)
            } else {
                ConservativeBounds::Unbounded
            }
        }
        EntityType::MText(m) => {
            if !m.height.is_finite() {
                return ConservativeBounds::Unbounded;
            }
            let (ix, iy) = mat.apply_xyz_xy(
                m.insertion_point.x,
                m.insertion_point.y,
                m.insertion_point.z,
            );
            let (sx, sy) = mat_xyz_l1_norms(mat);
            let h = m.height.abs();
            let max_chars = m.value.len().max(1) as f64;
            let rw = if m.rectangle_width.is_finite() {
                m.rectangle_width.abs()
            } else {
                0.0
            };
            let rh = m
                .rectangle_height
                .filter(|v| v.is_finite())
                .map(|v| v.abs())
                .unwrap_or(0.0);
            let span = (max_chars * h * 2.5).max(rw * 2.0).max(rh * 2.0) + h * 6.0;
            let rx = span * sx;
            let ry = span * sy;
            let out = [ix - rx, iy - ry, ix + rx, iy + ry];
            if out.iter().all(|v| v.is_finite()) {
                ConservativeBounds::Finite(out)
            } else {
                ConservativeBounds::Unbounded
            }
        }
        EntityType::AttributeEntity(att) => conservative_attrib_bounds(att, mat),
        // Render draws a justified ATTDEF at its alignment point, so cull with both points
        // whenever groups 72/74 make the alignment point meaningful.
        EntityType::AttributeDefinition(def) => conservative_attribute_text_bounds(
            &AttributeTextBoundsInput {
                insertion: def.insertion_point,
                alignment: def.alignment_point,
                normal: def.normal,
                h_align: def.horizontal_alignment,
                v_align: def.vertical_alignment,
                height: def.height,
                width_factor: def.width_factor,
                text_len: def.default_value.len().max(def.tag.len()),
            },
            mat,
        ),
        // All other entity types (Spline, Dimension, MultiLeader, Table, Ray, XLine, Wipeout,
        // Helix, Solid3D, Region, Surface, Body, MLine, Tolerance, Shape, RasterImage, Ole2Frame,
        // Underlay, Unknown/Proxy) stay Unbounded so they are NEVER falsely pruned.
        _ => ConservativeBounds::Unbounded,
    }
}

fn conservative_hatch_bounds(h: &acadrust::entities::Hatch, mat: &Mat4) -> ConservativeBounds {
    if h.paths.is_empty() {
        return ConservativeBounds::Empty;
    }
    let plane = crate::hatch_plane(h, mat);
    let (sx, sy) = mat_xy_l1_norms(&plane);
    if !sx.is_finite() || !sy.is_finite() {
        return ConservativeBounds::Unbounded;
    }
    let mut bb: Option<[f64; 4]> = None;
    for path in &h.paths {
        if path.edges.is_empty() {
            return ConservativeBounds::Unbounded;
        }
        for edge in &path.edges {
            match edge {
                BoundaryEdge::Polyline(hp) => {
                    match conservative_bulge_poly_bounds(
                        hp.vertices.iter().map(|v| (v.x, v.y, 0.0, v.z)),
                        hp.is_closed,
                        &plane,
                        0.0,
                    ) {
                        ConservativeBounds::Unbounded => return ConservativeBounds::Unbounded,
                        ConservativeBounds::Empty => {}
                        ConservativeBounds::Finite(pbb) => {
                            if !extend_bb_rect(&mut bb, pbb) {
                                return ConservativeBounds::Unbounded;
                            }
                        }
                    }
                }
                BoundaryEdge::Line(l) => {
                    let (x0, y0) = plane.apply_xy(l.start.x, l.start.y);
                    let (x1, y1) = plane.apply_xy(l.end.x, l.end.y);
                    if !extend_bb(&mut bb, x0, y0) || !extend_bb(&mut bb, x1, y1) {
                        return ConservativeBounds::Unbounded;
                    }
                }
                BoundaryEdge::CircularArc(a) => {
                    let (cx, cy) = plane.apply_xy(a.center.x, a.center.y);
                    let r = a.radius.abs();
                    let rx = r * sx;
                    let ry = r * sy;
                    if !extend_bb_rect(&mut bb, [cx - rx, cy - ry, cx + rx, cy + ry]) {
                        return ConservativeBounds::Unbounded;
                    }
                }
                BoundaryEdge::EllipticArc(el) => {
                    let (cx, cy) = plane.apply_xy(el.center.x, el.center.y);
                    let major = el.major_axis_endpoint.x.hypot(el.major_axis_endpoint.y);
                    let r = major * el.minor_axis_ratio.abs().max(1.0);
                    let rx = r * sx;
                    let ry = r * sy;
                    if !extend_bb_rect(&mut bb, [cx - rx, cy - ry, cx + rx, cy + ry]) {
                        return ConservativeBounds::Unbounded;
                    }
                }
                BoundaryEdge::Spline(sp) => {
                    if sp.control_points.is_empty() {
                        return ConservativeBounds::Unbounded;
                    }
                    // Rational NURBS with non-positive weights can leave the control-point convex hull.
                    if sp.rational && sp.control_points.iter().any(|p| !p.z.is_finite() || p.z <= 0.0) {
                        return ConservativeBounds::Unbounded;
                    }
                    for cp in &sp.control_points {
                        let (wx, wy) = plane.apply_xy(cp.x, cp.y);
                        if !extend_bb(&mut bb, wx, wy) {
                            return ConservativeBounds::Unbounded;
                        }
                    }
                }
            }
        }
    }
    match bb {
        Some(rect) => ConservativeBounds::Finite(rect),
        None => ConservativeBounds::Empty,
    }
}

// ===========================================================================
// Layer 2: Same-Signature Multi-Viewport Expansion Snapshot Cache
// ===========================================================================

/// Canonical expansion signature grouping PaperSpace viewports that share the exact same
/// `VPFROZEN` layer set, active annotative scale, and planar 2D camera orientation.
///
/// - When `axis_aligned_top_view == true` (`m00 == m11 > 0`, `m01 == m10 == 0`, `m02 == m12 == 0`),
///   ALL axis-aligned top-down viewports with the same `(vp_frozen, anno_scale)` share ONE group
///   even across different `vp_scale` zoom levels (re-projected via exact positive uniform scale
///   + translation `(s, dx, dy)` when the snapshot contains no scale-sensitive `Dimension`/
///   `Spline`/`Exploded` entities, or exact pure translation when `s == 1.0`).
/// - For rotated/twisted planar viewports, groups by exact normalized orientation bits so
///   identical-orientation viewports still share via pure translation `(dx, dy)`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct VpExpandSignature {
    vp_frozen: Vec<String>,
    anno_scale: String,
    /// `None` for axis-aligned positive-scale top-down planar views; `Some(linear_bits)` for
    /// rotated/twisted/non-uniform planar views (exact pure-translation reuse only).
    exact_linear_bits: Option<[u64; 6]>,
}

#[inline]
fn canonical_f64_bits(v: f64) -> u64 {
    if v == 0.0 {
        0.0_f64.to_bits()
    } else {
        v.to_bits()
    }
}

/// Decompose a projected INSERT cell matrix into the `(scale_x, scale_y, rotation_deg)`
/// that replays it as `R(rotation) * diag(scale_x, scale_y)`. A reflection is carried by a
/// negative `scale_x`, so its sign is undone on the first column before reading the angle.
///
/// The angle is canonical in `(-180, 180]`: a signed-zero `atan2` operand (e.g. `-c` of a
/// mirrored, unrotated insert) must not export as `-0.0` or `-180.0`.
#[inline]
fn instance_scale_rotation(m: &SceneMat2D) -> (f64, f64, f64) {
    let sx = m.a.hypot(m.c);
    let sy = m.b.hypot(m.d);
    let (signed_sx, rotation) = if m.is_mirrored() {
        (-sx, (-m.c).atan2(-m.a))
    } else {
        (sx, m.rotation_rad())
    };
    let deg = rotation.to_degrees() + 0.0;
    (signed_sx, sy, if deg == -180.0 { 180.0 } else { deg })
}

#[inline]
fn is_axis_aligned_positive_planar(vp_mat: &Mat4) -> bool {
    let a = vp_mat.0[0];
    let b = vp_mat.0[1];
    let z0 = vp_mat.0[2];
    let c = vp_mat.0[4];
    let d = vp_mat.0[5];
    let z1 = vp_mat.0[6];
    a.is_finite()
        && d.is_finite()
        && a > 1e-12
        && (a - d).abs() <= a * 1e-12
        && b.abs() <= 1e-12
        && c.abs() <= 1e-12
        && z0.abs() <= 1e-12
        && z1.abs() <= 1e-12
}

impl VpExpandSignature {
    pub fn from_viewport(
        vp_frozen: &HashSet<String>,
        anno_scale: &str,
        vp_mat: &Mat4,
    ) -> Option<Self> {
        if !is_planar_2d_viewport(vp_mat) {
            return None;
        }
        let mut frozen_sorted: Vec<String> = vp_frozen.iter().cloned().collect();
        frozen_sorted.sort_unstable();
        let exact_linear_bits = if is_axis_aligned_positive_planar(vp_mat) {
            None
        } else {
            Some([
                canonical_f64_bits(vp_mat.0[0]),
                canonical_f64_bits(vp_mat.0[1]),
                canonical_f64_bits(vp_mat.0[2]),
                canonical_f64_bits(vp_mat.0[4]),
                canonical_f64_bits(vp_mat.0[5]),
                canonical_f64_bits(vp_mat.0[6]),
            ])
        };
        Some(Self {
            vp_frozen: frozen_sorted,
            anno_scale: anno_scale.to_string(),
            exact_linear_bits,
        })
    }
}

/// Pre-clipped ModelSpace expansion snapshot shared across viewports with an identical
/// [`VpExpandSignature`].
pub struct CachedViewportModelSnapshot {
    pub origin_scale: f64,
    pub origin_tx: f64,
    pub origin_ty: f64,
    pub entities: Vec<SceneEntity>,
    pub block_instances: Vec<BlockInstanceRow>,
    pub dim_samples: Vec<crate::DimScaleSample>,
    pub ole_frames: Vec<OleFrameRef>,
    /// True when pure translation `(s == 1.0)` is 100% exact (`!has_spline_map`).
    pub can_translate_exact: bool,
    /// True when uniform positive scaling `s != 1.0` + translation is also 100% exact
    /// (`!has_spline_map && !has_dimension && !has_exploded`).
    pub can_uniform_scale_exact: bool,
    /// Reference diagnostics of the group walk, replayed once per materializing viewport.
    pub(super) walk_diagnostics: WalkDiagnostics,
}

/// Reference diagnostics one `*Model_Space` walk adds to [`BuildCtx`]: traversal limits
/// (depth, cycles, budgets), missing block definitions and unresolved XREFs.
///
/// A shared-signature snapshot is expanded once per group but stands for every member viewport,
/// and a member whose materialization fails walks again on its own. Counting at walk time would
/// count the group once when every member reuses the snapshot and twice for a member that falls
/// back. The group walk therefore detaches these counters, and every viewport that materializes
/// the snapshot replays them, so each viewport contributes exactly one walk, as in the unshared
/// path and in Rich IR.
///
/// Replay is exact for missing definitions, block cycles and unresolved XREFs: each makes the
/// conservative bounds of every enclosing INSERT `Unbounded` (`compute_block_bounds_rec`), so the
/// union-box cull of the group walk and the single-box cull of a member walk reach the same
/// references. Depth and budget limits replay from the union walk, which is conservative.
#[derive(Default)]
pub(super) struct WalkDiagnostics {
    truncated: bool,
    depth_truncated_count: usize,
    cycle_refs_count: usize,
    missing_xrefs_count: usize,
    xref_issues: Vec<XrefIssue>,
    unresolved_blocks: cad_kernel::expander::UnresolvedBlocks,
}

impl WalkDiagnostics {
    /// Take the counters out of `ctx` so the next walk starts from zero; pass the returned
    /// prior state to [`Self::detach`] right after that walk.
    pub(super) fn begin(ctx: &mut BuildCtx<'_>) -> Self {
        Self {
            truncated: std::mem::take(&mut ctx.truncated),
            depth_truncated_count: std::mem::take(&mut ctx.depth_truncated_count),
            cycle_refs_count: std::mem::take(&mut ctx.cycle_refs_count),
            missing_xrefs_count: std::mem::take(&mut ctx.missing_xrefs_count),
            xref_issues: std::mem::take(&mut *ctx.xref_issues),
            unresolved_blocks: std::mem::take(&mut ctx.unresolved_blocks),
        }
    }

    /// Restore `saved` into `ctx` and return what the walk since [`Self::begin`] added.
    pub(super) fn detach(
        saved: Self,
        ctx: &mut BuildCtx<'_>,
        outcome: cad_kernel::expander::WalkOutcome,
    ) -> Result<Self, crate::CadError> {
        let mut walked = Self {
            truncated: std::mem::replace(&mut ctx.truncated, saved.truncated),
            depth_truncated_count: std::mem::replace(
                &mut ctx.depth_truncated_count,
                saved.depth_truncated_count,
            ),
            cycle_refs_count: std::mem::replace(&mut ctx.cycle_refs_count, saved.cycle_refs_count),
            missing_xrefs_count: std::mem::replace(
                &mut ctx.missing_xrefs_count,
                saved.missing_xrefs_count,
            ),
            xref_issues: std::mem::replace(&mut *ctx.xref_issues, saved.xref_issues),
            unresolved_blocks: std::mem::replace(
                &mut ctx.unresolved_blocks,
                saved.unresolved_blocks,
            ),
        };
        walked.unresolved_blocks.extend(outcome.unresolved_blocks);
        if outcome.cancelled {
            crate::cache_version::check_cancelled_typed()?;
        }
        Ok(walked)
    }

    /// Add one viewport's share of the group walk to `ctx`.
    fn replay(&self, ctx: &mut BuildCtx<'_>) {
        ctx.truncated |= self.truncated;
        ctx.depth_truncated_count = ctx
            .depth_truncated_count
            .saturating_add(self.depth_truncated_count);
        ctx.cycle_refs_count = ctx.cycle_refs_count.saturating_add(self.cycle_refs_count);
        ctx.missing_xrefs_count = ctx.missing_xrefs_count.saturating_add(self.missing_xrefs_count);
        for issue in &self.xref_issues {
            if let Some(dst) = ctx.xref_issues.iter_mut().find(|i| {
                i.source_document_id == issue.source_document_id
                    && i.block_name == issue.block_name
                    && i.reason == issue.reason
            }) {
                dst.count = dst.count.saturating_add(issue.count);
            } else {
                ctx.xref_issues.push(issue.clone());
            }
        }
        ctx.unresolved_blocks.extend(self.unresolved_blocks.clone());
    }
}

/// Fold the walker's own counters into `ctx` after a walk whose output is used as-is.
pub(super) fn finish_walk(
    ctx: &mut BuildCtx<'_>,
    outcome: cad_kernel::expander::WalkOutcome,
) -> Result<(), crate::CadError> {
    ctx.unresolved_blocks.extend(outcome.unresolved_blocks);
    if outcome.cancelled {
        crate::cache_version::check_cancelled_typed()?;
    }
    Ok(())
}

#[inline]
fn scale_shift_bbox(b: [f64; 4], s: f64, tx: f64, ty: f64) -> [f64; 4] {
    [
        b[0] * s + tx,
        b[1] * s + ty,
        b[2] * s + tx,
        b[3] * s + ty,
    ]
}

/// Compute `(scale_ratio, tx, ty)` mapping points from `origin` viewport PaperSpace into
/// `target` viewport PaperSpace: `p_target = scale_ratio * p_origin + (tx, ty)`.
#[inline]
pub fn relative_similarity_2d(
    origin_scale: f64,
    origin_tx: f64,
    origin_ty: f64,
    target_mat: &Mat4,
) -> Option<(f64, f64, f64, bool)> {
    let target_scale = target_mat.0[0];
    if !origin_scale.is_finite()
        || !target_scale.is_finite()
        || origin_scale.abs() <= 1e-18
        || target_scale.abs() <= 1e-18
    {
        return None;
    }
    let is_pure_translation = (target_scale - origin_scale).abs() <= origin_scale.abs() * 1e-12;
    let s = if is_pure_translation {
        1.0
    } else {
        target_scale / origin_scale
    };
    if !s.is_finite() || s <= 0.0 {
        return None;
    }
    let tx = target_mat.0[3] - s * origin_tx;
    let ty = target_mat.0[7] - s * origin_ty;
    (tx.is_finite() && ty.is_finite()).then_some((s, tx, ty, is_pure_translation))
}

/// Apply an exact positive uniform similarity `p' = s * p + (tx, ty)` and target `space` tag
/// to a cached `SceneEntity`.
pub fn transform_scene_entity_similarity(
    src: &SceneEntity,
    s: f64,
    tx: f64,
    ty: f64,
    vp_space: &str,
) -> SceneEntity {
    let mut ent = src.clone();
    ent.space.clear();
    ent.space.push_str(vp_space);
    ent.bbox = scale_shift_bbox(ent.bbox, s, tx, ty);
    let is_scale = (s - 1.0).abs() > 1e-12;
    let is_shift = tx != 0.0 || ty != 0.0;
    if is_scale {
        let s2 = s * s;
        if ent.etype != "DIMENSION" {
            ent.length *= s;
        }
        ent.area *= s2;
        ent.scale_perimeter(s);
        ent.height *= s;
        for (delta, len) in &mut ent.seg_curvatures {
            *delta *= s2;
            *len *= s;
        }
    }
    if is_scale || is_shift {
        let s2 = s * s;
        for p in &mut ent.points {
            p[0] = p[0] * s + tx;
            p[1] = p[1] * s + ty;
        }
        if let Some(ref mut hp) = ent.hatch_paths {
            if let Some(ref mut metric) = hp.metric {
                if is_scale {
                    metric.sampled *= s2;
                    metric.xy.a *= s;
                    metric.xy.b *= s;
                    metric.xy.c *= s;
                    metric.xy.d *= s;
                }
                metric.xy.tx = metric.xy.tx * s + tx;
                metric.xy.ty = metric.xy.ty * s + ty;
            }
        }
        if let Some(ref mut hg) = ent.hatch {
            if let Some(ref mut org) = hg.pattern.origin {
                org[0] = org[0] * s + tx;
                org[1] = org[1] * s + ty;
            }
            for lp in &mut hg.boundary_loops {
                lp.bbox = scale_shift_bbox(lp.bbox, s, tx, ty);
                if is_scale {
                    lp.area *= s2;
                }
                for p in &mut lp.points {
                    p[0] = p[0] * s + tx;
                    p[1] = p[1] * s + ty;
                }
                for edge in &mut lp.curve {
                    edge.scale_shift(s, tx, ty);
                }
            }
        }
        if let Some(ref mut ml) = ent.multileader {
            if is_scale {
                ml.text_height *= s;
                ml.arrowhead_size *= s;
            }
            for poly in &mut ml.leaders {
                for p in poly {
                    p[0] = p[0] * s + tx;
                    p[1] = p[1] * s + ty;
                }
            }
            for root in &mut ml.roots {
                if is_scale {
                    root.landing_distance *= s;
                }
                root.connection_point[0] = root.connection_point[0] * s + tx;
                root.connection_point[1] = root.connection_point[1] * s + ty;
                if let Some(ref mut le) = root.landing_end {
                    le[0] = le[0] * s + tx;
                    le[1] = le[1] * s + ty;
                }
                for line in &mut root.lines {
                    for p in line {
                        p[0] = p[0] * s + tx;
                        p[1] = p[1] * s + ty;
                    }
                }
            }
            for ah in &mut ml.arrowheads {
                for p in [&mut ah.tip, &mut ah.next] {
                    p[0] = p[0] * s + tx;
                    p[1] = p[1] * s + ty;
                }
                if is_scale {
                    ah.size *= s;
                }
            }
            if let Some(ref mut ca) = ml.content_at {
                ca[0] = ca[0] * s + tx;
                ca[1] = ca[1] * s + ty;
            }
        }
        if let Some(ref mut dim) = ent.dimension {
            if let Some(ref mut p) = dim.defpoint1 {
                p[0] = p[0] * s + tx;
                p[1] = p[1] * s + ty;
            }
            if let Some(ref mut p) = dim.defpoint2 {
                p[0] = p[0] * s + tx;
                p[1] = p[1] * s + ty;
            }
            if let Some(ref mut p) = dim.angle_vertex {
                p[0] = p[0] * s + tx;
                p[1] = p[1] * s + ty;
            }
            if let Some(ref mut p) = dim.defpoint3 {
                p[0] = p[0] * s + tx;
                p[1] = p[1] * s + ty;
            }
            if let Some(ref mut p) = dim.dim_line_point {
                p[0] = p[0] * s + tx;
                p[1] = p[1] * s + ty;
            }
            if let Some(ref mut p) = dim.text_middle_point {
                p[0] = p[0] * s + tx;
                p[1] = p[1] * s + ty;
            }
            if let Some(ref mut gfx) = dim.graphics {
                for seg in &mut gfx.lines {
                    seg[0][0] = seg[0][0] * s + tx;
                    seg[0][1] = seg[0][1] * s + ty;
                    seg[1][0] = seg[1][0] * s + tx;
                    seg[1][1] = seg[1][1] * s + ty;
                }
                for solid in &mut gfx.solids {
                    for p in solid {
                        p[0] = p[0] * s + tx;
                        p[1] = p[1] * s + ty;
                    }
                }
                for arc in &mut gfx.arcs {
                    arc.center[0] = arc.center[0] * s + tx;
                    arc.center[1] = arc.center[1] * s + ty;
                    if is_scale {
                        arc.radius *= s;
                    }
                }
            }
        }
        if let Some(ref mut arc) = ent.projected_arc {
            arc.center.0 = arc.center.0 * s + tx;
            arc.center.1 = arc.center.1 * s + ty;
            if is_scale {
                arc.u.0 *= s;
                arc.u.1 *= s;
                arc.v.0 *= s;
                arc.v.1 *= s;
            }
        }
        if let Some(ref mut segs) = ent.curve_segments {
            for seg in segs.iter_mut() {
                match seg {
                    PolyCurveSeg::Line(a, b) => {
                        a[0] = a[0] * s + tx;
                        a[1] = a[1] * s + ty;
                        b[0] = b[0] * s + tx;
                        b[1] = b[1] * s + ty;
                    }
                    PolyCurveSeg::Arc(arc) => {
                        arc.center.0 = arc.center.0 * s + tx;
                        arc.center.1 = arc.center.1 * s + ty;
                        if is_scale {
                            arc.u.0 *= s;
                            arc.u.1 *= s;
                            arc.v.0 *= s;
                            arc.v.1 *= s;
                        }
                    }
                    PolyCurveSeg::Shallow(arc, [a, b]) => {
                        arc.center.0 = arc.center.0 * s + tx;
                        arc.center.1 = arc.center.1 * s + ty;
                        if is_scale {
                            arc.u.0 *= s;
                            arc.u.1 *= s;
                            arc.v.0 *= s;
                            arc.v.1 *= s;
                        }
                        a[0] = a[0] * s + tx;
                        a[1] = a[1] * s + ty;
                        b[0] = b[0] * s + tx;
                        b[1] = b[1] * s + ty;
                    }
                }
            }
        }
    }
    ent
}

/// Materialize entities, block instances, and dim samples for a viewport sharing `snap`'s
/// [`VpExpandSignature`], pre-filtering against `vp_box` before cloning.
///
/// Returns `true` if materialized from cache, or `false` if the target viewport requires a
/// direct walk fallback (e.g. cross-scale snapshot containing a `Dimension` or `Spline`).
pub(super) fn try_materialize_from_snapshot(
    snap: &CachedViewportModelSnapshot,
    vp_mat: &Mat4,
    vp_box: [f64; 4],
    vp_space: &str,
    ctx: &mut BuildCtx<'_>,
) -> bool {
    let Some((s, tx, ty, is_pure_translation)) =
        relative_similarity_2d(snap.origin_scale, snap.origin_tx, snap.origin_ty, vp_mat)
    else {
        return false;
    };
    if is_pure_translation {
        if !snap.can_translate_exact {
            return false;
        }
    } else if !snap.can_uniform_scale_exact {
        return false;
    }
    for ent in &snap.entities {
        let shifted_bb = scale_shift_bbox(ent.bbox, s, tx, ty);
        if !boxes_intersect(shifted_bb, vp_box) {
            continue;
        }
        ctx.entities
            .push(transform_scene_entity_similarity(ent, s, tx, ty, vp_space));
    }
    let mut def_remap: HashMap<usize, Arc<InsertFields>> = HashMap::new();
    for blk in &snap.block_instances {
        let shifted_bb = scale_shift_bbox(blk.bbox, s, tx, ty);
        if !boxes_intersect(shifted_bb, vp_box) {
            continue;
        }
        let ptr = Arc::as_ptr(&blk.definition) as usize;
        let def = def_remap
            .entry(ptr)
            .or_insert_with(|| {
                let src = &blk.definition;
                Arc::new(InsertFields {
                    handle: src.handle,
                    handle_hex: src.handle_hex.clone(),
                    block_name: src.block_name.clone(),
                    canonical_block: src.canonical_block.clone(),
                    raw_block_name: src.raw_block_name.clone(),
                    is_dynamic_block: src.is_dynamic_block,
                    layer: src.layer.clone(),
                    space: vp_space.to_string(),
                    attrib_entries: Arc::clone(&src.attrib_entries),
                })
            })
            .clone();
        ctx.block_instances.push(BlockInstanceRow {
            source_document_id: blk.source_document_id,
            referenced_document_id: blk.referenced_document_id,
            insert_handle_path: Arc::clone(&blk.insert_handle_path),
            definition: def,
            x: blk.x * s + tx,
            y: blk.y * s + ty,
            scale_x: blk.scale_x * s,
            scale_y: blk.scale_y * s,
            rotation_deg: blk.rotation_deg,
            minsert_row: blk.minsert_row,
            minsert_col: blk.minsert_col,
            bbox: shifted_bb,
            attribs: Arc::clone(&blk.attribs),
        });
    }
    for sample in &snap.dim_samples {
        let shifted_bb = scale_shift_bbox(sample.bbox, s, tx, ty);
        if !boxes_intersect(shifted_bb, vp_box) {
            continue;
        }
        ctx.dim_samples.push(crate::DimScaleSample {
            bbox: shifted_bb,
            dimlfac: sample.dimlfac,
            dimpost_unit_to_m: sample.dimpost_unit_to_m,
            explicit_m_per_cad: sample.explicit_m_per_cad,
        });
    }
    for ole in &snap.ole_frames {
        let shifted_bb = scale_shift_bbox(ole.bbox, s, tx, ty);
        if !boxes_intersect(shifted_bb, vp_box) {
            continue;
        }
        ctx.ole_frames.push(OleFrameRef {
            source_document_id: ole.source_document_id,
            handle: ole.handle,
            handle_hex: ole.handle_hex.clone(),
            layer: ole.layer.clone(),
            space: vp_space.to_string(),
            insert_handle_path: Arc::clone(&ole.insert_handle_path),
            bbox: shifted_bb,
            source_application: ole.source_application.clone(),
        });
    }
    snap.walk_diagnostics.replay(ctx);
    true
}

/// Map a member viewport's PaperSpace `vp_box` into the group anchor's PaperSpace frame so the
/// anchor's single `*Model_Space` expansion covers the union of all viewports in the group.
pub fn map_member_box_to_anchor(
    anchor_mat: &Mat4,
    member_mat: &Mat4,
    member_box: [f64; 4],
) -> Option<[f64; 4]> {
    let (s, tx, ty, _) =
        relative_similarity_2d(anchor_mat.0[0], anchor_mat.0[3], anchor_mat.0[7], member_mat)?;
    let inv_s = 1.0 / s;
    let out = [
        (member_box[0] - tx) * inv_s,
        (member_box[1] - ty) * inv_s,
        (member_box[2] - tx) * inv_s,
        (member_box[3] - ty) * inv_s,
    ];
    out.iter().all(|v| v.is_finite()).then_some(out)
}


// ===========================================================================
// Push-Based SceneWalker Sink & PaperSpace Viewport Finalizer for `scene_ir`
// ===========================================================================

/// Only the shared ModelSpace walk needs per-path counts. The paper walks have
/// already applied their own VPLAYER masks (including cached viewport replays).
#[derive(Default)]
pub(super) struct ViewInputGates {
    pub(super) missing: cad_kernel::expander::UnresolvedBlocks,
    pub(super) cycles: cad_kernel::expander::UnresolvedBlocks,
    pub(super) depth: cad_kernel::expander::UnresolvedBlocks,
    pub(super) budget_truncated: bool,
}

struct ActiveInsertFrame {
    definition: Arc<InsertFields>,
    attribs_map: Arc<BTreeMap<String, String>>,
    block_path: Arc<[String]>,
    referenced_document_id: Option<usize>,
    overall_bb: Option<[f64; 4]>,
    prev_nonplot: bool,
}

struct ActiveCellFrame {
    inst_bb: Option<[f64; 4]>,
    prev_insert_handle_stack: Arc<[String]>,
}

struct SavedXrefCtx<'a> {
    prev_prep_id: usize,
    doc: &'a CadDocument,
    source_document_id: usize,
    decode_ctx: Arc<crate::decode_ctx::DocDecodeCtx>,
    layers: &'a LayerTable,
    layer_states: &'a HashMap<String, crate::LayerState>,
    xclip: &'a XClipIndex,
    sort_index: &'a cad_kernel::SortOrderIndex<'a>,
    style_fonts: &'a HashMap<String, String>,
    xrefs: &'a HashMap<String, PreparedSceneXref<'a>>,
    xref_failures: Option<&'a crate::fidelity_ext::XrefFailures>,
    proxy_banners: super::ProxyBannerRegistry,
    anno_active_scale_name: String,
    window: Option<&'a QueryWindow>,
}

/// Push-based [`cad_kernel::expander::SceneSink`] materializing normalized [`SceneEntity`] rows,
/// [`BlockInstanceRow`] entries, and [`crate::DimScaleSample`]s directly from [`SceneWalker`].
pub(super) struct SceneIrWalkSink<'a, 'b> {
    ctx: &'b mut BuildCtx<'a>,
    xref_by_id: &'b [Option<&'a PreparedSceneXref<'a>>],
    active_prep: &'b std::cell::Cell<usize>,
    clip_depth: &'b std::cell::Cell<usize>,
    clips: Vec<ActiveClip>,
    root_block_path: Arc<[String]>,
    /// One index per drawing of the build (the host and each XREF), shared by every sink
    /// of that build, by `source_document_id`.
    dynamic_blocks: &'b std::cell::RefCell<HashMap<usize, cad_kernel::DynamicBlockIndex>>,
    pub(super) view_inputs: Option<&'b mut ViewInputGates>,
    insert_frames: Vec<ActiveInsertFrame>,
    cell_frames: Vec<ActiveCellFrame>,
    xref_stack: Vec<SavedXrefCtx<'a>>,
    active_space_is_native: bool,
    suppress_viewport_entity: bool,
}

impl<'a, 'b> SceneIrWalkSink<'a, 'b> {
    pub(super) fn new(
        ctx: &'b mut BuildCtx<'a>,
        xref_by_id: &'b [Option<&'a PreparedSceneXref<'a>>],
        active_prep: &'b std::cell::Cell<usize>,
        clip_depth: &'b std::cell::Cell<usize>,
        dynamic_blocks: &'b std::cell::RefCell<HashMap<usize, cad_kernel::DynamicBlockIndex>>,
        active_space_is_native: bool,
        suppress_viewport_entity: bool,
    ) -> Self {
        Self {
            ctx,
            xref_by_id,
            active_prep,
            clip_depth,
            clips: Vec::new(),
            root_block_path: Arc::default(),
            dynamic_blocks,
            view_inputs: None,
            insert_frames: Vec::new(),
            cell_frames: Vec::new(),
            xref_stack: Vec::new(),
            active_space_is_native,
            suppress_viewport_entity,
        }
    }

    // Build keys only for failed INSERTs. Each resolved XREF adds its name to
    // the host-visible layer prefix of its descendants, never to its own gate.
    fn gate_path(frames: &[ActiveInsertFrame], child: Option<&str>) -> Vec<String> {
        let mut prefix = String::new();
        let mut layers = Vec::with_capacity(frames.len() + usize::from(child.is_some()));
        for frame in frames {
            layers.push(format!("{prefix}{}", frame.definition.layer));
            if frame.referenced_document_id.is_some() {
                prefix.push_str(&frame.definition.raw_block_name);
                prefix.push('|');
            }
        }
        if let Some(layer) = child {
            layers.push(format!("{prefix}{layer}"));
        }
        layers
    }

    #[inline]
    fn current_block_path(&self) -> &Arc<[String]> {
        self.insert_frames
            .last()
            .map(|f| &f.block_path)
            .unwrap_or(&self.root_block_path)
    }

    fn retain_origin(&mut self, first: usize, common: &acadrust::entities::EntityCommon) {
        if let Some(origin) = cad_kernel::origin::saved(common) {
            for row in &mut self.ctx.entities[first..] {
                row.pdf_origin = Some(Box::new(origin));
            }
        }
    }

    #[inline]
    fn note_child_bounds(&mut self, bb: [f64; 4]) {
        if let Some(cell) = self.cell_frames.last_mut() {
            cell.inst_bb = Some(match cell.inst_bb {
                Some(cur) => union_box(cur, bb),
                None => bb,
            });
        }
    }
}

impl<'a> cad_kernel::expander::SceneSink<'a> for SceneIrWalkSink<'a, '_> {
    fn on_push_xclip(&mut self, clip: cad_kernel::expander::WalkXClip) {
        let placed = ActiveClip::new(clip.polygon, clip.inverted);
        if self.active_space_is_native {
            self.ctx
                .model_clips
                .insert(self.ctx.insert_handle_stack.clone(), placed.clone());
        }
        self.clips.push(placed);
        self.clip_depth.set(self.clips.len());
    }

    fn on_pop_xclip(&mut self) {
        self.clips.pop();
        self.clip_depth.set(self.clips.len());
    }

    fn on_xref_enter(&mut self, prep_id: usize, block_name: &str) {
        let Some(prep) = self.xref_by_id.get(prep_id).copied().flatten() else {
            return;
        };
        let prev_prep_id = self.active_prep.replace(prep_id);
        let child_failures = self
            .ctx
            .xref_failures
            .and_then(|f| f.child(&block_name.to_ascii_lowercase()));
        let child_window = self.ctx.window.filter(|w| !w.instances && w.bounds.is_some());
        let saved = SavedXrefCtx {
            prev_prep_id,
            doc: std::mem::replace(&mut self.ctx.doc, &prep.xref.doc),
            source_document_id: std::mem::replace(
                &mut self.ctx.source_document_id,
                prep.source_document_id,
            ),
            decode_ctx: std::mem::replace(
                &mut self.ctx.decode_ctx,
                Arc::clone(&prep.xref.decode_ctx),
            ),
            layers: std::mem::replace(&mut self.ctx.layers, &prep.layers),
            layer_states: std::mem::replace(&mut self.ctx.layer_states, &prep.layer_states),
            xclip: std::mem::replace(&mut self.ctx.xclip, &prep.xclip),
            sort_index: std::mem::replace(&mut self.ctx.sort_index, &prep.sort_index),
            style_fonts: std::mem::replace(&mut self.ctx.style_fonts, &prep.style_fonts),
            xrefs: std::mem::replace(&mut self.ctx.xrefs, &prep.children),
            xref_failures: std::mem::replace(&mut self.ctx.xref_failures, child_failures),
            proxy_banners: std::mem::replace(
                &mut self.ctx.proxy_banners,
                prep.proxy_banners.clone(),
            ),
            anno_active_scale_name: std::mem::replace(
                &mut self.ctx.anno_active_scale_name,
                prep.anno_active_scale_name.clone(),
            ),
            window: std::mem::replace(&mut self.ctx.window, child_window),
        };
        self.xref_stack.push(saved);
    }

    fn on_xref_leave(&mut self, _prep_id: usize) {
        let Some(saved) = self.xref_stack.pop() else {
            return;
        };
        let child_decode = std::mem::replace(&mut self.ctx.decode_ctx, saved.decode_ctx);
        self.ctx.decode_ctx.merge_telemetry_from(&child_decode);
        self.ctx.doc = saved.doc;
        self.ctx.source_document_id = saved.source_document_id;
        self.ctx.layers = saved.layers;
        self.ctx.layer_states = saved.layer_states;
        self.ctx.xclip = saved.xclip;
        self.ctx.sort_index = saved.sort_index;
        self.ctx.style_fonts = saved.style_fonts;
        self.ctx.xrefs = saved.xrefs;
        self.ctx.xref_failures = saved.xref_failures;
        self.ctx.proxy_banners = saved.proxy_banners;
        self.ctx.anno_active_scale_name = saved.anno_active_scale_name;
        self.ctx.window = saved.window;
        self.active_prep.set(saved.prev_prep_id);
    }

    fn on_insert_enter(
        &mut self,
        visit: &cad_kernel::expander::InsertVisit<'a, '_>,
    ) -> cad_kernel::expander::WalkControl {
        let ins = visit.insert;
        let eff_layer = if visit.effective_layer.is_empty() {
            "0"
        } else {
            visit.effective_layer
        };
        let prev_nonplot = self.ctx.parent_nonplot;
        self.ctx.parent_nonplot = if visit.inherited_parent_layer {
            prev_nonplot
        } else {
            !self.ctx.layers.is_plottable(eff_layer)
        };

        let name = ins.block_name.to_ascii_lowercase();
        let matched_xref = self.ctx.xrefs.get(&name);
        let referenced_document_id = matched_xref.map(|p| p.source_document_id);
        if check_block_expand(visit.depth, &ins.block_name, &[]) == BlockExpandGuard::Allow {
            if let Some(br) = cad_kernel::resolve_insert_block(visit.doc, ins) {
                if (br.flags.is_xref || br.flags.is_xref_overlay) && matched_xref.is_none() {
                    self.ctx.skipped(
                        ins.common.handle.value(),
                        "INSERT",
                        visit.space,
                        "unresolved_xref",
                    );
                    self.ctx.missing_xrefs_count += 1;
                    if !self.ctx.missing_xref_blocks.contains(&name) {
                        self.ctx.missing_xref_blocks.push(name.clone());
                    }
                    let reason = self
                        .ctx
                        .xref_failures
                        .and_then(|f| f.reason(&name))
                        .unwrap_or("unknown");
                    if let Some(inputs) = &mut self.view_inputs {
                        // Before aggregation: the same name may occur on different paths.
                        let path = Self::gate_path(&self.insert_frames, Some(eff_layer));
                        inputs.missing.record(&name, path.iter().map(String::as_str));
                        if reason == "cycle" {
                            inputs.cycles.record(&name, path.iter().map(String::as_str));
                        }
                    }
                    if let Some(issue) = self.ctx.xref_issues.iter_mut().find(|i| {
                        i.source_document_id == self.ctx.source_document_id
                            && i.block_name == name
                            && i.reason == reason
                    }) {
                        issue.count += 1;
                    } else {
                        let mut path = self.ctx.insert_handle_stack.to_vec();
                        path.push(cad_kernel::expander::instance_key(ins, 0, 0));
                        self.ctx.xref_issues.push(XrefIssue {
                            source_document_id: self.ctx.source_document_id,
                            block_name: name,
                            reason,
                            count: 1,
                            first_insert_handle_path: path,
                        });
                    }
                }
            }
        }

        let cad_kernel::FoldedAttribs { map: mut attribs_map, entries, .. } =
            cad_kernel::fold_insert_attribs(ins.attributes.iter().map(|att| {
                let font = resolve_style_font(self.ctx.style_fonts, &att.text_style);
                let val = self.ctx.decode_ctx.extract_attrib_text(visit.doc, att, font);
                cad_kernel::AttribEntry::new(att.tag.as_str(), val, att.common.handle.value())
            }));
        if ins.attributes.len() >= 2 {
            for (merged_tag, merged_val) in
                crate::host_merge_legacy_multiline_attribs(&ins.attributes, visit.doc)
            {
                if !merged_tag.is_empty() && !attribs_map.contains_key(&merged_tag) {
                    let decoded = self.ctx.decode_ctx.decode_text(&merged_val, "");
                    attribs_map.insert(merged_tag, decoded);
                }
            }
        }
        let attribs_map = if attribs_map.is_empty() {
            static EMPTY: OnceLock<Arc<BTreeMap<String, String>>> = OnceLock::new();
            Arc::clone(EMPTY.get_or_init(Default::default))
        } else {
            Arc::new(attribs_map)
        };
        let attrib_entries: Arc<[cad_kernel::AttribEntry]> = if entries.is_empty() {
            static EMPTY: OnceLock<Arc<[cad_kernel::AttribEntry]>> = OnceLock::new();
            Arc::clone(EMPTY.get_or_init(|| Arc::from(Vec::new())))
        } else {
            Arc::from(entries)
        };
        let handle = ins.common.handle.value();
        // Handles are local to each drawing, including when entering an XREF.
        let (block_name, is_dynamic_block) = {
            let mut indexes = self.dynamic_blocks.borrow_mut();
            let index = indexes.entry(self.ctx.source_document_id).or_default();
            crate::text_decode::resolve_effective_block_name_in(visit.doc, ins, Some(index))
        };
        let definition = Arc::new(InsertFields {
            handle,
            handle_hex: format!("{handle:X}"),
            canonical_block: is_dynamic_block.then(|| block_name.clone()),
            block_name,
            raw_block_name: ins.block_name.clone(),
            is_dynamic_block,
            layer: eff_layer.to_string(),
            space: visit.space.to_string(),
            attrib_entries,
        });
        let next_block_path: Arc<[String]> = self
            .current_block_path()
            .iter()
            .cloned()
            .chain(std::iter::once(ins.block_name.clone()))
            .collect();
        self.insert_frames.push(ActiveInsertFrame {
            definition,
            attribs_map,
            block_path: next_block_path,
            referenced_document_id,
            overall_bb: None,
            prev_nonplot,
        });
        cad_kernel::expander::WalkControl::Continue
    }

    fn on_insert_cell_enter(
        &mut self,
        visit: &cad_kernel::expander::InsertCellVisit<'a, '_>,
    ) -> cad_kernel::expander::WalkControl {
        let cell_path: Arc<[String]> = visit.insert_handle_path.iter().cloned().collect();
        let prev = std::mem::replace(&mut self.ctx.insert_handle_stack, cell_path);
        self.cell_frames.push(ActiveCellFrame {
            inst_bb: None,
            prev_insert_handle_stack: prev,
        });
        cad_kernel::expander::WalkControl::Continue
    }

    fn on_insert_attrib(&mut self, visit: &cad_kernel::expander::AttribVisit<'a, '_>) {
        let att = visit.attrib;
        let a_layer = if visit.effective_layer.is_empty() {
            "0".to_string()
        } else {
            visit.effective_layer.to_string()
        };
        let att_inherited = cad_kernel::expander::is_zero_or_empty_layer(&att.common.layer);
        let prev_np = self.ctx.parent_nonplot;
        if !att_inherited {
            self.ctx.parent_nonplot = !self.ctx.layers.is_plottable(&a_layer);
        }
        let prev_ec = self.ctx.current_entity_color;
        self.ctx.current_entity_color = visit.color;
        let (lw_mm, lt) = self.ctx.resolve_entity_line_style(&att.common, &a_layer);
        let prev_lw = std::mem::replace(&mut self.ctx.current_entity_lineweight_mm, lw_mm);
        let prev_lt = std::mem::replace(&mut self.ctx.current_entity_linetype, lt);
        let prev_inh = std::mem::replace(
            &mut self.ctx.current_entity_inherited_parent_layer,
            att_inherited,
        );
        let ah = att.common.handle.value();
        let block_path = Arc::clone(self.current_block_path());
        let att_leaf = LeafVisitCtx {
            world: visit.world_mat,
            mat: SceneMat2D::from(visit.mat2d),
            layer: a_layer,
            space: visit.space,
            block_path: &block_path,
            clips: &self.clips,
            handle: ah,
            handle_hex: format!("{ah:X}"),
            etype: "ATTRIB".to_string(),
        };
        let first = self.ctx.entities.len();
        if let Some(abb) = self.ctx.visit_attrib(att, att_leaf) {
            self.retain_origin(first, &att.common);
            self.note_child_bounds(abb);
        } else {
            self.ctx
                .skipped(ah, "ATTRIB", visit.space, "empty_text_or_invalid_anchor");
        }
        self.ctx.current_entity_inherited_parent_layer = prev_inh;
        self.ctx.current_entity_linetype = prev_lt;
        self.ctx.current_entity_lineweight_mm = prev_lw;
        self.ctx.current_entity_color = prev_ec;
        self.ctx.parent_nonplot = prev_np;
    }

    fn on_insert_cell_leave(&mut self, visit: &cad_kernel::expander::InsertCellVisit<'a, '_>) {
        let Some(cell_frame) = self.cell_frames.pop() else {
            return;
        };
        let origin = visit.child_world.transform_point(visit.base_point);
        let (wx, wy) = (origin.x, origin.y);
        if !self.clips.is_empty()
            && cell_frame.inst_bb.is_none()
            && !self.ctx.point_passes_clips(&self.clips, wx, wy)
        {
            self.ctx.insert_handle_stack = cell_frame.prev_insert_handle_stack;
            return;
        }
        let final_bb = cell_frame.inst_bb.unwrap_or([wx, wy, wx, wy]);
        if let Some(ins_frame) = self.insert_frames.last_mut() {
            ins_frame.overall_bb = Some(match ins_frame.overall_bb {
                Some(cur) => union_box(cur, final_bb),
                None => final_bb,
            });
            let (signed_sx, sy, rotation_deg) =
                instance_scale_rotation(&SceneMat2D::projected(visit.child_world));
            self.ctx.block_instances.push(BlockInstanceRow {
                source_document_id: self.ctx.source_document_id,
                referenced_document_id: ins_frame.referenced_document_id,
                insert_handle_path: self.ctx.insert_handle_stack.clone(),
                definition: Arc::clone(&ins_frame.definition),
                x: wx,
                y: wy,
                scale_x: signed_sx,
                scale_y: sy,
                rotation_deg,
                minsert_row: visit.cell.row,
                minsert_col: visit.cell.col,
                bbox: final_bb,
                attribs: Arc::clone(&ins_frame.attribs_map),
            });
        }
        self.ctx.insert_handle_stack = cell_frame.prev_insert_handle_stack;
    }

    fn on_insert_leave(&mut self, _insert: &'a Insert, _depth: usize) {
        let Some(frame) = self.insert_frames.pop() else {
            return;
        };
        self.ctx.parent_nonplot = frame.prev_nonplot;
        if let Some(obb) = frame.overall_bb {
            self.note_child_bounds(obb);
        }
    }

    fn on_entity(
        &mut self,
        visit: &cad_kernel::expander::EntityVisit<'a, '_>,
    ) -> cad_kernel::expander::WalkControl {
        let e = visit.entity;
        if self.suppress_viewport_entity && matches!(e, EntityType::Viewport(_)) {
            return cad_kernel::expander::WalkControl::Continue;
        }
        let eff_layer = if visit.effective_layer.is_empty() {
            "0".to_string()
        } else {
            visit.effective_layer.to_string()
        };
        let prev_nonplot = self.ctx.parent_nonplot;
        self.ctx.parent_nonplot = if visit.inherited_parent_layer {
            prev_nonplot
        } else {
            !self.ctx.layers.is_plottable(&eff_layer)
        };
        let prev_ec = self.ctx.current_entity_color;
        self.ctx.current_entity_color = visit.color;
        let (lw_mm, lt) = self.ctx.resolve_entity_line_style(e.common(), &eff_layer);
        let prev_lw = std::mem::replace(&mut self.ctx.current_entity_lineweight_mm, lw_mm);
        let prev_lt = std::mem::replace(&mut self.ctx.current_entity_linetype, lt);
        let prev_inh = std::mem::replace(
            &mut self.ctx.current_entity_inherited_parent_layer,
            visit.inherited_parent_layer,
        );

        let handle = e.common().handle.value();
        let handle_hex = format!("{handle:X}");
        let etype = dxftype_name(e).to_string();
        let block_path = Arc::clone(self.current_block_path());
        let first = self.ctx.entities.len();
        let mut placed_parts = None;
        let leaf = LeafVisitCtx {
            world: visit.world_mat,
            mat: SceneMat2D::from(visit.mat2d),
            layer: eff_layer,
            space: visit.space,
            block_path: &block_path,
            clips: &self.clips,
            handle,
            handle_hex,
            etype,
        };
        let invalid_before = self.ctx.invalid_entities_skipped;
        let bounds = self.ctx.visit_leaf_entity(e, leaf, &mut placed_parts);
        self.retain_origin(first, e.common());
        self.ctx.parent_nonplot = prev_nonplot;
        self.ctx.current_entity_inherited_parent_layer = prev_inh;
        self.ctx.current_entity_linetype = prev_lt;
        self.ctx.current_entity_lineweight_mm = prev_lw;
        self.ctx.current_entity_color = prev_ec;

        let dropped = bounds.is_none() && self.ctx.entities.len() == first;
        // A leaf the loader probe calls invalid (NaN/Inf/out-of-range coordinates, radius,
        // angle or bulge) carries no defined geometry. Count it when its visitor dropped it
        // without counting, so `invalid_entities_skipped` never reads 0 while such an entity
        // was silently left out of every length, area and loop total.
        let invalid_dropped = dropped
            && self.ctx.invalid_entities_skipped == invalid_before
            && !cad_kernel::is_insert(e)
            && crate::text_decode::entity_has_invalid_coords(e);
        if invalid_dropped {
            self.ctx.invalid_entities_skipped += 1;
            self.ctx.invalid_coords_skipped += 1;
        }
        if dropped && crate::cad_trace::is_enabled() {
            let reason = match e {
                _ if invalid_dropped => "invalid_coordinates",
                EntityType::AttributeDefinition(a) => {
                    attdef_value(a, !block_path.is_empty()).err().unwrap_or("empty_text")
                }
                EntityType::AttributeEntity(a)
                    if !cad_kernel::attrib_display_visible(a, self.ctx.doc.header.attribute_visibility) =>
                {
                    "attribute_hidden"
                }
                EntityType::Text(_) | EntityType::MText(_) | EntityType::AttributeEntity(_) => {
                    "empty_text_or_invalid_anchor"
                }
                EntityType::Line(_) | EntityType::Point(_) => "nonfinite_projection",
                EntityType::Circle(_) | EntityType::Arc(_) | EntityType::Ellipse(_) => {
                    "invalid_conic"
                }
                EntityType::LwPolyline(_)
                | EntityType::Polyline2D(_)
                | EntityType::Polyline(_)
                | EntityType::Polyline3D(_) => "insufficient_polyline_geometry",
                EntityType::Hatch(_) => "no_hatch_boundary",
                EntityType::Wipeout(_) => "invalid_mask_boundary",
                EntityType::Spline(_) => "no_spline_projection",
                EntityType::Leader(_) | EntityType::MultiLeader(_) => "no_leader_geometry",
                EntityType::Solid3D(_)
                | EntityType::Region(_)
                | EntityType::Surface(_)
                | EntityType::Body(_)
                | EntityType::MLine(_) => "no_projected_fragments",
                EntityType::Unknown(_) | EntityType::Extended(_) => "no_proxy_geometry",
                _ => "no_usable_bounds",
            };
            self.ctx
                .skipped(handle, dxftype_name(e), visit.space, reason);
        }

        if visit.space == self.ctx.native_space.name && self.ctx.entities.len() > first {
            if let Some(source) = spatial::SpatialSource::capture(
                e,
                visit.world_mat,
                &mut self.ctx.placements,
                self.ctx.definitions,
                visit.depth > 0,
                placed_parts,
            ) {
                for row in &mut self.ctx.entities[first + 1..] {
                    row.spatial = Some(source.clone());
                }
                self.ctx.entities[first].spatial = Some(source);
            } else if !visit.world_mat.0.iter().all(|v| v.is_finite()) {
                for row in &mut self.ctx.entities[first..] {
                    row.representation = Representation::InvalidPlacement;
                }
            }
        }
        if let Some(bb) = bounds {
            self.note_child_bounds(bb);
        }
        cad_kernel::expander::WalkControl::Continue
    }

    fn on_minsert_truncated(&mut self, insert: &'a Insert, _depth: usize) {
        self.ctx.truncated = true;
        if let Some(inputs) = &mut self.view_inputs {
            inputs.budget_truncated = true;
        }
        self.ctx
            .skipped(insert.common.handle.value(), "INSERT", "", "array_limit");
    }

    fn on_insert_attrib_skip(
        &mut self,
        attrib: &'a acadrust::entities::AttributeEntity,
        _depth: usize,
        space: &str,
        reason: cad_kernel::expander::WalkSkipReason,
    ) {
        use cad_kernel::expander::WalkSkipReason;
        let tag = match reason {
            WalkSkipReason::AttributeHidden => "attribute_hidden",
            WalkSkipReason::ViewportFrozen => {
                self.ctx.record_hidden_layer_skip(&attrib.common.layer);
                "viewport_frozen"
            }
            WalkSkipReason::LayerHidden => {
                self.ctx.record_hidden_layer_skip(&attrib.common.layer);
                "layer_hidden"
            }
            _ => "attribute_hidden",
        };
        self.ctx
            .skipped(attrib.common.handle.value(), "ATTRIB", space, tag);
    }

    fn on_skip(
        &mut self,
        entity: &'a EntityType,
        _depth: usize,
        space: &str,
        reason: cad_kernel::expander::WalkSkipReason,
    ) {
        use cad_kernel::expander::WalkSkipReason;
        let tag = match reason {
            WalkSkipReason::Cancelled => "cancelled",
            WalkSkipReason::EntityHidden => "entity_hidden",
            WalkSkipReason::AttributeHidden => "attribute_hidden",
            WalkSkipReason::LayerHidden => {
                self.ctx.record_hidden_layer_skip(&entity.common().layer);
                "layer_hidden"
            }
            WalkSkipReason::ViewportFrozen => {
                self.ctx.record_hidden_layer_skip(&entity.common().layer);
                "viewport_frozen"
            }
            WalkSkipReason::SpatialCulled => "viewport_spatial_cull",
            WalkSkipReason::AnnotationScale => "annotation_scale",
            WalkSkipReason::BlockDepthExceeded => {
                self.ctx.truncated = true;
                self.ctx.depth_truncated_count += 1;
                // on_skip precedes on_insert_leave, so the failed INSERT is still present.
                if let (Some(inputs), Some(ins)) = (&mut self.view_inputs, as_insert(entity)) {
                    let path = Self::gate_path(&self.insert_frames, None);
                    inputs.depth.record(&ins.block_name, path.iter().map(String::as_str));
                }
                "block_depth"
            }
            WalkSkipReason::BlockCycleDetected => {
                self.ctx.truncated = true;
                self.ctx.cycle_refs_count += 1;
                "block_cycle"
            }
            WalkSkipReason::EmptyBlockName => "empty_block_name",
            WalkSkipReason::UnresolvedBlock => "unresolved_block",
            WalkSkipReason::BlockEntityCapExceeded
            | WalkSkipReason::VisitBudgetExhausted
            | WalkSkipReason::EntityBudgetExhausted => {
                self.ctx.truncated = true;
                if let Some(inputs) = &mut self.view_inputs {
                    inputs.budget_truncated = true;
                }
                "budget_exhausted"
            }
        };
        self.ctx
            .skipped(entity.common().handle.value(), dxftype_name(entity), space, tag);
    }
}

/// Apply the exact PaperSpace viewport clipping operator `C_vp` uniformly to the emitted
/// suffix of entities, `block_instances`, and `dim_samples`, restoring ModelSpace metrics
/// via the Jacobian `(1 / vp_scale, 1 / vp_scale^2)` and appending the active `VIEWPORT` frame.
pub(super) struct ViewportFinalizeSpec<'a> {
    pub(super) vp: &'a Viewport,
    pub(super) vp_scale: f64,
    pub(super) model_to_paper: [f64; 16],
    pub(super) vp_box: [f64; 4],
    pub(super) vp_clip_poly: Option<&'a [[f64; 2]]>,
    pub(super) before_len: usize,
    pub(super) before_blk_len: usize,
    pub(super) before_dim_len: usize,
    pub(super) before_ole_len: usize,
}

pub(super) fn finalize_viewport_suffix(
    ctx: &mut BuildCtx<'_>,
    viewport_rows: &mut Vec<ViewportRows>,
    spec: ViewportFinalizeSpec<'_>,
) {
    let vp_clip = spec
        .vp_clip_poly
        .map(|p| ActiveClip::from_slice(p, false));
    let vp_box = spec.vp_box;
    let inv_vp_scale = if spec.vp_scale.is_finite() && spec.vp_scale > 1e-12 {
        1.0 / spec.vp_scale
    } else {
        1.0
    };
    let inv_vp_scale2 = inv_vp_scale * inv_vp_scale;
    let rescale_vp_entity = |ent: &mut SceneEntity| {
        if ent.etype != "DIMENSION" {
            ent.length *= inv_vp_scale;
        }
        ent.area *= inv_vp_scale2;
        ent.scale_perimeter(inv_vp_scale);
    };
    let visible = |bbox| bbox_passes_vp_clip(bbox, vp_box, vp_clip.as_ref());
    ctx.block_instances
        .extract_if(spec.before_blk_len.., |blk| {
            if !visible(blk.bbox) {
                return true;
            }
            blk.bbox = [
                blk.bbox[0].max(vp_box[0]),
                blk.bbox[1].max(vp_box[1]),
                blk.bbox[2].min(vp_box[2]),
                blk.bbox[3].min(vp_box[3]),
            ];
            false
        })
        .for_each(drop);
    ctx.dim_samples
        .extract_if(spec.before_dim_len.., |sample| !visible(sample.bbox))
        .for_each(drop);
    ctx.ole_frames
        .extract_if(spec.before_ole_len.., |ole| !visible(ole.bbox))
        .for_each(drop);
    let vp_rect_contour: [[f64; 2]; 4] = [
        [vp_box[0], vp_box[1]],
        [vp_box[2], vp_box[1]],
        [vp_box[2], vp_box[3]],
        [vp_box[0], vp_box[3]],
    ];
    let mut effective_vp_clips = match spec.vp_clip_poly {
        Some(poly) if poly.len() >= 3 => {
            let intersected = clip_polygon_by_contour(poly, &vp_rect_contour);
            if intersected.is_empty() {
                vec![poly.to_vec()]
            } else {
                intersected
            }
        }
        _ => vec![vp_rect_contour.to_vec()],
    };
    for ring in &mut effective_vp_clips {
        if contour_signed_area(ring) < 0.0 {
            ring.reverse();
        }
    }
    let masks: Vec<_> = effective_vp_clips.iter().map(Vec::as_slice).collect();
    let inside = |ent: &SceneEntity| {
        vp_clip.is_none()
            && ent.bbox[0] >= vp_box[0]
            && ent.bbox[1] >= vp_box[1]
            && ent.bbox[2] <= vp_box[2]
            && ent.bbox[3] <= vp_box[3]
    };
    compact_viewport_rows(&mut ctx.entities, spec.before_len, |ent, extra| {
        if !visible(ent.bbox) {
            return false;
        }
        if inside(ent) || ent.points.is_empty() {
            rescale_vp_entity(ent);
            return true;
        }
        let before = extra.len();
        let pt_in_vp = |p: [f64; 2]| {
            p[0] >= vp_box[0]
                && p[0] <= vp_box[2]
                && p[1] >= vp_box[1]
                && p[1] <= vp_box[3]
                && vp_clip.as_ref().is_none_or(|clip| clip.passes(p[0], p[1]))
        };
        let whole_row = match ent.representation {
            Representation::TextAnchor => Some(ent.points.iter().copied().any(pt_in_vp)),
            // One measurement, never a stroke to cut into rows priced by a chained length
            // (#1337): kept whole with its measurement when one of its strokes is visible.
            Representation::Dimension => Some(dimension_meets_masks(ent, &masks)),
            _ => None,
        };
        if let Some(shown) = whole_row {
            if shown {
                rescale_vp_entity(ent);
            }
            return shown;
        }
        if ent.points.len() == 1 {
            let pt_ok = pt_in_vp(ent.points[0]);
            if pt_ok {
                rescale_vp_entity(ent);
            }
            return pt_ok;
        } else if ent.hatch_paths.is_some() {
            return clip_filled_row(ent, &masks, inv_vp_scale);
        } else if ent.closed && ent.points.len() >= 3 {
            let shapes = clip_polygon_shapes_by_contours(&ent.points, &masks);
            let fragments = shapes.into_iter().filter_map(|shape| {
                let perimeter: f64 = shape.iter().map(|c| polyline_perimeter(c, true)).sum();
                let area = cad_kernel::geom2d::shape_net_area(&shape);
                let outer = shape.into_iter().next()?;
                Some((outer, perimeter * inv_vp_scale, area * inv_vp_scale2))
            });
            append_viewport_fragments(extra, std::mem::take(ent), fragments);
        } else {
            let paths = clip_open_polyline_by_contours(&ent.points, &masks);
            let fragments = paths.into_iter().map(|path| {
                let length = polyline_perimeter(&path, false) * inv_vp_scale;
                (path, length, 0.0)
            });
            append_viewport_fragments(extra, std::mem::take(ent), fragments);
        }
        if extra.len() == before {
            return false;
        }
        let Some(last) = extra.pop() else {
            return false;
        };
        *ent = last;
        true
    });
    if spec.before_len < ctx.entities.len() {
        viewport_rows.push(ViewportRows {
            masks: effective_vp_clips,
            rectangular: vp_clip.is_none(),
            model_to_paper: spec.model_to_paper,
            rows: spec.before_len..ctx.entities.len(),
            handle: spec.vp.common.handle.value(),
            scale: spec.vp_scale,
        });
    }
}

/// A DIMENSION is shown when one piece it draws meets a visible mask: the text middle or a
/// definition point inside it, a LINE of its graphics crossing it, or a box (a text frame,
/// an arrowhead, the extent of an arc) overlapping it. A box is tested through the hull of
/// its corners, which do not come in ring order. Testing the hull of all the points instead
/// keeps every dimension wrapped around the viewport, such as an overall dimension around a
/// detail view, though none of its strokes is drawn there (#1337). Pieces are read from
/// `dimension_piece_ends`; without consistent ends the points are one piece, whose hull
/// still never drops a dimension drawn in the viewport. A piece whose hull collapses to a
/// segment or a point meets a mask through its boundary.
fn dimension_meets_masks(ent: &SceneEntity, masks: &[&[[f64; 2]]]) -> bool {
    use geo::{ConvexHull, Intersects, Line, LineString, MultiPoint, Point, Polygon};
    let masks: Vec<Polygon> = masks
        .iter()
        .filter(|mask| mask.len() >= 3)
        .map(|mask| Polygon::new(LineString::from(mask.to_vec()), Vec::new()))
        .collect();
    let meets = |piece: &[[f64; 2]]| match piece {
        [] => false,
        [p] => masks.iter().any(|mask| mask.intersects(&Point::from(*p))),
        [a, b] => masks.iter().any(|mask| mask.intersects(&Line::new(*a, *b))),
        _ => {
            let hull = MultiPoint::from(piece.to_vec()).convex_hull();
            masks.iter().any(|mask| mask.intersects(&hull))
        }
    };
    let points = ent.points.as_slice();
    let ends = ent.dimension_piece_ends.as_deref().unwrap_or_default();
    let consistent = ends.last() == Some(&points.len())
        && ends.first().is_some_and(|&end| end > 0)
        && ends.windows(2).all(|pair| pair[0] < pair[1]);
    if !consistent {
        return meets(points);
    }
    let mut start = 0;
    ends.iter().any(|&end| {
        let piece = &points[start..end];
        start = end;
        meets(piece)
    })
}

/// Cut a filled row (a HATCH or a REGION face) to the visible part of a viewport. Every
/// description of its geometry is rebuilt from the same cut rings: `points`, the ring ends,
/// `area`, `length`, `bbox` and, for a HATCH, `hatch.boundary_loops`, which `loops` and
/// `booleanPolygons()` read (#910). `false` when nothing of the fill is visible.
#[allow(clippy::ptr_arg)]
fn clip_filled_row(ent: &mut SceneEntity, masks: &Vec<&[[f64; 2]]>, inv_vp_scale: f64) -> bool {
    let Some(paths) = ent.hatch_paths.as_deref() else {
        return false;
    };
    let filled = ent.filled_rings(paths);
    if filled.is_empty() {
        return false;
    }
    let shapes = filled.overlay_as::<i64>(masks, OverlayRule::Intersect, FillRule::NonZero);
    if shapes.is_empty() {
        return false;
    }
    ent.area = shapes_net_area_local(&shapes) * (inv_vp_scale * inv_vp_scale);
    let traits = region_area::clipped_traits(ent, &shapes);
    let rings: Vec<_> = shapes.into_iter().flatten().collect();
    ent.length = rings
        .iter()
        .map(|r| polyline_perimeter(r, true))
        .sum::<f64>()
        * inv_vp_scale;
    // The cut rings are the resolved fill: shells with their holes and the islands in them,
    // never overlapping, which even-odd parity (`Normal`) reproduces whatever style the
    // source was authored with. The packed paths and the loops that replace the uncut
    // boundary paths carry that one style, so `booleanPolygons()` does not re-solve the
    // holes of the visible fill with the authored style.
    let resolved = acadrust::entities::HatchStyleType::Normal;
    if let Some(hatch) = ent.hatch.as_deref_mut() {
        hatch.replace_with_filled_rings(&rings, resolved);
    }
    let (points, mut paths) = pack_hatch(rings, resolved);
    paths.traits = traits;
    paths.perimeter = ent.perimeter().map(|_| Err("viewport_clipped"));
    let Some(bounds) = bbox_from_points(&points) else {
        return false;
    };
    ent.points = points;
    ent.hatch_paths = Some(paths);
    ent.bbox = bounds;
    ent.curve_segments = None;
    ent.seg_curvatures = Vec::new();
    true
}

pub(super) fn push_viewport_frame_entity(ctx: &mut BuildCtx<'_>, vp: &Viewport, raw_layout: &str) {
    let h = vp.common.handle.value();
    let rect_box = [
        vp.center.x - 0.5 * vp.width,
        vp.center.y - 0.5 * vp.height,
        vp.center.x + 0.5 * vp.width,
        vp.center.y + 0.5 * vp.height,
    ];
    let (vp_aci, vp_rgb) = match vp.common.color {
        acadrust::Color::Rgb { r, g, b } => (7, Some([r, g, b])),
        acadrust::Color::ByLayer | acadrust::Color::None => ctx
            .layers
            .get(&vp.common.layer)
            .map(|ls| {
                (
                    ls.aci.clamp(1, 255) as u16,
                    ls.true_color.map(|(r, g, b)| [r, g, b]),
                )
            })
            .unwrap_or((7, None)),
        acadrust::Color::Index(idx) if idx > 0 => (u16::from(idx), None),
        _ => (7, None),
    };
    ctx.entities.push(SceneEntity {
        handle: h,
        handle_hex: format!("{h:X}"),
        etype: "VIEWPORT".to_string(),
        layer: vp.common.layer.clone(),
        aci: vp_aci,
        rgb: vp_rgb,
        space: raw_layout.to_string(),
        block_path: Arc::default(),
        bbox: rect_box,
        text: None,
        points: vec![
            [rect_box[0], rect_box[1]],
            [rect_box[2], rect_box[1]],
            [rect_box[2], rect_box[3]],
            [rect_box[0], rect_box[3]],
        ],
        length: 0.0,
        area: 0.0,
        closed: false,
        height: 0.0,
        rotation_deg: 0.0,
        ..Default::default()
    });
}

#[cfg(test)]
mod bounds_3d_tests {
    use super::*;
    use acadrust::entities::{
        hatch::{BoundaryPath, PolylineEdge},
        Hatch, Insert,
    };
    use acadrust::tables::BlockRecord;
    use acadrust::types::Vector3;

    #[test]
    fn text_at_the_origin_is_not_culled_by_a_distant_insertion_point() {
        use acadrust::entities::{Text, TextHorizontalAlignment as Align};

        let start = Vector3::new(-1000., 0., 0.);
        let mut t = Text::with_value("ABC", start).with_height(1.);
        t.horizontal_alignment = Align::Center;
        for anchor in [None, Some(Vector3::new(0., 0., 0.))] {
            t.alignment_point = anchor;
            let x = anchor.unwrap_or(start).x;
            let bounds = conservative_leaf_bounds(&EntityType::Text(Box::new(t.clone())), &Mat4::IDENTITY);
            assert!(matches!(bounds, ConservativeBounds::Finite([lo, _, hi, _]) if lo <= x && hi >= x));
            assert_eq!(crate::wcs_view::text_visual_anchor_wcs(&t), [x, 0.]);
            assert_eq!(crate::text_anchor_ocs(&t), (x, 0.));
        }
        t.horizontal_alignment = Align::Fit;
        assert_eq!(crate::text_anchor_ocs(&t), (-1000., 0.));
        assert_eq!(crate::wcs_view::text_visual_anchor_wcs(&t), [-500., 0.]);
    }

    #[test]
    fn attributes_anchored_at_an_explicit_origin_are_not_culled_1233() {
        use acadrust::entities::{
            AttributeDefinition, AttributeEntity, HorizontalAlignment as H, VerticalAlignment as V,
        };

        let start = Vector3::new(-1000., 0., 0.);
        let origin = Vector3::new(0., 0., 0.);
        let covers = |bounds: ConservativeBounds, x: f64| {
            matches!(bounds, ConservativeBounds::Finite([lo, _, hi, _]) if lo <= x && hi >= x)
        };
        for (h, v, anchor_x) in [
            (H::Center, V::Baseline, 0.),
            (H::Right, V::Baseline, 0.),
            (H::Middle, V::Middle, 0.),
            (H::Left, V::Top, 0.),
            // Left/baseline has no alignment point: it stays at the insertion point.
            (H::Left, V::Baseline, -1000.),
        ] {
            let mut att = AttributeEntity::default();
            att.value = "ABC".into();
            att.height = 1.;
            att.width_factor = 1.;
            att.horizontal_alignment = h;
            att.vertical_alignment = v;
            att.insertion_point = start;
            att.alignment_point = origin;
            assert_eq!(crate::attrib_anchor_xy(&att), (anchor_x, 0.), "{h:?}/{v:?}");
            let bounds = conservative_leaf_bounds(&EntityType::AttributeEntity(Box::new(att)), &Mat4::IDENTITY);
            assert!(covers(bounds, anchor_x), "ATTRIB {h:?}/{v:?}: {bounds:?}");
            assert!(covers(bounds, -1000.), "ATTRIB {h:?}/{v:?}: {bounds:?}");
            if h == H::Left && v == V::Baseline {
                assert!(
                    !covers(bounds, 0.),
                    "ATTRIB Left/Baseline must not stretch bounds to origin: {bounds:?}"
                );
            }

            let mut def = AttributeDefinition::new("TAG".into(), "TAG".into(), "ABC".into());
            def.height = 1.;
            def.width_factor = 1.;
            def.horizontal_alignment = h;
            def.vertical_alignment = v;
            def.insertion_point = start;
            def.alignment_point = origin;
            let bounds = conservative_leaf_bounds(&EntityType::AttributeDefinition(Box::new(def)), &Mat4::IDENTITY);
            assert!(covers(bounds, anchor_x), "ATTDEF {h:?}/{v:?}: {bounds:?}");
            if h == H::Left && v == V::Baseline {
                assert!(
                    !covers(bounds, 0.),
                    "ATTDEF Left/Baseline must not stretch bounds to origin: {bounds:?}"
                );
            }
        }

        // A non-finite alignment point (including z) never widens the box or poisons the anchor.
        for bad in [
            Vector3::new(f64::NAN, 0., 0.),
            Vector3::new(0., 0., f64::NAN),
        ] {
            let mut att = AttributeEntity::default();
            att.value = "ABC".into();
            att.height = 1.;
            att.horizontal_alignment = H::Center;
            att.insertion_point = start;
            att.alignment_point = bad;
            assert_eq!(crate::attrib_anchor_xy(&att), (-1000., 0.), "{bad:?}");
            let bounds = conservative_leaf_bounds(&EntityType::AttributeEntity(Box::new(att)), &Mat4::IDENTITY);
            assert!(covers(bounds, -1000.) && !covers(bounds, 0.), "{bad:?}: {bounds:?}");
        }
    }

    #[test]
    fn tilted_3d_insert_with_elevated_hatch_is_never_falsely_culled() {
        let mut doc = CadDocument::new();
        let mut br = BlockRecord::new("H3D");
        let bh = doc.allocate_handle();
        br.handle = bh;
        doc.block_records.add(br).unwrap();

        let mut hatch = Hatch::default();
        hatch.common.owner_handle = bh;
        hatch.elevation = 7.0;
        hatch.normal = Vector3::new(0.0, 0.0, 1.0);
        let mut path = BoundaryPath::default();
        path.edges.push(BoundaryEdge::Polyline(PolylineEdge {
            vertices: vec![
                Vector3::new(1.0, 2.0, 0.0),
                Vector3::new(5.0, 2.0, 0.0),
                Vector3::new(5.0, 7.0, 0.0),
                Vector3::new(1.0, 7.0, 0.0),
            ],
            is_closed: true,
        }));
        hatch.paths.push(path);
        doc.add_entity(EntityType::Hatch(Box::new(hatch))).unwrap();

        let mut ins = Insert::new("H3D", Vector3::new(10.0, 20.0, 30.0));
        ins.normal = Vector3::new(0.0, 0.8, 0.6);
        let ins_ent = EntityType::Insert(Box::new(ins.clone()));
        doc.add_entity(ins_ent.clone()).unwrap();

        let idx = ModelBBoxIndex::build(&doc, &HashMap::new(), "");
        let bounds = idx.entity_bounds_under(&doc, &ins_ent, &Mat4::IDENTITY, "");
        assert!(
            matches!(bounds, ConservativeBounds::Unbounded),
            "3D-extruded INSERT must stay Unbounded rather than projecting z=0 block bbox"
        );
        // Must still visit even when cropped tightly to WCS hatch range after Z elevation shifts XY
        let boxes = PaperSpaceCullBoxes::single([0.0, -100.0, 50.0, 100.0]);
        assert!(idx.should_visit_rich(
            &doc,
            &ins_ent,
            &Mat4::IDENTITY,
            "",
            &RichVisitCull {
                boxes: Some(&boxes),
                subpixel: None,
            },
        ));
    }

    /// #1371: a MINSERT shows its attached ATTRIBs in every cell, so its conservative bounds must
    /// cover every cell's copy (a viewport seeing only a far cell's ATTRIB keeps the MINSERT), and
    /// each cell's copy is culled on its own box.
    #[test]
    fn minsert_bounds_cover_every_cell_attrib_and_cull_each_copy_on_its_own() {
        let mut doc = CadDocument::new();
        let mut br = BlockRecord::new("FIX");
        let bh = doc.allocate_handle();
        br.handle = bh;
        doc.block_records.add(br).unwrap();
        let mut body = acadrust::entities::Line::from_coords(-1.0, 0.0, 0.0, 1.0, 0.0, 0.0);
        body.common.owner_handle = bh;
        doc.add_entity(EntityType::Line(body)).unwrap();

        let mut ins = Insert::new("FIX", Vector3::new(0.0, 0.0, 0.0));
        ins.column_count = 10;
        ins.column_spacing = 1000.0;
        let mut att = acadrust::entities::AttributeEntity::new("NO".to_string(), "L-01".to_string());
        att.insertion_point = Vector3::new(500.0, 0.0, 0.0);
        att.height = 2.5;
        ins.attributes.push(att);
        let ins_ent = EntityType::Insert(Box::new(ins.clone()));
        doc.add_entity(ins_ent.clone()).unwrap();
        let field_xdict = doc.allocate_handle();
        let idx = ModelBBoxIndex::build(&doc, &HashMap::new(), "");
        let visits = |bx: [f64; 4]| {
            let boxes = PaperSpaceCullBoxes::single(bx);
            let cull = RichVisitCull { boxes: Some(&boxes), subpixel: None };
            idx.should_visit_rich(&doc, &ins_ent, &Mat4::IDENTITY, "", &cull)
                && idx.should_visit_under(&doc, &ins_ent, &Mat4::IDENTITY, "", &boxes)
        };
        // Cell 9 shows its ATTRIB at x = 9500, beyond every cell body (x <= 9001).
        let at_cell9 = [9490.0, -5.0, 9560.0, 5.0];
        assert!(visits(at_cell9), "the far cell's ATTRIB keeps the MINSERT in the viewport");
        assert!(visits([4490.0, -5.0, 4560.0, 5.0]), "an inner cell's ATTRIB keeps it too");
        assert!(!visits([20_000.0, -5.0, 20_100.0, 5.0]), "a box past every copy still culls");
        assert!(!visits([9490.0, 500.0, 9560.0, 600.0]), "a box beside the row still culls");

        let boxes = PaperSpaceCullBoxes::single(at_cell9);
        let cell = |c: u16| Mat4::IDENTITY.minsert_cell_attrib_matrix(&ins, 0, c);
        assert!(idx.should_visit_attribs_under(&ins, &cell(9), &boxes), "cell 9 copy is in the box");
        assert!(!idx.should_visit_attribs_under(&ins, &cell(0), &boxes), "cell 0 copy is far away");
        assert!(!idx.should_visit_attribs_under(&ins, &cell(8), &boxes), "cell 8 copy is far away");

        let mut hidden = ins.clone();
        hidden.attributes[0].flags.invisible = true;
        assert!(
            !idx.should_visit_attribs_under(&hidden, &cell(9), &boxes),
            "a cell with only hidden ATTRIBs shows nothing to keep"
        );
        let mut field = ins.clone();
        field.attributes[0].common.xdictionary_handle = Some(field_xdict);
        assert!(
            idx.should_visit_attribs_under(&field, &cell(0), &boxes),
            "a FIELD ATTRIB of unknown length is never culled"
        );

        // $ATTMODE decides which copies exist (#1482): ON (2) draws the flagged-invisible ATTRIB
        // in every cell and OFF (0) draws none, so the bounds follow it rather than the flag.
        let hidden_ent = EntityType::Insert(Box::new(hidden.clone()));
        for (mode, shown) in [(0_i16, false), (1, false), (2, true)] {
            doc.header.attribute_visibility = mode;
            let idx = ModelBBoxIndex::build(&doc, &HashMap::new(), "");
            assert_eq!(
                idx.should_visit_attribs_under(&hidden, &cell(9), &boxes),
                shown,
                "ATTMODE={mode}: cell 9 copy of a flagged-invisible ATTRIB"
            );
            assert_eq!(
                idx.should_visit_under(&doc, &hidden_ent, &Mat4::IDENTITY, "", &boxes),
                shown,
                "ATTMODE={mode}: MINSERT bounds over every cell's flagged-invisible ATTRIB"
            );
        }
        doc.header.attribute_visibility = 0;
        let off = ModelBBoxIndex::build(&doc, &HashMap::new(), "");
        assert!(
            !off.should_visit_attribs_under(&ins, &cell(9), &boxes),
            "ATTMODE=0 draws no copy even of a visible ATTRIB"
        );
    }

    /// Paper-space viewport culling keeps a nested insert on an off layer whose children sit on
    /// visible layers (#1452), while a frozen layer still hides the whole reference.
    #[test]
    fn viewport_cull_keeps_visible_children_of_inserts_on_off_layers_1452() {
        use acadrust::entities::Line;
        use acadrust::tables::Layer;
        for frozen in [false, true] {
            let mut doc = CadDocument::new();
            for name in ["ON", "INNER"] {
                let mut layer = Layer::new(name);
                layer.flags.off = name == "INNER" && !frozen;
                layer.flags.frozen = name == "INNER" && frozen;
                doc.layers.add(layer).expect("add layer");
            }
            let mut line = Line::from_coords(0.0, 0.0, 0.0, 900.0, 300.0, 0.0);
            line.common.layer = "ON".to_owned();
            let mut mark = BlockRecord::new("MARK");
            mark.entity_handles.push(doc.add_entity(EntityType::Line(line)).expect("add line"));
            doc.block_records.add(mark).expect("add MARK");
            let mut inner = Insert::new("MARK", Vector3::new(2000.0, 0.0, 0.0));
            inner.common.layer = "INNER".to_owned();
            let mut parent = BlockRecord::new("PARENT");
            parent.entity_handles.push(doc.add_entity(EntityType::Insert(Box::new(inner))).expect("add insert"));
            doc.block_records.add(parent).expect("add PARENT");
            let mut top = Insert::new("PARENT", Vector3::new(0.0, 0.0, 0.0));
            top.common.layer = "ON".to_owned();
            let top = EntityType::Insert(Box::new(top));

            let layer_states = cad_kernel::expander::build_layer_states(&doc);
            let idx = ModelBBoxIndex::build(&doc, &layer_states, "");
            let label = format!("frozen={frozen}");
            let parent_bounds = idx.block_info("PARENT").map(|info| info.0);
            if frozen {
                assert!(matches!(parent_bounds, Some(ConservativeBounds::Empty)), "{label}");
            } else {
                assert!(
                    matches!(parent_bounds, Some(ConservativeBounds::Finite([x0, y0, x1, y1]))
                        if x0 <= 2000.0 && y0 <= 0.0 && x1 >= 2900.0 && y1 >= 300.0),
                    "{label}: {parent_bounds:?}"
                );
            }
            let visit = |cull: &PaperSpaceCullBoxes| {
                idx.should_visit_under(&doc, &top, &Mat4::IDENTITY, "", cull)
            };
            // A viewport over the grandchild line only, and one away from the whole reference.
            let over_line = PaperSpaceCullBoxes::single([2500.0, 100.0, 2600.0, 200.0]);
            let elsewhere = PaperSpaceCullBoxes::single([-500.0, -500.0, -100.0, -100.0]);
            assert_eq!(visit(&over_line), !frozen, "{label}");
            assert!(!visit(&elsewhere), "{label}");
        }
    }

    #[test]
    fn wide_polyline2d_default_width_expands_conservative_bounds_for_visit() {
        let mut doc = CadDocument::new();
        let mut poly = acadrust::entities::Polyline2D::new();
        poly.start_width = 12.0;
        poly.end_width = 12.0;
        poly.vertices.push(acadrust::entities::Vertex2D::new(
            acadrust::types::Vector3::new(0.0, 0.0, 0.0),
        ));
        poly.vertices.push(acadrust::entities::Vertex2D::new(
            acadrust::types::Vector3::new(10.0, 0.0, 0.0),
        ));
        let ent = EntityType::Polyline2D(Box::new(poly));
        doc.add_entity(ent.clone()).unwrap();

        let idx = ModelBBoxIndex::build(&doc, &HashMap::new(), "");
        // Half-width is 6.0 vertically around y=0; viewport box [0, 5.5, 10, 15] intersects
        // the wide filled stroke even though the centerline is outside y=5.5..15.
        let boxes = PaperSpaceCullBoxes::single([0.0, 5.5, 10.0, 15.0]);
        assert!(idx.should_visit_rich(
            &doc,
            &ent,
            &Mat4::IDENTITY,
            "",
            &RichVisitCull {
                boxes: Some(&boxes),
                subpixel: None,
            },
        ));
    }
}

#[cfg(test)]
mod dimension_viewport_tests {
    use super::{dimension_meets_masks, SceneEntity};

    type Pt = [f64; 2];

    const VP: [Pt; 4] = [[0., 0.], [10., 0.], [10., 10.], [0., 10.]];

    /// A DIMENSION row drawn as `pieces`, laid out as `dimension_bbox_points_2d` lays them.
    fn dim(pieces: &[&[Pt]]) -> SceneEntity {
        let mut points = Vec::new();
        let mut ends = Vec::new();
        for piece in pieces {
            points.extend_from_slice(piece);
            ends.push(points.len());
        }
        SceneEntity { points, dimension_piece_ends: Some(ends.into()), ..Default::default() }
    }

    fn meets_in(pieces: &[&[Pt]], masks: &[&[Pt]]) -> bool {
        dimension_meets_masks(&dim(pieces), masks)
    }

    fn meets(pieces: &[&[Pt]]) -> bool {
        meets_in(pieces, &[&VP[..]])
    }

    /// A linear dimension from (-100, -20) to (110, -20) with its dimension line at y = 60,
    /// drawn as a U around the viewport: text middle, definition points, both extension
    /// lines, the dimension line, two arrowhead boxes and the text frame.
    fn u_around_the_viewport() -> Vec<Vec<Pt>> {
        vec![
            vec![[5., 63.]],
            vec![[-100., -20.]],
            vec![[110., -20.]],
            vec![[110., 60.]],
            vec![[-100., -18.], [-100., 62.]],
            vec![[110., -18.], [110., 62.]],
            vec![[-100., 60.], [110., 60.]],
            vec![[-100., 59.], [-96., 61.], [-100., 61.], [-96., 59.]],
            vec![[106., 59.], [110., 61.], [106., 61.], [110., 59.]],
            vec![[0., 61.], [10., 61.], [10., 65.], [0., 65.]],
        ]
    }

    #[test]
    fn a_dimension_cut_by_the_viewport_edge_is_shown() {
        // The text middle is inside, the rest is outside.
        assert!(meets(&[&[[5., 5.]], &[[15., 5.]], &[[20., 8.]]]));
        // Touching the frame counts, as it does for a text anchor.
        assert!(meets(&[&[[10., 5.]], &[[20., 5.]]]));
        // A dimension line entering the viewport from outside.
        assert!(meets(&[&[[20., 9.]], &[[5., 5.], [20., 5.]]]));
    }

    #[test]
    fn a_stroke_crossing_the_viewport_without_a_point_inside_is_shown() {
        // The extension lines and the text are outside, the dimension line crosses.
        assert!(meets(&[&[[-20., 4.], [-20., 6.]], &[[30., 4.], [30., 6.]], &[[-20., 5.], [30., 5.]]]));
        // A box (arrowhead, text frame) overlapping the viewport, corners out of ring order.
        assert!(meets(&[&[[8., 12.], [12., 8.], [8., 8.], [12., 12.]]]));
        // A box holding the whole viewport is drawn over it.
        assert!(meets(&[&[[-5., -5.], [15., -5.], [15., 15.], [-5., 15.]]]));
    }

    #[test]
    fn a_viewport_inside_the_u_of_a_dimension_touching_no_stroke_drops_it() {
        let pieces = u_around_the_viewport();
        let pieces: Vec<&[Pt]> = pieces.iter().map(Vec::as_slice).collect();
        assert!(!meets(&pieces));
        // The hull of all the points holds the viewport: the rule this replaces kept it.
        let flat = SceneEntity { points: pieces.concat(), ..Default::default() };
        assert!(dimension_meets_masks(&flat, &[&VP[..]]));
        // Moving the viewport onto the dimension line shows it again.
        let on_line: [Pt; 4] = [[0., 55.], [10., 55.], [10., 65.], [0., 65.]];
        assert!(meets_in(&pieces, &[&on_line[..]]));
        // Onto one extension line only.
        let on_ext: [Pt; 4] = [[-105., 10.], [-95., 10.], [-95., 20.], [-105., 20.]];
        assert!(meets_in(&pieces, &[&on_ext[..]]));
    }

    #[test]
    fn a_stroke_in_the_notch_of_a_clip_polygon_is_dropped() {
        let l_shape: [Pt; 6] = [[0., 0.], [10., 0.], [10., 4.], [4., 4.], [4., 10.], [0., 10.]];
        assert!(!meets_in(&[&[[6., 6.], [9., 9.]], &[[7., 7.]]], &[&l_shape[..]]));
        assert!(meets_in(&[&[[2., 6.], [9., 6.]]], &[&l_shape[..]]));
    }

    #[test]
    fn a_dimension_drawn_nowhere_in_the_viewport_is_dropped() {
        assert!(!meets(&[&[[11., 0.], [20., 0.], [20., 10.], [11., 10.]]]));
        // The bounding box of the segment overlaps the frame, the segment passes the corner.
        assert!(!meets(&[&[[-5., 3.], [3., -5.]]]));
        assert!(!meets(&[&[[-5., 3.], [3., -5.], [-4., -4.]]]));
        assert!(!meets(&[&[[-1., 5.]], &[[-1e-9, 10.]]]));
        assert!(!meets(&[]));
        assert!(!meets_in(&[&[[5., 5.]]], &[]));
        // A degenerate mask is not a visible region.
        assert!(!meets_in(&[&[[5., 5.]]], &[&VP[..2]]));
    }

    #[test]
    fn ends_that_do_not_cover_the_points_fall_back_to_the_hull() {
        let pieces = u_around_the_viewport();
        let points = pieces.concat();
        for ends in [vec![2], vec![0, points.len()], vec![5, 5, points.len()], vec![points.len() + 1]] {
            let ent = SceneEntity {
                points: points.clone(),
                dimension_piece_ends: Some(ends.clone().into()),
                ..Default::default()
            };
            assert!(dimension_meets_masks(&ent, &[&VP[..]]), "{ends:?}");
        }
    }
}

#[cfg(test)]
mod instance_rotation_tests {
    use super::*;

    /// Raw linear part, keeping the caller's signed zeros exactly.
    fn mat(a: f64, b: f64, c: f64, d: f64) -> SceneMat2D {
        SceneMat2D { a, b, c, d, tx: 0.0, ty: 0.0 }
    }

    fn replay(sx: f64, sy: f64, theta_deg: f64) -> SceneMat2D {
        let (s, c) = theta_deg.to_radians().sin_cos();
        mat(sx * c, -sy * s, sx * s, sy * c)
    }

    fn assert_positive_zero(v: f64, label: &str) {
        assert!(v == 0.0 && v.is_sign_positive(), "{label}: expected +0.0, got {v:?}");
    }

    #[test]
    fn mirrored_unrotated_insert_exports_positive_zero_for_either_signed_zero() {
        // `-c` of `c == +0.0` is `-0.0`, and `atan2(-0.0, +x)` is `-0.0`.
        for c in [0.0, -0.0] {
            let (sx, sy, rot) = instance_scale_rotation(&mat(-2.0, 0.0, c, 3.0));
            assert_eq!((sx, sy), (-2.0, 3.0));
            assert_positive_zero(rot, &format!("mirrored c={c:?}"));
        }
        let (_, _, rot) = instance_scale_rotation(&mat(2.0, 0.0, -0.0, 3.0));
        assert_positive_zero(rot, "plain c=-0.0");
    }

    #[test]
    fn half_turn_on_a_signed_zero_is_plus_180_not_minus_180() {
        // Plain: atan2(-0.0, -x) = -pi. Mirrored: -c of +0.0 lands on the same branch.
        for m in [mat(-2.0, 0.0, -0.0, -3.0), mat(2.0, 0.0, 0.0, -3.0)] {
            let (_, _, rot) = instance_scale_rotation(&m);
            assert_eq!(rot.to_bits(), 180.0_f64.to_bits(), "{m:?}");
        }
    }

    #[test]
    fn negative_angles_keep_their_sign_and_are_not_wrapped_to_360() {
        let (sx, sy, rot) = instance_scale_rotation(&mat(0.0, 3.0, -2.0, 0.0));
        assert_eq!((sx, sy, rot), (2.0, 3.0, -90.0));
    }

    #[test]
    fn decomposition_replays_the_original_basis_for_signed_scales() {
        for (sx, sy, theta) in [
            (-2.0, 3.0, 0.0),
            (2.0, -3.0, 30.0),
            (-2.0, -3.0, 45.0),
            (2.0, 3.0, 90.0),
            (-2.0, 3.0, 180.0),
            (-2.0, 3.0, -120.0),
        ] {
            let m = replay(sx, sy, theta);
            let (gx, gy, rot) = instance_scale_rotation(&m);
            assert!(rot > -180.0 && rot <= 180.0, "{rot}");
            let got = replay(gx, gy, rot);
            for (g, w) in [(got.a, m.a), (got.b, m.b), (got.c, m.c), (got.d, m.d)] {
                assert!((g - w).abs() < 1e-12, "({sx}, {sy}, {theta}): {got:?} != {m:?}");
            }
        }
    }
}
