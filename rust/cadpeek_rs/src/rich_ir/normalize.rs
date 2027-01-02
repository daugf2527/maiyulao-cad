//! Single lossless `RichSceneIR` frontend normalizer.
//!
//! Replaces the duplicated `CadDocument` entity walkers previously copied across
//! `svg_labels.rs`, `pdf_export.rs`, `render.rs`, and `tiles.rs` with ONE unified
//! traversal that handles:
//! - `SORTENTSTABLE` (`DRAWORDER`)
//! - `XREF` recursive resolution + child table/linetype/text-style/xclip isolation
//! - Nested `XCLIP` + PaperSpace `Viewport` (`VPCLIP` non-rectangular & rectangular + `VPFROZEN`)
//! - `ByBlock` / `ByLayer` color, lineweight, linetype & transparency inheritance
//! - Complex linetypes (`LineTypeComplexData` text & shape steppers)
//! - `LWPOLYLINE` variable-width quads, constant width, bulge arcs & OCS mirroring
//! - `HATCH` solid/gradient fills, clipped vector pattern segments & sub-pixel wash
//! - `ACAD_TABLE` `*T` blocks & `MergedTableLayout` + `FIELD` resolution
//! - `DIMENSION` `*D` blocks & `EntityType::explode()` fallback (skipping hidden constraint layers)
//! - `Solid3D`/`Region`/`Surface`/`Body` ACIS wireframes & `Mesh`/`Polyface`/`3DFace`
//! - `RasterImage` safe `image 0.25` decoding (cached per build) & placeholder fallback
//! - `Wipeout`, `MultiLeader`, `Tolerance`, `Point`, `Ray`, `XLine`, `Extended`/`Unknown` proxy graphics

mod leader_block;
mod wide_dash;
pub(crate) use wide_dash::WideDashFallbacks;

use super::origins::{OriginPath, Sources};
pub(crate) use super::origins::PdfPrimitives;
use super::underlay::{self, PageKey, UnderlayPage, UnderlayPages, MAX_TOTAL_RASTER_DECODED_BYTES};
use super::{
    explode_bridge, linetype, raster_vpclip, ClipRegion, GradientFillMeta, HatchTilingLine,
    ResolvedColor, RichBuildOptions,
    RichFillRule, RichPrimitive, RichSceneIR, SortOrderIndex, StyleEntry, StyleId, StyleTable,
    THIN_WIDTH,
};
use crate::fidelity_ext::{resolve_xrefs_rs, ResolvedXref};
use crate::hatch_table::{
    build_var_width_quads, fit_table_cell_lines,
    generate_hatch_pattern_or_coverage, HatchPatternOutput, HatchRenderParams, MergedTableLayout,
};
use crate::render::{
    build_linetype_tables, build_text_style_font_map,
    effective_text_rot, is_renderable_ps_viewport,
};
use crate::scene_ir::SceneMat2D;
use crate::{
    build_layer_states, build_text_style_map, cad_text_has_underline,
    detect_ucs_deg, entity_bbox_rotated_indexed, entity_is_visible,
    is_finite_box,
    resolve_active_layout, resolve_style_wf_h, resolve_table_cell_cached_text_with_ctx,
    resolve_table_cell_text_with_ctx,
    rot_xy, text_anchor_ocs, LayerState, SmartBBoxResult,
};
use crate::geometry_core::{
    compute_smart_bbox_unrounded_with_kinds, compute_smart_bbox_with_stats_and_kinds,
    is_text_like_entity, OffInsertFrame,
};
use acadrust::entities::attribute_definition::{
    HorizontalAlignment as AttHAlign, VerticalAlignment as AttVAlign,
};
use crate::transform::Mat4;
use cad_scene_ir::underlay::{clip_boundary, clip_is_inverted, page_to_owner};
use acadrust::entities::hatch::HatchStyleType;
use acadrust::entities::{AttributeEntity, LwPolyline, Underlay, UnderlayType};
use acadrust::types::Vector3;
use acadrust::entities::text::{TextHorizontalAlignment, TextVerticalAlignment};
use acadrust::tables::LineType;
use acadrust::{CadDocument, Color, EntityType, Handle, LineWeight};
use std::collections::{HashMap, HashSet};
use std::f64::consts::TAU;
use std::path::{Path, PathBuf};
use std::sync::Arc;

mod thin_segments;

// ============================================================================
// Shared Layout Preparation & Framing (eliminates 4x duplicate framing passes)
// ============================================================================

/// Lazily built spatial structures shared across crops/frames/tiles of a [`PreparedLayout`].
pub struct PreparedSpatialCache {
    pub anno_scale: String,
    pub bbox_index: crate::scene_ir::model_vp_cache::ModelBBoxIndex,
    pub top_rtree: Option<crate::scene_ir::model_vp_cache::SpatialOrderIndex>,
    pub msp_spatial: Option<(
        Handle,
        Vec<Handle>,
        crate::scene_ir::model_vp_cache::SpatialOrderIndex,
    )>,
}

/// Precomputed layout metadata, XREFs, draw-order index, and outlier-trimmed bbox
/// shared by `render`, `svg_labels`, `pdf_export`, and `tiles`.
pub struct PreparedLayout<'a> {
    pub raw_layout: String,
    pub decoded_layout: String,
    pub block_record_handle: Handle,
    pub ucs_deg: f64,
    pub layer_states: HashMap<String, LayerState>,
    pub blk_bboxes: HashMap<String, (f64, f64, f64, f64)>,
    pub xclip_index: crate::scene_ir::XClipIndex,
    pub resolved_xrefs: Vec<ResolvedXref>,
    pub sort_index: SortOrderIndex<'a>,
    pub ordered_ents: Vec<&'a EntityType>,
    pub ps_viewports: Vec<&'a acadrust::entities::Viewport>,
    pub visible_entities: usize,
    pub visible_texts: usize,
    pub has_image: bool,
    pub(super) underlay_pages: UnderlayPages,
    /// Unpadded robust smart bounding box `(xmin, ymin, xmax, ymax)` in UCS-rotated space.
    pub smart_bbox: Option<(f64, f64, f64, f64)>,
    spatial_cache: Arc<std::sync::OnceLock<PreparedSpatialCache>>,
}

struct CachedPreparedArtifact {
    doc_weak: std::sync::Weak<CadDocument>,
    path_key: String,
    layout_lower: String,
    auto_rotate: bool,
    /// Active SHX registry identity (captures `CAD_SHX_DIR`, request `shx_dir`, local doc dirs,
    /// and cache clears) without pinning the registry in memory against pressure trimming.
    shx_registry: std::sync::Weak<cad_shx::ShxFontRegistry>,
    smart_bbox_computed: bool,
    raw_layout: String,
    decoded_layout: String,
    block_record_handle: Handle,
    ucs_deg: f64,
    layer_states: HashMap<String, LayerState>,
    blk_bboxes: HashMap<String, (f64, f64, f64, f64)>,
    xclip_index: crate::scene_ir::XClipIndex,
    resolved_xrefs: Vec<ResolvedXref>,
    visible_entities: usize,
    visible_texts: usize,
    has_image: bool,
    smart_bbox: Option<(f64, f64, f64, f64)>,
    spatial_cache: Arc<std::sync::OnceLock<PreparedSpatialCache>>,
}

const PREPARED_CACHE_CAPACITY: usize = 4;
static PREPARED_ARTIFACT_CACHE: std::sync::OnceLock<
    std::sync::Mutex<Vec<Arc<CachedPreparedArtifact>>>,
> = std::sync::OnceLock::new();

/// The same per-request search path is used for fitting and painting MTEXT.
#[derive(Clone, Copy)]
pub(crate) struct RenderFrame<'s> {
    pub auto_rotate: bool,
    pub need_bbox: bool,
    pub shx_dir: Option<&'s str>,
}

impl<'s> RenderFrame<'s> {
    /// The SHX search directory the text context actually uses: a blank one means none.
    /// Trailing-slash normalization lives centrally in `cad-shx`.
    fn shx_path(&self) -> Option<&'s Path> {
        self.shx_dir.filter(|s| !s.trim().is_empty()).map(Path::new)
    }
}

/// One layout block, as `resolve_active_layout` or a multi-layout export picks it.
pub(crate) struct LayoutBlock<'a> {
    pub raw_layout: String,
    pub block_record_handle: Handle,
    pub ents: Vec<&'a EntityType>,
}

fn sheet_bounds(
    boxes: &[(f64, f64, f64, f64)],
    box_is_text: &[bool],
    viewports: &[&acadrust::entities::Viewport],
) -> Option<(f64, f64, f64, f64)> {
    // A PaperSpace sheet is fenced to the region around its viewports first, so clutter far
    // outside them does not inflate the plotted sheet (see `smart_bbox_within_viewport_sheet`).
    let mut sheet = if viewports.is_empty() {
        compute_smart_bbox_unrounded_with_kinds(boxes, Some(box_is_text))
    } else {
        smart_bbox_within_viewport_sheet(viewports, boxes, box_is_text).map(|r| r.sheet)
    };
    // PaperSpace viewports are the sheet, even when the outlier filter drops them.
    for vp in viewports {
        sheet = Some(union_box_opt(sheet, viewport_box_2d(vp)));
    }
    sheet
}

/// Sheet bbox of one PaperSpace layout as inspect's multi-layout summary
/// (`paper_layouts_summary`) frames it before grid-table and title-block extraction.
///
/// It goes through the same [`sheet_bounds`] as `PreparedLayout` (render and `--layout X`
/// inspect), so a layout reads the same fenced sheet whether it is inspected alone or listed
/// in the summary: clutter far outside the viewports (a ~1e6-away XREF inflator) is dropped
/// from the sheet there too. `ps_ents` are the layout block's own entities.
pub(crate) fn paper_summary_sheet_bbox(
    ps_ents: &[&EntityType],
    boxes: &[(f64, f64, f64, f64)],
    box_is_text: &[bool],
) -> Option<crate::geometry_core::BBoxDict> {
    let viewports: Vec<&acadrust::entities::Viewport> = ps_ents
        .iter()
        .filter_map(|e| match e {
            EntityType::Viewport(vpe) if is_renderable_ps_viewport(vpe) => Some(vpe.as_ref()),
            _ => None,
        })
        .collect();
    sheet_bounds(boxes, box_is_text, &viewports)
        .map(|(x0, y0, x1, y1)| crate::geometry_core::BBoxDict::from_bounds(x0, y0, x1, y1))
}

fn layout_xrefs(doc: &CadDocument, path: &Path) -> Result<Vec<ResolvedXref>, crate::CadError> {
    let key = path.to_string_lossy();
    let resolved_xrefs = if let Some(version) = crate::doc_loader::request_host_version(&key) {
        let host = crate::scene_ir::scene_host_path(path);
        let policy = crate::fidelity_ext::current_xref_sandbox_policy(&host);
        let mut deps = crate::fidelity_ext::XrefDependencies::default();
        let resolved = crate::fidelity_ext::resolve_xrefs_tracked(
            doc,
            &host,
            crate::fidelity_ext::DEFAULT_XREF_MAX_DEPTH,
            &policy,
            Some(&mut deps),
            None,
        );
        crate::doc_loader::derive_request_identity(&key, version, &deps, &policy, &host)?;
        resolved
    } else {
        resolve_xrefs_rs(doc, path, 4)
    };
    Ok(resolved_xrefs)
}

impl<'a> PreparedLayout<'a> {
    /// Prepare the active layout using an in-process LRU cache keyed by live `Arc<CadDocument>`,
    /// sharing `blk_bboxes`, `xclip_index`, `smart_bbox`, and `rstar::RTree` spatial structures
    /// across repeated zoom/crop requests in long-lived hosts (MCP, PyO3, Web, batch crops).
    pub fn prepare_cached(
        doc: &'a Arc<CadDocument>,
        path: &Path,
        layout_arg: &str,
        auto_rotate: bool,
        need_bbox: bool,
    ) -> Result<Self, crate::CadError> {
        Self::prepare_render_cached(doc, path, layout_arg, RenderFrame { auto_rotate, need_bbox, shx_dir: None })
    }

    /// [`Self::prepare_cached`] for a render that fits SHX text from `frame.shx_dir`: the cache
    /// key holds that directory, so a cached frame is never measured with another one's fonts.
    pub(crate) fn prepare_render_cached(
        doc: &'a Arc<CadDocument>,
        path: &Path,
        layout_arg: &str,
        frame: RenderFrame<'_>,
    ) -> Result<Self, crate::CadError> {
        let RenderFrame { auto_rotate, need_bbox, .. } = frame;
        let key_path = path.to_string_lossy();
        let req_pending = crate::doc_loader::request_host_version(&key_path).is_some()
            && crate::doc_loader::request_identity(&key_path).is_none();
        if req_pending {
            return Self::prepare_render(doc.as_ref(), path, layout_arg, frame);
        }
        let path_key = key_path.into_owned();
        let layout_lower = layout_arg.trim().to_ascii_lowercase();
        let shx_registry = crate::render::cached_shx_registry_for_drawing(frame.shx_path(), Some(path));
        let cache = PREPARED_ARTIFACT_CACHE
            .get_or_init(|| std::sync::Mutex::new(Vec::with_capacity(PREPARED_CACHE_CAPACITY)));
        let hit = {
            let mut entries = cache.lock().unwrap_or_else(|e| e.into_inner());
            entries.retain(|e| e.doc_weak.strong_count() > 0 && e.shx_registry.strong_count() > 0);
            let pos = entries.iter().position(|e| {
                e.doc_weak
                    .upgrade()
                    .is_some_and(|alive| Arc::ptr_eq(&alive, doc))
                    && e.path_key == path_key
                    && e.layout_lower == layout_lower
                    && e.auto_rotate == auto_rotate
                    && e.shx_registry
                        .upgrade()
                        .is_some_and(|alive| Arc::ptr_eq(&alive, &shx_registry))
                    && (!need_bbox || e.smart_bbox_computed)
            });
            pos.map(|i| {
                let item = entries.remove(i);
                entries.push(Arc::clone(&item));
                item
            })
        };
        if let Some(cached) = hit {
            if let Some(br) = doc.block_records.iter().find(|b| b.handle == cached.block_record_handle) {
                let sort_index = SortOrderIndex::build(doc.as_ref());
                let raw_ents: Vec<&'a EntityType> = br
                    .entity_handles
                    .iter()
                    .filter_map(|h| doc.get_entity(*h))
                    .collect();
                let ordered_ents = sort_index
                    .entity_view(cached.block_record_handle, raw_ents.into())
                    .into_owned();
                let ps_viewports = paper_viewports(&cached.raw_layout, &ordered_ents);
                return Ok(Self {
                    raw_layout: cached.raw_layout.clone(),
                    decoded_layout: cached.decoded_layout.clone(),
                    block_record_handle: cached.block_record_handle,
                    ucs_deg: cached.ucs_deg,
                    layer_states: cached.layer_states.clone(),
                    blk_bboxes: cached.blk_bboxes.clone(),
                    xclip_index: cached.xclip_index.clone(),
                    resolved_xrefs: cached.resolved_xrefs.clone(),
                    sort_index,
                    ordered_ents,
                    ps_viewports,
                    visible_entities: cached.visible_entities,
                    visible_texts: cached.visible_texts,
                    has_image: cached.has_image,
                    underlay_pages: UnderlayPages::new(),
                    smart_bbox: cached.smart_bbox,
                    spatial_cache: Arc::clone(&cached.spatial_cache),
                });
            }
        }
        let prep = Self::prepare_render_with_registry(
            doc.as_ref(),
            path,
            layout_arg,
            frame,
            Arc::clone(&shx_registry),
        )?;
        if !prep.underlay_pages.is_empty() {
            // Attached files change without the drawing, or turn up later.
            return Ok(prep);
        }
        let stored = Arc::new(CachedPreparedArtifact {
            doc_weak: Arc::downgrade(doc),
            path_key,
            layout_lower,
            auto_rotate,
            shx_registry: Arc::downgrade(&shx_registry),
            smart_bbox_computed: need_bbox,
            raw_layout: prep.raw_layout.clone(),
            decoded_layout: prep.decoded_layout.clone(),
            block_record_handle: prep.block_record_handle,
            ucs_deg: prep.ucs_deg,
            layer_states: prep.layer_states.clone(),
            blk_bboxes: prep.blk_bboxes.clone(),
            xclip_index: prep.xclip_index.clone(),
            resolved_xrefs: prep.resolved_xrefs.clone(),
            visible_entities: prep.visible_entities,
            visible_texts: prep.visible_texts,
            has_image: prep.has_image,
            smart_bbox: prep.smart_bbox,
            spatial_cache: Arc::clone(&prep.spatial_cache),
        });
        let mut entries = cache.lock().unwrap_or_else(|e| e.into_inner());
        entries.retain(|e| e.doc_weak.strong_count() > 0 && e.shx_registry.strong_count() > 0);
        if entries.len() >= PREPARED_CACHE_CAPACITY {
            entries.remove(0);
        }
        entries.push(stored);
        Ok(prep)
    }

    /// Prepare the active layout resolved from `layout_arg`.
    pub fn prepare(
        doc: &'a CadDocument,
        path: &Path,
        layout_arg: &str,
        auto_rotate: bool,
        need_bbox: bool,
    ) -> Result<Self, String> {
        Self::prepare_render(doc, path, layout_arg, RenderFrame { auto_rotate, need_bbox, shx_dir: None })
            .map_err(String::from)
    }

    pub(crate) fn prepare_render(
        doc: &'a CadDocument,
        path: &Path,
        layout_arg: &str,
        frame: RenderFrame<'_>,
    ) -> Result<Self, crate::CadError> {
        let shx_registry = crate::render::cached_shx_registry_for_drawing(frame.shx_path(), Some(path));
        Self::prepare_render_with_registry(doc, path, layout_arg, frame, shx_registry)
    }

    fn prepare_render_with_registry(
        doc: &'a CadDocument,
        path: &Path,
        layout_arg: &str,
        frame: RenderFrame<'_>,
        shx_registry: Arc<cad_shx::ShxFontRegistry>,
    ) -> Result<Self, crate::CadError> {
        crate::ensure_domain_hooks_registered();
        let layer_states = build_layer_states(doc);
        let (raw_layout, block_record_handle, ents, _layouts) =
            resolve_active_layout(doc, layout_arg, &layer_states)?;
        let block = LayoutBlock { raw_layout, block_record_handle, ents };
        Self::prepare_render_block_with_registry(doc, path, block, layer_states, (frame, shx_registry))
    }

    /// Prepare an explicitly chosen layout block (used by multi-layout `pdf --layout all`).
    ///
    /// When the current request has loaded this host (same path string), XREF dependencies
    /// are tracked from the `scene_host_path` form, as in scene construction, and the request
    /// identity is recorded (an identity already recorded for the request wins). Otherwise
    /// XREFs resolve from `path` without tracking, so no child file is hashed.
    #[allow(clippy::too_many_arguments)]
    pub fn prepare_for_block(
        doc: &'a CadDocument,
        path: &Path,
        raw_layout: String,
        block_record_handle: Handle,
        ents: Vec<&'a EntityType>,
        layer_states: HashMap<String, LayerState>,
        auto_rotate: bool,
        need_bbox: bool,
    ) -> Result<Self, String> {
        Self::prepare_render_block(
            doc, path, LayoutBlock { raw_layout, block_record_handle, ents }, layer_states,
            RenderFrame { auto_rotate, need_bbox, shx_dir: None },
        ).map_err(String::from)
    }

    pub(crate) fn prepare_render_block(
        doc: &'a CadDocument,
        path: &Path,
        block: LayoutBlock<'a>,
        layer_states: HashMap<String, LayerState>,
        frame: RenderFrame<'_>,
    ) -> Result<Self, crate::CadError> {
        let shx_registry = crate::render::cached_shx_registry_for_drawing(frame.shx_path(), Some(path));
        Self::prepare_render_block_with_registry(doc, path, block, layer_states, (frame, shx_registry))
    }

    fn prepare_render_block_with_registry(
        doc: &'a CadDocument,
        path: &Path,
        block: LayoutBlock<'a>,
        layer_states: HashMap<String, LayerState>,
        (frame, shx_registry): (RenderFrame<'_>, Arc<cad_shx::ShxFontRegistry>),
    ) -> Result<Self, crate::CadError> {
        let LayoutBlock { raw_layout, block_record_handle, ents } = block;
        let RenderFrame { auto_rotate, need_bbox, .. } = frame;
        let sort_index = SortOrderIndex::build(doc);
        let ucs_deg = if auto_rotate {
            detect_ucs_deg(doc, &raw_layout, &ents, &layer_states)
        } else {
            0.0
        };
        let ordered_ents = sort_index.entity_view(block_record_handle, ents.into()).into_owned();
        let do_rot = ucs_deg.abs() > 1.0;
        let rad = -ucs_deg.to_radians();
        let (cos_a, sin_a) = (rad.cos(), rad.sin());
        let rot = Rotation2D { do_rot, cos_a, sin_a };
        let xclip_index = crate::scene_ir::build_xclip_index(doc);
        let resolved_xrefs = layout_xrefs(doc, path)?;
        let underlay_pages = underlay::load_pages(doc, path, &layer_states, &resolved_xrefs);
        let local = underlay::LocalBounds::new(&underlay_pages, doc, path);
        let shown = |e: &EntityType| local.of(e);
        let decode_ctx = crate::decode_ctx::DocDecodeCtx::from_doc_with_shx_registry(
            doc,
            Some(path),
            shx_registry,
        );
        let blk_bboxes = crate::geometry_core::compute_block_bboxes_with_decode(
            doc, &layer_states, Some(&xclip_index), Some(&shown), &decode_ctx,
        );
        let prepared_xref_boxes = if need_bbox && !resolved_xrefs.is_empty() {
            PreparedXrefBboxNode::build_map(&layer_states, &resolved_xrefs, &underlay_pages, &decode_ctx.shx_registry)
        } else {
            HashMap::new()
        };
        let xref_names_lower: HashSet<String> = resolved_xrefs
            .iter()
            .map(|x| x.block_name.to_ascii_lowercase())
            .collect();

        let mut visible_entities = 0usize;
        let mut framing_entities = 0usize; // visible minus never-plotted constraints (#1329)
        let mut visible_texts = 0usize;
        let mut boxes = Vec::new();
        let mut box_is_text = Vec::new();
        let ps_viewports = paper_viewports(&raw_layout, &ordered_ents);
        let mut has_image = false;

        let anno_scale = cad_enablers::document_annotation_scale(doc).name;
        let off = OffInsertFrame::new(doc, &layer_states, Some(&xclip_index), (cos_a, sin_a, do_rot))
            .with_decode(&decode_ctx);
        let scan = VisibleBoxScan {
            doc,
            path,
            layer_states: &layer_states,
            xclip_index: &xclip_index,
            blk_bboxes: &blk_bboxes,
            decode: &decode_ctx,
            underlay_pages: &underlay_pages,
            xref_boxes: &prepared_xref_boxes,
            rot,
        };
        for &e in &ordered_ents {
            if !entity_is_visible(e, &layer_states) {
                // Kernel rule: an OFF (unfrozen) INSERT still draws its visible-layer members.
                if let Some(frame) = need_bbox.then(|| off.of_entity(e, &anno_scale)).flatten() {
                    boxes.push(frame);
                    box_is_text.push(false);
                }
                continue;
            }
            let Some(anno) = crate::scene_ir::evaluate_entity_annotative_mat2d(doc, e, &anno_scale) else {
                continue;
            };
            visible_entities += 1;
            match e {
                EntityType::Text(_) | EntityType::MText(_) => visible_texts += 1,
                EntityType::RasterImage(_) => has_image = true,
                _ => {}
            }
            // Constraints never reach a plotted sheet (#1329): no frame box, no sparse count.
            let frames = !cad_kernel::is_dynamic_constraint_layer(&e.common().layer);
            framing_entities += usize::from(frames);
            if need_bbox && frames {
                scan.push_visible(e, &anno, &mut boxes, &mut box_is_text)?;
            }
        }

        let is_ps = !raw_layout.eq_ignore_ascii_case("Model");
        if need_bbox {
            append_ps_viewport_boxes(is_ps, &ps_viewports, &mut boxes, &mut box_is_text);
            if framing_entities <= 4 {
                expand_sparse_inserts_into_boxes(
                    &BboxScanCtx {
                        doc,
                        layer_states: &layer_states,
                        xclip_index: &xclip_index,
                        blk_bboxes: &blk_bboxes,
                        xref_names_lower: &xref_names_lower,
                        rot,
                        shown: Some(&shown),
                        decode: &decode_ctx,
                    },
                    &ordered_ents,
                    &mut boxes,
                    &mut box_is_text,
                );
            }
        }

        let smart_bbox = need_bbox.then(|| {
            sheet_bounds(&boxes, &box_is_text, if is_ps { &ps_viewports } else { &[] })
        }).flatten();
        let decoded_layout = decode_ctx.decode_text(&raw_layout, "");

        Ok(Self {
            raw_layout,
            decoded_layout,
            block_record_handle,
            ucs_deg,
            layer_states,
            blk_bboxes,
            xclip_index,
            resolved_xrefs,
            sort_index,
            ordered_ents,
            ps_viewports,
            visible_entities,
            visible_texts,
            has_image,
            underlay_pages,
            smart_bbox,
            spatial_cache: Arc::new(std::sync::OnceLock::new()),
        })
    }

    /// Lazily build and cache [`ModelBBoxIndex`] and `rstar::RTree` spatial indexes for
    /// repeated frame/tile/crop queries on this prepared layout.
    pub fn spatial_cache(&self, doc: &CadDocument) -> &PreparedSpatialCache {
        self.spatial_cache.get_or_init(|| {
            use crate::scene_ir::model_vp_cache::{
                ModelBBoxIndex, SpatialBuildConfig, SpatialOrderIndex,
            };
            let anno_scale = cad_enablers::document_annotation_scale(doc).name;
            let bbox_index = ModelBBoxIndex::build(doc, &self.layer_states, &anno_scale);
            let xref_names: HashSet<String> = self
                .resolved_xrefs
                .iter()
                .map(|x| x.block_name.to_ascii_lowercase())
                .collect();
            let top_rot_mat = if self.ucs_deg.abs() > 1.0 {
                Mat4::rotation_z(-self.ucs_deg.to_radians())
            } else {
                Mat4::IDENTITY
            };
            let top_rtree = (self.ordered_ents.len() >= 128).then(|| {
                SpatialOrderIndex::build_for_entities(
                    &SpatialBuildConfig {
                        doc,
                        bbox_index: &bbox_index,
                        anno_scale_name: &anno_scale,
                        eval_mat: &top_rot_mat,
                        xref_names_lower: Some(&xref_names),
                    },
                    self.ordered_ents.iter().copied(),
                )
            });
            let msp_spatial = (!self.raw_layout.eq_ignore_ascii_case("Model")
                && !self.ps_viewports.is_empty())
            .then(|| {
                build_model_space_spatial(
                    doc,
                    &self.sort_index,
                    &bbox_index,
                    &anno_scale,
                    &xref_names,
                )
            })
            .flatten();
            PreparedSpatialCache {
                anno_scale,
                bbox_index,
                top_rtree,
                msp_spatial,
            }
        })
    }

    /// Return the framed target bbox matching `render_file_with_options` (2.5% padding or explicit override).
    /// Returns `None` when neither an explicit `bbox_override` nor a non-empty layout `smart_bbox` exists.
    pub fn framed_bbox(&self, bbox_override: Option<(f64, f64, f64, f64)>) -> Option<(f64, f64, f64, f64)> {
        if let Some(b) = bbox_override {
            Some((b.0.min(b.2), b.1.min(b.3), b.0.max(b.2), b.1.max(b.3)))
        } else {
            self.smart_bbox.map(crate::render::overview_frame)
        }
    }
}

/// World rotation of readable OCS text and the readable baseline it was read from.
///
/// Under a mirroring OCS the baseline runs against the true advance
/// ([`cad_kernel::ReadableTextBaseline`]); callers whose justification is not centered must
/// read it through [`cad_kernel::ReadableTextBaseline::align_x`] so the glyphs stay on the
/// true side of the anchor, exactly where `query` puts their bounds.
#[inline]
fn readable_text_rot_wcs(
    local_rot: f64,
    entity_normal: acadrust::types::Vector3,
    mat: &SceneMat2D,
) -> (f64, cad_kernel::ReadableTextBaseline) {
    let baseline = cad_kernel::ReadableTextBaseline::of_ocs(entity_normal, local_rot);
    (effective_text_rot(baseline.rotation_rad(), 1.0, mat), baseline)
}

/// [`readable_text_rot_wcs`] for text whose horizontal justification is centered.
#[inline]
fn effective_text_rot_wcs(
    local_rot: f64,
    entity_normal: acadrust::types::Vector3,
    mat: &SceneMat2D,
) -> f64 {
    readable_text_rot_wcs(local_rot, entity_normal, mat).0
}

#[inline]
fn viewport_box_2d(vpe: &acadrust::entities::Viewport) -> (f64, f64, f64, f64) {
    let hw = vpe.width * 0.5;
    let hh = vpe.height * 0.5;
    (
        vpe.center.x - hw,
        vpe.center.y - hh,
        vpe.center.x + hw,
        vpe.center.y + hh,
    )
}

#[inline]
fn union_box_opt(
    acc: Option<(f64, f64, f64, f64)>,
    b: (f64, f64, f64, f64),
) -> (f64, f64, f64, f64) {
    match acc {
        Some((x0, y0, x1, y1)) => (x0.min(b.0), y0.min(b.1), x1.max(b.2), y1.max(b.3)),
        None => b,
    }
}

/// The VIEWPORTs through which a paper layout shows Model, in draw order. A VIEWPORT stored in
/// Model shows nothing there (it is never walked), so it must not scale the page either (#1308).
/// In AutoCAD, turning OFF a PaperSpace VIEWPORT's layer hides only the viewport border
/// frame — the ModelSpace contents projected through the viewport MUST still render, so the
/// layer state is deliberately not consulted here.
fn paper_viewports<'a>(
    raw_layout: &str,
    ordered_ents: &[&'a EntityType],
) -> Vec<&'a acadrust::entities::Viewport> {
    if raw_layout.eq_ignore_ascii_case("Model") {
        return Vec::new();
    }
    ordered_ents
        .iter()
        .filter_map(|e| match e {
            EntityType::Viewport(vpe) if is_renderable_ps_viewport(vpe) => Some(vpe.as_ref()),
            _ => None,
        })
        .collect()
}

fn append_ps_viewport_boxes(
    is_ps: bool,
    ps_viewports: &[&acadrust::entities::Viewport],
    boxes: &mut Vec<(f64, f64, f64, f64)>,
    box_is_text: &mut Vec<bool>,
) {
    if is_ps {
        for vpe in ps_viewports {
            boxes.push(viewport_box_2d(vpe));
            box_is_text.push(false);
        }
    }
}

/// Smart sheet bbox of a PaperSpace layout fenced to the region around its viewports.
///
/// PaperSpace sheets are defined by their viewports. Stale or exploded layout clutter far
/// outside the viewport(s) — e.g. a title-block XREF accidentally inserted with a 240x scale
/// landing ~1e6 units away, or leftover geometry from another sheet — must not inflate the
/// plotted sheet. Boxes that do not intersect the viewport union grown by 75% of its span on
/// every side are left out of the `sheet`, but never out of the report: `extents` stays the
/// raw union of every box, each fenced box counts in `outliers_excluded` and the fenced set
/// counts as one more excluded cluster, so this exclusion is as auditable as the cluster
/// ejector's. The caller's boxes are not modified.
///
/// The margin is relative to the viewport span only: paper units (mm or inches) are not known
/// here, so there is no absolute drawing-unit floor. A degenerate or non-finite viewport union,
/// or a fence that would keep no box, leaves the boxes unfenced.
fn smart_bbox_within_viewport_sheet(
    ps_viewports: &[&acadrust::entities::Viewport],
    boxes: &[(f64, f64, f64, f64)],
    box_is_text: &[bool],
) -> Option<SmartBBoxResult> {
    let vp_boxes: Vec<(f64, f64, f64, f64)> = ps_viewports.iter().map(|vp| viewport_box_2d(vp)).collect();
    smart_bbox_within_sheet_region(&vp_boxes, boxes, box_is_text)
}

/// Core of [`smart_bbox_within_viewport_sheet`] over plain viewport boxes.
fn smart_bbox_within_sheet_region(
    vp_boxes: &[(f64, f64, f64, f64)],
    boxes: &[(f64, f64, f64, f64)],
    box_is_text: &[bool],
) -> Option<SmartBBoxResult> {
    let unfenced = || compute_smart_bbox_with_stats_and_kinds(boxes, Some(box_is_text));
    let Some((x0, y0, x1, y1)) = vp_boxes.iter().fold(None, |acc, b| Some(union_box_opt(acc, *b))) else {
        return unfenced();
    };
    let span = (x1 - x0).max(y1 - y0);
    if !(span.is_finite() && span > 0.0) {
        return unfenced();
    }
    let margin = span * 0.75;
    let region = (x0 - margin, y0 - margin, x1 + margin, y1 + margin);
    let mut kept_boxes = Vec::with_capacity(boxes.len());
    let mut kept_text = Vec::with_capacity(boxes.len());
    let mut fenced = 0usize;
    for (i, b) in boxes.iter().enumerate() {
        if b.2 >= region.0 && b.0 <= region.2 && b.3 >= region.1 && b.1 <= region.3 {
            kept_boxes.push(*b);
            kept_text.push(box_is_text.get(i).copied().unwrap_or(false));
        } else {
            fenced += 1;
        }
    }
    if fenced == 0 || kept_boxes.is_empty() {
        return unfenced();
    }
    let raw_extents = boxes
        .iter()
        .fold(None, |acc, b| Some(union_box_opt(acc, *b)))?;
    let mut res = compute_smart_bbox_with_stats_and_kinds(&kept_boxes, Some(&kept_text))?;
    res.extents = union_box_opt(Some(res.extents), raw_extents);
    res.outliers_excluded += fenced;
    res.excluded_outlier_clusters += 1;
    Some(res)
}

#[derive(Clone, Copy)]
struct Rotation2D {
    do_rot: bool,
    cos_a: f64,
    sin_a: f64,
}

impl Rotation2D {
    const IDENTITY: Self = Self {
        do_rot: false,
        cos_a: 1.0,
        sin_a: 0.0,
    };
}

#[derive(Clone, Copy)]
struct BboxScanCtx<'a> {
    decode: &'a crate::decode_ctx::DocDecodeCtx,
    doc: &'a CadDocument,
    layer_states: &'a HashMap<String, LayerState>,
    xclip_index: &'a crate::scene_ir::XClipIndex,
    blk_bboxes: &'a HashMap<String, (f64, f64, f64, f64)>,
    xref_names_lower: &'a HashSet<String>,
    rot: Rotation2D,
    /// Measures the leaves whose extent the drawing does not store, such as attached PDF pages.
    shown: Option<crate::geometry_core::ShownBounds<'a>>,
}

#[derive(Clone, Copy)]
struct XrefBoxWalk<'a, 'b> {
    parent_doc: &'a CadDocument,
    parent_xclip_index: Option<&'a crate::scene_ir::XClipIndex>,
    xref_map: &'a HashMap<String, PreparedXrefBboxNode<'b>>,
    rot: Rotation2D,
}

/// What a prepared layout measures each visible top-level entity with when it frames the sheet.
#[derive(Clone, Copy)]
struct VisibleBoxScan<'a, 'b> {
    doc: &'a CadDocument,
    path: &'a Path,
    layer_states: &'a HashMap<String, LayerState>,
    xclip_index: &'a crate::scene_ir::XClipIndex,
    blk_bboxes: &'a HashMap<String, (f64, f64, f64, f64)>,
    /// The render's own text context, so framing and painting measure SHX text alike.
    decode: &'a crate::decode_ctx::DocDecodeCtx,
    underlay_pages: &'a UnderlayPages,
    xref_boxes: &'a HashMap<String, PreparedXrefBboxNode<'b>>,
    rot: Rotation2D,
}

impl VisibleBoxScan<'_, '_> {
    /// Push the framing boxes of one visible entity placed by its annotation context `anno`.
    fn push_visible(
        &self,
        e: &EntityType,
        anno: &SceneMat2D,
        boxes: &mut Vec<(f64, f64, f64, f64)>,
        box_is_text: &mut Vec<bool>,
    ) -> Result<(), crate::CadError> {
        let Rotation2D { do_rot, cos_a, sin_a } = self.rot;
        if let Some(ins) = cad_kernel::as_insert(e) {
            if self.xref_boxes.contains_key(&ins.block_name.to_ascii_lowercase()) {
                let attribs = xref_insert_attrib_only_bbox(
                    self.doc, ins, self.layer_states, self.xclip_index, anno, self.rot, self.decode,
                );
                if let Some(att_bb) = attribs {
                    boxes.push(att_bb);
                    box_is_text.push(false);
                }
                let walk = XrefBoxWalk {
                    parent_doc: self.doc,
                    parent_xclip_index: Some(self.xclip_index),
                    xref_map: self.xref_boxes,
                    rot: self.rot,
                };
                let mut xboxes = Vec::new();
                collect_prepared_xref_insert_boxes(&walk, ins, anno.embedded(), &[], 0, &mut xboxes);
                box_is_text.resize(box_is_text.len() + xboxes.len(), false);
                boxes.extend(xboxes);
                return Ok(());
            }
        }
        let page_box = underlay::shown_bounds(self.underlay_pages, self.doc, e, self.path, |x, y| {
            let (x, y) = anno.apply(x, y);
            if do_rot { rot_xy(x, y, cos_a, sin_a) } else { (x, y) }
        });
        let eb_opt = match page_box {
            Some(b) => Some(b),
            None => {
                let view = crate::geometry_core::BboxViewCtx {
                    doc: self.doc,
                    blk_bboxes: self.blk_bboxes,
                    layer_states: self.layer_states,
                    xclip_index: self.xclip_index,
                };
                crate::geometry_core::annotated_entity_bbox_with_decode(
                    &view, e, anno, (cos_a, sin_a, do_rot), Some(self.decode),
                )?
            }
        };
        if let Some(eb) = eb_opt {
            boxes.push(eb);
            box_is_text.push(is_text_like_entity(e));
        }
        Ok(())
    }
}

fn expand_sparse_inserts_into_boxes(
    ctx: &BboxScanCtx<'_>,
    ents: &[&EntityType],
    boxes: &mut Vec<(f64, f64, f64, f64)>,
    box_is_text: &mut Vec<bool>,
) {
    let BboxScanCtx {
        doc,
        layer_states,
        xclip_index,
        blk_bboxes,
        xref_names_lower,
        rot: Rotation2D { do_rot, cos_a, sin_a },
        shown,
        decode,
    } = *ctx;
    let leaf = crate::geometry_core::BlockLeafBounds { decode, shown };
    let mut expanded = Vec::new();
    let mut replaced = Vec::new();
    let scale = cad_enablers::document_annotation_scale(doc).name;
    for &e in ents {
        // A reference on a dimensional-constraint layer never plots (#1329): it framed nothing
        // before expansion, so its expansion frames nothing either. Its whole subtree is dropped,
        // unlike an OFF INSERT; see `geometry_core::block_entity_shown` for that trade-off.
        if cad_kernel::is_dynamic_constraint_layer(&e.common().layer) {
            continue;
        }
        if cad_kernel::is_insert(e) {
            if crate::doc_loader::entity_blocks_container(e, layer_states) {
                continue;
            }
        } else if !entity_is_visible(e, layer_states) {
            continue;
        }
        if let Some(ins) = cad_kernel::as_insert(e) {
            if xref_names_lower.contains(&ins.block_name.to_ascii_lowercase()) {
                continue;
            }
            if !crate::scene_ir::evaluate_entity_annotative_mat2d(doc, e, &scale)
                .is_some_and(|mat| mat.is_identity()) {
                continue;
            }
            if xclip_index.get(ins).is_none() {
                let before = expanded.len();
                crate::geometry_core::expand_insert_boxes_rec(
                    doc,
                    &leaf,
                    ins,
                    layer_states,
                    "",
                    cad_kernel::KernelMat2D::identity(),
                    cos_a,
                    sin_a,
                    do_rot,
                    0,
                    &mut Vec::new(),
                    &mut expanded,
                );
                if expanded.len() > before {
                    replaced.extend(entity_bbox_rotated_indexed(
                        doc, e, blk_bboxes, Some(xclip_index), cos_a, sin_a, do_rot,
                    ));
                }
            }
        }
    }
    if expanded.len() >= 12 {
        // Replace only expanded inserts. Keep native entities and clipped/xref boxes.
        for bound in replaced {
            if let Some(pos) = boxes.iter().position(|b| *b == bound) {
                boxes.remove(pos);
                if pos < box_is_text.len() {
                    box_is_text.remove(pos);
                }
            }
        }
        box_is_text.resize(box_is_text.len() + expanded.len(), false);
        boxes.extend(expanded);
    }
}

/// Maximum absolute width (world/local units) if this `LWPOLYLINE` uses the filled
/// width path (uniform `constant_width` or per-vertex `start_width`/`end_width`, including
/// bulged arc segments).
fn lwpolyline_filled_vertex_width(lp: &LwPolyline) -> Option<f64> {
    if lp.constant_width.is_nan() {
        return None;
    }
    if lp.constant_width.is_finite() && lp.constant_width.abs() > THIN_WIDTH {
        return Some(lp.constant_width.abs());
    }
    let mut positive = false;
    let mut max_width: f64 = 0.0;
    for v in &lp.vertices {
        positive |= !thin_segments::is_thin_segment(v);
        max_width = max_width.max(v.start_width.abs()).max(v.end_width.abs());
    }
    positive.then_some(max_width)
}

/// A 2D `POLYLINE` with segment widths, as the `LWPOLYLINE` it draws like: each
/// vertex keeps its own `[start, end]` width, or the polyline's default widths
/// (groups 40/41 on the `POLYLINE`) when it sets none. `None` for a thin
/// polyline, which keeps the plain stroke path.
pub(crate) fn polyline2d_wide_view(p: &acadrust::entities::Polyline2D) -> Option<LwPolyline> {
    let mut lp = LwPolyline::new();
    // `None` for a corrupt hidden frame too: the plain path then skips the polyline.
    for v in cad_kernel::entity_geom::polyline::checked_polyline2d_curve(p)?.iter() {
        let (start, end) = if v.start_width == 0.0 && v.end_width == 0.0 {
            (p.start_width, p.end_width)
        } else {
            (v.start_width, v.end_width)
        };
        let mut lv = acadrust::entities::LwVertex::new(acadrust::types::Vector2::new(v.location.x, v.location.y));
        lv.bulge = v.bulge;
        lv.start_width = start;
        lv.end_width = end;
        lp.vertices.push(lv);
    }
    lp.is_closed = p.flags.is_closed();
    lp.plinegen = polyline2d_plinegen(p);
    lp.normal = p.normal;
    lp.elevation = p.elevation;
    lp.common = p.common.clone();
    lwpolyline_filled_vertex_width(&lp)?;
    Some(lp)
}

/// Linetype generation (PLINEGEN) of a 2D `POLYLINE`: group 70 bit 128, the bit an
/// `LWPOLYLINE` keeps as `plinegen`.
fn polyline2d_plinegen(p: &acadrust::entities::Polyline2D) -> bool {
    p.flags.bits() & acadrust::entities::PolylineFlags::LINETYPE_CONTINUOUS.bits() != 0
}

/// The larger of the two stretches of a plane that is scaled unevenly or sheared, where a line
/// gets wider or thinner with its direction. `None` where one width fits all directions, and
/// for a plane seen edge-on, which has no outline.
fn uneven_stretch(plane: &Mat4) -> Option<f64> {
    let mat = SceneMat2D::projected(*plane);
    let longest = mat.a.hypot(mat.c).max(mat.b.hypot(mat.d));
    let edge_on = mat.det().abs() <= 1e-9 * longest * longest;
    (longest.is_finite() && !edge_on && !plane.is_conformal_xy()).then_some(longest)
}

/// Tessellate a wide `LWPOLYLINE` (including bulged arcs and per-segment tapered widths)
/// into `(wx, wy, w_start, w_end)` tuples for `build_var_width_quads` (`i_overlay`).
fn tessellate_wide_lwpolyline_world(
    lp: &LwPolyline,
    plane: &Mat4,
    mat_scale: f64,
    px_scale: f64,
) -> Vec<(f64, f64, f64, f64)> {
    let verts = &lp.vertices;
    let n = verts.len();
    if n < 2 {
        return Vec::new();
    }
    let segs = if lp.is_closed { n } else { n - 1 };
    let use_cw = lp.constant_width.is_finite() && lp.constant_width.abs() > THIN_WIDTH;
    let cw = if use_cw { lp.constant_width.abs() * mat_scale } else { 0.0 };
    let policy = cad_kernel::curves::ArcStepPolicy::PixelAdaptive {
        px_scale,
        px_per_seg: 3.0,
        min: 4,
        max: 48,
    };
    let mut out = Vec::with_capacity(n + 8);
    let mut seg_local = Vec::<[f64; 2]>::new();
    for i in 0..segs {
        let from = &verts[i];
        let to = &verts[(i + 1) % n];
        let (w0, w1) = if use_cw {
            (cw, cw)
        } else if thin_segments::is_thin_segment(from) {
            (0.0, 0.0)
        } else {
            (from.start_width.abs() * mat_scale, from.end_width.abs() * mat_scale)
        };
        seg_local.clear();
        let p0 = [from.location.x, from.location.y];
        let p1 = [to.location.x, to.location.y];
        seg_local.push(p0);
        cad_kernel::curves::visit_bulge_segment(
            p0,
            p1,
            from.bulge,
            |sw, r| policy.steps(sw, r),
            |p| seg_local.push(p),
        );
        let m = seg_local.len() - 1;
        if m == 0 {
            continue;
        }
        let world_pts: Vec<[f64; 2]> = seg_local
            .iter()
            .map(|&[x, y]| {
                let (wx, wy) = plane.apply_xy(x, y);
                [wx, wy]
            })
            .collect();
        if m == 1 || (w1 - w0).abs() <= 1e-12 {
            for pt in &world_pts[..m] {
                out.push((pt[0], pt[1], w0, w1));
            }
        } else {
            let mut cum = Vec::with_capacity(m + 1);
            cum.push(0.0_f64);
            for pair in world_pts.windows(2) {
                let d = (pair[1][0] - pair[0][0]).hypot(pair[1][1] - pair[0][1]);
                cum.push(cum[cum.len() - 1] + d);
            }
            let total = cum[m];
            for k in 0..m {
                let (t0, t1) = if total > 1e-12 {
                    (cum[k] / total, cum[k + 1] / total)
                } else {
                    (k as f64 / m as f64, (k + 1) as f64 / m as f64)
                };
                let wa = w0 + (w1 - w0) * t0;
                let wb = w0 + (w1 - w0) * t1;
                out.push((world_pts[k][0], world_pts[k][1], wa, wb));
            }
        }
    }
    if !lp.is_closed {
        let last = &verts[n - 1];
        let (wx, wy) = plane.apply_xy(last.location.x, last.location.y);
        out.push((wx, wy, 0.0, 0.0));
    }
    out
}

/// Adjust inspect entity boxes for resolved XREFs and PDF underlays (matching `PreparedLayout::prepare`).
struct InspectOverlayCtx<'a> {
    doc: &'a CadDocument,
    path: &'a Path,
    layer_states: &'a HashMap<String, LayerState>,
    blk_bboxes: &'a HashMap<String, (f64, f64, f64, f64)>,
    eff_blk_bboxes: &'a HashMap<String, (f64, f64, f64, f64)>,
    xclip_index: &'a crate::scene_ir::XClipIndex,
    underlay_pages: &'a UnderlayPages,
    prepared_xref_boxes: &'a HashMap<String, PreparedXrefBboxNode<'a>>,
    anno_scale: &'a str,
    rot: Rotation2D,
    decode: &'a crate::decode_ctx::DocDecodeCtx,
}

fn adjust_inspect_xref_and_underlay_boxes<'a>(
    ctx: &InspectOverlayCtx<'a>,
    ents: &[&'a EntityType],
    is_ps: bool,
    boxes: &mut Vec<(f64, f64, f64, f64)>,
    box_is_text: &mut Vec<bool>,
) -> Vec<&'a acadrust::entities::Viewport> {
    let mut ps_viewports: Vec<&'a acadrust::entities::Viewport> = Vec::new();
    for &e in ents {
        if is_ps {
            if let EntityType::Viewport(vpe) = e {
                if is_renderable_ps_viewport(vpe) {
                    ps_viewports.push(vpe);
                }
            }
        }
        if !entity_is_visible(e, ctx.layer_states) {
            continue;
        }
        // A reference or underlay on a dimensional-constraint layer never plots (#1329):
        // `PreparedLayout::prepare` frames none of it, so its page, attribute and XREF boxes
        // must not come back here either. Paper-space viewports are collected above on purpose.
        if cad_kernel::is_dynamic_constraint_layer(&e.common().layer) {
            continue;
        }
        let Some(anno) = crate::scene_ir::evaluate_entity_annotative_mat2d(ctx.doc, e, ctx.anno_scale) else {
            continue;
        };
        if let Some(page_box) = underlay::shown_bounds(ctx.underlay_pages, ctx.doc, e, ctx.path, |x, y| {
            let (x, y) = anno.apply(x, y);
            if ctx.rot.do_rot { rot_xy(x, y, ctx.rot.cos_a, ctx.rot.sin_a) } else { (x, y) }
        }) {
            boxes.push(page_box);
            box_is_text.push(false);
            continue;
        }
        let Some(ins) = cad_kernel::as_insert(e) else {
            continue;
        };
        if ctx.prepared_xref_boxes.contains_key(&ins.block_name.to_ascii_lowercase()) {
            let view = crate::geometry_core::BboxViewCtx { doc: ctx.doc, blk_bboxes: ctx.eff_blk_bboxes, layer_states: ctx.layer_states, xclip_index: ctx.xclip_index };
            if let Ok(Some(eb)) = crate::geometry_core::annotated_entity_bbox_with_decode(&view, e, &anno, (ctx.rot.cos_a, ctx.rot.sin_a, ctx.rot.do_rot), Some(ctx.decode)) {
                if let Some(pos) = boxes.iter().position(|&b| {
                    (b.0 - eb.0).abs() < 1e-9
                        && (b.1 - eb.1).abs() < 1e-9
                        && (b.2 - eb.2).abs() < 1e-9
                        && (b.3 - eb.3).abs() < 1e-9
                }) {
                    boxes.swap_remove(pos);
                    if pos < box_is_text.len() {
                        box_is_text.swap_remove(pos);
                    }
                }
            }
            if let Some(att_bb) = xref_insert_attrib_only_bbox(
                ctx.doc, ins, ctx.layer_states, ctx.xclip_index, &anno, ctx.rot, ctx.decode,
            ) {
                boxes.push(att_bb);
                box_is_text.push(false);
            }
            let mut xboxes = Vec::new();
            collect_prepared_xref_insert_boxes(
                &XrefBoxWalk {
                    parent_doc: ctx.doc,
                    parent_xclip_index: Some(ctx.xclip_index),
                    xref_map: ctx.prepared_xref_boxes,
                    rot: ctx.rot,
                },
                ins,
                anno.embedded(),
                &[],
                0,
                &mut xboxes,
            );
            if !xboxes.is_empty() {
                box_is_text.resize(box_is_text.len() + xboxes.len(), false);
                boxes.extend(xboxes);
            }
        } else if !ctx.underlay_pages.is_empty() {
            let old_view = crate::geometry_core::BboxViewCtx { doc: ctx.doc, blk_bboxes: ctx.blk_bboxes, layer_states: ctx.layer_states, xclip_index: ctx.xclip_index };
            let new_view = crate::geometry_core::BboxViewCtx { doc: ctx.doc, blk_bboxes: ctx.eff_blk_bboxes, layer_states: ctx.layer_states, xclip_index: ctx.xclip_index };
            if let (Ok(Some(old_eb)), Ok(Some(new_eb))) = (
                crate::geometry_core::annotated_entity_bbox_with_decode(&old_view, e, &anno, (ctx.rot.cos_a, ctx.rot.sin_a, ctx.rot.do_rot), Some(ctx.decode)),
                crate::geometry_core::annotated_entity_bbox_with_decode(&new_view, e, &anno, (ctx.rot.cos_a, ctx.rot.sin_a, ctx.rot.do_rot), Some(ctx.decode)),
            ) {
                if old_eb != new_eb {
                    boxes.push(new_eb);
                    box_is_text.push(false);
                }
            }
        }
    }
    ps_viewports
}

/// Fast smart-bbox finalizer for `inspect_doc_rs` reusing already-collected entity `boxes`
/// without allocating `SortOrderIndex` or duplicating `ordered_ents`. `framing_entities` counts
/// the visible top-level entities that can frame the sheet (dimensional constraints excluded,
/// #1329), as [`PreparedLayout`] counts them for the same sparse-drawing threshold.
///
/// `decode` is the inspect's own text context, so text inside recomputed blocks is measured with
/// the same fonts that [`PreparedLayout::prepare`] frames the render with.
#[allow(clippy::too_many_arguments)]
pub(crate) fn compute_smart_bbox_details_for_inspect<'a>(
    doc: &'a CadDocument,
    path: &Path,
    decode: &crate::decode_ctx::DocDecodeCtx,
    raw_layout: &str,
    ents: &[&'a EntityType],
    layer_states: &HashMap<String, LayerState>,
    blk_bboxes: &HashMap<String, (f64, f64, f64, f64)>,
    xclip_index: &crate::scene_ir::XClipIndex,
    cos_a: f64,
    sin_a: f64,
    do_rot: bool,
    framing_entities: usize,
    boxes: &mut Vec<(f64, f64, f64, f64)>,
    box_is_text: &mut Vec<bool>,
) -> Option<SmartBBoxResult> {
    let resolved_xrefs = resolve_xrefs_rs(doc, path, 4);
    let underlay_pages = underlay::load_bounds(doc, path, layer_states, &resolved_xrefs);
    let local = underlay::LocalBounds::new(&underlay_pages, doc, path);
    let shown = |e: &EntityType| local.of(e);
    let owned_blk_bboxes;
    let eff_blk_bboxes = if !underlay_pages.is_empty() {
        owned_blk_bboxes = crate::geometry_core::compute_block_bboxes_with_decode(
            doc,
            layer_states,
            Some(xclip_index),
            Some(&shown),
            decode,
        );
        &owned_blk_bboxes
    } else {
        blk_bboxes
    };
    let prepared_xref_boxes = if !resolved_xrefs.is_empty() {
        PreparedXrefBboxNode::build_map(layer_states, &resolved_xrefs, &underlay_pages, &decode.shx_registry)
    } else {
        HashMap::new()
    };
    let xref_names_lower: HashSet<String> = resolved_xrefs
        .iter()
        .map(|x| x.block_name.to_ascii_lowercase())
        .collect();
    let is_ps = !raw_layout.eq_ignore_ascii_case("Model");
    let anno_scale = cad_enablers::document_annotation_scale(doc).name;
    let rot = Rotation2D { do_rot, cos_a, sin_a };

    let ps_viewports = if !prepared_xref_boxes.is_empty() || !underlay_pages.is_empty() || is_ps {
        adjust_inspect_xref_and_underlay_boxes(
            &InspectOverlayCtx {
                doc,
                path,
                layer_states,
                blk_bboxes,
                eff_blk_bboxes,
                xclip_index,
                underlay_pages: &underlay_pages,
                prepared_xref_boxes: &prepared_xref_boxes,
                anno_scale: &anno_scale,
                rot,
                decode,
            },
            ents,
            is_ps,
            boxes,
            box_is_text,
        )
    } else {
        Vec::new()
    };
    append_ps_viewport_boxes(is_ps, &ps_viewports, boxes, box_is_text);
    if framing_entities <= 4 {
        expand_sparse_inserts_into_boxes(
            &BboxScanCtx {
                doc,
                layer_states,
                xclip_index,
                blk_bboxes: eff_blk_bboxes,
                xref_names_lower: &xref_names_lower,
                rot,
                decode,
                shown: (!underlay_pages.is_empty()).then_some(&shown),
            },
            ents,
            boxes,
            box_is_text,
        );
    }

    let mut res_opt = if is_ps && !ps_viewports.is_empty() {
        smart_bbox_within_viewport_sheet(&ps_viewports, boxes, box_is_text)
    } else {
        compute_smart_bbox_with_stats_and_kinds(boxes, Some(box_is_text))
    };
    if is_ps {
        for vpe in &ps_viewports {
            let vb = viewport_box_2d(vpe);
            res_opt = Some(match res_opt {
                Some(r) => SmartBBoxResult {
                    sheet: union_box_opt(Some(r.sheet), vb),
                    extents: union_box_opt(Some(r.extents), vb),
                    outliers_excluded: r.outliers_excluded,
                    excluded_outlier_clusters: r.excluded_outlier_clusters,
                },
                None => SmartBBoxResult {
                    sheet: vb,
                    extents: vb,
                    outliers_excluded: 0,
                    excluded_outlier_clusters: 0,
                },
            });
        }
    }
    res_opt
}

fn xref_insert_attrib_only_bbox(
    doc: &CadDocument,
    ins: &acadrust::entities::Insert,
    layer_states: &HashMap<String, LayerState>,
    xclip_index: &crate::scene_ir::XClipIndex,
    anno: &crate::scene_ir::SceneMat2D,
    rot: Rotation2D,
    decode: &crate::decode_ctx::DocDecodeCtx,
) -> Option<(f64, f64, f64, f64)> {
    let Rotation2D { do_rot, cos_a, sin_a } = rot;
    if ins.attributes.is_empty() {
        return None;
    }
    if anno.is_identity() {
        return crate::geometry_core::transform_insert_local_box_rotated_with_layers(
            doc,
            ins,
            None,
            Some(layer_states),
            Some(xclip_index),
            cos_a,
            sin_a,
            do_rot,
            false,
            Some(decode),
        );
    }
    let (l, b, r, t) = crate::geometry_core::transform_insert_local_box_rotated_with_layers(
        doc,
        ins,
        None,
        Some(layer_states),
        Some(xclip_index),
        1.0,
        0.0,
        false,
        false,
        Some(decode),
    )?;
    crate::geometry_core::visual_corners_aabb_xf(
        Some([(l, b), (r, b), (r, t), (l, t)]),
        Some(*anno),
        do_rot,
        cos_a,
        sin_a,
    )
    .map(|[x0, y0, x1, y1]| (x0, y0, x1, y1))
}

enum XrefModelBboxEntry<'a> {
    ChildXref(&'a acadrust::entities::Insert),
    LocalInsert {
        ins: &'a acadrust::entities::Insert,
        unclipped_box: Option<(f64, f64, f64, f64)>,
    },
    Segment(&'a acadrust::entities::Line),
    Point(acadrust::types::Vector3),
    Box((f64, f64, f64, f64)),
}

struct PreparedXrefBboxNode<'a> {
    xref: &'a ResolvedXref,
    /// The XREF's own code page with the host's SHX registry, which the painter strokes
    /// XREF text from (`text_shx_reg` is not swapped when it enters an XREF).
    decode: Arc<crate::decode_ctx::DocDecodeCtx>,
    eff_layer_states: HashMap<String, LayerState>,
    xclip_index: crate::scene_ir::XClipIndex,
    local_entries: Vec<XrefModelBboxEntry<'a>>,
    children: HashMap<String, PreparedXrefBboxNode<'a>>,
}

impl<'a> PreparedXrefBboxNode<'a> {
    /// `pages` holds the attached PDF pages, so a page inside an external reference, or inside a
    /// block of one, counts with its whole outline. `text_shx` is the host's SHX registry, the
    /// one nested XREF text is painted with.
    fn build_map(
        parent_layer_states: &HashMap<String, LayerState>,
        resolved: &'a [ResolvedXref],
        pages: &UnderlayPages,
        text_shx: &Arc<crate::shx_font::ShxFontRegistry>,
    ) -> HashMap<String, Self> {
        let mut out = HashMap::with_capacity(resolved.len());
        for xr in resolved {
            let eff_layer_states = crate::effective_xref_layer_states(parent_layer_states, xr);
            let xclip_index = crate::scene_ir::build_xclip_index(&xr.doc);
            let local = underlay::LocalBounds::new(pages, &xr.doc, &xr.resolved_path);
            let shown = |e: &EntityType| local.of(e);
            let decode = xr.decode_ctx.with_shx_registry(Arc::clone(text_shx));
            let blk_bboxes = crate::geometry_core::compute_block_bboxes_with_decode(
                &xr.doc,
                &eff_layer_states,
                Some(&xclip_index),
                Some(&shown),
                &decode,
            );
            let children = Self::build_map(&eff_layer_states, &xr.children, pages, text_shx);
            let anno_scale = cad_enablers::document_annotation_scale(&xr.doc).name;
            let mut local_entries = Vec::new();
            if let Some(model) = xr.doc.block_records.get("*Model_Space") {
                for xe in model.entity_handles.iter().filter_map(|h| xr.doc.get_entity(*h)) {
                    if !entity_is_visible(xe, &eff_layer_states)
                        || cad_kernel::is_dynamic_constraint_layer(&xe.common().layer)
                    {
                        continue;
                    }
                    // XREF model space has instance semantics (SceneIR walks it with a
                    // non-empty block path), while the bound helpers below treat an ATTDEF
                    // as standalone. Drop templates here so both bound branches agree.
                    if let EntityType::AttributeDefinition(def) = xe {
                        if crate::scene_ir::attdef_instance_value(def).is_none() {
                            continue;
                        }
                    }
                    let Some(anno) = crate::scene_ir::evaluate_entity_annotative_mat2d(
                        &xr.doc,
                        xe,
                        &anno_scale,
                    ) else {
                        continue;
                    };
                    if let Some(sub_ins) = cad_kernel::as_insert(xe) {
                        if children.contains_key(&sub_ins.block_name.to_ascii_lowercase()) {
                            local_entries.push(XrefModelBboxEntry::ChildXref(sub_ins));
                            continue;
                        }
                        if anno.is_identity() {
                            let unclipped_box =
                                crate::geometry_core::entity_bbox_rotated_indexed_with_decode(
                                    &xr.doc,
                                    xe,
                                    &blk_bboxes,
                                    Some(&eff_layer_states),
                                    Some(&xclip_index),
                                    (1.0, 0.0, false),
                                    Some(&*decode),
                                );
                            local_entries.push(XrefModelBboxEntry::LocalInsert {
                                ins: sub_ins,
                                unclipped_box,
                            });
                            continue;
                        }
                    }
                    if anno.is_identity() {
                        match xe {
                            EntityType::Line(ln) => {
                                local_entries.push(XrefModelBboxEntry::Segment(ln));
                                continue;
                            }
                            EntityType::Point(pt) => {
                                local_entries.push(XrefModelBboxEntry::Point(pt.location));
                                continue;
                            }
                            _ => {}
                        }
                    }
                    let page_box = underlay::shown_bounds(pages, &xr.doc, xe, &xr.resolved_path, |x, y| {
                        anno.apply(x, y)
                    });
                    let bb_opt = if page_box.is_some() {
                        page_box
                    } else if anno.is_identity() {
                        crate::geometry_core::entity_bbox_rotated_indexed_with_decode(
                            &xr.doc,
                            xe,
                            &blk_bboxes,
                            Some(&eff_layer_states),
                            Some(&xclip_index),
                            (1.0, 0.0, false),
                            Some(&*decode),
                        )
                    } else {
                        let view = crate::geometry_core::BboxViewCtx { doc: &xr.doc, blk_bboxes: &blk_bboxes, layer_states: &eff_layer_states, xclip_index: &xclip_index };
                        crate::geometry_core::estimated_bounds(crate::geometry_core::annotated_entity_bbox_with_decode(
                            &view, xe, &anno, (1.0, 0.0, false), Some(&*decode),
                        ))
                    };
                    if let Some(bb) = bb_opt {
                        local_entries.push(XrefModelBboxEntry::Box(bb));
                    }
                }
            }
            out.insert(
                xr.block_name.to_ascii_lowercase(),
                Self {
                    xref: xr,
                    decode,
                    eff_layer_states,
                    xclip_index,
                    local_entries,
                    children,
                },
            );
        }
        out
    }
}

fn collect_prepared_xref_insert_boxes(
    walk: &XrefBoxWalk<'_, '_>,
    ins: &acadrust::entities::Insert,
    parent_mat: Mat4,
    clips: &[crate::scene_ir::ActiveClip],
    depth: usize,
    out: &mut Vec<(f64, f64, f64, f64)>,
) {
    let XrefBoxWalk {
        parent_doc,
        parent_xclip_index,
        xref_map,
        rot,
    } = *walk;
    let Rotation2D { do_rot, cos_a, sin_a } = rot;
    // Resolved XREFs already have a canonical file cycle guard.
    // Each level uses a different document's block names.
    if crate::check_block_expand(depth, &ins.block_name, &[]) != crate::BlockExpandGuard::Allow {
        return;
    }
    let Some(node) = xref_map.get(&ins.block_name.to_ascii_lowercase()) else {
        return;
    };
    let base_pt = cad_kernel::block_base_point(parent_doc, &ins.block_name);
    let owned_single_clip = if parent_xclip_index.is_none() && ins.common.xdictionary_handle.is_some() {
        crate::scene_ir::XClipIndex::resolve_single_clip(parent_doc, ins)
    } else {
        None
    };
    let local_clip = parent_xclip_index
        .and_then(|idx| idx.get(ins))
        .or(owned_single_clip.as_ref());

    let rot_mat = if do_rot {
        Mat4::rotation_z(sin_a.atan2(cos_a))
    } else {
        Mat4::IDENTITY
    };
    let apply_rot = |x: f64, y: f64| -> (f64, f64) {
        if do_rot { rot_xy(x, y, cos_a, sin_a) } else { (x, y) }
    };
    let clamp_to_clips =
        |mut wb: (f64, f64, f64, f64), active: &[crate::scene_ir::ActiveClip]| -> Option<(f64, f64, f64, f64)> {
            if !is_finite_box(wb) {
                return None;
            }
            for c in active {
                wb = c.clamp_box(wb)?;
            }
            Some(wb)
        };

    let insbase = node.xref.doc.header.model_space_insertion_base;
    let total_cells = cad_kernel::minsert_raw_cell_count(ins);
    let (cells, _) = if clips.is_empty() && local_clip.is_none() && total_cells > 64 {
        cad_kernel::expand_insert_corner_cells_se3(ins, base_pt, None, cad_kernel::MAX_MINSERT_DIM)
    } else {
        cad_kernel::expand_insert_cells_se3(ins, base_pt, None, cad_kernel::MAX_MINSERT_DIM)
    };

    let mut next_clips = clips.to_vec();
    for cell in cells {
        let child_world = parent_mat.mul(&cell.mat4);
        next_clips.truncate(clips.len());
        if let Some(clip) = local_clip {
            next_clips.push(crate::scene_ir::ActiveClip::new(
                clip.placed(|x, y| {
                    let (wx, wy) = child_world.apply_xy(x, y);
                    apply_rot(wx, wy)
                }),
                clip.inverted,
            ));
        }
        let x_mat = child_world.mul(&Mat4::translation(-insbase.x, -insbase.y, -insbase.z));
        let rx_mat = rot_mat.mul(&x_mat);

        for entry in &node.local_entries {
            match *entry {
                XrefModelBboxEntry::ChildXref(sub_ins) => {
                    if let Some(att_bb) = xref_insert_attrib_only_bbox(
                        &node.xref.doc,
                        sub_ins,
                        &node.eff_layer_states,
                        &node.xclip_index,
                        &crate::scene_ir::SceneMat2D::identity(),
                        Rotation2D::IDENTITY,
                        &node.decode,
                    ) {
                        let corners = [
                            (att_bb.0, att_bb.1),
                            (att_bb.2, att_bb.1),
                            (att_bb.2, att_bb.3),
                            (att_bb.0, att_bb.3),
                        ];
                        let (mut x0, mut y0, mut x1, mut y1) =
                            (f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY);
                        for (cx, cy) in corners {
                            let (rx, ry) = rx_mat.apply_xy(cx, cy);
                            x0 = x0.min(rx);
                            y0 = y0.min(ry);
                            x1 = x1.max(rx);
                            y1 = y1.max(ry);
                        }
                        if let Some(wb) = clamp_to_clips((x0, y0, x1, y1), &next_clips) {
                            out.push(wb);
                        }
                    }
                    collect_prepared_xref_insert_boxes(
                        &XrefBoxWalk {
                            parent_doc: &node.xref.doc,
                            parent_xclip_index: Some(&node.xclip_index),
                            xref_map: &node.children,
                            rot,
                        },
                        sub_ins,
                        x_mat,
                        &next_clips,
                        depth + 1,
                        out,
                    );
                }
                XrefModelBboxEntry::LocalInsert {
                    ins: sub_ins,
                    unclipped_box,
                } => {
                    if !next_clips.is_empty() || node.xclip_index.get(sub_ins).is_some() {
                        let mut budget = 2048usize;
                        let mut stack = Vec::new();
                        match crate::geometry_core::exact_insert_bbox_mat4_with_clips(
                            &node.xref.doc,
                            sub_ins,
                            &rx_mat,
                            Some(&node.eff_layer_states),
                            Some(&node.xclip_index),
                            &next_clips,
                            &mut stack,
                            &mut budget,
                            depth + 1,
                            false,
                            Some(&*node.decode),
                        ) {
                            crate::geometry_core::ExactInsertBbox::Computed(Some(wb)) => {
                                out.push(wb);
                                continue;
                            }
                            crate::geometry_core::ExactInsertBbox::Computed(None) => continue,
                            crate::geometry_core::ExactInsertBbox::Fallback => {}
                        }
                    }
                    if let Some((bx0, by0, bx1, by1)) = unclipped_box {
                        let corners = [(bx0, by0), (bx1, by0), (bx1, by1), (bx0, by1)];
                        let (mut x0, mut y0, mut x1, mut y1) =
                            (f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY);
                        for (cx, cy) in corners {
                            let (rx, ry) = rx_mat.apply_xy(cx, cy);
                            x0 = x0.min(rx);
                            y0 = y0.min(ry);
                            x1 = x1.max(rx);
                            y1 = y1.max(ry);
                        }
                        if let Some(wb) = clamp_to_clips((x0, y0, x1, y1), &next_clips) {
                            out.push(wb);
                        }
                    }
                }
                XrefModelBboxEntry::Segment(ln) => {
                    if cad_kernel::entity_geom::polyline::is_degenerate_origin_line(ln, &rx_mat) {
                        continue;
                    }
                    let p0 = rx_mat.apply_xyz_xy(ln.start.x, ln.start.y, ln.start.z);
                    let p1 = rx_mat.apply_xyz_xy(ln.end.x, ln.end.y, ln.end.z);
                    if next_clips.is_empty() {
                        let wb = (p0.0.min(p1.0), p0.1.min(p1.1), p0.0.max(p1.0), p0.1.max(p1.1));
                        if is_finite_box(wb) {
                            out.push(wb);
                        }
                    } else if let Some(wb) =
                        crate::scene_ir::ActiveClip::clip_segments_bbox(&next_clips, p0, p1)
                    {
                        if is_finite_box(wb) {
                            out.push(wb);
                        }
                    }
                }
                XrefModelBboxEntry::Point(pt) => {
                    let (rx, ry) = rx_mat.apply_xyz_xy(pt.x, pt.y, pt.z);
                    if rx.is_finite() && ry.is_finite() && next_clips.iter().all(|c| c.passes(rx, ry)) {
                        out.push((rx, ry, rx, ry));
                    }
                }
                XrefModelBboxEntry::Box((bx0, by0, bx1, by1)) => {
                    let corners = [(bx0, by0), (bx1, by0), (bx1, by1), (bx0, by1)];
                    let (mut xmin, mut ymin, mut xmax, mut ymax) =
                        (f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY);
                    for (cx, cy) in corners {
                        let (rx, ry) = rx_mat.apply_xy(cx, cy);
                        xmin = xmin.min(rx);
                        ymin = ymin.min(ry);
                        xmax = xmax.max(rx);
                        ymax = ymax.max(ry);
                    }
                    if let Some(wb) = clamp_to_clips((xmin, ymin, xmax, ymax), &next_clips) {
                        out.push(wb);
                    }
                }
            }
        }
    }
}

// ============================================================================
// Helper Filters
// ============================================================================

/// `text_only` (labels-json) pre-filter. It must admit every entity `emit_placed_entity` can turn
/// into a label, or labels-json silently drops text a full render draws (#1286); whether an ATTDEF
/// actually emits is still decided by `attdef_value` (constant / visible).
fn can_emit_text(e: &EntityType) -> bool {
    matches!(
        e,
        // Label-only exports still need the masks in draw order.
        EntityType::Wipeout(_)
            | EntityType::Text(_)
            | EntityType::MText(_)
            | EntityType::AttributeEntity(_)
            | EntityType::AttributeDefinition(_)
            | EntityType::Dimension(_)
            | EntityType::Table(_)
            | EntityType::MultiLeader(_)
            | EntityType::Tolerance(_)
            | EntityType::Unknown(_)
            | EntityType::Extended(_)
    )
}

fn resolve_entity_color(
    color: Color,
    eff_layer_lower: &str,
    layer_states: &HashMap<String, LayerState>,
    parent_color: ResolvedColor,
) -> ResolvedColor {
    match color {
        Color::ByBlock => parent_color,
        Color::Index(0) => parent_color,
        Color::ByLayer | Color::None => {
            if let Some(ls) = layer_states.get(eff_layer_lower) {
                if let Some((r, g, b)) = ls.true_color {
                    return ResolvedColor::Rgb([r, g, b]);
                }
                ResolvedColor::Aci(ls.aci.clamp(1, 255) as u8)
            } else {
                ResolvedColor::Aci(7)
            }
        }
        Color::Index(idx) => ResolvedColor::Aci(idx),
        Color::Rgb { r, g, b } => ResolvedColor::Rgb([r, g, b]),
    }
}

fn resolve_entity_alpha(
    t: acadrust::types::Transparency,
    eff_layer_lower: &str,
    layer_states: &HashMap<String, LayerState>,
    parent_alpha: u8,
) -> u8 {
    match t {
        acadrust::types::Transparency::Explicit(val) => 255u8.saturating_sub(val).max(16),
        acadrust::types::Transparency::ByBlock => parent_alpha,
        acadrust::types::Transparency::ByLayer => layer_states
            .get(eff_layer_lower)
            .map(|ls| ls.transparency_alpha)
            .unwrap_or(255),
    }
}

fn resolve_lineweight_mm_x100(
    lw: LineWeight,
    eff_layer_lower: &str,
    layer_states: &HashMap<String, LayerState>,
) -> Option<u16> {
    let mm = match lw {
        LineWeight::ByLayer => layer_states
            .get(eff_layer_lower)
            .and_then(|ls| ls.lineweight_mm),
        LineWeight::Value(_) => lw.millimeters(),
        _ => None,
    };
    // Zero is an explicit hairline, not a missing/default lineweight.
    mm.filter(|&v| v.is_finite() && v >= 0.0)
        .map(|v| (v * 100.0).round().clamp(0.0, 2110.0) as u16)
}

// ============================================================================
// Core Normalizer Context
// ============================================================================

fn build_complex_linetype_map(doc: &CadDocument) -> HashMap<String, &LineType> {
    doc.line_types
        .iter()
        .filter(|lt| linetype::is_complex_linetype(lt))
        .map(|lt| (lt.name.to_ascii_lowercase(), lt))
        .collect()
}

struct PreparedRichXref<'a> {
    prep_id: usize,
    xref: &'a ResolvedXref,
    eff_layer_states: Arc<HashMap<String, LayerState>>,
    sort_index: Arc<SortOrderIndex<'a>>,
    text_styles: Arc<HashMap<String, (f64, f64)>>,
    text_style_fonts: Arc<HashMap<String, (String, String)>>,
    xclip_index: Arc<crate::scene_ir::XClipIndex>,
    anno_active_scale_name: String,
    lt_by_handle: Arc<HashMap<Handle, String>>,
    linked_mtext_col_widths: Arc<HashMap<Handle, f64>>,
    complex_linetypes: Arc<HashMap<String, &'a LineType>>,
    proxy_banners: crate::cad_protocol::ProxyBannerRegistry,
    children: Arc<HashMap<String, Arc<PreparedRichXref<'a>>>>,
}

impl<'a> PreparedRichXref<'a> {
    fn build_map(
        parent_layer_states: &HashMap<String, LayerState>,
        resolved: &'a [ResolvedXref],
        merged_linetypes: &mut HashMap<String, Vec<f64>>,
        next_prep_id: &mut usize,
    ) -> Arc<HashMap<String, Arc<Self>>> {
        let mut out = HashMap::with_capacity(resolved.len());
        for xr in resolved {
            let prep = Self::build(parent_layer_states, xr, merged_linetypes, next_prep_id);
            out.insert(xr.block_name.to_ascii_lowercase(), Arc::new(prep));
        }
        Arc::new(out)
    }

    fn build(
        parent_layer_states: &HashMap<String, LayerState>,
        xr: &'a ResolvedXref,
        merged_linetypes: &mut HashMap<String, Vec<f64>>,
        next_prep_id: &mut usize,
    ) -> Self {
        let prep_id = *next_prep_id;
        *next_prep_id += 1;
        let eff_layer_states = Arc::new(crate::effective_xref_layer_states(parent_layer_states, xr));
        let (child_lt, child_lt_h) = build_linetype_tables(&xr.doc);
        for (k, v) in child_lt {
            merged_linetypes.entry(k).or_insert(v);
        }
        let child_complex_lt = build_complex_linetype_map(&xr.doc);
        let children =
            Self::build_map(&eff_layer_states, &xr.children, merged_linetypes, next_prep_id);
        Self {
            prep_id,
            xref: xr,
            eff_layer_states,
            sort_index: Arc::new(SortOrderIndex::build(&xr.doc)),
            text_styles: Arc::new(xr.text_styles.clone()),
            text_style_fonts: Arc::new(build_text_style_font_map(&xr.doc)),
            xclip_index: Arc::new(crate::scene_ir::build_xclip_index(&xr.doc)),
            anno_active_scale_name: cad_enablers::document_annotation_scale(&xr.doc).name,
            lt_by_handle: Arc::new(child_lt_h),
            linked_mtext_col_widths: Arc::new(
                super::text_layout::collect_linked_mtext_column_widths(&xr.doc),
            ),
            complex_linetypes: Arc::new(child_complex_lt),
            proxy_banners: crate::cad_protocol::ProxyBannerRegistry::from_doc(&xr.doc),
            children,
        }
    }

    /// The pages of attached PDF files. They are drawn like external references.
    fn build_pages(
        pages: &'a UnderlayPages,
        merged_linetypes: &mut HashMap<String, Vec<f64>>,
        next_prep_id: &mut usize,
    ) -> HashMap<PageKey, (&'a UnderlayPage, Arc<Self>)> {
        let mut out = HashMap::new();
        for (key, page) in pages {
            let Some(page) = page else { continue };
            let prep = Self::build(&HashMap::new(), &page.content, merged_linetypes, next_prep_id);
            out.insert(key.clone(), (page, Arc::new(prep)));
        }
        out
    }

    fn collect_flat<'b>(
        map: &'b HashMap<String, Arc<Self>>,
        by_id: &mut Vec<Option<&'b Arc<Self>>>,
    ) {
        for prep in map.values() {
            if prep.prep_id >= by_id.len() {
                by_id.resize(prep.prep_id + 1, None);
            }
            by_id[prep.prep_id] = Some(prep);
            Self::collect_flat(&prep.children, by_id);
        }
    }
}

struct HatchBodyMeta<'w> {
    rem_hatch_segs: usize,
    stroke_px: f64,
    alpha_u8: u8,
    style_id: crate::rich_ir::StyleId,
    clip_id: Option<u32>,
    world: &'w cad_kernel::transform::Mat4,
}

fn placed_xy(world: &Mat4, points: &[Vector3]) -> Vec<[f64; 2]> {
    points.iter().map(|p| world.apply_xyz_xy(p.x, p.y, p.z).into()).collect()
}

struct RichBuildCtx<'a> {
    curves: crate::curve_cache::CurveCache,
    doc: &'a CadDocument,
    decode_ctx: Arc<crate::decode_ctx::DocDecodeCtx>,
    parent_path: &'a Path,
    layer_states: Arc<HashMap<String, LayerState>>,
    sort_index: Arc<SortOrderIndex<'a>>,
    text_styles: Arc<HashMap<String, (f64, f64)>>,
    text_style_fonts: Arc<HashMap<String, (String, String)>>,
    xref_map: Arc<HashMap<String, Arc<PreparedRichXref<'a>>>>,
    underlay_pages: HashMap<PageKey, (&'a UnderlayPage, Arc<PreparedRichXref<'a>>)>,
    xclip_index: Arc<crate::scene_ir::XClipIndex>,
    anno_active_scale_name: String,
    lt_by_handle: Arc<HashMap<Handle, String>>,
    linked_mtext_col_widths: Arc<HashMap<Handle, f64>>,
    complex_linetypes: Arc<HashMap<String, &'a LineType>>,
    merged_linetypes: HashMap<String, Vec<f64>>,
    in_xref: bool,
    in_underlay_page: bool,
    is_paper_space: bool,
    shx_reg: Option<Arc<crate::shx_font::ShxFontRegistry>>,
    /// Where text is stroked from: the registry the backends draw SHX text with.
    text_shx_reg: Arc<crate::shx_font::ShxFontRegistry>,
    layout_font: Option<&'a crate::lazy_font::LazyFont>,
    global_lt_scale: f64,
    /// Extra linetype scale multiplier for PaperSpace viewports when `PSLTSCALE == 0`
    /// (`1.0` in ModelSpace and when `PSLTSCALE == 1`). Block `INSERT` scaling never
    /// scales linetype dash lengths in AutoCAD.
    vp_lt_scale: f64,
    vp_frozen_layers: HashSet<String>,
    /// Per-viewport layer property overrides (`ADSK_XREC_LAYER_{COLOR,ALPHA,LINEWT,LINETYPE}_OVR`),
    /// populated while traversing a PaperSpace viewport and cleared afterward.
    vp_layer_overrides: HashMap<String, LayerState>,
    parent_alpha: u8,
    layer_filter: Option<HashSet<String>>,
    raster_cache: HashMap<PathBuf, Option<Arc<raster_vpclip::DecodedRasterImage>>>,
    proxy_banners: crate::cad_protocol::ProxyBannerRegistry,

    // Build configuration
    px_per_unit: f64,
    view_span_world: f64,
    subpixel_cull: bool,
    mega_guard: bool,
    allow_raster_lod: bool,
    text_only: bool,
    expand_complex_linetypes: bool,
    generate_hatch_patterns: bool,
    decode_rasters: bool,
    include_nonplot: bool,
    skip_acis_wireframe: bool,
    shaded_3d_handles: Option<&'a std::collections::HashSet<acadrust::Handle>>,

    // Accumulated IR outputs
    styles: StyleTable,
    clips: Vec<ClipRegion>,
    primitives: Vec<RichPrimitive>,
    origins: super::Origins,
    sources: Sources,
    // Only vector backends with geometric (butt/miter) pen support opt in.
    pdf: Option<PdfPrimitives>,
    in_dimension_graphics: bool,
    origin_path: OriginPath,
    trace_path: Vec<String>,
    next_label_group: u32,
    viewport_rendered: bool,
    wide_dash_fallbacks: WideDashFallbacks,
    unsupported_count: usize,
    unsupported_kinds: Vec<&'static str>,
    complex_linetype_texts: usize,
    linetype_rep_limits: linetype::RepLimitHits,
    linetype_source: Handle,
    exploded_fallbacks: usize,
    raster_quads: usize,
    nonrect_vpclips: usize,
    hatch_limits: super::HatchLimits,
    depth_truncated_count: usize,
    cycle_refs_count: usize,
    unresolved_block_refs: usize,
    hidden_layer_entity_count: usize,
    hidden_by_layer: std::collections::BTreeMap<String, usize>,
    /// Cumulative non-solid HATCH pattern segments emitted across the entire sheet (OOM cap).
    hatch_segments_total: usize,
    /// Cumulative decoded raster RGBA bytes cached in `raster_cache` (OOM cap).
    raster_decoded_bytes: usize,
    /// Per-block static polyline prototype cache for CPU `INSERT` instancing.
    block_protos: HashMap<Handle, Option<Vec<ProtoStroke>>>,
}

#[derive(Clone)]
struct ProtoStroke {
    handle: Handle,
    pts: Vec<[f64; 3]>,
    closed: bool,
    layer: String,
    layer_lower: String,
    layer_is_zero: bool,
    color: Color,
    line_weight: LineWeight,
    transparency: acadrust::types::Transparency,
    linetype_raw_lower: String,
    lt_scale: f64,
}

#[derive(Clone, Copy)]
struct PolylineStyle<'a> {
    style_id: StyleId,
    lt_name: &'a str,
    ent_ltscale: f64,
    width_mul: f32,
    constant_width_world: f64,
    clip_id: Option<u32>,
}

impl<'a> PolylineStyle<'a> {
    #[inline]
    fn new(style_id: StyleId, lt_name: &'a str, ent_ltscale: f64, clip_id: Option<u32>) -> Self {
        Self {
            style_id,
            lt_name,
            ent_ltscale,
            width_mul: 1.0,
            constant_width_world: 0.0,
            clip_id,
        }
    }

    #[inline]
    fn with_constant_width(mut self, constant_width_world: f64) -> Self {
        self.constant_width_world = constant_width_world;
        self
    }
}

#[derive(Clone, Copy)]
struct WalkCtx<'a> {
    mat: &'a Mat4,
    parent_color: ResolvedColor,
    parent_lt: &'a str,
    parent_layer: &'a str,
    clip_id: Option<u32>,
    depth: usize,
}

fn layout_custom_text_span(
    font: Option<&crate::lazy_font::LazyFont>,
    span: &crate::protocol::CustomTextSpan,
    metrics: ([f64; 2], f64, f64),
    raw: &str,
) -> (Vec<String>, [f64; 2], f32, f64) {
    let ([wx, wy], mat_scale, height_world) = metrics;
    let wf = span
        .width_factor
        .filter(|w| w.is_finite() && *w > 0.0)
        .unwrap_or(0.85);
    let lines: Vec<String> = match span.wrap_width.filter(|w| w.is_finite() && *w > 0.0) {
        Some(wrap_w) => crate::rich_ir::text_layout::wrap_lines_with_font(
            font,
            raw,
            (wrap_w * mat_scale) / height_world,
            wf,
        ),
        None => raw
            .split('\n')
            .map(|l| l.trim_end_matches('\r').to_string())
            .collect(),
    };
    let non_empty_count = lines.iter().filter(|l| !l.trim_end().is_empty()).count();
    let is_wrapped = span.wrap_width.is_some() && non_empty_count > 1;
    let default_step = span
        .line_step
        .filter(|s| s.is_finite() && *s > 0.0)
        .map(|s| s * mat_scale)
        .unwrap_or_else(|| {
            if is_wrapped {
                height_world * 1.35
            } else {
                height_world * 1.5
            }
        });
    let line_step = if is_wrapped {
        match span.box_height.filter(|bh| bh.is_finite() && *bh > 0.0) {
            Some(bh) => {
                let bh_world = bh * mat_scale;
                if bh_world > height_world
                    && (non_empty_count - 1) as f64 * default_step + height_world > bh_world
                {
                    ((bh_world - height_world) / (non_empty_count - 1) as f64).max(height_world)
                } else {
                    default_step
                }
            }
            None => default_step,
        }
    } else {
        default_step
    };
    if is_wrapped {
        let wrap_w_world = span.wrap_width.unwrap_or(0.0) * mat_scale;
        let rot = span.rotation_rad;
        let (tx, ty) = (rot.cos(), rot.sin());
        let (nx, ny) = (rot.sin(), -rot.cos());
        let left_shift = f64::from(span.align_x) * wrap_w_world;
        let top_shift =
            (1.0 - f64::from(span.align_y)) * ((non_empty_count - 1) as f64) * line_step;
        let bx = wx - left_shift * tx - top_shift * nx;
        let by = wy - left_shift * ty - top_shift * ny;
        (lines, [bx, by], 0.0_f32, line_step)
    } else {
        (lines, [wx, wy], span.align_x, line_step)
    }
}

/// The exact spans of a spline. A closed spline with open ends also gets the line between them.
fn spline_cubics(part: &cad_kernel::curves::SplinePart, closed: bool) -> Option<Vec<[[f64; 2]; 4]>> {
    let mut curve = part.cubics()?;
    let (first, last) = (curve.first()?.p0, curve.last()?.p3);
    if closed && first != last {
        let line = kurbo::Line::new(last, first);
        curve.push(kurbo::PathSeg::from(line).to_cubic());
    }
    Some(curve.iter().map(|c| [c.p0, c.p1, c.p2, c.p3].map(|p| [p.x, p.y])).collect())
}

fn projected_arc_to_cubics(
    arc: cad_kernel::transform::ProjectedArc,
    major_px: f64,
) -> Option<Vec<[[f64; 2]; 4]>> {
    if !arc.sweep.is_finite() || arc.sweep.abs() <= 1e-6 {
        return None;
    }
    let tol = (0.015 / major_px.max(1.0)).clamp(1e-5, 5e-3);
    let unit_arc = kurbo::Arc::new(
        kurbo::Point::ZERO,
        kurbo::Vec2::new(1.0, 1.0),
        arc.start,
        arc.sweep,
        0.0,
    );
    let map = |p: kurbo::Point| {
        [
            arc.center.0 + arc.u.0 * p.x + arc.v.0 * p.y,
            arc.center.1 + arc.u.1 * p.x + arc.v.1 * p.y,
        ]
    };
    let mut p0 = map(kurbo::Point::new(arc.start.cos(), arc.start.sin()));
    let mut out = Vec::new();
    unit_arc.to_cubic_beziers(tol, |p1, p2, p3| {
        let q1 = map(p1);
        let q2 = map(p2);
        let q3 = map(p3);
        if p0[0].is_finite()
            && p0[1].is_finite()
            && q1[0].is_finite()
            && q1[1].is_finite()
            && q2[0].is_finite()
            && q2[1].is_finite()
            && q3[0].is_finite()
            && q3[1].is_finite()
        {
            out.push([p0, q1, q2, q3]);
        }
        p0 = q3;
    });
    (!out.is_empty()).then_some(out)
}

impl<'a> RichBuildCtx<'a> {
    fn skipped(&self, handle: u64, kind: &str, reason: &str) {
        crate::cad_trace!("render.skip", "path"=>self.trace_path,
            "handle"=>format!("{handle:X}"), "type"=>kind, "reason"=>reason);
    }

    fn skip_entity(&self, e: &EntityType, reason: &str) {
        self.skipped(e.common().handle.value(), crate::dxftype_name(e), reason);
    }

    fn record_hidden_layer_skip(&mut self, layer: &str) {
        let raw = if layer.is_empty() { "0" } else { layer };
        let canon = self
            .layer_states
            .get(&raw.to_ascii_lowercase())
            .map(|ls| ls.canonical_name.clone())
            .unwrap_or_else(|| raw.to_string());
        self.hidden_layer_entity_count += 1;
        *self.hidden_by_layer.entry(canon).or_insert(0) += 1;
    }

    fn note_walk_limit(&mut self) {
        if let Some(pdf) = &mut self.pdf {
            pdf.walk_limited = true;
        }
    }

    fn note_unsupported(&mut self, kind: &'static str) {
        self.unsupported_count += 1;
        if !self.unsupported_kinds.contains(&kind) {
            self.unsupported_kinds.push(kind);
        }
    }

    fn style_font_pair(&self, style: &str) -> (String, String) {
        self.text_style_fonts
            .get(&style.to_ascii_lowercase())
            .cloned()
            .unwrap_or_default()
    }

    fn style_font_name(&self, style: &str) -> &str {
        self.text_style_fonts
            .get(&style.to_ascii_lowercase())
            .map(|(p, b)| if !p.is_empty() { p.as_str() } else { b.as_str() })
            .unwrap_or("")
    }

    fn resolve_entity_linetype_name(&self, e: &EntityType, eff_layer_lower: &str, parent_lt: &str) -> String {
        let c = e.common();
        let raw = if !c.linetype.is_empty() {
            c.linetype.to_ascii_lowercase()
        } else if let Some(h) = c.linetype_handle {
            self.lt_by_handle.get(&h).cloned().unwrap_or_default()
        } else {
            String::new()
        };
        self.resolve_linetype_raw(&raw, eff_layer_lower, parent_lt)
    }

    fn resolve_linetype_raw(&self, raw: &str, eff_layer_lower: &str, parent_lt: &str) -> String {
        if raw == "byblock" {
            return parent_lt.to_string();
        }
        if raw.is_empty() || raw == "bylayer" {
            return self
                .vp_layer_overrides
                .get(eff_layer_lower)
                .or_else(|| self.layer_states.get(eff_layer_lower))
                .map(|ls| ls.linetype.to_ascii_lowercase())
                .unwrap_or_else(|| "continuous".to_string());
        }
        raw.to_string()
    }

    fn intern_fixed_style(&mut self, layer: &str, rgb: [u8; 3]) -> StyleId {
        self.styles.intern(StyleEntry {
            layer_name: layer.to_string(),
            color: ResolvedColor::FixedRgb(rgb),
            alpha: 255,
            lineweight_mm_x100: None,
            linetype_name: "continuous".to_string(),
            linetype_scale_bits: StyleEntry::encode_lt_scale(1.0),
        })
    }

    fn emit_leader_head(
        &mut self,
        tip: [f64; 2],
        next: [f64; 2],
        size: f64,
        style: StyleId,
        clip_id: Option<u32>,
    ) {
        let dx = next[0] - tip[0];
        let dy = next[1] - tip[1];
        let length = dx.hypot(dy);
        if length <= 0. || !length.is_finite() || !size.is_finite() || size <= 0. {
            return;
        }
        let scale = size.min(length * 0.35) / length;
        let (x, y) = (dx * scale, dy * scale);
        self.primitives.push(RichPrimitive::FilledContours {
            contours: vec![vec![
                tip,
                [tip[0] + x - y / 6., tip[1] + y + x / 6.],
                [tip[0] + x + y / 6., tip[1] + y - x / 6.],
            ]],
            fill_rule: RichFillRule::EvenOdd,
            use_fill_palette: false,
            alpha_override: None,
            gradient: None,
            style,
            clip_id,
        });
    }

    fn attach_last_bezier_cubics(&mut self, prev_len: usize, cubics: Option<Vec<[[f64; 2]; 4]>>) {
        let Some(cubics) = cubics.filter(|c| !c.is_empty()) else {
            return;
        };
        if self.primitives.len() == prev_len + 1 {
            if let Some(RichPrimitive::StrokePolyline { bezier_cubics, .. }) =
                self.primitives.last_mut()
            {
                *bezier_cubics = Some(Box::new(cubics));
            }
        }
    }

    /// Samples of the curve for the picture, and for a PDF the curve itself.
    fn emit_spline(&mut self, sp: &acadrust::entities::Spline, world: &Mat4, style: PolylineStyle<'_>) {
        let spans = self.pdf.is_some();
        let Ok(parts) = self.curves.splines().display_parts(sp, spans, |p| {
            let mut placed = world.transform_point(p);
            placed.z = 0.;
            placed
        }) else {
            return;
        };
        let closed = crate::curves::spline_closed(sp, parts.len());
        for part in parts {
            let cubics = if spans { spline_cubics(&part, closed) } else { None };
            let index = self.primitives.len();
            let points = part.points.into_iter().map(|p| [p.x, p.y]).collect();
            self.emit_polyline_with_linetype(points, closed, style);
            self.attach_last_bezier_cubics(index, cubics);
        }
    }

    /// Strokes a thin or evenly wide `LWPOLYLINE` / 2D `POLYLINE` with its linetype.
    ///
    /// With linetype generation off (PLINEGEN, group 70 bit 128 clear, AutoCAD's default for
    /// new polylines) every segment starts and ends its own pattern at its vertices, a bulge arc
    /// counting as one segment, exactly as the same segments drawn as separate lines. With it on,
    /// one pattern runs on along the whole polyline. A linetype that can never draw a gap looks
    /// the same either way, so it keeps one path and its joins: `CONTINUOUS` and its spellings,
    /// but also an `LTYPE` pattern every backend strokes solid (no gap, no dash, or only
    /// vanishing lengths). Zero-length segments draw nothing either way.
    fn emit_planar_polyline(
        &mut self,
        spec: &crate::entity_geom::polyline::PlanarPolylineSpec,
        px_scale: f64,
        plinegen: bool,
        style: PolylineStyle<'_>,
    ) {
        use crate::entity_geom::polyline::{sample_planar_bulge_world, sample_planar_bulge_world_segments};
        let one_segment = spec.raw_vertices.len() < 3 && !spec.closed;
        let can_dash = crate::render::linetype_can_dash(&self.merged_linetypes, style.lt_name);
        if plinegen || one_segment || !can_dash {
            let pts = sample_planar_bulge_world(spec, px_scale);
            self.emit_polyline_with_linetype(pts, spec.closed, style);
        } else {
            for run in sample_planar_bulge_world_segments(spec, px_scale) {
                if run.iter().any(|p| *p != run[0]) {
                    self.emit_polyline_with_linetype(run, false, style);
                }
            }
        }
    }

    fn emit_polyline_with_linetype(
        &mut self,
        pts: Vec<[f64; 2]>,
        closed: bool,
        style: PolylineStyle<'_>,
    ) {
        let PolylineStyle {
            style_id,
            lt_name,
            ent_ltscale,
            width_mul,
            constant_width_world,
            clip_id,
        } = style;
        if pts.len() < 2 {
            return;
        }
        let pts = if self.allow_raster_lod && self.pdf.is_none() && pts.len() >= 16 {
            simplify_polyline_for_screen(pts, closed, self.px_per_unit)
        } else {
            pts
        };
        if self.expand_complex_linetypes {
            let key = lt_name.to_ascii_lowercase();
            if let Some(&lt) = self.complex_linetypes.get(&key) {
                if linetype::is_complex_linetype(lt) {
                    let eff_scale = (ent_ltscale.abs().max(1e-6) * self.global_lt_scale * self.vp_lt_scale).clamp(1e-4, 1e6);
                    let expanded = linetype::expand_complex_linetype(
                        &pts,
                        closed,
                        lt,
                        eff_scale,
                        self.shx_reg.as_deref(),
                    );
                    if expanded.rep_limited {
                        self.linetype_rep_limits.record(self.parent_path, self.linetype_source);
                        // Preserve joins, closure and width, excluding non-finite samples
                        // just as the stepper does when building its arc-length table.
                        let mut pts = pts;
                        pts.retain(|p| p[0].is_finite() && p[1].is_finite());
                        self.primitives.push(RichPrimitive::StrokePolyline {
                            pts,
                            closed,
                            style: style_id,
                            width_mul,
                            constant_width_world,
                            force_solid: true,
                            explicit_dash_px: None,
                            bezier_cubics: None,
                            clip_id,
                        });
                        return;
                    }
                    let mut segs: Vec<([f64; 2], [f64; 2])> = Vec::with_capacity(
                        expanded.dashes.len() + expanded.shape_strokes.len(),
                    );
                    for seg in expanded.dashes {
                        for w in seg.windows(2) {
                            segs.push((w[0], w[1]));
                        }
                    }
                    for sh in expanded.shape_strokes {
                        for w in sh.windows(2) {
                            segs.push((w[0], w[1]));
                        }
                    }
                    if !segs.is_empty() {
                        self.primitives.push(RichPrimitive::StrokeSegments(Box::new(crate::rich_ir::StrokeSegmentsData {
                            segments: segs,
                            style: style_id,
                            width_mul,
                            force_solid: true,
                            hatch_clip_loops: None,
                            hatch_tiling: None,
                            clip_id,
                        })));
                    }
                    for txt in expanded.texts {
                        self.complex_linetype_texts += 1;
                        self.primitives.push(RichPrimitive::PositionedText(Box::new(crate::rich_ir::PositionedTextData {
                            text: txt.text,
                            anchor_world: txt.anchor,
                            height_world: txt.height,
                            width_factor: 0.85,
                            rotation_rad: txt.rotation_rad,
                            // AutoCAD lays linetype text out from its baseline start (or, once
                            // `U=` turns it, from the opposite corner); centring would push it
                            // back over the dash and below the line.
                            align_x: txt.align_x,
                            align_y: txt.align_y,
                            underlined: false,
                            primary_font: String::new(),
                            big_font: String::new(),
                            etype: "LINETYPE",
                            handle: None,
                            is_label: false,
                            label_group: None,
                            group_full_text: None,
                            group_anchor_world: None,
                            style: style_id,
                            clip_id,
                        })));
                    }
                    return;
                }
            }
        }
        self.primitives.push(RichPrimitive::StrokePolyline {
            pts,
            closed,
            style: style_id,
            width_mul,
            constant_width_world,
            force_solid: false,
            explicit_dash_px: None,
            bezier_cubics: None, clip_id,
        });
    }

    /// Emits one AutoCAD `IMAGE` entity: the decoded bitmap when possible, else a placeholder frame.
    ///
    /// DXF group code 70 bit 1 (`ImageDisplayFlags::SHOW_IMAGE`, the IMAGE "Show image" property)
    /// is honoured first: an image the author switched off is neither displayed nor plotted by
    /// AutoCAD, so it is skipped before any decode, quad or placeholder work. That is the drawing's
    /// intent rather than a rendering gap, so it is not reported through `note_unsupported`.
    fn emit_raster_image_or_placeholder(
        &mut self,
        img: &acadrust::entities::RasterImage,
        mat: SceneMat2D,
        alpha_u8: u8,
        eff_layer: &str,
        style_id: StyleId,
        clip_id: Option<u32>,
    ) {
        if !img.is_visible() {
            return;
        }
        if self.decode_rasters && self.emit_raster_quad(img, mat, alpha_u8, style_id, clip_id) {
            return;
        }

        self.note_unsupported("IMAGE");
        let w_px = img.size.x;
        let h_px = img.size.y;
        if !(w_px.is_finite() && h_px.is_finite() && w_px > 0.0 && h_px > 0.0) {
            return;
        }
        let ux = img.u_vector.x * w_px;
        let uy = img.u_vector.y * w_px;
        let vx = img.v_vector.x * h_px;
        let vy = img.v_vector.y * h_px;
        let p0 = mat.apply(img.insertion_point.x, img.insertion_point.y);
        let p1 = mat.apply(img.insertion_point.x + ux, img.insertion_point.y + uy);
        let p2 = mat.apply(
            img.insertion_point.x + ux + vx,
            img.insertion_point.y + uy + vy,
        );
        let p3 = mat.apply(img.insertion_point.x + vx, img.insertion_point.y + vy);

        let border_style = self.intern_fixed_style(eff_layer, [138, 152, 172]);
        let cross_style = self.intern_fixed_style(eff_layer, [206, 214, 224]);
        let label_style = self.intern_fixed_style(eff_layer, [110, 125, 145]);

        self.primitives.push(RichPrimitive::StrokePolyline {
            pts: vec![[p0.0, p0.1], [p1.0, p1.1], [p2.0, p2.1], [p3.0, p3.1]],
            closed: true,
            style: border_style,
            width_mul: 1.0,
            constant_width_world: 0.0,
            force_solid: false,
            explicit_dash_px: Some([6.0, 4.0]),
            bezier_cubics: None, clip_id,
        });
        self.primitives.push(RichPrimitive::StrokePolyline {
            pts: vec![[p0.0, p0.1], [p2.0, p2.1]],
            closed: false,
            style: cross_style,
            width_mul: 0.7,
            constant_width_world: 0.0,
            force_solid: true,
            explicit_dash_px: None,
            bezier_cubics: None, clip_id,
        });
        self.primitives.push(RichPrimitive::StrokePolyline {
            pts: vec![[p1.0, p1.1], [p3.0, p3.1]],
            closed: false,
            style: cross_style,
            width_mul: 0.7,
            constant_width_world: 0.0,
            force_solid: true,
            explicit_dash_px: None,
            bezier_cubics: None, clip_id,
        });

        let sw = ((p1.0 - p0.0).hypot(p1.1 - p0.1) * self.px_per_unit) as f32;
        let sh = ((p3.0 - p0.0).hypot(p3.1 - p0.1) * self.px_per_unit) as f32;
        if sw >= 44.0 && sh >= 22.0 {
            let mut fname = img.file_path.trim().to_string();
            if fname.is_empty() {
                if let Some(dh) = img.definition_handle {
                    if let Some(acadrust::objects::ObjectType::ImageDefinition(def)) =
                        self.doc.objects.get(&dh)
                    {
                        fname = def.file_name.trim().to_string();
                    }
                }
            }
            let base = fname
                .rsplit(['/', '\\'])
                .next()
                .filter(|s| !s.is_empty())
                .unwrap_or("IMAGE");
            let label = format!("[IMAGE: {}]", base);
            let cx = 0.25 * (p0.0 + p1.0 + p2.0 + p3.0);
            let cy = 0.25 * (p0.1 + p1.1 + p2.1 + p3.1);
            let label_w = (crate::estimate_cad_text_width(&label, 1.0, 0.85) as f32).max(3.5);
            let target_px = (sw / (label_w * 1.25))
                .clamp(8.0, 14.0)
                .min(sh * 0.35);
            let h_world = (target_px as f64) / (self.px_per_unit.max(1e-9) * 1.28);
            self.primitives.push(RichPrimitive::PositionedText(Box::new(crate::rich_ir::PositionedTextData {
                text: label,
                anchor_world: [cx, cy],
                height_world: h_world,
                width_factor: 0.85,
                rotation_rad: 0.0,
                align_x: 0.5,
                align_y: 0.5,
                underlined: false,
                primary_font: String::new(),
                big_font: String::new(),
                etype: "PLACEHOLDER",
                handle: None,
                is_label: false,
                label_group: None,
                group_full_text: None,
                group_anchor_world: None,
                style: label_style,
                clip_id,
            })));
        }
    }

    /// Draw the pixels of `img`. False when they cannot be found or decoded, and the caller
    /// draws the placeholder instead.
    fn emit_raster_quad(
        &mut self,
        img: &acadrust::entities::RasterImage,
        mat: SceneMat2D,
        alpha_u8: u8,
        style_id: StyleId,
        clip_id: Option<u32>,
    ) -> bool {
        let Some(spec) = self.raster_quad_spec(img, mat, alpha_u8) else {
            return false;
        };
        let Some(decoded) = self.decoded_raster(&spec.resolved_path) else {
            return false;
        };
        self.raster_quads += 1;
        self.primitives.push(RichPrimitive::RasterQuad(Box::new(crate::rich_ir::RasterQuadData {
            spec,
            decoded,
            style: style_id,
            clip_id,
        })));
        true
    }

    /// Where `img` is drawn. An image of an attached PDF page names pixels that are already in
    /// memory; every other name is looked up as a file.
    fn raster_quad_spec(
        &self,
        img: &acadrust::entities::RasterImage,
        mat: SceneMat2D,
        alpha_u8: u8,
    ) -> Option<raster_vpclip::RasterQuadSpec> {
        let of_page = self.in_underlay_page
            && img.file_path.starts_with(crate::pdf_images::PAGE_IMAGE)
            && matches!(self.raster_cache.get(Path::new(&img.file_path)), Some(Some(_)));
        if of_page {
            raster_vpclip::raster_quad_spec_at(self.doc, img, (&img.file_path).into(), mat, alpha_u8)
        } else {
            raster_vpclip::build_raster_quad_spec(self.doc, img, self.parent_path, mat, alpha_u8)
        }
    }

    /// The pixels of the image at `path`, decoded once per layout. Once the decoded images hold
    /// [`MAX_TOTAL_RASTER_DECODED_BYTES`], images not yet read are left out.
    fn decoded_raster(&mut self, path: &Path) -> Option<Arc<raster_vpclip::DecodedRasterImage>> {
        if let Some(cached) = self.raster_cache.get(path) {
            return cached.clone();
        }
        let loaded = if self.raster_decoded_bytes >= MAX_TOTAL_RASTER_DECODED_BYTES {
            None
        } else {
            raster_vpclip::decode_raster_image_safe(path).ok().map(Arc::new)
        };
        if let Some(decoded) = &loaded {
            self.raster_decoded_bytes = self.raster_decoded_bytes.saturating_add(decoded.held_bytes());
        }
        self.raster_cache.insert(path.to_path_buf(), loaded.clone());
        loaded
    }

    fn emit_ole2frame_fallback(
        &mut self,
        ole: &acadrust::entities::Ole2Frame,
        mat: SceneMat2D,
        eff_layer: &str,
        style_id: StyleId,
        clip_id: Option<u32>,
    ) -> bool {
        use acadrust::Entity;
        let bb = ole.bounding_box();
        let (x0, y0, x1, y1) = (bb.min.x, bb.min.y, bb.max.x, bb.max.y);
        let w = (x1 - x0).abs();
        let h = (y1 - y0).abs();
        if !(x0.is_finite()
            && y0.is_finite()
            && x1.is_finite()
            && y1.is_finite()
            && w > 1e-6
            && h > 1e-6)
        {
            return false;
        }
        let mat_scale = mat.scale_est();

        // 1. Prefer native bitmap (PBrush BMP/PNG) or AutoCAD-cropped EMF/WMF (`OlePres000`) visual
        if let Some(vis) = crate::advanced_tables::extract_ole_visual_fallback(ole) {
            match vis {
                crate::advanced_tables::OleVisualPayload::Raster(dec) => {
                    if self.decode_rasters {
                        let px_w = dec.width.max(1) as f64;
                        let px_h = dec.height.max(1) as f64;
                        let p0 = mat.apply(x0, y0);
                        let p_r = mat.apply(x1, y0);
                        let p_t = mat.apply(x0, y1);
                        let spec = super::raster_vpclip::RasterQuadSpec {
                            resolved_path: dec.source_path.clone(),
                            origin: [p0.0, p0.1],
                            u_vec: [(p_r.0 - p0.0) / px_w, (p_r.1 - p0.1) / px_w],
                            v_vec: [(p_t.0 - p0.0) / px_h, (p_t.1 - p0.1) / px_h],
                            pixel_size: [dec.width, dec.height],
                            clip_polygon: None,
                            clip_inverted: false,
                            alpha: 255,
                        };
                        self.raster_quads += 1;
                        self.primitives.push(RichPrimitive::RasterQuad(Box::new(crate::rich_ir::RasterQuadData {
                            spec,
                            decoded: Arc::new(dec),
                            style: style_id,
                            clip_id,
                        })));
                        return true;
                    }
                    // When raster decoding is disabled (e.g. geometry-only IR), outline OLE frame
                    let p0 = mat.apply(x0, y0);
                    let p1 = mat.apply(x1, y0);
                    let p2 = mat.apply(x1, y1);
                    let p3 = mat.apply(x0, y1);
                    self.primitives.push(RichPrimitive::StrokePolyline {
                        pts: vec![[p0.0, p0.1], [p1.0, p1.1], [p2.0, p2.1], [p3.0, p3.1]],
                        closed: true,
                        style: style_id,
                        width_mul: 1.0,
                        constant_width_world: 0.0,
                        force_solid: true,
                        explicit_dash_px: None,
                        bezier_cubics: None, clip_id,
                    });
                    return true;
                }
                crate::advanced_tables::OleVisualPayload::Vector(vec_cmds) => {
                    let [sx0, sy0, sx1, sy1] = vec_cmds.src_bbox;
                    let sw = (sx1 - sx0).abs().max(1e-6);
                    let sh = (sy1 - sy0).abs().max(1e-6);
                    let map_pt = |[px, py]: [f64; 2]| -> [f64; 2] {
                        let u = (px - sx0) / sw;
                        let v = (py - sy0) / sh;
                        let (wx, wy) = mat.apply(x0 + u * w, y0 + v * h);
                        [wx, wy]
                    };
                    if !self.text_only {
                        let mut style_cache: HashMap<[u8; 3], StyleId> = HashMap::new();
                        for (pts, closed, rgb) in &vec_cmds.polylines {
                            if pts.len() < 2 {
                                continue;
                            }
                            let sid = *style_cache
                                .entry(*rgb)
                                .or_insert_with(|| self.intern_fixed_style(eff_layer, *rgb));
                            let wpts: Vec<[f64; 2]> = pts.iter().map(|&p| map_pt(p)).collect();
                            self.primitives.push(RichPrimitive::StrokePolyline {
                                pts: wpts,
                                closed: *closed,
                                style: sid,
                                width_mul: 0.8,
                                constant_width_world: 0.0,
                                force_solid: true,
                                explicit_dash_px: None,
                                bezier_cubics: None, clip_id,
                            });
                        }
                    }
                    let mut text_style_cache: HashMap<[u8; 3], StyleId> = HashMap::new();
                    for (txt, anchor, src_h, rgb) in &vec_cmds.texts {
                        let tclean = txt.trim();
                        if tclean.is_empty() {
                            continue;
                        }
                        let sid = *text_style_cache
                            .entry(*rgb)
                            .or_insert_with(|| self.intern_fixed_style(eff_layer, *rgb));
                        let wp = map_pt(*anchor);
                        let h_world = ((src_h.abs() / sh) * h * mat_scale)
                            .clamp(h * 0.008 * mat_scale, h * 0.22 * mat_scale);
                        self.primitives.push(RichPrimitive::PositionedText(Box::new(crate::rich_ir::PositionedTextData {
                            text: tclean.to_string(),
                            anchor_world: wp,
                            height_world: h_world,
                            width_factor: 0.80,
                            rotation_rad: 0.0,
                            align_x: 0.0,
                            align_y: 0.90,
                            underlined: false,
                            primary_font: String::new(),
                            big_font: String::new(),
                            etype: "OLE2META",
                            handle: None,
                            is_label: true,
                            label_group: None,
                            group_full_text: None,
                            group_anchor_world: None,
                            style: sid,
                            clip_id,
                        })));
                    }
                    return true;
                }
            }
        }

        // 2. Fallback to structured spreadsheet / Word table grid (with merged-cell span layout)
        let Some((grid, merges)) =
            crate::advanced_tables::extract_primary_ole_grid_with_merges_with_ctx(
                ole,
                &self.decode_ctx,
            )
        else {
            return false;
        };
        let n_rows = grid.len();
        let n_cols = grid.iter().map(|r| r.len()).max().unwrap_or(0);
        if n_rows == 0 || n_cols == 0 {
            return false;
        }

        let mut merge_owner: HashMap<(usize, usize), [usize; 4]> = HashMap::new();
        for &m in &merges {
            for rr in m[0]..=m[2].min(n_rows.saturating_sub(1)) {
                for cc in m[1]..=m[3].min(n_cols.saturating_sub(1)) {
                    merge_owner.insert((rr, cc), m);
                }
            }
        }

        // Compute proportional column widths based on max visual character width per single-col cell
        let mut col_weights = vec![2.5f64; n_cols];
        for (r, row) in grid.iter().enumerate() {
            for (c, cell) in row.iter().enumerate() {
                if let Some(m) = merge_owner.get(&(r, c)) {
                    if m[3] > m[1] {
                        continue;
                    }
                }
                let max_line_units = crate::estimate_cad_text_width(cell, 1.0, 1.0);
                col_weights[c] = col_weights[c].max(max_line_units.clamp(2.5, 24.0));
            }
        }
        let weight_sum: f64 = col_weights.iter().sum::<f64>().max(1.0);
        let mut col_x = Vec::with_capacity(n_cols + 1);
        let mut acc = 0.0f64;
        col_x.push(x0);
        for &cw in &col_weights {
            acc += cw / weight_sum;
            col_x.push(x0 + w * acc);
        }
        if let Some(last) = col_x.last_mut() {
            *last = x1;
        }

        let row_h = h / (n_rows as f64);
        let border_style = self.intern_fixed_style(eff_layer, [40, 48, 60]);
        let grid_style = self.intern_fixed_style(eff_layer, [110, 120, 134]);

        // 2a. Outer frame & per-segment grid dividers respecting merged spans
        if !self.text_only {
            let p0 = mat.apply(x0, y0);
            let p1 = mat.apply(x1, y0);
            let p2 = mat.apply(x1, y1);
            let p3 = mat.apply(x0, y1);
            self.primitives.push(RichPrimitive::StrokePolyline {
                pts: vec![[p0.0, p0.1], [p1.0, p1.1], [p2.0, p2.1], [p3.0, p3.1]],
                closed: true,
                style: border_style,
                width_mul: 1.05,
                constant_width_world: 0.0,
                force_solid: true,
                explicit_dash_px: None,
                bezier_cubics: None, clip_id,
            });

            let mut segs: Vec<([f64; 2], [f64; 2])> = Vec::with_capacity(n_rows * 2 + n_cols * 2);
            for r in 1..n_rows {
                let ry = y1 - (r as f64) * row_h;
                for c in 0..n_cols {
                    let suppressed = merge_owner
                        .get(&(r - 1, c))
                        .zip(merge_owner.get(&(r, c)))
                        .is_some_and(|(a, b)| a == b);
                    if !suppressed {
                        let a = mat.apply(col_x[c], ry);
                        let b = mat.apply(col_x[c + 1], ry);
                        segs.push(([a.0, a.1], [b.0, b.1]));
                    }
                }
            }
            for c in 1..n_cols {
                let cx = col_x[c];
                for r in 0..n_rows {
                    let suppressed = merge_owner
                        .get(&(r, c - 1))
                        .zip(merge_owner.get(&(r, c)))
                        .is_some_and(|(a, b)| a == b);
                    if !suppressed {
                        let ry0 = y1 - ((r + 1) as f64) * row_h;
                        let ry1 = y1 - (r as f64) * row_h;
                        let a = mat.apply(cx, ry0);
                        let b = mat.apply(cx, ry1);
                        segs.push(([a.0, a.1], [b.0, b.1]));
                    }
                }
            }
            if !segs.is_empty() {
                self.primitives.push(RichPrimitive::StrokeSegments(Box::new(crate::rich_ir::StrokeSegmentsData {
                    segments: segs,
                    style: grid_style,
                    width_mul: 0.65,
                    force_solid: true,
                    hatch_clip_loops: None,
                    hatch_tiling: None,
                    clip_id,
                })));
            }
        }

        // 2b. Cell texts (centered inside single or merged cell span)
        for (r, row) in grid.iter().enumerate() {
            for (c, cell) in row.iter().enumerate() {
                let txt = cell.split_whitespace().collect::<Vec<_>>().join(" ");
                if txt.is_empty() {
                    continue;
                }
                let (r0, c0, r1, c1) = match merge_owner.get(&(r, c)) {
                    Some(&[mr0, mc0, mr1, mc1]) => {
                        if r != mr0 || c != mc0 {
                            continue;
                        }
                        (
                            mr0,
                            mc0,
                            mr1.min(n_rows.saturating_sub(1)),
                            mc1.min(n_cols.saturating_sub(1)),
                        )
                    }
                    None => (r, c, r, c),
                };
                let span_rows = (r1 - r0 + 1) as f64;
                let cell_w = (col_x[c1 + 1] - col_x[c0]).max(1e-6);
                let cell_h = row_h * span_rows;
                let cx = 0.5 * (col_x[c0] + col_x[c1 + 1]);
                let cy = y1 - (r0 as f64 + 0.5 * span_rows) * row_h;
                let unit_w = crate::estimate_cad_text_width(&txt, 1.0, 0.78).max(0.8 * 0.78);
                let h_by_row = cell_h.min(row_h * 1.8) * 0.56;
                let h_by_col = (cell_w * 0.88) / unit_w;
                let eff_h = h_by_row.min(h_by_col).max(row_h * 0.22);
                let (wx, wy) = mat.apply(cx, cy);
                self.primitives.push(RichPrimitive::PositionedText(Box::new(crate::rich_ir::PositionedTextData {
                    text: txt,
                    anchor_world: [wx, wy],
                    height_world: eff_h * mat_scale,
                    width_factor: 0.78,
                    rotation_rad: 0.0,
                    align_x: 0.5,
                    align_y: 0.5,
                    underlined: false,
                    primary_font: String::new(),
                    big_font: String::new(),
                    etype: "OLE2TABLE",
                    handle: None,
                    is_label: true,
                    label_group: None,
                    group_full_text: None,
                    group_anchor_world: None,
                    style: style_id,
                    clip_id,
                })));
            }
        }
        true
    }

    /// Resolve world text height for decoded custom annotations using the decoder's
    /// explicit `object_scale` + `object_scale_source` (zero hardcoded scale divisors).
    fn resolve_custom_text_height_world(
        &self,
        base_h: f64,
        object_scale: Option<f64>,
        object_scale_source: Option<&str>,
        scale_est: f64,
        clip_id: Option<u32>,
    ) -> f64 {
        let applied = object_scale.filter(|s| s.is_finite() && *s > 0.0);
        if self.is_paper_space && self.in_xref && clip_id.is_none() {
            if object_scale_source == Some("default_scale") {
                if let Some(s) = applied.filter(|&s| s > 1.0) {
                    return (base_h / s) * scale_est;
                }
            }
        } else if self.is_paper_space
            && !self.in_xref
            && clip_id.is_some()
            && object_scale_source == Some("dim_scale")
        {
            if let Some(s) = applied {
                return base_h / s;
            }
        }
        base_h * scale_est
    }

    /// Resolve label height for decoded dimension chains. When `label_height` is
    /// absent (unresolved object scale), reuse the standard 3.0 mm paper height
    /// directly in Paper Space viewports (matching `DIMENSION2_LABEL_PAPER_HEIGHT_MM`),
    /// or scale by `max($DIMSCALE, 1)` in Model Space.
    fn resolve_custom_dim_label_height_world(
        &self,
        label_height: Option<f64>,
        scale_est: f64,
        clip_id: Option<u32>,
    ) -> f64 {
        const FALLBACK_PAPER_HEIGHT_MM: f64 = 3.0;
        match label_height {
            Some(h) => h * scale_est,
            None if self.is_paper_space && clip_id.is_some() => FALLBACK_PAPER_HEIGHT_MM,
            None => FALLBACK_PAPER_HEIGHT_MM * self.doc.header.dim_scale.max(1.0) * scale_est,
        }
    }

    fn emit_detail_polylines(
        &mut self,
        polylines: &[crate::protocol::CustomPolyline],
        mat: &SceneMat2D,
        style_id: StyleId,
        clip_id: Option<u32>,
    ) -> bool {
        let mut emitted = false;
        for poly in polylines {
            if poly.points.len() >= 2 {
                self.primitives.push(RichPrimitive::StrokePolyline {
                    pts: poly.points.iter().map(|&[x, y]| mat.apply(x, y).into()).collect(),
                    closed: poly.closed,
                    style: style_id,
                    width_mul: 1.0,
                    constant_width_world: 0.0,
                    force_solid: false,
                    explicit_dash_px: None,
                    bezier_cubics: None, clip_id,
                });
                emitted = true;
            }
        }
        emitted
    }

    fn emit_tarch_dxf_fallback(
        &mut self,
        e: &EntityType,
        ctx: &CustomEmitCtx,
    ) -> (bool, bool) {
        use crate::protocol::decode_single_custom_dxf_entity_in_doc;
        let Some(dec) = decode_single_custom_dxf_entity_in_doc(e, self.doc) else {
            return (false, false);
        };
        let renderable = dec.renderable(self.doc.header.dim_scale, self.is_paper_space);
        if !renderable.strokes.is_empty() || !renderable.texts.is_empty() {
            return self.emit_renderable_tarch(&dec, renderable, ctx);
        }
        if let Some(chain) = dec.dimension_chain() {
            let res = self.emit_custom_dim_chain(&dec, &chain, ctx);
            if res.0 || res.1 {
                return res;
            }
        }
        if matches!(dec.kind, crate::protocol::CustomEntityKind::Text) {
            return self.emit_custom_text_fallback(e, &dec, ctx);
        }
        if self.text_only || ctx.skip_strokes {
            return (false, false);
        }
        if !dec.detail_polylines.is_empty()
            && self.emit_detail_polylines(&dec.detail_polylines, &ctx.mat, ctx.style_id, ctx.clip_id)
        {
            return (true, false);
        }
        if self.emit_custom_outline(&dec, &ctx.mat, ctx.style_id, ctx.clip_id) {
            return (true, false);
        }
        if !ctx.skip_texts {
            self.skip_entity(e, "missing_custom_geometry");
        }
        (false, false)
    }

    fn emit_renderable_tarch(
        &mut self,
        dec: &crate::protocol::DecodedCustomEntity,
        renderable: crate::protocol::DecodedCustomRenderable,
        ctx: &CustomEmitCtx,
    ) -> (bool, bool) {
        let mut emitted_strokes = false;
        let mut emitted_texts = false;
        let mat_scale = ctx.mat.scale_est();
        if !self.text_only && !ctx.skip_strokes {
            for stroke in renderable.strokes {
                if stroke.points.len() < 2 {
                    continue;
                }
                let pts: Vec<[f64; 2]> = stroke
                    .points
                    .iter()
                    .filter_map(|&[x, y]| {
                        let (wx, wy) = ctx.mat.apply(x, y);
                        (wx.is_finite() && wy.is_finite()).then_some([wx, wy])
                    })
                    .collect();
                if pts.len() < 2 {
                    continue;
                }
                let constant_width_world =
                    if stroke.constant_width_world.is_finite() && stroke.constant_width_world > 0.0
                    {
                        stroke.constant_width_world * mat_scale
                    } else {
                        0.0
                    };
                self.primitives.push(RichPrimitive::StrokePolyline {
                    pts,
                    closed: stroke.closed,
                    style: ctx.style_id,
                    width_mul: stroke.width_mul,
                    constant_width_world,
                    force_solid: stroke.force_solid,
                    explicit_dash_px: None,
                    bezier_cubics: None, clip_id: ctx.clip_id,
                });
                emitted_strokes = true;
            }
        }
        if !ctx.skip_texts {
            let is_dim = dec.dimension_chain().is_some()
                || matches!(dec.kind, crate::protocol::CustomEntityKind::Dimension);
            let is_text_kind = matches!(dec.kind, crate::protocol::CustomEntityKind::Text);
            let multi_grp = if is_text_kind && renderable.texts.len() > 1 {
                self.next_label_group = self.next_label_group.wrapping_add(1);
                Some(self.next_label_group)
            } else {
                None
            };
            let mut first_in_multi_grp = true;
            for span in renderable.texts {
                let raw = span.text.trim_end();
                if raw.is_empty()
                    || self
                        .proxy_banners
                        .is_proxy_banner(raw.trim(), &dec.dxf_class)
                    || !span.anchor[0].is_finite()
                    || !span.anchor[1].is_finite()
                    || !span.height.is_finite()
                    || span.height <= 0.0
                {
                    continue;
                }
                let (wx, wy) = ctx.mat.apply(span.anchor[0], span.anchor[1]);
                if !wx.is_finite() || !wy.is_finite() {
                    continue;
                }
                let height_world = span.height * mat_scale;
                let base_rot = effective_text_rot(span.rotation_rad, 1.0, &ctx.mat);
                let rotation_rad = if is_dim {
                    crate::protocol::upright_rotation_rad(base_rot)
                } else {
                    base_rot
                };
                let (lines, [base_wx, base_wy], eff_align_x, line_step) =
                    layout_custom_text_span(self.layout_font, &span, ([wx, wy], mat_scale, height_world), raw);
                let non_empty_count = lines.iter().filter(|l| !l.trim_end().is_empty()).count();
                let span_grp = if multi_grp.is_some() {
                    multi_grp
                } else if non_empty_count > 1 {
                    self.next_label_group = self.next_label_group.wrapping_add(1);
                    Some(self.next_label_group)
                } else {
                    None
                };
                let mut first_in_span = true;
                let mut emitted_idx = 0usize;
                for line in &lines {
                    let line = line.trim_end();
                    if line.is_empty() {
                        continue;
                    }
                    let is_grp_head = if multi_grp.is_some() {
                        first_in_multi_grp
                    } else {
                        span_grp.is_some() && first_in_span
                    };
                    let group_full_text = is_grp_head.then(|| {
                        if multi_grp.is_some() {
                            dec.label.clone().unwrap_or_else(|| raw.to_string())
                        } else {
                            raw.to_string()
                        }
                    });
                    let eff_wf = span
                        .width_factor
                        .filter(|w| w.is_finite() && *w > 0.0)
                        .unwrap_or(0.85);
                    let (nx, ny) = (rotation_rad.sin(), -rotation_rad.cos());
                    self.primitives.push(RichPrimitive::PositionedText(Box::new(
                        crate::rich_ir::PositionedTextData {
                            text: line.to_string(),
                            anchor_world: [
                                base_wx + emitted_idx as f64 * line_step * nx,
                                base_wy + emitted_idx as f64 * line_step * ny,
                            ],
                            height_world,
                            width_factor: eff_wf,
                            rotation_rad,
                            align_x: eff_align_x,
                            align_y: span.align_y,
                            underlined: false,
                            primary_font: String::new(),
                            big_font: String::new(),
                            etype: "TEXT",
                            handle: Some(dec.handle.clone()),
                            is_label: true,
                            label_group: span_grp,
                            group_full_text,
                            group_anchor_world: is_grp_head.then_some([base_wx, base_wy]),
                            style: ctx.style_id,
                            clip_id: ctx.clip_id,
                        },
                    )));
                    emitted_texts = true;
                    emitted_idx += 1;
                    first_in_span = false;
                    first_in_multi_grp = false;
                }
            }
        }
        (emitted_strokes, emitted_texts)
    }

    fn emit_custom_text_fallback(
        &mut self,
        e: &EntityType,
        dec: &crate::protocol::DecodedCustomEntity,
        ctx: &CustomEmitCtx,
    ) -> (bool, bool) {
        let mut emitted_texts = false;
        let mut emitted_strokes = false;
        if !ctx.skip_texts {
            let Some(center) = dec.center else {
                self.skip_entity(e, "missing_custom_text_anchor");
                return (false, false);
            };
            let Some(text) = dec.label.as_ref().filter(|s| !s.trim().is_empty()) else {
                self.skip_entity(e, "missing_custom_text_value");
                return (false, false);
            };
            let Some(base_h) = dec.height.filter(|v| v.is_finite() && *v > 0.0) else {
                self.skip_entity(e, "missing_custom_text_height");
                return (false, false);
            };
            let (wx, wy) = ctx.mat.apply(center[0], center[1]);
            let height_world = self.resolve_custom_text_height_world(
                base_h,
                dec.object_scale,
                dec.object_scale_source.as_deref(),
                ctx.mat.scale_est(),
                ctx.clip_id,
            );
            let line_step = height_world * 1.5;
            let lines: Vec<&str> = text.split('\n').collect();
            let non_empty = lines.iter().filter(|l| !l.trim_end().is_empty()).count();
            let grp = if non_empty > 1 {
                self.next_label_group = self.next_label_group.wrapping_add(1);
                Some(self.next_label_group)
            } else {
                None
            };
            let mut first_emitted = false;
            let text_rot_rad =
                effective_text_rot(dec.rotation_deg.unwrap_or(0.0).to_radians(), 1.0, &ctx.mat);
            for (line_idx, line) in lines.iter().enumerate() {
                let line = line.trim_end();
                if line.is_empty() {
                    continue;
                }
                let first = grp.is_some() && !first_emitted;
                self.primitives.push(RichPrimitive::PositionedText(Box::new(
                    crate::rich_ir::PositionedTextData {
                        text: line.to_string(),
                        anchor_world: [wx, wy - line_idx as f64 * line_step],
                        height_world,
                        width_factor: 0.85,
                        rotation_rad: text_rot_rad,
                        align_x: 0.0,
                        align_y: 0.0,
                        underlined: false,
                        primary_font: String::new(),
                        big_font: String::new(),
                        etype: "TEXT",
                        handle: Some(dec.handle.clone()),
                        is_label: true,
                        label_group: grp,
                        group_full_text: first.then(|| text.clone()),
                        group_anchor_world: first.then_some([wx, wy]),
                        style: ctx.style_id,
                        clip_id: ctx.clip_id,
                    },
                )));
                emitted_texts = true;
                first_emitted = true;
            }
        }
        if !self.text_only && !ctx.skip_strokes && dec.points.len() >= 2 {
            let pts: Vec<[f64; 2]> = dec
                .points
                .iter()
                .map(|&[x, y]| {
                    let (wx2, wy2) = ctx.mat.apply(x, y);
                    [wx2, wy2]
                })
                .collect();
            self.primitives.push(RichPrimitive::StrokePolyline {
                pts,
                closed: false,
                style: ctx.style_id,
                width_mul: 1.0,
                constant_width_world: 0.0,
                force_solid: false,
                explicit_dash_px: None,
                bezier_cubics: None, clip_id: ctx.clip_id,
            });
            emitted_strokes = true;
        }
        (emitted_strokes, emitted_texts)
    }

    fn emit_custom_dim_chain(
        &mut self,
        dec: &crate::protocol::DecodedCustomEntity,
        chain: &crate::protocol::DimensionChainGeometry,
        ctx: &CustomEmitCtx,
    ) -> (bool, bool) {
        let n = chain.dimline.len();
        if n < 2 {
            return (false, false);
        }
        let mut emitted_strokes = false;
        let mut emitted_texts = false;
        if !self.text_only && !ctx.skip_strokes {
            let to_world = |p: [f64; 2]| {
                let (wx, wy) = ctx.mat.apply(p[0], p[1]);
                [wx, wy]
            };
            let mut push_line = |a: [f64; 2], b: [f64; 2]| {
                self.primitives.push(RichPrimitive::StrokePolyline {
                    pts: vec![to_world(a), to_world(b)],
                    closed: false,
                    style: ctx.style_id,
                    width_mul: 1.0,
                    constant_width_world: 0.0,
                    force_solid: false,
                    explicit_dash_px: None,
                    bezier_cubics: None, clip_id: ctx.clip_id,
                });
            };
            push_line(chain.dimline[0], chain.dimline[n - 1]);
            // A degraded chain draws the dimension line on the measured
            // line, so its extension lines would be zero-length.
            if !chain.degraded {
                for (m, d) in chain.measured.iter().zip(chain.dimline.iter()) {
                    push_line(*m, *d);
                }
            }
            emitted_strokes = true;
        }
        if !ctx.skip_texts {
            let height_world = self.resolve_custom_dim_label_height_world(
                chain.label_height,
                ctx.mat.scale_est(),
                ctx.clip_id,
            );
            let base_rot =
                effective_text_rot(dec.direction_rad.unwrap_or(0.0), 1.0, &ctx.mat);
            let dir = crate::protocol::upright_rotation_rad(base_rot);
            for (mid, content) in &chain.labels {
                let (wx, wy) = ctx.mat.apply(mid[0], mid[1]);
                self.primitives.push(RichPrimitive::PositionedText(Box::new(
                    crate::rich_ir::PositionedTextData {
                        text: content.clone(),
                        anchor_world: [wx, wy],
                        height_world,
                        width_factor: 0.85,
                        rotation_rad: dir,
                        align_x: 0.5,
                        align_y: -0.2,
                        underlined: false,
                        primary_font: String::new(),
                        big_font: String::new(),
                        etype: "TEXT",
                        handle: Some(dec.handle.clone()),
                        is_label: true,
                        label_group: None,
                        group_full_text: None,
                        group_anchor_world: None,
                        style: ctx.style_id,
                        clip_id: ctx.clip_id,
                    },
                )));
                emitted_texts = true;
            }
        }
        (emitted_strokes, emitted_texts)
    }

    fn emit_custom_outline(
        &mut self,
        dec: &crate::protocol::DecodedCustomEntity,
        mat: &SceneMat2D,
        style_id: StyleId,
        clip_id: Option<u32>,
    ) -> bool {
        let Some(shape) = dec.outline() else {
            return false;
        };
        self.primitives.push(RichPrimitive::StrokePolyline {
            pts: shape.points.into_iter().map(|[x, y]| mat.apply(x, y).into()).collect(),
            closed: shape.closed,
            style: style_id,
            width_mul: shape.width_mul,
            constant_width_world: 0.,
            force_solid: false,
            explicit_dash_px: None,
            bezier_cubics: None, clip_id,
        });
        true
    }

    fn emit_proxy_real_graphics(
        &mut self,
        pf: &crate::fidelity_ext::ProxyFallback,
        ctx: &EmitCtx<'_>,
    ) -> (bool, bool) {
        let &EmitCtx { mat, style_id, clip_id, .. } = ctx;
        if pf.is_placeholder || (pf.polylines.is_empty() && pf.texts.is_empty()) {
            return (false, false);
        }
        let mut emitted_strokes = false;
        let mut emitted_texts = false;
        if !self.text_only {
            for poly in &pf.polylines {
                if poly.len() >= 2 {
                    let wpts: Vec<[f64; 2]> = poly
                        .iter()
                        .map(|&(x, y)| {
                            let (wx, wy) = mat.apply(x, y);
                            [wx, wy]
                        })
                        .collect();
                    self.primitives.push(RichPrimitive::StrokePolyline {
                        pts: wpts,
                        closed: false,
                        style: style_id,
                        width_mul: 1.0,
                        constant_width_world: 0.0,
                        force_solid: false,
                        explicit_dash_px: None,
                        bezier_cubics: None, clip_id,
                    });
                    emitted_strokes = true;
                }
            }
        }
        // Inspect and scene IR admit proxy texts by this same rule.
        let annotations = pf.annotations(&mat, &self.decode_ctx, &self.proxy_banners);
        for ann in annotations.texts {
            self.primitives.push(RichPrimitive::PositionedText(Box::new(
                crate::rich_ir::PositionedTextData {
                    text: ann.text,
                    anchor_world: ann.anchor_world,
                    height_world: ann.display_height_world,
                    width_factor: 0.85,
                    rotation_rad: ann.rotation_rad,
                    align_x: 0.0,
                    align_y: 0.0,
                    underlined: false,
                    primary_font: String::new(),
                    big_font: String::new(),
                    etype: crate::proxy_text_etype(&pf.class_name),
                    handle: ctx.handle_hex(),
                    is_label: true,
                    label_group: None,
                    group_full_text: None,
                    group_anchor_world: None,
                    style: style_id,
                    clip_id,
                },
            )));
            emitted_texts = true;
        }
        (emitted_strokes, emitted_texts)
    }

    fn emit_proxy_placeholder_bounds(
        &mut self,
        pf: &crate::fidelity_ext::ProxyFallback,
        mat: SceneMat2D,
        eff_layer: &str,
        clip_id: Option<u32>,
    ) {
        if !self.text_only {
            if let Some(((x0, y0), (x1, y1))) = pf.bounds {
                let p0 = mat.apply(x0, y0);
                let p1 = mat.apply(x1, y0);
                let p2 = mat.apply(x1, y1);
                let p3 = mat.apply(x0, y1);
                let box_style = self.intern_fixed_style(eff_layer, [138, 152, 172]);
                let label_style = self.intern_fixed_style(eff_layer, [110, 125, 145]);
                self.primitives.push(RichPrimitive::StrokePolyline {
                    pts: vec![[p0.0, p0.1], [p1.0, p1.1], [p2.0, p2.1], [p3.0, p3.1]],
                    closed: true,
                    style: box_style,
                    width_mul: 0.9,
                    constant_width_world: 0.0,
                    force_solid: false,
                    explicit_dash_px: Some([5.0, 4.0]),
                    bezier_cubics: None, clip_id,
                });
                let sw = ((p1.0 - p0.0).hypot(p1.1 - p0.1) * self.px_per_unit) as f32;
                let sh = ((p3.0 - p0.0).hypot(p3.1 - p0.1) * self.px_per_unit) as f32;
                if sw >= 40.0 && sh >= 18.0 {
                    let label = pf
                        .placeholder_label
                        .clone()
                        .unwrap_or_else(|| format!("[PROXY: {}]", pf.class_name));
                    let cx = 0.25 * (p0.0 + p1.0 + p2.0 + p3.0);
                    let cy = 0.25 * (p0.1 + p1.1 + p2.1 + p3.1);
                    let label_w =
                        (crate::estimate_cad_text_width(&label, 1.0, 0.85) as f32).max(3.5);
                    let target_px = (sw / (label_w * 1.25))
                        .clamp(7.5, 13.0)
                        .min(sh * 0.38);
                    let h_world = (target_px as f64) / (self.px_per_unit.max(1e-9) * 1.28);
                    self.primitives.push(RichPrimitive::PositionedText(Box::new(
                        crate::rich_ir::PositionedTextData {
                            text: label,
                            anchor_world: [cx, cy],
                            height_world: h_world,
                            width_factor: 0.85,
                            rotation_rad: 0.0,
                            align_x: 0.5,
                            align_y: 0.5,
                            underlined: false,
                            primary_font: String::new(),
                            big_font: String::new(),
                            etype: "PLACEHOLDER",
                            handle: None,
                            is_label: false,
                            label_group: None,
                            group_full_text: None,
                            group_anchor_world: None,
                            style: label_style,
                            clip_id,
                        },
                    )));
                }
            }
        }
    }

    fn visit_block(
        &mut self,
        bname: &str,
        ctx: WalkCtx<'_>,
        stack: &mut Vec<String>,
    ) {
        self.visit_block_with_values(bname, ctx, stack, &HashMap::new());
    }

    fn visit_block_with_values(
        &mut self,
        bname: &str,
        ctx: WalkCtx<'_>,
        stack: &mut Vec<String>,
        values: &HashMap<Handle, &str>,
    ) {
        let WalkCtx {
            mat,
            parent_color,
            parent_lt,
            parent_layer,
            clip_id,
            depth,
        } = ctx;
        let skip_block = |reason: &str| {
            crate::cad_trace!("render.block_skip", "path"=>self.trace_path, "reason"=>reason);
        };
        match crate::check_block_expand(depth, bname, stack) {
            crate::BlockExpandGuard::Allow => {}
            crate::BlockExpandGuard::DepthExceeded => {
                self.depth_truncated_count += 1;
                return skip_block("block_depth");
            }
            crate::BlockExpandGuard::CycleDetected => {
                self.cycle_refs_count += 1;
                return skip_block("block_cycle");
            }
            crate::BlockExpandGuard::EmptyName => return skip_block("empty_block_name"),
        }
        let br_opt = cad_kernel::resolve_block_record(self.doc, bname);
        let base = cad_kernel::block_base_point(self.doc, bname);
        let eff_mat = mat.mul(&Mat4::translation(-base.x, -base.y, -base.z));
        let is_xref_or_empty = br_opt
            .map(|br| br.flags.is_xref || br.flags.is_xref_overlay || br.entity_handles.is_empty())
            .unwrap_or(true);
        if is_xref_or_empty {
            if let Some(prep) = self.xref_map.get(&bname.to_ascii_lowercase()).cloned() {
                let xref = prep.xref;
                let ib = xref.doc.header.model_space_insertion_base;
                let eff_mat = eff_mat.mul(&Mat4::translation(-ib.x, -ib.y, -ib.z));

                let old_origin = self.origin_path;
                self.origin_path = self.sources.xref(old_origin, prep.prep_id, xref);
                self.visit_attached_model_space(&prep, WalkCtx { mat: &eff_mat, ..ctx });
                self.origin_path = old_origin;
                return;
            }
        }

        let Some(br) = br_opt else {
            self.unresolved_block_refs += 1;
            return skip_block("unresolved_block");
        };
        if br.entity_handles.is_empty() {
            return skip_block(if br.flags.is_xref || br.flags.is_xref_overlay {
                "unresolved_xref"
            } else {
                "empty_block"
            });
        }
        let ordered = self.sort_index.handle_view(br.handle, &br.entity_handles);
        stack.push(bname.to_string());
        for &h in ordered.iter() {
            if let Some(be) = self.doc.get_entity(h) {
                let attribute = values.get(&h).and_then(|v| leader_block::attribute_value(be, v));
                self.visit_entity(
                    attribute.as_deref().unwrap_or(be),
                    WalkCtx {
                        mat: &eff_mat,
                        parent_color,
                        parent_lt,
                        parent_layer,
                        clip_id,
                        depth: depth + 1,
                    },
                    stack,
                );
            } else {
                self.skipped(h.value(), "UNKNOWN", "missing_block_child");
            }
        }
        stack.pop();
    }

    /// Draw the model space of another drawing with its own tables, `ctx.mat` placing it.
    fn visit_attached_model_space(&mut self, prep: &Arc<PreparedRichXref<'a>>, ctx: WalkCtx<'_>) {
        let xref = prep.xref;
        let old_doc = self.doc;
        let old_path = std::mem::replace(&mut self.parent_path, &xref.resolved_path);
        let prefix = format!("{}|", xref.block_name.to_ascii_lowercase());
        let old_frozen = std::mem::take(&mut self.vp_frozen_layers);
        self.vp_frozen_layers = old_frozen
            .iter()
            .filter_map(|s| s.strip_prefix(&prefix).map(str::to_owned))
            .collect();
        let old_overrides = std::mem::take(&mut self.vp_layer_overrides);
        if !old_overrides.is_empty() {
            self.vp_layer_overrides = (*prep.eff_layer_states).clone();
            for (key, value) in &old_overrides {
                if let Some(child) = key.strip_prefix(&prefix) {
                    self.vp_layer_overrides.insert(child.to_owned(), value.clone());
                }
            }
        }
        let old_decode_ctx = std::mem::replace(&mut self.decode_ctx, Arc::clone(&xref.decode_ctx));
        let old_ls = std::mem::replace(&mut self.layer_states, Arc::clone(&prep.eff_layer_states));
        let old_sort = std::mem::replace(&mut self.sort_index, Arc::clone(&prep.sort_index));
        let old_ts = std::mem::replace(&mut self.text_styles, Arc::clone(&prep.text_styles));
        let old_ts_fonts =
            std::mem::replace(&mut self.text_style_fonts, Arc::clone(&prep.text_style_fonts));
        let old_lt_h = std::mem::replace(&mut self.lt_by_handle, Arc::clone(&prep.lt_by_handle));
        let old_linked_col_w = std::mem::replace(
            &mut self.linked_mtext_col_widths,
            Arc::clone(&prep.linked_mtext_col_widths),
        );
        let old_complex_lt =
            std::mem::replace(&mut self.complex_linetypes, Arc::clone(&prep.complex_linetypes));
        let old_xref_map = std::mem::replace(&mut self.xref_map, Arc::clone(&prep.children));
        let old_xclip_index = std::mem::replace(&mut self.xclip_index, Arc::clone(&prep.xclip_index));
        let old_anno_scale = std::mem::replace(
            &mut self.anno_active_scale_name,
            prep.anno_active_scale_name.clone(),
        );
        let old_proxy_banners =
            std::mem::replace(&mut self.proxy_banners, prep.proxy_banners.clone());
        let old_lt_scale = self.global_lt_scale;
        let old_in_xref = std::mem::replace(&mut self.in_xref, true);

        self.doc = &xref.doc;
        self.global_lt_scale = xref.doc.header.linetype_scale.abs().max(1e-4);

        if let Some(mbr) = xref.doc.block_records.get("*Model_Space") {
            let mut child_stack = Vec::new();
            let ordered = self.sort_index.handle_view(mbr.handle, &mbr.entity_handles);
            for &h in ordered.iter() {
                if let Some(xe) = xref.doc.get_entity(h) {
                    self.visit_entity(xe, WalkCtx { depth: ctx.depth + 1, ..ctx }, &mut child_stack);
                } else {
                    self.skipped(h.value(), "UNKNOWN", "missing_block_child");
                }
            }
        } else {
            crate::cad_trace!("render.block_skip", "path"=>self.trace_path,
                "reason"=>"missing_xref_model_space");
        }

        self.doc = old_doc;
        self.parent_path = old_path;
        self.vp_frozen_layers = old_frozen;
        self.vp_layer_overrides = old_overrides;
        self.decode_ctx = old_decode_ctx;
        self.layer_states = old_ls;
        self.sort_index = old_sort;
        self.text_styles = old_ts;
        self.text_style_fonts = old_ts_fonts;
        self.lt_by_handle = old_lt_h;
        self.linked_mtext_col_widths = old_linked_col_w;
        self.complex_linetypes = old_complex_lt;
        self.xref_map = old_xref_map;
        self.xclip_index = old_xclip_index;
        self.anno_active_scale_name = old_anno_scale;
        self.proxy_banners = old_proxy_banners;
        self.global_lt_scale = old_lt_scale;
        self.in_xref = old_in_xref;
    }

    fn visit_entity(
        &mut self,
        e: &EntityType,
        ctx: WalkCtx<'_>,
        stack: &mut Vec<String>,
    ) {
        let start = self.primitives.len();
        self.emit_entity(e, ctx, stack);
        let end = self.primitives.len();
        crate::cad_trace!("render.visit", "handle"=>format!("{:X}", e.common().handle.value()),
            "type"=>crate::dxftype_name(e), "path"=>self.trace_path, "primitives"=>end-start);
    }

    fn emit_entity(
        &mut self,
        e: &EntityType,
        ctx: WalkCtx<'_>,
        stack: &mut Vec<String>,
    ) {
        let WalkCtx {
            mat,
            parent_color,
            parent_lt,
            parent_layer,
            clip_id,
            depth,
        } = ctx;
        let c = e.common();
        if c.invisible {
            return self.skip_entity(e, "entity_hidden");
        }
        let inherited_parent =
            cad_kernel::inherits_parent_layer(&c.layer, parent_layer, depth);
        let eff_layer = cad_kernel::effective_child_layer(&c.layer, parent_layer, depth);
        let eff_layer_lower = eff_layer.to_ascii_lowercase();
        if !(self.in_xref && inherited_parent) {
            if !self
                .layer_states
                .get(&eff_layer_lower)
                .map(|ls| {
                    // The kernel `SceneWalker` rule for every INSERT, wherever it is reached from:
                    // only FROZEN blocks the container. An OFF INSERT still expands; its Layer-"0"
                    // children inherit OFF and are hidden below as leaves, while members on their
                    // own ON layers stay visible (`expander::evaluate_entity_layer_visibility`).
                    if cad_kernel::is_insert(e) {
                        !cad_kernel::expander::layer_blocks_container(ls)
                    } else {
                        ls.visible
                    }
                })
                .unwrap_or(true)
            {
                self.record_hidden_layer_skip(eff_layer);
                return self.skip_entity(e, "layer_hidden");
            }
            if !self.vp_frozen_layers.is_empty() && self.vp_frozen_layers.contains(&eff_layer_lower) {
                self.record_hidden_layer_skip(eff_layer);
                return self.skip_entity(e, "viewport_frozen");
            }
        }
        if let Some(ref lf) = self.layer_filter {
            if !cad_kernel::is_insert(e) && !lf.contains(&eff_layer_lower) {
                return self.skip_entity(e, "layer_filter");
            }
        }

        // Annotative scale visibility & full 2D affine placement override (shift + rotation + scale)
        // shared with `scene_ir` & `inspect`.
        let Some(anno_mat) = crate::scene_ir::evaluate_entity_annotative_mat2d(
            self.doc,
            e,
            self.anno_active_scale_name.as_str(),
        ) else {
            return self.skip_entity(e, "annotation_scale");
        };
        let world = if anno_mat.is_identity() { *mat } else { mat.mul(&anno_mat.embedded()) };
        let mat = SceneMat2D::projected(world);

        // Fast skip for `labels-json` text-only mode
        if self.text_only && !cad_kernel::is_insert(e) && !can_emit_text(e) {
            return self.skip_entity(e, "text_only");
        }

        self.emit_placed_entity(e, EntityPlacement {
            world,
            mat,
            eff_layer,
            eff_layer_lower,
            parent_color,
            parent_lt,
            walked_color: None,
            clip_id,
            depth,
        }, stack);
    }

    fn emit_placed_entity(
        &mut self,
        e: &EntityType,
        placement: EntityPlacement<'_>,
        stack: &mut Vec<String>,
    ) {
        let EntityPlacement {
            world, mat, eff_layer, eff_layer_lower, parent_color, parent_lt, walked_color,
            clip_id, depth,
        } = placement;
        let c = e.common();
        let eff_layer_states: &HashMap<String, LayerState> = if self.vp_layer_overrides.is_empty() {
            &self.layer_states
        } else {
            &self.vp_layer_overrides
        };
        let eff_color = walked_color.unwrap_or_else(|| {
            resolve_entity_color(c.color, &eff_layer_lower, eff_layer_states, parent_color)
        });
        let lw_mm_x100 = resolve_lineweight_mm_x100(c.line_weight, &eff_layer_lower, eff_layer_states);
        let mat_scale = mat.scale_est().max(1e-9);
        let px_scale = self.px_per_unit * mat_scale;
        let lt_name = self.resolve_entity_linetype_name(e, &eff_layer_lower, parent_lt);
        let alpha_u8 = resolve_entity_alpha(
            c.transparency,
            &eff_layer_lower,
            eff_layer_states,
            self.parent_alpha,
        );
        // AutoCAD spec: entity linetype scale multiplies `$LTSCALE` (and PaperSpace viewport
        // scale only when `$PSLTSCALE == 0`); block `INSERT` matrix scale does NOT scale dashes.
        let world_lt_scale = if c.linetype_scale.is_finite() && c.linetype_scale.abs() > 0.0 {
            c.linetype_scale.abs() * self.global_lt_scale * self.vp_lt_scale
        } else {
            self.global_lt_scale * self.vp_lt_scale
        };
        let style_id = self.styles.intern_ref(
            eff_layer,
            eff_color,
            alpha_u8,
            lw_mm_x100,
            &lt_name,
            StyleEntry::encode_lt_scale(world_lt_scale),
        );
        let ctx = EmitCtx {
            e,
            c,
            world,
            mat,
            mat_scale,
            px_scale,
            eff_layer,
            eff_layer_lower,
            parent_color,
            eff_color,
            lw_mm_x100,
            lt_name,
            alpha_u8,
            style_id,
            clip_id,
            depth,
        };

        let start = self.primitives.len();
        // Exploded children can have null handles. Keep their source entity for
        // the budget count, then restore the caller when leaving a nested visit.
        let previous = self.linetype_source;
        if !c.handle.is_null() {
            self.linetype_source = c.handle;
        }
        self.dispatch_emit_ctx(&ctx, stack);
        self.linetype_source = previous;
        if !matches!(self.origin_path, OriginPath::Off) && !cad_kernel::is_insert(e) {
            self.record_origin(start, c, cad_kernel::dxftype_name(e), eff_layer);
        }
    }

    fn record_origin(&mut self, start: usize, c: &acadrust::entities::EntityCommon, kind: &'static str, layer: &str) {
        let span = start..self.primitives.len();
        if span.is_empty() {
            return;
        }
        let handle = c.handle.value();
        match self.origin_path {
            OriginPath::Off => {}
            OriginPath::Indexed { path, source_document_id } => self.origins.runs.record(
                span,
                (handle != 0).then_some((handle, path, source_document_id)),
            ),
            OriginPath::Pdf { .. } => {
                if let Some(pdf) = &mut self.pdf {
                    self.origin_path.record(&mut self.sources, pdf, span, (c, kind, layer));
                }
            }
        }
    }

    fn dispatch_emit_ctx(&mut self, ctx: &EmitCtx<'_>, stack: &mut Vec<String>) {
        match ctx.e {
            EntityType::Line(_)
            | EntityType::LwPolyline(_)
            | EntityType::Polyline2D(_)
            | EntityType::Polyline3D(_)
            | EntityType::Polyline(_)
            | EntityType::Spline(_)
            | EntityType::MLine(_) => self.emit_linear_or_polyline(ctx, stack),
            EntityType::Circle(_) | EntityType::Arc(_) | EntityType::Ellipse(_) => {
                self.emit_conic_entity(ctx)
            }
            EntityType::Solid(_)
            | EntityType::Wipeout(_)
            | EntityType::Mesh(_)
            | EntityType::PolyfaceMesh(_)
            | EntityType::PolygonMesh(_)
            | EntityType::Face3D(_)
            | EntityType::Solid3D(_)
            | EntityType::Region(_)
            | EntityType::Surface(_)
            | EntityType::Body(_) => self.emit_solid_or_surface(ctx),
            EntityType::Hatch(h) => self.emit_hatch_entity(h, ctx),
            EntityType::Leader(_) | EntityType::MultiLeader(_) => {
                self.emit_leader_or_multileader(ctx, stack)
            }
            EntityType::Dimension(_) => {
                let parent = std::mem::replace(&mut self.in_dimension_graphics, true);
                self.emit_dimension_or_table(ctx, stack);
                self.in_dimension_graphics = parent;
            }
            EntityType::Table(_) => self.emit_dimension_or_table(ctx, stack),
            EntityType::Text(_)
            | EntityType::MText(_)
            | EntityType::AttributeEntity(_)
            | EntityType::AttributeDefinition(_) => self.emit_text_or_attrib(ctx),
            EntityType::Tolerance(tol) => self.emit_tolerance_entity(tol, ctx),
            other if cad_kernel::is_insert(other) => {
                if let Some(ins) = cad_kernel::as_insert(other) {
                    self.emit_insert_entity(ins, ctx, stack);
                }
            }
            EntityType::Point(_)
            | EntityType::Ray(_)
            | EntityType::XLine(_)
            | EntityType::Viewport(_)
            | EntityType::RasterImage(_)
            | EntityType::Ole2Frame(_)
            | EntityType::Underlay(_)
            | EntityType::Helix(_)
            | EntityType::Shape(_)
            | EntityType::Extended(_)
            | EntityType::Unknown(_) => self.emit_misc_or_proxy(ctx, stack),
            _ => {}
        }
    }

    fn emit_walked_leaf(
        &mut self,
        visit: &cad_kernel::expander::EntityVisit<'a, '_>,
        parent_color: ResolvedColor,
        parent_lt: &str,
        clip_id: Option<u32>,
        stack: &mut Vec<String>,
    ) {
        let e = visit.entity;
        let c = e.common();
        let start = self.primitives.len();
        let eff_layer = visit.effective_layer;
        let eff_layer_lower = eff_layer.to_ascii_lowercase();
        if !self.include_nonplot && visit.nonplot_in_source {
            self.skip_entity(e, "nonplot");
            return;
        }
        if let Some(ref lf) = self.layer_filter {
            if !lf.contains(&eff_layer_lower) {
                self.skip_entity(e, "layer_filter");
                return;
            }
        }
        if self.text_only && !can_emit_text(e) {
            self.skip_entity(e, "text_only");
            return;
        }
        let walked_color = if self.in_xref && !self.vp_layer_overrides.is_empty() {
            None
        } else {
            Some(kernel_color_to_rich(visit.color))
        };
        self.emit_placed_entity(e, EntityPlacement {
            world: visit.world_mat,
            mat: visit.mat2d,
            eff_layer,
            eff_layer_lower,
            parent_color,
            parent_lt,
            walked_color,
            clip_id,
            depth: visit.depth,
        }, stack);
        let end = self.primitives.len();
        crate::cad_trace!("render.visit", "handle"=>format!("{:X}", c.handle.value()),
            "type"=>crate::dxftype_name(e), "path"=>self.trace_path, "primitives"=>end-start);
    }

    fn emit_walked_attrib(
        &mut self,
        visit: &cad_kernel::expander::AttribVisit<'a, '_>,
        parent_color: ResolvedColor,
        parent_alpha: u8,
        clip_id: Option<u32>,
    ) {
        let att = visit.attrib;
        let a_layer = visit.effective_layer;
        let a_layer_lower = a_layer.to_ascii_lowercase();
        if let Some(ref lf) = self.layer_filter {
            if !lf.contains(&a_layer_lower) {
                self.skipped(att.common.handle.value(), "ATTRIB", "layer_filter");
                return;
            }
        }
        let Some(label) = self.attribute_label(att) else {
            self.skipped(att.common.handle.value(), "ATTRIB", "empty_text");
            return;
        };
        let a_color = if self.in_xref && !self.vp_layer_overrides.is_empty() {
            resolve_entity_color(
                att.common.color,
                &a_layer_lower,
                &self.layer_states,
                parent_color,
            )
        } else {
            kernel_color_to_rich(visit.color)
        };
        let style = self.attached_attribute_style(att, a_layer, &a_layer_lower, a_color, parent_alpha);
        let mat = visit.mat2d;
        let start = self.primitives.len();
        self.emit_attribute_label(label, mat, mat.scale_est().max(1e-9), style, clip_id);
        self.record_origin(start, &att.common, "ATTRIB", a_layer);
    }

    fn attached_attribute_style(
        &mut self,
        att: &AttributeEntity,
        layer: &str,
        layer_lower: &str,
        color: ResolvedColor,
        parent_alpha: u8,
    ) -> StyleId {
        let alpha = resolve_entity_alpha(
            att.common.transparency,
            layer_lower,
            &self.layer_states,
            parent_alpha,
        );
        self.styles.intern_ref(
            layer, color, alpha, None, "continuous", StyleEntry::encode_lt_scale(1.0),
        )
    }

    fn attribute_label<'b>(&self, att: &'b AttributeEntity) -> Option<AttributeLabel<'b>> {
        let text = self.decode_ctx.extract_attrib_text(
            self.doc,
            att,
            self.style_font_name(&att.text_style),
        );
        if text.is_empty() {
            return None;
        }
        Some(AttributeLabel {
            text,
            underlined: cad_text_has_underline(&att.value),
            text_style: &att.text_style,
            width_factor: att.width_factor,
            height: att.height,
            horizontal_alignment: att.horizontal_alignment,
            vertical_alignment: att.vertical_alignment,
            alignment_point: att.alignment_point,
            insertion_point: att.insertion_point,
            normal: att.normal,
            rotation: att.rotation,
            handle: att.common.handle,
            etype: "ATTRIB",
        })
    }

    fn emit_attribute_label(
        &mut self,
        label: AttributeLabel<'_>,
        mat: SceneMat2D,
        mat_scale: f64,
        style: StyleId,
        clip_id: Option<u32>,
    ) {
        let (width_factor, height) = resolve_style_wf_h(
            &self.text_styles,
            label.text_style,
            Some(label.width_factor),
            label.height,
            0.88,
        );
        // Aligned/Fit run from the insertion point over the baseline span, as TEXT does (#1165).
        let fit = crate::geometry_core::attrib_fit_span(
            label.horizontal_alignment,
            label.insertion_point,
            label.alignment_point,
        );
        let (width_factor, height) = match fit {
            Some(span) => {
                let aligned = matches!(label.horizontal_alignment, AttHAlign::Aligned);
                fit_span_metrics(&label.text, span, aligned, width_factor, height)
            }
            None => (width_factor, height),
        };
        // Share the exact DXF 72/74 justification and anchor rule with scene geometry,
        // inspect, title-block join, and viewport culling (#1233, #980).
        let justification = crate::geometry_core::attrib_justification(
            label.horizontal_alignment,
            label.vertical_alignment,
        );
        let (align_x, align_y) = (justification.align_x as f32, justification.align_y as f32);
        let pt = crate::geometry_core::attribute_anchor_ocs_point(
            label.horizontal_alignment,
            label.vertical_alignment,
            label.insertion_point,
            label.alignment_point,
        );
        let (ox, oy) = cad_kernel::transform::ocs_to_wcs_2d(label.normal, pt.x, pt.y, pt.z);
        let (wx, wy) = mat.apply(ox, oy);
        let (primary_font, big_font) = self.style_font_pair(label.text_style);
        let (rotation_rad, baseline) = readable_text_rot_wcs(label.rotation, label.normal, &mat);
        self.primitives.push(RichPrimitive::PositionedText(Box::new(
            crate::rich_ir::PositionedTextData {
                text: label.text,
                anchor_world: [wx, wy],
                height_world: height * mat_scale,
                width_factor,
                rotation_rad,
                align_x: baseline.align_x(f64::from(align_x)) as f32,
                align_y,
                underlined: label.underlined,
                primary_font,
                big_font,
                etype: label.etype,
                handle: (!label.handle.is_null()).then(|| format!("{:X}", label.handle.value())),
                is_label: true,
                label_group: None,
                group_full_text: None,
                group_anchor_world: None,
                style,
                clip_id,
            },
        )));
    }

    /// Keep the sampled centerline when a single geometric pen can draw the
    /// original outline. The final vertex of an open line has no outgoing segment.
    fn emit_geometric_stroke(
        &mut self,
        vertices: &[(f64, f64, f64, f64)],
        closed: bool,
        ctx: &EmitCtx<'_>,
    ) -> bool {
        let Some(pdf) = self.pdf.as_mut() else {
            return false;
        };
        // A PDF pen becomes a plain LINE on import. Keep the filled outlines of
        // dimension graphics, including ticks nested inside shared arrow blocks.
        if self.in_dimension_graphics
            || cad_kernel::origin::saved(ctx.c).is_some_and(|origin| origin.kind == "DIMENSION")
        {
            return false;
        }
        let Some(&(_, _, width, _)) = vertices.first() else {
            return false;
        };
        let page_width = (width * self.px_per_unit) as f32;
        if vertices.len() < 2
            || vertices.len() > crate::fidelity_ext::DEFAULT_POLYLINE_CHUNK_SIZE
            || !width.is_finite()
            || width <= 0.0
            || !page_width.is_finite()
            || page_width <= 0.0
        {
            return false;
        }
        let segments = vertices.len() - usize::from(!closed);
        if vertices[..segments].iter().any(|&(_, _, start, end)| start != width || end != width)
            || vertices.iter().any(|&(x, y, _, _)| !x.is_finite() || !y.is_finite())
            || !vertices.windows(2).any(|p| p[0].0 != p[1].0 || p[0].1 != p[1].1)
        {
            return false;
        }
        pdf.geometric_strokes.push(self.primitives.len());
        self.primitives.push(RichPrimitive::StrokePolyline {
            bezier_cubics: None,
            pts: vertices.iter().map(|&(x, y, _, _)| [x, y]).collect(),
            closed,
            style: ctx.style_id,
            width_mul: 1.0,
            constant_width_world: width,
            force_solid: true,
            explicit_dash_px: None,
            clip_id: ctx.clip_id,
        });
        true
    }

    fn emit_linear_or_polyline(&mut self, ctx: &EmitCtx<'_>, stack: &mut Vec<String>) {
        let &EmitCtx {
            e,
            c,
            world,
            mat,
            mat_scale,
            px_scale,
            eff_layer,
            eff_color,
            style_id,
            clip_id,
            depth,
            ..
        } = ctx;
        let lt_name = ctx.lt_name.as_str();
        match e {
            EntityType::Line(l) => {
                let Some(line) = crate::entity_geom::polyline::extract_line(l, &world) else {
                    return self.skip_entity(e, "nonfinite_projection");
                };
                if self.subpixel_cull
                    && (line.end[0] - line.start[0]).abs() * self.px_per_unit < 0.3
                    && (line.end[1] - line.start[1]).abs() * self.px_per_unit < 0.3
                {
                    return self.skip_entity(e, "subpixel");
                }
                self.emit_polyline_with_linetype(
                    vec![line.start, line.end],
                    false,
                    PolylineStyle::new(style_id, lt_name, c.linetype_scale, clip_id),
                );
            }
            EntityType::LwPolyline(lp) => {
                if lp.vertices.len() < 2 {
                    return self.skip_entity(e, "insufficient_polyline_geometry");
                }
                let Some(spec) = crate::entity_geom::polyline::extract_lwpolyline_plane(lp, &world)
                else {
                    return self.skip_entity(e, "insufficient_polyline_geometry");
                };
                let is_dashed = !crate::render::is_solid_linetype_name(lt_name);
                let stroke_width = wide_dash::stroke_width(lp, is_dashed);
                if let Some(max_w) = lwpolyline_filled_vertex_width(lp) {
                    // An unevenly scaled line is outlined in its own plane, then both edges move.
                    let (path, edges, width_scale, px_scale) = match uneven_stretch(&spec.plane) {
                        Some(longest) => (Mat4::IDENTITY, spec.plane, 1.0, self.px_per_unit * longest),
                        None => (spec.plane, Mat4::IDENTITY, mat_scale, px_scale),
                    };
                    // `px_scale` already holds the scale of the block.
                    if !(stroke_width > 0.0 && is_dashed) && (px_scale <= 0.0 || max_w * px_scale >= 0.75) {
                        let wverts =
                            tessellate_wide_lwpolyline_world(lp, &path, width_scale, px_scale);
                        if !is_dashed
                            && self.pdf.is_some()
                            && mat.is_conformal()
                            && SceneMat2D::projected(spec.plane).is_conformal()
                            && self.emit_geometric_stroke(&wverts, lp.is_closed, ctx)
                        {
                            return;
                        }
                        let dashes = if is_dashed {
                            self.dashed_vertices(&wverts, lp.is_closed, &edges, style_id)
                        } else {
                            Ok(None)
                        };
                        let (wverts, fallback) = match dashes {
                            Ok(Some(cut)) => (cut, None),
                            Ok(None) => (wverts, None),
                            Err(reason) => (wverts, Some(reason)),
                        };
                        let quads = build_var_width_quads(&wverts, lp.is_closed);
                        if !quads.is_empty() {
                            if let Some(reason) = fallback {
                                self.wide_dash_fallbacks.record(reason);
                            }
                            let contours: Vec<Vec<[f64; 2]>> = quads
                                .into_iter()
                                .map(|q| q.into_iter().map(|(x, y)| edges.apply_xy(x, y).into()).collect())
                                .collect();
                            self.primitives.push(RichPrimitive::FilledContours {
                                contours,
                                fill_rule: RichFillRule::EvenOdd,
                                use_fill_palette: false,
                                alpha_override: None,
                                gradient: None,
                                style: style_id,
                                clip_id,
                            });
                            return self.emit_thin_segments(lp, &spec, ctx);
                        }
                    }
                }
                self.emit_planar_polyline(
                    &spec,
                    px_scale,
                    lp.plinegen,
                    PolylineStyle::new(style_id, lt_name, c.linetype_scale, clip_id)
                        .with_constant_width(stroke_width * mat_scale),
                );
            }
            EntityType::Polyline2D(p) => {
                if p.vertices.len() < 2 {
                    return self.skip_entity(e, "insufficient_polyline_geometry");
                }
                if let Some(lp) = polyline2d_wide_view(p) {
                    let wide = EntityType::LwPolyline(lp);
                    let sub = EmitCtx {
                        e: &wide,
                        eff_layer_lower: ctx.eff_layer_lower.clone(),
                        lt_name: ctx.lt_name.clone(),
                        ..*ctx
                    };
                    return self.emit_linear_or_polyline(&sub, stack);
                }
                let Some(spec) = crate::entity_geom::polyline::extract_polyline2d_plane(p, &world)
                else {
                    return self.skip_entity(e, "insufficient_polyline_geometry");
                };
                self.emit_planar_polyline(
                    &spec,
                    px_scale,
                    polyline2d_plinegen(p),
                    PolylineStyle::new(style_id, lt_name, c.linetype_scale, clip_id),
                );
            }
            EntityType::Polyline3D(p) => {
                let Some(poly) = crate::entity_geom::polyline::extract_polyline3d(p, &world) else {
                    return self.skip_entity(e, "insufficient_polyline_geometry");
                };
                self.emit_polyline_with_linetype(
                    poly.points,
                    poly.closed,
                    PolylineStyle::new(style_id, lt_name, c.linetype_scale, clip_id),
                );
            }
            EntityType::Polyline(p) => {
                if p.vertices.len() < 2 {
                    return self.skip_entity(e, "insufficient_polyline_geometry");
                }
                let wpts: Vec<[f64; 2]> = p
                    .vertices
                    .iter()
                    .map(|v| {
                        let (wx, wy) = world.apply_xyz_xy(v.location.x, v.location.y, v.location.z);
                        [wx, wy]
                    })
                    .collect();
                self.emit_polyline_with_linetype(
                    wpts,
                    p.flags.is_closed(),
                    PolylineStyle::new(style_id, lt_name, c.linetype_scale, clip_id),
                );
            }
            EntityType::Spline(sp) => {
                self.emit_spline(sp, &world, PolylineStyle::new(style_id, lt_name, c.linetype_scale, clip_id));
            }
            EntityType::MLine(ml) => {
                let exploded = explode_bridge::explode_acis_or_mline_with_doc(Some(self.doc), e);
                if !exploded.is_empty() {
                    for sub in &exploded {
                        self.visit_entity(
                            sub,
                            WalkCtx {
                                mat: &world,
                                parent_color: eff_color,
                                parent_lt: lt_name,
                                parent_layer: eff_layer,
                                clip_id,
                                depth: depth + 1,
                            },
                            stack,
                        );
                    }
                } else if ml.vertices.len() >= 2 {
                    let wpts: Vec<[f64; 2]> = ml
                        .vertices
                        .iter()
                        .map(|v| {
                            let (wx, wy) = mat.apply(v.position.x, v.position.y);
                            [wx, wy]
                        })
                        .collect();
                    self.emit_polyline_with_linetype(
                        wpts,
                        (ml.flags.bits() & 2) != 0,
                        PolylineStyle::new(style_id, lt_name, c.linetype_scale, clip_id),
                    );
                }
            }
            _ => {}
        }
    }

    fn emit_conic_entity(&mut self, ctx: &EmitCtx<'_>) {
        let &EmitCtx { e, c, world, px_scale, style_id, clip_id, .. } = ctx;
        let lt_name = ctx.lt_name.as_str();
        let Some(ex) = crate::entity_geom::conic::extract_conic(e, &world) else {
            if !matches!(e, EntityType::Ellipse(_)) {
                self.note_unsupported(cad_kernel::dxftype_name(e));
            }
            return self.skip_entity(e, "invalid_conic");
        };
        let complex = self.expand_complex_linetypes
            && self.complex_linetypes.contains_key(&lt_name.to_ascii_lowercase());
        let (span_px, minimum) = match e {
            EntityType::Circle(ci) => {
                let r_px = ci.radius.abs() * px_scale;
                if self.pdf.is_none() && self.subpixel_cull && r_px < 0.25 {
                    return self.skip_entity(e, "subpixel");
                }
                if ex.is_uniform_circle && !complex {
                    self.primitives.push(RichPrimitive::Circle {
                        center: ex.arc.center.into(),
                        radius: ex.arc.u.0.hypot(ex.arc.u.1),
                        style: style_id,
                        width_mul: 1.0,
                        force_solid: false,
                        clip_id,
                    });
                    return;
                }
                (r_px * TAU, 12)
            }
            EntityType::Arc(ar) => {
                let arc_px = ar.radius.abs() * ex.arc.sweep * px_scale;
                if self.subpixel_cull && arc_px < 0.3 {
                    return self.skip_entity(e, "subpixel");
                }
                (arc_px, if ex.is_closed { 12 } else { 6 })
            }
            EntityType::Ellipse(_) => (ex.major_radius * ex.arc.sweep * self.px_per_unit, 12),
            _ => return,
        };
        let steps = ((span_px / 3.0).ceil() as usize).clamp(minimum, 72);
        let pts = self.curves.samples(ex.arc, steps, !ex.is_closed);
        let index = self.primitives.len();
        self.emit_polyline_with_linetype(
            pts,
            ex.is_closed,
            PolylineStyle::new(style_id, lt_name, c.linetype_scale, clip_id),
        );
        // Expanded linetypes own their segments and text. Only decorate a single plain path.
        let Some(pdf) = &mut self.pdf else { return };
        if complex || self.primitives.len() != index + 1
            || !matches!(self.primitives.get(index), Some(RichPrimitive::StrokePolyline { .. }))
        {
            return;
        }
        if matches!(e, EntityType::Arc(_)) && !ex.is_closed {
            pdf.arcs.push((index, ex.arc));
        }
        // A projected arc can be non-circular, so keep cubics for the PDF fallback.
        self.attach_last_bezier_cubics(index, projected_arc_to_cubics(ex.arc, ex.major_radius * px_scale));
    }

    fn emit_solid_or_surface(&mut self, ctx: &EmitCtx<'_>) {
        let &EmitCtx {
            e,
            world,
            mat,
            style_id,
            clip_id,
            ..
        } = ctx;
        match e {
            EntityType::Solid(so) => {
                let Some(poly) = crate::entity_geom::solid_mask::extract_solid(so, &world) else {
                    return self.skip_entity(e, "nonfinite_projection");
                };
                self.primitives.push(RichPrimitive::FilledContours {
                    contours: vec![poly.points],
                    fill_rule: RichFillRule::EvenOdd,
                    use_fill_palette: true,
                    alpha_override: None,
                    gradient: None,
                    style: style_id,
                    clip_id,
                });
            }
            EntityType::Wipeout(w) => {
                if let Some(poly) = crate::entity_geom::solid_mask::extract_wipeout(w, &world) {
                    self.primitives.push(RichPrimitive::WipeoutMask {
                        polygon: poly.points,
                        style: style_id,
                        clip_id,
                    });
                } else {
                    self.skip_entity(e, "invalid_mask_boundary");
                }
            }
            EntityType::Face3D(face) => {
                let segments = crate::entity_geom::solid_mask::extract_face3d_edges(face, &world);
                if !segments.is_empty() {
                    self.primitives.push(RichPrimitive::StrokeSegments(Box::new(
                        crate::rich_ir::StrokeSegmentsData {
                            segments,
                            style: style_id,
                            width_mul: 1.0,
                            force_solid: false,
                            hatch_clip_loops: None,
                            hatch_tiling: None,
                            clip_id,
                        },
                    )));
                }
            }
            EntityType::Mesh(_)
            | EntityType::PolyfaceMesh(_)
            | EntityType::PolygonMesh(_) => {
                let edges = crate::fidelity_ext::project_mesh_wireframe_edges(e, &world);
                if !edges.is_empty() {
                    let segments: Vec<([f64; 2], [f64; 2])> = edges
                        .into_iter()
                        .map(|(a, b)| ([a.0, a.1], [b.0, b.1]))
                        .collect();
                    self.primitives.push(RichPrimitive::StrokeSegments(Box::new(
                        crate::rich_ir::StrokeSegmentsData {
                            segments,
                            style: style_id,
                            width_mul: 1.0,
                            force_solid: false,
                            hatch_clip_loops: None,
                            hatch_tiling: None,
                            clip_id,
                        },
                    )));
                }
            }
            EntityType::Solid3D(_)
            | EntityType::Region(_)
            | EntityType::Surface(_)
            | EntityType::Body(_) => {
                let shaded_by_zbuf = !self.in_xref
                    && !matches!(e, EntityType::Region(_))
                    && match self.shaded_3d_handles {
                        Some(handles) => handles.contains(&e.common().handle),
                        None => self.skip_acis_wireframe,
                    };
                if shaded_by_zbuf {
                    return;
                }
                let exploded = explode_bridge::explode_acis_or_mline_with_doc(Some(self.doc), e);
                if exploded.is_empty() {
                    self.note_unsupported("3DSOLID");
                } else {
                    self.exploded_fallbacks += 1;
                    let camera = explode_bridge::OrthoCamera3D::from_linear_transform(&world);
                    for sub in &exploded {
                        for (mut wpts, closed) in
                            explode_bridge::project_exploded_entity_2d(sub, &camera)
                        {
                            for p in &mut wpts {
                                p[0] += mat.tx;
                                p[1] += mat.ty;
                            }
                            if wpts.len() >= 2 {
                                self.primitives.push(RichPrimitive::StrokePolyline {
                                    pts: wpts,
                                    closed,
                                    style: style_id,
                                    width_mul: 1.0,
                                    constant_width_world: 0.0,
                                    force_solid: false,
                                    explicit_dash_px: None,
                                    bezier_cubics: None, clip_id,
                                });
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }

    /// Project at most `limit` accepted loops and record the entity when the budget
    /// dropped a ring of at least `min_points` points, the shortest ring the caller draws.
    fn limited_hatch_loops(
        &mut self,
        e: &EntityType,
        paths: &[acadrust::entities::BoundaryPath],
        plane: &Mat4,
        (limit, min_points): (usize, usize),
    ) -> Vec<Vec<[f64; 2]>> {
        let (loops, lost) = super::hatch_limits::project_within_budget(paths, plane, limit, min_points);
        if lost {
            self.hatch_limits.record(self.parent_path, e.common().handle);
        }
        loops
    }

    fn emit_hatch_entity(&mut self, h: &acadrust::entities::Hatch, ctx: &EmitCtx<'_>) {
        let &EmitCtx {
            e,
            world,
            eff_layer,
            parent_color,
            lw_mm_x100,
            alpha_u8,
            style_id,
            clip_id,
            ..
        } = ctx;
        let eff_layer_lower = ctx.eff_layer_lower.as_str();
                const HATCH_LIMIT: usize = 2048;
                const INVALID_LOOP_LIMIT: usize = 512;
                // A filled or stroked boundary ring needs three points; an invalid loop stroke needs two.
                const MIN_RING_POINTS: usize = 3;
                const MIN_STROKE_POINTS: usize = 2;
                if self.subpixel_cull && h.paths.len() > HATCH_LIMIT {
                    self.hatch_limits.record(self.parent_path, e.common().handle);
                    return self.skip_entity(e, "hatch_path_limit");
                }
                let polydisplay = if h.is_mpolygon {
                    self.doc
                        .drawing_variable("POLYDISPLAY")
                        .and_then(|v| v.trim().parse::<i32>().ok())
                } else {
                    None
                };
                let plane = crate::hatch_plane(h, &world);
                let mut loops = self.limited_hatch_loops(e, &h.paths, &plane, (HATCH_LIMIT, MIN_RING_POINTS));
                loops.retain(|ring| ring.len() >= MIN_RING_POINTS);
                // For `MPOLYGON`, stroke boundary loops + `mpolygon_invalid_loops` unless `POLYDISPLAY == 1` (fill only).
                if h.is_mpolygon && polydisplay != Some(1) {
                    for ring in &loops {
                        self.primitives.push(RichPrimitive::StrokePolyline {
                            pts: ring.clone(),
                            closed: true,
                            style: style_id,
                            width_mul: 1.0,
                            constant_width_world: 0.0,
                            force_solid: false,
                            explicit_dash_px: None,
                            bezier_cubics: None, clip_id,
                        });
                    }
                    if !h.mpolygon_invalid_loops.is_empty() {
                        let budget = (INVALID_LOOP_LIMIT, MIN_STROKE_POINTS);
                        let invalid = self.limited_hatch_loops(e, &h.mpolygon_invalid_loops, &plane, budget);
                        for pts in invalid {
                            if pts.len() >= MIN_STROKE_POINTS {
                                self.primitives.push(RichPrimitive::StrokePolyline {
                                    pts,
                                    closed: true,
                                    style: style_id,
                                    width_mul: 1.0,
                                    constant_width_world: 0.0,
                                    force_solid: false,
                                    explicit_dash_px: None,
                                    bezier_cubics: None, clip_id,
                                });
                            }
                        }
                    }
                }
                if !loops.is_empty() && !(h.is_mpolygon && polydisplay == Some(2)) {
                    if h.style != HatchStyleType::Normal && loops.len() > 1 {
                        loops = crate::scene_ir::hatch_fill_paths(
                            loops.into_iter().map(std::borrow::Cow::Owned).collect(), h.style,
                        );
                        if loops.is_empty() {
                            return self.skip_entity(e, "empty_hatch_fill");
                        }
                    }
                    let fill_rule = if h.style == HatchStyleType::Ignore {
                        RichFillRule::Winding
                    } else {
                        RichFillRule::EvenOdd
                    };
                    let mp_solid = h.is_mpolygon
                        && (h.is_solid || h.pattern.name.trim().eq_ignore_ascii_case("SOLID"));
                    if h.is_solid || mp_solid || h.gradient_color.enabled {
                        let mut gradient_meta: Option<GradientFillMeta> = None;
                        let fill_style =
                            if h.gradient_color.enabled && !h.gradient_color.colors.is_empty() {
                                let gc0 = resolve_entity_color(
                                    h.gradient_color.colors[0].color,
                                    &eff_layer_lower,
                                    &self.layer_states,
                                    parent_color,
                                );
                                if h.gradient_color.colors.len() >= 2 {
                                    let stops: Vec<(f32, ResolvedColor)> = h
                                        .gradient_color
                                        .colors
                                        .iter()
                                        .map(|entry| {
                                            let pos = if entry.value.is_finite() {
                                                entry.value.clamp(0.0, 1.0) as f32
                                            } else {
                                                0.0
                                            };
                                            let col = resolve_entity_color(
                                                entry.color,
                                                &eff_layer_lower,
                                                &self.layer_states,
                                                parent_color,
                                            );
                                            (pos, col)
                                        })
                                        .collect();
                                    let gc1 = stops[stops.len() - 1].1;
                                    let w0 = plane.apply_xy(0., 0.);
                                    let w1 = plane.apply_xy(h.gradient_color.angle.cos(), h.gradient_color.angle.sin());
                                    let world_ang = (w1.1 - w0.1).atan2(w1.0 - w0.0);
                                    let (kind, inverted) =
                                        super::GradientKind::from_cad_name(&h.gradient_color.name);
                                    gradient_meta = Some(GradientFillMeta {
                                        kind,
                                        inverted,
                                        color0: gc0,
                                        color1: gc1,
                                        angle_rad: world_ang,
                                        shift: h.gradient_color.shift,
                                        stops,
                                    });
                                }
                                self.styles.intern(StyleEntry {
                                    layer_name: eff_layer.to_owned(),
                                    color: gc0,
                                    alpha: alpha_u8,
                                    lineweight_mm_x100: lw_mm_x100,
                                    linetype_name: "continuous".to_string(),
                                    linetype_scale_bits: StyleEntry::encode_lt_scale(1.0),
                                })
                            } else if h.is_mpolygon {
                                let mp_col = resolve_entity_color(
                                    h.mpolygon_hatch_color,
                                    &eff_layer_lower,
                                    &self.layer_states,
                                    parent_color,
                                );
                                self.styles.intern(StyleEntry {
                                    layer_name: eff_layer.to_owned(),
                                    color: mp_col,
                                    alpha: alpha_u8,
                                    lineweight_mm_x100: lw_mm_x100,
                                    linetype_name: "continuous".to_string(),
                                    linetype_scale_bits: StyleEntry::encode_lt_scale(1.0),
                                })
                            } else {
                                style_id
                            };
                        self.primitives.push(RichPrimitive::FilledContours {
                            contours: loops,
                            fill_rule,
                            use_fill_palette: true,
                            alpha_override: None,
                            gradient: gradient_meta.map(Box::new),
                            style: fill_style,
                            clip_id,
                        });
                    } else if self.generate_hatch_patterns && !self.mega_guard {
                        // Extract analytical continuous parallel line families for native PDF Tiling Patterns.
                        let native = crate::presentation::pattern_lines(h);
                        let hatch_tiling: Option<Vec<HatchTilingLine>> =
                            if !native.is_empty() && native.len() <= 4 {
                                let mut families = Vec::with_capacity(native.len());
                                let mut all_continuous = true;
                                for pl in native {
                                    if pl.dash_lengths.iter().any(|&d| d < -1e-9) {
                                        all_continuous = false;
                                        break;
                                    }
                                    let bx = pl.base_point.x;
                                    let by = pl.base_point.y;
                                    let dx = pl.angle.cos();
                                    let dy = pl.angle.sin();
                                    let wb = plane.apply_xy(bx, by);
                                    let wd = plane.apply_xy(bx + dx, by + dy);
                                    let wo = plane.apply_xy(bx + pl.offset.x, by + pl.offset.y);
                                    let ux = wd.0 - wb.0;
                                    let uy = wd.1 - wb.1;
                                    let ulen = ux.hypot(uy);
                                    if ulen <= 1e-9 {
                                        all_continuous = false;
                                        break;
                                    }
                                    let (unx, uny) = (ux / ulen, uy / ulen);
                                    let ox = wo.0 - wb.0;
                                    let oy = wo.1 - wb.1;
                                    let spacing = (unx * oy - uny * ox).abs();
                                    if !spacing.is_finite() || spacing <= 1e-6 {
                                        all_continuous = false;
                                        break;
                                    }
                                    families.push(HatchTilingLine {
                                        angle_rad: uny.atan2(unx),
                                        spacing_world: spacing,
                                        origin_world: [wb.0, wb.1],
                                    });
                                }
                                if all_continuous && !families.is_empty() {
                                    Some(families)
                                } else {
                                    None
                                }
                            } else {
                                None
                            };
                        const MAX_TOTAL_HATCH_SEGMENTS: usize = 500_000;
                        let rem_hatch_segs = MAX_TOTAL_HATCH_SEGMENTS
                            .saturating_sub(self.hatch_segments_total)
                            .min(3500);
                        let stroke_px = lw_mm_x100
                            .map(|m| ((m as f64) / 25.0).max(0.55) * 0.95)
                            .unwrap_or(0.95);
                        self.emit_pattern_hatch_body(h, loops, fill_rule, hatch_tiling, HatchBodyMeta {
                            rem_hatch_segs,
                            stroke_px,
                            alpha_u8,
                            style_id,
                            clip_id,
                            world: &world,
                        });
                    } else {
                        self.primitives.push(RichPrimitive::FilledContours {
                            contours: loops,
                            fill_rule,
                            use_fill_palette: true,
                            alpha_override: Some(alpha_u8),
                            gradient: None,
                            style: style_id,
                            clip_id,
                        });
                    }
                }
    }

    fn emit_pattern_hatch_body(
        &mut self,
        h: &acadrust::entities::Hatch,
        loops: Vec<Vec<[f64; 2]>>,
        fill_rule: RichFillRule,
        hatch_tiling: Option<Vec<HatchTilingLine>>,
        meta: HatchBodyMeta<'_>,
    ) {
        let wcs_bbox = loops.iter().flatten().fold(
            (f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY),
            |(a, b, c, d), &[x, y]| (a.min(x), b.min(y), c.max(x), d.max(y)),
        );
        let res = (meta.rem_hatch_segs > 0).then(|| {
            generate_hatch_pattern_or_coverage(
                h,
                HatchRenderParams {
                    wcs_bbox,
                    px_per_unit: self.px_per_unit,
                    max_segs: meta.rem_hatch_segs,
                    stroke_px: meta.stroke_px,
                },
                meta.world,
            )
        }).flatten();
        let cov = match res {
            Some(HatchPatternOutput::Segments(segments)) if segments.is_empty() => {
                return;
            }
            Some(HatchPatternOutput::Segments(segments)) => {
                self.hatch_segments_total = self.hatch_segments_total.saturating_add(segments.len());
                self.primitives.push(RichPrimitive::StrokeSegments(Box::new(
                    crate::rich_ir::StrokeSegmentsData {
                        segments,
                        style: meta.style_id,
                        width_mul: 1.0,
                        force_solid: true,
                        hatch_clip_loops: Some((loops, fill_rule)),
                        hatch_tiling,
                        clip_id: meta.clip_id,
                    },
                )));
                return;
            }
            Some(HatchPatternOutput::SolidCoverage(c)) => c,
            None => {
                let m = &meta.world.0;
                let raw_scale = 0.5 * (m[0].hypot(m[4]) + m[1].hypot(m[5]));
                let w_scale = if raw_scale.is_finite() && raw_scale > 1e-12 {
                    raw_scale
                } else {
                    1.0
                };
                cad_scene_ir::hatch_table::analytical_hatch_coverage(
                    &cad_scene_ir::hatch_table::resolve_hatch_lines(h),
                    self.px_per_unit * w_scale,
                    meta.stroke_px,
                )
            }
        };
        if !cov.is_finite() || cov <= 0.0 {
            return;
        }
        let a = ((meta.alpha_u8 as f64) * cov).round().clamp(1.0, 255.0) as u8;
        self.primitives.push(RichPrimitive::FilledContours {
            contours: loops,
            fill_rule,
            use_fill_palette: true,
            alpha_override: Some(a),
            gradient: None,
            style: meta.style_id,
            clip_id: meta.clip_id,
        });
    }

    fn emit_leader_or_multileader(&mut self, ctx: &EmitCtx<'_>, stack: &mut Vec<String>) {
        let &EmitCtx {
            e,
            world,
            mat,
            mat_scale,
            style_id,
            clip_id,
            ..
        } = ctx;
        let handle_hex = || ctx.handle_hex();
        match e {
            EntityType::Leader(ld) => {
                if let Some(poly) =
                    crate::entity_geom::polyline::extract_leader_polyline(ld, &world)
                {
                    if ld.arrow_enabled {
                        let size = self
                            .doc
                            .dim_styles
                            .get(&ld.dimension_style)
                            .map_or(ld.arrow_size, |s| s.dimasz * s.dimscale);
                        self.emit_leader_head(
                            poly.points[0],
                            poly.points[1],
                            size * mat_scale,
                            style_id,
                            clip_id,
                        );
                    }
                    self.primitives.push(RichPrimitive::StrokePolyline {
                        pts: poly.points,
                        closed: false,
                        style: style_id,
                        width_mul: 1.0,
                        constant_width_world: 0.0,
                        force_solid: true,
                        explicit_dash_px: None,
                        bezier_cubics: None, clip_id,
                    });
                }
            }
            EntityType::MultiLeader(ml) => {
                self.emit_leader_block(ml, ctx, stack);
                if let Some(ex) = crate::entity_geom::leader::extract_multileader(
                    ml,
                    &self.decode_ctx,
                    mat_scale,
                    |x, y| mat.apply(x, y),
                ) {
                    if !self.text_only {
                        for root in &ex.geom.roots {
                            for line_pts in &root.lines {
                                if line_pts.len() >= 2 {
                                    self.primitives.push(RichPrimitive::StrokePolyline {
                                        pts: line_pts.clone(),
                                        closed: false,
                                        style: style_id,
                                        width_mul: 1.0,
                                        constant_width_world: 0.0,
                                        force_solid: true,
                                        explicit_dash_px: None,
                                        bezier_cubics: None, clip_id,
                                    });
                                }
                            }
                            if let Some(end) = root.landing_end {
                                self.primitives.push(RichPrimitive::StrokePolyline {
                                    pts: vec![root.connection_point, end],
                                    closed: false,
                                    style: style_id,
                                    width_mul: 1.0,
                                    constant_width_world: 0.0,
                                    force_solid: true,
                                    explicit_dash_px: None,
                                    bezier_cubics: None, clip_id,
                                });
                            }
                        }
                        for ah in &ex.geom.arrowheads {
                            self.emit_leader_head(ah.tip, ah.next, ah.size, style_id, clip_id);
                        }
                    }
                    if ex.has_text && !ex.text.is_empty() {
                        if let Some(anchor_world) = ex.geom.content_at {
                            let (align_x, mut align_y) = cad_kernel::entity_geom::leader::leader_text_align(ml);
                            // The text turns with its block. It is not drawn mirrored, but on the same side.
                            let turned = effective_text_rot_wcs(0.0, ml.context.text_normal, &mat);
                            if mat.a * mat.d - mat.b * mat.c < 0.0 {
                                align_y = 1.0 - align_y;
                            }
                            // Every backend draws a PositionedText as one line, so each line of
                            // the note gets its own. They step down the text's up axis by the
                            // leader's own MTEXT line pitch, which the query box counts too, and
                            // the stored point keeps its place on the whole block, as it does on
                            // a single line (#1353).
                            let lines: Vec<&str> = ex.text.lines().collect();
                            let offsets = cad_kernel::entity_geom::leader::leader_text_line_offsets(
                                ml,
                                align_y,
                                lines.len(),
                            );
                            let h = ex.text_height.abs();
                            let (up_x, up_y) = (-turned.sin(), turned.cos());
                            let drawn = lines.iter().filter(|l| !l.trim().is_empty()).count();
                            let grp = (drawn > 1).then(|| {
                                self.next_label_group = self.next_label_group.wrapping_add(1);
                                self.next_label_group
                            });
                            let mut head = grp.is_some();
                            for (line, off) in lines.iter().zip(offsets) {
                                if line.trim().is_empty() {
                                    continue;
                                }
                                let up = off * h;
                                self.primitives.push(RichPrimitive::PositionedText(Box::new(
                                    crate::rich_ir::PositionedTextData {
                                        text: (*line).to_string(),
                                        anchor_world: [
                                            anchor_world[0] + up * up_x,
                                            anchor_world[1] + up * up_y,
                                        ],
                                        height_world: ex.text_height,
                                        width_factor: 0.78,
                                        rotation_rad: turned,
                                        align_x: align_x as f32,
                                        align_y: align_y as f32,
                                        underlined: false,
                                        primary_font: String::new(),
                                        big_font: String::new(),
                                        etype: "MULTILEADER",
                                        handle: handle_hex(),
                                        is_label: true,
                                        label_group: grp,
                                        group_full_text: head.then(|| ex.text.clone()),
                                        group_anchor_world: head.then_some(anchor_world),
                                        style: style_id,
                                        clip_id,
                                    },
                                )));
                                head = false;
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }

    /// The bounds refuse dimension graphics that exceed their walk budget, so the renderer never
    /// draws a prefix in place of the whole dimension: `check_publish_limits` fails the render.
    /// Inside an xref `self.doc` and `self.layer_states` are already the xref's document and its
    /// effective layer states, so the same check holds there.
    fn dimension_over_budget(&self, e: &EntityType, d: &acadrust::entities::Dimension) -> bool {
        cad_scene_ir::dimension_graphics_budget(self.doc, &self.layer_states, e, d).is_err()
    }

/// True when any `ACAD_TABLE` cell FIELD evaluates live to text differing from its cached value
/// and the table's pre-rendered `*T*` block has no overriding xdictionary field producing that text.
fn table_blk_stale_for_live_field(
    doc: &CadDocument,
    decode_ctx: &crate::decode_ctx::DocDecodeCtx,
    tb: &acadrust::entities::Table,
) -> bool {
    tb.rows.iter().any(|row| {
        row.cells.iter().any(|cell| {
            let cached = resolve_table_cell_cached_text_with_ctx(doc, decode_ctx, cell);
            let live = resolve_table_cell_text_with_ctx(doc, decode_ctx, tb.common.handle, cell);
            if live == cached {
                return false;
            }
            let blk_covers_live = doc.block_records.get(&tb.block_name).is_some_and(|br| {
                br.entity_handles.iter().any(|&bh| match doc.get_entity(bh) {
                    Some(EntityType::MText(m)) => decode_ctx
                        .resolve_entity_field_text(
                            doc,
                            m.common.xdictionary_handle,
                            "",
                            crate::decode_ctx::HostTextSyntax::MText,
                        )
                        .is_some_and(|v| v.replace('\n', " ").trim() == live),
                    Some(EntityType::Text(t)) => decode_ctx
                        .resolve_entity_field_text(
                            doc,
                            t.common.xdictionary_handle,
                            "",
                            crate::decode_ctx::HostTextSyntax::SingleLine,
                        )
                        .is_some_and(|v| v.trim() == live),
                    _ => false,
                })
            });
            !blk_covers_live
        })
    })
}

    fn emit_dimension_or_table(&mut self, ctx: &EmitCtx<'_>, stack: &mut Vec<String>) {
        let &EmitCtx {
            e,
            world,
            mat,
            mat_scale,
            eff_layer,
            eff_color,
            alpha_u8,
            style_id,
            clip_id,
            depth,
            ..
        } = ctx;
        let lt_name = ctx.lt_name.as_str();
        let handle_hex = || ctx.handle_hex();
        match e {
            EntityType::Dimension(d) => {
                let base = d.base();
                let bname = base.block_name.trim();
                if cad_scene_ir::explode::dimension_graphics_block(self.doc, bname).is_some() {
                    if self.dimension_over_budget(e, d) {
                        self.note_unsupported("DIMENSION_EXPANSION_LIMIT");
                        return self.skip_entity(e, "dimension_expansion_limit");
                    }
                    let placement = cad_kernel::entity_geom::dimension::dimension_block_placement(d);
                    let prev_alpha = self.parent_alpha;
                    self.parent_alpha = alpha_u8;
                    self.visit_block(
                        bname,
                        WalkCtx {
                            mat: &world.mul(&placement),
                            parent_color: eff_color,
                            parent_lt: &lt_name,
                            parent_layer: eff_layer,
                            clip_id,
                            depth,
                        },
                        stack,
                    );
                    self.parent_alpha = prev_alpha;
                } else {
                    let exploded = explode_bridge::explode_blockless_dimension(self.doc, e);
                    if !exploded.is_empty() {
                        self.exploded_fallbacks += 1;
                        for sub in &exploded {
                            self.visit_entity(
                                sub,
                                WalkCtx {
                                    mat: &world,
                                    parent_color: eff_color,
                                    parent_lt: &lt_name,
                                    parent_layer: eff_layer,
                                    clip_id,
                                    depth,
                                },
                                stack,
                            );
                        }
                    } else {
                        let scale = cad_scene_ir::dimension_insert_scale(d, &mat);
                        let eff = crate::effective_dim(self.doc, d, scale);
                        let shown = eff.shown_text;
                        if !shown.is_empty() {
                            if let Some((mw_x, mw_y)) = crate::dimension_text_middle_wcs(d) {
                                let (wx, wy) = mat.apply(mw_x, mw_y);
                                let trot = effective_text_rot_wcs(base.text_rotation, base.normal, &mat);
                                let dim_h = if self.doc.header.text_height.is_finite()
                                    && self.doc.header.text_height > 1e-12
                                {
                                    self.doc.header.text_height
                                } else {
                                    let m = d.measurement().abs();
                                    if m.is_finite() && m > 1e-12 {
                                        m * 0.06
                                    } else {
                                        0.0
                                    }
                                };
                                if dim_h > 1e-12 {
                                    self.primitives.push(RichPrimitive::PositionedText(Box::new(crate::rich_ir::PositionedTextData {
                                        text: shown,
                                        anchor_world: [wx, wy],
                                        height_world: dim_h * mat_scale,
                                        width_factor: 0.8,
                                        rotation_rad: trot,
                                        align_x: 0.5,
                                        align_y: 0.5,
                                        underlined: false,
                                        primary_font: String::new(),
                                        big_font: String::new(),
                                        etype: "DIMENSION",
                                        handle: handle_hex(),
                                        is_label: true,
                                        label_group: None,
                                        group_full_text: None,
                                        group_anchor_world: None,
                                        style: style_id,
                                        clip_id,
                                    })));
                                }
                            }
                        }
                    }
                }
            }
            EntityType::Table(tb) => {
                let has_blk = !tb.block_name.is_empty()
                    && self
                        .doc
                        .block_records
                        .get(&tb.block_name)
                        .map(|br| !br.entity_handles.is_empty())
                        .unwrap_or(false);
                let blk_stale_for_live_field = has_blk
                    && Self::table_blk_stale_for_live_field(self.doc, &self.decode_ctx, tb);
                if has_blk && !blk_stale_for_live_field {
                    let p = tb.insertion_point;
                    let tmat = world.mul(&Mat4::translation(p.x, p.y, p.z));
                    let prev_alpha = self.parent_alpha;
                    self.parent_alpha = alpha_u8;
                    self.visit_block(
                        &tb.block_name,
                        WalkCtx {
                            mat: &tmat,
                            parent_color: eff_color,
                            parent_lt: &lt_name,
                            parent_layer: eff_layer,
                            clip_id,
                            depth,
                        },
                        stack,
                    );
                    self.parent_alpha = prev_alpha;
                } else if let Some(layout) = MergedTableLayout::from_table_with_doc(Some(self.doc), tb) {
                    if !self.text_only {
                        for ((x0, y0), (x1, y1)) in layout.horiz_segments_world() {
                            let w0 = mat.apply(x0, y0);
                            let w1 = mat.apply(x1, y1);
                            self.primitives.push(RichPrimitive::StrokePolyline {
                                pts: vec![[w0.0, w0.1], [w1.0, w1.1]],
                                closed: false,
                                style: style_id,
                                width_mul: 0.85,
                                constant_width_world: 0.0,
                                force_solid: true,
                                explicit_dash_px: None,
                                bezier_cubics: None, clip_id,
                            });
                        }
                        for ((x0, y0), (x1, y1)) in layout.vert_segments_world() {
                            let w0 = mat.apply(x0, y0);
                            let w1 = mat.apply(x1, y1);
                            self.primitives.push(RichPrimitive::StrokePolyline {
                                pts: vec![[w0.0, w0.1], [w1.0, w1.1]],
                                closed: false,
                                style: style_id,
                                width_mul: 0.85,
                                constant_width_world: 0.0,
                                force_solid: true,
                                explicit_dash_px: None,
                                bezier_cubics: None, clip_id,
                            });
                        }
                    }
                    let base_ch = layout.base_text_height(tb);
                    let tb_rot = effective_text_rot_wcs(layout.rotation_rad, tb.normal, &mat);
                    for (ri, row) in tb.rows.iter().enumerate() {
                        for (ci, cell) in row.cells.iter().enumerate() {
                            let Some((rx0, ry_top, rx1, ry_bot)) = layout.anchor_rect(ri, ci) else {
                                continue;
                            };
                            let ctxt = resolve_table_cell_text_with_ctx(
                                self.doc, &self.decode_ctx, tb.common.handle, cell,
                            );
                            if !ctxt.is_empty() {
                                let cw = (rx1 - rx0).abs().max(1e-9);
                                let rh = (ry_top - ry_bot).abs().max(1e-9);
                                let cx = 0.5 * (rx0 + rx1);
                                let cy = 0.5 * (ry_top + ry_bot);
                                let wf = 0.80f64;
                                let (eff_ch, wrapped) =
                                    fit_table_cell_lines(&ctxt, cw, rh, base_ch, wf);
                                let line_step = eff_ch * 1.24;
                                let n_l = wrapped.len() as f64;
                                let grp = if wrapped.len() > 1 {
                                    self.next_label_group = self.next_label_group.wrapping_add(1);
                                    Some(self.next_label_group)
                                } else {
                                    None
                                };
                                let (tcx, tcy) = layout.to_world(cx, cy);
                                let center_w = mat.apply(tcx, tcy);
                                for (li, line) in wrapped.iter().enumerate() {
                                    let dy = ((n_l - 1.0) * 0.5 - (li as f64)) * line_step;
                                    let (tlx, tly) = layout.to_world(cx, cy + dy);
                                    let (wx, wy) = mat.apply(tlx, tly);
                                    self.primitives.push(RichPrimitive::PositionedText(Box::new(crate::rich_ir::PositionedTextData {
                                        text: line.clone(),
                                        anchor_world: [wx, wy],
                                        height_world: eff_ch * mat_scale,
                                        width_factor: wf,
                                        rotation_rad: tb_rot,
                                        align_x: 0.5,
                                        align_y: 0.5,
                                        underlined: false,
                                        primary_font: String::new(),
                                        big_font: String::new(),
                                        etype: "TABLE",
                                        handle: handle_hex(),
                                        is_label: true,
                                        label_group: grp,
                                        group_full_text: if li == 0 && grp.is_some() {
                                            Some(ctxt.clone())
                                        } else {
                                            None
                                        },
                                        group_anchor_world: if li == 0 && grp.is_some() {
                                            Some([center_w.0, center_w.1])
                                        } else {
                                            None
                                        },
                                        style: style_id,
                                        clip_id,
                                    })));
                                }
                            }
                        }
                    }
                } else {
                    self.note_unsupported("ACAD_TABLE_EMPTY");
                }
            }
            _ => {}
        }
    }

    fn emit_text_or_attrib(&mut self, ctx: &EmitCtx<'_>) {
        let &EmitCtx {
            e,
            mat,
            mat_scale,
            style_id,
            clip_id,
            depth,
            ..
        } = ctx;
        let handle_hex = || ctx.handle_hex();
        match e {
            EntityType::Text(t) => {
                let sfont = self.style_font_name(&t.style);
                let field_txt = self.decode_ctx.resolve_entity_field_text(
                    self.doc,
                    t.common.xdictionary_handle,
                    sfont,
                    crate::decode_ctx::HostTextSyntax::SingleLine,
                );
                let underlined = cad_text_has_underline(field_txt.as_deref().unwrap_or(&t.value));
                let decoded = field_txt.unwrap_or_else(|| self.decode_ctx.decode_text(&t.value, sfont));
                if let Some(txt) = crate::decode_ctx::single_line_visible_text(&decoded) {
                    let txt = txt.to_string();
                    let v_align_default = match t.vertical_alignment {
                        TextVerticalAlignment::Top => 1.0f32,
                        TextVerticalAlignment::Middle => 0.5f32,
                        _ => 0.0f32,
                    };
                    let (base_wf, eff_h) = resolve_style_wf_h(
                        &self.text_styles,
                        &t.style,
                        Some(t.width_factor),
                        t.height,
                        0.88,
                    );
                    let (wf, eff_h_final, align_x, align_y) = match t.horizontal_alignment {
                        TextHorizontalAlignment::Center => (base_wf, eff_h, 0.5f32, v_align_default),
                        TextHorizontalAlignment::Middle => (base_wf, eff_h, 0.5f32, 0.5f32),
                        TextHorizontalAlignment::Right => (base_wf, eff_h, 1.0f32, v_align_default),
                        TextHorizontalAlignment::Fit | TextHorizontalAlignment::Aligned => {
                            let p0 = t.insertion_point;
                            let p1 = t.alignment_point.unwrap_or(p0);
                            let span = (p1.x - p0.x).hypot(p1.y - p0.y);
                            let aligned = t.horizontal_alignment == TextHorizontalAlignment::Aligned;
                            let (wf, h) = fit_span_metrics(&txt, span, aligned, base_wf, eff_h);
                            (wf, h, 0.0f32, v_align_default)
                        }
                        _ => (base_wf, eff_h, 0.0f32, v_align_default),
                    };
                    let (ox, oy) = text_anchor_ocs(t);
                    let (wx, wy) = mat.apply(ox, oy);
                    let (trot, baseline) = readable_text_rot_wcs(t.rotation, t.normal, &mat);
                    let (pf, bf) = self.style_font_pair(&t.style);
                    self.primitives.push(RichPrimitive::PositionedText(Box::new(crate::rich_ir::PositionedTextData {
                        text: txt,
                        anchor_world: [wx, wy],
                        height_world: eff_h_final * mat_scale,
                        width_factor: wf,
                        rotation_rad: trot,
                        align_x: baseline.align_x(f64::from(align_x)) as f32,
                        align_y,
                        underlined,
                        primary_font: pf,
                        big_font: bf,
                        etype: "TEXT",
                        handle: handle_hex(),
                        is_label: true,
                        label_group: None,
                        group_full_text: None,
                        group_anchor_world: None,
                        style: style_id,
                        clip_id,
                    })));
                }
            }
            EntityType::MText(m) => {
                self.emit_mtext_entity(m, ctx);
            }
            EntityType::AttributeEntity(att) => {
                if !cad_kernel::attrib_display_visible(att, self.doc.header.attribute_visibility) {
                    return self.skip_entity(e, "attribute_hidden");
                }
                if let Some(label) = self.attribute_label(att) {
                    self.emit_attribute_label(label, mat, mat_scale, style_id, clip_id);
                }
            }
            EntityType::AttributeDefinition(attdef) => {
                // Standalone template ATTDEF (depth == 0) OR constant ATTDEF instantiated inside an INSERT
                // (`flags.constant && !flags.invisible`, where AutoCAD never emits a separate ATTRIB).
                let is_const_inst = depth > 0;
                let raw_val = match crate::scene_ir::attdef_value(attdef, is_const_inst) {
                    Ok(value) => value,
                    Err(reason) => return self.skip_entity(e, reason),
                };
                let underlined = cad_text_has_underline(raw_val);
                let txt = if is_const_inst || !attdef.default_value.trim().is_empty() || attdef.embedded_mtext.is_some() {
                    self.decode_ctx.extract_attdef_text(
                        self.doc,
                        attdef,
                        self.style_font_name(&attdef.text_style),
                        raw_val,
                    )
                } else {
                    self.decode_ctx
                        .decode_text(&attdef.tag, self.style_font_name(&attdef.text_style))
                        .trim()
                        .to_string()
                };
                if txt.is_empty() {
                    return self.skip_entity(e, "empty_text");
                }
                let label = AttributeLabel {
                    text: txt,
                    underlined,
                    text_style: &attdef.text_style,
                    width_factor: attdef.width_factor,
                    height: attdef.height,
                    horizontal_alignment: attdef.horizontal_alignment,
                    vertical_alignment: attdef.vertical_alignment,
                    alignment_point: attdef.alignment_point,
                    insertion_point: attdef.insertion_point,
                    normal: attdef.normal,
                    rotation: attdef.rotation,
                    handle: attdef.common.handle,
                    etype: "ATTDEF",
                };
                self.emit_attribute_label(label, mat, mat_scale, style_id, clip_id);
            }
            _ => {}
        }
    }

    fn emit_mtext_entity(&mut self, m: &acadrust::entities::MText, ctx: &EmitCtx<'_>) {
        let &EmitCtx {
            e,
            mat,
            mat_scale,
            eff_layer,
            parent_color,
            lw_mm_x100,
            alpha_u8,
            style_id,
            clip_id,
            ..
        } = ctx;
        let eff_layer_lower = ctx.eff_layer_lower.as_str();
        let handle_hex = || ctx.handle_hex();
        let sfont = self.style_font_name(&m.style).to_string();
        let field_txt = self.decode_ctx.resolve_entity_field_text(
            self.doc,
            m.common.xdictionary_handle,
            &sfont,
            crate::decode_ctx::HostTextSyntax::MText,
        );
        let raw = field_txt.as_deref().unwrap_or(&m.value);
        let (base_wf, base_h) = resolve_style_wf_h(
            &self.text_styles,
            &m.style,
            None,
            m.height,
            super::text_layout::MTEXT_DEFAULT_WIDTH,
        );
        let decoded = self.decode_ctx.decode_mtext_spans(raw, &sfont);
        let (pf, bf) = self.style_font_pair(&m.style);
        // Runs are stroked from this registry, so their SHX advances also place and wrap them.
        let shx = super::text_layout::StyleShx {
            registry: &self.text_shx_reg,
            primary: &pf,
            big_font: &bf,
        };
        let opts = super::text_layout::LayoutOpts::new(
            self.layout_font,
            self.linked_mtext_col_widths.get(&m.common.handle).copied(),
            Some(shx),
        );
        let layout = super::text_layout::layout_with_opts(m, &decoded, base_h, base_wf, opts);
        if layout.incomplete {
            self.note_unsupported("MTEXT_RUN_LIMIT");
            return self.skip_entity(e, "mtext_run_limit");
        }
        let rotation = super::text_layout::mtext_rotation(m);
        let (sr, cr) = rotation.sin_cos();
        // Use the same WCS baseline and parent transform as the run anchors below.
        let mrot = effective_text_rot(rotation, 1.0, &mat);
        let grp = (layout.runs.len() > 1).then(|| {
            self.next_label_group = self.next_label_group.wrapping_add(1);
            self.next_label_group
        });
        let mut full_text = grp.map(|_| crate::decode_ctx::DocDecodeCtx::plain_mtext(&decoded));
        let orig_anchor = mat.apply(m.insertion_point.x, m.insertion_point.y);
        let local_to_world = |lx: f64, ly: f64| -> [f64; 2] {
            let (wx, wy) = mat.apply(
                m.insertion_point.x + lx * cr - ly * sr,
                m.insertion_point.y + lx * sr + ly * cr,
            );
            [wx, wy]
        };
        for (i, run) in layout.runs.into_iter().enumerate() {
            let style = if let Some(color) = run.color() {
                let ls = if self.vp_layer_overrides.is_empty() {
                    &self.layer_states
                } else {
                    &self.vp_layer_overrides
                };
                let color = resolve_entity_color(color, eff_layer_lower, ls, parent_color);
                self.styles.intern_ref(eff_layer, color, alpha_u8, lw_mm_x100, "continuous", 1000)
            } else {
                style_id
            };
            let anchor_world = local_to_world(run.x, run.y);
            let primary_font = run
                .properties
                .font
                .as_ref()
                .map(|f| &f.name)
                .filter(|s| !s.is_empty())
                .unwrap_or(&pf)
                .clone();
            self.primitives.push(RichPrimitive::PositionedText(Box::new(
                crate::rich_ir::PositionedTextData {
                    text: run.text,
                    anchor_world,
                    height_world: run.height * mat_scale,
                    width_factor: run.width,
                    rotation_rad: mrot,
                    align_x: 0.0,
                    align_y: 0.0,
                    underlined: run.properties.underline(),
                    primary_font,
                    big_font: bf.clone(),
                    etype: "MTEXT",
                    handle: handle_hex(),
                    is_label: true,
                    label_group: grp,
                    group_full_text: full_text.take(),
                    group_anchor_world: (i == 0 && grp.is_some())
                        .then_some([orig_anchor.0, orig_anchor.1]),
                    style,
                    clip_id,
                },
            )));
        }
        if !self.text_only && !layout.bars.is_empty() {
            self.emit_mtext_bars(layout.bars, local_to_world, ctx);
        }
    }

    fn emit_mtext_bars(
        &mut self,
        bars: Vec<cad_scene_ir::mtext_layout::StackBar<'_>>,
        local_to_world: impl Fn(f64, f64) -> [f64; 2],
        ctx: &EmitCtx<'_>,
    ) {
        let &EmitCtx {
            mat_scale,
            eff_layer,
            parent_color,
            alpha_u8,
            style_id,
            clip_id,
            ..
        } = ctx;
        let eff_layer_lower = ctx.eff_layer_lower.as_str();
        let base_color = self
            .styles
            .get(style_id)
            .map(|s| s.color)
            .unwrap_or(ResolvedColor::Aci(7));
        let lt_scale = crate::rich_ir::StyleEntry::encode_lt_scale(1.0);
        for bar in bars {
            let p0 = local_to_world(bar.start[0], bar.start[1]);
            let p1 = local_to_world(bar.end[0], bar.end[1]);
            if !(p0[0].is_finite()
                && p0[1].is_finite()
                && p1[0].is_finite()
                && p1[1].is_finite())
                || (p1[0] - p0[0]).hypot(p1[1] - p0[1]) == 0.0
            {
                continue;
            }
            let bar_color = match bar.color() {
                Some(color) => {
                    let ls = if self.vp_layer_overrides.is_empty() {
                        &self.layer_states
                    } else {
                        &self.vp_layer_overrides
                    };
                    resolve_entity_color(color, eff_layer_lower, ls, parent_color)
                }
                None => base_color,
            };
            let bar_style = self.styles.intern_ref(
                eff_layer,
                bar_color,
                alpha_u8,
                None,
                "continuous",
                lt_scale,
            );
            let width_world = bar.thickness * mat_scale;
            let constant_width_world = if width_world.is_finite() && width_world > 0.0 {
                width_world
            } else {
                0.0
            };
            self.primitives.push(RichPrimitive::StrokePolyline {
                pts: vec![p0, p1],
                closed: false,
                style: bar_style,
                width_mul: 0.75,
                constant_width_world,
                force_solid: true,
                explicit_dash_px: None,
                bezier_cubics: None,
                clip_id,
            });
        }
    }

    fn emit_tolerance_entity(&mut self, tol: &acadrust::entities::Tolerance, ctx: &EmitCtx<'_>) {
        let &EmitCtx {
            mat,
            mat_scale,
            style_id,
            clip_id,
            ..
        } = ctx;
        let handle_hex = || ctx.handle_hex();
                let frame = crate::geometry_core::tolerance::Layout::new(
                    tol, crate::geometry_core::TextSource { doc: self.doc, decode: &self.decode_ctx },
                );
                let rot = effective_text_rot_wcs(frame.rotation, acadrust::types::Vector3::UNIT_Z, &mat);
                let text_h = frame.text_h;
                if !frame.rows.is_empty() {
                    let local_to_world = |lx: f64, ly: f64| -> [f64; 2] {
                        let (gx, gy) = frame.to_owner(lx, ly);
                        let (wx, wy) = mat.apply(gx, gy);
                        [wx, wy]
                    };
                    for (ri, row) in frame.rows.iter().enumerate() {
                        let layout = frame.row(ri, row);
                        let (y_top, y_bot) = (layout.y_top, layout.y_bot);
                        let y_mid = 0.5 * (y_top + y_bot);
                        let cells = &layout.cells;
                        let xs = &layout.xs;

                        // Outer rectangle + vertical compartment dividers
                        if !self.text_only {
                            let corners = layout.corners().map(|(x, y)| local_to_world(x, y));
                            self.primitives.push(RichPrimitive::StrokePolyline {
                                pts: corners.to_vec(),
                                closed: true,
                                style: style_id,
                                width_mul: 0.95,
                                constant_width_world: 0.0,
                                force_solid: true,
                                explicit_dash_px: None,
                                bezier_cubics: None, clip_id,
                            });
                            let mut dividers = Vec::with_capacity(xs.len());
                            for &vx in xs.iter().skip(1).take(xs.len().saturating_sub(2)) {
                                dividers.push((
                                    local_to_world(vx, y_bot),
                                    local_to_world(vx, y_top),
                                ));
                            }
                            if !dividers.is_empty() {
                                self.primitives.push(RichPrimitive::StrokeSegments(Box::new(crate::rich_ir::StrokeSegmentsData {
                                    segments: dividers,
                                    style: style_id,
                                    width_mul: 0.85,
                                    force_solid: true,
                                    hatch_clip_loops: None,
                                    hatch_tiling: None,
                                    clip_id,
                                })));
                            }
                        }

                        // Render symbol (cell 0) as crisp font-independent vector strokes so rare
                        // Unicode GD&T glyphs like ⌭ (cylindricity) / ⏥ (flatness) / ⌖ (position)
                        // never show tofu missing-glyph boxes, and render text for tolerance/datums.
                        for (ci, cell) in cells.iter().enumerate() {
                            if cell.is_empty() {
                                continue;
                            }
                            let cx = 0.5 * (xs[ci] + xs[ci + 1]);
                            if ci == 0 && !self.text_only {
                                let r = text_h * 0.50;
                                let mut strokes: Vec<Vec<[f64; 2]>> = Vec::new();
                                let mk_circle = |rad: f64, ox: f64, oy: f64| -> Vec<[f64; 2]> {
                                    (0..=16)
                                        .map(|k| {
                                            let a = TAU * (k as f64) / 16.0;
                                            local_to_world(
                                                cx + ox + rad * a.cos(),
                                                y_mid + oy + rad * a.sin(),
                                            )
                                        })
                                        .collect()
                                };
                                match row.characteristic.as_str() {
                                    "cylindricity" => {
                                        strokes.push(mk_circle(r * 0.62, 0.0, 0.0));
                                        strokes.push(vec![
                                            local_to_world(cx - r * 1.05, y_mid - r * 0.85),
                                            local_to_world(cx - r * 0.35, y_mid + r * 0.85),
                                        ]);
                                        strokes.push(vec![
                                            local_to_world(cx + r * 0.35, y_mid - r * 0.85),
                                            local_to_world(cx + r * 1.05, y_mid + r * 0.85),
                                        ]);
                                    }
                                    "circularity" => {
                                        strokes.push(mk_circle(r * 0.78, 0.0, 0.0));
                                    }
                                    "concentricity" => {
                                        strokes.push(mk_circle(r * 0.85, 0.0, 0.0));
                                        strokes.push(mk_circle(r * 0.45, 0.0, 0.0));
                                    }
                                    "position" => {
                                        strokes.push(mk_circle(r * 0.58, 0.0, 0.0));
                                        strokes.push(vec![
                                            local_to_world(cx - r, y_mid),
                                            local_to_world(cx + r, y_mid),
                                        ]);
                                        strokes.push(vec![
                                            local_to_world(cx, y_mid - r),
                                            local_to_world(cx, y_mid + r),
                                        ]);
                                    }
                                    "perpendicularity" => {
                                        strokes.push(vec![
                                            local_to_world(cx - r * 0.85, y_mid - r * 0.75),
                                            local_to_world(cx + r * 0.85, y_mid - r * 0.75),
                                        ]);
                                        strokes.push(vec![
                                            local_to_world(cx, y_mid - r * 0.75),
                                            local_to_world(cx, y_mid + r * 0.85),
                                        ]);
                                    }
                                    "parallelism" => {
                                        strokes.push(vec![
                                            local_to_world(cx - r * 0.65, y_mid - r * 0.8),
                                            local_to_world(cx - r * 0.15, y_mid + r * 0.8),
                                        ]);
                                        strokes.push(vec![
                                            local_to_world(cx + r * 0.15, y_mid - r * 0.8),
                                            local_to_world(cx + r * 0.65, y_mid + r * 0.8),
                                        ]);
                                    }
                                    "angularity" => {
                                        strokes.push(vec![
                                            local_to_world(cx + r * 0.8, y_mid + r * 0.75),
                                            local_to_world(cx - r * 0.8, y_mid - r * 0.7),
                                            local_to_world(cx + r * 0.85, y_mid - r * 0.7),
                                        ]);
                                    }
                                    "flatness" => {
                                        strokes.push(vec![
                                            local_to_world(cx - r * 0.9, y_mid - r * 0.5),
                                            local_to_world(cx + r * 0.4, y_mid - r * 0.5),
                                            local_to_world(cx + r * 0.9, y_mid + r * 0.5),
                                            local_to_world(cx - r * 0.4, y_mid + r * 0.5),
                                            local_to_world(cx - r * 0.9, y_mid - r * 0.5),
                                        ]);
                                    }
                                    "straightness" => {
                                        strokes.push(vec![
                                            local_to_world(cx - r * 0.95, y_mid),
                                            local_to_world(cx + r * 0.95, y_mid),
                                        ]);
                                    }
                                    "symmetry" => {
                                        strokes.push(vec![
                                            local_to_world(cx - r * 0.55, y_mid + r * 0.55),
                                            local_to_world(cx + r * 0.55, y_mid + r * 0.55),
                                        ]);
                                        strokes.push(vec![
                                            local_to_world(cx - r * 0.9, y_mid),
                                            local_to_world(cx + r * 0.9, y_mid),
                                        ]);
                                        strokes.push(vec![
                                            local_to_world(cx - r * 0.55, y_mid - r * 0.55),
                                            local_to_world(cx + r * 0.55, y_mid - r * 0.55),
                                        ]);
                                    }
                                    "circular_runout" | "total_runout" => {
                                        let is_total = row.characteristic == "total_runout";
                                        let offsets: &[f64] = if is_total { &[-r * 0.35, r * 0.35] } else { &[0.0] };
                                        for &ox in offsets {
                                            strokes.push(vec![
                                                local_to_world(cx + ox - r * 0.45, y_mid - r * 0.75),
                                                local_to_world(cx + ox + r * 0.45, y_mid + r * 0.75),
                                            ]);
                                            strokes.push(vec![
                                                local_to_world(cx + ox + r * 0.05, y_mid + r * 0.65),
                                                local_to_world(cx + ox + r * 0.45, y_mid + r * 0.75),
                                                local_to_world(cx + ox + r * 0.48, y_mid + r * 0.30),
                                            ]);
                                        }
                                        if is_total {
                                            strokes.push(vec![
                                                local_to_world(cx - r * 0.80, y_mid - r * 0.75),
                                                local_to_world(cx + r * 0.00, y_mid - r * 0.75),
                                            ]);
                                        }
                                    }
                                    "profile_of_a_line" | "profile_of_a_surface" => {
                                        let mut arc: Vec<[f64; 2]> = (0..=12)
                                            .map(|k| {
                                                let a = std::f64::consts::PI * (k as f64) / 12.0;
                                                local_to_world(
                                                    cx + r * 0.8 * a.cos(),
                                                    y_mid - r * 0.35 + r * 0.8 * a.sin(),
                                                )
                                            })
                                            .collect();
                                        if row.characteristic == "profile_of_a_surface" {
                                            if let Some(&first) = arc.first() {
                                                arc.push(first);
                                            }
                                        }
                                        strokes.push(arc);
                                    }
                                    _ => {}
                                }
                                if !strokes.is_empty() {
                                    for pts in strokes {
                                        self.primitives.push(RichPrimitive::StrokePolyline {
                                            pts,
                                            closed: false,
                                            style: style_id,
                                            width_mul: 0.90,
                                            constant_width_world: 0.0,
                                            force_solid: true,
                                            explicit_dash_px: None,
                                            bezier_cubics: None, clip_id,
                                        });
                                    }
                                    continue;
                                }
                            }
                            let anchor = local_to_world(cx, y_mid);
                            self.primitives.push(RichPrimitive::PositionedText(Box::new(crate::rich_ir::PositionedTextData {
                                text: cell.clone(),
                                anchor_world: anchor,
                                height_world: text_h * mat_scale,
                                width_factor: 0.82,
                                rotation_rad: rot,
                                align_x: 0.5,
                                align_y: 0.5,
                                underlined: false,
                                primary_font: String::new(),
                                big_font: String::new(),
                                etype: "TOLERANCE",
                                handle: if ri == 0 && ci == 0 {
                                    handle_hex()
                                } else {
                                    None
                                },
                                is_label: true,
                                label_group: None,
                                group_full_text: None,
                                group_anchor_world: None,
                                style: style_id,
                                clip_id,
                            })));
                        }
                    }
                } else {
                    let txt = &frame.fallback;
                    if !txt.trim().is_empty() {
                        let (wx, wy) = mat.apply(tol.insertion_point.x, tol.insertion_point.y);
                        self.primitives.push(RichPrimitive::PositionedText(Box::new(crate::rich_ir::PositionedTextData {
                            text: txt.trim().to_string(),
                            anchor_world: [wx, wy],
                            height_world: text_h * mat_scale,
                            width_factor: 0.85,
                            rotation_rad: rot,
                            align_x: 0.0,
                            align_y: 0.5,
                            underlined: false,
                            primary_font: String::new(),
                            big_font: String::new(),
                            etype: "TOLERANCE",
                            handle: handle_hex(),
                            is_label: true,
                            label_group: None,
                            group_full_text: None,
                            group_anchor_world: None,
                            style: style_id,
                            clip_id,
                        })));
                    }
                }
    }

    fn emit_insert_entity(
        &mut self,
        ins: &acadrust::entities::Insert,
        ctx: &EmitCtx<'_>,
        stack: &mut Vec<String>,
    ) {
        let &EmitCtx {
            e,
            world,
            mat,
            eff_layer,
            eff_color,
            alpha_u8,
            clip_id,
            depth,
            ..
        } = ctx;
        let lt_name = ctx.lt_name.as_str();
                let clip_base = self.xclip_index.get(ins)
                    .map(|_| cad_kernel::block_base_point(self.doc, &ins.block_name));

                let (se3_cells, truncated) = cad_kernel::expand_insert_cells_se3(
                    ins,
                    acadrust::types::Vector3::ZERO,
                    None,
                    cad_kernel::MAX_MINSERT_DIM,
                );
                if truncated {
                    self.note_walk_limit();
                    self.skip_entity(e, "array_limit");
                }
                let tracing = crate::cad_trace::is_enabled();
                for cell in se3_cells {
                    let sub_mat = world.mul(&cell.mat4);
                    let child_clip = if let Some((clip, base)) = clip_base
                        .and_then(|base| self.xclip_index.get(ins).map(|clip| (clip, base)))
                    {
                        let id = self.clips.len() as u32;
                        self.clips.push(ClipRegion {
                            polygon_world: clip.placed(|x, y| sub_mat.apply_xyz_xy(x - base.x, y - base.y, -base.z)),
                            inverted: clip.inverted,
                            parent_clip: clip_id,
                        });
                        Some(id)
                    } else {
                        clip_id
                    };
                    let prev_alpha = self.parent_alpha;
                    self.parent_alpha = alpha_u8;
                    let parent = self.origin_path;
                    if tracing {
                        self.trace_path.push(cell.instance_key(ins));
                    }
                    self.origin_path = parent.enter(&mut self.origins, ins, &cell, &mut self.sources);
                    self.visit_block(
                        &ins.block_name,
                        WalkCtx {
                            mat: &sub_mat,
                            parent_color: eff_color,
                            parent_lt: &lt_name,
                            parent_layer: eff_layer,
                            clip_id: child_clip,
                            depth,
                        },
                        stack,
                    );
                    self.parent_alpha = prev_alpha;
                    // Attached ATTRIBs are NOT clipped by block XCLIP (matching AutoCAD &
                    // render.rs); a MINSERT shows them in every cell at its offset (#1371).
                    if !ins.attributes.is_empty() {
                        let cell_mat = if cell.row == 0 && cell.col == 0 {
                            mat
                        } else {
                            SceneMat2D::projected(world.minsert_cell_attrib_matrix(ins, cell.row, cell.col))
                        };
                        self.emit_legacy_insert_attribs(ins, ctx, cell_mat);
                    }
                    self.origin_path = parent;
                    if tracing {
                        self.trace_path.pop();
                    }
                }
    }

    /// Attached `ATTRIB`s of one displayed `INSERT` / `MINSERT` cell on the legacy emit path,
    /// placed by `mat` (the parent matrix moved by the cell offset) in the parent clip.
    fn emit_legacy_insert_attribs(
        &mut self,
        ins: &acadrust::entities::Insert,
        ctx: &EmitCtx<'_>,
        mat: SceneMat2D,
    ) {
        let &EmitCtx {
            mat_scale,
            eff_layer,
            eff_color,
            alpha_u8,
            clip_id,
            depth,
            ..
        } = ctx;
                for att in &ins.attributes {
                    if !cad_kernel::attrib_display_visible(att, self.doc.header.attribute_visibility) {
                        self.skipped(att.common.handle.value(), "ATTRIB", "attribute_hidden");
                        continue;
                    }
                    if let Some(label) = self.attribute_label(att) {
                        let att_inherited = cad_kernel::is_zero_or_empty_layer(&att.common.layer);
                        let a_layer = cad_kernel::effective_child_layer(&att.common.layer, eff_layer, depth + 1);
                        let a_layer_lower = a_layer.to_ascii_lowercase();
                        if !(self.in_xref && att_inherited && !eff_layer.is_empty()) {
                            if !self
                                .layer_states
                                .get(&a_layer_lower)
                                .map(|ls| ls.visible)
                                .unwrap_or(true)
                            {
                                self.record_hidden_layer_skip(a_layer);
                                self.skipped(att.common.handle.value(), "ATTRIB", "layer_hidden");
                                continue;
                            }
                            if !self.vp_frozen_layers.is_empty()
                                && self.vp_frozen_layers.contains(&a_layer_lower)
                            {
                                self.record_hidden_layer_skip(a_layer);
                                self.skipped(att.common.handle.value(), "ATTRIB", "viewport_frozen");
                                continue;
                            }
                        }
                        if let Some(ref lf) = self.layer_filter {
                            if !lf.contains(&a_layer_lower) {
                                self.skipped(att.common.handle.value(), "ATTRIB", "layer_filter");
                                continue;
                            }
                        }
                        let a_color = resolve_entity_color(
                            att.common.color,
                            &a_layer_lower,
                            &self.layer_states,
                            eff_color,
                        );
                        let style = self.attached_attribute_style(
                            att, a_layer, &a_layer_lower, a_color, alpha_u8,
                        );
                        let start = self.primitives.len();
                        self.emit_attribute_label(label, mat, mat_scale, style, clip_id);
                        self.record_origin(start, &att.common, "ATTRIB", a_layer);
                    } else {
                        self.skipped(att.common.handle.value(), "ATTRIB", "empty_text");
                    }
                }
    }

    /// Draw what an underlay shows of its page and the edge of that part.
    fn emit_underlay(&mut self, underlay: &Underlay, ctx: &EmitCtx<'_>) {
        if underlay.underlay_type != UnderlayType::Pdf {
            return self.emit_compiled_underlay(underlay, ctx);
        }
        let page = underlay::find(&self.underlay_pages, self.doc, underlay, self.parent_path).cloned();
        if underlay::is_on(underlay) {
            if let Some((_, prep)) = &page {
                self.emit_underlay_page(underlay, prep, ctx);
            }
            if !page.as_ref().is_some_and(|(page, _)| page.complete) {
                self.note_unsupported("UNDERLAY");
            }
        }
        let outline = match &page {
            Some((page, _)) => page.outline(underlay),
            None => clip_boundary(underlay).unwrap_or_default(),
        };
        if outline.is_empty() {
            return self.skip_entity(ctx.e, "no_underlay_primitives");
        }
        self.primitives.push(RichPrimitive::StrokePolyline {
            pts: placed_xy(&ctx.world, &outline),
            closed: true,
            style: ctx.style_id,
            width_mul: 1.0,
            constant_width_world: 0.0,
            force_solid: true,
            explicit_dash_px: None,
            bezier_cubics: None,
            clip_id: ctx.clip_id,
        });
    }

    fn emit_underlay_page(
        &mut self,
        underlay: &Underlay,
        prep: &Arc<PreparedRichXref<'a>>,
        ctx: &EmitCtx<'_>,
    ) {
        let mut clip_id = ctx.clip_id;
        if let Some(boundary) = clip_boundary(underlay) {
            clip_id = Some(self.clips.len() as u32);
            self.clips.push(ClipRegion {
                polygon_world: placed_xy(&ctx.world, &boundary),
                inverted: clip_is_inverted(underlay),
                parent_clip: ctx.clip_id,
            });
        }
        let to_inches = 1.0 / underlay::MM_PER_INCH;
        let mat = ctx.world
            .mul(&page_to_owner(underlay))
            .mul(&Mat4::scale(to_inches, to_inches, to_inches));
        // All of the page belongs to the underlay, not to handles of a document that no file has.
        let origin = std::mem::replace(&mut self.origin_path, OriginPath::Off);
        let alpha = std::mem::replace(&mut self.parent_alpha, ctx.alpha_u8);
        // Dashes are part of the page. No viewport adjusts them.
        let dash_scale = SceneMat2D::projected(mat).scale_est();
        let lt_scale = std::mem::replace(&mut self.vp_lt_scale, dash_scale);
        let in_underlay = std::mem::replace(&mut self.in_underlay_page, true);
        self.visit_attached_model_space(prep, WalkCtx {
            mat: &mat,
            parent_color: ctx.eff_color,
            parent_lt: &ctx.lt_name,
            parent_layer: ctx.eff_layer,
            clip_id,
            depth: ctx.depth,
        });
        self.in_underlay_page = in_underlay;
        self.vp_lt_scale = lt_scale;
        self.parent_alpha = alpha;
        self.origin_path = origin;
    }

    /// DWF and DGN sheets go through acadrust. Their size is not verified, so they stay reported.
    fn emit_compiled_underlay(&mut self, underlay: &Underlay, ctx: &EmitCtx<'_>) {
        self.note_unsupported("UNDERLAY");
        let file = underlay::file(self.doc, underlay, self.parent_path);
        let (strokes, fills) =
            super::explode_bridge::compile_underlay_primitives(self.doc, underlay, file.as_deref());
        if strokes.is_empty() && fills.is_empty() {
            return self.skip_entity(ctx.e, "no_underlay_primitives");
        }
        let place = |points: Vec<[f64; 2]>| -> Vec<[f64; 2]> {
            points.into_iter().map(|p| ctx.mat.apply(p[0], p[1]).into()).collect()
        };
        for contours in fills {
            self.primitives.push(RichPrimitive::FilledContours {
                contours: contours.into_iter().map(place).collect(),
                fill_rule: RichFillRule::EvenOdd,
                use_fill_palette: true,
                alpha_override: None,
                gradient: None,
                style: ctx.style_id,
                clip_id: ctx.clip_id,
            });
        }
        for (points, closed) in strokes {
            self.primitives.push(RichPrimitive::StrokePolyline {
                pts: place(points),
                closed,
                style: ctx.style_id,
                width_mul: 1.0,
                constant_width_world: 0.0,
                force_solid: true,
                explicit_dash_px: None,
                bezier_cubics: None,
                clip_id: ctx.clip_id,
            });
        }
    }

    fn emit_misc_or_proxy(&mut self, ctx: &EmitCtx<'_>, stack: &mut Vec<String>) {
        let &EmitCtx {
            e,
            c,
            world,
            mat,
            mat_scale,
            eff_layer,
            eff_color,
            alpha_u8,
            style_id,
            clip_id,
            depth,
            ..
        } = ctx;
        let lt_name = ctx.lt_name.as_str();
        let handle_hex = || ctx.handle_hex();
        match e {
            EntityType::Point(pt) => {
                let (wx, wy) = mat.apply(pt.location.x, pt.location.y);
                self.primitives.push(RichPrimitive::PointMarker {
                    pos: [wx, wy],
                    style: style_id,
                    clip_id,
                });
            }
            EntityType::Ray(r) => {
                let dlen = r.direction.x.hypot(r.direction.y);
                if dlen > 1e-9 {
                    let span = self.view_span_world;
                    let p0 = mat.apply(r.base_point.x, r.base_point.y);
                    let p1 = mat.apply(
                        r.base_point.x + (r.direction.x / dlen) * span,
                        r.base_point.y + (r.direction.y / dlen) * span,
                    );
                    self.primitives.push(RichPrimitive::StrokePolyline {
                        pts: vec![[p0.0, p0.1], [p1.0, p1.1]],
                        closed: false,
                        style: style_id,
                        width_mul: 0.75,
                        constant_width_world: 0.0,
                        force_solid: false,
                        explicit_dash_px: None,
                        bezier_cubics: None, clip_id,
                    });
                }
            }
            EntityType::XLine(xl) => {
                let dlen = xl.direction.x.hypot(xl.direction.y);
                if dlen > 1e-9 {
                    let span = self.view_span_world;
                    let ux = xl.direction.x / dlen;
                    let uy = xl.direction.y / dlen;
                    let p0 = mat.apply(xl.base_point.x - ux * span, xl.base_point.y - uy * span);
                    let p1 = mat.apply(xl.base_point.x + ux * span, xl.base_point.y + uy * span);
                    self.primitives.push(RichPrimitive::StrokePolyline {
                        pts: vec![[p0.0, p0.1], [p1.0, p1.1]],
                        closed: false,
                        style: style_id,
                        width_mul: 0.75,
                        constant_width_world: 0.0,
                        force_solid: false,
                        explicit_dash_px: None,
                        bezier_cubics: None, clip_id,
                    });
                }
            }
            EntityType::Viewport(_) => {
                if !self.viewport_rendered {
                    self.note_unsupported("VIEWPORT");
                }
            }
            EntityType::RasterImage(img) => {
                self.emit_raster_image_or_placeholder(img, mat, alpha_u8, eff_layer, style_id, clip_id);
            }
            EntityType::Ole2Frame(ole) => {
                if !self.emit_ole2frame_fallback(ole, mat, eff_layer, style_id, clip_id) {
                    self.note_unsupported("OLE2FRAME");
                }
            }
            EntityType::Underlay(underlay) => self.emit_underlay(underlay, ctx),
            EntityType::Helix(hx) => {
                let mut emitted_any = false;
                if let Ok(trace) = crate::curves::trace_spline(&hx.spline, |p| {
                    let (wx, wy) = mat.apply(p.x, p.y);
                    acadrust::Vector3::new(wx, wy, p.z)
                }) {
                    for part in trace.parts {
                        if part.points.len() >= 2 {
                            emitted_any = true;
                            let wpts: Vec<[f64; 2]> =
                                part.points.into_iter().map(|p| [p.x, p.y]).collect();
                            self.emit_polyline_with_linetype(
                                wpts,
                                false,
                                PolylineStyle::new(style_id, &lt_name, c.linetype_scale, clip_id),
                            );
                        }
                    }
                }
                if !emitted_any {
                    for sub in e.explode().into_iter().take(4096) {
                        self.visit_entity(
                            &sub,
                            WalkCtx {
                                mat: &world,
                                parent_color: eff_color,
                                parent_lt: &lt_name,
                                parent_layer: eff_layer,
                                clip_id,
                                depth: depth + 1,
                            },
                            stack,
                        );
                    }
                }
            }
            EntityType::Shape(shp) => {
                let sz = shp.size.abs().max(1e-4);
                let wf = if shp.relative_x_scale.is_finite() && shp.relative_x_scale > 0.05 {
                    shp.relative_x_scale
                } else {
                    1.0
                };
                let (cr, sr) = (shp.rotation.cos(), shp.rotation.sin());
                let xf_shape = |lx: f64, ly: f64| -> [f64; 2] {
                    let sx = lx * sz * wf;
                    let sy = ly * sz;
                    // Shape offsets live in OCS: apply the arbitrary-axis basis before the parent matrix.
                    let (wx, wy) = cad_kernel::transform::ocs_to_wcs_2d(
                        shp.normal,
                        shp.insertion_point.x + sx * cr - sy * sr,
                        shp.insertion_point.y + sx * sr + sy * cr,
                        shp.insertion_point.z,
                    );
                    mat.apply(wx, wy).into()
                };
                // Resolve SHAPE via the actual SHX shape font referenced by its text style;
                // never guess an unrelated built-in ltypeshp glyph for positive shape numbers.
                // When the SHX file or glyph is missing, draw a placeholder diamond + shape name
                // label AND record `note_unsupported("SHAPE")` so render reports degradation (#5.19).
                let (pf, bf) = self.style_font_pair(&shp.style_name);
                let resolved_shx_glyph = self.shx_reg.as_ref().and_then(|reg| {
                    let font = reg
                        .get(&pf)
                        .or_else(|| reg.get(&shp.style_name))
                        .or_else(|| if !bf.is_empty() { reg.get(&bf) } else { None })?;
                    let code = if shp.shape_number > 0 && shp.shape_number <= u16::MAX as i32 {
                        Some(shp.shape_number as u16)
                    } else if !shp.shape_name.trim().is_empty() {
                        font.code_by_name(shp.shape_name.trim())
                    } else {
                        None
                    }?;
                    font.decode_glyph(code, 1.0, 1.0)
                });
                if let Some(glyph) = resolved_shx_glyph {
                    for poly in glyph.polylines {
                        let pts: Vec<[f64; 2]> = poly.into_iter().map(|(lx, ly)| xf_shape(lx, ly)).collect();
                        if pts.len() >= 2 {
                            self.primitives.push(RichPrimitive::StrokePolyline {
                                pts,
                                closed: false,
                                style: style_id,
                                width_mul: 1.0,
                                constant_width_world: 0.0,
                                force_solid: false,
                                explicit_dash_px: None,
                                bezier_cubics: None, clip_id,
                            });
                        }
                    }
                } else {
                    self.note_unsupported("SHAPE");
                    // Fallback engineering symbol diamond + center mark so SHAPE never renders invisible
                    let diamond = vec![
                        xf_shape(0.0, -0.45),
                        xf_shape(0.45, 0.0),
                        xf_shape(0.0, 0.45),
                        xf_shape(-0.45, 0.0),
                    ];
                    self.primitives.push(RichPrimitive::StrokePolyline {
                        pts: diamond,
                        closed: true,
                        style: style_id,
                        width_mul: 1.0,
                        constant_width_world: 0.0,
                        force_solid: false,
                        explicit_dash_px: None,
                        bezier_cubics: None, clip_id,
                    });
                    if !shp.shape_name.trim().is_empty() {
                        let [wx, wy] = xf_shape(0.0, 0.0);
                        self.primitives.push(RichPrimitive::PositionedText(Box::new(crate::rich_ir::PositionedTextData {
                            text: shp.shape_name.trim().to_string(),
                            anchor_world: [wx, wy],
                            height_world: (sz * mat_scale * 0.7).max(1e-9),
                            width_factor: 0.85,
                            rotation_rad: effective_text_rot_wcs(shp.rotation, shp.normal, &mat),
                            align_x: 0.5,
                            align_y: 0.5,
                            underlined: false,
                            primary_font: pf,
                            big_font: bf,
                            etype: "SHAPE",
                            handle: handle_hex(),
                            is_label: true,
                            label_group: None,
                            group_full_text: None,
                            group_anchor_world: None,
                            style: style_id,
                            clip_id,
                        })));
                    }
                }
            }
            EntityType::Extended(_) | EntityType::Unknown(_) => {
                // Dual-track contract: prefer real non-placeholder AcGi proxy graphics per
                // channel (strokes vs texts independently) so partial proxy polylines never
                // suppress decoded texts and real proxy strokes are never double-drawn.
                let pf = crate::fidelity_ext::extract_proxy_fallback_with_ctx(e, &self.decode_ctx);
                let (proxy_strokes, proxy_texts) = pf.as_ref().map_or((false, false), |p| {
                    self.emit_proxy_real_graphics(p, ctx)
                });
                let custom_ctx = CustomEmitCtx {
                    mat,
                    style_id,
                    clip_id,
                    skip_strokes: proxy_strokes,
                    skip_texts: proxy_texts,
                };
                let (dec_strokes, dec_texts) = self.emit_tarch_dxf_fallback(e, &custom_ctx);
                if !proxy_strokes && !proxy_texts && !dec_strokes && !dec_texts {
                    if let Some(p) = pf.as_ref() {
                        self.emit_proxy_placeholder_bounds(p, mat, eff_layer, clip_id);
                    }
                    if matches!(e, EntityType::Unknown(_)) {
                        self.note_unsupported("UNKNOWN");
                    }
                }
            }
            _ => {}
        }
    }
}

/// Shared resolved per-entity context passed from `RichBuilder::emit_entity` to entity-cluster
/// emitters so the dispatcher stays concise without re-resolving style/transform state.
struct CustomEmitCtx {
    mat: SceneMat2D,
    style_id: StyleId,
    clip_id: Option<u32>,
    skip_strokes: bool,
    skip_texts: bool,
}

/// Inputs already resolved by the scene walker or a synthetic child traversal.
struct EntityPlacement<'b> {
    world: Mat4,
    mat: SceneMat2D,
    eff_layer: &'b str,
    eff_layer_lower: String,
    parent_color: ResolvedColor,
    parent_lt: &'b str,
    walked_color: Option<ResolvedColor>,
    clip_id: Option<u32>,
    depth: usize,
}

/// Width factor and height that stretch Aligned/Fit text over its baseline `span`, shared by
/// TEXT and ATTRIB/ATTDEF: Aligned scales both proportionally, Fit only the width factor.
fn fit_span_metrics(text: &str, span: f64, aligned: bool, base_wf: f64, eff_h: f64) -> (f64, f64) {
    if !(span > 1e-3 && eff_h > 1e-6) {
        return (base_wf, eff_h);
    }
    let unit_w = crate::estimate_cad_text_width(text, eff_h, 0.96).max(0.5 * eff_h * 0.96);
    let ratio = span / unit_w;
    if aligned {
        (base_wf.min(1.0), eff_h * ratio.clamp(0.30, 1.35))
    } else {
        (ratio.clamp(0.25, 1.40), eff_h)
    }
}

/// Decoded ATTRIB or ATTDEF with its original anchor and identity.
struct AttributeLabel<'b> {
    text: String,
    underlined: bool,
    text_style: &'b str,
    width_factor: f64,
    height: f64,
    horizontal_alignment: AttHAlign,
    vertical_alignment: AttVAlign,
    alignment_point: Vector3,
    insertion_point: Vector3,
    normal: Vector3,
    rotation: f64,
    handle: Handle,
    etype: &'static str,
}

struct EmitCtx<'b> {
    e: &'b EntityType,
    c: &'b acadrust::entities::EntityCommon,
    world: Mat4,
    mat: SceneMat2D,
    mat_scale: f64,
    px_scale: f64,
    eff_layer: &'b str,
    eff_layer_lower: String,
    parent_color: ResolvedColor,
    eff_color: ResolvedColor,
    lw_mm_x100: Option<u16>,
    lt_name: String,
    alpha_u8: u8,
    style_id: StyleId,
    clip_id: Option<u32>,
    depth: usize,
}

impl EmitCtx<'_> {
    #[inline]
    fn handle_hex(&self) -> Option<String> {
        if self.c.handle.is_null() {
            None
        } else {
            Some(format!("{:X}", self.c.handle.value()))
        }
    }
}

/// Build a draw-order-sorted, style-aware [`RichSceneIR`] from an already-prepared layout.
pub fn build_rich_scene_ir_prepared<'a>(
    doc: &'a CadDocument,
    parent_path: &'a Path,
    prepared: &'a PreparedLayout<'a>,
    opts: &RichBuildOptions,
) -> RichSceneIR {
    let font = crate::render::load_font(None);
    normalize_layout(doc, parent_path, prepared, opts, font.as_deref(), LayoutOutput::Indexed).0
}

pub(crate) fn build_rich_scene_ir_prepared_with_font<'a>(
    doc: &'a CadDocument,
    parent_path: &'a Path,
    prepared: &'a PreparedLayout<'a>,
    opts: &RichBuildOptions,
    layout_font: Option<&'a crate::lazy_font::LazyFont>,
) -> RichSceneIR {
    // Direct paint/export consumers never build the canonical index.
    normalize_layout(doc, parent_path, prepared, opts, layout_font, LayoutOutput::Paint).0
}

enum LayoutOutput {
    Indexed,
    Paint,
    Pdf,
    OriginIndex(Option<u128>),
}

impl LayoutOutput {
    fn origins(
        self,
        doc: &CadDocument,
        path: &Path,
        prepared: &PreparedLayout<'_>,
    ) -> (Sources, OriginPath, Option<PdfPrimitives>) {
        let mut sources = Sources::default();
        sources.track_placements = matches!(self, Self::Pdf);
        match self {
            Self::Paint => return (sources, OriginPath::Off, None),
            Self::Indexed => return (
                sources,
                OriginPath::Indexed { path: 0, source_document_id: 0 },
                None,
            ),
            Self::OriginIndex(filter) => sources.collect(&prepared.resolved_xrefs, filter),
            Self::Pdf if crate::cad_trace::is_enabled() && crate::cad_trace::is_recording_flow() => {
                sources.collect(&prepared.resolved_xrefs, None);
            }
            Self::Pdf => {}
        }
        let origin = sources.host(doc, path, &prepared.raw_layout);
        (sources, origin, Some(PdfPrimitives::default()))
    }
}

pub(crate) fn build_for_pdf<'a>(
    doc: &'a CadDocument,
    parent_path: &'a Path,
    prepared: &'a PreparedLayout<'a>,
    opts: &RichBuildOptions,
    layout_font: Option<&'a crate::lazy_font::LazyFont>,
) -> (RichSceneIR, PdfPrimitives) {
    let (scene, mut pdf) = normalize_layout(doc, parent_path, prepared, opts, layout_font, LayoutOutput::Pdf);
    if let Some(rows) = pdf.instances.take() {
        super::origins::log_placements(rows);
    }
    (scene, pdf)
}

pub(crate) fn build_for_index(
    doc: &CadDocument,
    path: &Path,
    prepared: &PreparedLayout<'_>,
    opts: &RichBuildOptions,
    filter: Option<u128>,
) -> (RichSceneIR, PdfPrimitives) {
    let (face, _) = crate::render::load_font_with_source_checked(None);
    let font = face.as_ref().map(|(font, _)| font.as_ref());
    normalize_layout(doc, path, prepared, opts, font, LayoutOutput::OriginIndex(filter))
}

fn rich_walk_options() -> cad_kernel::expander::WalkOptions {
    cad_kernel::expander::WalkOptions {
        max_depth: crate::MAX_BLOCK_DEPTH,
        max_entities: crate::doc_loader::walk_entity_cap(),
        max_minsert_dim: cad_kernel::MAX_MINSERT_DIM,
        max_minsert_cells: (cad_kernel::MAX_MINSERT_DIM as usize)
            * (cad_kernel::MAX_MINSERT_DIM as usize),
        max_block_entities: usize::MAX,
        track_paths: false,
        emit_attribs_on_skip_children: false,
        attribs_after_children: true,
        include_hidden_layers: false,
    }
}

fn normalize_layout<'a>(
    doc: &'a CadDocument,
    parent_path: &'a Path,
    prepared: &'a PreparedLayout<'a>,
    opts: &RichBuildOptions,
    layout_font: Option<&'a crate::lazy_font::LazyFont>,
    output: LayoutOutput,
) -> (RichSceneIR, PdfPrimitives) {
    let decode_ctx = crate::decode_ctx::DocDecodeCtx::from_doc_with_shx_dir(
        doc, Some(parent_path), opts.shx_dir.as_deref().filter(|s| !s.trim().is_empty()).map(Path::new),
    );
    let used_draworder = prepared.sort_index.get(prepared.block_record_handle).is_some();
    let (mut linetypes, lt_by_handle) = build_linetype_tables(doc);
    let complex_linetypes = build_complex_linetype_map(doc);
    let global_lt_scale = doc.header.linetype_scale.abs().max(1e-4);
    let mut next_prep_id = 1usize;
    let xref_map = PreparedRichXref::build_map(
        &prepared.layer_states,
        &prepared.resolved_xrefs,
        &mut linetypes,
        &mut next_prep_id,
    );
    let underlay_pages =
        PreparedRichXref::build_pages(&prepared.underlay_pages, &mut linetypes, &mut next_prep_id);
    let (page_images, page_image_bytes) = underlay::images(&prepared.underlay_pages);
    let mut xref_by_id: Vec<Option<&Arc<PreparedRichXref<'_>>>> = Vec::new();
    PreparedRichXref::collect_flat(&xref_map, &mut xref_by_id);
    let text_shx_reg = Arc::clone(&decode_ctx.shx_registry);
    let shx_reg = opts.expand_complex_linetypes.then(|| Arc::clone(&text_shx_reg));

    let track_hidden_layers = !matches!(output, LayoutOutput::Paint | LayoutOutput::Pdf);
    let (sources, origin_path, pdf) = output.origins(doc, parent_path, prepared);
    let mut ctx = RichBuildCtx {
        curves: Default::default(),
        doc,
        decode_ctx,
        parent_path,
        layer_states: Arc::new(prepared.layer_states.clone()),
        sort_index: Arc::new(SortOrderIndex::build(doc)),
        text_styles: Arc::new(build_text_style_map(doc)),
        text_style_fonts: Arc::new(build_text_style_font_map(doc)),
        xref_map: Arc::clone(&xref_map),
        underlay_pages,
        xclip_index: Arc::new(prepared.xclip_index.clone()),
        anno_active_scale_name: cad_enablers::document_annotation_scale(doc).name,
        lt_by_handle: Arc::new(lt_by_handle),
        linked_mtext_col_widths: Arc::new(super::text_layout::collect_linked_mtext_column_widths(doc)),
        complex_linetypes: Arc::new(complex_linetypes),
        merged_linetypes: linetypes,
        in_xref: false,
        in_underlay_page: false,
        is_paper_space: !prepared.decoded_layout.eq_ignore_ascii_case("Model"),
        shx_reg,
        text_shx_reg,
        layout_font,
        global_lt_scale,
        vp_lt_scale: 1.0,
        vp_frozen_layers: HashSet::new(),
        vp_layer_overrides: HashMap::new(),
        parent_alpha: 255,
        layer_filter: opts.layer_filter.as_ref().and_then(|s| {
            let norm: HashSet<String> = s
                .iter()
                .map(|l| l.trim().to_ascii_lowercase())
                .filter(|l| !l.is_empty())
                .collect();
            if norm.is_empty() { None } else { Some(norm) }
        }),
        raster_cache: page_images,
        proxy_banners: crate::cad_protocol::ProxyBannerRegistry::from_doc(doc),
        px_per_unit: opts.px_per_unit.max(1e-9),
        view_span_world: opts.view_span_world.max(1e-3),
        subpixel_cull: opts.allow_subpixel_cull && prepared.visible_entities > 60_000,
        mega_guard: opts.allow_mega_guard && prepared.visible_entities > 250_000,
        allow_raster_lod: opts.allow_raster_lod,
        text_only: opts.text_only,
        expand_complex_linetypes: opts.expand_complex_linetypes,
        generate_hatch_patterns: opts.generate_hatch_patterns,
        decode_rasters: opts.decode_rasters,
        include_nonplot: opts.include_nonplot,
        skip_acis_wireframe: opts.skip_acis_wireframe,
        shaded_3d_handles: opts.shaded_3d_handles.as_ref(),
        styles: StyleTable::new(),
        clips: Vec::new(),
        origins: Default::default(),
        pdf,
        in_dimension_graphics: false,
        origin_path,
        sources,
        trace_path: Vec::new(),
        primitives: Vec::with_capacity(if opts.text_only {
            prepared.visible_texts.min(4096)
        } else {
            prepared.ordered_ents.len().min(65_536)
        }),
        next_label_group: 0,
        viewport_rendered: false,
        wide_dash_fallbacks: WideDashFallbacks::default(),
        unsupported_count: 0,
        unsupported_kinds: Vec::new(),
        complex_linetype_texts: 0,
        linetype_rep_limits: Default::default(),
        linetype_source: Handle::NULL,
        exploded_fallbacks: 0,
        raster_quads: 0,
        nonrect_vpclips: 0,
        hatch_limits: Default::default(),
        depth_truncated_count: 0,
        cycle_refs_count: 0,
        unresolved_block_refs: 0,
        hidden_layer_entity_count: 0,
        hidden_by_layer: std::collections::BTreeMap::new(),
        hatch_segments_total: 0,
        raster_decoded_bytes: page_image_bytes,
        block_protos: HashMap::new(),
    };

    let mut stack = Vec::with_capacity(16);

    let walk_opts = rich_walk_options();
    let root_sort_index = Arc::clone(&ctx.sort_index);
    let root_xclip_index = Arc::clone(&ctx.xclip_index);
    let root_xref_map = Arc::clone(&ctx.xref_map);
    let root_anno_scale = ctx.anno_active_scale_name.clone();
    let active_prep = std::cell::Cell::new(0usize);

    let do_rot = prepared.ucs_deg.abs() > 1.0;
    let rad = -prepared.ucs_deg.to_radians();
    let (cos_a, sin_a) = (rad.cos(), rad.sin());
    let xref_names_lower: HashSet<String> = prepared
        .resolved_xrefs
        .iter()
        .map(|x| x.block_name.to_ascii_lowercase())
        .collect();

    // 1. PaperSpace Viewports (ModelSpace rendered through each active VPCLIP + VPFROZEN)
    // Driven by the single workspace `SceneWalker` with shared Layer 1 `ModelBBoxIndex` culling
    // and `rstar::RTree` viewport handle pruning for `Paint`/`Pdf`.
    if !prepared.raw_layout.eq_ignore_ascii_case("Model") && !prepared.ps_viewports.is_empty() {
        walk_paperspace_viewports(&VpPassEnv {
            doc,
            prepared,
            opts,
            root_sort_index: &root_sort_index,
            root_xclip_index: &root_xclip_index,
            root_xref_map: &root_xref_map,
            xref_by_id: &xref_by_id,
            active_prep: &active_prep,
            walk_opts,
            track_hidden_layers,
            cos_a,
            sin_a,
            do_rot,
            xref_names_lower: &xref_names_lower,
        }, &mut ctx, &mut stack);
    }

    // 2. Top-level layout entities (in SORTENTSTABLE draw order, via `SceneWalker`)
    walk_top_level_layout(&TopPassEnv {
        doc,
        prepared,
        opts,
        root_sort_index: &root_sort_index,
        root_xclip_index: &root_xclip_index,
        root_xref_map: &root_xref_map,
        root_anno_scale: &root_anno_scale,
        xref_by_id: &xref_by_id,
        active_prep: &active_prep,
        walk_opts,
        track_hidden_layers,
        rad,
        do_rot,
    }, &mut ctx, &mut stack);

    if ctx.sources.invalid {
        ctx.note_unsupported("INVALID_ENTITY_LINEAGE");
    }
    let scene = RichSceneIR {
        path: parent_path.to_string_lossy().into_owned(),
        raw_layout: prepared.raw_layout.clone(),
        active_layout: prepared.decoded_layout.clone(),
        ucs_deg: prepared.ucs_deg,
        styles: ctx.styles,
        clips: ctx.clips,
        linetypes: ctx.merged_linetypes,
        paper_space_linetype_scaling: doc.header.paper_space_linetype_scaling,
        measurement_metric: doc.header.measurement != 0
            || matches!(doc.header.insertion_units, 4 | 5 | 6 | 7 | 13 | 14),
        primitives: ctx.primitives,
        origins: ctx.origins,
        visible_entities: prepared.visible_entities,
        visible_texts: prepared.visible_texts,
        has_image: prepared.has_image,
        viewport_rendered: ctx.viewport_rendered,
        wide_dash_fallbacks: ctx.wide_dash_fallbacks,
        unsupported_count: ctx.unsupported_count,
        unsupported_kinds: ctx.unsupported_kinds,
        used_draworder,
        complex_linetype_texts: ctx.complex_linetype_texts,
        linetype_rep_limits: ctx.linetype_rep_limits,
        exploded_fallbacks: ctx.exploded_fallbacks,
        raster_quads: ctx.raster_quads,
        nonrect_vpclips: ctx.nonrect_vpclips,
        hatch_limits: ctx.hatch_limits,
        depth_truncated_count: ctx.depth_truncated_count,
        cycle_refs_count: ctx.cycle_refs_count,
        unresolved_block_refs: ctx.unresolved_block_refs,
        hidden_layer_entity_count: ctx.hidden_layer_entity_count,
        hidden_by_layer: ctx.hidden_by_layer,
        cached_canonical: Default::default(),
    };
    let mut pdf = ctx.pdf.unwrap_or_default();
    pdf.instances = ctx.sources.finish();
    (scene, pdf)
}

/// Decimate dense polylines via Ramer-Douglas-Peucker (`geo::Simplify`) bounded strictly by a
/// `0.25 px` screen-space perpendicular deviation budget.
fn simplify_polyline_for_screen(
    pts: Vec<[f64; 2]>,
    closed: bool,
    px_per_unit: f64,
) -> Vec<[f64; 2]> {
    use geo::{Coord, LineString, Simplify};
    if pts.len() < 16 || !px_per_unit.is_finite() || px_per_unit <= 0.0 {
        return pts;
    }
    let tol = 0.25 / px_per_unit;
    if !tol.is_finite() || tol <= 0.0 {
        return pts;
    }
    let mut coords: Vec<Coord<f64>> = Vec::with_capacity(pts.len() + usize::from(closed));
    for &[x, y] in &pts {
        if !x.is_finite() || !y.is_finite() {
            return pts;
        }
        coords.push(Coord { x, y });
    }
    if closed {
        coords.push(coords[0]);
    }
    let simplified = LineString::new(coords).simplify(tol);
    let min_keep = if closed { 4 } else { 2 };
    if simplified.0.len() < min_keep {
        return pts;
    }
    let mut out: Vec<[f64; 2]> = simplified.0.into_iter().map(|c| [c.x, c.y]).collect();
    if closed {
        out.pop();
    }
    out
}

fn compile_block_proto(
    doc: &CadDocument,
    br: &acadrust::tables::BlockRecord,
    sort_index: &SortOrderIndex<'_>,
    lt_by_handle: &HashMap<Handle, String>,
) -> Option<Vec<ProtoStroke>> {
    if br.entity_handles.is_empty() || br.entity_handles.len() > 256 {
        return None;
    }
    let ordered = sort_index.handle_view(br.handle, &br.entity_handles);
    let mut strokes = Vec::with_capacity(ordered.len());
    for &h in ordered.iter() {
        let e = doc.get_entity(h)?;
        let c = e.common();
        if c.invisible {
            continue;
        }
        if c.xdictionary_handle.is_some() {
            return None;
        }
        let (pts, closed): (Vec<[f64; 3]>, bool) = match e {
            EntityType::Line(l) => {
                if !l.start.x.is_finite()
                    || !l.start.y.is_finite()
                    || !l.start.z.is_finite()
                    || !l.end.x.is_finite()
                    || !l.end.y.is_finite()
                    || !l.end.z.is_finite()
                {
                    return None;
                }
                (vec![[l.start.x, l.start.y, l.start.z], [l.end.x, l.end.y, l.end.z]], false)
            }
            EntityType::LwPolyline(lp) => {
                if lp.vertices.len() < 2
                    || lwpolyline_filled_vertex_width(lp).is_some()
                    || lp.vertices.iter().any(|v| v.bulge != 0.0)
                {
                    return None;
                }
                let ocs = Mat4::from_ocs_arbitrary_axis(lp.normal);
                let mut local = Vec::with_capacity(lp.vertices.len());
                for v in &lp.vertices {
                    let p = ocs.transform_point(Vector3::new(v.location.x, v.location.y, lp.elevation));
                    if !p.x.is_finite() || !p.y.is_finite() || !p.z.is_finite() {
                        return None;
                    }
                    local.push([p.x, p.y, p.z]);
                }
                (local, lp.is_closed)
            }
            _ => return None,
        };
        let layer_lower = c.layer.to_ascii_lowercase();
        let layer_is_zero = cad_kernel::is_zero_or_empty_layer(&c.layer);
        let linetype_raw_lower = if !c.linetype.is_empty() {
            c.linetype.to_ascii_lowercase()
        } else if let Some(lth) = c.linetype_handle {
            lt_by_handle.get(&lth).cloned().unwrap_or_default()
        } else {
            String::new()
        };
        let lt_scale = if c.linetype_scale.is_finite() && c.linetype_scale.abs() > 0.0 {
            c.linetype_scale.abs()
        } else {
            1.0
        };
        strokes.push(ProtoStroke {
            handle: c.handle,
            pts,
            closed,
            layer: c.layer.clone(),
            layer_lower,
            layer_is_zero,
            color: c.color,
            line_weight: c.line_weight,
            transparency: c.transparency,
            linetype_raw_lower,
            lt_scale,
        });
    }
    Some(strokes)
}

#[inline]
fn kernel_color_to_rich(color: cad_kernel::expander::ResolvedEntityColor) -> ResolvedColor {
    match color {
        (_, Some(rgb)) => ResolvedColor::Rgb(rgb),
        (aci, None) => ResolvedColor::Aci(aci.clamp(1, 255) as u8),
    }
}

struct VpPassEnv<'a, 'b> {
    doc: &'a CadDocument,
    prepared: &'a PreparedLayout<'a>,
    opts: &'b RichBuildOptions,
    root_sort_index: &'b Arc<SortOrderIndex<'a>>,
    root_xclip_index: &'b Arc<crate::scene_ir::XClipIndex>,
    root_xref_map: &'b Arc<HashMap<String, Arc<PreparedRichXref<'a>>>>,
    xref_by_id: &'b [Option<&'a Arc<PreparedRichXref<'a>>>],
    active_prep: &'b std::cell::Cell<usize>,
    walk_opts: cad_kernel::expander::WalkOptions,
    track_hidden_layers: bool,
    cos_a: f64,
    sin_a: f64,
    do_rot: bool,
    xref_names_lower: &'b HashSet<String>,
}

struct TopPassEnv<'a, 'b> {
    doc: &'a CadDocument,
    prepared: &'a PreparedLayout<'a>,
    opts: &'b RichBuildOptions,
    root_sort_index: &'b Arc<SortOrderIndex<'a>>,
    root_xclip_index: &'b Arc<crate::scene_ir::XClipIndex>,
    root_xref_map: &'b Arc<HashMap<String, Arc<PreparedRichXref<'a>>>>,
    root_anno_scale: &'b str,
    xref_by_id: &'b [Option<&'a Arc<PreparedRichXref<'a>>>],
    active_prep: &'b std::cell::Cell<usize>,
    walk_opts: cad_kernel::expander::WalkOptions,
    track_hidden_layers: bool,
    rad: f64,
    do_rot: bool,
}

fn populate_vp_layer_overrides(doc: &CadDocument, vp_h: Handle, ctx: &mut RichBuildCtx<'_>) {
    ctx.vp_layer_overrides.clear();
    if vp_h.is_null() {
        return;
    }
    let mut any_ovr = false;
    let mut cloned_layers: Option<HashMap<String, LayerState>> = None;
    for (lname_lower, base_ls) in ctx.layer_states.iter() {
        if base_ls.handle.is_null() {
            continue;
        }
        let color_ovr = doc
            .layer_viewport_overrides(
                base_ls.handle,
                acadrust::objects::KnownXRecordKind::LayerViewportColorOverride,
            )
            .into_iter()
            .find(|(h, _)| *h == vp_h)
            .and_then(|(_, v)| v.as_i32());
        let alpha_ovr = doc
            .layer_viewport_overrides(
                base_ls.handle,
                acadrust::objects::KnownXRecordKind::LayerViewportAlphaOverride,
            )
            .into_iter()
            .find(|(h, _)| *h == vp_h)
            .and_then(|(_, v)| v.as_i32());
        let lw_ovr = doc
            .layer_viewport_overrides(
                base_ls.handle,
                acadrust::objects::KnownXRecordKind::LayerViewportLineweightOverride,
            )
            .into_iter()
            .find(|(h, _)| *h == vp_h)
            .and_then(|(_, v)| v.as_i32());
        let lt_ovr = doc
            .layer_viewport_overrides(
                base_ls.handle,
                acadrust::objects::KnownXRecordKind::LayerViewportLinetypeOverride,
            )
            .into_iter()
            .find(|(h, _)| *h == vp_h)
            .and_then(|(_, v)| v.as_handle())
            .and_then(|lth| ctx.lt_by_handle.get(&lth).cloned());
        if color_ovr.is_some() || alpha_ovr.is_some() || lw_ovr.is_some() || lt_ovr.is_some() {
            any_ovr = true;
            let map = cloned_layers.get_or_insert_with(|| (*ctx.layer_states).clone());
            if let Some(entry) = map.get_mut(lname_lower) {
                if let Some(cv) = color_ovr {
                    match Color::from_true_color_value(cv) {
                        Color::Rgb { r, g, b } => entry.true_color = Some((r, g, b)),
                        other => {
                            if let Some(idx) = other.index() {
                                entry.true_color = None;
                                entry.aci = idx;
                            }
                        }
                    }
                }
                if let Some(av) = alpha_ovr {
                    if let acadrust::types::Transparency::Explicit(val) =
                        acadrust::types::Transparency::from_alpha_value(av as u32)
                    {
                        entry.transparency_alpha = 255u8.saturating_sub(val).max(16);
                    }
                }
                if let Some(lwv) = lw_ovr {
                    if let Some(mm) = LineWeight::from_value(lwv as i16)
                        .millimeters()
                        .filter(|&v| v > 0.0)
                    {
                        entry.lineweight_mm = Some(mm);
                    }
                }
                if let Some(lt_name) = lt_ovr {
                    entry.linetype = lt_name;
                }
            }
        }
    }
    if any_ovr {
        if let Some(map) = cloned_layers {
            ctx.vp_layer_overrides = map;
        }
    }
}

fn push_vp_clip_region(
    doc: &CadDocument,
    vpe: &acadrust::entities::Viewport,
    rect_box: [f64; 4],
    cull_bbox: Option<[f64; 4]>,
    ctx: &mut RichBuildCtx<'_>,
) -> ([f64; 4], Option<u32>) {
    let vp_clip_poly =
        raster_vpclip::extract_viewport_clip_polygon(doc, vpe).filter(|p| p.len() >= 3);
    let mut vp_box = match vp_clip_poly
        .as_deref()
        .and_then(cad_kernel::geom2d::bbox_from_points)
    {
        Some(pb) => [
            rect_box[0].max(pb[0]),
            rect_box[1].max(pb[1]),
            rect_box[2].min(pb[2]),
            rect_box[3].min(pb[3]),
        ],
        None => rect_box,
    };
    if let Some(cb) = cull_bbox {
        vp_box = [
            vp_box[0].max(cb[0]),
            vp_box[1].max(cb[1]),
            vp_box[2].min(cb[2]),
            vp_box[3].min(cb[3]),
        ];
    }
    let clip_id = if let Some(poly) = vp_clip_poly {
        ctx.nonrect_vpclips += 1;
        let id = ctx.clips.len() as u32;
        ctx.clips.push(ClipRegion {
            polygon_world: poly,
            inverted: false,
            parent_clip: None,
        });
        Some(id)
    } else {
        let id = ctx.clips.len() as u32;
        ctx.clips.push(ClipRegion {
            polygon_world: vec![
                [rect_box[0], rect_box[1]],
                [rect_box[2], rect_box[1]],
                [rect_box[2], rect_box[3]],
                [rect_box[0], rect_box[3]],
            ],
            inverted: false,
            parent_clip: None,
        });
        Some(id)
    };
    (vp_box, clip_id)
}

struct SingleVpCtx<'a, 'e, 'm> {
    env: &'m VpPassEnv<'a, 'e>,
    vpe: &'a acadrust::entities::Viewport,
    layer_name_by_handle: &'m HashMap<Handle, String>,
    msp_ent_count: usize,
    shared_spatial: Option<&'m PreparedSpatialCache>,
    model_bbox_by_anno: &'m mut HashMap<
        String,
        (
            crate::scene_ir::model_vp_cache::ModelBBoxIndex,
            Option<(Handle, Vec<Handle>, crate::scene_ir::model_vp_cache::SpatialOrderIndex)>,
        ),
    >,
}

fn walk_single_paperspace_viewport<'a>(
    vp_ctx: SingleVpCtx<'a, 'a, '_>,
    ctx: &mut RichBuildCtx<'a>,
    stack: &mut Vec<String>,
) {
    let env = vp_ctx.env;
    let vpe = vp_ctx.vpe;
    let hw = vpe.width * 0.5;
    let hh = vpe.height * 0.5;
    let rect_box = [vpe.center.x - hw, vpe.center.y - hh, vpe.center.x + hw, vpe.center.y + hh];
    if let Some(cb) = env.opts.cull_bbox {
        if rect_box[2] < cb[0] || rect_box[0] > cb[2] || rect_box[3] < cb[1] || rect_box[1] > cb[3] {
            return;
        }
    }
    let (vp_box, clip_id) = push_vp_clip_region(env.doc, vpe, rect_box, env.opts.cull_bbox, ctx);
    ctx.vp_frozen_layers.clear();
    for fh in &vpe.frozen_layers {
        if let Some(lname) = vp_ctx.layer_name_by_handle.get(fh) {
            ctx.vp_frozen_layers.insert(lname.to_ascii_lowercase());
        }
    }
    let vp_h = vpe.common.handle;
    populate_vp_layer_overrides(env.doc, vp_h, ctx);
    let old_anno_scale = ctx.anno_active_scale_name.clone();
    if !vp_h.is_null() {
        if let Some(sc_h) = env.doc.viewport_annotation_scale(vp_h) {
            if let Some(acadrust::objects::ObjectType::Scale(sc)) = env.doc.objects.get(&sc_h) {
                if !sc.name.trim().is_empty() {
                    ctx.anno_active_scale_name = sc.name.clone();
                }
            }
        }
    }
    let vp_anno_scale = ctx.anno_active_scale_name.clone();
    let vp_mat = crate::scene_ir::viewport_placement(vpe);
    let old_subpixel = ctx.subpixel_cull;
    let old_mega = ctx.mega_guard;
    let old_vp_lt_scale = ctx.vp_lt_scale;
    ctx.vp_lt_scale = if env.doc.header.paper_space_linetype_scaling {
        1.0
    } else {
        vp_mat.linear_scale_est().max(1e-4)
    };
    ctx.subpixel_cull = env.opts.allow_subpixel_cull && vp_ctx.msp_ent_count > 60_000;
    ctx.mega_guard = env.opts.allow_mega_guard && vp_ctx.msp_ent_count > 250_000;
    let before = ctx.primitives.len();
    let vp_frozen_owned = ctx.vp_frozen_layers.clone();
    let eff_vp_layers_owned =
        (!ctx.vp_layer_overrides.is_empty()).then(|| ctx.vp_layer_overrides.clone());
    let eff_vp_layers = eff_vp_layers_owned.as_ref().unwrap_or(&env.prepared.layer_states);
    let planar_vp = crate::scene_ir::model_vp_cache::is_planar_2d_viewport(&vp_mat);
    let cull_boxes =
        planar_vp.then(|| crate::scene_ir::model_vp_cache::PaperSpaceCullBoxes::single(vp_box));
    let (bbox_idx, msp_spatial_opt) = if planar_vp {
        if let Some(sc) = vp_ctx.shared_spatial.filter(|sc| sc.anno_scale == vp_anno_scale) {
            (Some(&sc.bbox_index), sc.msp_spatial.as_ref())
        } else {
            let entry = vp_ctx
                .model_bbox_by_anno
                .entry(vp_anno_scale.clone())
                .or_insert_with(|| {
                    build_vp_bbox_and_spatial(
                        env.doc,
                        &env.prepared.layer_states,
                        &vp_anno_scale,
                        env.root_sort_index,
                        !env.track_hidden_layers,
                        env.xref_names_lower,
                    )
                });
            (Some(&entry.0), entry.1.as_ref())
        }
    } else {
        (None, None)
    };
    let vp_subpixel = ctx.subpixel_cull.then_some(
        crate::scene_ir::model_vp_cache::SubpixelCullSpec {
            px_per_unit: env.opts.px_per_unit,
            threshold_px: 0.35,
            rot_cos: env.cos_a,
            rot_sin: env.sin_a,
            do_rot: env.do_rot,
        },
    );
    let vp_spatial = msp_spatial_opt.map(|(bh, handles, spatial)| VpSpatialQuery {
        block_handle: *bh,
        ordered_handles: handles.as_slice(),
        spatial,
        vp_mat,
    });
    let mut walker = cad_kernel::expander::SceneWalker::new(env.walk_opts)
        .with_sort_index(env.root_sort_index.as_ref());
    let mut hooks = RichWalkHooks {
        root_xclip: env.root_xclip_index.as_ref(),
        root_xref_map: env.root_xref_map.as_ref(),
        root_anno_scale: &vp_anno_scale,
        xref_by_id: env.xref_by_id,
        active_prep: env.active_prep,
        model_bbox_index: bbox_idx,
        cull_boxes: cull_boxes.as_ref(),
        subpixel_spec: vp_subpixel,
        top_rot_mat: None,
        cull_leaves_at_depth: true,
        vp_spatial,
    };
    let layout_path = ctx.origin_path;
    ctx.origin_path = layout_path.viewport(&mut ctx.sources, vpe);
    let mut sink = RichWalkSink::new(ctx, env.xref_by_id, env.active_prep, clip_id, stack)
        .with_lod(bbox_idx, (env.cos_a, env.sin_a, env.do_rot));
    let vp_space = format!("{}:VP{}", env.prepared.raw_layout, vpe.id);
    walker.walk_block(
        env.doc,
        "*Model_Space",
        eff_vp_layers,
        Some(&vp_frozen_owned),
        vp_mat,
        "",
        (7, None),
        0,
        &vp_space,
        &mut hooks,
        &mut sink,
    );
    ctx.origin_path = layout_path;
    if ctx.primitives.len() > before {
        ctx.viewport_rendered = true;
    }
    ctx.subpixel_cull = old_subpixel;
    ctx.mega_guard = old_mega;
    ctx.vp_lt_scale = old_vp_lt_scale;
    ctx.anno_active_scale_name = old_anno_scale;
    ctx.vp_layer_overrides.clear();
    ctx.vp_frozen_layers.clear();
}

fn walk_paperspace_viewports<'a>(
    env: &VpPassEnv<'a, 'a>,
    ctx: &mut RichBuildCtx<'a>,
    stack: &mut Vec<String>,
) {
    let layer_name_by_handle: HashMap<Handle, String> = env
        .doc
        .layers
        .iter()
        .map(|ly| (ly.handle, ly.name.clone()))
        .collect();
    let msp_ent_count = env
        .doc
        .block_records
        .get("*Model_Space")
        .map(|br| br.entity_handles.len())
        .unwrap_or(0);
    let shared_spatial = (!env.track_hidden_layers).then(|| env.prepared.spatial_cache(env.doc));
    let mut model_bbox_by_anno: HashMap<
        String,
        (
            crate::scene_ir::model_vp_cache::ModelBBoxIndex,
            Option<(Handle, Vec<Handle>, crate::scene_ir::model_vp_cache::SpatialOrderIndex)>,
        ),
    > = HashMap::new();

    for &vpe in &env.prepared.ps_viewports {
        walk_single_paperspace_viewport(
            SingleVpCtx {
                env,
                vpe,
                layer_name_by_handle: &layer_name_by_handle,
                msp_ent_count,
                shared_spatial,
                model_bbox_by_anno: &mut model_bbox_by_anno,
            },
            ctx,
            stack,
        );
    }
}

fn walk_top_level_layout<'a>(
    env: &TopPassEnv<'a, 'a>,
    ctx: &mut RichBuildCtx<'a>,
    stack: &mut Vec<String>,
) {
    let need_top_cull = env.opts.cull_bbox.is_some() || ctx.subpixel_cull;
    let top_sc = need_top_cull.then(|| env.prepared.spatial_cache(env.doc));
    let top_cull_boxes = env
        .opts
        .cull_bbox
        .map(crate::scene_ir::model_vp_cache::PaperSpaceCullBoxes::single);
    let top_subpixel = ctx.subpixel_cull.then_some(
        crate::scene_ir::model_vp_cache::SubpixelCullSpec {
            px_per_unit: env.opts.px_per_unit,
            threshold_px: 0.35,
            rot_cos: 1.0,
            rot_sin: 0.0,
            do_rot: false,
        },
    );
    let top_rot_mat = (need_top_cull && env.do_rot).then(|| Mat4::rotation_z(env.rad));
    let filtered_top_ents: Option<Vec<&EntityType>> = if !env.track_hidden_layers {
        env.opts.cull_bbox.and_then(|cb| {
            top_sc.and_then(|sc| sc.top_rtree.as_ref()).map(|rt| {
                rt.query_indices(&[cb])
                    .into_iter()
                    .filter_map(|i| env.prepared.ordered_ents.get(i).copied())
                    .collect()
            })
        })
    } else {
        None
    };
    let top_ents_slice: &[&EntityType] = filtered_top_ents
        .as_deref()
        .unwrap_or(&env.prepared.ordered_ents);
    let mut walker = cad_kernel::expander::SceneWalker::new(env.walk_opts)
        .with_sort_index(env.root_sort_index.as_ref());
    let mut hooks = RichWalkHooks {
        root_xclip: env.root_xclip_index.as_ref(),
        root_xref_map: env.root_xref_map.as_ref(),
        root_anno_scale: env.root_anno_scale,
        xref_by_id: env.xref_by_id,
        active_prep: env.active_prep,
        model_bbox_index: top_sc.map(|sc| &sc.bbox_index),
        cull_boxes: top_cull_boxes.as_ref(),
        subpixel_spec: top_subpixel,
        top_rot_mat,
        cull_leaves_at_depth: false,
        vp_spatial: None,
    };
    let top_bbox_idx = top_sc.map(|sc| &sc.bbox_index);
    let mut sink = RichWalkSink::new(ctx, env.xref_by_id, env.active_prep, None, stack)
        .with_lod(top_bbox_idx, (env.rad.cos(), env.rad.sin(), env.do_rot));
    walker.walk_entities(
        env.doc,
        Handle::NULL,
        top_ents_slice,
        &env.prepared.layer_states,
        Mat4::IDENTITY,
        &env.prepared.raw_layout,
        &mut hooks,
        &mut sink,
    );
}

fn build_model_space_spatial(
    doc: &CadDocument,
    sort_index: &SortOrderIndex<'_>,
    bbox_index: &crate::scene_ir::model_vp_cache::ModelBBoxIndex,
    anno_scale: &str,
    xref_names_lower: &HashSet<String>,
) -> Option<(Handle, Vec<Handle>, crate::scene_ir::model_vp_cache::SpatialOrderIndex)> {
    let br = doc.block_records.get("*Model_Space")?;
    if br.entity_handles.len() < 128 {
        return None;
    }
    let view = sort_index.handle_view(br.handle, &br.entity_handles);
    let mut resolved_handles = Vec::with_capacity(view.len());
    let mut resolved_ents = Vec::with_capacity(view.len());
    for &h in view.iter() {
        if let Some(ent) = doc.get_entity(h) {
            resolved_handles.push(h);
            resolved_ents.push(ent);
        }
    }
    let idx = crate::scene_ir::model_vp_cache::SpatialOrderIndex::build_for_entities(
        &crate::scene_ir::model_vp_cache::SpatialBuildConfig {
            doc,
            bbox_index,
            anno_scale_name: anno_scale,
            eval_mat: &Mat4::IDENTITY,
            xref_names_lower: Some(xref_names_lower),
        },
        resolved_ents.into_iter(),
    );
    Some((br.handle, resolved_handles, idx))
}

fn build_vp_bbox_and_spatial(
    doc: &CadDocument,
    layer_states: &HashMap<String, LayerState>,
    anno_scale: &str,
    sort_index: &SortOrderIndex<'_>,
    build_rtree: bool,
    xref_names_lower: &HashSet<String>,
) -> (
    crate::scene_ir::model_vp_cache::ModelBBoxIndex,
    Option<(Handle, Vec<Handle>, crate::scene_ir::model_vp_cache::SpatialOrderIndex)>,
) {
    let bbox_index =
        crate::scene_ir::model_vp_cache::ModelBBoxIndex::build(doc, layer_states, anno_scale);
    let msp = build_rtree
        .then(|| build_model_space_spatial(doc, sort_index, &bbox_index, anno_scale, xref_names_lower))
        .flatten();
    (bbox_index, msp)
}

struct VpSpatialQuery<'b> {
    block_handle: Handle,
    ordered_handles: &'b [Handle],
    spatial: &'b crate::scene_ir::model_vp_cache::SpatialOrderIndex,
    vp_mat: Mat4,
}

struct RichWalkHooks<'a, 'b> {
    root_xclip: &'a crate::scene_ir::XClipIndex,
    root_xref_map: &'a HashMap<String, Arc<PreparedRichXref<'a>>>,
    root_anno_scale: &'b str,
    xref_by_id: &'b [Option<&'a Arc<PreparedRichXref<'a>>>],
    active_prep: &'b std::cell::Cell<usize>,
    model_bbox_index: Option<&'b crate::scene_ir::model_vp_cache::ModelBBoxIndex>,
    cull_boxes: Option<&'b crate::scene_ir::model_vp_cache::PaperSpaceCullBoxes>,
    subpixel_spec: Option<crate::scene_ir::model_vp_cache::SubpixelCullSpec>,
    top_rot_mat: Option<Mat4>,
    cull_leaves_at_depth: bool,
    vp_spatial: Option<VpSpatialQuery<'b>>,
}

impl<'a, 'b> RichWalkHooks<'a, 'b> {
    #[inline]
    fn current_xref(&self) -> Option<&'a Arc<PreparedRichXref<'a>>> {
        let id = self.active_prep.get();
        if id == 0 {
            None
        } else {
            self.xref_by_id.get(id).copied().flatten()
        }
    }

    #[inline]
    fn current_xref_map(&self) -> &'a HashMap<String, Arc<PreparedRichXref<'a>>> {
        self.current_xref()
            .map(|p| p.children.as_ref())
            .unwrap_or(self.root_xref_map)
    }

    #[inline]
    fn current_xclip(&self) -> &'a crate::scene_ir::XClipIndex {
        self.current_xref()
            .map(|p| p.xclip_index.as_ref())
            .unwrap_or(self.root_xclip)
    }

    #[inline]
    fn current_anno_scale(&self) -> &str {
        self.current_xref()
            .map(|p| p.anno_active_scale_name.as_str())
            .unwrap_or(self.root_anno_scale)
    }
}

impl<'a> cad_kernel::expander::WalkHooks<'a> for RichWalkHooks<'a, '_> {
    #[inline]
    fn is_cancelled(&mut self) -> bool {
        cad_kernel::request_ctx::request_cancelled()
    }

    fn ordered_handles<'c>(
        &mut self,
        _doc: &'a CadDocument,
        block: Handle,
        _handles: &'c [Handle],
    ) -> Option<std::borrow::Cow<'c, [Handle]>> {
        if self.active_prep.get() != 0 {
            return None;
        }
        let q = self.vp_spatial.as_ref()?;
        if block != q.block_handle {
            return None;
        }
        let cull = self.cull_boxes?;
        q.spatial
            .query_handles_for_viewport(q.ordered_handles, &q.vp_mat, cull)
            .map(std::borrow::Cow::Owned)
    }

    fn should_visit_entity(
        &mut self,
        doc: &'a CadDocument,
        entity: &'a EntityType,
        mat: &Mat4,
        depth: usize,
        _space: &str,
    ) -> bool {
        if self.active_prep.get() != 0 {
            return true;
        }
        // In ModelSpace, preserve historical XCLIP/skip-trace semantics by pruning top-level
        // entities and nested INSERT/MINSERT sub-blocks without emitting `outside_window` on
        // nested leaf entities; PaperSpace viewports continue pruning at all depths.
        if !self.cull_leaves_at_depth && depth > 0 && cad_kernel::as_insert(entity).is_none() {
            return true;
        }
        let is_xref_insert = cad_kernel::as_insert(entity).is_some_and(|ins| {
            self.current_xref_map()
                .contains_key(&ins.block_name.to_ascii_lowercase())
        });
        if is_xref_insert {
            return true;
        }
        let Some(idx) = self.model_bbox_index else {
            return true;
        };
        let rotated_storage: Mat4;
        let eval_mat = if let Some(ref rot) = self.top_rot_mat {
            rotated_storage = rot.mul(mat);
            &rotated_storage
        } else {
            mat
        };
        idx.should_visit_rich(
            doc,
            entity,
            eval_mat,
            self.root_anno_scale,
            &crate::scene_ir::model_vp_cache::RichVisitCull {
                boxes: self.cull_boxes,
                subpixel: self.subpixel_spec,
            },
        )
    }

    /// Prune one cell's attached ATTRIBs exactly where [`Self::should_visit_entity`] prunes that
    /// cell's block children (PaperSpace viewports, outside XREFs), so a MINSERT another
    /// viewport only grazes does not emit every cell's copy there (#1371).
    fn should_visit_insert_attribs(
        &mut self,
        _doc: &'a CadDocument,
        ins: &'a acadrust::entities::Insert,
        cell_mat: &Mat4,
        _depth: usize,
        _space: &str,
    ) -> bool {
        if self.active_prep.get() != 0 || !self.cull_leaves_at_depth {
            return true;
        }
        let (Some(idx), Some(boxes)) = (self.model_bbox_index, self.cull_boxes) else {
            return true;
        };
        let eval_mat = match self.top_rot_mat {
            Some(ref rot) => rot.mul(cell_mat),
            None => *cell_mat,
        };
        idx.should_visit_attribs_under(ins, &eval_mat, boxes)
    }

    #[inline]
    fn eval_annotative(
        &mut self,
        doc: &'a CadDocument,
        entity: &'a EntityType,
        _depth: usize,
        _space: &str,
    ) -> Option<cad_kernel::mat2d::KernelMat2D> {
        crate::scene_ir::evaluate_entity_annotative_mat2d(doc, entity, self.current_anno_scale())
    }

    fn resolve_xclip(
        &mut self,
        query: &cad_kernel::expander::XClipQuery<'a, '_>,
    ) -> Option<cad_kernel::expander::WalkXClip> {
        let clip = self.current_xclip().get(query.insert)?;
        let sub_mat = query.next_mat;
        Some(cad_kernel::expander::WalkXClip {
            polygon: clip.placed(|x, y| sub_mat.apply_xy(x, y)),
            inverted: clip.inverted,
        })
    }

    fn resolve_xref(
        &mut self,
        _doc: &'a CadDocument,
        ins: &'a acadrust::entities::Insert,
        br: &'a acadrust::tables::BlockRecord,
    ) -> Option<cad_kernel::expander::XrefSubDoc<'a>> {
        let is_xref_or_empty =
            br.flags.is_xref || br.flags.is_xref_overlay || br.entity_handles.is_empty();
        if !is_xref_or_empty {
            return None;
        }
        let map = self
            .current_xref()
            .map(|p| p.children.as_ref())
            .unwrap_or(self.root_xref_map);
        let prep = map.get(&ins.block_name.to_ascii_lowercase())?;
        Some(cad_kernel::expander::XrefSubDoc {
            doc: &prep.xref.doc,
            layer_states: prep.eff_layer_states.as_ref(),
            sort_index: Some(prep.sort_index.as_ref()),
            insbase: prep.xref.doc.header.model_space_insertion_base,
            block_name: "*Model_Space",
            source_id: prep.prep_id,
        })
    }
}

struct RichInsertFrame {
    prev_alpha: u8,
    lt_name: String,
    eff_color: ResolvedColor,
    alpha_u8: u8,
    nonplot: bool,
}

struct RichCellFrame {
    prev_origin_path: OriginPath,
    pushed_trace: bool,
}

struct SavedRichXrefCtx<'a> {
    origin_path: OriginPath,
    prev_prep_id: usize,
    doc: &'a CadDocument,
    parent_path: &'a Path,
    vp_frozen_layers: HashSet<String>,
    vp_layer_overrides: HashMap<String, LayerState>,
    decode_ctx: Arc<crate::decode_ctx::DocDecodeCtx>,
    layer_states: Arc<HashMap<String, LayerState>>,
    sort_index: Arc<SortOrderIndex<'a>>,
    text_styles: Arc<HashMap<String, (f64, f64)>>,
    text_style_fonts: Arc<HashMap<String, (String, String)>>,
    lt_by_handle: Arc<HashMap<Handle, String>>,
    linked_mtext_col_widths: Arc<HashMap<Handle, f64>>,
    complex_linetypes: Arc<HashMap<String, &'a LineType>>,
    xref_map: Arc<HashMap<String, Arc<PreparedRichXref<'a>>>>,
    xclip_index: Arc<crate::scene_ir::XClipIndex>,
    anno_active_scale_name: String,
    proxy_banners: crate::cad_protocol::ProxyBannerRegistry,
    global_lt_scale: f64,
    in_xref: bool,
}

struct RichWalkSink<'a, 'b> {
    ctx: &'b mut RichBuildCtx<'a>,
    xref_by_id: &'b [Option<&'a Arc<PreparedRichXref<'a>>>],
    active_prep: &'b std::cell::Cell<usize>,
    clip_stack: Vec<Option<u32>>,
    insert_frames: Vec<RichInsertFrame>,
    cell_frames: Vec<RichCellFrame>,
    xref_stack: Vec<SavedRichXrefCtx<'a>>,
    aux_stack: &'b mut Vec<String>,
    model_bbox_index: Option<&'b crate::scene_ir::model_vp_cache::ModelBBoxIndex>,
    hlod_rot: (f64, f64, bool),
}

impl<'a, 'b> RichWalkSink<'a, 'b> {
    fn new(
        ctx: &'b mut RichBuildCtx<'a>,
        xref_by_id: &'b [Option<&'a Arc<PreparedRichXref<'a>>>],
        active_prep: &'b std::cell::Cell<usize>,
        root_clip_id: Option<u32>,
        aux_stack: &'b mut Vec<String>,
    ) -> Self {
        Self {
            ctx,
            xref_by_id,
            active_prep,
            clip_stack: vec![root_clip_id],
            insert_frames: Vec::new(),
            cell_frames: Vec::new(),
            xref_stack: Vec::new(),
            aux_stack,
            model_bbox_index: None,
            hlod_rot: (1.0, 0.0, false),
        }
    }

    #[inline]
    fn with_lod(
        mut self,
        model_bbox_index: Option<&'b crate::scene_ir::model_vp_cache::ModelBBoxIndex>,
        hlod_rot: (f64, f64, bool),
    ) -> Self {
        self.model_bbox_index = model_bbox_index;
        self.hlod_rot = hlod_rot;
        self
    }

    #[inline]
    fn current_clip_id(&self) -> Option<u32> {
        self.clip_stack.last().copied().flatten()
    }

    #[inline]
    fn parent_color(&self) -> ResolvedColor {
        self.insert_frames
            .last()
            .map(|f| f.eff_color)
            .unwrap_or(ResolvedColor::Aci(7))
    }

    #[inline]
    fn parent_lt(&self) -> &str {
        self.insert_frames
            .last()
            .map(|f| f.lt_name.as_str())
            .unwrap_or("continuous")
    }

    #[inline]
    fn parent_nonplot(&self) -> bool {
        self.insert_frames.last().is_some_and(|f| f.nonplot)
    }

    fn try_emit_block_hlod_proxy(
        &mut self,
        visit: &cad_kernel::expander::InsertCellVisit<'a, '_>,
    ) -> bool {
        use crate::scene_ir::model_vp_cache::ConservativeBounds;
        let ins = visit.insert;
        if !self.ctx.allow_raster_lod
            || !self.ctx.subpixel_cull
            || self.ctx.pdf.is_some()
            || self.ctx.in_xref
            || self.ctx.text_only
            || self.ctx.layer_filter.is_some()
            || !self.ctx.vp_layer_overrides.is_empty()
            || visit.depth + 1 >= crate::MAX_BLOCK_DEPTH
            || visit.child_world.projects_z()
            || self
                .ctx
                .xref_map
                .contains_key(&ins.block_name.to_ascii_lowercase())
            || self.ctx.xclip_index.get(ins).is_some()
            || ins
                .attributes
                .iter()
                .any(|a| cad_kernel::attrib_display_visible(a, visit.doc.header.attribute_visibility))
        {
            return false;
        }
        let Some(idx) = self.model_bbox_index else {
            return false;
        };
        let Some((ConservativeBounds::Finite(lbb), true, leaf_count)) =
            idx.block_info(&ins.block_name)
        else {
            return false;
        };
        if leaf_count < 16 {
            return false;
        }
        let (mut wx0, mut wy0, mut wx1, mut wy1) =
            (f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY);
        for &(lx, ly) in &[
            (lbb[0], lbb[1]),
            (lbb[2], lbb[1]),
            (lbb[2], lbb[3]),
            (lbb[0], lbb[3]),
        ] {
            let (wx, wy) = visit.child_world.apply_xy(lx, ly);
            if !wx.is_finite() || !wy.is_finite() {
                return false;
            }
            wx0 = wx0.min(wx);
            wy0 = wy0.min(wy);
            wx1 = wx1.max(wx);
            wy1 = wy1.max(wy);
        }
        let raw_w = (wx1 - wx0).max(0.0);
        let raw_h = (wy1 - wy0).max(0.0);
        let (w, h) = if self.hlod_rot.2 {
            let ca = self.hlod_rot.0.abs();
            let sa = self.hlod_rot.1.abs();
            (raw_w * ca + raw_h * sa, raw_w * sa + raw_h * ca)
        } else {
            (raw_w, raw_h)
        };
        let max_px = (w * self.ctx.px_per_unit).max(h * self.ctx.px_per_unit);
        if !max_px.is_finite() || max_px > 3.0 {
            return false;
        }
        if !self.ctx.include_nonplot && self.parent_nonplot() {
            return true;
        }
        let (eff_color, alpha_u8) = self
            .insert_frames
            .last()
            .map(|f| (f.eff_color, f.alpha_u8))
            .unwrap_or((ResolvedColor::Aci(7), 255));
        let style_id = self.ctx.styles.intern_ref(
            visit.effective_layer,
            eff_color,
            alpha_u8,
            None,
            "continuous",
            StyleEntry::encode_lt_scale(self.ctx.global_lt_scale * self.ctx.vp_lt_scale),
        );
        self.ctx.primitives.push(RichPrimitive::StrokePolyline {
            pts: vec![[wx0, wy0], [wx1, wy0], [wx1, wy1], [wx0, wy1]],
            closed: true,
            style: style_id,
            width_mul: 1.0,
            constant_width_world: 0.0,
            force_solid: true,
            explicit_dash_px: None,
            bezier_cubics: None,
            clip_id: self.current_clip_id(),
        });
        true
    }

    fn try_emit_block_proto(
        &mut self,
        visit: &cad_kernel::expander::InsertCellVisit<'a, '_>,
    ) -> bool {
        let ins = visit.insert;
        if self.ctx.pdf.is_some()
            || self.ctx.in_xref
            || self.ctx.text_only
            || !matches!(self.ctx.origin_path, OriginPath::Off)
            || !self.ctx.vp_layer_overrides.is_empty()
            || visit.depth + 1 >= crate::MAX_BLOCK_DEPTH
            || visit.child_world.projects_z()
            || self
                .ctx
                .xref_map
                .contains_key(&ins.block_name.to_ascii_lowercase())
            || self.ctx.xclip_index.get(ins).is_some()
        {
            return false;
        }
        let Some(br) = cad_kernel::resolve_insert_block(self.ctx.doc, ins) else {
            return false;
        };
        if !self.ctx.block_protos.contains_key(&br.handle) {
            let compiled = compile_block_proto(
                self.ctx.doc,
                br,
                self.ctx.sort_index.as_ref(),
                self.ctx.lt_by_handle.as_ref(),
            );
            self.ctx.block_protos.insert(br.handle, compiled);
        }
        let Some(Some(proto)) = self.ctx.block_protos.get(&br.handle).map(Option::as_ref) else {
            return false;
        };
        let proto = proto.clone();
        let (parent_color, parent_lt, parent_alpha, parent_nonplot) = self
            .insert_frames
            .last()
            .map(|f| (f.eff_color, f.lt_name.clone(), f.alpha_u8, f.nonplot))
            .unwrap_or((ResolvedColor::Aci(7), "continuous".to_string(), 255, false));
        let visit_layer_lower = visit.effective_layer.to_ascii_lowercase();
        let clip_id = self.current_clip_id();
        for st in &proto {
            let (eff_layer, eff_layer_lower) = if st.layer_is_zero {
                (visit.effective_layer, visit_layer_lower.as_str())
            } else {
                (st.layer.as_str(), st.layer_lower.as_str())
            };
            let ls_opt = self.ctx.layer_states.get(eff_layer_lower);
            if !ls_opt.map(|ls| ls.visible).unwrap_or(true) {
                continue;
            }
            if !self.ctx.vp_frozen_layers.is_empty()
                && self.ctx.vp_frozen_layers.contains(eff_layer_lower)
            {
                continue;
            }
            if !self.ctx.include_nonplot
                && ((st.layer_is_zero && parent_nonplot)
                    || (!st.layer_is_zero && ls_opt.is_some_and(|ls| !ls.plottable)))
            {
                continue;
            }
            if let Some(ref lf) = self.ctx.layer_filter {
                if !lf.contains(eff_layer_lower) {
                    continue;
                }
            }
            let eff_color =
                resolve_entity_color(st.color, eff_layer_lower, &self.ctx.layer_states, parent_color);
            let lw_mm_x100 =
                resolve_lineweight_mm_x100(st.line_weight, eff_layer_lower, &self.ctx.layer_states);
            let lt_name =
                self.ctx
                    .resolve_linetype_raw(&st.linetype_raw_lower, eff_layer_lower, &parent_lt);
            let alpha_u8 = resolve_entity_alpha(
                st.transparency,
                eff_layer_lower,
                &self.ctx.layer_states,
                parent_alpha,
            );
            let world_lt_scale = st.lt_scale * self.ctx.global_lt_scale * self.ctx.vp_lt_scale;
            let style_id = self.ctx.styles.intern_ref(
                eff_layer,
                eff_color,
                alpha_u8,
                lw_mm_x100,
                &lt_name,
                StyleEntry::encode_lt_scale(world_lt_scale),
            );
            let mut wpts = Vec::with_capacity(st.pts.len());
            let mut finite = true;
            for &[lx, ly, lz] in &st.pts {
                let (wx, wy) = visit.child_world.apply_xyz_xy(lx, ly, lz);
                if !wx.is_finite() || !wy.is_finite() {
                    finite = false;
                    break;
                }
                wpts.push([wx, wy]);
            }
            if finite && wpts.len() >= 2 {
                // Cached block strokes bypass the normal entity visit.
                let previous = std::mem::replace(&mut self.ctx.linetype_source, st.handle);
                self.ctx.emit_polyline_with_linetype(
                    wpts,
                    st.closed,
                    PolylineStyle::new(style_id, &lt_name, st.lt_scale, clip_id),
                );
                self.ctx.linetype_source = previous;
            }
        }
        true
    }
}

impl<'a> cad_kernel::expander::SceneSink<'a> for RichWalkSink<'a, '_> {
    fn on_push_xclip(&mut self, clip: cad_kernel::expander::WalkXClip) {
        let parent_clip = self.current_clip_id();
        let id = self.ctx.clips.len() as u32;
        self.ctx.clips.push(ClipRegion {
            polygon_world: clip.polygon,
            inverted: clip.inverted,
            parent_clip,
        });
        self.clip_stack.push(Some(id));
    }

    fn on_pop_xclip(&mut self) {
        self.clip_stack.pop();
    }

    fn on_xref_enter(&mut self, prep_id: usize, block_name: &str) {
        let Some(prep) = self.xref_by_id.get(prep_id).copied().flatten() else {
            return;
        };
        let xref = prep.xref;
        let prev_prep_id = self.active_prep.replace(prep_id);
        let prefix = format!("{}|", block_name.to_ascii_lowercase());
        let old_frozen = std::mem::take(&mut self.ctx.vp_frozen_layers);
        self.ctx.vp_frozen_layers = old_frozen
            .iter()
            .filter_map(|s| s.strip_prefix(&prefix).map(str::to_owned))
            .collect();
        let old_overrides = std::mem::take(&mut self.ctx.vp_layer_overrides);
        if !old_overrides.is_empty() {
            self.ctx.vp_layer_overrides = (*prep.eff_layer_states).clone();
            for (key, value) in &old_overrides {
                if let Some(child) = key.strip_prefix(&prefix) {
                    self.ctx
                        .vp_layer_overrides
                        .insert(child.to_owned(), value.clone());
                }
            }
        }
        let origin_path = self.ctx.origin_path;
        self.ctx.origin_path = self.ctx.sources.xref(origin_path, prep_id, xref);
        let saved = SavedRichXrefCtx {
            origin_path,
            prev_prep_id,
            doc: std::mem::replace(&mut self.ctx.doc, &xref.doc),
            parent_path: std::mem::replace(&mut self.ctx.parent_path, &xref.resolved_path),
            vp_frozen_layers: old_frozen,
            vp_layer_overrides: old_overrides,
            decode_ctx: std::mem::replace(&mut self.ctx.decode_ctx, Arc::clone(&xref.decode_ctx)),
            layer_states: std::mem::replace(
                &mut self.ctx.layer_states,
                Arc::clone(&prep.eff_layer_states),
            ),
            sort_index: std::mem::replace(&mut self.ctx.sort_index, Arc::clone(&prep.sort_index)),
            text_styles: std::mem::replace(
                &mut self.ctx.text_styles,
                Arc::clone(&prep.text_styles),
            ),
            text_style_fonts: std::mem::replace(
                &mut self.ctx.text_style_fonts,
                Arc::clone(&prep.text_style_fonts),
            ),
            lt_by_handle: std::mem::replace(
                &mut self.ctx.lt_by_handle,
                Arc::clone(&prep.lt_by_handle),
            ),
            linked_mtext_col_widths: std::mem::replace(
                &mut self.ctx.linked_mtext_col_widths,
                Arc::clone(&prep.linked_mtext_col_widths),
            ),
            complex_linetypes: std::mem::replace(
                &mut self.ctx.complex_linetypes,
                Arc::clone(&prep.complex_linetypes),
            ),
            xref_map: std::mem::replace(&mut self.ctx.xref_map, Arc::clone(&prep.children)),
            xclip_index: std::mem::replace(
                &mut self.ctx.xclip_index,
                Arc::clone(&prep.xclip_index),
            ),
            anno_active_scale_name: std::mem::replace(
                &mut self.ctx.anno_active_scale_name,
                prep.anno_active_scale_name.clone(),
            ),
            proxy_banners: std::mem::replace(
                &mut self.ctx.proxy_banners,
                prep.proxy_banners.clone(),
            ),
            global_lt_scale: std::mem::replace(
                &mut self.ctx.global_lt_scale,
                xref.doc.header.linetype_scale.abs().max(1e-4),
            ),
            in_xref: std::mem::replace(&mut self.ctx.in_xref, true),
        };
        self.xref_stack.push(saved);
    }

    fn on_xref_leave(&mut self, _prep_id: usize) {
        let Some(saved) = self.xref_stack.pop() else {
            return;
        };
        self.ctx.doc = saved.doc;
        self.ctx.origin_path = saved.origin_path;
        self.ctx.parent_path = saved.parent_path;
        self.ctx.vp_frozen_layers = saved.vp_frozen_layers;
        self.ctx.vp_layer_overrides = saved.vp_layer_overrides;
        self.ctx.decode_ctx = saved.decode_ctx;
        self.ctx.layer_states = saved.layer_states;
        self.ctx.sort_index = saved.sort_index;
        self.ctx.text_styles = saved.text_styles;
        self.ctx.text_style_fonts = saved.text_style_fonts;
        self.ctx.lt_by_handle = saved.lt_by_handle;
        self.ctx.linked_mtext_col_widths = saved.linked_mtext_col_widths;
        self.ctx.complex_linetypes = saved.complex_linetypes;
        self.ctx.xref_map = saved.xref_map;
        self.ctx.xclip_index = saved.xclip_index;
        self.ctx.anno_active_scale_name = saved.anno_active_scale_name;
        self.ctx.proxy_banners = saved.proxy_banners;
        self.ctx.global_lt_scale = saved.global_lt_scale;
        self.ctx.in_xref = saved.in_xref;
        self.active_prep.set(saved.prev_prep_id);
    }

    fn on_insert_enter(
        &mut self,
        visit: &cad_kernel::expander::InsertVisit<'a, '_>,
    ) -> cad_kernel::expander::WalkControl {
        let eff_layer_lower = visit.effective_layer.to_ascii_lowercase();
        let eff_layer_states: &HashMap<String, LayerState> =
            if self.ctx.vp_layer_overrides.is_empty() {
                &self.ctx.layer_states
            } else {
                &self.ctx.vp_layer_overrides
            };
        let parent_color = self.parent_color();
        let eff_color = if self.ctx.in_xref && !self.ctx.vp_layer_overrides.is_empty() {
            resolve_entity_color(
                visit.entity.common().color,
                &eff_layer_lower,
                eff_layer_states,
                parent_color,
            )
        } else {
            kernel_color_to_rich(visit.color)
        };
        let parent_lt = self.parent_lt().to_string();
        let lt_name =
            self.ctx
                .resolve_entity_linetype_name(visit.entity, &eff_layer_lower, &parent_lt);
        let alpha_u8 = resolve_entity_alpha(
            visit.entity.common().transparency,
            &eff_layer_lower,
            eff_layer_states,
            self.ctx.parent_alpha,
        );
        let prev_alpha = std::mem::replace(&mut self.ctx.parent_alpha, alpha_u8);
        self.insert_frames.push(RichInsertFrame {
            prev_alpha,
            lt_name,
            eff_color,
            alpha_u8,
            nonplot: visit.nonplot_in_source,
        });
        cad_kernel::expander::WalkControl::Continue
    }

    fn on_insert_cell_enter(
        &mut self,
        visit: &cad_kernel::expander::InsertCellVisit<'a, '_>,
    ) -> cad_kernel::expander::WalkControl {
        let tracing = crate::cad_trace::is_enabled();
        if tracing {
            self.ctx.trace_path.push(visit.cell.instance_key(visit.insert));
        }
        let prev_origin_path = self.ctx.origin_path;
        self.ctx.origin_path = prev_origin_path.enter(&mut self.ctx.origins, visit.insert, visit.cell, &mut self.ctx.sources);
        self.cell_frames.push(RichCellFrame {
            prev_origin_path,
            pushed_trace: tracing,
        });
        if self.try_emit_block_hlod_proxy(visit) || self.try_emit_block_proto(visit) {
            return cad_kernel::expander::WalkControl::SkipChildren;
        }
        cad_kernel::expander::WalkControl::Continue
    }

    fn on_insert_attrib(&mut self, visit: &cad_kernel::expander::AttribVisit<'a, '_>) {
        let (parent_color, parent_alpha) = self
            .insert_frames
            .last()
            .map(|f| (f.eff_color, f.alpha_u8))
            .unwrap_or((ResolvedColor::Aci(7), 255));
        let clip_id = self.current_clip_id();
        self.ctx
            .emit_walked_attrib(visit, parent_color, parent_alpha, clip_id);
    }

    fn on_insert_cell_leave(&mut self, _visit: &cad_kernel::expander::InsertCellVisit<'a, '_>) {
        if let Some(frame) = self.cell_frames.pop() {
            self.ctx.origin_path = frame.prev_origin_path;
            if frame.pushed_trace {
                self.ctx.trace_path.pop();
            }
        }
    }

    fn on_insert_leave(&mut self, _insert: &'a acadrust::entities::Insert, _depth: usize) {
        if let Some(frame) = self.insert_frames.pop() {
            self.ctx.parent_alpha = frame.prev_alpha;
        }
    }

    fn on_entity(
        &mut self,
        visit: &cad_kernel::expander::EntityVisit<'a, '_>,
    ) -> cad_kernel::expander::WalkControl {
        let parent_color = self.parent_color();
        let parent_lt = self.parent_lt().to_string();
        let clip_id = self.current_clip_id();
        self.ctx
            .emit_walked_leaf(visit, parent_color, &parent_lt, clip_id, self.aux_stack);
        cad_kernel::expander::WalkControl::Continue
    }

    fn on_minsert_truncated(&mut self, insert: &'a acadrust::entities::Insert, _depth: usize) {
        self.ctx.note_walk_limit();
        self.ctx
            .skipped(insert.common.handle.value(), "INSERT", "array_limit");
    }

    fn on_insert_attrib_skip(
        &mut self,
        attrib: &'a acadrust::entities::AttributeEntity,
        _depth: usize,
        _space: &str,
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
            WalkSkipReason::SpatialCulled => "outside_window",
            _ => "attribute_hidden",
        };
        self.ctx
            .skipped(attrib.common.handle.value(), "ATTRIB", tag);
    }

    fn on_skip(
        &mut self,
        entity: &'a EntityType,
        _depth: usize,
        _space: &str,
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
            WalkSkipReason::SpatialCulled => "outside_window",
            WalkSkipReason::AnnotationScale => "annotation_scale",
            WalkSkipReason::BlockDepthExceeded => {
                self.ctx.depth_truncated_count += 1;
                "block_depth"
            }
            WalkSkipReason::BlockCycleDetected => {
                self.ctx.cycle_refs_count += 1;
                "block_cycle"
            }
            WalkSkipReason::EmptyBlockName => "empty_block_name",
            WalkSkipReason::UnresolvedBlock => {
                self.ctx.unresolved_block_refs += 1;
                "unresolved_block"
            }
            WalkSkipReason::BlockEntityCapExceeded
            | WalkSkipReason::VisitBudgetExhausted
            | WalkSkipReason::EntityBudgetExhausted => {
                self.ctx.note_walk_limit();
                "budget_exhausted"
            }
        };
        self.ctx.skip_entity(entity, tag);
    }
}

/// Convenience one-shot builder (preserves M1 signature for unit tests & direct callers).
pub fn build_rich_scene_ir(
    doc: &CadDocument,
    parent_path: &Path,
    layout_arg: &str,
    auto_rotate: bool,
    shx_reg: Option<&crate::shx_font::ShxFontRegistry>,
) -> Result<RichSceneIR, String> {
    let _ = shx_reg;
    let prepared = PreparedLayout::prepare(doc, parent_path, layout_arg, auto_rotate, false)?;
    let opts = RichBuildOptions::default();
    Ok(build_rich_scene_ir_prepared(doc, parent_path, &prepared, &opts))
}

#[cfg(test)]
mod wide_dash_tests;

#[cfg(test)]
mod plinegen_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{
        CustomEntityKind, CustomStroke, CustomTextSpan, DecodedCustomEntity,
        DecodedCustomRenderable,
    };

    mod leader_block;

    #[test]
    fn viewport_sheet_fence_is_reported_not_hidden() {
        // A 420x297 sheet viewport, a title block frame around it, notes just outside it, and
        // an XREF inflator ~1e6 away: the sheet drops the inflator, but extents keep it and
        // the exclusion is counted. The caller's boxes are untouched.
        let vp = (10.0, 10.0, 410.0, 287.0);
        let boxes = vec![
            vp,
            (0.0, 0.0, 420.0, 297.0),
            (300.0, 5.0, 415.0, 40.0),
            (430.0, 100.0, 470.0, 110.0),
            (1.0e6, 1.0e6, 1.0e6 + 50.0, 1.0e6 + 20.0),
        ];
        let text = vec![false, false, false, true, false];
        let before = boxes.clone();
        let res = smart_bbox_within_sheet_region(&[vp], &boxes, &text).expect("fenced bbox");
        assert_eq!(boxes, before);
        assert!(res.sheet.2 < 1.0e5 && res.sheet.3 < 1.0e5, "sheet {:?}", res.sheet);
        assert!(res.sheet.2 >= 470.0, "notes beside the viewport stay on the sheet: {:?}", res.sheet);
        assert_eq!(res.extents, (0.0, 0.0, 1.0e6 + 50.0, 1.0e6 + 20.0));
        let unfenced = compute_smart_bbox_with_stats_and_kinds(&boxes[..4], Some(&text[..4])).unwrap();
        assert_eq!(res.outliers_excluded, unfenced.outliers_excluded + 1);
        assert_eq!(res.excluded_outlier_clusters, unfenced.excluded_outlier_clusters + 1);
    }

    #[test]
    fn paper_summary_sheet_bbox_fences_like_the_layout_path() {
        // The multi-layout summary must frame a PaperSpace layout exactly like `--layout X`
        // (`sheet_bounds`): the 1e6-away inflator leaves the sheet, the viewport stays on it.
        use acadrust::entities::Viewport;
        let mut vp = Viewport::with_size(Vector3::new(210.0, 148.5, 0.0), 400.0, 277.0);
        vp.id = 2;
        let vp_ent = EntityType::Viewport(Box::new(vp));
        let ents: Vec<&EntityType> = vec![&vp_ent];
        let boxes = vec![
            (0.0, 0.0, 420.0, 297.0),
            (300.0, 5.0, 415.0, 40.0),
            (430.0, 100.0, 470.0, 110.0),
            (1.0e6, 1.0e6, 1.0e6 + 50.0, 1.0e6 + 20.0),
        ];
        let text = vec![false, false, true, false];
        let viewports: Vec<&Viewport> = match &vp_ent {
            EntityType::Viewport(v) => vec![v.as_ref()],
            _ => unreachable!(),
        };
        assert!(is_renderable_ps_viewport(viewports[0]));
        let want = sheet_bounds(&boxes, &text, &viewports).expect("layout-path sheet");
        assert!(want.2 < 1.0e5 && want.3 < 1.0e5, "fenced sheet {want:?}");
        let got = paper_summary_sheet_bbox(&ents, &boxes, &text).expect("summary sheet");
        let w = crate::geometry_core::BBoxDict::from_bounds(want.0, want.1, want.2, want.3);
        assert_eq!(format!("{got:?}"), format!("{w:?}"));
        // No viewport in the layout: unfenced, exactly the kind-aware smart bbox.
        let none = paper_summary_sheet_bbox(&[], &boxes, &text).expect("unfenced sheet");
        let plain = compute_smart_bbox_unrounded_with_kinds(&boxes, Some(&text)).unwrap();
        let p = crate::geometry_core::BBoxDict::from_bounds(plain.0, plain.1, plain.2, plain.3);
        assert_eq!(format!("{none:?}"), format!("{p:?}"));
        assert!(paper_summary_sheet_bbox(&[], &[], &[]).is_none());
    }

    #[test]
    fn viewport_sheet_fence_is_relative_to_viewport_span_only() {
        // Inch paper: a 10x8 viewport fences at 7.5 in; a note 14 in away leaves the sheet
        // (no absolute 20-unit floor), one 5 in away stays.
        let vp = (0.0, 0.0, 10.0, 8.0);
        let boxes = vec![vp, (15.0, 2.0, 16.0, 3.0), (24.0, 2.0, 25.0, 3.0)];
        let text = vec![false, true, true];
        let res = smart_bbox_within_sheet_region(&[vp], &boxes, &text).unwrap();
        assert_eq!(res.sheet, (0.0, 0.0, 16.0, 8.0));
        assert_eq!(res.extents, (0.0, 0.0, 25.0, 8.0));
        assert_eq!(res.outliers_excluded, 1);
    }

    #[test]
    fn viewport_sheet_fence_degenerate_inputs_stay_unfenced() {
        let boxes = vec![(0.0, 0.0, 10.0, 10.0), (5.0e5, 5.0e5, 5.0e5 + 1.0, 5.0e5 + 1.0)];
        let text = vec![false, false];
        let plain = compute_smart_bbox_with_stats_and_kinds(&boxes, Some(&text)).unwrap();
        let same = |r: Option<SmartBBoxResult>| {
            let r = r.unwrap();
            assert_eq!((r.sheet, r.extents, r.outliers_excluded), (plain.sheet, plain.extents, plain.outliers_excluded));
        };
        // No viewport, a zero-span viewport, a non-finite one, and a fence that keeps nothing.
        same(smart_bbox_within_sheet_region(&[], &boxes, &text));
        same(smart_bbox_within_sheet_region(&[(3.0, 3.0, 3.0, 3.0)], &boxes, &text));
        same(smart_bbox_within_sheet_region(&[(0.0, 0.0, f64::INFINITY, 1.0)], &boxes, &text));
        same(smart_bbox_within_sheet_region(&[(-1.0e8, -1.0e8, -1.0e8 + 1.0, -1.0e8 + 1.0)], &boxes, &text));
        // Every box inside the fence: identical to the unfenced result.
        same(smart_bbox_within_sheet_region(&[(0.0, 0.0, 6.0e5, 6.0e5)], &boxes, &text));
        assert_eq!(smart_bbox_within_sheet_region(&[(0.0, 0.0, 1.0, 1.0)], &[], &[]).map(|r| r.sheet), None);
    }

    #[test]
    fn hatch_limit_tracks_accepted_paths_and_whole_hatch_skips() {
        use acadrust::entities::hatch::{BoundaryEdge, BoundaryPath, BoundaryPathFlags, LineEdge, PolylineEdge};
        use acadrust::entities::Hatch;
        use acadrust::types::Vector2;

        let mut ring = BoundaryPath::with_flags(BoundaryPathFlags::POLYLINE);
        let points = vec![Vector2::new(0., 0.), Vector2::new(3., 0.), Vector2::new(3., 4.)];
        ring.add_edge(BoundaryEdge::Polyline(PolylineEdge::new(points, true)));
        // One line edge: an accepted two-point loop that no filled HATCH can draw.
        let mut segment = BoundaryPath::new();
        segment.add_edge(BoundaryEdge::Line(LineEdge { start: Vector2::new(0., 0.), end: Vector2::new(5., 0.) }));
        let rings = |count: usize| vec![ring.clone(); count];
        let with = |mut paths: Vec<BoundaryPath>, tail: &[&BoundaryPath]| {
            paths.extend(tail.iter().map(|path| (*path).clone()));
            paths
        };
        let degenerate = BoundaryPath::new();
        // (paths, MPOLYGON invalid loops or None for a plain HATCH, POLYDISPLAY, subpixel_cull)
        let render = |paths: Vec<BoundaryPath>, invalid: Option<Vec<BoundaryPath>>, display: &str, cull| {
            let mut doc = CadDocument::new();
            assert!(doc.set_drawing_variable("POLYDISPLAY", display));
            let mut hatch = Hatch::solid();
            hatch.is_mpolygon = invalid.is_some();
            hatch.paths = paths;
            hatch.mpolygon_invalid_loops = invalid.unwrap_or_default();
            let entity = EntityType::Hatch(Box::new(hatch));
            let mut ctx = test_context(&doc);
            ctx.subpixel_cull = cull;
            let walk = || WalkCtx {
                mat: &Mat4::IDENTITY,
                parent_color: ResolvedColor::Aci(7),
                parent_lt: "continuous",
                parent_layer: "0",
                clip_id: None,
                depth: 0,
            };
            ctx.visit_entity(&entity, walk(), &mut Vec::new());
            let drawn = ctx.primitives.len();
            // Visiting the same handle again, as a second INSERT or viewport would, counts it once.
            ctx.visit_entity(&entity, walk(), &mut Vec::new());
            let mut reasons = Vec::new();
            ctx.hatch_limits.append_reason(&mut reasons);
            (drawn, reasons)
        };
        let warning = vec!["hatch_path_limit(1)".to_owned()];
        let clean = |(_, reasons): (usize, Vec<String>)| reasons.is_empty();

        // HATCH boundary budget: 2048 accepted loops stay clean, the 2049th is reported.
        assert!(clean(render(rings(2048), None, "0", false)));
        assert_eq!(render(rings(2049), None, "0", false).1, warning);
        // Zero-extent paths are skipped by the projector anywhere in the list.
        assert!(clean(render(with(rings(2048), &[&degenerate, &degenerate]), None, "0", false)));
        // A two-point loop past the budget would have been discarded anyway: no false positive.
        assert!(clean(render(with(rings(2048), &[&segment, &degenerate, &segment]), None, "0", false)));
        // A drawable ring behind it is a real loss.
        assert_eq!(render(with(rings(2048), &[&segment, &ring]), None, "0", false).1, warning);

        // MPOLYGON invalid loop strokes: 512 stay clean, the 513th is reported unless POLYDISPLAY 1 hides them.
        for display in ["0", "2"] {
            assert!(clean(render(rings(1), Some(rings(512)), display, false)), "{display}");
            assert_eq!(render(rings(1), Some(rings(513)), display, false).1, warning, "{display}");
            // Invalid loops stroke two-point rings, so a segment past the budget is lost.
            let tail = with(rings(512), &[&degenerate, &segment]);
            assert_eq!(render(rings(1), Some(tail), display, false).1, warning, "{display}");
            assert!(clean(render(rings(1), Some(with(rings(512), &[&degenerate])), display, false)), "{display}");
        }
        // POLYDISPLAY 2 strokes one boundary and exactly 512 invalid loops, with no fill.
        assert_eq!(render(rings(1), Some(rings(513)), "2", false), (513, warning.clone()));
        // POLYDISPLAY 1 fills only, so no invalid loop is stroked or lost.
        assert!(clean(render(rings(1), Some(rings(513)), "1", false)));
        // The boundary budget applies to every POLYDISPLAY mode; both limits on one entity count once.
        for display in ["0", "1", "2"] {
            assert_eq!(render(rings(2049), Some(Vec::new()), display, false).1, warning, "{display}");
            assert_eq!(render(rings(2049), Some(rings(513)), display, false).1, warning, "{display}");
        }

        // Large scenes skip the whole HATCH by raw path count, before projection.
        assert!(clean(render(with(rings(2047), &[&degenerate]), None, "0", true)));
        assert_eq!(render(with(rings(2048), &[&degenerate]), None, "0", true), (0, warning.clone()));
        assert_eq!(render(rings(2049), Some(Vec::new()), "1", true), (0, warning));
    }

    #[test]
    fn a_closed_spline_with_open_ends_gets_a_closing_line() {
        let points = [(0., 0.), (4., 6.), (9., 5.), (12., 0.), (15., 3.)].map(|(x, y)| Vector3::new(x, y, 0.));
        let spline = acadrust::entities::Spline::from_control_points(3, points.to_vec());
        let parts = cad_kernel::curves::SplinePlans::new(1 << 20).display_parts(&spline, true, |p| p).unwrap();
        let open = spline_cubics(&parts[0], false).unwrap();
        let closed = spline_cubics(&parts[0], true).unwrap();
        assert_eq!((open.len(), closed.len()), (2, 3));
        assert_eq!(closed[..2], open[..]);
        assert_eq!([closed[2][0], closed[2][3]], [[15., 3.], [0., 0.]]);
    }

    mod leader_head;

    fn test_context(doc: &CadDocument) -> RichBuildCtx<'_> {
        let decode_ctx = crate::decode_ctx::DocDecodeCtx::default_western();
        let text_shx_reg = Arc::clone(&decode_ctx.shx_registry);
        let parent_path = Path::new("test.dxf");
        let layer_states = Arc::new(build_layer_states(doc));
        let sort_index = Arc::new(SortOrderIndex::build(doc));
        let text_styles = Arc::new(build_text_style_map(doc));
        let text_style_fonts = Arc::new(build_text_style_font_map(doc));
        let xref_map = Arc::new(HashMap::new());
        let xclip_index = Arc::new(crate::scene_ir::build_xclip_index(doc));
        RichBuildCtx {
            curves: Default::default(),
            doc,
            decode_ctx,
            parent_path,
            layer_states,
            sort_index,
            text_styles,
            text_style_fonts,
            xref_map,
            underlay_pages: HashMap::new(),
            xclip_index,
            anno_active_scale_name: String::new(),
            lt_by_handle: Arc::new(HashMap::new()),
            linked_mtext_col_widths: Arc::new(HashMap::new()),
            complex_linetypes: Arc::new(HashMap::new()),
            merged_linetypes: HashMap::new(),
            in_xref: false,
            in_underlay_page: false,
            is_paper_space: false,
            shx_reg: None,
            text_shx_reg,
            layout_font: None,
            global_lt_scale: 1.0,
            vp_lt_scale: 1.0,
            vp_frozen_layers: HashSet::new(),
            vp_layer_overrides: HashMap::new(),
            parent_alpha: 255,
            layer_filter: None,
            raster_cache: HashMap::new(),
            proxy_banners: crate::cad_protocol::ProxyBannerRegistry::from_doc(doc),
            px_per_unit: 1.0,
            view_span_world: 1000.0,
            subpixel_cull: false,
            mega_guard: false,
            text_only: false,
            expand_complex_linetypes: false,
            generate_hatch_patterns: false,
            decode_rasters: false,
            include_nonplot: true,
            skip_acis_wireframe: false,
            shaded_3d_handles: None,
            allow_raster_lod: false,
            styles: StyleTable::new(),
            clips: Vec::new(),
            primitives: Vec::new(),
            origins: Default::default(),
            pdf: None,
            in_dimension_graphics: false,
            origin_path: OriginPath::Off,
            sources: Sources::default(),
            trace_path: Vec::new(),
            next_label_group: 0,
            viewport_rendered: false,
            wide_dash_fallbacks: WideDashFallbacks::default(),
            unsupported_count: 0,
            unsupported_kinds: Vec::new(),
            complex_linetype_texts: 0,
            linetype_rep_limits: Default::default(),
            linetype_source: Handle::NULL,
            exploded_fallbacks: 0,
            raster_quads: 0,
            nonrect_vpclips: 0,
            hatch_limits: Default::default(),
            depth_truncated_count: 0,
            cycle_refs_count: 0,
            unresolved_block_refs: 0,
            hidden_layer_entity_count: 0,
            hidden_by_layer: std::collections::BTreeMap::new(),
            hatch_segments_total: 0,
            raster_decoded_bytes: 0,
            block_protos: Default::default(),
        }
    }

    /// A 2 by 1 image: an opaque red pixel and a half-transparent blue one.
    fn two_pixels() -> raster_vpclip::DecodedRasterImage {
        raster_vpclip::DecodedRasterImage {
            width: 2,
            height: 1,
            rgba_premul: vec![255, 0, 0, 255, 0, 0, 128, 128],
            raw_jpeg: None,
            source_path: PathBuf::from("pdf-image:2x1:ab"),
        }
    }

    fn write_two_pixels_png(dir: &Path) -> PathBuf {
        let path = dir.join("two.png");
        image::RgbaImage::from_raw(2, 1, vec![255, 0, 0, 255, 0, 0, 255, 128])
            .unwrap()
            .save(&path)
            .unwrap();
        path
    }

    #[test]
    fn a_raster_file_is_decoded_once_and_its_bytes_counted_once() {
        let dir = tempfile::tempdir().unwrap();
        let png = write_two_pixels_png(dir.path());
        let doc = CadDocument::new();
        let mut ctx = test_context(&doc);
        let first = ctx.decoded_raster(&png).expect("decoded");
        assert_eq!((first.width, first.height, first.held_bytes()), (2, 1, 8));
        assert_eq!(ctx.raster_decoded_bytes, 8);
        let again = ctx.decoded_raster(&png).expect("cached");
        assert!(Arc::ptr_eq(&first, &again));
        assert_eq!(ctx.raster_decoded_bytes, 8);
    }

    #[test]
    fn a_raster_file_is_still_read_one_byte_below_the_budget_but_not_at_it() {
        let dir = tempfile::tempdir().unwrap();
        let png = write_two_pixels_png(dir.path());
        let doc = CadDocument::new();

        let mut below = test_context(&doc);
        below.raster_decoded_bytes = MAX_TOTAL_RASTER_DECODED_BYTES - 1;
        assert!(below.decoded_raster(&png).is_some());
        assert_eq!(below.raster_decoded_bytes, MAX_TOTAL_RASTER_DECODED_BYTES + 7);

        let mut spent = test_context(&doc);
        spent.raster_decoded_bytes = MAX_TOTAL_RASTER_DECODED_BYTES;
        let kept = Arc::new(two_pixels());
        spent.raster_cache.insert(PathBuf::from("kept.png"), Some(Arc::clone(&kept)));
        assert!(spent.decoded_raster(&png).is_none());
        assert!(matches!(spent.raster_cache.get(&png), Some(None)));
        assert_eq!(spent.raster_decoded_bytes, MAX_TOTAL_RASTER_DECODED_BYTES);
        let served = spent.decoded_raster(Path::new("kept.png")).expect("already decoded");
        assert!(Arc::ptr_eq(&served, &kept));
    }

    #[test]
    fn a_raster_file_that_cannot_be_read_is_remembered_as_missing() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("missing.png");
        let broken = dir.path().join("broken.png");
        std::fs::write(&broken, b"not an image").unwrap();
        let doc = CadDocument::new();
        let mut ctx = test_context(&doc);
        for path in [&missing, &broken] {
            assert!(ctx.decoded_raster(path).is_none());
            assert!(matches!(ctx.raster_cache.get(path), Some(None)));
        }
        assert_eq!(ctx.raster_decoded_bytes, 0);
    }

    #[test]
    fn the_image_of_a_pdf_page_is_drawn_from_memory_at_its_place() {
        let doc = CadDocument::new();
        let mut ctx = test_context(&doc);
        ctx.decode_rasters = true;
        ctx.in_underlay_page = true;
        let page = Arc::new(two_pixels());
        ctx.raster_cache.insert(page.source_path.clone(), Some(Arc::clone(&page)));
        let style = ctx.intern_fixed_style("0", [0, 0, 0]);
        let img = acadrust::entities::RasterImage::new(
            "pdf-image:2x1:ab",
            Vector3::new(10.0, 20.0, 0.0),
            2.0,
            1.0,
        );
        let mat = SceneMat2D::from_array([3.0, 0.0, 0.0, 3.0, 1.0, 2.0]);
        ctx.emit_raster_image_or_placeholder(&img, mat, 255, "0", style, Some(4));
        assert_eq!((ctx.raster_quads, ctx.unsupported_count), (1, 0));
        let [RichPrimitive::RasterQuad(quad)] = ctx.primitives.as_slice() else {
            panic!("one raster quad expected");
        };
        assert!(Arc::ptr_eq(&quad.decoded, &page));
        assert_eq!(quad.spec.resolved_path, page.source_path);
        assert_eq!(quad.spec.pixel_size, [2, 1]);
        assert_eq!(quad.spec.origin, [31.0, 62.0]);
        assert_eq!(quad.clip_id, Some(4));
        assert_eq!(ctx.raster_decoded_bytes, 0);
    }

    #[test]
    fn an_image_that_names_no_page_in_memory_gets_the_placeholder() {
        let doc = CadDocument::new();
        let identity = SceneMat2D::identity();
        let img = |name: &str| {
            acadrust::entities::RasterImage::new(name, Vector3::new(0.0, 0.0, 0.0), 2.0, 1.0)
        };

        // Decoding is on, but no page in memory has this name and no file has it either.
        let mut unknown = test_context(&doc);
        unknown.decode_rasters = true;
        unknown.raster_cache.insert(PathBuf::from("pdf-image:2x1:ab"), Some(Arc::new(two_pixels())));
        let style = unknown.intern_fixed_style("0", [0, 0, 0]);
        unknown.emit_raster_image_or_placeholder(&img("pdf-image:2x1:cd"), identity, 255, "0", style, None);
        assert_eq!((unknown.raster_quads, unknown.unsupported_count), (0, 1));
        assert!(!unknown.primitives.iter().any(|p| matches!(p, RichPrimitive::RasterQuad(_))));

        // A host drawing outside an underlay page must never resolve `pdf-image:...` from memory.
        let mut host = test_context(&doc);
        host.decode_rasters = true;
        host.raster_cache.insert(PathBuf::from("pdf-image:2x1:ab"), Some(Arc::new(two_pixels())));
        let style = host.intern_fixed_style("0", [0, 0, 0]);
        host.emit_raster_image_or_placeholder(&img("pdf-image:2x1:ab"), identity, 255, "0", style, None);
        assert_eq!((host.raster_quads, host.unsupported_count), (0, 1));
        assert!(!host.primitives.iter().any(|p| matches!(p, RichPrimitive::RasterQuad(_))));

        // The page is in memory, but decoding is off.
        let mut off = test_context(&doc);
        off.raster_cache.insert(PathBuf::from("pdf-image:2x1:ab"), Some(Arc::new(two_pixels())));
        let style = off.intern_fixed_style("0", [0, 0, 0]);
        off.emit_raster_image_or_placeholder(&img("pdf-image:2x1:ab"), identity, 255, "0", style, None);
        assert_eq!((off.raster_quads, off.unsupported_count), (0, 1));
        assert!(!off.primitives.iter().any(|p| matches!(p, RichPrimitive::RasterQuad(_))));
    }

    mod proxy_labels;
    mod attdef_labels;

    #[test]
    fn attribute_definition_and_instance_share_placement_and_keep_visibility() {
        let doc = CadDocument::new();
        let mut ctx = test_context(&doc);
        let transform = Mat4::translation(100.0, 200.0, 0.0).mul(&Mat4::scale(-2.0, 3.0, 1.0));
        let walk = WalkCtx {
            mat: &transform,
            parent_color: ResolvedColor::Aci(7),
            parent_lt: "continuous",
            parent_layer: "0",
            clip_id: Some(3),
            depth: 1,
        };
        let mut def = acadrust::entities::AttributeDefinition::constant("TAG", "DEFAULT");
        def.insertion_point = Vector3::new(1.0, 2.0, 0.0);
        def.alignment_point = Vector3::new(30.0, 40.0, 0.0);
        def.set_alignment(AttHAlign::Right, AttVAlign::Top);
        let mut att = AttributeEntity::from_definition(&def, Some("VALUE".into()));
        let mut stack = Vec::new();
        ctx.visit_entity(&EntityType::AttributeDefinition(Box::new(def)), walk, &mut stack);
        ctx.visit_entity(&EntityType::AttributeEntity(Box::new(att.clone())), walk, &mut stack);
        att.alignment_point = Vector3::ZERO;
        ctx.visit_entity(&EntityType::AttributeEntity(Box::new(att.clone())), walk, &mut stack);
        att.flags.invisible = true;
        ctx.visit_entity(&EntityType::AttributeEntity(Box::new(att)), walk, &mut stack);
        assert_eq!(ctx.primitives.len(), 3);
        let labels: Vec<_> = ctx.primitives.iter().filter_map(|primitive| {
            if let RichPrimitive::PositionedText(label) = primitive {
                assert_eq!((label.align_x, label.align_y), (1.0, 1.0));
                assert_eq!(label.clip_id, Some(3));
                Some((label.etype, label.text.as_str(), label.anchor_world))
            } else {
                None
            }
        }).collect();
        // An explicit origin alignment point is still the anchor of a justified ATTRIB (#1233).
        assert_eq!(labels, [
            ("ATTDEF", "DEFAULT", [40.0, 320.0]),
            ("ATTRIB", "VALUE", [40.0, 320.0]),
            ("ATTRIB", "VALUE", [100.0, 200.0]),
        ]);
    }

    #[test]
    fn attributes_draw_at_the_query_anchor_when_aligned_to_the_origin_1233() {
        let doc = CadDocument::new();
        let walk = WalkCtx {
            mat: &Mat4::translation(100.0, 50.0, 0.0),
            parent_color: ResolvedColor::Aci(7),
            parent_lt: "continuous",
            parent_layer: "0",
            clip_id: None,
            depth: 0,
        };
        let (ins, origin) = (Vector3::new(-1000.0, 0.0, 0.0), Vector3::ZERO);
        for (h, v, want_x) in [
            (AttHAlign::Center, AttVAlign::Baseline, 100.0),
            (AttHAlign::Right, AttVAlign::Baseline, 100.0),
            (AttHAlign::Middle, AttVAlign::Middle, 100.0),
            (AttHAlign::Left, AttVAlign::Top, 100.0),
            (AttHAlign::Left, AttVAlign::Baseline, -900.0),
        ] {
            let mut att = AttributeEntity::default();
            att.value = "HHH".into();
            att.height = 10.0;
            att.width_factor = 1.0;
            att.horizontal_alignment = h;
            att.vertical_alignment = v;
            att.insertion_point = ins;
            att.alignment_point = origin;
            let (qx, qy) = crate::geometry_core::attrib_anchor_xy(&att);
            let mut def = acadrust::entities::AttributeDefinition::new("TAG".into(), "TAG".into(), "HHH".into());
            def.height = 10.0;
            def.width_factor = 1.0;
            def.horizontal_alignment = h;
            def.vertical_alignment = v;
            def.insertion_point = ins;
            def.alignment_point = origin;
            let mut ctx = test_context(&doc);
            let mut stack = Vec::new();
            ctx.visit_entity(&EntityType::AttributeEntity(Box::new(att)), walk, &mut stack);
            ctx.visit_entity(&EntityType::AttributeDefinition(Box::new(def)), walk, &mut stack);
            let anchors: Vec<_> = ctx.primitives.iter().filter_map(|p| match p {
                RichPrimitive::PositionedText(l) => Some((l.etype, l.anchor_world)),
                _ => None,
            }).collect();
            assert_eq!(anchors, [("ATTRIB", [want_x, 50.0]), ("ATTDEF", [want_x, 50.0])], "{h:?}/{v:?}");
            assert_eq!([qx + 100.0, qy + 50.0], [want_x, 50.0], "{h:?}/{v:?}: render == query");
        }
    }

    #[test]
    fn aligned_and_fit_attribs_draw_like_text_from_the_insertion_point_1165() {
        let doc = CadDocument::new();
        let walk = WalkCtx {
            mat: &Mat4::IDENTITY,
            parent_color: ResolvedColor::Aci(7),
            parent_lt: "continuous",
            parent_layer: "0",
            clip_id: None,
            depth: 0,
        };
        let (p0, p1) = (Vector3::new(0.0, 0.0, 0.0), Vector3::new(100.0, 0.0, 0.0));
        for ((h, th), nz) in [
            (AttHAlign::Fit, TextHorizontalAlignment::Fit),
            (AttHAlign::Aligned, TextHorizontalAlignment::Aligned),
        ]
        .into_iter()
        .flat_map(|pair| [(pair, 1.0), (pair, -1.0)])
        {
            let normal = Vector3::new(0.0, 0.0, nz);
            let mut ctx = test_context(&doc);
            let mut att = AttributeEntity::default();
            att.value = "ABC".into();
            att.height = 2.5;
            att.width_factor = 1.0;
            att.horizontal_alignment = h;
            att.insertion_point = p0;
            att.alignment_point = p1;
            att.normal = normal;
            let mut t = acadrust::entities::Text::new();
            t.value = "ABC".into();
            t.height = 2.5;
            t.width_factor = 1.0;
            t.horizontal_alignment = th;
            t.insertion_point = p0;
            t.alignment_point = Some(p1);
            t.normal = normal;
            let mut stack = Vec::new();
            ctx.visit_entity(&EntityType::AttributeEntity(Box::new(att)), walk, &mut stack);
            ctx.visit_entity(&EntityType::Text(Box::new(t)), walk, &mut stack);
            let drawn: Vec<_> = ctx.primitives.iter().filter_map(|p| match p {
                RichPrimitive::PositionedText(l) => {
                    Some((l.anchor_world, l.align_x, l.width_factor, l.height_world, l.rotation_rad))
                }
                _ => None,
            }).collect();
            assert_eq!(drawn.len(), 2);
            assert_eq!(drawn[0], drawn[1], "nz={nz}: ATTRIB must draw like TEXT");
            // A mirrored OCS reverses the readable baseline, so the start becomes the right end.
            let want_align_x = if nz > 0.0 { 0.0 } else { 1.0 };
            assert_eq!(drawn[0].0[0].abs() + drawn[0].0[1].abs(), 0.0, "nz={nz}: anchor at p0");
            assert_eq!(drawn[0].1, want_align_x, "nz={nz}");
            // The three short glyphs are stretched over the 100-unit baseline.
            assert!(drawn[0].2 > 1.0 || drawn[0].3 > 2.5);
        }
    }

    #[test]
    fn dimension_chain_180_deg_text_emits_upright() {
        let doc = CadDocument::new();
        let mut ctx = test_context(&doc);
        let dec = DecodedCustomEntity {
            handle: "2B".to_string(),
            dxf_class: "TCH_DIMENSION2".to_string(),
            kind: CustomEntityKind::Dimension,
            layer: "0".to_string(),
            has_proxy_graphics: false,
            decoded_from: "test",
            experimental_heuristic: false,
            start: Some([0.0, 0.0]),
            end: None,
            center: None,
            width: None,
            height: Some(300.0),
            thickness: None,
            rotation_deg: None,
            label: None,
            properties: Default::default(),
            text_items: Vec::new(),
            points: Vec::new(),
            direction_rad: Some(std::f64::consts::PI),
            dimline_offset: Some(300.0),
            measurements: vec![1200.0],
            measurement_labels: Vec::new(),
            object_scale: None,
            object_scale_source: None,
            dimline_offset_unavailable_reason: None,
            detail_polylines: Vec::new(),
            extra_texts: Vec::new(),
            dimension_run_unavailable_reason: None,
        };
        let custom_ctx = CustomEmitCtx {
            mat: SceneMat2D::identity(),
            style_id: StyleId(0),
            clip_id: None,
            skip_strokes: false,
            skip_texts: false,
        };
        let chain = dec.dimension_chain().expect("dimension chain");
        let (strokes_ok, texts_ok) = ctx.emit_custom_dim_chain(&dec, &chain, &custom_ctx);
        assert!(strokes_ok && texts_ok);

        let renderable = DecodedCustomRenderable {
            strokes: vec![CustomStroke {
                points: vec![[0.0, -300.0], [-1200.0, -300.0]],
                closed: false,
                width_mul: 1.0,
                constant_width_world: 0.0,
                force_solid: false,
            }],
            texts: vec![CustomTextSpan {
                text: "1200".to_string(),
                anchor: [-600.0, -300.0],
                height: 300.0,
                rotation_rad: std::f64::consts::PI,
                align_x: 0.5,
                align_y: -0.2,
                wrap_width: None,
                box_height: None,
                line_step: None,
                width_factor: None,
            }],
        };
        let (r_strokes, r_texts) = ctx.emit_renderable_tarch(&dec, renderable, &custom_ctx);
        assert!(r_strokes && r_texts);

        let text_rots: Vec<f64> = ctx
            .primitives
            .iter()
            .filter_map(|p| match p {
                RichPrimitive::PositionedText(t) => Some(t.rotation_rad),
                _ => None,
            })
            .collect();
        assert_eq!(text_rots.len(), 2);
        for rot in text_rots {
            assert!(rot.abs() < 1e-12, "expected upright rotation 0.0, got {rot}");
        }
    }

    #[test]
    fn layout_custom_text_span_wraps_font_metrics_ascii_words_and_box_height() {
        use crate::protocol::CustomTextSpan;
        let full = "绿色建筑设计专篇长文本测试换行内容必须控制在列宽内部";
        let span = CustomTextSpan {
            text: full.to_string(),
            anchor: [50.0, 960.0],
            height: 10.0,
            rotation_rad: 0.0,
            align_x: 0.5,
            align_y: 0.5,
            wrap_width: Some(90.0),
            box_height: Some(80.0),
            line_step: None,
            width_factor: None,
        };
        // With width_factor=0.85, 90 / (10 * 0.85) = 10.58 => 10 CJK chars/line => 10+10+6 = 3 lines.
        let (lines, [bx, _by], ax, step) =
            layout_custom_text_span(None, &span, ([50.0, 960.0], 1.0, 10.0), full);
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[0].chars().count(), 10);
        assert_eq!(lines[1].chars().count(), 10);
        assert_eq!(lines[2].chars().count(), 6);
        assert_eq!(ax, 0.0);
        assert!((bx - 5.0).abs() < 1e-6);
        assert!((step - 13.5).abs() < 1e-6);

        // Tight box_height compresses line pitch smoothly down toward 1.0 * height.
        let mut tight = span.clone();
        tight.box_height = Some(30.0);
        let (_, _, _, tight_step) =
            layout_custom_text_span(None, &tight, ([50.0, 960.0], 1.0, 10.0), full);
        assert!((tight_step - 10.0).abs() < 1e-6);

        // ASCII word boundary stays intact when moving token to next line fits.
        let ascii = "GB55015-2021 DB37/5155";
        let wlines = crate::rich_ir::text_layout::wrap_lines_with_font(None, ascii, 8.0, 0.85);
        assert_eq!(wlines, vec!["GB55015-2021", "DB37/5155"]);

        // Single-line cell keeps original centered anchor and align_x.
        let short = CustomTextSpan {
            text: "短文本".to_string(),
            wrap_width: Some(90.0),
            ..span.clone()
        };
        let (slines, spt, sax, _) =
            layout_custom_text_span(None, &short, ([50.0, 900.0], 1.0, 10.0), "短文本");
        assert_eq!(slines, vec!["短文本"]);
        assert_eq!(spt, [50.0, 900.0]);
        assert_eq!(sax, 0.5);

        // Top-left TCH_MTEXT keeps top anchor pinned and honors explicit line_step + width_factor.
        let mtext = CustomTextSpan {
            text: full.to_string(),
            anchor: [10.0, 200.0],
            height: 10.0,
            rotation_rad: 0.0,
            align_x: 0.0,
            align_y: 1.0,
            wrap_width: Some(90.0),
            box_height: None,
            line_step: Some(15.5),
            width_factor: Some(0.7),
        };
        let (mlines, mpt, max, mstep) =
            layout_custom_text_span(None, &mtext, ([10.0, 200.0], 1.0, 10.0), full);
        assert_eq!(mlines.len(), 3);
        assert_eq!(mlines[0].chars().count(), 12); // 90 / (10 * 0.7) = 12.85 => 12 CJK chars/line
        assert_eq!(mpt, [10.0, 200.0]);
        assert_eq!(max, 0.0);
        assert!((mstep - 15.5).abs() < 1e-6);
    }

    /// Outline of a 40 long polyline, `widths` at its ends, inside blocks placed one in the
    /// other: `(scale_x, scale_y, rotation in degrees)`, the outermost last. Also the corners
    /// that the same placements give the outline.
    fn wide_line_in_blocks(widths: [f64; 2], places: &[(f64, f64, f64)], px: f64) -> (Vec<Vec<[f64; 2]>>, Vec<[f64; 2]>) {
        use acadrust::entities::Insert;
        use acadrust::tables::BlockRecord;
        use acadrust::types::Vector2;

        let mut doc = CadDocument::new();
        let mut lp = LwPolyline::from_points([(0.0, 0.0), (40.0, 0.0)].map(|(x, y)| Vector2::new(x, y)).to_vec());
        (lp.vertices[0].start_width, lp.vertices[0].end_width) = (widths[0], widths[1]);
        let mut corners = [(0.0, 0.5), (0.0, -0.5), (40.0, -0.5), (40.0, 0.5)]
            .map(|(x, side)| [x, side * widths[usize::from(x > 0.0)]]);
        let mut inner = EntityType::LwPolyline(lp);
        for (i, &(sx, sy, deg)) in places.iter().enumerate() {
            let mut block = BlockRecord::new(format!("B{i}"));
            block.handle = doc.allocate_handle();
            inner.common_mut().owner_handle = block.handle;
            doc.block_records.add(block).unwrap();
            doc.add_entity(inner).unwrap();
            let mut ins = Insert::new(format!("B{i}"), Vector3::new(5.0, 7.0, 0.0));
            ins.set_x_scale(sx);
            ins.set_y_scale(sy);
            ins.rotation = deg.to_radians();
            inner = EntityType::Insert(Box::new(ins));
            let (sin, cos) = deg.to_radians().sin_cos();
            corners = corners.map(|[x, y]| {
                let (x, y) = (x * sx, y * sy);
                [5.0 + x * cos - y * sin, 7.0 + x * sin + y * cos]
            });
        }
        doc.add_entity(inner).unwrap();
        let path = Path::new("wide.dxf");
        let prepared = PreparedLayout::prepare(&doc, path, "Model", false, true).unwrap();
        let opts = RichBuildOptions { px_per_unit: px, ..RichBuildOptions::default() };
        let ir = build_rich_scene_ir_prepared(&doc, path, &prepared, &opts);
        let outline = |p: &RichPrimitive| match p {
            RichPrimitive::FilledContours { contours, .. } => Some(contours.clone()),
            _ => None,
        };
        (ir.primitives.iter().find_map(outline).unwrap_or_default(), corners.to_vec())
    }

    #[test]
    fn the_width_of_a_polyline_is_scaled_like_the_rest_of_its_block() {
        let area = |ring: &[[f64; 2]]| {
            let next = ring.iter().cycle().skip(1);
            ring.iter().zip(next).map(|(p, q)| p[0] * q[1] - q[0] * p[1]).sum::<f64>().abs() / 2.0
        };
        let cases: [(&str, [f64; 2], &[(f64, f64, f64)]); 9] = [
            ("even", [10.0, 10.0], &[(2.0, 2.0, 0.0)]),
            ("longer", [10.0, 10.0], &[(2.0, 1.0, 0.0)]),
            ("wider", [10.0, 10.0], &[(1.0, 2.0, 0.0)]),
            ("turned", [10.0, 10.0], &[(3.0, 1.0, 90.0)]),
            ("mirrored", [10.0, 10.0], &[(-2.0, 1.0, 30.0)]),
            ("nested", [10.0, 10.0], &[(1.0, 1.0, 90.0), (2.0, 1.0, 0.0)]),
            ("sheared", [10.0, 10.0], &[(1.0, 1.0, 45.0), (2.0, 1.0, 20.0)]),
            ("tapered", [10.0, 4.0], &[(1.0, 3.0, 0.0)]),
            // An arrowhead, 5 pixels wide on the sheet.
            ("small arrow", [10.0, 0.0], &[(0.05, 0.05, 0.0)]),
        ];
        for (name, widths, places) in cases {
            let (outline, corners) = wide_line_in_blocks(widths, places, 10.0);
            assert_eq!(outline.len(), 1, "{name}: {outline:?}");
            let (drawn, wanted) = (area(&outline[0]), area(&corners));
            assert!((drawn - wanted).abs() < 1e-4 * wanted, "{name}: area {drawn}, not {wanted}");
            for c in &corners {
                let near = outline[0].iter().any(|p| (p[0] - c[0]).hypot(p[1] - c[1]) < 1e-3);
                assert!(near, "{name}: no corner at {c:?} in {outline:?}");
            }
        }
        // Seen edge-on, the block has no width to outline.
        assert_eq!(uneven_stretch(&Mat4::scale(1.0, 0.0, 1.0)), None);
        assert_eq!(uneven_stretch(&Mat4::scale(1.0, 4.0, 1.0)), Some(4.0));
    }

    #[test]
    fn nested_insert_depth1_cull_and_subpixel_point_protection() {
        use acadrust::entities::{Insert, Line, Point};
        use acadrust::tables::BlockRecord;
        use acadrust::types::Vector3;

        let mut doc = CadDocument::new();

        // Inner block containing geometry far outside cull_bbox at (1000, 1000) and geometry near origin.
        let mut inner_br = BlockRecord::new("INNER_SUB");
        let inner_h = doc.allocate_handle();
        inner_br.handle = inner_h;
        doc.block_records.add(inner_br).unwrap();
        let mut far_line = Line::from_coords(1000.0, 1000.0, 0.0, 1050.0, 1050.0, 0.0);
        far_line.common.owner_handle = inner_h;
        doc.add_entity(EntityType::Line(far_line)).unwrap();

        // Nested sub-block holding a POINT (must NOT be subpixel-culled despite 0 world width!)
        let mut pt_br = BlockRecord::new("PT_SUB");
        let pt_h = doc.allocate_handle();
        pt_br.handle = pt_h;
        doc.block_records.add(pt_br).unwrap();
        let mut pt = Point::default();
        pt.location = Vector3::new(10.0, 10.0, 0.0);
        pt.common.owner_handle = pt_h;
        doc.add_entity(EntityType::Point(pt)).unwrap();

        // Outer block combining a near line + far depth>=1 INNER_SUB insert + depth>=1 PT_SUB insert
        let mut outer_br = BlockRecord::new("OUTER_WRAP");
        let outer_h = doc.allocate_handle();
        outer_br.handle = outer_h;
        doc.block_records.add(outer_br).unwrap();

        let mut near_line = Line::from_coords(0.0, 0.0, 0.0, 50.0, 50.0, 0.0);
        near_line.common.owner_handle = outer_h;
        doc.add_entity(EntityType::Line(near_line)).unwrap();

        let mut sub_far = Insert::new("INNER_SUB", Vector3::new(0.0, 0.0, 0.0));
        sub_far.common.owner_handle = outer_h;
        doc.add_entity(EntityType::Insert(Box::new(sub_far))).unwrap();

        let mut sub_pt = Insert::new("PT_SUB", Vector3::new(0.0, 0.0, 0.0));
        sub_pt.common.owner_handle = outer_h;
        doc.add_entity(EntityType::Insert(Box::new(sub_pt))).unwrap();

        doc.add_entity(EntityType::Insert(Box::new(Insert::new(
            "OUTER_WRAP",
            Vector3::new(0.0, 0.0, 0.0),
        ))))
        .unwrap();

        // 1. Crop bbox covering only [0..100, 0..100]: OUTER_WRAP intersects at depth 0,
        //    but INNER_SUB at depth 1 ([1000..1050]) MUST be skipped!
        let prepared = PreparedLayout::prepare(&doc, Path::new("nested.dxf"), "Model", false, true)
            .expect("prepare");
        let crop_opts = RichBuildOptions {
            cull_bbox: Some([0.0, 0.0, 100.0, 100.0]),
            ..RichBuildOptions::default()
        };
        let ir = build_rich_scene_ir_prepared(&doc, Path::new("nested.dxf"), &prepared, &crop_opts);
        let stroke_count = ir
            .primitives
            .iter()
            .filter(|p| matches!(p, RichPrimitive::StrokePolyline { .. }))
            .count();
        let point_count = ir
            .primitives
            .iter()
            .filter(|p| matches!(p, RichPrimitive::PointMarker { .. }))
            .count();
        assert_eq!(stroke_count, 1, "far depth=1 sub-insert line must be culled");
        assert_eq!(point_count, 1, "in-bounds nested POINT must be preserved");

        // 2. ModelSpace leaf inside nested INSERT outside cull_bbox must NOT emit SpatialCulled skip,
        //    while nested far INSERT (INNER_SUB) is still culled (preserving test_nested_array_skip_reasons).
        let mut far_leaf_doc = CadDocument::new();
        let mut fbr = BlockRecord::new("XCLIP_SUB");
        let fbh = far_leaf_doc.allocate_handle();
        fbr.handle = fbh;
        far_leaf_doc.block_records.add(fbr).unwrap();
        let mut in_ln = Line::from_coords(0.0, 0.0, 0.0, 10.0, 10.0, 0.0);
        in_ln.common.owner_handle = fbh;
        far_leaf_doc.add_entity(EntityType::Line(in_ln)).unwrap();
        let mut out_ln = Line::from_coords(200.0, 1.0, 0.0, 210.0, 1.0, 0.0);
        out_ln.common.owner_handle = fbh;
        far_leaf_doc.add_entity(EntityType::Line(out_ln)).unwrap();
        far_leaf_doc
            .add_entity(EntityType::Insert(Box::new(Insert::new(
                "XCLIP_SUB",
                Vector3::new(0.0, 0.0, 0.0),
            ))))
            .unwrap();
        let fprep = PreparedLayout::prepare(&far_leaf_doc, Path::new("leaf.dxf"), "Model", false, true)
            .expect("leaf prep");
        let fir = build_rich_scene_ir_prepared(
            &far_leaf_doc,
            Path::new("leaf.dxf"),
            &fprep,
            &crop_opts,
        );
        let leaf_strokes = fir
            .primitives
            .iter()
            .filter(|p| matches!(p, RichPrimitive::StrokePolyline { .. }))
            .count();
        assert_eq!(leaf_strokes, 2, "ModelSpace nested leaf must not be SpatialCulled at depth>=1");

        // 3. Point protection under aggressive subpixel culling (`px_per_unit = 0.001`)
        let sc = prepared.spatial_cache(&doc);
        assert!(
            !sc.bbox_index.entity_subpixel_safe(&EntityType::Insert(Box::new(Insert::new(
                "OUTER_WRAP",
                Vector3::new(0.0, 0.0, 0.0),
            )))),
            "block containing a nested POINT must not be marked subpixel_safe"
        );
    }

    #[test]
    fn prepared_cache_keys_on_the_render_shx_dir() {
        let mut doc = CadDocument::new();
        let line = acadrust::entities::Line::from_coords(0.0, 0.0, 0.0, 10.0, 5.0, 0.0);
        doc.add_entity(EntityType::Line(line)).unwrap();
        let doc = Arc::new(doc);
        let path = Path::new("prepared_cache_shx_key.dxf");
        let prepare = |shx_dir: Option<&str>| {
            let frame = RenderFrame { auto_rotate: false, need_bbox: true, shx_dir };
            PreparedLayout::prepare_render_cached(&doc, path, "Model", frame).expect("prepare")
        };
        let fonts = prepare(Some("shx_key_fonts"));
        // A zoom or crop with the same directory reuses the entry, however the path is spelled.
        assert!(Arc::ptr_eq(&fonts.spatial_cache, &prepare(Some("shx_key_fonts")).spatial_cache));
        assert!(Arc::ptr_eq(&fonts.spatial_cache, &prepare(Some("shx_key_fonts/")).spatial_cache));
        // Another directory, or none, measures text with other fonts and gets its own entry.
        let other = prepare(Some("shx_key_other"));
        assert!(!Arc::ptr_eq(&fonts.spatial_cache, &other.spatial_cache));
        let plain = prepare(None);
        assert!(!Arc::ptr_eq(&fonts.spatial_cache, &plain.spatial_cache));
        // A blank directory is no directory, as in the text context it builds.
        assert!(Arc::ptr_eq(&plain.spatial_cache, &prepare(Some("  ")).spatial_cache));
        assert!(Arc::ptr_eq(
            &plain.spatial_cache,
            &PreparedLayout::prepare_cached(&doc, path, "Model", false, true).unwrap().spatial_cache,
        ));
        // Clearing the SHX registry cache invalidates prepared layouts without retaining the old registry.
        cad_shx::clear_shx_registry_cache();
        let refreshed = prepare(None);
        assert!(!Arc::ptr_eq(&plain.spatial_cache, &refreshed.spatial_cache));
    }

    #[test]
    fn screen_lod_decimation_hlod_proxy_and_block_proto_instancing() {
        use acadrust::entities::{Insert, Line};
        use acadrust::tables::{BlockRecord, Layer};
        use acadrust::types::Vector3;

        // 1. geo::Simplify Ramer-Douglas-Peucker screen error decimation (<= 0.25px budget)
        let dense_collinear: Vec<[f64; 2]> = (0..200)
            .map(|i| [i as f64, (i as f64 * 0.37).sin() * 0.05])
            .collect();
        let decimated = simplify_polyline_for_screen(dense_collinear, false, 1.0);
        assert!(decimated.len() <= 4, "expected dense collinear chain collapse, got {}", decimated.len());

        // 2. Block prototype instancing (with Layer "0" + ByBlock + non-zero base point) AND
        //    sub-block HLOD proxy (<= 3px) parity check
        let mut doc = CadDocument::new();
        let mut ly = Layer::new("A-SYM");
        ly.color = Color::from_index(3);
        doc.layers.add(ly).unwrap();

        let mut br = BlockRecord::new("WIDGET_20");
        br.base_point = Vector3::new(10.0, 10.0, 0.0);
        let bh = doc.allocate_handle();
        br.handle = bh;
        doc.block_records.add(br).unwrap();
        for i in 0..20 {
            let y = 10.0 + (i as f64) * 0.5;
            let mut ln = Line::from_coords(10.0, y, 0.0, 20.0, y, 0.0);
            ln.common.owner_handle = bh;
            ln.common.layer = "0".into();
            ln.common.color = Color::ByBlock;
            doc.add_entity(EntityType::Line(ln)).unwrap();
        }
        for k in 0..3 {
            let mut ins = Insert::new("WIDGET_20", Vector3::new((k as f64) * 100.0, 0.0, 0.0));
            ins.common.layer = "A-SYM".into();
            ins.common.color = Color::from_index(1);
            doc.add_entity(EntityType::Insert(Box::new(ins))).unwrap();
        }

        let arc_doc = Arc::new(doc);
        let prep1 = PreparedLayout::prepare_cached(
            &arc_doc,
            Path::new("proto_lod.dxf"),
            "Model",
            false,
            true,
        )
        .expect("prepare_cached cold");
        let prep2 = PreparedLayout::prepare_cached(
            &arc_doc,
            Path::new("proto_lod.dxf"),
            "Model",
            false,
            true,
        )
        .expect("prepare_cached hot");
        assert!(Arc::ptr_eq(&prep1.spatial_cache, &prep2.spatial_cache));

        // Prototype instancing must emit exact 3 * 20 = 60 lines cleanly.
        let ir_full = build_rich_scene_ir_prepared_with_font(
            &arc_doc,
            Path::new("proto_lod.dxf"),
            &prep2,
            &RichBuildOptions {
                px_per_unit: 10.0,
                allow_raster_lod: true,
                ..RichBuildOptions::default()
            },
            None,
        );
        assert_eq!(ir_full.primitives.len(), 60);
        if let RichPrimitive::StrokePolyline { pts, .. } = &ir_full.primitives[0] {
            // Base point (10,10) subtracted cleanly -> starts at (0,0)..(10,0)
            assert!((pts[0][0] - 0.0).abs() < 1e-9 && (pts[1][0] - 10.0).abs() < 1e-9);
        } else {
            panic!("expected StrokePolyline from proto");
        }

        // 3. End-to-end HLOD + RTree crop verification on >60k entities (`subpixel_cull` active):
        //    60,010 offscreen lines + 1 WIDGET_20 inside cull_bbox [0..10, 0..10] at 0.2 px/unit (2.0px <= 3.0px)
        let mut hlod_doc = CadDocument::new();
        let mut hbr = BlockRecord::new("WIDGET_20");
        let hbh = hlod_doc.allocate_handle();
        hbr.handle = hbh;
        hlod_doc.block_records.add(hbr).unwrap();
        for i in 0..20 {
            let y = (i as f64) * 0.5;
            let mut ln = Line::from_coords(0.0, y, 0.0, 10.0, y, 0.0);
            ln.common.owner_handle = hbh;
            hlod_doc.add_entity(EntityType::Line(ln)).unwrap();
        }
        hlod_doc
            .add_entity(EntityType::Insert(Box::new(Insert::new(
                "WIDGET_20",
                Vector3::new(0.0, 0.0, 0.0),
            ))))
            .unwrap();
        for _ in 0..60_010 {
            hlod_doc
                .add_entity(EntityType::Line(Line::from_coords(
                    5000.0, 5000.0, 0.0, 5010.0, 5010.0, 0.0,
                )))
                .unwrap();
        }
        let hprep = PreparedLayout::prepare(&hlod_doc, Path::new("hlod60k.dxf"), "Model", false, false)
            .expect("hlod prep");
        let ir_hlod = build_rich_scene_ir_prepared_with_font(
            &hlod_doc,
            Path::new("hlod60k.dxf"),
            &hprep,
            &RichBuildOptions {
                px_per_unit: 0.2, // 10 * 0.2 = 2.0px <= 3.0px HLOD cap, >= 0.35px subpixel cap
                cull_bbox: Some([-1.0, -1.0, 12.0, 12.0]),
                allow_subpixel_cull: true,
                allow_raster_lod: true,
                ..RichBuildOptions::default()
            },
            None,
        );
        assert_eq!(
            ir_hlod.primitives.len(),
            1,
            "20-line 2px block must collapse to 1 closed HLOD proxy quad while 60k offscreen lines are R-Tree culled"
        );
    }

    /// Visits one `IMAGE` through the real `visit_entity` walk (nested depth, affine, clip id).
    fn visit_raster_image(ctx: &mut RichBuildCtx<'_>, img: acadrust::entities::RasterImage, mat: &Mat4) {
        let walk = WalkCtx {
            mat,
            parent_color: ResolvedColor::Aci(7),
            parent_lt: "continuous",
            parent_layer: "0",
            clip_id: Some(5),
            depth: 3,
        };
        let mut stack = Vec::new();
        ctx.visit_entity(&EntityType::RasterImage(Box::new(img)), walk, &mut stack);
    }

    /// `(pixel world size, pixel count)` spanning micro (sub-nanometre) to mega (1e9 unit) images.
    const RASTER_SCALE_CASES: [(f64, f64); 4] = [(1e-9, 4.0), (1.0, 10.0), (25.0, 64.0), (1e9, 2.0)];

    fn scaled_raster_image(file_path: &str, pixel: f64, count: f64) -> acadrust::entities::RasterImage {
        let mut img = acadrust::entities::RasterImage::new(file_path, Vector3::new(-3.0, 7.0, 0.0), count, count);
        img.set_pixel_size(pixel);
        img
    }

    #[test]
    fn raster_image_show_flag_off_emits_nothing_and_is_not_degraded() {
        let doc = CadDocument::new();
        let nested = Mat4::translation(1e6, -2e6, 0.0).mul(&Mat4::scale(-0.5, 2.0, 1.0));
        for decode in [false, true] {
            for &(pixel, count) in &RASTER_SCALE_CASES {
                for mat in [Mat4::IDENTITY, nested] {
                    let mut ctx = test_context(&doc);
                    ctx.decode_rasters = decode;
                    let mut img = scaled_raster_image("hidden.png", pixel, count);
                    // Group code 70 = 0b1110: every other display bit set, only SHOW_IMAGE cleared.
                    img.flags = acadrust::entities::ImageDisplayFlags::SHOW_NOT_ALIGNED
                        | acadrust::entities::ImageDisplayFlags::USE_CLIPPING_BOUNDARY
                        | acadrust::entities::ImageDisplayFlags::TRANSPARENCY_ON;
                    assert!(!img.is_visible());
                    visit_raster_image(&mut ctx, img, &mat);
                    assert!(
                        ctx.primitives.is_empty(),
                        "hidden IMAGE (decode={decode}, pixel={pixel}) must emit no raster or placeholder"
                    );
                    assert_eq!((ctx.unsupported_count, ctx.raster_quads), (0, 0));
                    assert!(ctx.unsupported_kinds.is_empty());
                    assert!(ctx.raster_cache.is_empty(), "hidden IMAGE must not be decoded");
                }
            }
        }
    }

    #[test]
    fn raster_image_show_flag_on_keeps_placeholder_for_unresolved_file() {
        let doc = CadDocument::new();
        for &(pixel, count) in &RASTER_SCALE_CASES {
            let mut ctx = test_context(&doc);
            let img = scaled_raster_image("missing.png", pixel, count);
            assert!(img.is_visible(), "RasterImage::new defaults to SHOW_IMAGE");
            visit_raster_image(&mut ctx, img, &Mat4::IDENTITY);
            assert_eq!(ctx.unsupported_kinds, ["IMAGE"], "pixel={pixel}");
            assert!(ctx.primitives.iter().any(|p| matches!(
                p,
                RichPrimitive::StrokePolyline { closed: true, clip_id: Some(5), .. }
            )));
        }
    }

    #[test]
    fn raster_image_show_flag_gates_decoded_raster_quad() {
        let dir = std::env::temp_dir().join(format!("cadpeek_show_image_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let png = dir.join("shown.png");
        image::RgbaImage::from_pixel(4, 4, image::Rgba([255, 0, 0, 255])).save(&png).unwrap();
        let parent = dir.join("sheet.dxf");
        let doc = CadDocument::new();
        let png_str = png.to_string_lossy().into_owned();
        for show in [true, false] {
            let mut ctx = test_context(&doc);
            ctx.parent_path = &parent;
            ctx.decode_rasters = true;
            let mut img = scaled_raster_image(&png_str, 2.5, 4.0);
            img.set_visible(show);
            visit_raster_image(&mut ctx, img, &Mat4::IDENTITY);
            let quads = ctx
                .primitives
                .iter()
                .filter(|p| matches!(p, RichPrimitive::RasterQuad(_)))
                .count();
            assert_eq!((quads, ctx.raster_quads), if show { (1, 1) } else { (0, 0) }, "show={show}");
            assert_eq!(ctx.primitives.len(), quads, "no placeholder next to a decoded or hidden IMAGE");
            assert_eq!(ctx.unsupported_count, 0);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn shape_glyph_offset_follows_ocs_normal() {
        use acadrust::entities::Shape;
        use acadrust::tables::TextStyle;
        let dir = tempfile::tempdir().unwrap();
        let font_name = format!("shape_ocs_{}.shx", std::process::id());
        std::fs::write(dir.path().join(&font_name), acadrust::render::acadrust_shx()).unwrap();

        let stroke_points = |normal: Vector3| -> Vec<[f64; 2]> {
            let mut doc = CadDocument::new();
            let mut style = TextStyle::new("SHAPE_OCS");
            style.handle = doc.allocate_handle();
            style.font_file = font_name.clone();
            style.is_shape_file = true;
            let mut shp = Shape::new();
            shp.insertion_point = Vector3::new(0.0, 0.0, 0.0);
            shp.size = 10.0;
            shp.relative_x_scale = 1.0;
            shp.shape_number = 76; // 'L' — one-sided glyph extending toward +X in OCS
            shp.style_name = "SHAPE_OCS".into();
            shp.style_handle = Some(style.handle);
            shp.normal = normal;
            doc.text_styles.add(style).unwrap();
            doc.add_entity(EntityType::Shape(Box::new(shp))).unwrap();
            let path = dir.path().join("shape.dxf");
            let prepared = PreparedLayout::prepare(&doc, &path, "Model", false, true).unwrap();
            let opts = RichBuildOptions {
                shx_dir: Some(dir.path().to_string_lossy().into_owned()),
                ..RichBuildOptions::default()
            };
            let ir = build_rich_scene_ir_prepared(&doc, &path, &prepared, &opts);
            assert_eq!(ir.unsupported_count, 0, "SHAPE glyph did not resolve");
            let mut pts_all = Vec::new();
            for p in &ir.primitives {
                if let RichPrimitive::StrokePolyline { pts, .. } = p {
                    pts_all.extend(pts.iter().copied());
                }
            }
            assert!(!pts_all.is_empty(), "no stroke polyline for SHAPE");
            pts_all
        };

        let pos = stroke_points(Vector3::new(0.0, 0.0, 1.0));
        let neg = stroke_points(Vector3::new(0.0, 0.0, -1.0));
        let x_bounds = |pts: &[[f64; 2]]| {
            (
                pts.iter().map(|p| p[0]).fold(f64::INFINITY, f64::min),
                pts.iter().map(|p| p[0]).fold(f64::NEG_INFINITY, f64::max),
            )
        };
        let (x0, x1) = x_bounds(&pos);
        let (nx0, nx1) = x_bounds(&neg);
        assert!(x0 > 0.0 && x1 > x0, "+Z glyph extends right: [{x0}, {x1}]");
        assert!(nx1 < 0.0 && nx0 < nx1, "-Z glyph mirrors left: [{nx0}, {nx1}]");
        // N = (0,0,-1) has the exact arbitrary-axis basis Ax = (-1,0,0), Ay = (0,1,0), so every
        // stroke vertex must be the bit-exact mirror of its +Z counterpart: no tolerance needed.
        let mirrored: Vec<[f64; 2]> = pos.iter().map(|p| [-p[0], p[1]]).collect();
        assert_eq!(neg, mirrored, "-Z SHAPE strokes must mirror +Z exactly about the anchor");
        // Oblique normal: strokes must land on the canonical OCS arbitrary-axis projection,
        // not on the old WCS-plane rotation of the same offsets.
        let oblique = Vector3::new(0.6, 0.0, 0.8);
        let tilted = stroke_points(oblique);
        let ocs = cad_kernel::transform::Mat4::from_ocs_arbitrary_axis(oblique);
        let raw_glyph = [(0.1388888888888889, 1.0), (0.1388888888888889, 0.0), (0.5833333333333333, 0.0)];
        let expected: Vec<[f64; 2]> = raw_glyph
            .iter()
            .map(|&(lx, ly)| {
                let p = ocs.transform_point(Vector3::new(lx * 10.0, ly * 10.0, 0.0));
                [p.x, p.y]
            })
            .collect();
        assert_eq!(tilted, expected, "oblique SHAPE strokes must follow OCS axes");
    }
}
