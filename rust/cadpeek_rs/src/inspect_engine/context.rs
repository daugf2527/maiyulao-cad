use acadrust::{CadDocument, Handle};
use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::Arc;

use crate::decode_ctx;
use crate::dimensions_scale::{DimItem, GeomAnchorEntry, NativeTableItem};
use crate::geometry_core::{compute_block_bboxes_with_decode, TextItem};
use crate::render;
#[cfg(test)]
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

/// Convert `SceneMat2D` to `[f64; 6]` (retained for unit tests in `inspect_engine.rs` only;
/// all production callers pass `KernelMat2D` directly).
#[cfg(test)]
#[inline]
pub(crate) fn mat2d_to_array(m: SceneMat2D) -> [f64; 6] {
    m.to_array()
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

pub(crate) use crate::dimensions_scale::EntityRow;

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
    pub tb_aliases: Option<Arc<crate::cad_protocol::TitleBlockAliasMap>>,
    pub rotation: Rotation2D,
}

impl<'a> DocViewContext<'a> {
    pub(crate) fn new(doc: &'a CadDocument, path: Option<&Path>) -> Self {
        crate::ensure_domain_hooks_registered();
        let decode_ctx = decode_ctx::DocDecodeCtx::from_doc(doc, path);
        let layer_states = build_layer_states(doc);
        let text_styles = build_text_style_map(doc);
        let text_style_fonts = render::build_text_style_font_map(doc);
        let xclip_index = crate::scene_ir::build_xclip_index(doc);
        let sort_index = crate::rich_ir::SortOrderIndex::build(doc);
        let anno_active_scale_name = cad_enablers::document_annotation_scale(doc).name;
        // Block members are measured with the drawing's fonts, as render frames them.
        let blk_bboxes =
            compute_block_bboxes_with_decode(doc, &layer_states, Some(&xclip_index), None, &decode_ctx);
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
            tb_aliases: None,
            rotation: Rotation2D::identity(),
        }
    }

    pub(crate) fn set_tb_aliases(
        &mut self,
        tb_aliases: Option<Arc<crate::cad_protocol::TitleBlockAliasMap>>,
    ) {
        self.tb_aliases = tb_aliases;
    }

    pub(crate) fn set_rotation(&mut self, rotation: Rotation2D) {
        self.rotation = rotation;
    }

    /// Primary-first SHX/font lookup for `DocDecodeCtx` text/attribute decoding.
    #[inline]
    pub(crate) fn primary_decode_font(&self, style: &str) -> &str {
        resolve_primary_style_font(&self.text_style_fonts, style)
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
                .and_modify(|ls| {
                    ls.visible = false;
                    ls.frozen = true;
                })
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

/// Class banners such as "AecDbWall (AecArchBase70)" removed from the texts of proxies.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct ProxyBanners {
    pub total: usize,
    /// The banners of objects that no decoder reads: their real geometry is missing.
    pub undecoded: usize,
}

impl ProxyBanners {
    pub(crate) fn record(&mut self, decoded: bool) {
        self.total += 1;
        self.undecoded += usize::from(!decoded);
    }
    pub(crate) fn add(&mut self, other: Self) {
        self.total += other.total;
        self.undecoded += other.undecoded;
    }
}

/// Mutable accumulator collected during the active layout entity pass.
pub(crate) struct ExtractionAccum {
    pub visible_entities: usize,
    /// Visible top-level entities that can frame the sheet: `visible_entities` minus those on
    /// dimensional-constraint system layers, which never plot (#1329).
    pub framing_entities: usize,
    pub tarch_decoded_count: usize,
    pub unknown_decoded_count: usize,
    pub proxy_fallback_extracted_count: usize,
    pub unextracted_proxy_count: usize,
    pub proxy_banners_filtered: ProxyBanners,
    pub unexploded_acis_count: usize,
    pub entity_types: BTreeMap<String, usize>,
    pub layers_counts: BTreeMap<String, usize>,
    pub aci_counts: BTreeMap<u16, usize>,
    pub linetype_counts: BTreeMap<String, usize>,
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
    /// Dangling `INSERT` references of every walk whose content reaches the output (the active
    /// layout, plus PaperSpace layouts merged by hybrid inspect); published once in diagnostics.
    pub unresolved_blocks: cad_kernel::expander::UnresolvedBlocks,
    pub entity_rows: Vec<EntityRow>,
    pub entity_rows_total: usize,
    pub geom_anchors: Vec<GeomAnchorEntry>,
    pub spline_error_counts: BTreeMap<&'static str, usize>,
}

impl ExtractionAccum {
    pub(crate) fn with_capacity(ent_count: usize, retain_rows: bool) -> Self {
        Self {
            visible_entities: 0,
            framing_entities: 0,
            tarch_decoded_count: 0,
            unknown_decoded_count: 0,
            proxy_fallback_extracted_count: 0,
            unextracted_proxy_count: 0,
            proxy_banners_filtered: ProxyBanners::default(),
            unexploded_acis_count: 0,
            entity_types: BTreeMap::new(),
            layers_counts: BTreeMap::new(),
            aci_counts: BTreeMap::new(),
            linetype_counts: BTreeMap::new(),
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
            unresolved_blocks: Default::default(),
            entity_rows: Vec::with_capacity(if retain_rows { ent_count } else { 0 }),
            entity_rows_total: 0,
            geom_anchors: Vec::with_capacity(ent_count.min(8192)),
            spline_error_counts: BTreeMap::new(),
        }
    }

    /// Publish the merged dangling-`INSERT` diagnostics (reference count + bounded name samples)
    /// into the warning maps and return the matching degraded reason, if any.
    pub(crate) fn publish_unresolved_blocks(&mut self) -> Option<String> {
        const KEY: &str = "unresolved_block_refs";
        let count = self.unresolved_blocks.count;
        if count == 0 {
            return None;
        }
        self.warning_counts.insert(KEY.to_string(), count);
        self.warning_samples
            .insert(KEY.to_string(), self.unresolved_blocks.names.clone());
        Some(crate::DegradedReasonKind::UnresolvedBlockRefs.format_with_count(count))
    }
}
