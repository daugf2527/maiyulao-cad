use acadrust::{CadDocument, Color, EntityType, Handle};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;

use crate::decode_ctx;
use crate::dimensions_scale::{DimItem, GeomAnchorEntry, NativeTableItem};
use crate::geometry_core::{compute_block_bboxes_with_xclip, TextItem};
use crate::render;
use crate::scene_ir::SceneMat2D;
use crate::text_decode::build_text_style_map;
use crate::{build_layer_states, rot_xy, LayerState};

/// Unified 2D view rotation derived from UCS angle or layout orientation normalization.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Rotation2D {
    pub do_rot: bool,
    pub ucs_deg: f64,
    pub cos_a: f64,
    pub sin_a: f64,
}

impl Rotation2D {
    #[inline]
    pub(crate) fn identity() -> Self {
        Self {
            do_rot: false,
            ucs_deg: 0.0,
            cos_a: 1.0,
            sin_a: 0.0,
        }
    }

    #[inline]
    pub(crate) fn from_ucs_deg(ucs_deg: f64) -> Self {
        let do_rot = ucs_deg.abs() > 1.0;
        let rad = -ucs_deg.to_radians();
        Self {
            do_rot,
            ucs_deg,
            cos_a: rad.cos(),
            sin_a: rad.sin(),
        }
    }

    /// Combine active UCS rotation with an additional canonical layout rotation `-layout_rot_rad`.
    #[inline]
    pub(crate) fn combined_with_layout_rot(self, layout_rot_rad: f64) -> Self {
        let total_rad = (if self.do_rot {
            -self.ucs_deg.to_radians()
        } else {
            0.0
        }) - layout_rot_rad;
        Self {
            do_rot: true,
            ucs_deg: self.ucs_deg,
            cos_a: total_rad.cos(),
            sin_a: total_rad.sin(),
        }
    }

    #[inline]
    pub(crate) fn rotate_xy(self, x: f64, y: f64) -> (f64, f64) {
        if self.do_rot {
            rot_xy(x, y, self.cos_a, self.sin_a)
        } else {
            (x, y)
        }
    }
}

/// Convert `SceneMat2D` to `[f64; 6]` only when crossing legacy helper boundaries
/// (`build_dim_item_rs`, `push_geom_anchors_for_entity`, `visual_corners_aabb_xf`).
#[inline]
pub(crate) fn mat2d_to_array(m: SceneMat2D) -> [f64; 6] {
    [m.a, m.b, m.c, m.d, m.tx, m.ty]
}

/// Resolve the primary decoding font name for a CAD text style (`font_file` first, falling back
/// to `big_font_file` only when `font_file` is empty).
///
/// Semantics verified against `DocDecodeCtx::decode_text` / `extract_attrib_text`:
/// - CJK byte/escape decoding (`%%nnn`, `\M+1..5`, `\U+XXXX`) is driven strictly by
///   `$DWGCODEPAGE`, not by `font_name`.
/// - `font_name` is consumed exclusively for single-byte private PUA/rebar glyph detection
///   (codes `130..=134`), which live in the primary single-byte SHX `font_file` (e.g.
///   `tssdeng.shx`), NOT in double-byte CJK `big_font_file` (e.g. `hztxt.shx` / `gbcbig.shx`).
/// - Choosing `big_font_file` first would mask primary rebar SHX fonts in styles pairing
///   `(tssdeng.shx, hztxt.shx)`.
#[inline]
pub(crate) fn resolve_primary_style_font<'a>(
    text_style_fonts: &'a HashMap<String, (String, String)>,
    style: &str,
) -> &'a str {
    text_style_fonts
        .get(&style.to_ascii_lowercase())
        .map(|(primary, big)| {
            if !primary.is_empty() {
                primary.as_str()
            } else {
                big.as_str()
            }
        })
        .unwrap_or("")
}

/// Named replacement for the raw 8-tuple entity row `(handle, dxftype, layer, aci, xmin, ymin, xmax, ymax)`.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct EntityRow {
    pub handle: String,
    pub dxftype: String,
    pub layer: String,
    pub aci: u16,
    pub xmin: f64,
    pub ymin: f64,
    pub xmax: f64,
    pub ymax: f64,
}

impl EntityRow {
    #[inline]
    pub(crate) fn from_bbox(
        handle: String,
        dxftype: String,
        layer: String,
        aci: u16,
        bbox: (f64, f64, f64, f64),
    ) -> Self {
        Self {
            handle,
            dxftype,
            layer,
            aci,
            xmin: bbox.0,
            ymin: bbox.1,
            xmax: bbox.2,
            ymax: bbox.3,
        }
    }

    #[inline]
    pub(crate) fn into_tuple(self) -> (String, String, String, u16, f64, f64, f64, f64) {
        (
            self.handle,
            self.dxftype,
            self.layer,
            self.aci,
            self.xmin,
            self.ymin,
            self.xmax,
            self.ymax,
        )
    }
}

/// Unified read-only per-document view context shared across inspection stages.
pub(crate) struct DocViewContext<'a> {
    pub doc: &'a CadDocument,
    pub decode_ctx: Arc<decode_ctx::DocDecodeCtx>,
    pub layer_states: HashMap<String, LayerState>,
    pub text_styles: HashMap<String, (f64, f64)>,
    pub text_style_fonts: HashMap<String, (String, String)>,
    pub blk_bboxes: HashMap<String, (f64, f64, f64, f64)>,
    pub xclip_index: crate::scene_ir::XClipIndex,
    pub sort_index: crate::rich_ir::SortOrderIndex<'a>,
    pub anno_active_scale_name: String,
    pub proxy_banners: crate::cad_protocol::ProxyBannerRegistry,
    pub rotation: Rotation2D,
}

impl<'a> DocViewContext<'a> {
    pub(crate) fn new(doc: &'a CadDocument, path: Option<&Path>) -> Self {
        let decode_ctx = decode_ctx::DocDecodeCtx::from_doc(doc, path);
        let layer_states = build_layer_states(doc);
        let text_styles = build_text_style_map(doc);
        let text_style_fonts = render::build_text_style_font_map(doc);
        let xclip_index = crate::scene_ir::build_xclip_index(doc);
        let sort_index = crate::rich_ir::SortOrderIndex::build(doc);
        let anno_active_scale_name = cad_enablers::document_annotation_scale(doc).name;
        let blk_bboxes = compute_block_bboxes_with_xclip(doc, &layer_states, Some(&xclip_index));
        let proxy_banners = crate::cad_protocol::ProxyBannerRegistry::from_doc(doc);
        Self {
            doc,
            decode_ctx,
            layer_states,
            text_styles,
            text_style_fonts,
            blk_bboxes,
            xclip_index,
            sort_index,
            anno_active_scale_name,
            proxy_banners,
            rotation: Rotation2D::identity(),
        }
    }

    pub(crate) fn set_rotation(&mut self, rotation: Rotation2D) {
        self.rotation = rotation;
    }

    /// Primary-first SHX/font lookup for `DocDecodeCtx` text/attribute decoding.
    #[inline]
    pub(crate) fn primary_decode_font(&self, style: &str) -> &str {
        resolve_primary_style_font(&self.text_style_fonts, style)
    }

    #[inline]
    pub(crate) fn effective_entity_layer<'b>(
        c_layer: &'b str,
        parent_layer: &'b str,
        depth: usize,
    ) -> &'b str {
        cad_kernel::effective_child_layer(c_layer, parent_layer, depth)
    }

    #[inline]
    pub(crate) fn effective_entity_visible(
        e: &EntityType,
        eff_layer: &str,
        layer_states: &HashMap<String, LayerState>,
    ) -> bool {
        if e.common().invisible {
            return false;
        }
        layer_states
            .get(&eff_layer.to_ascii_lowercase())
            .map(|ls| ls.visible)
            .unwrap_or(true)
    }

    #[inline]
    pub(crate) fn resolve_effective_entity_color(
        color: Color,
        eff_layer: &str,
        layer_states: &HashMap<String, LayerState>,
        parent_color: (u16, Option<[u8; 3]>),
    ) -> (u16, Option<[u8; 3]>) {
        match color {
            Color::Rgb { r, g, b } => (7, Some([r, g, b])),
            Color::ByBlock | Color::Index(0) => parent_color,
            Color::ByLayer | Color::None => crate::doc_loader::get_ascii_ci(layer_states, eff_layer)
                .map(|ls| (ls.aci, ls.true_color.map(|(r, g, b)| [r, g, b])))
                .unwrap_or((7, None)),
            Color::Index(idx) => (u16::from(idx), None),
        }
    }

    /// Clone layer states with PaperSpace viewport frozen-layer overrides applied.
    pub(crate) fn viewport_layer_states(
        &self,
        vp: &acadrust::entities::Viewport,
    ) -> HashMap<String, LayerState> {
        let vp_frozen = crate::scene_ir::build_vp_frozen_set(self.doc, vp);
        let mut vp_layer_states = self.layer_states.clone();
        for fz in &vp_frozen {
            vp_layer_states
                .entry(fz.clone())
                .and_modify(|ls| ls.visible = false)
                .or_insert(LayerState {
                    visible: false,
                    frozen: true,
                    off: false,
                    plottable: true,
                    aci: 7,
                    true_color: None,
                    linetype: String::new(),
                    lineweight_mm: None,
                    transparency_alpha: 255,
                    handle: Handle::NULL,
                    canonical_name: fz.clone(),
                });
        }
        vp_layer_states
    }
}

/// Mutable accumulator collected during the active layout entity pass.
pub(crate) struct ExtractionAccum {
    pub visible_entities: usize,
    pub proxy_fallback_extracted_count: usize,
    pub unextracted_proxy_count: usize,
    pub proxy_banners_filtered: usize,
    pub unexploded_acis_count: usize,
    pub entity_types: BTreeMap<String, usize>,
    pub layers_counts: BTreeMap<String, usize>,
    pub aci_counts: BTreeMap<u16, usize>,
    pub texts: Vec<TextItem>,
    pub dims: Vec<DimItem>,
    pub native_tables: Vec<NativeTableItem>,
    pub has_3d: BTreeMap<String, usize>,
    pub warning_counts: BTreeMap<String, usize>,
    pub warning_samples: BTreeMap<String, Vec<String>>,
    pub boxes: Vec<(f64, f64, f64, f64)>,
    pub box_is_text: Vec<bool>,
    pub minsert_cells_truncated: usize,
    pub table_non_finite_bbox_count: usize,
    pub entity_rows: Vec<EntityRow>,
    pub entity_rows_total: usize,
    pub geom_anchors: Vec<GeomAnchorEntry>,
    pub referenced_styles: HashSet<String>,
    pub spline_error_counts: BTreeMap<&'static str, usize>,
}

impl ExtractionAccum {
    pub(crate) fn with_capacity(ent_count: usize, retain_rows: bool) -> Self {
        Self {
            visible_entities: 0,
            proxy_fallback_extracted_count: 0,
            unextracted_proxy_count: 0,
            proxy_banners_filtered: 0,
            unexploded_acis_count: 0,
            entity_types: BTreeMap::new(),
            layers_counts: BTreeMap::new(),
            aci_counts: BTreeMap::new(),
            texts: Vec::new(),
            dims: Vec::new(),
            native_tables: Vec::new(),
            has_3d: BTreeMap::new(),
            warning_counts: BTreeMap::new(),
            warning_samples: BTreeMap::new(),
            boxes: Vec::with_capacity(ent_count),
            box_is_text: Vec::with_capacity(ent_count),
            minsert_cells_truncated: 0,
            table_non_finite_bbox_count: 0,
            entity_rows: Vec::with_capacity(if retain_rows { ent_count } else { 0 }),
            entity_rows_total: 0,
            geom_anchors: Vec::with_capacity(ent_count.min(8192)),
            referenced_styles: HashSet::new(),
            spline_error_counts: BTreeMap::new(),
        }
    }
}

/// Per-recursion read-only frame for `collect_block_annotations`.
pub(crate) struct BlockWalkFrame<'a> {
    pub layer_states: &'a HashMap<String, LayerState>,
    pub parent_mat: SceneMat2D,
    pub parent_layer: &'a str,
    pub parent_color: (u16, Option<[u8; 3]>),
    pub clips: &'a [crate::scene_ir::ActiveClip],
    pub rotation: Rotation2D,
    pub depth: usize,
    pub space_tag: Option<&'a str>,
}

impl<'a> BlockWalkFrame<'a> {
    #[inline]
    pub(crate) fn in_clip(&self, wx: f64, wy: f64) -> bool {
        self.clips.iter().all(|clip| clip.passes(wx, wy))
    }
}

/// Mutable output sink for `collect_block_annotations`.
pub(crate) struct BlockWalkSink<'a> {
    pub stack: &'a mut Vec<String>,
    pub referenced_styles: &'a mut HashSet<String>,
    pub texts: &'a mut Vec<TextItem>,
    pub dims: &'a mut Vec<DimItem>,
    pub tables: &'a mut Vec<NativeTableItem>,
    pub anchors: Option<&'a mut Vec<GeomAnchorEntry>>,
    pub proxy_banners_filtered: &'a mut usize,
    pub minsert_cells_truncated: &'a mut usize,
    pub table_non_finite_bbox_count: &'a mut usize,
    pub visit_budget: &'a mut usize,
}
