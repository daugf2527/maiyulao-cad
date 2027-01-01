//! Native chunked `CadDocument` builder and zero-R-Tree bounding-box scanner.
//!
//! Eliminates internal JS-array / JSON DOM accumulation when scripts create large drawings:
//! non-deferred entities (`line`, `circle`, `arc`, `polyline`, `text`, `mtext`, `point`,
//! `ellipse`, `spline`, `hatch`, `wipeout`, `table`, `multileader`, `attdef`, and static
//! `insert` referencing already-defined blocks) are parsed and inserted directly into
//! `acadrust::CadDocument`, while `dimension`, `leader`, unresolved `insert`, and
//! `id`/`snaps`/`chain`-bearing entities stay deferred until `save()` so global
//! `dimension_height` inference remains order-independent.

use super::{
    batch::Batch,
    dimensions, document, entities,
    entities::{block_record, point, valid_name},
    layouts, properties,
    schema::{Block, Item, LayerSpec, LineTypeSpec, Shape, Sheet, Style, TextStyleSpec},
    settings,
};
use acadrust::objects::ObjectType;
use acadrust::{CadDocument, Color, EntityType, Handle, Layer};
use cad_scene_ir::decode_ctx::DocDecodeCtx;
use cad_scene_ir::geometry_core::{
    attribute_corners_2d, dimension_bounds_2d, leaf_entity_bbox_mat4_scaled, TextSource,
};
use cad_scene_ir::scene_ir::{build_xclip_index, ActiveClip, XClipIndex, XClipPoly};
use cad_scene_ir::transform::Mat4;
use crate::CadError;
use serde::Deserialize;
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

pub(crate) const HARD_MAX_DRAWING_ENTITIES: usize = 500_000;
pub(crate) const DEFAULT_GEOM_BUDGET: usize = 1_500_000;
pub(crate) const HARD_MAX_GEOM_BUDGET: usize = 5_000_000;
const MAX_OBSTACLES: usize = 50_000;
const MAX_RETURN_ENTITIES: usize = 10_000;
const MAX_SAMPLE_HANDLES: usize = 32;

/// Validate caller-supplied entity and geometry-expansion ceilings.
pub(crate) fn parse_drawing_limits(
    max_entities: Option<usize>,
    max_geometry_budget: Option<usize>,
) -> Result<(usize, usize), String> {
    let ent_cap = max_entities.unwrap_or(super::MAX_DRAWING_ENTITIES);
    if ent_cap == 0 || ent_cap > HARD_MAX_DRAWING_ENTITIES {
        return Err(format!(
            "max_entities must be within 1..={HARD_MAX_DRAWING_ENTITIES} (got {ent_cap})"
        ));
    }
    let default_budget = if ent_cap > super::MAX_DRAWING_ENTITIES {
        ent_cap.saturating_mul(10).clamp(DEFAULT_GEOM_BUDGET, HARD_MAX_GEOM_BUDGET)
    } else {
        DEFAULT_GEOM_BUDGET
    };
    let budget = max_geometry_budget.unwrap_or(default_budget);
    if budget == 0 || budget > HARD_MAX_GEOM_BUDGET {
        return Err(format!(
            "max_geometry_budget must be within 1..={HARD_MAX_GEOM_BUDGET} (got {budget})"
        ));
    }
    Ok((ent_cap, budget))
}

fn union_bbox(acc: &mut Option<[f64; 4]>, b: (f64, f64, f64, f64)) {
    if !b.0.is_finite() || !b.1.is_finite() || !b.2.is_finite() || !b.3.is_finite() {
        return;
    }
    let bounds = [b.0, b.1, b.2, b.3];
    *acc = Some(acc.map_or(bounds, |a| cad_kernel::geom2d::union_box(a, bounds)));
}

/// The scene walker's default ceiling: a drawing it accepts should not be refused here.
const EXTENTS_MAX_EXPANDED: usize = cad_kernel::expander::DEFAULT_MAX_EXPANDED_ENTITIES;
const EXTENTS_MAX_MEMO_ENTRIES: usize = 50_000;

/// A subtree cut at a cycle or the depth limit, by what the cut depends on: the layer-0 variant,
/// the nesting depth of the reference, the blocks being walked above it (sorted) and its block.
type PrunedExtentKey = (usize, usize, Vec<String>, String);

#[derive(Clone, Copy, Default)]
struct BlockExtent {
    bbox: Option<[f64; 4]>,
    visited: usize,
    max_subdepth: usize,
    any_entity: bool,
    any_non_point: bool,
    /// A reference in the subtree was skipped at a cycle or the depth limit. What is skipped
    /// depends on the references above the subtree, so the extent is never shared through the memo.
    pruned: bool,
}

struct ExtentsCtx<'a> {
    doc: &'a CadDocument,
    decode: &'a DocDecodeCtx,
    layer_states: Option<&'a HashMap<String, cad_kernel::expander::LayerState>>,
    stack: Vec<String>,
    /// Whether layer "0" content of the block being walked is hidden: it takes the layer of
    /// the enclosing insert, which may be off.
    zero_hidden: bool,
    /// Block extents by lowercase name, one map for each value of `zero_hidden`.
    memo: [HashMap<String, BlockExtent>; 2],
    /// Extents of subtrees cut at a cycle or the depth limit, which only hold where the same
    /// blocks are being walked at the same depth.
    pruned_memo: HashMap<PrunedExtentKey, BlockExtent>,
    /// Entities walked for the current reference, cached subtrees counted once. Skipping makes
    /// subtrees depend on where they are placed, so it bounds the real work by this, as the
    /// scene walker bounds its block visits, and not only by the expanded entities in `visited`.
    walked: usize,
    max_walked: usize,
    /// XCLIP boundaries by insert; empty unless only visible geometry counts.
    clip_index: XClipIndex,
    /// Boundaries of the clipped inserts being walked, in the coordinates of the walk.
    clips: Vec<ActiveClip>,
    /// Skip a nested reference that would recurse into itself or past the depth limit and keep
    /// its siblings, as the scene walker draws it. Extents of a whole drawing still fail.
    skip_unexpandable: bool,
}

impl<'a> ExtentsCtx<'a> {
    fn new(
        doc: &'a CadDocument,
        decode: &'a DocDecodeCtx,
        layer_states: Option<&'a HashMap<String, cad_kernel::expander::LayerState>>,
    ) -> Self {
        let clipped = layer_states.is_some()
            && doc.objects.values().any(|o| matches!(o, ObjectType::SpatialFilter(_)));
        Self {
            doc,
            decode,
            layer_states,
            stack: Vec::new(),
            zero_hidden: false,
            memo: Default::default(),
            pruned_memo: HashMap::new(),
            walked: 0,
            max_walked: EXTENTS_MAX_EXPANDED,
            clip_index: if clipped { build_xclip_index(doc) } else { XClipIndex::default() },
            clips: Vec::new(),
            skip_unexpandable: false,
        }
    }

    /// Add the boundary of an insert whose block is placed by `world`.
    fn push_clip(&mut self, clip: Option<&XClipPoly>, world: &Mat4) {
        if let Some(clip) = clip {
            let ring = clip.placed(|x, y| world.apply_xy(x, y));
            self.clips.push(ActiveClip::new(ring, clip.inverted));
        }
    }
}

/// How the layer of an object affects it, as `(blocks_container, hides_leaf)`: a frozen layer
/// hides an insert with everything in it, a layer that is off only what is drawn on it.
fn layer_effect_for_extents(raw_ly: &str, ctx: &ExtentsCtx<'_>, depth: usize) -> (bool, bool) {
    let Some(layer_states) = ctx.layer_states else {
        return (false, false);
    };
    if depth > 0 && (raw_ly.is_empty() || raw_ly == "0") {
        // An insert on a frozen layer is never expanded, so nothing inherits one.
        return (false, ctx.zero_hidden);
    }
    let key = if raw_ly.is_empty() { "0" } else { raw_ly }.to_ascii_lowercase();
    layer_states.get(&key).map_or((false, false), |ls| {
        (cad_kernel::expander::layer_blocks_container(ls), !ls.visible)
    })
}

fn merge_block_extent(dst: &mut BlockExtent, src: BlockExtent, world: &Mat4) {
    dst.pruned |= src.pruned;
    dst.any_entity |= src.any_entity;
    dst.any_non_point |= src.any_non_point;
    if let Some(bbox) = src.bbox {
        let [x0, y0, x1, y1] = placed_box(bbox, world);
        union_bbox(&mut dst.bbox, (x0, y0, x1, y1));
    }
}

/// The box around `bbox` after it is placed by `world`.
fn placed_box([x0, y0, x1, y1]: [f64; 4], world: &Mat4) -> [f64; 4] {
    placed_corners_box([(x0, y0), (x1, y0), (x1, y1), (x0, y1)], world)
}

/// The box around four corners after they are placed by `world`.
fn placed_corners_box(corners: [(f64, f64); 4], world: &Mat4) -> [f64; 4] {
    let corners = corners.map(|(x, y)| world.apply_xy(x, y));
    let mut b = [corners[0].0, corners[0].1, corners[0].0, corners[0].1];
    for (x, y) in &corners[1..] {
        b[0] = b[0].min(*x);
        b[1] = b[1].min(*y);
        b[2] = b[2].max(*x);
        b[3] = b[3].max(*y);
    }
    b
}

fn get_or_compute_block_extent(
    br: &acadrust::tables::BlockRecord,
    b_low: &str,
    ctx: &mut ExtentsCtx<'_>,
    depth: usize,
) -> Result<BlockExtent, String> {
    let variant = usize::from(ctx.zero_hidden);
    if let Some(&cached) = ctx.memo[variant].get(b_low) {
        // A cached subtree is whole, so it reaches as deep below every placement. When skipping,
        // one that would pass the depth limit from here is walked again to cut only what is past it.
        if !ctx.skip_unexpandable || !exceeds_block_depth(depth, &cached) {
            return Ok(cached);
        }
    }
    // Only skipping cuts a subtree, and a cut one is the same wherever the same blocks are being
    // walked at the same depth, since that decides each cut. Sharing it keeps a block reached
    // again and again under a cycle from being walked once per path to it.
    let pruned_key = ctx.skip_unexpandable.then(|| {
        let mut walking = ctx.stack.clone();
        walking.sort_unstable();
        walking.dedup();
        (variant, depth, walking, b_low.to_owned())
    });
    if let Some(&cached) = pruned_key.as_ref().and_then(|key| ctx.pruned_memo.get(key)) {
        return Ok(cached);
    }
    let mut local = BlockExtent::default();
    ctx.stack.push(b_low.to_owned());
    // The extent is shared by every insert of the block, so no outer boundary applies to it.
    let outer_clips = std::mem::take(&mut ctx.clips);
    let res = walk_extents_recursive(&br.entity_handles, &Mat4::IDENTITY, ctx, &mut local, depth + 1);
    ctx.clips = outer_clips;
    ctx.stack.pop();
    res?;
    if !local.pruned {
        if ctx.memo[variant].len() < EXTENTS_MAX_MEMO_ENTRIES {
            ctx.memo[variant].insert(b_low.to_owned(), local);
        }
    } else if let Some(key) = pruned_key {
        if ctx.pruned_memo.len() < EXTENTS_MAX_MEMO_ENTRIES {
            ctx.pruned_memo.insert(key, local);
        }
    }
    Ok(local)
}

/// Whether placing a block whose extent is `local` at nesting `depth` enters a reference past
/// the depth limit.
fn exceeds_block_depth(depth: usize, local: &BlockExtent) -> bool {
    depth.saturating_add(1).saturating_add(local.max_subdepth) > cad_kernel::MAX_BLOCK_DEPTH
}

fn expand_insert_extents(
    ins: &acadrust::entities::Insert,
    world: &Mat4,
    ctx: &mut ExtentsCtx<'_>,
    acc: &mut BlockExtent,
    depth: usize,
) -> Result<(), String> {
    match cad_kernel::check_block_expand(depth, &ins.block_name, &ctx.stack) {
        cad_kernel::BlockExpandGuard::Allow => {}
        cad_kernel::BlockExpandGuard::EmptyName => return Ok(()),
        cad_kernel::BlockExpandGuard::DepthExceeded
        | cad_kernel::BlockExpandGuard::CycleDetected => {
            if ctx.skip_unexpandable {
                acc.pruned = true;
                return Ok(());
            }
            return Err("nested block exceeds geometry budget or depth".into());
        }
    }
    let Some(br) = cad_kernel::resolve_insert_block(ctx.doc, ins) else {
        return Ok(());
    };
    if crate::fidelity_ext::is_xref_block(br) {
        return Ok(());
    }
    const EXTENTS_GRID_LIMIT: u16 = 256;
    let (rows, cols, _) = cad_kernel::minsert_grid_dims(ins, EXTENTS_GRID_LIMIT);
    let cell_count = usize::from(rows).saturating_mul(usize::from(cols));
    let sample_m = world.child_insert_matrix(ins, br.base_point, 0, 0, None);
    let b_low = ins.block_name.to_ascii_lowercase();
    let clip = ctx.clip_index.get(ins).cloned();
    let outer_clips = ctx.clips.len();
    if !sample_m.projects_z() {
        let local = get_or_compute_block_extent(br, &b_low, ctx, depth)?;
        if exceeds_block_depth(depth, &local) {
            return Err("nested block exceeds geometry budget or depth".into());
        }
        acc.pruned |= local.pruned;
        acc.max_subdepth = acc.max_subdepth.max(local.max_subdepth.saturating_add(1));
        acc.visited = acc.visited.saturating_add(local.visited.saturating_mul(cell_count));
        if acc.visited > EXTENTS_MAX_EXPANDED {
            return Err(format!("extents walk exceeded {EXTENTS_MAX_EXPANDED} expanded entities"));
        }
        // A repeated empty or hidden subtree has nothing to project.
        if !local.any_entity {
            return Ok(());
        }
        // Only axis-preserving transforms keep the extrema of a local box.
        // Otherwise its empty corners can extend beyond all the placed geometry.
        let axis_aligned = (sample_m.0[1] == 0.0 && sample_m.0[4] == 0.0)
            || (sample_m.0[0] == 0.0 && sample_m.0[5] == 0.0);
        let mut merge_cell = |matrix: &Mat4| -> Result<(), crate::CadError> {
            ctx.clips.truncate(outer_clips);
            ctx.push_clip(clip.as_ref(), matrix);
            let cut = match local.bbox.map(|b| placed_box(b, matrix)) {
                Some(b) if !ctx.clips.iter().all(|c| c.passes_box(b)) => return Ok(()),
                Some(b) => !ctx.clips.iter().all(|c| c.contains_box(b)),
                None => false,
            };
            if cut || !axis_aligned {
                let mut projected = BlockExtent::default();
                ctx.stack.push(b_low.clone());
                let res = walk_extents_recursive(&br.entity_handles, matrix, ctx, &mut projected, depth + 1);
                ctx.stack.pop();
                res?;
                merge_block_extent(acc, projected, &Mat4::IDENTITY);
            } else {
                merge_block_extent(acc, local, matrix);
            }
            Ok(())
        };
        // The outermost cells bound a grid, unless an outer boundary cuts some of them away.
        let res = if cell_count == 1 {
            merge_cell(&sample_m)
        } else {
            let expand = if outer_clips == 0 {
                cad_kernel::expand_insert_corner_cells_se3
            } else {
                cad_kernel::expand_insert_cells_se3
            };
            let (cells, _) = expand(ins, br.base_point, None, EXTENTS_GRID_LIMIT);
            cells.iter().try_for_each(|cell| merge_cell(&world.mul(&cell.mat4)))
        };
        ctx.clips.truncate(outer_clips);
        return Ok(res?);
    }
    ctx.stack.push(b_low);
    let res = (|| -> Result<(), String> {
        for r in 0..rows {
            for c in 0..cols {
                if acc.visited > EXTENTS_MAX_EXPANDED {
                    return Err(format!("extents walk exceeded {EXTENTS_MAX_EXPANDED} expanded entities"));
                }
                let child_m = world.child_insert_matrix(ins, br.base_point, r, c, None);
                ctx.clips.truncate(outer_clips);
                ctx.push_clip(clip.as_ref(), &child_m);
                walk_extents_recursive(&br.entity_handles, &child_m, ctx, acc, depth + 1)?;
            }
        }
        Ok(())
    })();
    ctx.clips.truncate(outer_clips);
    ctx.stack.pop();
    res
}

fn leaf_extent(
    doc: &CadDocument,
    ent: &EntityType,
    world: &Mat4,
    is_identity: bool,
    decode: &DocDecodeCtx,
) -> Result<Option<(f64, f64, f64, f64)>, CadError> {
    match ent {
        EntityType::Dimension(d) => dimension_bounds_2d(doc, ent, d, |x, y| world.apply_xy(x, y)),
        _ => leaf_entity_bbox_mat4_scaled(ent, world, is_identity, TextSource { doc, decode }, 1.0),
    }
}

/// The part of a leaf's extent inside every active clip, cut the way inspect cuts it.
fn clipped_leaf_extent(
    ent: &EntityType,
    world: &Mat4,
    is_identity: bool,
    ctx: &ExtentsCtx<'_>,
) -> Result<Option<(f64, f64, f64, f64)>, CadError> {
    let Some(bounds) = leaf_extent(ctx.doc, ent, world, is_identity, ctx.decode)? else {
        return Ok(None);
    };
    Ok(match ent {
        EntityType::Line(l) if !ctx.clips.is_empty() => {
            let [p0, p1] = [l.start, l.end].map(|p| world.apply_xyz_xy(p.x, p.y, p.z));
            ActiveClip::clip_segments_bbox(&ctx.clips, p0, p1)
        }
        _ => ctx.clips.iter().try_fold(bounds, |b, clip| clip.clamp_box(b)),
    })
}

/// Add the attributes of `ins`. They are stored in the coordinates around the block reference,
/// so its own placement and its own XCLIP do not apply to them.
fn add_attribute_extents(
    ins: &acadrust::entities::Insert,
    world: &Mat4,
    ctx: &ExtentsCtx<'_>,
    acc: &mut BlockExtent,
    depth: usize,
) {
    for att in &ins.attributes {
        let hidden = !cad_kernel::attrib_display_visible(att, ctx.doc.header.attribute_visibility);
        if hidden || layer_effect_for_extents(&att.common.layer, ctx, depth + 1).1 {
            continue;
        }
        let source = TextSource { doc: ctx.doc, decode: ctx.decode };
        let Some(corners) = attribute_corners_2d(att, source) else {
            continue;
        };
        acc.any_entity = true;
        acc.any_non_point = true;
        let [x0, y0, x1, y1] = placed_corners_box(corners, world);
        let clipped = ctx.clips.iter().try_fold((x0, y0, x1, y1), |b, clip| clip.clamp_box(b));
        if let Some(b) = clipped {
            union_bbox(&mut acc.bbox, b);
        }
    }
}

fn visit_extent_entity(
    ent: &EntityType,
    world: &Mat4,
    ctx: &mut ExtentsCtx<'_>,
    acc: &mut BlockExtent,
    depth: usize,
) -> Result<(), String> {
    if ctx.layer_states.is_some() && ent.common().invisible {
        return Ok(());
    }
    let (blocks_container, hides_leaf) = layer_effect_for_extents(&ent.common().layer, ctx, depth);
    if let Some(ins) = cad_kernel::as_insert(ent) {
        if blocks_container {
            return Ok(());
        }
        let outer = std::mem::replace(&mut ctx.zero_hidden, hides_leaf);
        let res = expand_insert_extents(ins, world, ctx, acc, depth);
        add_attribute_extents(ins, world, ctx, acc, depth);
        ctx.zero_hidden = outer;
        return res;
    }
    if hides_leaf {
        return Ok(());
    }
    if cad_scene_ir::text_decode::entity_has_invalid_coords(ent) {
        return Err("incomplete or invalid Model geometry".into());
    }
    let is_identity = depth == 0 || is_planar_identity(world);
    acc.visited = acc.visited.saturating_add(1);
    acc.any_entity = true;
    if !matches!(ent, EntityType::Point(_)) {
        acc.any_non_point = true;
    }
    if let EntityType::AttributeDefinition(def) = ent {
        // A cached block also uses the identity matrix. Only depth distinguishes
        // its empty constant defaults and variable templates from standalone tags.
        if depth > 0 && cad_scene_ir::scene_ir::attdef_instance_value(def).is_none() {
            return Ok(());
        }
    }
    if let Some(b) = clipped_leaf_extent(ent, world, is_identity, ctx).map_err(|e| e.to_string())? {
        union_bbox(&mut acc.bbox, b);
    }
    Ok(())
}

fn walk_extents_recursive(
    handles: &[Handle],
    world: &Mat4,
    ctx: &mut ExtentsCtx<'_>,
    acc: &mut BlockExtent,
    depth: usize,
) -> Result<(), String> {
    for &h in handles {
        if acc.visited % 2048 == 0 {
            crate::cache_version::check_cancelled()?;
        }
        ctx.walked = ctx.walked.saturating_add(1);
        if ctx.skip_unexpandable && ctx.walked > ctx.max_walked {
            return Err(format!("extents walk exceeded {} walked entities", ctx.max_walked));
        }
        let Some(ent) = ctx.doc.get_entity(h) else {
            continue;
        };
        visit_extent_entity(ent, world, ctx, acc, depth)?;
    }
    Ok(())
}

fn is_planar_identity(m: &Mat4) -> bool {
    m.0 == Mat4::IDENTITY.0
}

/// Compute Model-Space extents directly from `CadDocument` without allocating a
/// `NormalizedScene`, running text stitching, or building R-Trees.
pub(crate) fn fast_model_extents(doc: &CadDocument) -> Result<[f64; 4], String> {
    let Some(ms) = doc.block_records.get("*Model_Space") else {
        return Err("missing *Model_Space block".into());
    };
    let decode = DocDecodeCtx::from_doc(doc, None);
    let t0 = std::time::Instant::now();
    let mut ctx = ExtentsCtx::new(doc, &decode, None);
    let mut acc = BlockExtent::default();
    walk_extents_recursive(&ms.entity_handles, &Mat4::IDENTITY, &mut ctx, &mut acc, 0)?;
    if !acc.any_entity {
        return Err("incomplete or invalid Model geometry".into());
    }
    let [x0, y0, x1, y1] = acc.bbox.ok_or("missing Model extents")?;
    let span = (x1 - x0).max(y1 - y0);
    if !span.is_finite() || (span <= 0.0 && acc.any_non_point) {
        return Err("Model has no representable extent".into());
    }
    if crate::cad_trace::is_enabled() {
        crate::cad_trace::emit(
            "draw.extents.fast",
            json!({
                "visited": acc.visited,
                "cached_blocks": ctx.memo.iter().map(HashMap::len).sum::<usize>(),
                "any_non_point": acc.any_non_point,
                "bbox": [x0, y0, x1, y1],
                "elapsed_us": t0.elapsed().as_micros() as u64,
            }),
        );
    }
    Ok([x0, y0, x1, y1])
}

/// Bounds of the listed objects, including the contents of block references.
pub(super) fn extents_of(doc: &CadDocument, handles: &[Handle]) -> Result<Option<[f64; 4]>, String> {
    let decode = DocDecodeCtx::from_doc(doc, None);
    let mut ctx = ExtentsCtx::new(doc, &decode, None);
    let mut acc = BlockExtent::default();
    walk_extents_recursive(handles, &Mat4::IDENTITY, &mut ctx, &mut acc, 0)?;
    Ok(acc.bbox.filter(|b| b.iter().all(|v| v.is_finite())))
}

/// Whether `ent` is an external reference the scene walker enters: one on a layer that is off
/// but not frozen draws its external drawing like a reference on a visible layer.
pub(crate) fn is_entered_xref(
    doc: &CadDocument,
    layers: &HashMap<String, cad_kernel::expander::LayerState>,
    ent: &EntityType,
) -> bool {
    cad_kernel::as_insert(ent).is_some_and(|ins| {
        !crate::doc_loader::entity_blocks_container(ent, layers)
            && cad_kernel::resolve_insert_block(doc, ins).is_some_and(crate::fidelity_ext::is_xref_block)
    })
}

/// Reuse the visible-layout walk for a block reference on an OFF layer, which the scene walker
/// still enters to draw the contents on their own visible layers. A definition-wide box would
/// include the layer-0 geometry that inherits the OFF layer.
/// Allocate the walk and its per-layer block cache only on the first such reference.
///
/// An external reference has an empty block in the drawing that holds it, so only its own
/// attributes are bounded here; callers frame the external drawing from its resolved file. A
/// reference adds no box when its contents cannot be bounded (too many entities, invalid
/// geometry). Framing never fails on it.
pub(crate) struct OffInsertBounds<'a> {
    doc: &'a CadDocument,
    decode: &'a DocDecodeCtx,
    layers: &'a HashMap<String, cad_kernel::expander::LayerState>,
    walk: Option<ExtentsCtx<'a>>,
}

impl<'a> OffInsertBounds<'a> {
    pub(crate) fn new(
        doc: &'a CadDocument,
        decode: &'a DocDecodeCtx,
        layers: &'a HashMap<String, cad_kernel::expander::LayerState>,
    ) -> Self {
        Self { doc, decode, layers, walk: None }
    }

    pub(crate) fn is_entered_xref(&self, ent: &EntityType) -> bool {
        is_entered_xref(self.doc, self.layers, ent)
    }

    /// Bounds of a top-level reference `ent` on an OFF layer, placed by its annotative matrix and
    /// then by the view `rotation`.
    pub(crate) fn bounds(
        &mut self,
        ent: &EntityType,
        anno: crate::scene_ir::SceneMat2D,
        rotation: Option<(f64, f64)>,
    ) -> Result<Option<(f64, f64, f64, f64)>, CadError> {
        let mut world = anno.embedded();
        if let Some((c, s)) = rotation {
            world = Mat4::from_affine2d([c, -s, s, c, 0., 0.]).mul(&world);
        }
        self.placed_bounds(ent, &world, 0, false, &[])
    }

    /// Bounds of the reference `ent` at nesting `depth`, placed by `world` and cut by `clips`
    /// (in the coordinates of `world`). `inherited_hidden` says that layer-0 content at this
    /// depth takes a layer that is off, which is how a layer-0 reference itself becomes hidden.
    pub(crate) fn placed_bounds(
        &mut self,
        ent: &EntityType,
        world: &Mat4,
        depth: usize,
        inherited_hidden: bool,
        clips: &[ActiveClip],
    ) -> Result<Option<(f64, f64, f64, f64)>, CadError> {
        // The walk itself skips a reference that is invisible or on a frozen layer, judging a
        // layer-0 one by the layer it inherits.
        if !cad_kernel::is_insert(ent) {
            return Ok(None);
        }
        let ctx = self.walk.get_or_insert_with(|| {
            let mut ctx = ExtentsCtx::new(self.doc, self.decode, Some(self.layers));
            ctx.skip_unexpandable = true;
            ctx
        });
        let mut acc = BlockExtent::default();
        ctx.walked = 0;
        ctx.zero_hidden = inherited_hidden;
        ctx.clips.clear();
        ctx.clips.extend_from_slice(clips);
        let res = visit_extent_entity(ent, world, ctx, &mut acc, depth);
        ctx.stack.clear();
        ctx.clips.clear();
        ctx.zero_hidden = false;
        match res {
            Ok(()) => Ok(acc.bbox.map(|[l, b, r, t]| (l, b, r, t))),
            Err(error) => {
                crate::cache_version::check_cancelled_typed()?;
                if crate::cad_trace::is_enabled() {
                    crate::cad_trace::emit(
                        "draw.extents.off_insert_skipped",
                        json!({ "handle": ent.common().handle.value(), "reason": error }),
                    );
                }
                Ok(None)
            }
        }
    }
}

/// Box of a top-level entity `e` of a layout in the frame turned by `rotation` (its cosine and
/// sine), as the layout walk frames it: placed by its annotative matrix, and a block reference on
/// an OFF layer by the contents it still draws. `None` when it draws nothing or has no box. Every
/// frame turned upright for a rotated layout takes its boxes from here, so all hold the same rows.
pub(crate) fn rotated_layout_entity_bbox(
    off: &mut OffInsertBounds<'_>,
    e: &EntityType,
    blk_bboxes: &HashMap<String, (f64, f64, f64, f64)>,
    xclip_index: &XClipIndex,
    anno_scale: &str,
    (cos_a, sin_a): (f64, f64),
) -> Result<Option<(f64, f64, f64, f64)>, CadError> {
    let hidden = !crate::doc_loader::entity_is_visible(e, off.layers);
    if hidden && !cad_kernel::is_insert(e) {
        return Ok(None);
    }
    let Some(anno) = crate::scene_ir::evaluate_entity_annotative_mat2d(off.doc, e, anno_scale) else {
        return Ok(None);
    };
    if hidden {
        return off.bounds(e, anno, Some((cos_a, sin_a)));
    }
    Ok(cad_scene_ir::geometry_core::annotated_entity_bbox(
        off.doc, e, blk_bboxes, xclip_index, &anno, cos_a, sin_a, true,
    )?)
}

fn paper_viewport_bounds(doc: &CadDocument, vp: &acadrust::entities::Viewport) -> Option<[f64; 4]> {
    if let Some(clip) = cad_scene_ir::scene_ir::extract_vp_clip_polygon_paper(doc, vp) {
        return cad_kernel::geom2d::bbox_from_points(&clip);
    }
    let (x, y) = (vp.center.x, vp.center.y);
    let (w, h) = (vp.width / 2., vp.height / 2.);
    cad_kernel::geom2d::bbox_from_points(&[[x - w, y - h], [x + w, y + h]])
}

/// Compute visible extents for any active layout (Model or PaperSpace) honoring layer
/// visibility/frozen rules without allocating a `NormalizedScene`.
pub(crate) fn fast_visible_layout_extents(
    doc: &CadDocument,
    active_layout: &str,
    top_ents: &[&EntityType],
    layer_states: &HashMap<String, cad_kernel::expander::LayerState>,
) -> Result<[f64; 4], String> {
    let decode = DocDecodeCtx::from_doc(doc, None);
    let mut ctx = ExtentsCtx::new(doc, &decode, Some(layer_states));
    let mut acc = BlockExtent::default();
    let paper = !cad_scene_ir::geometry_core::is_model_layout(doc, active_layout);
    for &ent in top_ents {
        if acc.visited % 2048 == 0 {
            crate::cache_version::check_cancelled()?;
        }
        // Like the expander's pre-visibility pass, include the projection even
        // when the border is hidden. Never expand Model into these paper units.
        if let (true, EntityType::Viewport(vp)) = (paper, ent) {
            acc.visited = acc.visited.saturating_add(1);
            if cad_scene_ir::scene_ir::is_renderable_ps_viewport(vp) {
                let [l, b, r, t] = paper_viewport_bounds(doc, vp).ok_or("invalid paper viewport bounds")?;
                union_bbox(&mut acc.bbox, (l, b, r, t));
                acc.any_non_point = true;
            }
            continue;
        }
        visit_extent_entity(ent, &Mat4::IDENTITY, &mut ctx, &mut acc, 0)?;
    }
    let [x0, y0, x1, y1] = acc.bbox.ok_or("missing visible layout extents")?;
    let span = (x1 - x0).max(y1 - y0);
    if !span.is_finite() || (span <= 0.0 && acc.any_non_point) {
        return Err("layout has no representable extent".into());
    }
    Ok([x0, y0, x1, y1])
}

fn has_snap_expr(v: &Value) -> bool {
    match v {
        Value::Object(map) => map.contains_key("snap"),
        Value::Array(items) => items.iter().any(|it| it.as_object().is_some_and(|m| m.contains_key("snap"))),
        _ => false,
    }
}

pub(super) fn is_deferred_raw(raw: &Value) -> bool {
    let Some(obj) = raw.as_object() else {
        return true;
    };
    if obj.contains_key("id")
        || obj.contains_key("baseline_from")
        || obj.contains_key("chain")
        || obj.contains_key("snaps")
        || obj.contains_key("of")
        || obj.contains_key("refs")
        || obj.get("associative").and_then(Value::as_bool) == Some(true)
        || obj.values().any(has_snap_expr)
    {
        return true;
    }
    matches!(
        obj.get("type").and_then(Value::as_str),
        Some("dimension" | "leader" | "center_mark")
    )
}

fn item_kind_label(item: &Item) -> &'static str {
    match &item.shape {
        Shape::Point { .. } => "point",
        Shape::Wipeout { .. } => "wipeout",
        Shape::Line { .. } => "line",
        Shape::Rect { .. } => "rect",
        Shape::Polyline { .. } => "polyline",
        Shape::Circle { .. } => "circle",
        Shape::Arc { .. } => "arc",
        Shape::Text { .. } => "text",
        Shape::Attdef { .. } => "attdef",
        Shape::Insert { .. } => "insert",
        Shape::Ellipse { .. } => "ellipse",
        Shape::Spline { .. } => "spline",
        Shape::Hatch { .. } => "hatch",
        Shape::Mtext { .. } => "mtext",
        Shape::Leader { .. } => "leader",
        Shape::Multileader { .. } => "multileader",
        Shape::Table { .. } => "table",
        Shape::Dimension { .. } => "dimension",
        Shape::CenterMark { .. } => "center_mark",
    }
}

/// Incremental native `CadDocument` builder backing `DrawingSession` handles.
#[derive(Clone)]
pub(crate) struct NativeDrawingBuilder {
    units: String,
    max_entities: usize,
    max_geometry_budget: usize,
    doc: CadDocument,
    batch: Batch,
    layer_count: usize,
    block_count: usize,
    block_entity_count: usize,
    block_depths: HashMap<String, usize>,
    linetypes: Vec<LineTypeSpec>,
    dimension_styles: Vec<Style>,
    text_styles: Vec<TextStyleSpec>,
    layouts: Vec<Sheet>,
    /// Shared, so that the copy made by each save does not copy the objects.
    deferred: Arc<Vec<Value>>,
    /// Number of immediate items preceding each deferred item across all chunks.
    deferred_after: Arc<Vec<usize>>,
    /// The fewest Model objects the deferred items add at save (a center mark is several lines).
    deferred_objects: usize,
    operations: Vec<Value>,
    /// Operation lines are relative to the final number of model entities.
    operation_lines: Vec<(usize, u64)>,
    font_file: Option<String>,
    bigfont_file: Option<String>,
    dimension_height: Option<f64>,
    wipeout_frame: Option<i16>,
    obstacles: Vec<[f64; 4]>,
    obstacle_segments: Vec<[f64; 4]>,
    decode_ctx: std::sync::Arc<DocDecodeCtx>,
    pub(crate) immediate_count: usize,
}

fn source_line(lines: Option<&Value>, n: usize) -> Option<u64> {
    lines?.get(n)?.as_u64()
}

fn entity_error(index: usize, line: Option<u64>, error: impl std::fmt::Display) -> String {
    match line {
        Some(line) => format!("entities[{index}]: {error} (script line {line})"),
        None => format!("entities[{index}]: {error}"),
    }
}

impl NativeDrawingBuilder {
    pub(crate) fn new(opts: &Map<String, Value>) -> Result<Self, String> {
        let units = opts
            .get("units")
            .and_then(Value::as_str)
            .unwrap_or("mm")
            .to_owned();
        let max_entities = opts
            .get("max_entities")
            .and_then(Value::as_u64)
            .map(|n| n as usize);
        let max_budget = opts
            .get("max_geometry_budget")
            .and_then(Value::as_u64)
            .map(|n| n as usize);
        let (ent_cap, geom_budget) = parse_drawing_limits(max_entities, max_budget)?;
        let raw_version = match opts.get("version").or_else(|| opts.get("dwg_version")) {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) => Some(s.as_str()),
            Some(_) => return Err("version must be a string (AC1021, AC1024, AC1027, or AC1032)".into()),
        };
        let doc = settings::new_document(
            raw_version,
            &units,
            opts.get("point_display_mode").and_then(Value::as_i64).map(|v| v as i16),
            opts.get("point_display_size").and_then(Value::as_f64),
        )
        .map_err(|e| e.message().to_owned())?;
        let wipeout_frame = match opts.get("wipeout_frame").and_then(Value::as_i64) {
            Some(m) if matches!(m, 0..=2) => Some(m as i16),
            Some(_) => {
                return Err(
                    "wipeout_frame must be 0 (hidden), 1 (show & plot), or 2 (show only)".into(),
                )
            }
            None => None,
        };
        let decode_ctx = DocDecodeCtx::from_doc(&doc, None);
        Ok(Self {
            units,
            max_entities: ent_cap,
            max_geometry_budget: geom_budget,
            doc,
            batch: Batch::with_limits(ent_cap, geom_budget),
            layer_count: 0,
            block_count: 0,
            block_entity_count: 0,
            block_depths: HashMap::new(),
            linetypes: Vec::new(),
            dimension_styles: Vec::new(),
            text_styles: Vec::new(),
            layouts: Vec::new(),
            deferred: Arc::default(),
            deferred_after: Arc::default(),
            deferred_objects: 0,
            operations: Vec::new(),
            operation_lines: Vec::new(),
            font_file: opts.get("font_file").and_then(Value::as_str).map(str::to_owned),
            bigfont_file: opts
                .get("bigfont_file")
                .or_else(|| opts.get("big_font_file"))
                .and_then(Value::as_str)
                .map(str::to_owned),
            dimension_height: opts.get("dimension_height").and_then(Value::as_f64),
            wipeout_frame,
            obstacles: Vec::new(),
            obstacle_segments: Vec::new(),
            decode_ctx,
            immediate_count: 0,
        })
    }

    pub(crate) fn configure(&mut self, opts: &Map<String, Value>) -> Result<(), String> {
        if let Some(arr) = opts.get("linetypes") {
            let specs: Vec<LineTypeSpec> =
                Deserialize::deserialize(arr).map_err(|e| format!("linetypes: {e}"))?;
            properties::linetypes(&mut self.doc, specs)?;
        }
        if let Some(arr) = opts.get("dimension_styles") {
            let specs: Vec<Style> =
                Deserialize::deserialize(arr).map_err(|e| format!("dimension_styles: {e}"))?;
            if self.dimension_styles.len().saturating_add(specs.len()) > 128 {
                return Err("maximum 128 dimension styles".into());
            }
            self.dimension_styles.extend(specs);
        }
        if let Some(arr) = opts.get("text_styles") {
            let specs: Vec<TextStyleSpec> =
                Deserialize::deserialize(arr).map_err(|e| format!("text_styles: {e}"))?;
            if self.text_styles.len().saturating_add(specs.len()) > 128 {
                return Err("maximum 128 text styles".into());
            }
            settings::register_text_styles(&mut self.doc, &specs).map_err(|e| e.message().to_owned())?;
            self.text_styles.extend(specs);
        }
        if let Some(arr) = opts.get("layouts") {
            let specs: Vec<Sheet> =
                Deserialize::deserialize(arr).map_err(|e| format!("layouts: {e}"))?;
            let vp_cnt: usize = self
                .layouts
                .iter()
                .chain(specs.iter())
                .map(|s| s.viewports.len())
                .sum();
            if self.layouts.len().saturating_add(specs.len()) > 64 || vp_cnt > 256 {
                return Err("maximum 64 layouts and 256 viewports".into());
            }
            self.layouts.extend(specs);
        }
        if let Some(f) = opts.get("font_file").and_then(Value::as_str) {
            self.font_file = Some(f.to_owned());
        }
        if let Some(bf) = opts
            .get("bigfont_file")
            .or_else(|| opts.get("big_font_file"))
            .and_then(Value::as_str)
        {
            self.bigfont_file = Some(bf.to_owned());
        }
        if let Some(h) = opts.get("dimension_height").and_then(Value::as_f64) {
            self.dimension_height = Some(h);
        }
        Ok(())
    }

    pub(crate) fn ensure_layer(&mut self, name: &str) -> Result<(), String> {
        if name.is_empty() || name == "0" || self.doc.layers.contains(name) {
            return Ok(());
        }
        if !valid_name(name) {
            return Err(format!("invalid layer '{name}'"));
        }
        if self.layer_count >= 1024 {
            return Err("maximum 1024 layers".into());
        }
        let mut l = Layer::with_color(name.to_owned(), Color::from_index(7));
        l.handle = self.doc.allocate_handle();
        self.doc.layers.add(l).map_err(|e| e.to_string())?;
        self.layer_count += 1;
        Ok(())
    }

    pub(crate) fn define_layer(&mut self, spec: &Value) -> Result<(), String> {
        let layer: LayerSpec =
            Deserialize::deserialize(spec).map_err(|e| format!("layer: {e}"))?;
        if !valid_name(&layer.name) || (layer.rgb.is_none() && layer.color == 0) {
            return Err(format!(
                "invalid layer '{}' (color must be 1..255 or rgb [r, g, b])",
                layer.name
            ));
        }
        if self.doc.layers.contains(&layer.name) {
            let color =
                properties::layer_color(layer.color, layer.rgb).map_err(|e| e.message().to_owned())?;
            let tr = layer
                .transparency
                .map(properties::EntityTransparency::native_layer)
                .transpose()
                .map_err(|e| e.message().to_owned())?;
            if let Some(t) = tr {
                properties::check_version_transparency(
                    &self.doc,
                    t,
                    &format!("Layer '{}'", layer.name),
                )
                .map_err(|e| e.message().to_owned())?;
                if !t.is_opaque() {
                    properties::ensure_transparency_app_id(&mut self.doc)
                        .map_err(|e| e.message().to_owned())?;
                }
            }
            if let Some(existing) = self.doc.layers.get_mut(&layer.name) {
                existing.color = color;
                if let Some(w) = layer.lineweight {
                    existing.line_weight = w.native()?;
                }
                if let Some(plot) = layer.plot {
                    existing.is_plottable = plot;
                }
                if let Some(t) = tr {
                    existing.transparency = t;
                }
            }
            if let Some(name) = layer.linetype {
                let lt = properties::line_type(&self.doc, &name)?;
                if let Some(existing) = self.doc.layers.get_mut(&layer.name) {
                    existing.line_type = lt;
                }
            }
            return Ok(());
        }
        if self.layer_count >= 1024 {
            return Err("maximum 1024 layers".into());
        }
        settings::add_layer(&mut self.doc, layer).map_err(|e| e.message().to_owned())?;
        self.layer_count += 1;
        Ok(())
    }

    pub(crate) fn define_block(&mut self, spec: &Value) -> Result<(), String> {
        let block: Block = Deserialize::deserialize(spec).map_err(|e| format!("block: {e}"))?;
        if self.block_count >= 1024 {
            return Err("maximum 1024 blocks".into());
        }
        if !valid_name(&block.name)
            || self.doc.block_records.contains(&block.name)
            || block.entities.is_empty()
        {
            return Err(format!("invalid, empty or duplicate block {}", block.name));
        }
        let mut tags = HashSet::new();
        let mut depth = 1;
        let mut cost = 0usize;
        for item in &block.entities {
            if let Shape::Attdef { tag, .. } = &item.shape {
                if !tags.insert(tag.to_uppercase()) {
                    return Err(format!("duplicate attribute tag {tag}"));
                }
            }
            let units = if let Shape::Insert { block: child, .. } = &item.shape {
                let key = child.to_lowercase();
                let child_depth = self
                    .block_depths
                    .get(&key)
                    .ok_or_else(|| format!("expected earlier block definition {child}"))?;
                depth = depth.max(1 + child_depth);
                self.batch.costs[&key].saturating_add(1)
            } else {
                document::weight(item)
            };
            cost = cost.saturating_add(units);
            if cost > self.max_geometry_budget
                || cad_kernel::check_block_expand(depth.saturating_sub(1), &block.name, &[])
                    != cad_kernel::BlockExpandGuard::Allow
            {
                return Err("nested block exceeds geometry budget or depth".into());
            }
        }
        if self
            .immediate_count
            .saturating_add(self.deferred.len())
            .saturating_add(self.block_entity_count)
            .saturating_add(block.entities.len())
            > self.max_entities
        {
            return Err(format!(
                "drawing exceeds max_entities ({})",
                self.max_entities
            ));
        }
        let key = block.name.to_lowercase();
        let block_ent_added = block.entities.len();
        let records = self.doc.block_records.len();
        if let Err(e) = self.fill_block(block, !tags.is_empty()) {
            self.remove_blocks_from(records);
            return Err(e.message().to_owned());
        }
        self.block_depths.insert(key.clone(), depth);
        self.batch.costs.insert(key, cost);
        self.block_entity_count = self
            .block_entity_count
            .saturating_add(block_ent_added);
        self.block_count += 1;
        Ok(())
    }

    /// Remove the block records from position `first` on, with their objects. A block that fails
    /// can own graphics blocks of its dimensions, and all of them are at the end of the table.
    fn remove_blocks_from(&mut self, first: usize) {
        let added: Vec<_> = self
            .doc
            .block_records
            .iter()
            .skip(first)
            .map(|record| (record.name.clone(), record.entity_handles.clone()))
            .collect();
        for (name, handles) in added {
            self.doc.remove_entities(handles);
            self.doc.block_records.remove(&name);
        }
    }

    fn fill_block(&mut self, block: Block, has_attributes: bool) -> Result<(), CadError> {
        let owner = block_record(&mut self.doc, &block.name, false).map_err(CadError::invalid_args)?;
        if let Some(bp) = block.base_point {
            if !bp[0].is_finite() || !bp[1].is_finite() {
                return Err(CadError::invalid_args(format!(
                    "block {} base_point must be finite",
                    block.name
                )));
            }
            self.doc
                .block_records
                .get_mut(&block.name)
                .ok_or_else(|| CadError::runtime("missing block"))?
                .base_point = point(bp);
        }
        if has_attributes {
            self.doc
                .block_records
                .get_mut(&block.name)
                .ok_or_else(|| CadError::runtime("missing block"))?
                .flags
                .has_attributes = true;
        }
        for (i, item) in block.entities.into_iter().enumerate() {
            if let Some(ref ly) = item.layer {
                self.ensure_layer(ly).map_err(CadError::invalid_args)?;
            }
            let dim = if matches!(item.shape, Shape::Dimension { .. }) {
                self.batch.dimension_index(&self.doc).map_err(CadError::invalid_args)?
            } else {
                0
            };
            super::center_mark::add_items(&mut self.doc, item, Some(owner), dim)
                .map_err(|e| CadError::invalid_args(format!("block {} entities[{i}]: {e}", block.name)))?;
        }
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn push_chunk(&mut self, items: Vec<Value>) -> Result<usize, String> {
        self.push_chunk_from(items, None)
    }

    /// `lines` has the script line of each item when supplied by the VM.
    pub(crate) fn push_chunk_from(
        &mut self,
        items: Vec<Value>,
        lines: Option<&Value>,
    ) -> Result<usize, String> {
        let t0 = std::time::Instant::now();
        let chunk_len = items.len();
        for (n, mut raw) in items.into_iter().enumerate() {
            let line = source_line(lines, n);
            super::field_aliases::normalize(&mut raw);
            if let Some(ly) = raw
                .as_object()
                .and_then(|o| o.get("layer"))
                .and_then(Value::as_str)
            {
                self.ensure_layer(ly)?;
            }
            let deferred_insert = raw
                .as_object()
                .is_some_and(|o| {
                    o.get("type").and_then(Value::as_str) == Some("insert")
                        && o.get("block")
                            .and_then(Value::as_str)
                            .is_none_or(|b| !self.batch.costs.contains_key(&b.to_lowercase()))
                });
            let idx = self.entity_count();
            // Requests kept with block contents, and the Model objects `save` counts
            // (`Batch::reserve`): a request may add several, such as a center mark.
            let objects = super::center_mark::planned_objects(&raw);
            let model = self.immediate_count.saturating_add(self.deferred_objects);
            if idx.saturating_add(self.block_entity_count).saturating_add(1) > self.max_entities
                || model.saturating_add(objects) > self.max_entities
            {
                return Err(format!("drawing exceeds max_entities ({})", self.max_entities));
            }
            if is_deferred_raw(&raw) || deferred_insert {
                self.deferred_objects += objects;
                self.batch.source_lines.extend(line.map(|line| (idx, line)));
                Arc::make_mut(&mut self.deferred_after).push(self.immediate_count);
                Arc::make_mut(&mut self.deferred).push(raw);
                continue;
            }
            let item: Item =
                serde_json::from_value(raw).map_err(|e| entity_error(self.immediate_count, line, e))?;
            let weight = match &item.shape {
                Shape::Insert { block, .. } => self
                    .batch
                    .costs
                    .get(&block.to_lowercase())
                    .copied()
                    .unwrap_or(1),
                _ => document::weight(&item),
            };
            let kind = item_kind_label(&item).to_owned();
            self.batch.reserve(1, weight)?;
            let h = entities::add_item(&mut self.doc, item, None, 0).map_err(|e| {
                self.batch.give_back(1, weight);
                entity_error(idx, line, e)
            })?;
            self.record_entity_obstacles(h);
            self.batch.record_immediate(idx, kind, h);
            if crate::cad_trace::is_enabled() {
                self.batch.source_lines.extend(line.map(|line| (idx, line)));
            }
            self.immediate_count += 1;
        }
        if crate::cad_trace::is_enabled() {
            crate::cad_trace::emit(
                "draw.session.chunk",
                json!({
                    "chunk_size": chunk_len,
                    "immediate_count": self.immediate_count,
                    "deferred_count": self.deferred.len(),
                    "obstacles_count": self.obstacles.len(),
                    "elapsed_us": t0.elapsed().as_micros() as u64,
                }),
            );
        }
        Ok(self.entity_count())
    }

    pub(crate) fn push_ops(
        &mut self,
        ops: Vec<Value>,
        lines: Option<&Value>,
    ) -> Result<usize, String> {
        if self.operations.len().saturating_add(ops.len()) > 10_000 {
            return Err("maximum 10000 drawing operations".into());
        }
        let first = self.operations.len();
        self.operation_lines
            .extend((0..ops.len()).filter_map(|n| Some((first + n, source_line(lines, n)?))));
        self.operations.extend(ops);
        Ok(self.operations.len())
    }

    pub(crate) fn entity_count(&self) -> usize {
        self.immediate_count.saturating_add(self.deferred.len())
    }

    /// All objects that the open session keeps in memory.
    pub(crate) fn retained_entities(&self) -> usize {
        self.entity_count().saturating_add(self.block_entity_count)
    }

    pub(crate) fn obstacles(&self) -> &[[f64; 4]] {
        &self.obstacles
    }

    pub(crate) fn obstacle_segments(&self) -> &[[f64; 4]] {
        &self.obstacle_segments
    }

    fn record_entity_obstacles(&mut self, h: Handle) {
        let Some(ent) = self.doc.get_entity(h) else {
            return;
        };
        match ent {
            EntityType::Line(ln) => {
                if self.obstacle_segments.len() < MAX_OBSTACLES
                    && ln.start.x.is_finite()
                    && ln.start.y.is_finite()
                    && ln.end.x.is_finite()
                    && ln.end.y.is_finite()
                {
                    self.obstacle_segments
                        .push([ln.start.x, ln.start.y, ln.end.x, ln.end.y]);
                }
            }
            EntityType::LwPolyline(pl) => {
                let n = pl.vertices.len();
                let edge_count = if pl.is_closed && n >= 2 { n } else { n.saturating_sub(1) };
                for i in 0..edge_count {
                    if self.obstacle_segments.len() >= MAX_OBSTACLES {
                        break;
                    }
                    let a = pl.vertices[i].location;
                    let b = pl.vertices[(i + 1) % n].location;
                    if a.x.is_finite() && a.y.is_finite() && b.x.is_finite() && b.y.is_finite() {
                        self.obstacle_segments.push([a.x, a.y, b.x, b.y]);
                    }
                }
            }
            other if cad_kernel::is_insert(other) => {
                if self.obstacles.len() >= MAX_OBSTACLES {
                    return;
                }
                let Some(ins) = cad_kernel::as_insert(other) else {
                    return;
                };
                let mut ctx = ExtentsCtx::new(&self.doc, &self.decode_ctx, None);
                let mut acc = BlockExtent::default();
                if expand_insert_extents(ins, &Mat4::IDENTITY, &mut ctx, &mut acc, 0).is_ok() {
                    if let Some(b) = acc.bbox {
                        self.obstacles.push(b);
                    }
                }
            }
            _ => {
                if self.obstacles.len() < MAX_OBSTACLES {
                    if let Ok(Some((x0, y0, x1, y1))) =
                        leaf_extent(&self.doc, ent, &Mat4::IDENTITY, true, &self.decode_ctx)
                    {
                        self.obstacles.push([x0, y0, x1, y1]);
                    }
                }
            }
        }
    }

    fn init_standard_dim_style(&mut self) -> Result<(), String> {
        let explicit = self.dimension_height.is_some();
        let h = self
            .dimension_height
            .unwrap_or_else(|| settings::infer_dimension_height(&self.deferred));
        if crate::cad_trace::is_enabled() {
            crate::cad_trace::emit(
                "draw.session.dim_style",
                json!({
                    "dimension_height": h,
                    "explicit": explicit,
                    "deferred_count": self.deferred.len(),
                }),
            );
        }
        settings::set_dimension_height(&mut self.doc, h).map_err(|e| e.message().to_owned())
    }

    fn apply_save_version_override(
        &mut self,
        opts: Option<&Map<String, Value>>,
    ) -> Result<(), crate::CadError> {
        if let Some(v_val) = opts.and_then(|o| o.get("version").or_else(|| o.get("dwg_version"))) {
            if !v_val.is_null() {
                let s = v_val.as_str().ok_or_else(|| {
                    crate::CadError::invalid_args(
                        "version must be a string (AC1021, AC1024, AC1027, or AC1032)",
                    )
                })?;
                self.doc.version = document::parse_target_dwg_version(Some(s))?;
            }
        }
        Ok(())
    }

    fn emit_save_trace(&self, out: &str, format: &str, extents_us: u64, publish_us: u64, total_us: u64) {
        if !crate::cad_trace::is_enabled() {
            return;
        }
        let out_short = crate::cad_trace::compact_path(out);
        crate::cad_trace::emit(
            "draw.session.finalize",
            json!({
                "out": out_short,
                "format": format,
                "entities_created": self.batch.created_count(),
                "blocks_created": self.block_count,
                "layers_created": self.layer_count,
                "max_entities": self.max_entities,
                "max_geometry_budget": self.max_geometry_budget,
                "extents_us": extents_us,
                "publish_us": publish_us,
                "total_us": total_us,
            }),
        );
        crate::cad_trace::record_step(
            "draw.save",
            &format!("ents={},blk={}", self.batch.created_count(), self.block_count),
            &format!("{out_short} rb=ok"),
        );
    }

    /// Each immediate item appends one Model handle; deferred item `i` appended
    /// `counts[i]` (a center mark is up to six lines). Merge the two ordered runs
    /// before operations, so an explicit draw_order still sees the script's initial stack.
    fn restore_model_order(&mut self, counts: &[usize]) -> Result<(), CadError> {
        let n = self.immediate_count;
        if counts.len() != self.deferred_after.len() {
            return Err(CadError::runtime("unexpected deferred item count while restoring draw order"));
        }
        if self.deferred_after.first().is_none_or(|&at| at == n) {
            return Ok(());
        }
        let model = self.doc.block_records.get_mut("*Model_Space")
            .ok_or_else(|| CadError::runtime("missing Model"))?;
        let handles = &mut model.entity_handles;
        let total: usize = counts.iter().sum();
        if handles.len() != n + total {
            return Err(CadError::runtime("unexpected Model handle count while restoring draw order"));
        }
        // Move each intervening run only once. Copy just the deferred suffix,
        // leaving all entity handles, references and source-line indices intact.
        // A deferred item's handles stay together as one contiguous run.
        self.batch.restore_input_order();
        let deferred = handles[n..].to_vec();
        let mut end = n;
        let mut before = total;
        for (&start, &count) in self.deferred_after.iter().zip(counts).rev() {
            before -= count;
            let at = start + before;
            handles.copy_within(start..end, at + count);
            handles[at..at + count].copy_from_slice(&deferred[before..before + count]);
            end = start;
        }
        Ok(())
    }

    /// Finish the drawing and write it. Save a clone to keep the builder for more changes.
    pub(crate) fn save(mut self, out: &str, opts: Option<&Map<String, Value>>) -> Result<Value, String> {
        let t_save = std::time::Instant::now();
        let (target, format) = super::new_target(out)?;
        self.apply_save_version_override(opts).map_err(String::from)?;
        properties::check_doc_transparency_version(&self.doc)
            .map_err(|e| e.message().to_owned())?;
        if self.entity_count() == 0 && self.operations.is_empty() {
            return Err("InvalidArgs: need at least one model entity".into());
        }
        let est_bytes = self.entity_count().saturating_mul(256).saturating_mul(2);
        let _mem_lease = cad_runtime::memory_budget::reserve("native drawing save", est_bytes)?;
        self.init_standard_dim_style()?;
        let dim_styles = std::mem::take(&mut self.dimension_styles);
        let dim_styles_created = dim_styles.len();
        dimensions::styles(&mut self.doc, dim_styles)?;
        if !self.linetypes.is_empty() {
            let lts = std::mem::take(&mut self.linetypes);
            properties::linetypes(&mut self.doc, lts)?;
        }
        let deferred = std::mem::take(&mut self.deferred);
        let model_len = |doc: &CadDocument| {
            doc.block_records.get("*Model_Space").map_or(0, |m| m.entity_handles.len())
        };
        let mut counts = Vec::with_capacity(deferred.len());
        for (i, item) in deferred.iter().cloned().enumerate() {
            crate::cache_version::check_cancelled()?;
            // Dimension references use the input index, including earlier immediate items.
            let idx = self.deferred_after[i] + i;
            let len = model_len(&self.doc);
            self.batch
                .add(&mut self.doc, item, idx)
                .map_err(|e| {
                    let line = self.batch.source_lines.get(&idx).copied();
                    entity_error(idx, line, e)
                })?;
            counts.push(model_len(&self.doc).saturating_sub(len));
        }
        self.restore_model_order(&counts).map_err(String::from)?;
        let operation_lines = std::mem::take(&mut self.operation_lines);
        let base_op = self.batch.created_count();
        self.batch
            .source_lines
            .extend(operation_lines.into_iter().map(|(i, line)| (base_op + i, line)));
        let ops = std::mem::take(&mut self.operations);
        if !ops.is_empty() {
            self.batch.run(&mut self.doc, ops, false)?;
        }
        let text_styles = std::mem::take(&mut self.text_styles);
        settings::apply_text_styles(
            &mut self.doc,
            self.font_file.as_deref(),
            self.bigfont_file.as_deref(),
            text_styles,
        )
        .map_err(|e| e.message().to_owned())?;
        let t_ext = std::time::Instant::now();
        let extents = fast_model_extents(&self.doc)?;
        let extents_us = t_ext.elapsed().as_micros() as u64;
        settings::apply_model_view(&mut self.doc, extents, self.wipeout_frame);
        let sheets = std::mem::take(&mut self.layouts);
        let layouts_created = sheets.len();
        let viewports_created: usize = sheets.iter().map(|l| l.viewports.len()).sum();
        layouts::create(&mut self.doc, sheets)?;

        super::lineage::created(&mut self.doc, &mut self.batch)?;
        let published = super::publish_created(target, &format, &self.doc, &self.batch)?;
        self.emit_save_trace(out, &format, extents_us, published.publish_us, t_save.elapsed().as_micros() as u64);
        let include_entities = opts
            .and_then(|o| o.get("include_entities"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let include_changes = opts
            .and_then(|o| o.get("include_changes"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let created_count = self.batch.created_count();
        let mut result = json!({
            "ok": true,
            "mode": "create",
            "out_path": out,
            "format": format,
            "version": document::format_dwg_version(self.doc.version),
            "units": self.units,
            "entities_created": created_count,
            "blocks_created": self.block_count,
            "layers_created": self.layer_count,
            "dimension_styles_created": dim_styles_created,
            "layouts_created": layouts_created,
            "viewports_created": viewports_created,
            "readback_verified": true,
            "snapshot_version": published.version,
            "bbox": published.bbox,
            "write_diagnostics": published.diagnostics,
            "changes_count": self.batch.changes.len(),
            "executed": true,
        });
        if include_entities && created_count <= MAX_RETURN_ENTITIES {
            result["entities"] = self.batch.entities(&self.doc);
        } else {
            result["entities_omitted"] = json!(true);
            result["sample_handles"] = json!(self.batch.sample_handles(MAX_SAMPLE_HANDLES));
        }
        if include_changes && self.batch.changes.len() <= MAX_RETURN_ENTITIES {
            result["changes"] = Value::Array(self.batch.changes);
        }
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fast_extents_matches_geometry_without_rtrees() {
        let mut opts = Map::new();
        opts.insert("units".into(), json!("mm"));
        let mut b = NativeDrawingBuilder::new(&opts).unwrap();
        b.push_chunk(vec![
            json!({"type": "line", "from": [0.0, 0.0], "to": [100.0, 50.0]}),
            json!({"type": "circle", "center": [200.0, 100.0], "radius": 25.0}),
        ])
        .unwrap();
        let ext = fast_model_extents(&b.doc).unwrap();
        assert!((ext[0] - 0.0).abs() < 1e-6);
        assert!((ext[1] - 0.0).abs() < 1e-6);
        assert!((ext[2] - 225.0).abs() < 1e-6);
        assert!((ext[3] - 125.0).abs() < 1e-6);
    }

    #[test]
    fn streamed_save_preserves_deferred_draw_order_across_chunks() {
        let spec = json!({"units":"mm", "entities": [
            {"type":"line", "from":[0,0], "to":[0,1]},
            {"type":"polyline", "id":"outer", "closed":true, "points":[[0,0],[100,0],[100,100],[0,100]]},
            {"type":"hatch", "refs":["outer"], "associative":true, "pattern":"SOLID"},
            {"type":"line", "from":[0,50], "to":[100,50]},
            {"type":"circle", "id":"disk", "center":[50,50], "radius":10},
            {"type":"line", "from":[0,60], "to":[100,60]}
        ]});
        let tmp = tempfile::tempdir().unwrap();
        let path = |name: &str| tmp.path().join(name).to_string_lossy().into_owned();
        let order = |file: &str| {
            let doc = acadrust::DxfReader::from_file(&path(file)).unwrap().read().unwrap();
            doc.block_records.get("*Model_Space").unwrap().entity_handles.iter()
                .map(|h| match doc.get_entity(*h).unwrap() {
                    EntityType::LwPolyline(_) => "boundary",
                    EntityType::Hatch(_) => "fill",
                    EntityType::Line(_) => "line",
                    EntityType::Circle(_) => "circle",
                    _ => "other",
                }).collect::<Vec<_>>()
        };
        super::super::create(&spec, &path("ordinary.dxf")).unwrap();
        let expected = order("ordinary.dxf");
        assert_eq!(expected, ["line", "boundary", "fill", "line", "circle", "line"]);
        let mut b = NativeDrawingBuilder::new(&Map::new()).unwrap();
        for chunk in spec["entities"].as_array().unwrap().chunks(2) {
            b.push_chunk(chunk.to_vec()).unwrap();
        }
        for file in ["first.dxf", "again.dxf"] {
            b.clone().save(&path(file), None).unwrap();
            assert_eq!(order(file), expected);
        }
    }

    /// Model draw order as (kind, start x, start y), so each center-mark line is told apart.
    fn model_order(path: &str) -> Vec<(&'static str, i64, i64)> {
        let doc = acadrust::DxfReader::from_file(path).unwrap().read().unwrap();
        doc.block_records.get("*Model_Space").unwrap().entity_handles.iter()
            .map(|h| match doc.get_entity(*h).unwrap() {
                EntityType::Line(l) => ("line", l.start.x.round() as i64, l.start.y.round() as i64),
                EntityType::Circle(c) => ("circle", c.center.x.round() as i64, c.center.y.round() as i64),
                EntityType::LwPolyline(_) => ("polyline", 0, 0),
                EntityType::Dimension(_) => ("dimension", 0, 0),
                _ => ("other", 0, 0),
            }).collect()
    }

    /// #1270: a center mark is one deferred item with up to six Model handles.
    /// Every line stays together at the script position, before later immediates.
    #[test]
    fn streamed_save_keeps_multi_handle_center_mark_between_immediates() {
        let cases = [
            // The center mark sits between immediate entities (six lines: radius > |size|).
            json!([
                {"type":"polyline", "closed":true, "points":[[0,0],[6000,0],[6000,4000],[0,4000]]},
                {"type":"circle", "center":[1500,2000], "radius":300},
                {"type":"center_mark", "center":[1500,2000], "radius":300, "size":-60},
                {"type":"line", "from":[0,2000], "to":[6000,2000]}
            ]),
            // A dimension forces the merge and a two-line center mark ends the script.
            json!([
                {"type":"line", "from":[0,0], "to":[6000,0]},
                {"type":"dimension", "axis":"x", "from":[0,0], "to":[6000,0], "offset":-500},
                {"type":"line", "from":[0,100], "to":[6000,100]},
                {"type":"center_mark", "center":[3000,2000], "radius":300, "size":60}
            ]),
            // Two center marks and a dimension interleaved with immediates.
            json!([
                {"type":"center_mark", "center":[100,100], "radius":50, "size":-5},
                {"type":"line", "from":[0,1], "to":[9,1]},
                {"type":"dimension", "axis":"x", "from":[0,1], "to":[9,1], "offset":5},
                {"type":"line", "from":[0,2], "to":[9,2]},
                {"type":"center_mark", "center":[200,200], "radius":50, "size":5},
                {"type":"circle", "center":[7,7], "radius":3}
            ]),
        ];
        let tmp = tempfile::tempdir().unwrap();
        let path = |name: &str| tmp.path().join(name).to_string_lossy().into_owned();
        for (c, entities) in cases.iter().enumerate() {
            let spec = json!({"units":"mm", "entities": entities});
            let ordinary = path(&format!("ordinary{c}.dxf"));
            super::super::create(&spec, &ordinary).unwrap();
            let expected = model_order(&ordinary);
            for size in [1, 2, entities.as_array().unwrap().len()] {
                let mut b = NativeDrawingBuilder::new(&Map::new()).unwrap();
                for chunk in entities.as_array().unwrap().chunks(size) {
                    b.push_chunk(chunk.to_vec()).unwrap();
                }
                let out = path(&format!("streamed{c}_{size}.dxf"));
                b.save(&out, None).unwrap_or_else(|e| panic!("case {c} chunk {size}: {e}"));
                assert_eq!(model_order(&out), expected, "case {c} chunk {size}");
            }
        }
        // The first case writes all six center-mark lines between the circle and the last line.
        let first = model_order(&path("streamed0_1.dxf"));
        assert_eq!(first.len(), 9);
        assert_eq!(first[1], ("circle", 1500, 2000));
        assert!(first[2..8].iter().all(|e| e.0 == "line" && *e != ("line", 0, 2000)));
        assert_eq!(first[8], ("line", 0, 2000));
    }

    #[test]
    fn restore_model_order_rejects_counts_that_do_not_match_model() {
        let mut b = NativeDrawingBuilder::new(&Map::new()).unwrap();
        b.push_chunk(vec![
            json!({"type":"center_mark", "center":[0,0], "radius":10, "size":-1}),
            json!({"type":"line", "from":[0,0], "to":[1,0]}),
        ])
        .unwrap();
        // The deferred item was not added: the Model holds only the immediate line.
        let err = b.restore_model_order(&[6]).unwrap_err();
        assert!(err.message().contains("unexpected Model handle count"), "{}", err.message());
        let err = b.restore_model_order(&[]).unwrap_err();
        assert!(err.message().contains("unexpected deferred item count"), "{}", err.message());
        let model = |b: &NativeDrawingBuilder| b.doc.block_records.get("*Model_Space").unwrap().entity_handles.clone();
        let before = model(&b);
        assert!(b.restore_model_order(&[6]).is_err());
        assert_eq!(model(&b), before);
    }

    /// The Model limit counts each center-mark line, when pushed and when saved alike.
    #[test]
    fn max_entities_counts_center_mark_lines_at_push_and_save() {
        let builder = |max: usize| {
            NativeDrawingBuilder::new(json!({"max_entities": max}).as_object().unwrap()).unwrap()
        };
        let line = json!({"type":"line", "from":[0,0], "to":[10,0]});
        let mark = |size: f64| json!({"type":"center_mark", "center":[0,0], "radius":300, "size": size});
        let tmp = tempfile::tempdir().unwrap();
        let out = |name: &str| tmp.path().join(name).to_string_lossy().into_owned();
        // Exactly at the limit: a line and two mark lines fit three; with four center lines, seven.
        for (max, size, name) in [(3, 60., "two.dxf"), (7, -60., "six.dxf")] {
            let mut b = builder(max);
            b.push_chunk(vec![line.clone(), mark(size)]).unwrap();
            let res = b.save(&out(name), None).unwrap_or_else(|e| panic!("{name}: {e}"));
            assert_eq!(res["entities_created"], max, "{name}");
        }
        // One over: refused when pushed, not only after the whole session was built.
        for (max, size) in [(2, 60.), (6, -60.)] {
            let mut b = builder(max);
            let err = b.push_chunk(vec![line.clone(), mark(size)]).unwrap_err();
            assert_eq!(err, format!("drawing exceeds max_entities ({max})"));
            assert_eq!((b.immediate_count, b.deferred.len()), (1, 0));
        }
        // A mark that takes its radius from `of` counts only its two mark lines when
        // pushed; save, which knows the radius, stays the authority for its center lines.
        let of = vec![
            json!({"type":"circle", "id":"c", "center":[0,0], "radius":300}),
            json!({"type":"center_mark", "of":"c", "size":-60}),
        ];
        let mut b = builder(3);
        b.push_chunk(of.clone()).unwrap();
        let err = b.save(&out("of3.dxf"), None).unwrap_err();
        assert!(err.contains("maximum 3 generated Model entities"), "{err}");
        let mut b = builder(7);
        b.push_chunk(of).unwrap();
        assert_eq!(b.save(&out("of7.dxf"), None).unwrap()["entities_created"], 7);
    }

    #[test]
    fn planned_objects_never_exceed_what_a_center_mark_draws() {
        use super::super::center_mark::planned_objects as planned;
        assert_eq!(planned(&json!({"type":"line", "from":[0,0], "to":[1,0]})), 1);
        assert_eq!(planned(&json!({"type":"center_mark", "radius":300, "size":-60})), 6);
        // No room for center lines inside a circle no larger than the mark.
        assert_eq!(planned(&json!({"type":"center_mark", "radius":60, "size":-60})), 2);
        assert_eq!(planned(&json!({"type":"center_mark", "radius":300, "size":60})), 2);
        // Unknown until save: the radius of `of`, or the size from the style.
        assert_eq!(planned(&json!({"type":"center_mark", "of":"c", "size":-60})), 2);
        assert_eq!(planned(&json!({"type":"center_mark", "radius":300})), 2);
        assert_eq!(planned(&json!({"type":"center_mark", "radius":f64::MAX, "size":f64::MIN})), 2);
    }

    #[test]
    fn streamed_save_includes_dimension_graphics_in_header_and_view() {
        let spec = json!({
            "units": "mm", "dimension_height": 168,
            "entities": [
                {"type": "line", "id": "L", "from": [0, 0], "to": [10000, 0]},
                {"type": "dimension", "id": "D", "axis": "x", "from": [0, 0], "to": [10000, 0], "offset": 740}
            ]
        });
        let dir = tempfile::tempdir().unwrap();
        let ordinary = dir.path().join("ordinary.dxf");
        let streamed = dir.path().join("streamed.dxf");
        let expected = super::super::create(&spec, &ordinary.to_string_lossy()).unwrap();
        let mut b = NativeDrawingBuilder::new(spec.as_object().unwrap()).unwrap();
        b.push_chunk(spec["entities"].as_array().unwrap().clone()).unwrap();
        let actual = b.save(&streamed.to_string_lossy(), None).unwrap();
        assert_eq!(actual["bbox"], expected["bbox"]);
        let read = acadrust::DxfReader::from_file(&streamed).unwrap().read().unwrap();
        let top = read.header.model_space_extents_max.y;
        assert!(top > 740.0);
        assert_eq!(top, document::model_extents(&read).unwrap()[3]);
        assert_eq!(read.vports.get("*Active").unwrap().view_center.y, top * 0.5);
    }

    fn check_insert_extents(doc: &CadDocument, expected: [f64; 4]) {
        let handles = &doc.block_records.get("*Model_Space").unwrap().entity_handles;
        let top: Vec<_> = handles.iter().map(|&h| doc.get_entity(h).unwrap()).collect();
        let layers = cad_kernel::expander::build_layer_states(doc);
        for actual in [
            fast_model_extents(doc).unwrap(),
            fast_visible_layout_extents(doc, "Model", &top, &layers).unwrap(),
            extents_of(doc, handles).unwrap().unwrap(),
        ] {
            for (a, b) in actual.into_iter().zip(expected) {
                assert!(
                    (a - b).abs() <= cad_kernel::ScaleContext::coord_eq_eps(a, b),
                    "actual={actual:?}, expected={expected:?}"
                );
            }
        }
    }

    #[test]
    fn rotated_insert_projects_geometry_instead_of_empty_box_corners() {
        let cases = [
            json!({"type": "line", "from": [0, 0], "to": [100, 100]}),
            json!({"type": "circle", "center": [50, 20], "radius": 10}),
            json!({"type": "polyline", "points": [[0, 0], [40, 60], [100, 100]]}),
            json!({"type": "text", "at": [5, 10], "value": "NOTE", "height": 5, "rotation_deg": 45}),
        ];
        for entity in cases {
            let mut b = NativeDrawingBuilder::new(&Map::new()).unwrap();
            b.define_block(&json!({"name": "ITEM", "entities": [entity]})).unwrap();
            b.push_chunk(vec![json!({
                "type": "insert", "block": "ITEM", "at": [0, 0], "rotation_deg": -45
            })]).unwrap();
            let expected = document::model_extents(&b.doc).unwrap();
            check_insert_extents(&b.doc, expected);
            assert_eq!(b.obstacles(), &[expected]);
        }
    }

    #[test]
    fn cached_extents_do_not_leak_between_placements_of_the_same_block() {
        let mut b = NativeDrawingBuilder::new(&Map::new()).unwrap();
        b.define_block(&json!({"name": "DISK", "entities": [
            {"type": "circle", "center": [0, 0], "radius": 10}
        ]})).unwrap();
        b.push_chunk(vec![
            json!({"type": "insert", "block": "DISK", "at": [0, 0]}),
            json!({"type": "insert", "block": "DISK", "at": [100, 50],
                   "rotation_deg": 45, "scale_x": -2, "scale_y": 1}),
        ]).unwrap();
        // The projected radius of the rotated ellipse along either axis is sqrt((20² + 10²) / 2).
        let radius = 250_f64.sqrt();
        check_insert_extents(&b.doc, [-10.0, -10.0, 100.0 + radius, 50.0 + radius]);
    }

    #[test]
    fn nested_rotated_minsert_uses_the_composed_transform_at_grid_extremes() {
        let mut b = NativeDrawingBuilder::new(&Map::new()).unwrap();
        b.define_block(&json!({"name": "BAR", "entities": [
            {"type": "line", "from": [0, 0], "to": [100, 100]}
        ]})).unwrap();
        b.define_block(&json!({"name": "PANEL", "entities": [
            {"type": "insert", "block": "BAR", "at": [0, 0], "rotation_deg": 45}
        ]})).unwrap();
        b.push_chunk(vec![json!({
            "type": "insert", "block": "PANEL", "at": [10, 20], "rotation_deg": -45
        })]).unwrap();
        check_insert_extents(&b.doc, [10.0, 20.0, 110.0, 120.0]);
        let h = b.doc.block_records.get("*Model_Space").unwrap().entity_handles[0];
        let insert = cad_kernel::expander::as_insert_mut(b.doc.get_entity_mut(h).unwrap()).unwrap();
        insert.row_count = 3;
        insert.column_count = 4;
        insert.row_spacing = -80.0;
        insert.column_spacing = 150.0;
        check_insert_extents(&b.doc, document::model_extents(&b.doc).unwrap());
    }

    #[test]
    fn nested_rotated_dimension_array_projects_points_before_extrema() {
        let mut b = NativeDrawingBuilder::new(&Map::new()).unwrap();
        b.define_block(&json!({"name": "MEASURED", "entities": [
            {"type": "dimension", "axis": "x", "from": [0, 0], "to": [100, 0],
             "offset": 10, "text_middle_point": [50, 80]}
        ]})).unwrap();
        b.define_block(&json!({"name": "PARENT", "entities": [
            {"type": "insert", "block": "MEASURED", "at": [10, 20]}
        ]})).unwrap();
        b.push_chunk(vec![json!({
            "type": "insert", "block": "PARENT", "at": [100, 200], "rotation_deg": 35
        })]).unwrap();
        assert_eq!(b.obstacles(), &[document::model_extents(&b.doc).unwrap()]);
        let h = b.doc.block_records.get("*Model_Space").unwrap().entity_handles[0];
        let insert = cad_kernel::expander::as_insert_mut(b.doc.get_entity_mut(h).unwrap()).unwrap();
        insert.row_count = 3;
        insert.column_count = 4;
        insert.row_spacing = -120.0;
        insert.column_spacing = 200.0;
        assert_eq!(fast_model_extents(&b.doc).unwrap(), document::model_extents(&b.doc).unwrap());
    }

    #[test]
    fn push_chunk_accepts_field_aliases() {
        let mut opts = Map::new();
        opts.insert("units".into(), json!("mm"));
        let mut b = NativeDrawingBuilder::new(&opts).unwrap();
        b.push_chunk(vec![
            json!({"type": "line", "start": [0.0, 0.0], "end": [100.0, 50.0]}),
            json!({"type": "dimension", "axis": "x", "start": [0.0, 0.0], "end": [240.0, 0.0], "offset": 20.0}),
        ])
        .unwrap();
        // The line is written at once; the dimension is deferred and sets the default height.
        assert_eq!((b.immediate_count, b.deferred.len()), (1, 1));
        assert_eq!(settings::infer_dimension_height(&b.deferred), 10.0);
    }

    #[test]
    fn opt_in_max_entities_validates_bounds_and_summary_return() {
        assert_eq!(
            parse_drawing_limits(None, None).unwrap(),
            (super::super::MAX_DRAWING_ENTITIES, DEFAULT_GEOM_BUDGET)
        );
        assert_eq!(
            parse_drawing_limits(Some(500_000), None).unwrap(),
            (500_000, 5_000_000)
        );
        assert!(parse_drawing_limits(Some(500_001), None).is_err());

        let mut opts = Map::new();
        opts.insert("units".into(), json!("mm"));
        let mut b = NativeDrawingBuilder::new(&opts).unwrap();
        b.push_chunk(vec![
            json!({"type": "dimension", "mode": "linear", "axis": "x", "from": [0.0, 0.0], "to": [600.0, 0.0], "offset": 40.0}),
            json!({"type": "dimension", "mode": "linear", "axis": "x", "from": [0.0, 0.0], "to": [240.0, 0.0], "offset": 20.0}),
            json!({"type": "line", "from": [0.0, 0.0], "to": [600.0, 0.0]}),
        ])
        .unwrap();
        let td = tempfile::tempdir().unwrap();
        let out = td.path().join("native.dxf");
        let res = b.save(&out.to_string_lossy(), None).unwrap();
        assert_eq!(res["ok"], true);
        assert_eq!(res["entities_created"], 3);
        assert_eq!(res["readback_verified"], true);
        assert_eq!(res["entities_omitted"], true);
    }

    #[test]
    fn a_builder_can_be_saved_again_and_stays_unchanged() {
        let mut b = NativeDrawingBuilder::new(&Map::new()).unwrap();
        b.define_block(&json!({"name": "MARK", "entities": [
            {"type": "circle", "center": [0, 0], "radius": 2}
        ]})).unwrap();
        b.push_chunk(vec![
            json!({"type": "line", "id": "a", "from": [0, 0], "to": [100, 0]}),
            json!({"type": "line", "id": "b", "from": [0, 5], "to": [100, 5]}),
            json!({"type": "circle", "center": [50, 50], "radius": 5}),
            json!({"type": "insert", "block": "MARK", "at": [10, 10]}),
            json!({"type": "dimension", "axis": "x", "from": [0, 0], "to": [100, 0], "offset": 9}),
        ]).unwrap();
        b.push_ops(
            vec![
                json!({"op": "draw_order", "handles": ["b"], "to": "back"}),
                json!({"op": "rename_block", "old_name": "MARK", "new_name": "SIGN"}),
            ],
            None,
        ).unwrap();
        let td = tempfile::tempdir().unwrap();
        let path = |name: &str| td.path().join(name).to_string_lossy().into_owned();
        assert!(b.clone().save(&path("a.dxf"), json!({"version": "AC9999"}).as_object()).is_err());
        let before = (b.doc.entities().count(), b.deferred.len(), b.operations.len());
        let first = b.clone().save(&path("a.dxf"), None).unwrap();
        for name in ["b.dxf", "c.dwg"] {
            let next = b.clone().save(&path(name), None).unwrap();
            assert_eq!(next["entities_created"], first["entities_created"], "{name}");
            assert_eq!(next["bbox"], first["bbox"], "{name}");
        }
        assert_eq!((b.doc.entities().count(), b.deferred.len(), b.operations.len()), before);
        assert!(b.doc.block_records.contains("MARK"));
        let read = |name: &str| acadrust::DxfReader::from_file(path(name)).unwrap().read().unwrap();
        let (a, b) = (read("a.dxf"), read("b.dxf"));
        assert!(b.block_records.contains("SIGN") && !b.block_records.contains("MARK"));
        let entities = |doc: &CadDocument| doc.entities().map(|e| format!("{e:?}")).collect::<Vec<_>>();
        assert_eq!(entities(&a), entities(&b));
    }

    #[test]
    fn a_rejected_object_gives_its_geometry_budget_back() {
        let opts = json!({"max_geometry_budget": 6000});
        let mut b = NativeDrawingBuilder::new(opts.as_object().unwrap()).unwrap();
        let points: Vec<_> = (0..4000).map(|i| json!([i, i % 2])).collect();
        let shape = json!({"type": "polyline", "points": points, "linetype": "LONG"});
        for _ in 0..3 {
            assert!(b.push_chunk(vec![shape.clone()]).unwrap_err().contains("unknown linetype"));
        }
        b.configure(json!({"linetypes": [{"name": "LONG", "pattern": [10, -5]}]}).as_object().unwrap())
            .unwrap();
        assert_eq!(b.push_chunk(vec![shape.clone()]).unwrap(), 1);
        assert!(b.push_chunk(vec![shape]).unwrap_err().contains("geometry budget"));
    }

    #[test]
    fn a_failed_block_is_removed() {
        let mut b = NativeDrawingBuilder::new(&Map::new()).unwrap();
        let counts = |b: &NativeDrawingBuilder| {
            (b.doc.block_records.len(), b.doc.entities().count(), b.block_count, b.retained_entities())
        };
        let before = counts(&b);
        let spec = json!({"name": "MARK", "entities": [
            {"type": "dimension", "axis": "x", "from": [0, 0], "to": [4, 0], "offset": 3},
            {"type": "line", "from": [0, 0], "to": [4, 0], "linetype": "LONG"}
        ]});
        assert!(b.define_block(&spec).unwrap_err().contains("LONG"));
        assert_eq!(counts(&b), before);
        b.configure(json!({"linetypes": [{"name": "LONG", "pattern": [10, -5]}]}).as_object().unwrap())
            .unwrap();
        b.define_block(&spec).unwrap();
        assert_eq!((b.block_count, b.retained_entities()), (1, 2));
    }

    #[test]
    fn define_block_counts_against_max_entities() {
        let mut opts = Map::new();
        opts.insert("units".into(), json!("mm"));
        opts.insert("max_entities".into(), json!(3));
        let mut b = NativeDrawingBuilder::new(&opts).unwrap();
        b.define_block(&json!({
            "name": "B1",
            "entities": [
                {"type": "line", "from": [0.0, 0.0], "to": [1.0, 0.0]},
                {"type": "line", "from": [0.0, 1.0], "to": [1.0, 1.0]}
            ]
        }))
        .unwrap();
        let err = b
            .define_block(&json!({
                "name": "B2",
                "entities": [
                    {"type": "line", "from": [0.0, 2.0], "to": [1.0, 2.0]},
                    {"type": "line", "from": [0.0, 3.0], "to": [1.0, 3.0]}
                ]
            }))
            .unwrap_err();
        assert!(err.contains("max_entities"), "unexpected err: {err}");
    }

    #[test]
    fn fast_extents_memoizes_nested_rotated_and_minsert_blocks() {
        let mut opts = Map::new();
        opts.insert("units".into(), json!("mm"));
        let mut b = NativeDrawingBuilder::new(&opts).unwrap();
        b.define_block(&json!({
            "name": "UNIT_BAR",
            "entities": [{"type": "line", "from": [0.0, 0.0], "to": [10.0, 0.0]}]
        }))
        .unwrap();
        b.push_chunk(vec![
            json!({"type": "insert", "block": "UNIT_BAR", "at": [100.0, 0.0], "rotation_deg": 90.0}),
            json!({"type": "insert", "block": "UNIT_BAR", "at": [0.0, 50.0]}),
            json!({"type": "insert", "block": "UNIT_BAR", "at": [0.0, 0.0]}),
        ])
        .unwrap();
        let ms_handles = b.doc.block_records.get("*Model_Space").unwrap().entity_handles.clone();
        let mut insert_idx = 0usize;
        for h in ms_handles {
            if let Some(EntityType::Insert(ins)) = b.doc.get_entity_mut(h) {
                insert_idx += 1;
                if insert_idx == 2 {
                    ins.row_count = 2;
                    ins.row_spacing = 20.0;
                } else if insert_idx == 3 {
                    ins.column_count = 3;
                    ins.column_spacing = 15.0;
                }
            }
        }
        let ext = fast_model_extents(&b.doc).unwrap();
        assert!((ext[0] - 0.0).abs() < 1e-6, "xmin={}", ext[0]);
        assert!((ext[1] - 0.0).abs() < 1e-6, "ymin={}", ext[1]);
        assert!((ext[2] - 100.0).abs() < 1e-6, "xmax={}", ext[2]);
        assert!((ext[3] - 70.0).abs() < 1e-6, "ymax={}", ext[3]);
    }

    /// One full-size MINSERT grid (200 x 200 cells) of a block holding `lines` lines.
    fn dense_minsert_extents(lines: usize) -> Result<[f64; 4], String> {
        let mut opts = Map::new();
        opts.insert("units".into(), json!("mm"));
        let mut b = NativeDrawingBuilder::new(&opts).unwrap();
        let bars: Vec<Value> = (0..lines)
            .map(|_| json!({"type": "line", "from": [0.0, 0.0], "to": [1.0, 0.5]}))
            .collect();
        b.define_block(&json!({ "name": "DENSE", "entities": bars })).unwrap();
        b.push_chunk(vec![json!({"type": "insert", "block": "DENSE", "at": [0.0, 0.0]})])
            .unwrap();
        let handles = b.doc.block_records.get("*Model_Space").unwrap().entity_handles.clone();
        for h in handles {
            if let Some(EntityType::Insert(ins)) = b.doc.get_entity_mut(h) {
                (ins.row_count, ins.column_count) =
                    (cad_kernel::MAX_MINSERT_DIM, cad_kernel::MAX_MINSERT_DIM);
                (ins.row_spacing, ins.column_spacing) = (2.0, 2.0);
            }
        }
        fast_model_extents(&b.doc)
    }

    #[test]
    fn extents_share_the_kernel_expansion_ceiling_373() {
        // 60 * 40,000 = 2.4M: above the former 2M cap, below the kernel's 4M.
        let ext = dense_minsert_extents(60).unwrap();
        for (got, want) in ext.into_iter().zip([0.0, 0.0, 399.0, 398.5]) {
            assert!((got - want).abs() < 1e-6, "{ext:?}");
        }
        // 110 * 40,000 = 4.4M stays refused.
        let err = dense_minsert_extents(110).unwrap_err();
        assert!(err.contains("extents walk exceeded"), "unexpected err: {err}");
    }

    /// Visible extents of block TOP inserted at (100, 0). TOP holds a row of three inserts of
    /// SITE, 50 apart. The first insert found in `clipped` gets the boundary.
    fn clipped_extents(clipped: &str, [x0, y0, x1, y1]: [f64; 4], inverted: bool) -> [f64; 4] {
        let mut b = NativeDrawingBuilder::new(&Map::new()).unwrap();
        b.define_block(&json!({"name": "SITE", "entities": [
            {"type": "line", "from": [0.0, 0.0], "to": [10.0, 40.0]},
            {"type": "line", "from": [0.0, -37398000.0], "to": [10.0, -37398000.0]},
            {"type": "circle", "center": [2.0, 2.0], "radius": 4.0}
        ]}))
        .unwrap();
        b.define_block(&json!({"name": "TOP", "entities": [
            {"type": "insert", "block": "SITE", "at": [0.0, 0.0]}
        ]}))
        .unwrap();
        b.push_chunk(vec![json!({"type": "insert", "block": "TOP", "at": [100.0, 0.0]})]).unwrap();
        let mut doc = b.doc;
        let first = |doc: &CadDocument, block: &str| {
            doc.block_records.get(block).unwrap().entity_handles[0]
        };
        let row = first(&doc, "TOP");
        if let Some(EntityType::Insert(ins)) = doc.get_entity_mut(row) {
            (ins.column_count, ins.column_spacing) = (3, 50.0);
        }
        let insert = first(&doc, clipped);
        let ring = [[x0, y0], [x1, y0], [x1, y1], [x0, y1]];
        crate::scene_ir::add_xclip_to_insert(
            &mut doc,
            insert,
            ring.map(|[x, y]| acadrust::types::Vector2::new(x, y)).to_vec(),
            inverted,
        );
        let states = cad_kernel::expander::build_layer_states(&doc);
        let model = doc.block_records.get("*Model_Space").unwrap();
        let top: Vec<_> = model.entity_handles.iter().filter_map(|h| doc.get_entity(*h)).collect();
        fast_visible_layout_extents(&doc, "Model", &top, &states).unwrap()
    }

    #[test]
    fn visible_extents_stop_at_the_xclip_boundary_373() {
        let near = [0.0, 0.0, 8.0, 20.0];
        // Each cell of the row carries its own boundary, which cuts the line and the circle.
        assert_eq!(clipped_extents("TOP", near, false), [100.0, 0.0, 206.0, 20.0]);
        // The boundary of an outer insert applies to the blocks in it.
        assert_eq!(clipped_extents("*Model_Space", near, false), [100.0, 0.0, 106.0, 20.0]);
        // Only the middle cell of the row is left, whole.
        let middle = [40.0, -10.0, 80.0, 50.0];
        assert_eq!(clipped_extents("*Model_Space", middle, false), [148.0, -2.0, 160.0, 40.0]);
        // An inverted boundary hides what is inside it.
        let far = [-10.0, -37398010.0, 200.0, -37397990.0];
        assert_eq!(clipped_extents("*Model_Space", far, true), [98.0, -2.0, 210.0, 40.0]);
        assert_eq!(clipped_extents("TOP", far, true), [98.0, -2.0, 210.0, 40.0]);
    }

    /// Visible extents of a block reference in block TOP, which is inserted at the origin. Its
    /// block has a line from (0, 0) to (10, 0) on layer "0", and its attribute covers
    /// (100, 50) to (125.5, 55). `change` edits that reference.
    fn attribute_extents(change: impl FnOnce(&mut CadDocument, Handle)) -> Result<[f64; 4], String> {
        let mut b = NativeDrawingBuilder::new(&Map::new()).unwrap();
        b.define_block(&json!({"name": "ITEM", "entities": [
            {"type": "line", "from": [0.0, 0.0], "to": [10.0, 0.0]},
            {"type": "attdef", "tag": "NOTE", "at": [100.0, 50.0], "height": 5.0}
        ]}))
        .unwrap();
        b.define_block(&json!({"name": "TOP", "entities": [
            {"type": "insert", "block": "ITEM", "at": [0.0, 0.0], "attributes": {"NOTE": "FAR VALUE"}}
        ]}))
        .unwrap();
        b.push_chunk(vec![json!({"type": "insert", "block": "TOP", "at": [0.0, 0.0]})]).unwrap();
        let mut doc = b.doc;
        let mut off = Layer::new("OFF");
        off.flags.off = true;
        doc.layers.add(off).unwrap();
        doc.layers.add(Layer::new("ON")).unwrap();
        let reference = doc.block_records.get("TOP").unwrap().entity_handles[0];
        change(&mut doc, reference);
        let states = cad_kernel::expander::build_layer_states(&doc);
        let model = doc.block_records.get("*Model_Space").unwrap();
        let top: Vec<_> = model.entity_handles.iter().filter_map(|h| doc.get_entity(*h)).collect();
        fast_visible_layout_extents(&doc, "Model", &top, &states)
    }

    #[test]
    fn visible_extents_include_the_attributes_that_are_shown_779() {
        let edited = |edit: fn(&mut acadrust::entities::Insert)| {
            attribute_extents(|doc, h| match doc.get_entity_mut(h) {
                Some(EntityType::Insert(ins)) => edit(ins),
                other => panic!("no block reference: {other:?}"),
            })
        };
        let (line, note) = ([0.0, 0.0, 10.0, 0.0], [100.0, 50.0, 125.5, 55.0]);
        assert_eq!(edited(|_| ()).unwrap(), [0.0, 0.0, 125.5, 55.0]);
        assert_eq!(edited(|ins| ins.attributes[0].flags.invisible = true).unwrap(), line);
        assert_eq!(edited(|ins| ins.attributes[0].common.invisible = true).unwrap(), line);
        assert_eq!(edited(|ins| ins.attributes[0].common.layer = "OFF".into()).unwrap(), line);
        // A layer that is off hides the attribute on layer "0" with the rest, but not one that
        // has a layer of its own.
        assert!(edited(|ins| ins.common.layer = "OFF".into()).is_err());
        let own_layer = edited(|ins| {
            ins.common.layer = "OFF".into();
            ins.attributes[0].common.layer = "ON".into();
        });
        assert_eq!(own_layer.unwrap(), note);
    }

    #[test]
    fn only_the_boundary_of_an_outer_insert_cuts_attributes_779() {
        let clipped = |outer: bool, [x, y]: [f64; 2]| {
            attribute_extents(|doc, h| {
                let model = doc.block_records.get("*Model_Space").unwrap().entity_handles[0];
                let ring = [[0.0, -5.0], [x, -5.0], [x, y], [0.0, y]];
                crate::scene_ir::add_xclip_to_insert(
                    doc,
                    if outer { model } else { h },
                    ring.map(|[x, y]| acadrust::types::Vector2::new(x, y)).to_vec(),
                    false,
                );
            })
            .unwrap()
        };
        assert_eq!(clipped(false, [5.0, 5.0]), [0.0, 0.0, 125.5, 55.0]);
        assert_eq!(clipped(true, [5.0, 5.0]), [0.0, 0.0, 5.0, 0.0]);
        assert_eq!(clipped(true, [110.0, 52.0]), [0.0, 0.0, 110.0, 52.0]);
    }

    /// A drawing with `blocks` and the Model references in `top`. Each `(index, block)` of `nest`
    /// moves the reference at that index of `top` into `block`, which the builder refuses when it
    /// makes a cycle or passes the depth limit. The references left in Model are put on a layer
    /// that is off and returned in order.
    fn off_reference_doc(blocks: Vec<Value>, top: Vec<Value>, nest: &[(usize, &str)]) -> (CadDocument, Vec<Handle>) {
        let mut b = NativeDrawingBuilder::new(&Map::new()).unwrap();
        for block in blocks {
            b.define_block(&block).unwrap();
        }
        b.push_chunk(top).unwrap();
        let mut doc = b.doc;
        let mut off = Layer::new("OFF_REFS");
        off.flags.off = true;
        doc.layers.add(off).unwrap();
        let handles = doc.block_records.get("*Model_Space").unwrap().entity_handles.clone();
        let moved: Vec<Handle> = nest.iter().map(|&(i, _)| handles[i]).collect();
        for &(i, block) in nest {
            doc.block_records.get_mut(block).unwrap().entity_handles.push(handles[i]);
        }
        doc.block_records.get_mut("*Model_Space").unwrap().entity_handles.retain(|h| !moved.contains(h));
        let kept: Vec<Handle> = handles.into_iter().filter(|h| !moved.contains(h)).collect();
        for &h in &kept {
            match doc.get_entity_mut(h) {
                Some(EntityType::Insert(ins)) => ins.common.layer = "OFF_REFS".into(),
                other => panic!("no block reference: {other:?}"),
            }
        }
        (doc, kept)
    }

    /// Bounds of the OFF references `refs`, framed in order by one walk that shares its cache.
    fn off_reference_bounds(doc: &CadDocument, refs: &[Handle]) -> Vec<Option<(f64, f64, f64, f64)>> {
        off_reference_bounds_within(doc, refs, EXTENTS_MAX_EXPANDED)
    }

    /// `off_reference_bounds` with a walk that gives up past `max_walked` entities a reference.
    fn off_reference_bounds_within(
        doc: &CadDocument,
        refs: &[Handle],
        max_walked: usize,
    ) -> Vec<Option<(f64, f64, f64, f64)>> {
        let decode = DocDecodeCtx::from_doc(doc, None);
        let layers = cad_kernel::expander::build_layer_states(doc);
        let mut off = OffInsertBounds::new(doc, &decode, &layers);
        let mut walk = ExtentsCtx::new(doc, &decode, Some(&layers));
        walk.skip_unexpandable = true;
        walk.max_walked = max_walked;
        off.walk = Some(walk);
        refs.iter()
            .map(|&h| {
                let ent = doc.get_entity(h).unwrap();
                off.bounds(ent, crate::scene_ir::SceneMat2D::identity(), None).unwrap()
            })
            .collect()
    }

    #[test]
    fn off_reference_bounds_do_not_reuse_a_subtree_cut_at_a_cycle() {
        // A holds a far line and a reference to B; B holds a near line and a reference to A.
        let far = json!({"type": "line", "layer": "SHOWN", "from": [1000.0, 1000.0], "to": [1001.0, 1001.0]});
        let near = json!({"type": "line", "layer": "SHOWN", "from": [0.0, 0.0], "to": [1.0, 1.0]});
        let (doc, refs) = off_reference_doc(
            vec![
                json!({"name": "A", "entities": [far]}),
                json!({"name": "B", "entities": [near, {"type": "insert", "block": "A", "at": [0.0, 0.0]}]}),
            ],
            vec![
                json!({"type": "insert", "block": "B", "at": [0.0, 0.0]}),
                json!({"type": "insert", "block": "A", "at": [0.0, 0.0]}),
                json!({"type": "insert", "block": "B", "at": [0.0, 0.0]}),
            ],
            &[(0, "A")],
        );
        // Each reference draws both lines and skips only the reference back into itself, so B
        // must not reuse the B walked inside A, which had A cut away.
        let whole = Some((0.0, 0.0, 1001.0, 1001.0));
        assert_eq!(off_reference_bounds(&doc, &refs), [whole, whole]);
        assert_eq!(off_reference_bounds(&doc, &refs[1..]), [whole]);
        assert_eq!(off_reference_bounds(&doc, &[refs[1], refs[1], refs[0]]), [whole, whole, whole]);
    }

    #[test]
    fn off_reference_bounds_cut_a_cached_subtree_at_the_depth_limit() {
        // P holds a line and a chain C10 -> ... -> C0 down to another line; F60 -> ... -> F1 holds
        // a line, and F1 refers to P, so the chain passes the depth limit below F60.
        let line = |[x, y]: [f64; 2]| json!({"type": "line", "layer": "SHOWN", "from": [x, y], "to": [x + 1.0, y + 1.0]});
        let insert = |block: String| json!({"type": "insert", "block": block, "at": [0.0, 0.0]});
        let mut blocks = vec![json!({"name": "C0", "entities": [line([-50.0, -50.0])]})];
        blocks.extend((1..=10).map(|i| json!({"name": format!("C{i}"), "entities": [insert(format!("C{}", i - 1))]})));
        blocks.push(json!({"name": "P", "entities": [line([5.0, 5.0]), insert("C10".into())]}));
        blocks.push(json!({"name": "F1", "entities": [line([100.0, 0.0])]}));
        blocks.extend((2..=60).map(|i| json!({"name": format!("F{i}"), "entities": [insert(format!("F{}", i - 1))]})));
        let (doc, refs) = off_reference_doc(
            blocks,
            vec![insert("P".into()), insert("P".into()), insert("F60".into())],
            &[(0, "F1")],
        );
        // P enters level 60 below F60, so of P only its own line and C10..C8 stay within the limit.
        let shallow = Some((-50.0, -50.0, 6.0, 6.0));
        let deep = Some((5.0, 0.0, 101.0, 6.0));
        assert_eq!(off_reference_bounds(&doc, &refs[1..]), [deep]);
        // P walked whole at the top must not fail or drop F60 when reached past the limit.
        assert_eq!(off_reference_bounds(&doc, &refs), [shallow, deep]);
        // A cut P is not cached either, so P at the top stays whole after it.
        assert_eq!(off_reference_bounds(&doc, &[refs[1], refs[0]]), [deep, shallow]);
    }

    /// Leave in `block` only the references moved into it by `off_reference_doc`.
    fn keep_only_moved(doc: &mut CadDocument, block: &str) {
        doc.block_records.get_mut(block).unwrap().entity_handles.remove(0);
    }

    fn line_at_origin() -> Value {
        json!({"type": "line", "layer": "SHOWN", "from": [0.0, 0.0], "to": [1.0, 1.0]})
    }

    fn insert_of(block: &str) -> Value {
        json!({"type": "insert", "block": block, "at": [0.0, 0.0]})
    }

    #[test]
    fn off_reference_bounds_walk_a_subtree_cut_at_a_cycle_once_per_context() {
        // L0 refers to itself and each Lk refers to Lk-1 twice, down 40 levels below T. Every Lk
        // is cut at the same cycle, so it is walked once rather than once for each of 2^k paths.
        let mut blocks = vec![json!({"name": "L0", "entities": [line_at_origin()]})];
        blocks.extend((1..=40).map(|k| json!({"name": format!("L{k}"), "entities": [insert_of(&format!("L{}", k - 1))]})));
        blocks.push(json!({"name": "T", "entities": [line_at_origin(), insert_of("L40")]}));
        let (mut doc, refs) = off_reference_doc(blocks, vec![insert_of("L0"), insert_of("T")], &[(0, "L0")]);
        keep_only_moved(&mut doc, "L0");
        for k in 1..=40 {
            let block = doc.block_records.get_mut(&format!("L{k}")).unwrap();
            let child = block.entity_handles[0];
            block.entity_handles.push(child);
        }
        let line = Some((0.0, 0.0, 1.0, 1.0));
        assert_eq!(off_reference_bounds_within(&doc, &refs, 1_000), [line]);
        assert_eq!(off_reference_bounds(&doc, &[refs[0], refs[0]]), [line, line]);
    }

    #[test]
    fn off_reference_bounds_give_up_on_a_walk_past_its_budget() {
        // Each Lk reaches Lk-1 through both Ak and Bk, and L0 refers back to T at the top, so each
        // of the 2^12 paths walks the cut subtree with other blocks above it.
        let mut blocks = vec![json!({"name": "L0", "entities": [line_at_origin()]})];
        for k in 1..=12 {
            let below = format!("L{}", k - 1);
            blocks.push(json!({"name": format!("A{k}"), "entities": [insert_of(&below)]}));
            blocks.push(json!({"name": format!("B{k}"), "entities": [insert_of(&below)]}));
            blocks.push(json!({"name": format!("L{k}"), "entities": [insert_of(&format!("A{k}")), insert_of(&format!("B{k}"))]}));
        }
        blocks.push(json!({"name": "T", "entities": [line_at_origin(), insert_of("L12")]}));
        let (mut doc, refs) = off_reference_doc(blocks, vec![insert_of("T"), insert_of("T")], &[(0, "L0")]);
        keep_only_moved(&mut doc, "L0");
        let line = Some((0.0, 0.0, 1.0, 1.0));
        assert_eq!(off_reference_bounds(&doc, &refs), [line]);
        // Past the budget the reference adds no box, each time it is framed, instead of walking
        // every path; a budget above the real walk frames it.
        assert_eq!(off_reference_bounds_within(&doc, &[refs[0], refs[0]], 1_000), [None, None]);
        assert_eq!(off_reference_bounds_within(&doc, &refs, 100_000), [line]);
    }

    /// The box `rotated_layout_entity_bbox` gives the reference `h` on `layer`, a quarter turn.
    fn quarter_turned_box(doc: &mut CadDocument, h: Handle, layer: &str) -> Option<(f64, f64, f64, f64)> {
        match doc.get_entity_mut(h) {
            Some(EntityType::Insert(ins)) => ins.common.layer = layer.into(),
            other => panic!("no block reference: {other:?}"),
        }
        let doc = &*doc;
        let decode = DocDecodeCtx::from_doc(doc, None);
        let layers = cad_kernel::expander::build_layer_states(doc);
        let blk_bboxes = crate::compute_block_bboxes(doc, &layers);
        let anno_scale = cad_enablers::document_annotation_scale(doc).name;
        let mut off = OffInsertBounds::new(doc, &decode, &layers);
        let e = doc.get_entity(h).unwrap();
        rotated_layout_entity_bbox(&mut off, e, &blk_bboxes, &build_xclip_index(doc), &anno_scale, (0.0, 1.0)).unwrap()
    }

    #[test]
    fn rotated_layout_boxes_frame_an_off_reference_by_what_it_draws() {
        // B holds a short line on a visible layer and a long one on layer 0, which takes the
        // layer of the reference.
        let shown = json!({"type": "line", "layer": "SHOWN", "from": [0.0, 0.0], "to": [10.0, 5.0]});
        let zero = json!({"type": "line", "layer": "0", "from": [0.0, 0.0], "to": [1000.0, 0.0]});
        let (mut doc, refs) = off_reference_doc(vec![json!({"name": "B", "entities": [shown, zero]})], vec![insert_of("B")], &[]);
        let mut frozen = Layer::new("FROZEN_REFS");
        frozen.flags.frozen = true;
        doc.layers.add(frozen).unwrap();
        // A quarter turn takes (x, y) to (-y, x).
        assert_eq!(quarter_turned_box(&mut doc, refs[0], "0"), Some((-5.0, 0.0, 0.0, 1000.0)));
        // On an OFF layer the reference still draws the short line, and only that.
        assert_eq!(quarter_turned_box(&mut doc, refs[0], "OFF_REFS"), Some((-5.0, 0.0, 0.0, 10.0)));
        // On a frozen layer it draws nothing.
        assert_eq!(quarter_turned_box(&mut doc, refs[0], "FROZEN_REFS"), None);
    }
}
