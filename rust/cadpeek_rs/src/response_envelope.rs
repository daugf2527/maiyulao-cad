//! Strongly-typed response envelopes for CAD read verbs (`inspect`, `query`, `measure`).
//!
//! Guarantees uniform wire-JSON key ordering under `serde_json/preserve_order`
//! (optional `snapshot_version` -> `ok` -> `doc_id` (always emitted, including `null`) ->
//! flattened typed body -> optional `degraded_hints` -> flattened `ContextEnvelope`)
//! and enables zero-DOM streaming directly to stdout without intermediate
//! `serde_json::to_value` + `.as_object_mut()` mutations.

use std::collections::{BTreeMap, HashSet};

use cad_enablers::DynamicBlockInstanceInfo;
use cad_plugin_api::ElicitationEnvelope;
use serde::Serialize;
use serde_json::{Map, Value};

use crate::advanced_tables::{DiagonalHeaderInfo, OleTableItem, StitchedTableItem};
use crate::batch_frames::{FrameInfo, FramesOutput, SubViewRegion};
use crate::block_defs::BlockDefinitionOut;
use crate::dimensions_scale::{
    CalibratedScale, CalloutClusterItem, DesignNoteBlock, DimItem, DynamicFieldItem, EntityRow,
    GridTableItem, InspectOutput, NativeTableItem, OtherLayoutHint, PaperLayoutSummary,
    TitleBlockInfo, UnitMismatchWarning, VerticalLabelItem,
};
use crate::doc_loader::ProbeInfo;
use crate::elicitation_eval::ContextEnvelope;
use crate::fidelity_ext::XrefStatusItem;
use crate::geometry_core::{BBoxDict, LayoutSummary, TextItem};
use crate::native_enablers_bridge::InspectNativeEnrichments;
use crate::render::RenderOutcome;
use crate::rule_pack_ctx::ContextAppliedOut;
use crate::scene_ir::{BlockInstancesResult, DrawingUnits, QueryResult};
use crate::tiles::GeoDataInfo;

const INSPECT_QUERY_HINT: &str = "Use cad_query(file, bbox=frame_or_subview_bbox, types=['DIMENSION'|'ANY_TEXT'], offset=0, limit=200) or cad_query(file, text='keyword', bbox=...) from offset=0 for lossless retrieval.";

#[inline]
fn is_zero_usize(v: &usize) -> bool {
    *v == 0
}

#[inline]
fn is_false(v: &bool) -> bool {
    !*v
}

#[inline]
fn is_empty_slice<T>(s: &&[T]) -> bool {
    s.is_empty()
}

/// Build `degraded_hints` mirroring `reasons` one-to-one (empty when `reasons` is empty).
pub(crate) fn degraded_hints_from_strings(reasons: &[String]) -> Vec<Value> {
    if reasons.is_empty() {
        return Vec::new();
    }
    let vals: Vec<Value> = reasons.iter().cloned().map(Value::String).collect();
    crate::agent_hints::degraded_hints(&vals)
}

/// Unified strongly-typed response envelope preserving exact `serde_json/preserve_order`
/// key order:
/// `snapshot_version` (omitted when `None`; matches `QueryResult`/`BlockInstancesResult` & MCP) ->
/// `ok` -> `doc_id` (always serialized, including `null`, directly following `ok`) ->
/// `body` (flattened) -> `degraded_hints` -> `context` (flattened).
///
/// Invariant: `body: T` MUST NOT declare `ok`, `doc_id`, `snapshot_version`,
/// `context_applied`, or `elicitation`, and if `body` carries its own `degraded_reasons` +
/// adjacent `degraded_hints`, leave `ResponseEnvelope::degraded_hints` as `None` to avoid
/// duplicate keys and preserve `attach_agent_fields` fixed-point key order.
#[derive(Debug, Clone, Serialize)]
pub struct ResponseEnvelope<T: Serialize> {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub snapshot_version: Option<String>,
    pub ok: bool,
    pub doc_id: Option<String>,
    #[serde(flatten)]
    pub body: T,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub degraded_hints: Option<Vec<Value>>,
    #[serde(flatten)]
    pub context: ContextEnvelope,
}

impl<T: Serialize> ResponseEnvelope<T> {
    /// Construct a standard `ok: true` envelope with `doc_id` and empty context.
    pub fn new(doc_id: Option<String>, body: T) -> Self {
        Self {
            ok: true,
            doc_id,
            snapshot_version: None,
            body,
            degraded_hints: None,
            context: ContextEnvelope::default(),
        }
    }

    /// Construct an `ok: true` envelope carrying `doc_id` and a finalized [`ContextEnvelope`].
    pub fn with_context(doc_id: Option<String>, body: T, context: ContextEnvelope) -> Self {
        Self {
            ok: true,
            doc_id,
            snapshot_version: None,
            body,
            degraded_hints: None,
            context,
        }
    }

    /// Construct an `ok: true` envelope carrying `doc_id`, `snapshot_version`, and [`ContextEnvelope`].
    pub fn with_snapshot(
        doc_id: Option<String>,
        snapshot_version: Option<String>,
        body: T,
        context: ContextEnvelope,
    ) -> Self {
        Self {
            ok: true,
            doc_id,
            snapshot_version,
            body,
            degraded_hints: None,
            context,
        }
    }

    /// Attach top-level `degraded_hints` when `body` does not already emit them inline.
    pub fn with_degraded_hints(mut self, degraded_hints: Option<Vec<Value>>) -> Self {
        self.degraded_hints = degraded_hints;
        self
    }
}

/// Strongly-typed `frames` sub-object attached to `inspect` responses.
#[derive(Serialize)]
pub struct InspectFramesSection<'a> {
    pub frame_count: usize,
    pub total_frames_detected: usize,
    pub frames_truncated: bool,
    #[serde(skip_serializing_if = "is_false")]
    pub sub_views_truncated: bool,
    #[serde(skip_serializing_if = "is_zero_usize")]
    pub total_sub_views_detected: usize,
    #[serde(skip_serializing_if = "is_false")]
    pub degraded: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub degraded_reasons: Option<&'a [String]>,
    pub frames: &'a [FrameInfo],
}

impl<'a> InspectFramesSection<'a> {
    pub fn from_frames(fr: &'a FramesOutput) -> Self {
        Self {
            frame_count: fr.frame_count,
            total_frames_detected: fr.total_frames_detected,
            frames_truncated: fr.frames_truncated,
            sub_views_truncated: fr.sub_views_truncated,
            total_sub_views_detected: fr.total_sub_views_detected,
            degraded: fr.degradation.degraded,
            degraded_reasons: fr
                .degradation
                .degraded
                .then_some(fr.degradation.degraded_reasons.as_slice()),
            frames: fr.frames.as_slice(),
        }
    }
}

/// Helper keeping non-truncated summary `hint` mutually exclusive with the pre-`texts`
/// truncation `hint` without duplicate serde field names on [`InspectBody`].
#[derive(Default, Serialize)]
struct TrailingHint {
    #[serde(skip_serializing_if = "Option::is_none")]
    hint: Option<&'static str>,
}

/// Zero-copy strongly-typed `inspect` body designed to sit inside [`ResponseEnvelope`].
///
/// - Truncates `texts`, `dims`, and `callout_clusters` directly by slice reference (`&'a [...]`),
///   eliminating full-array `serde_json::to_value` cloning followed by truncation.
/// - Places `hint` immediately before `texts` when `texts_truncated == true` (zero-copy equivalent
///   of `shift_insert(texts_pos, "hint", ...)`), and at the summary tail otherwise.
/// - Merges `frames.degradation` into `degraded`, `degraded_reasons`, and adjacent `degraded_hints`
///   upfront so `attach_agent_fields` is a byte-identical fixed point.
#[derive(Serialize)]
pub struct InspectBody<'a> {
    pub probe: &'a ProbeInfo,
    pub active_layout: &'a str,
    pub raw_layout: &'a str,
    pub layout_selection_reason: &'a str,
    pub ucs_deg: f64,
    pub visible_entities: usize,
    pub bbox: Option<&'a BBoxDict>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sheet_bbox: Option<&'a BBoxDict>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub extents_bbox: Option<&'a BBoxDict>,
    pub bbox_outliers_excluded: usize,
    pub layouts: &'a [LayoutSummary],
    pub rich_other_layouts: &'a [LayoutSummary],
    #[serde(skip_serializing_if = "is_empty_slice")]
    pub other_layouts: &'a [OtherLayoutHint],
    pub entity_types: &'a BTreeMap<String, usize>,
    pub layers_counts: &'a BTreeMap<String, usize>,
    pub aci_counts: &'a BTreeMap<u16, usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
    pub texts: &'a [TextItem],
    pub vertical_labels: &'a [VerticalLabelItem],
    pub callout_clusters: &'a [CalloutClusterItem],
    pub dims: &'a [DimItem],
    pub native_tables: &'a [NativeTableItem],
    pub grid_tables: &'a [GridTableItem],
    pub grid_tables_total: usize,
    pub grid_tables_truncated: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub grid_tables_skipped_reason: Option<&'a str>,
    pub design_notes: &'a [DesignNoteBlock],
    pub title_block: Option<&'a TitleBlockInfo>,
    pub xrefs: &'a [String],
    pub has_3d: &'a BTreeMap<String, usize>,
    pub needs_oda_fallback: bool,
    pub oda_fallback_reason: Option<&'a str>,
    pub degraded: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub degraded_reasons: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub degraded_hints: Vec<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub calibrated_scale: Option<&'a CalibratedScale>,
    pub warning_counts: &'a BTreeMap<String, usize>,
    pub warning_samples: &'a BTreeMap<String, Vec<String>>,
    pub geodata: Option<&'a GeoDataInfo>,
    pub diagonal_headers: &'a [DiagonalHeaderInfo],
    pub stitched_tables: &'a [StitchedTableItem],
    pub ole_tables: &'a [OleTableItem],
    pub xref_status: &'a [XrefStatusItem],
    pub missing_shx_fonts: &'a [String],
    pub rebar_font_inferred_by_name: bool,
    pub undecodable_percent_codes: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unit_mismatch_warning: Option<&'a UnitMismatchWarning>,
    pub depth_truncated_count: usize,
    pub cycle_refs_count: usize,
    pub stitched_tokens_total: usize,
    pub occluded_entities_count: usize,
    #[serde(skip_serializing_if = "is_empty_slice")]
    pub paper_layouts_summary: &'a [PaperLayoutSummary],
    pub dynamic_fields: &'a [DynamicFieldItem],
    #[serde(skip_serializing_if = "Option::is_none")]
    pub entity_rows: Option<&'a [EntityRow]>,
    pub summary_mode: bool,
    pub texts_total: usize,
    pub texts_truncated: bool,
    pub dims_total: usize,
    pub dims_truncated: bool,
    pub callout_clusters_total: usize,
    pub callout_clusters_truncated: bool,
    pub entity_rows_total: usize,
    pub entity_rows_omitted: bool,
    #[serde(flatten)]
    trailing_hint: TrailingHint,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub multi_frame: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub frames: Option<InspectFramesSection<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sub_views: Option<&'a [SubViewRegion]>,
    #[serde(flatten)]
    pub native: Option<&'a InspectNativeEnrichments>,
}

impl<'a> InspectBody<'a> {
    /// Construct a zero-copy [`InspectBody`] directly from [`InspectOutput`] and optional
    /// [`FramesOutput`] / [`InspectNativeEnrichments`].
    pub fn from_inspect(
        res: &'a InspectOutput,
        frames_out: Option<&'a FramesOutput>,
        full: bool,
        max_texts: usize,
        include_entities: bool,
        native: Option<&'a InspectNativeEnrichments>,
    ) -> Self {
        let cap = if full { usize::MAX } else { max_texts };
        let texts_total = res.texts.len();
        let texts_truncated = !full && texts_total > cap;
        let dims_total = res.dims.len();
        let dims_truncated = !full && dims_total > cap;
        let callout_clusters_total = res.callout_clusters.len();
        let callout_clusters_truncated = !full && callout_clusters_total > cap;

        let (hint, trailing_hint) = if full {
            (None, TrailingHint::default())
        } else if texts_truncated {
            let msg = format!(
                "Text summary capped at {max_texts} of {texts_total} texts. \
                 Use --max-texts / max_texts or --full / full to lift the summary cap. \
                 For paged text retrieval, query ANY_TEXT in the same layout from offset=0 \
                 and follow next_offset. {INSPECT_QUERY_HINT}"
            );
            (Some(msg), TrailingHint::default())
        } else {
            (
                None,
                TrailingHint {
                    hint: Some(INSPECT_QUERY_HINT),
                },
            )
        };

        let mut degraded = res.degraded;
        let mut degraded_reasons = res.degraded_reasons.clone();
        if let Some(fr) = frames_out {
            if fr.degradation.degraded {
                degraded = true;
                for r in &fr.degradation.degraded_reasons {
                    if !degraded_reasons.iter().any(|existing| existing == r) {
                        degraded_reasons.push(r.clone());
                    }
                }
            }
        }
        let degraded_hints = degraded_hints_from_strings(&degraded_reasons);

        Self {
            probe: &res.probe,
            active_layout: res.active_layout.as_str(),
            raw_layout: res.raw_layout.as_str(),
            layout_selection_reason: res.layout_selection_reason.as_str(),
            ucs_deg: res.ucs_deg,
            visible_entities: res.visible_entities,
            bbox: res.bbox.as_ref(),
            sheet_bbox: res.sheet_bbox.as_ref(),
            extents_bbox: res.extents_bbox.as_ref(),
            bbox_outliers_excluded: res.bbox_outliers_excluded,
            layouts: res.layouts.as_slice(),
            rich_other_layouts: res.rich_other_layouts.as_slice(),
            other_layouts: res.other_layouts.as_slice(),
            entity_types: &res.entity_types,
            layers_counts: &res.layers_counts,
            aci_counts: &res.aci_counts,
            hint,
            texts: &res.texts[..texts_total.min(cap)],
            vertical_labels: res.vertical_labels.as_slice(),
            callout_clusters: &res.callout_clusters[..callout_clusters_total.min(cap)],
            dims: &res.dims[..dims_total.min(cap)],
            native_tables: res.native_tables.as_slice(),
            grid_tables: res.grid_tables.as_slice(),
            grid_tables_total: res.grid_tables_total,
            grid_tables_truncated: res.grid_tables_truncated,
            grid_tables_skipped_reason: res.grid_tables_skipped_reason.as_deref(),
            design_notes: res.design_notes.as_slice(),
            title_block: res.title_block.as_ref(),
            xrefs: res.xrefs.as_slice(),
            has_3d: &res.has_3d,
            needs_oda_fallback: res.needs_oda_fallback,
            oda_fallback_reason: res.oda_fallback_reason.as_deref(),
            degraded,
            degraded_reasons,
            degraded_hints,
            calibrated_scale: res.calibrated_scale.as_ref(),
            warning_counts: &res.warning_counts,
            warning_samples: &res.warning_samples,
            geodata: res.geodata.as_ref(),
            diagonal_headers: res.diagonal_headers.as_slice(),
            stitched_tables: res.stitched_tables.as_slice(),
            ole_tables: res.ole_tables.as_slice(),
            xref_status: res.xref_status.as_slice(),
            missing_shx_fonts: res.missing_shx_fonts.as_slice(),
            rebar_font_inferred_by_name: res.rebar_font_inferred_by_name,
            undecodable_percent_codes: res.undecodable_percent_codes,
            unit_mismatch_warning: res.unit_mismatch_warning.as_ref(),
            depth_truncated_count: res.depth_truncated_count,
            cycle_refs_count: res.cycle_refs_count,
            stitched_tokens_total: res.stitched_tokens_total,
            occluded_entities_count: res.occluded_entities_count,
            paper_layouts_summary: res.paper_layouts_summary.as_slice(),
            dynamic_fields: res.dynamic_fields.as_slice(),
            entity_rows: include_entities.then_some(res.entity_rows.as_slice()),
            summary_mode: !full,
            texts_total,
            texts_truncated,
            dims_total,
            dims_truncated,
            callout_clusters_total,
            callout_clusters_truncated,
            entity_rows_total: res.entity_rows_total,
            entity_rows_omitted: !include_entities,
            trailing_hint,
            multi_frame: frames_out.map(|fr| fr.frame_count > 1),
            frames: frames_out.map(InspectFramesSection::from_frames),
            sub_views: frames_out
                .filter(|fr| !fr.sub_views.is_empty())
                .map(|fr| fr.sub_views.as_slice()),
            native,
        }
    }
}

/// Fast-path strongly-typed projection body for common small `--fields` subsets, avoiding
/// full-document serialization before [`crate::json_projection::project_fields`].
#[derive(Serialize)]
pub struct InspectProjectedBody<'a> {
    pub texts_total: usize,
    pub texts_truncated: bool,
    pub dims_total: usize,
    pub dims_truncated: bool,
    pub callout_clusters_total: usize,
    pub callout_clusters_truncated: bool,
    pub entity_rows_total: usize,
    pub grid_tables_total: usize,
    pub grid_tables_truncated: bool,
    pub stitched_tokens_total: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bbox: Option<&'a Option<BBoxDict>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sheet_bbox: Option<&'a BBoxDict>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub extents_bbox: Option<&'a BBoxDict>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub active_layout: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub visible_entities: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub texts: Option<&'a [TextItem]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dims: Option<&'a [DimItem]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub callout_clusters: Option<&'a [CalloutClusterItem]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title_block: Option<&'a Option<TitleBlockInfo>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub grid_tables: Option<&'a [GridTableItem]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub native_tables: Option<&'a [NativeTableItem]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub design_notes: Option<&'a [DesignNoteBlock]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub entity_rows: Option<&'a [EntityRow]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub multi_frame: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub degraded: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub degraded_reasons: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub degraded_hints: Option<Vec<Value>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub frames: Option<InspectFramesSection<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sub_views: Option<&'a [SubViewRegion]>,
}

impl<'a> InspectProjectedBody<'a> {
    /// Whether every requested key in `wanted` is satisfied directly by [`InspectProjectedBody`].
    pub fn supports_all(wanted: &HashSet<String>) -> bool {
        wanted.iter().all(|key| {
            matches!(
                key.as_str(),
                "bbox"
                    | "sheet_bbox"
                    | "extents_bbox"
                    | "active_layout"
                    | "visible_entities"
                    | "texts"
                    | "dims"
                    | "frames"
                    | "entity_rows"
                    | "title_block"
                    | "grid_tables"
                    | "design_notes"
                    | "native_tables"
                    | "callout_clusters"
            )
        })
    }

    pub fn from_inspect(
        res: &'a InspectOutput,
        frames_out: Option<&'a FramesOutput>,
        wanted: &HashSet<String>,
        full: bool,
        max_texts: usize,
        include_entities: bool,
    ) -> Self {
        let cap = if full { usize::MAX } else { max_texts };
        let wants = |k: &str| wanted.contains(k);
        let fr = frames_out.filter(|_| wants("frames"));
        let (degraded, degraded_reasons, degraded_hints) = match fr {
            Some(f) if f.degradation.degraded => (
                Some(true),
                Some(f.degradation.degraded_reasons.clone()),
                Some(degraded_hints_from_strings(&f.degradation.degraded_reasons)),
            ),
            _ => (None, None, None),
        };
        Self {
            texts_total: res.texts.len(),
            texts_truncated: res.texts.len() > cap,
            dims_total: res.dims.len(),
            dims_truncated: res.dims.len() > cap,
            callout_clusters_total: res.callout_clusters.len(),
            callout_clusters_truncated: res.callout_clusters.len() > cap,
            entity_rows_total: res.entity_rows_total,
            grid_tables_total: res.grid_tables_total,
            grid_tables_truncated: res.grid_tables_truncated,
            stitched_tokens_total: res.stitched_tokens_total,
            bbox: wants("bbox").then_some(&res.bbox),
            sheet_bbox: if wants("sheet_bbox") {
                res.sheet_bbox.as_ref()
            } else {
                None
            },
            extents_bbox: if wants("extents_bbox") {
                res.extents_bbox.as_ref()
            } else {
                None
            },
            active_layout: wants("active_layout").then_some(res.active_layout.as_str()),
            visible_entities: wants("visible_entities").then_some(res.visible_entities),
            texts: wants("texts").then(|| &res.texts[..res.texts.len().min(cap)]),
            dims: wants("dims").then(|| &res.dims[..res.dims.len().min(cap)]),
            callout_clusters: wants("callout_clusters")
                .then(|| &res.callout_clusters[..res.callout_clusters.len().min(cap)]),
            title_block: wants("title_block").then_some(&res.title_block),
            grid_tables: wants("grid_tables").then_some(res.grid_tables.as_slice()),
            native_tables: wants("native_tables").then_some(res.native_tables.as_slice()),
            design_notes: wants("design_notes").then_some(res.design_notes.as_slice()),
            entity_rows: (include_entities && wants("entity_rows"))
                .then_some(res.entity_rows.as_slice()),
            multi_frame: fr.map(|f| f.frame_count > 1),
            degraded,
            degraded_reasons,
            degraded_hints,
            frames: fr.map(InspectFramesSection::from_frames),
            sub_views: fr
                .filter(|f| !f.sub_views.is_empty())
                .map(|f| f.sub_views.as_slice()),
        }
    }
}

/// Top-level CLI `inspect --json` envelope (`{doc_id, inspect, preview, elicitation?, context_applied?}`).
///
/// Mirrors `doc_id` as the first key (always serialized, including `null`) and borrows
/// `elicitation` / `context_applied` directly without secondary `serde_json::to_value` clones.
#[derive(Serialize)]
pub struct InspectCliEnvelope<'a, I: Serialize> {
    pub doc_id: Option<&'a str>,
    pub inspect: I,
    pub preview: Option<&'a RenderOutcome>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub elicitation: Option<&'a ElicitationEnvelope>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context_applied: Option<&'a ContextAppliedOut>,
}

/// Strongly-typed body for `--layout all` multi-layout `inspect` responses inside [`ResponseEnvelope`].
#[derive(Serialize)]
pub struct MultiLayoutInspectBody<I: Serialize> {
    pub multi_layout: bool,
    pub active_layout: &'static str,
    pub layout_count: usize,
    pub layouts_inspected: Vec<I>,
    #[serde(flatten)]
    pub native: Option<InspectNativeEnrichments>,
}

/// Strongly-typed body for `--layout all` multi-layout `measure` / `loops` responses inside
/// [`ResponseEnvelope`].
#[derive(Serialize)]
pub struct MultiLayoutMeasureBody<L: Serialize = Value> {
    pub multi_layout: bool,
    pub active_layout: &'static str,
    pub layout_count: usize,
    pub total_net_area: Option<f64>,
    pub total_linear_length: Option<f64>,
    pub layouts_data: Vec<L>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total_net_area_unavailable_reason: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total_linear_length_unavailable_reason: Option<&'static str>,
}

/// Zero-copy strongly-typed body for single-layout `query` and `query --text` pages inside
/// [`ResponseEnvelope`].
#[derive(Serialize)]
pub struct QueryPageBody<'a, Row: Serialize> {
    pub active_layout: &'a str,
    pub units: &'a DrawingUnits,
    pub missing_shx_fonts: &'a [String],
    pub total: usize,
    pub offset: usize,
    pub returned: usize,
    pub truncated: bool,
    pub next_offset: Option<usize>,
    pub depth_truncated_count: usize,
    pub cycle_refs_count: usize,
    pub invalid_entities_skipped: usize,
    pub occluded_entities_count: usize,
    pub degraded: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub degraded_reasons: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub degraded_hints: Vec<Value>,
    pub entities: &'a [Row],
    #[serde(skip_serializing_if = "Option::is_none")]
    pub query: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hit_count: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub returned_hits: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hits: Option<&'a [Row]>,
}

impl<'a, Row: Serialize> QueryPageBody<'a, Row> {
    pub fn from_query_result(res: &'a QueryResult<Row>, pattern: Option<&'a str>) -> Self {
        let degraded_reasons = res.degraded_reasons.clone();
        let degraded_hints = degraded_hints_from_strings(&degraded_reasons);
        Self {
            active_layout: res.active_layout.as_str(),
            units: &res.units,
            missing_shx_fonts: res.missing_shx_fonts.as_slice(),
            total: res.total,
            offset: res.offset,
            returned: res.returned,
            truncated: res.truncated,
            next_offset: res.next_offset,
            depth_truncated_count: res.depth_truncated_count,
            cycle_refs_count: res.cycle_refs_count,
            invalid_entities_skipped: res.invalid_entities_skipped,
            occluded_entities_count: res.occluded_entities_count,
            degraded: res.degraded,
            degraded_reasons,
            degraded_hints,
            entities: res.entities.as_slice(),
            query: pattern,
            hit_count: pattern.map(|_| res.total),
            returned_hits: pattern.map(|_| res.returned),
            hits: pattern.map(|_| res.entities.as_slice()),
        }
    }
}

/// Zero-copy strongly-typed body for single-layout `query --instances` (including
/// `--include-blocks` without cloning block definitions into a `serde_json::Value` DOM)
/// inside [`ResponseEnvelope`].
#[derive(Serialize)]
pub struct BlockInstancesPageBody<'a, Row: Serialize> {
    pub active_layout: &'a str,
    pub units: &'a DrawingUnits,
    pub total: usize,
    pub offset: usize,
    pub returned: usize,
    pub truncated: bool,
    pub next_offset: Option<usize>,
    pub degraded: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub degraded_reasons: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub degraded_hints: Vec<Value>,
    pub instances: &'a [Row],
    #[serde(skip_serializing_if = "Option::is_none")]
    pub blocks: Option<&'a [BlockDefinitionOut]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dynamic_blocks: Option<&'a [DynamicBlockInstanceInfo]>,
}

impl<'a, Row: Serialize> BlockInstancesPageBody<'a, Row> {
    pub fn from_instances_result(
        res: &'a BlockInstancesResult<Row>,
        blocks: Option<&'a [BlockDefinitionOut]>,
        dynamic_blocks: Option<&'a [DynamicBlockInstanceInfo]>,
    ) -> Self {
        let degraded_reasons = res.degraded_reasons.clone();
        let degraded_hints = degraded_hints_from_strings(&degraded_reasons);
        Self {
            active_layout: res.active_layout.as_str(),
            units: &res.units,
            total: res.total,
            offset: res.offset,
            returned: res.returned,
            truncated: res.truncated,
            next_offset: res.next_offset,
            degraded: res.degraded,
            degraded_reasons,
            degraded_hints,
            instances: res.instances.as_slice(),
            blocks: blocks.or(res.blocks.as_deref()),
            dynamic_blocks: dynamic_blocks.or(res.dynamic_blocks.as_deref()),
        }
    }
}

/// Streaming wrapper for JSON-map query results (such as `--layout all` or `--with-axes`)
/// that appends `snapshot_version`, `blocks`, `dynamic_blocks`, and [`ContextEnvelope`]
/// directly to the serializer without cloning `blocks` or `dynamic_blocks` into a DOM tree.
#[derive(Serialize)]
pub struct QueryMapStreamingEnvelope<'a> {
    #[serde(flatten)]
    pub base: &'a Map<String, Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub snapshot_version: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub blocks: Option<&'a [BlockDefinitionOut]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dynamic_blocks: Option<&'a [DynamicBlockInstanceInfo]>,
    #[serde(flatten)]
    pub context: &'a ContextEnvelope,
}

/// Options controlling typed [`InspectBody`] / [`InspectProjectedBody`] formatting.
#[derive(Clone, Copy)]
pub struct InspectFormatOpts<'a> {
    pub frames_out: Option<&'a FramesOutput>,
    pub fields: Option<&'a str>,
    pub full: bool,
    pub max_texts: usize,
    pub include_entities: bool,
    pub native: Option<&'a InspectNativeEnrichments>,
}

/// Format an [`InspectOutput`] into a [`serde_json::Value`] via strongly-typed
/// [`ResponseEnvelope`] + [`InspectBody`] / [`InspectProjectedBody`], delegating arbitrary
/// `--fields` filtering to [`crate::json_projection::project_fields`].
pub fn format_inspect_typed_value(
    res: &InspectOutput,
    doc_id: Option<String>,
    opts: &InspectFormatOpts<'_>,
    context: ContextEnvelope,
) -> Value {
    if let Some(wanted) = crate::json_projection::parse_fields_set(opts.fields) {
        if InspectProjectedBody::supports_all(&wanted) {
            let projected = InspectProjectedBody::from_inspect(
                res,
                opts.frames_out,
                &wanted,
                opts.full,
                opts.max_texts,
                opts.include_entities,
            );
            let env = ResponseEnvelope::with_context(doc_id, projected, context);
            return serde_json::to_value(&env).unwrap_or_else(|_| serde_json::json!({}));
        }
    }
    let body = InspectBody::from_inspect(
        res,
        opts.frames_out,
        opts.full,
        opts.max_texts,
        opts.include_entities,
        opts.native,
    );
    let env = ResponseEnvelope::with_context(doc_id, body, context);
    let mut val = serde_json::to_value(&env).unwrap_or_else(|_| serde_json::json!({}));
    if let Some(csv) = opts.fields {
        crate::json_projection::project_fields(&mut val, csv);
    }
    val
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[derive(Serialize)]
    struct DummyBody {
        alpha: u32,
    }

    #[test]
    fn response_envelope_preserves_wire_key_order_and_null_doc_id() {
        let env = ResponseEnvelope::with_snapshot(
            None,
            Some("snap-1".to_string()),
            DummyBody { alpha: 7 },
            ContextEnvelope::default(),
        )
        .with_degraded_hints(Some(vec![json!({"reason_code": "unclassified"})]));
        let val = serde_json::to_value(&env).expect("serialize envelope");
        let keys: Vec<&str> = val
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(
            keys,
            vec!["snapshot_version", "ok", "doc_id", "alpha", "degraded_hints"]
        );
        assert_eq!(val["ok"], true);
        assert!(val["doc_id"].is_null());
        assert_eq!(val["snapshot_version"], "snap-1");
        assert_eq!(val["alpha"], 7);

        let no_snap = ResponseEnvelope::new(None, DummyBody { alpha: 3 });
        let no_snap_val = serde_json::to_value(&no_snap).expect("serialize no-snap envelope");
        let no_snap_keys: Vec<&str> = no_snap_val
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(no_snap_keys, vec!["ok", "doc_id", "alpha"]);
        assert!(no_snap_val["doc_id"].is_null());
    }

    #[test]
    fn inspect_cli_envelope_puts_doc_id_first_even_when_null() {
        let inner = ResponseEnvelope::new(None, DummyBody { alpha: 1 });
        let cli = InspectCliEnvelope {
            doc_id: None,
            inspect: &inner,
            preview: None,
            elicitation: None,
            context_applied: None,
        };
        let val = serde_json::to_value(&cli).expect("serialize cli envelope");
        let keys: Vec<&str> = val
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(keys, vec!["doc_id", "inspect", "preview"]);
        assert!(val["doc_id"].is_null());
    }

    #[test]
    fn multi_layout_measure_body_omits_none_reasons_and_fixed_point_doc_id() {
        let body = MultiLayoutMeasureBody::<Value> {
            multi_layout: true,
            active_layout: "all",
            layout_count: 2,
            total_net_area: None,
            total_linear_length: None,
            layouts_data: vec![],
            total_net_area_unavailable_reason: Some("mixed_layout_coordinate_systems"),
            total_linear_length_unavailable_reason: Some("not_computed_in_loops_mode"),
        };
        let env = ResponseEnvelope::new(Some("doc-42".to_string()), body);
        let mut val = serde_json::to_value(&env).expect("serialize measure body");
        let before = serde_json::to_string(&val).unwrap();
        crate::doc_identity::attach_agent_fields(&mut val, Some("doc-42"));
        let after = serde_json::to_string(&val).unwrap();
        assert_eq!(before, after, "ResponseEnvelope must be attach_agent_fields fixed point");
    }

    #[test]
    fn inspect_body_hint_placed_before_texts_when_truncated_and_fixed_point_degraded() {
        let mut doc = acadrust::CadDocument::new();
        for i in 0..5 {
            let mut t = acadrust::entities::Text::new();
            t.value = format!("ITEM_{i}");
            t.insertion_point = acadrust::types::Vector3::new(i as f64 * 10.0, 0.0, 0.0);
            t.height = 3.0;
            doc.add_entity(acadrust::EntityType::Text(t)).unwrap();
        }
        let mut res = crate::inspect_doc_rs(
            "synthetic.dxf",
            &doc,
            ProbeInfo::default(),
            "Model",
            false,
        )
        .expect("inspect synthetic doc");
        res.degraded = true;
        res.degraded_reasons = vec!["missing_xrefs(1)".to_string()];

        let body = InspectBody::from_inspect(&res, None, false, 2, false, None);
        let env = ResponseEnvelope::new(Some("tok-1".to_string()), body);
        let mut val = serde_json::to_value(&env).expect("serialize inspect envelope");
        let keys: Vec<&str> = val
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        let hint_pos = keys.iter().position(|&k| k == "hint").expect("hint present");
        let texts_pos = keys.iter().position(|&k| k == "texts").expect("texts present");
        assert_eq!(
            hint_pos + 1,
            texts_pos,
            "truncated summary hint must sit immediately before texts"
        );
        assert_eq!(val["texts"].as_array().unwrap().len(), 2);
        assert_eq!(val["texts_total"], 5);
        assert_eq!(val["texts_truncated"], true);

        let reasons_pos = keys
            .iter()
            .position(|&k| k == "degraded_reasons")
            .expect("degraded_reasons");
        let hints_pos = keys
            .iter()
            .position(|&k| k == "degraded_hints")
            .expect("degraded_hints");
        assert_eq!(reasons_pos + 1, hints_pos);

        let before = serde_json::to_string(&val).unwrap();
        crate::doc_identity::attach_agent_fields(&mut val, Some("tok-1"));
        let after = serde_json::to_string(&val).unwrap();
        assert_eq!(before, after, "InspectBody must be attach_agent_fields fixed point");
    }
}
