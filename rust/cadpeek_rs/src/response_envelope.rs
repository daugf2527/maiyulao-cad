//! Strongly-typed response envelopes for CAD read/write verbs (`inspect`, `query`, `measure`,
//! `render`, `audit`, `diff`, `annotate`).
//!
//! Guarantees uniform wire-JSON key ordering under `serde_json/preserve_order`
//! (optional `snapshot_version` -> `ok` -> `doc_id` (always emitted, including `null`) ->
//! flattened typed body -> inline `degraded_hints` directly after `degraded_reasons` ->
//! flattened `ContextEnvelope`) and enables zero-DOM streaming directly to stdout or single-pass
//! `serde_json::to_value` without intermediate `.as_object_mut()` mutations.

use std::collections::{BTreeMap, HashSet};
use std::fmt;

use cad_plugin_api::DynamicBlockInstanceInfo;
use serde::ser::{
    self, Impossible, SerializeMap, SerializeSeq, SerializeStruct, SerializeTuple,
    SerializeTupleStruct,
};
use serde::Serialize;
use serde_json::{Map, Value};

use crate::advanced_tables::{DiagonalHeaderInfo, OleTableItem, StitchedTableItem};
use crate::batch_frames::{
    DesignNoteCounts, FrameInfo, FrameReviewCandidate, FramesOutput, SubViewRegion,
};
use crate::block_defs::BlockDefinitionOut;
use crate::dim_audit::{DimAnchorAnomaly, DimChainAnomaly};
use crate::dimensions_scale::{
    CalibratedScale, CalloutClusterItem, DesignNoteBlock, DimItem, DynamicFieldItem, EntityRow,
    GridTableItem, InspectOutput, NativeTableItem, OtherLayoutHint, PaperLayoutSummary,
    TitleBlockInfo, UnitMismatchWarning, VerticalLabelItem,
};
use crate::doc_loader::ProbeInfo;
use crate::plugin_host::{
    AuditDomainPayload, AxisAnnotatedSlice, AxisGridSummary, SpatialPointLocator,
};
use crate::elicitation_eval::ContextEnvelope;
use crate::fidelity_ext::XrefStatusItem;
use crate::geometry_core::{BBoxDict, LayoutSummary, TextItem};
use crate::health_annotate::DrawingHealthReport;
use crate::native_enablers_bridge::{
    AuditNativeEnrichments, InspectNativeEnrichments, MeasureNativeEnrichments,
};
use crate::render::RenderOutcome;
use crate::scene_ir::{
    AreaCertainty, BlockInstancesResult, DrawingProperties, DrawingUnits, ExcludedNonplotLayer, NetAreaError,
    PaperSpaceMeasureBreakdown, QueryResult,
};
use crate::svg_labels::LabelsExportOutcome;
use crate::tiles::GeoDataInfo;
use crate::topology::{
    AreaCheckItem, AuditOutcome, DimAnomaly, LeaderBinding, ScaleCluster, TopologyLoop,
};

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

impl FramesOutput {
    /// Apply the output cap after frame detection and semantic analysis. Frame notes
    /// are extracted locally, but the indices refer to the sheet-wide note array.
    /// Each frame keeps the totals detection recorded and flags whether either list was cut.
    pub fn limit_inspect_notes(&mut self, full: bool, max_texts: usize) {
        let cap = if full { usize::MAX } else { max_texts };
        for frame in &mut self.frames {
            // A frame built outside detection carries no totals yet; its lists are uncut.
            let counts = &frame.design_note_counts;
            let notes_total = counts.design_notes_total.max(frame.design_notes.len());
            let indices_total =
                counts.design_note_indices_total.max(frame.design_note_indices.len());
            frame.design_notes.truncate(cap);
            frame.design_note_indices.retain(|&idx| idx < cap);
            frame.design_note_counts = DesignNoteCounts {
                design_notes_total: notes_total,
                design_notes_truncated: frame.design_notes.len() < notes_total,
                design_note_indices_total: indices_total,
                design_note_indices_truncated: frame.design_note_indices.len() < indices_total,
            };
        }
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
    #[serde(skip_serializing_if = "<[_]>::is_empty")]
    pub frame_review_candidates: &'a [FrameReviewCandidate],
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
            frame_review_candidates: fr.frame_review_candidates.as_slice(),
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
    pub excluded_outlier_clusters: usize,
    pub layouts: &'a [LayoutSummary],
    pub rich_other_layouts: &'a [LayoutSummary],
    #[serde(skip_serializing_if = "is_empty_slice")]
    pub other_layouts: &'a [OtherLayoutHint],
    pub entity_types: &'a BTreeMap<String, usize>,
    pub layers_counts: &'a BTreeMap<String, usize>,
    pub aci_counts: &'a BTreeMap<u16, usize>,
    pub linetype_counts: &'a BTreeMap<String, usize>,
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
    pub design_notes_total: usize,
    pub design_notes_truncated: bool,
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
        let design_notes_total = res.design_notes.len();
        let design_notes_truncated = design_notes_total > cap;

        let (hint, trailing_hint) = if full {
            (None, TrailingHint::default())
        } else if texts_truncated || design_notes_truncated {
            let mut msg = if texts_truncated {
                format!(
                    "Text summary capped at {max_texts} of {texts_total} texts. \
                     Use --max-texts / max_texts or --full / full to lift the summary cap. \
                     For paged text retrieval, query ANY_TEXT in the same layout from offset=0 \
                     and follow next_offset. {INSPECT_QUERY_HINT}"
                )
            } else {
                INSPECT_QUERY_HINT.to_owned()
            };
            if design_notes_truncated {
                msg.push_str(" Use --full to retrieve all design notes.");
            }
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
            excluded_outlier_clusters: res.excluded_outlier_clusters,
            layouts: res.layouts.as_slice(),
            rich_other_layouts: res.rich_other_layouts.as_slice(),
            other_layouts: res.other_layouts.as_slice(),
            entity_types: &res.entity_types,
            layers_counts: &res.layers_counts,
            aci_counts: &res.aci_counts,
            linetype_counts: &res.linetype_counts,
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
            design_notes: &res.design_notes[..design_notes_total.min(cap)],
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
            design_notes_total,
            design_notes_truncated,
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
    #[serde(skip_serializing_if = "Option::is_none")]
    pub design_notes_total: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub design_notes_truncated: Option<bool>,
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
                    | "design_notes_total"
                    | "design_notes_truncated"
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
        let note_counts = crate::json_projection::wants_design_notes(wanted);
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
            design_notes_total: note_counts.then_some(res.design_notes.len()),
            design_notes_truncated: note_counts.then_some(res.design_notes.len() > cap),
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
            design_notes: wants("design_notes")
                .then(|| &res.design_notes[..res.design_notes.len().min(cap)]),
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

/// Top-level CLI `inspect --json` envelope (`{doc_id, inspect, preview}`).
///
/// Mirrors `doc_id` as the first key (always serialized, including `null`).
/// `elicitation` / `context_applied` live only inside `inspect` (same shape as the
/// MCP `cad_inspect` and PyO3 response roots), never duplicated at this level.
#[derive(Serialize)]
pub struct InspectCliEnvelope<'a, I: Serialize> {
    pub doc_id: Option<&'a str>,
    pub inspect: I,
    pub preview: Option<&'a RenderOutcome>,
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
    /// Summary-level provenance reasons, such as a layout that set the saved unit aside.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub degraded_reasons: Vec<Value>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub degraded_hints: Vec<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub units_source: Option<&'static str>,
    #[serde(flatten)]
    pub native: Option<MeasureNativeEnrichments>,
}

impl<L: Serialize> MultiLayoutMeasureBody<L> {
    /// Attach optional `units_source = "context_verified"` and [`MeasureNativeEnrichments`]
    /// upfront without post-serialization JSON map mutation.
    pub fn with_measure_finalize(
        mut self,
        unit_from_context: bool,
        native: Option<MeasureNativeEnrichments>,
    ) -> Self {
        if unit_from_context {
            self.units_source = Some("context_verified");
        }
        self.native = native;
        self
    }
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
    #[serde(skip_serializing_if = "Option::is_none")]
    pub drawing_properties: Option<&'a DrawingProperties>,
    pub entities: &'a [Row],
    #[serde(skip_serializing_if = "Option::is_none")]
    pub query: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hit_count: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub returned_hits: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hits: Option<&'a [Row]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub axis_grid_summary: Option<AxisGridSummary>,
}

impl<'a, Row: Serialize> QueryPageBody<'a, Row> {
    pub fn from_query_result(res: &'a QueryResult<Row>, pattern: Option<&'a str>) -> Self {
        Self::from_query_result_mapped(res, res.entities.as_slice(), pattern)
    }

    /// Construct a [`QueryPageBody`] borrowing a transformed row slice (such as
    /// [`crate::plugin_host::WithAxisLocation`] items) so `--with-axes` and `--text` share the
    /// exact same zero-DOM slice for both `entities` and `hits`.
    pub fn from_query_result_mapped<Src>(
        res: &'a QueryResult<Src>,
        rows: &'a [Row],
        pattern: Option<&'a str>,
    ) -> Self {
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
            drawing_properties: res.drawing_properties.as_ref(),
            entities: rows,
            query: pattern,
            hit_count: pattern.map(|_| res.total),
            returned_hits: pattern.map(|_| res.returned),
            hits: pattern.map(|_| rows),
            axis_grid_summary: None,
        }
    }

    pub fn with_axis_grid_summary(mut self, summary: Option<AxisGridSummary>) -> Self {
        self.axis_grid_summary = summary;
        self
    }

    /// Record an optional enrichment failure (e.g. `with_axes_unavailable(...)`) directly on
    /// the typed body, keeping `degraded`, `degraded_reasons`, and `degraded_hints` in sync.
    pub fn push_degraded_reason(&mut self, reason: String) {
        self.degraded = true;
        if !self.degraded_reasons.iter().any(|r| r == &reason) {
            self.degraded_reasons.push(reason);
        }
        self.degraded_hints = degraded_hints_from_strings(&self.degraded_reasons);
    }
}

/// Zero-copy strongly-typed body for single-layout `query --instances` and `measure --instances`
/// (including `--include-blocks` and `--with-axes` without cloning into a `serde_json::Value`
/// DOM) inside [`ResponseEnvelope`].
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
    #[serde(skip_serializing_if = "Option::is_none")]
    pub drawing_properties: Option<&'a DrawingProperties>,
    pub instances: &'a [Row],
    #[serde(skip_serializing_if = "Option::is_none")]
    pub blocks: Option<&'a [BlockDefinitionOut]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dynamic_blocks: Option<&'a [DynamicBlockInstanceInfo]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub layout_selection_reason: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub units_source: Option<&'static str>,
    #[serde(flatten)]
    pub measure_native: Option<&'a MeasureNativeEnrichments>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub axis_grid_summary: Option<AxisGridSummary>,
}

impl<'a, Row: Serialize> BlockInstancesPageBody<'a, Row> {
    pub fn from_instances_result(
        res: &'a BlockInstancesResult<Row>,
        blocks: Option<&'a [BlockDefinitionOut]>,
        dynamic_blocks: Option<&'a [DynamicBlockInstanceInfo]>,
    ) -> Self {
        Self::from_instances_result_mapped(res, res.instances.as_slice(), blocks, dynamic_blocks)
    }

    /// Construct a [`BlockInstancesPageBody`] borrowing a transformed row slice (such as
    /// [`crate::plugin_host::WithAxisLocation`] items) for zero-DOM `--with-axes` responses.
    pub fn from_instances_result_mapped<Src>(
        res: &'a BlockInstancesResult<Src>,
        rows: &'a [Row],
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
            drawing_properties: res.drawing_properties.as_ref(),
            instances: rows,
            blocks: blocks.or(res.blocks.as_deref()),
            dynamic_blocks: dynamic_blocks.or(res.dynamic_blocks.as_deref()),
            layout_selection_reason: None,
            units_source: None,
            measure_native: None,
            axis_grid_summary: None,
        }
    }

    pub fn with_axis_grid_summary(mut self, summary: Option<AxisGridSummary>) -> Self {
        self.axis_grid_summary = summary;
        self
    }

    /// Record an optional enrichment failure (e.g. `with_axes_unavailable(...)`) directly on
    /// the typed body, keeping `degraded`, `degraded_reasons`, and `degraded_hints` in sync.
    pub fn push_degraded_reason(&mut self, reason: String) {
        self.degraded = true;
        if !self.degraded_reasons.iter().any(|r| r == &reason) {
            self.degraded_reasons.push(reason);
        }
        self.degraded_hints = degraded_hints_from_strings(&self.degraded_reasons);
    }

    pub fn with_measure_meta(
        mut self,
        layout_selection_reason: Option<&'a str>,
        unit_from_context: bool,
        measure_native: Option<&'a MeasureNativeEnrichments>,
    ) -> Self {
        self.layout_selection_reason = layout_selection_reason;
        if unit_from_context {
            self.units_source = Some("context_verified");
        }
        self.measure_native = measure_native;
        self
    }
}

/// Options assembling a strongly-typed [`AuditLayoutBody`] in one pass without DOM mutation.
pub struct AuditLayoutBodyOpts<'a> {
    pub res: &'a AuditOutcome,
    pub health: &'a DrawingHealthReport,
    pub domain: &'a str,
    pub domain_payload: &'a AuditDomainPayload,
    pub extra_degraded_reasons: &'a [String],
    pub max_anomalies: Option<usize>,
    pub item_axis_grid: Option<&'a dyn SpatialPointLocator>,
    pub axis_grid_summary: Option<AxisGridSummary>,
    pub native: Option<&'a AuditNativeEnrichments>,
    pub context: Option<&'a ContextEnvelope>,
    pub line_faces: Option<Value>,
    pub spec_audit: Option<Value>,
}

/// Zero-copy strongly-typed single-layout `audit` body preserving exact wire key order:
/// core [`AuditOutcome`] fields (with inline `degraded_hints` directly after `degraded_reasons`
/// and optional slice truncation / `axis_location` tagging) -> `dim_anomalies_total` ->
/// `dim_anomalies_truncated` -> `domain` -> `health` -> `aec`/`mcad` -> native enrichments ->
/// `context` -> `axis_grid_summary` -> `line_faces`.
#[derive(Serialize)]
pub struct AuditLayoutBody<'a> {
    pub active_layout: &'a str,
    pub layout_selection_reason: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub active_layout_per_tilemode: Option<&'a str>,
    pub units_source: &'a str,
    pub ucs_deg: f64,
    pub total_dims: usize,
    pub inferred_scale: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub inferred_scale_unavailable_reason: Option<&'a str>,
    pub scale_clusters: &'a [ScaleCluster],
    pub dim_anomalies: AxisAnnotatedSlice<'a, DimAnomaly>,
    pub dim_anchor_anomalies: AxisAnnotatedSlice<'a, DimAnchorAnomaly>,
    pub dim_anchor_anomalies_total: usize,
    pub dim_anchor_anomalies_truncated: bool,
    pub dim_chain_anomalies: AxisAnnotatedSlice<'a, DimChainAnomaly>,
    pub dim_chain_anomalies_total: usize,
    pub dim_chain_anomalies_truncated: bool,
    #[serde(skip_serializing_if = "is_empty_slice")]
    pub schematic_dim_notes: &'a [DimAnomaly],
    pub schematic_dim_notes_count: usize,
    pub drawing_regime: &'static str,
    pub leader_bindings: &'a [LeaderBinding],
    pub open_segments_processed: usize,
    pub stitched_open_cycles: usize,
    pub closed_loops_count: usize,
    pub clustered_loop_count: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub touching_hole_candidate_count: Option<std::num::NonZeroUsize>,
    pub overlay_shapes_count: usize,
    pub total_net_area_cad: Option<f64>,
    pub net_area_error: &'a NetAreaError,
    pub total_gross_area_cad: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total_net_area_cad_lower_bound: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total_gross_area_cad_lower_bound: Option<f64>,
    pub loops_incomplete: bool,
    pub degraded: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub degraded_reasons: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub degraded_hints: Vec<Value>,
    #[serde(skip_serializing_if = "is_empty_slice")]
    pub partial_reasons: &'a [String],
    #[serde(skip_serializing_if = "Option::is_none")]
    pub loop_work_used: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub loop_work_limit: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub loop_elapsed_ms: Option<u64>,
    pub area_certainty: &'a AreaCertainty,
    pub excluded_nonplot_layers: &'a [ExcludedNonplotLayer],
    pub top_loops: &'a [TopologyLoop],
    pub area_checks: &'a [AreaCheckItem],
    #[serde(skip_serializing_if = "Option::is_none")]
    pub area_m2_unavailable_reason: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub area_checks_unavailable_reason: Option<&'static str>,
    pub leaders_total: usize,
    pub leaders_truncated: bool,
    pub loops_total: usize,
    pub loops_truncated: bool,
    pub area_checks_truncated: bool,
    pub noding_skipped: bool,
    pub insunits: i16,
    pub insunits_name: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unit_mismatch_warning: Option<&'a UnitMismatchWarning>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub paper_space_breakdown: Option<&'a PaperSpaceMeasureBreakdown>,
    pub dim_anomalies_total: usize,
    pub dim_anomalies_truncated: bool,
    pub domain: &'a str,
    pub health: &'a DrawingHealthReport,
    #[serde(flatten)]
    pub domain_payload: &'a AuditDomainPayload,
    #[serde(flatten)]
    pub native: Option<&'a AuditNativeEnrichments>,
    #[serde(flatten)]
    pub context: Option<&'a ContextEnvelope>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub axis_grid_summary: Option<AxisGridSummary>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line_faces: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub spec_audit: Option<Value>,
}

impl<'a> AuditLayoutBody<'a> {
    pub fn from_opts(opts: AuditLayoutBodyOpts<'a>) -> Self {
        let res = opts.res;
        let dim_anomalies_total = res.dim_anomalies.len();
        let (dim_cap, dim_anomalies_truncated) = match opts.max_anomalies {
            Some(cap) => (dim_anomalies_total.min(cap), dim_anomalies_total > cap),
            None => (dim_anomalies_total, false),
        };
        let anchor_cap = opts
            .max_anomalies
            .map_or(res.dim_anchor_anomalies.len(), |c| {
                res.dim_anchor_anomalies.len().min(c)
            });
        let dim_anchor_anomalies_truncated = res.dim_anchor_anomalies_truncated
            || opts
                .max_anomalies
                .is_some_and(|c| res.dim_anchor_anomalies.len() > c);
        let chain_cap = opts
            .max_anomalies
            .map_or(res.dim_chain_anomalies.len(), |c| {
                res.dim_chain_anomalies.len().min(c)
            });
        let dim_chain_anomalies_truncated = res.dim_chain_anomalies_truncated
            || opts
                .max_anomalies
                .is_some_and(|c| res.dim_chain_anomalies.len() > c);

        let mut degraded = res.degradation.degraded;
        let mut degraded_reasons = res.degradation.degraded_reasons.clone();
        if !opts.extra_degraded_reasons.is_empty() {
            degraded = true;
            for reason in opts.extra_degraded_reasons {
                if !degraded_reasons.iter().any(|existing| existing == reason) {
                    degraded_reasons.push(reason.clone());
                }
            }
        }
        let degraded_hints = degraded_hints_from_strings(&degraded_reasons);

        Self {
            active_layout: res.active_layout.as_str(),
            layout_selection_reason: res.layout_selection_reason.as_str(),
            active_layout_per_tilemode: res.active_layout_per_tilemode.as_deref(),
            units_source: res.units_source.as_str(),
            ucs_deg: res.ucs_deg,
            total_dims: res.total_dims,
            inferred_scale: res.inferred_scale,
            inferred_scale_unavailable_reason: res.inferred_scale_unavailable_reason.as_deref(),
            scale_clusters: res.scale_clusters.as_slice(),
            dim_anomalies: AxisAnnotatedSlice::from_slice(
                &res.dim_anomalies[..dim_cap],
                opts.item_axis_grid,
            ),
            dim_anchor_anomalies: AxisAnnotatedSlice::from_slice(
                &res.dim_anchor_anomalies[..anchor_cap],
                opts.item_axis_grid,
            ),
            dim_anchor_anomalies_total: res.dim_anchor_anomalies_total,
            dim_anchor_anomalies_truncated,
            dim_chain_anomalies: AxisAnnotatedSlice::from_slice(
                &res.dim_chain_anomalies[..chain_cap],
                opts.item_axis_grid,
            ),
            dim_chain_anomalies_total: res.dim_chain_anomalies_total,
            dim_chain_anomalies_truncated,
            schematic_dim_notes: res.schematic_dim_notes.as_slice(),
            schematic_dim_notes_count: res.schematic_dim_notes_count,
            drawing_regime: res.drawing_regime,
            leader_bindings: res.leader_bindings.as_slice(),
            open_segments_processed: res.open_segments_processed,
            stitched_open_cycles: res.stitched_open_cycles,
            closed_loops_count: res.closed_loops_count,
            clustered_loop_count: res.clustered_loop_count,
            touching_hole_candidate_count: res.touching_hole_candidate_count,
            overlay_shapes_count: res.overlay_shapes_count,
            total_net_area_cad: res.total_net_area_cad,
            net_area_error: &res.net_area_error,
            total_gross_area_cad: res.total_gross_area_cad,
            total_net_area_cad_lower_bound: res.total_net_area_cad_lower_bound,
            total_gross_area_cad_lower_bound: res.total_gross_area_cad_lower_bound,
            loops_incomplete: res.loops_incomplete,
            degraded,
            degraded_reasons,
            degraded_hints,
            partial_reasons: res.partial_reasons.as_slice(),
            loop_work_used: res.loop_work_used,
            loop_work_limit: res.loop_work_limit,
            loop_elapsed_ms: res.loop_elapsed_ms,
            area_certainty: &res.area_certainty,
            excluded_nonplot_layers: res.excluded_nonplot_layers.as_slice(),
            top_loops: res.top_loops.as_slice(),
            area_checks: res.area_checks.as_slice(),
            area_m2_unavailable_reason: res.area_m2_unavailable_reason.as_deref(),
            area_checks_unavailable_reason: res.area_checks_unavailable_reason,
            leaders_total: res.leaders_total,
            leaders_truncated: res.leaders_truncated,
            loops_total: res.loops_total,
            loops_truncated: res.loops_truncated,
            area_checks_truncated: res.area_checks_truncated,
            noding_skipped: res.noding_skipped,
            insunits: res.insunits,
            insunits_name: res.insunits_name.as_str(),
            unit_mismatch_warning: res.unit_mismatch_warning.as_ref(),
            paper_space_breakdown: res.paper_space_breakdown.as_ref(),
            dim_anomalies_total,
            dim_anomalies_truncated,
            domain: opts.domain,
            health: opts.health,
            domain_payload: opts.domain_payload,
            native: opts.native,
            context: opts.context,
            axis_grid_summary: opts.axis_grid_summary,
            line_faces: opts.line_faces,
            spec_audit: opts.spec_audit,
        }
    }
}

/// Strongly-typed per-layout `audit` entry (`ok` without `doc_id`, carrying inline
/// `degraded_hints`) for `--layout all` `layouts_data` entries.
#[derive(Serialize)]
pub struct AuditLayoutItemEnvelope<'a> {
    pub ok: bool,
    #[serde(flatten)]
    pub body: AuditLayoutBody<'a>,
}

/// Strongly-typed body for `--layout all` multi-layout `audit` responses inside
/// [`ResponseEnvelope`].
#[derive(Serialize)]
pub struct MultiLayoutAuditBody<'a, L: Serialize> {
    pub multi_layout: bool,
    pub active_layout: &'static str,
    pub layout_count: usize,
    pub domain: &'a str,
    pub total_dims: usize,
    pub dim_anomalies_total: usize,
    pub dim_anchor_anomalies_total: usize,
    pub dim_chain_anomalies_total: usize,
    pub layouts_data: Vec<L>,
    #[serde(flatten)]
    pub native: Option<&'a AuditNativeEnrichments>,
}

/// Strongly-typed `"labels_json"` metadata attached to raster render outputs.
#[derive(Serialize)]
pub struct RenderLabelsSummary<'a> {
    pub out_json_path: &'a str,
    pub label_count: usize,
    pub image_width: u32,
    pub image_height: u32,
}

/// Flattened optional `"labels_json"` (and MCP-compat `"labels_count"`) extra for raster renders.
#[derive(Serialize)]
pub struct RenderLabelsExtra<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub labels_json: Option<RenderLabelsSummary<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub labels_count: Option<usize>,
}

impl<'a> RenderLabelsExtra<'a> {
    pub fn from_outcome(labels: Option<&'a LabelsExportOutcome>, include_count: bool) -> Self {
        match labels {
            Some(lo) => Self {
                labels_json: Some(RenderLabelsSummary {
                    out_json_path: lo.out_json_path.as_str(),
                    label_count: lo.label_count,
                    image_width: lo.image_width,
                    image_height: lo.image_height,
                }),
                labels_count: include_count.then_some(lo.label_count),
            },
            None => Self {
                labels_json: None,
                labels_count: None,
            },
        }
    }
}

/// Optional `line_faces` / `mixed_faces` payloads appended to `measure` responses.
#[derive(Default, Serialize)]
pub struct MeasureFacesExtra {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line_faces: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mixed_faces: Option<Value>,
}

/// Strongly-typed body for `measure --rooms` / `cad_measure(rooms=true)` inside
/// [`ResponseEnvelope`].
#[derive(Debug, Clone, Serialize)]
pub struct MeasureRoomsBody {
    pub active_layout: String,
    pub total: usize,
    pub returned: usize,
    pub truncated: bool,
    pub rooms_count: usize,
    pub rooms_total_area_m2: Option<f64>,
    pub rooms_meta: Value,
    pub rooms: Vec<Value>,
    /// `--limit` page of the window-selected door openings, paged independently of
    /// `rooms`. Paging is not degradation: it adds no `degraded_reasons`, and
    /// `rooms_meta.door_openings_truncated` keeps reporting collection loss only.
    pub door_openings_total: usize,
    pub door_openings_returned: usize,
    pub door_openings_truncated: bool,
    pub door_openings: Vec<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub room_reconciliation: Option<Value>,
    #[serde(skip)]
    pub human_summary: String,
    pub degraded: bool,
    pub degraded_reasons: Vec<String>,
    pub degraded_hints: Vec<Value>,
}

/// `measure --symbols` inside [`ResponseEnvelope`]. `total` and `returned` count groups.
/// The cursor counts field instances followed by one summary per unmatched legend.
#[derive(Debug, Clone, Serialize)]
pub struct MeasureSymbolsBody {
    pub active_layout: String,
    pub total: usize,
    pub returned: usize,
    pub returned_field_instances: usize,
    pub truncated: bool,
    pub next_offset: Option<usize>,
    pub legend_tables_found: usize,
    pub legend_templates_count: usize,
    pub unlabeled_clusters_count: usize,
    pub total_symbol_groups: usize,
    pub total_field_instances: usize,
    pub total_legend_excluded: usize,
    pub symbols: Vec<crate::symbol_takeoff::ExplodedSymbolGroup>,
    pub degraded: bool,
    pub degraded_reasons: Vec<String>,
    pub degraded_hints: Vec<Value>,
}

/// Trailing `"executed": true` receipt flag for mutating commands (`annotate`).
#[derive(Clone, Copy, Serialize)]
pub struct ExecutedFlag {
    pub executed: bool,
}

/// Zero-field extra placeholder for [`TypedAgentEnvelope`].
#[derive(Clone, Copy, Default)]
pub struct EmptyExtra;

impl Serialize for EmptyExtra {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_map(Some(0))?.end()
    }
}

/// Zero-allocation two-part flattened extra tuple for [`TypedAgentEnvelope`].
#[derive(Serialize)]
pub struct Chain2<A: Serialize, B: Serialize> {
    #[serde(flatten)]
    pub a: A,
    #[serde(flatten)]
    pub b: B,
}

/// Zero-allocation three-part flattened extra tuple for [`TypedAgentEnvelope`].
#[derive(Serialize)]
pub struct Chain3<A: Serialize, B: Serialize, C: Serialize> {
    #[serde(flatten)]
    pub a: A,
    #[serde(flatten)]
    pub b: B,
    #[serde(flatten)]
    pub c: C,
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

/// Zero-DOM serializer combinator wrapping any JSON-object-shaped `base: Base` (strongly-typed
/// outcome struct OR prebuilt `serde_json::Value::Object`) with:
/// - optional `doc_id` injection directly after `"ok"` (updating existing `doc_id` in place)
/// - live `"degraded_hints"` mirroring directly after `"degraded_reasons"` (dropping stale hints)
/// - optional `"units_source": "context_verified"` (and `"area_m2_confidence"`) override
/// - optional `snapshot_version` update/append
/// - zero-copy flattened appending of `extra: Extra` fields into the same JSON object.
pub struct TypedAgentEnvelope<'a, Base: Serialize, Extra: Serialize = EmptyExtra> {
    pub base: Base,
    pub extra: Extra,
    pub doc_id: Option<Option<&'a str>>,
    pub emit_degraded_hints: bool,
    pub snapshot_version: Option<&'a str>,
    pub mark_context_verified: bool,
}

impl<'a, Base: Serialize, Extra: Serialize> TypedAgentEnvelope<'a, Base, Extra> {
    /// Emit `doc_id` (directly after `ok`, including `null`), live `degraded_hints` (directly
    /// after `degraded_reasons`), and append `extra` fields.
    pub fn with_doc_id(base: Base, doc_id: Option<&'a str>, extra: Extra) -> Self {
        Self {
            base,
            extra,
            doc_id: Some(doc_id),
            emit_degraded_hints: true,
            snapshot_version: None,
            mark_context_verified: false,
        }
    }

    /// Emit live `degraded_hints` (directly after `degraded_reasons`) without injecting `doc_id`
    /// (for per-layout items inside `layouts_data`).
    pub fn hints_only(base: Base, extra: Extra) -> Self {
        Self {
            base,
            extra,
            doc_id: None,
            emit_degraded_hints: true,
            snapshot_version: None,
            mark_context_verified: false,
        }
    }

    /// Append `extra` fields directly onto `base` without modifying `doc_id` or `degraded_hints`
    /// (for non-agent-identity commands such as `axes`, `cross_check`, and `pmi`).
    pub fn append_only(base: Base, extra: Extra) -> Self {
        Self {
            base,
            extra,
            doc_id: None,
            emit_degraded_hints: false,
            snapshot_version: None,
            mark_context_verified: false,
        }
    }

    /// Ensure `snapshot_version` is written (updating in place if present in `base`, or
    /// appending before `extra` if absent).
    pub fn with_snapshot_version(mut self, snapshot_version: Option<&'a str>) -> Self {
        self.snapshot_version = snapshot_version;
        self
    }

    /// Mark `"units_source": "context_verified"` (and `"area_m2_confidence"` when
    /// `total_net_area_m2` is numeric) in stream order when `unit_from_context` is true.
    pub fn with_context_verified(mut self, unit_from_context: bool) -> Self {
        self.mark_context_verified = unit_from_context;
        self
    }

    /// Serialize this envelope into a [`serde_json::Value`] via wire-JSON text so `f32`
    /// fields preserve `ryu`'s exact 32-bit shortest decimal representation, matching CLI
    /// `serde_json::to_writer` output byte-for-byte.
    pub fn to_wire_value(&self) -> Result<Value, serde_json::Error> {
        to_wire_value(self)
    }
}

/// Serialize `value` into a [`serde_json::Value`] through wire-JSON text (`to_string` +
/// `from_str`) so `f32` fields (e.g. PDF `width_pt` / `height_pt`) preserve `ryu`'s exact
/// 32-bit shortest decimal representation instead of `serde_json::to_value`'s `f32 as f64`
/// widening drift (`1190.55_f32 -> 1190.550048828125`), keeping CLI and MCP byte-identical.
pub fn to_wire_value<T: Serialize + ?Sized>(value: &T) -> Result<Value, serde_json::Error> {
    let raw = serde_json::to_string(value)?;
    serde_json::from_str(&raw)
}

impl<Base: Serialize, Extra: Serialize> Serialize for TypedAgentEnvelope<'_, Base, Extra> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.base.serialize(TopLevelObjectInterceptor {
            inner: serializer,
            extra: &self.extra,
            doc_id: self.doc_id,
            emit_degraded_hints: self.emit_degraded_hints,
            snapshot_version: self.snapshot_version,
            mark_context_verified: self.mark_context_verified,
        })
    }
}

#[derive(Debug)]
struct ExtractErr(String);

impl fmt::Display for ExtractErr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ExtractErr {}

impl ser::Error for ExtractErr {
    fn custom<T: fmt::Display>(msg: T) -> Self {
        Self(msg.to_string())
    }
}

struct KeyExtractor;

impl serde::Serializer for KeyExtractor {
    type Ok = String;
    type Error = ExtractErr;
    type SerializeSeq = Impossible<String, ExtractErr>;
    type SerializeTuple = Impossible<String, ExtractErr>;
    type SerializeTupleStruct = Impossible<String, ExtractErr>;
    type SerializeTupleVariant = Impossible<String, ExtractErr>;
    type SerializeMap = Impossible<String, ExtractErr>;
    type SerializeStruct = Impossible<String, ExtractErr>;
    type SerializeStructVariant = Impossible<String, ExtractErr>;

    fn serialize_str(self, v: &str) -> Result<String, ExtractErr> {
        Ok(v.to_owned())
    }
    fn serialize_bool(self, _: bool) -> Result<String, ExtractErr> {
        Err(ExtractErr("non-string map key".into()))
    }
    fn serialize_i8(self, _: i8) -> Result<String, ExtractErr> {
        Err(ExtractErr("non-string map key".into()))
    }
    fn serialize_i16(self, _: i16) -> Result<String, ExtractErr> {
        Err(ExtractErr("non-string map key".into()))
    }
    fn serialize_i32(self, _: i32) -> Result<String, ExtractErr> {
        Err(ExtractErr("non-string map key".into()))
    }
    fn serialize_i64(self, _: i64) -> Result<String, ExtractErr> {
        Err(ExtractErr("non-string map key".into()))
    }
    fn serialize_u8(self, _: u8) -> Result<String, ExtractErr> {
        Err(ExtractErr("non-string map key".into()))
    }
    fn serialize_u16(self, _: u16) -> Result<String, ExtractErr> {
        Err(ExtractErr("non-string map key".into()))
    }
    fn serialize_u32(self, _: u32) -> Result<String, ExtractErr> {
        Err(ExtractErr("non-string map key".into()))
    }
    fn serialize_u64(self, _: u64) -> Result<String, ExtractErr> {
        Err(ExtractErr("non-string map key".into()))
    }
    fn serialize_f32(self, _: f32) -> Result<String, ExtractErr> {
        Err(ExtractErr("non-string map key".into()))
    }
    fn serialize_f64(self, _: f64) -> Result<String, ExtractErr> {
        Err(ExtractErr("non-string map key".into()))
    }
    fn serialize_char(self, v: char) -> Result<String, ExtractErr> {
        Ok(v.to_string())
    }
    fn serialize_bytes(self, _: &[u8]) -> Result<String, ExtractErr> {
        Err(ExtractErr("non-string map key".into()))
    }
    fn serialize_none(self) -> Result<String, ExtractErr> {
        Err(ExtractErr("non-string map key".into()))
    }
    fn serialize_some<T: ?Sized + Serialize>(self, value: &T) -> Result<String, ExtractErr> {
        value.serialize(self)
    }
    fn serialize_unit(self) -> Result<String, ExtractErr> {
        Err(ExtractErr("non-string map key".into()))
    }
    fn serialize_unit_struct(self, _: &'static str) -> Result<String, ExtractErr> {
        Err(ExtractErr("non-string map key".into()))
    }
    fn serialize_unit_variant(
        self,
        _: &'static str,
        _: u32,
        variant: &'static str,
    ) -> Result<String, ExtractErr> {
        Ok(variant.to_owned())
    }
    fn serialize_newtype_struct<T: ?Sized + Serialize>(
        self,
        _: &'static str,
        value: &T,
    ) -> Result<String, ExtractErr> {
        value.serialize(self)
    }
    fn serialize_newtype_variant<T: ?Sized + Serialize>(
        self,
        _: &'static str,
        _: u32,
        _: &'static str,
        _: &T,
    ) -> Result<String, ExtractErr> {
        Err(ExtractErr("non-string map key".into()))
    }
    fn serialize_seq(self, _: Option<usize>) -> Result<Self::SerializeSeq, ExtractErr> {
        Err(ExtractErr("non-string map key".into()))
    }
    fn serialize_tuple(self, _: usize) -> Result<Self::SerializeTuple, ExtractErr> {
        Err(ExtractErr("non-string map key".into()))
    }
    fn serialize_tuple_struct(
        self,
        _: &'static str,
        _: usize,
    ) -> Result<Self::SerializeTupleStruct, ExtractErr> {
        Err(ExtractErr("non-string map key".into()))
    }
    fn serialize_tuple_variant(
        self,
        _: &'static str,
        _: u32,
        _: &'static str,
        _: usize,
    ) -> Result<Self::SerializeTupleVariant, ExtractErr> {
        Err(ExtractErr("non-string map key".into()))
    }
    fn serialize_map(self, _: Option<usize>) -> Result<Self::SerializeMap, ExtractErr> {
        Err(ExtractErr("non-string map key".into()))
    }
    fn serialize_struct(
        self,
        _: &'static str,
        _: usize,
    ) -> Result<Self::SerializeStruct, ExtractErr> {
        Err(ExtractErr("non-string map key".into()))
    }
    fn serialize_struct_variant(
        self,
        _: &'static str,
        _: u32,
        _: &'static str,
        _: usize,
    ) -> Result<Self::SerializeStructVariant, ExtractErr> {
        Err(ExtractErr("non-string map key".into()))
    }
}

struct ReasonSeqCollector(Vec<Value>);

impl SerializeSeq for ReasonSeqCollector {
    type Ok = Option<Vec<Value>>;
    type Error = ExtractErr;

    fn serialize_element<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<(), ExtractErr> {
        let v = serde_json::to_value(value).unwrap_or(Value::Null);
        self.0.push(v);
        Ok(())
    }

    fn end(self) -> Result<Option<Vec<Value>>, ExtractErr> {
        Ok(Some(self.0))
    }
}

impl SerializeTuple for ReasonSeqCollector {
    type Ok = Option<Vec<Value>>;
    type Error = ExtractErr;

    fn serialize_element<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<(), ExtractErr> {
        let v = serde_json::to_value(value).unwrap_or(Value::Null);
        self.0.push(v);
        Ok(())
    }

    fn end(self) -> Result<Option<Vec<Value>>, ExtractErr> {
        Ok(Some(self.0))
    }
}

impl SerializeTupleStruct for ReasonSeqCollector {
    type Ok = Option<Vec<Value>>;
    type Error = ExtractErr;

    fn serialize_field<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<(), ExtractErr> {
        let v = serde_json::to_value(value).unwrap_or(Value::Null);
        self.0.push(v);
        Ok(())
    }

    fn end(self) -> Result<Option<Vec<Value>>, ExtractErr> {
        Ok(Some(self.0))
    }
}

struct IgnoreToNone<R>(R);

impl<R> SerializeSeq for IgnoreToNone<R> {
    type Ok = R;
    type Error = ExtractErr;
    fn serialize_element<T: ?Sized + Serialize>(&mut self, _: &T) -> Result<(), ExtractErr> {
        Ok(())
    }
    fn end(self) -> Result<R, ExtractErr> {
        Ok(self.0)
    }
}

impl<R> SerializeTuple for IgnoreToNone<R> {
    type Ok = R;
    type Error = ExtractErr;
    fn serialize_element<T: ?Sized + Serialize>(&mut self, _: &T) -> Result<(), ExtractErr> {
        Ok(())
    }
    fn end(self) -> Result<R, ExtractErr> {
        Ok(self.0)
    }
}

impl<R> SerializeTupleStruct for IgnoreToNone<R> {
    type Ok = R;
    type Error = ExtractErr;
    fn serialize_field<T: ?Sized + Serialize>(&mut self, _: &T) -> Result<(), ExtractErr> {
        Ok(())
    }
    fn end(self) -> Result<R, ExtractErr> {
        Ok(self.0)
    }
}

impl<R> ser::SerializeTupleVariant for IgnoreToNone<R> {
    type Ok = R;
    type Error = ExtractErr;
    fn serialize_field<T: ?Sized + Serialize>(&mut self, _: &T) -> Result<(), ExtractErr> {
        Ok(())
    }
    fn end(self) -> Result<R, ExtractErr> {
        Ok(self.0)
    }
}

impl<R> SerializeMap for IgnoreToNone<R> {
    type Ok = R;
    type Error = ExtractErr;
    fn serialize_key<T: ?Sized + Serialize>(&mut self, _: &T) -> Result<(), ExtractErr> {
        Ok(())
    }
    fn serialize_value<T: ?Sized + Serialize>(&mut self, _: &T) -> Result<(), ExtractErr> {
        Ok(())
    }
    fn end(self) -> Result<R, ExtractErr> {
        Ok(self.0)
    }
}

impl<R> SerializeStruct for IgnoreToNone<R> {
    type Ok = R;
    type Error = ExtractErr;
    fn serialize_field<T: ?Sized + Serialize>(
        &mut self,
        _: &'static str,
        _: &T,
    ) -> Result<(), ExtractErr> {
        Ok(())
    }
    fn end(self) -> Result<R, ExtractErr> {
        Ok(self.0)
    }
}

impl<R> ser::SerializeStructVariant for IgnoreToNone<R> {
    type Ok = R;
    type Error = ExtractErr;
    fn serialize_field<T: ?Sized + Serialize>(
        &mut self,
        _: &'static str,
        _: &T,
    ) -> Result<(), ExtractErr> {
        Ok(())
    }
    fn end(self) -> Result<R, ExtractErr> {
        Ok(self.0)
    }
}

struct ReasonSeqExtractor;

impl serde::Serializer for ReasonSeqExtractor {
    type Ok = Option<Vec<Value>>;
    type Error = ExtractErr;
    type SerializeSeq = ReasonSeqCollector;
    type SerializeTuple = ReasonSeqCollector;
    type SerializeTupleStruct = ReasonSeqCollector;
    type SerializeTupleVariant = IgnoreToNone<Option<Vec<Value>>>;
    type SerializeMap = IgnoreToNone<Option<Vec<Value>>>;
    type SerializeStruct = IgnoreToNone<Option<Vec<Value>>>;
    type SerializeStructVariant = IgnoreToNone<Option<Vec<Value>>>;

    fn serialize_seq(self, len: Option<usize>) -> Result<Self::SerializeSeq, ExtractErr> {
        Ok(ReasonSeqCollector(Vec::with_capacity(len.unwrap_or(0))))
    }
    fn serialize_tuple(self, len: usize) -> Result<Self::SerializeTuple, ExtractErr> {
        Ok(ReasonSeqCollector(Vec::with_capacity(len)))
    }
    fn serialize_tuple_struct(
        self,
        _: &'static str,
        len: usize,
    ) -> Result<Self::SerializeTupleStruct, ExtractErr> {
        Ok(ReasonSeqCollector(Vec::with_capacity(len)))
    }
    fn serialize_some<T: ?Sized + Serialize>(
        self,
        value: &T,
    ) -> Result<Option<Vec<Value>>, ExtractErr> {
        value.serialize(self)
    }
    fn serialize_newtype_struct<T: ?Sized + Serialize>(
        self,
        _: &'static str,
        value: &T,
    ) -> Result<Option<Vec<Value>>, ExtractErr> {
        value.serialize(self)
    }
    fn serialize_bool(self, _: bool) -> Result<Option<Vec<Value>>, ExtractErr> {
        Ok(None)
    }
    fn serialize_i8(self, _: i8) -> Result<Option<Vec<Value>>, ExtractErr> {
        Ok(None)
    }
    fn serialize_i16(self, _: i16) -> Result<Option<Vec<Value>>, ExtractErr> {
        Ok(None)
    }
    fn serialize_i32(self, _: i32) -> Result<Option<Vec<Value>>, ExtractErr> {
        Ok(None)
    }
    fn serialize_i64(self, _: i64) -> Result<Option<Vec<Value>>, ExtractErr> {
        Ok(None)
    }
    fn serialize_u8(self, _: u8) -> Result<Option<Vec<Value>>, ExtractErr> {
        Ok(None)
    }
    fn serialize_u16(self, _: u16) -> Result<Option<Vec<Value>>, ExtractErr> {
        Ok(None)
    }
    fn serialize_u32(self, _: u32) -> Result<Option<Vec<Value>>, ExtractErr> {
        Ok(None)
    }
    fn serialize_u64(self, _: u64) -> Result<Option<Vec<Value>>, ExtractErr> {
        Ok(None)
    }
    fn serialize_f32(self, _: f32) -> Result<Option<Vec<Value>>, ExtractErr> {
        Ok(None)
    }
    fn serialize_f64(self, _: f64) -> Result<Option<Vec<Value>>, ExtractErr> {
        Ok(None)
    }
    fn serialize_char(self, _: char) -> Result<Option<Vec<Value>>, ExtractErr> {
        Ok(None)
    }
    fn serialize_str(self, _: &str) -> Result<Option<Vec<Value>>, ExtractErr> {
        Ok(None)
    }
    fn serialize_bytes(self, _: &[u8]) -> Result<Option<Vec<Value>>, ExtractErr> {
        Ok(None)
    }
    fn serialize_none(self) -> Result<Option<Vec<Value>>, ExtractErr> {
        Ok(None)
    }
    fn serialize_unit(self) -> Result<Option<Vec<Value>>, ExtractErr> {
        Ok(None)
    }
    fn serialize_unit_struct(self, _: &'static str) -> Result<Option<Vec<Value>>, ExtractErr> {
        Ok(None)
    }
    fn serialize_unit_variant(
        self,
        _: &'static str,
        _: u32,
        _: &'static str,
    ) -> Result<Option<Vec<Value>>, ExtractErr> {
        Ok(None)
    }
    fn serialize_newtype_variant<T: ?Sized + Serialize>(
        self,
        _: &'static str,
        _: u32,
        _: &'static str,
        _: &T,
    ) -> Result<Option<Vec<Value>>, ExtractErr> {
        Ok(None)
    }
    fn serialize_tuple_variant(
        self,
        _: &'static str,
        _: u32,
        _: &'static str,
        _: usize,
    ) -> Result<Self::SerializeTupleVariant, ExtractErr> {
        Ok(IgnoreToNone(None))
    }
    fn serialize_map(self, _: Option<usize>) -> Result<Self::SerializeMap, ExtractErr> {
        Ok(IgnoreToNone(None))
    }
    fn serialize_struct(
        self,
        _: &'static str,
        _: usize,
    ) -> Result<Self::SerializeStruct, ExtractErr> {
        Ok(IgnoreToNone(None))
    }
    fn serialize_struct_variant(
        self,
        _: &'static str,
        _: u32,
        _: &'static str,
        _: usize,
    ) -> Result<Self::SerializeStructVariant, ExtractErr> {
        Ok(IgnoreToNone(None))
    }
}

struct IsNumberProbe;

impl serde::Serializer for IsNumberProbe {
    type Ok = bool;
    type Error = ExtractErr;
    type SerializeSeq = IgnoreToNone<bool>;
    type SerializeTuple = IgnoreToNone<bool>;
    type SerializeTupleStruct = IgnoreToNone<bool>;
    type SerializeTupleVariant = IgnoreToNone<bool>;
    type SerializeMap = IgnoreToNone<bool>;
    type SerializeStruct = IgnoreToNone<bool>;
    type SerializeStructVariant = IgnoreToNone<bool>;

    fn serialize_i8(self, _: i8) -> Result<bool, ExtractErr> {
        Ok(true)
    }
    fn serialize_i16(self, _: i16) -> Result<bool, ExtractErr> {
        Ok(true)
    }
    fn serialize_i32(self, _: i32) -> Result<bool, ExtractErr> {
        Ok(true)
    }
    fn serialize_i64(self, _: i64) -> Result<bool, ExtractErr> {
        Ok(true)
    }
    fn serialize_u8(self, _: u8) -> Result<bool, ExtractErr> {
        Ok(true)
    }
    fn serialize_u16(self, _: u16) -> Result<bool, ExtractErr> {
        Ok(true)
    }
    fn serialize_u32(self, _: u32) -> Result<bool, ExtractErr> {
        Ok(true)
    }
    fn serialize_u64(self, _: u64) -> Result<bool, ExtractErr> {
        Ok(true)
    }
    fn serialize_f32(self, _: f32) -> Result<bool, ExtractErr> {
        Ok(true)
    }
    fn serialize_f64(self, _: f64) -> Result<bool, ExtractErr> {
        Ok(true)
    }
    fn serialize_some<T: ?Sized + Serialize>(self, value: &T) -> Result<bool, ExtractErr> {
        value.serialize(self)
    }
    fn serialize_newtype_struct<T: ?Sized + Serialize>(
        self,
        _: &'static str,
        value: &T,
    ) -> Result<bool, ExtractErr> {
        value.serialize(self)
    }
    fn serialize_bool(self, _: bool) -> Result<bool, ExtractErr> {
        Ok(false)
    }
    fn serialize_char(self, _: char) -> Result<bool, ExtractErr> {
        Ok(false)
    }
    fn serialize_str(self, _: &str) -> Result<bool, ExtractErr> {
        Ok(false)
    }
    fn serialize_bytes(self, _: &[u8]) -> Result<bool, ExtractErr> {
        Ok(false)
    }
    fn serialize_none(self) -> Result<bool, ExtractErr> {
        Ok(false)
    }
    fn serialize_unit(self) -> Result<bool, ExtractErr> {
        Ok(false)
    }
    fn serialize_unit_struct(self, _: &'static str) -> Result<bool, ExtractErr> {
        Ok(false)
    }
    fn serialize_unit_variant(
        self,
        _: &'static str,
        _: u32,
        _: &'static str,
    ) -> Result<bool, ExtractErr> {
        Ok(false)
    }
    fn serialize_newtype_variant<T: ?Sized + Serialize>(
        self,
        _: &'static str,
        _: u32,
        _: &'static str,
        _: &T,
    ) -> Result<bool, ExtractErr> {
        Ok(false)
    }
    fn serialize_seq(self, _: Option<usize>) -> Result<Self::SerializeSeq, ExtractErr> {
        Ok(IgnoreToNone(false))
    }
    fn serialize_tuple(self, _: usize) -> Result<Self::SerializeTuple, ExtractErr> {
        Ok(IgnoreToNone(false))
    }
    fn serialize_tuple_struct(
        self,
        _: &'static str,
        _: usize,
    ) -> Result<Self::SerializeTupleStruct, ExtractErr> {
        Ok(IgnoreToNone(false))
    }
    fn serialize_tuple_variant(
        self,
        _: &'static str,
        _: u32,
        _: &'static str,
        _: usize,
    ) -> Result<Self::SerializeTupleVariant, ExtractErr> {
        Ok(IgnoreToNone(false))
    }
    fn serialize_map(self, _: Option<usize>) -> Result<Self::SerializeMap, ExtractErr> {
        Ok(IgnoreToNone(false))
    }
    fn serialize_struct(
        self,
        _: &'static str,
        _: usize,
    ) -> Result<Self::SerializeStruct, ExtractErr> {
        Ok(IgnoreToNone(false))
    }
    fn serialize_struct_variant(
        self,
        _: &'static str,
        _: u32,
        _: &'static str,
        _: usize,
    ) -> Result<Self::SerializeStructVariant, ExtractErr> {
        Ok(IgnoreToNone(false))
    }
}

struct AppendMap<'a, M>(&'a mut M);

impl<M: SerializeMap> SerializeMap for AppendMap<'_, M> {
    type Ok = ();
    type Error = M::Error;

    fn serialize_key<T: ?Sized + Serialize>(&mut self, key: &T) -> Result<(), M::Error> {
        self.0.serialize_key(key)
    }

    fn serialize_value<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<(), M::Error> {
        self.0.serialize_value(value)
    }

    fn serialize_entry<K: ?Sized + Serialize, V: ?Sized + Serialize>(
        &mut self,
        key: &K,
        value: &V,
    ) -> Result<(), M::Error> {
        self.0.serialize_entry(key, value)
    }

    fn end(self) -> Result<(), M::Error> {
        Ok(())
    }
}

impl<M: SerializeMap> SerializeStruct for AppendMap<'_, M> {
    type Ok = ();
    type Error = M::Error;

    fn serialize_field<T: ?Sized + Serialize>(
        &mut self,
        key: &'static str,
        value: &T,
    ) -> Result<(), M::Error> {
        self.0.serialize_entry(key, value)
    }

    fn end(self) -> Result<(), M::Error> {
        Ok(())
    }
}

struct AppendFieldsSerializer<'a, M> {
    map: &'a mut M,
}

impl<'a, M: SerializeMap> serde::Serializer for AppendFieldsSerializer<'a, M> {
    type Ok = ();
    type Error = M::Error;
    type SerializeSeq = Impossible<(), M::Error>;
    type SerializeTuple = Impossible<(), M::Error>;
    type SerializeTupleStruct = Impossible<(), M::Error>;
    type SerializeTupleVariant = Impossible<(), M::Error>;
    type SerializeMap = AppendMap<'a, M>;
    type SerializeStruct = AppendMap<'a, M>;
    type SerializeStructVariant = Impossible<(), M::Error>;

    fn serialize_map(self, _: Option<usize>) -> Result<Self::SerializeMap, M::Error> {
        Ok(AppendMap(self.map))
    }
    fn serialize_struct(
        self,
        _: &'static str,
        _: usize,
    ) -> Result<Self::SerializeStruct, M::Error> {
        Ok(AppendMap(self.map))
    }
    fn serialize_none(self) -> Result<(), M::Error> {
        Ok(())
    }
    fn serialize_some<T: ?Sized + Serialize>(self, value: &T) -> Result<(), M::Error> {
        value.serialize(self)
    }
    fn serialize_unit(self) -> Result<(), M::Error> {
        Ok(())
    }
    fn serialize_unit_struct(self, _: &'static str) -> Result<(), M::Error> {
        Ok(())
    }
    fn serialize_newtype_struct<T: ?Sized + Serialize>(
        self,
        _: &'static str,
        value: &T,
    ) -> Result<(), M::Error> {
        value.serialize(self)
    }
    fn serialize_bool(self, _: bool) -> Result<(), M::Error> {
        Err(ser::Error::custom("extra payload must be a struct or map"))
    }
    fn serialize_i8(self, _: i8) -> Result<(), M::Error> {
        Err(ser::Error::custom("extra payload must be a struct or map"))
    }
    fn serialize_i16(self, _: i16) -> Result<(), M::Error> {
        Err(ser::Error::custom("extra payload must be a struct or map"))
    }
    fn serialize_i32(self, _: i32) -> Result<(), M::Error> {
        Err(ser::Error::custom("extra payload must be a struct or map"))
    }
    fn serialize_i64(self, _: i64) -> Result<(), M::Error> {
        Err(ser::Error::custom("extra payload must be a struct or map"))
    }
    fn serialize_u8(self, _: u8) -> Result<(), M::Error> {
        Err(ser::Error::custom("extra payload must be a struct or map"))
    }
    fn serialize_u16(self, _: u16) -> Result<(), M::Error> {
        Err(ser::Error::custom("extra payload must be a struct or map"))
    }
    fn serialize_u32(self, _: u32) -> Result<(), M::Error> {
        Err(ser::Error::custom("extra payload must be a struct or map"))
    }
    fn serialize_u64(self, _: u64) -> Result<(), M::Error> {
        Err(ser::Error::custom("extra payload must be a struct or map"))
    }
    fn serialize_f32(self, _: f32) -> Result<(), M::Error> {
        Err(ser::Error::custom("extra payload must be a struct or map"))
    }
    fn serialize_f64(self, _: f64) -> Result<(), M::Error> {
        Err(ser::Error::custom("extra payload must be a struct or map"))
    }
    fn serialize_char(self, _: char) -> Result<(), M::Error> {
        Err(ser::Error::custom("extra payload must be a struct or map"))
    }
    fn serialize_str(self, _: &str) -> Result<(), M::Error> {
        Err(ser::Error::custom("extra payload must be a struct or map"))
    }
    fn serialize_bytes(self, _: &[u8]) -> Result<(), M::Error> {
        Err(ser::Error::custom("extra payload must be a struct or map"))
    }
    fn serialize_unit_variant(
        self,
        _: &'static str,
        _: u32,
        _: &'static str,
    ) -> Result<(), M::Error> {
        Err(ser::Error::custom("extra payload must be a struct or map"))
    }
    fn serialize_newtype_variant<T: ?Sized + Serialize>(
        self,
        _: &'static str,
        _: u32,
        _: &'static str,
        _: &T,
    ) -> Result<(), M::Error> {
        Err(ser::Error::custom("extra payload must be a struct or map"))
    }
    fn serialize_seq(self, _: Option<usize>) -> Result<Self::SerializeSeq, M::Error> {
        Err(ser::Error::custom("extra payload must be a struct or map"))
    }
    fn serialize_tuple(self, _: usize) -> Result<Self::SerializeTuple, M::Error> {
        Err(ser::Error::custom("extra payload must be a struct or map"))
    }
    fn serialize_tuple_struct(
        self,
        _: &'static str,
        _: usize,
    ) -> Result<Self::SerializeTupleStruct, M::Error> {
        Err(ser::Error::custom("extra payload must be a struct or map"))
    }
    fn serialize_tuple_variant(
        self,
        _: &'static str,
        _: u32,
        _: &'static str,
        _: usize,
    ) -> Result<Self::SerializeTupleVariant, M::Error> {
        Err(ser::Error::custom("extra payload must be a struct or map"))
    }
    fn serialize_struct_variant(
        self,
        _: &'static str,
        _: u32,
        _: &'static str,
        _: usize,
    ) -> Result<Self::SerializeStructVariant, M::Error> {
        Err(ser::Error::custom("extra payload must be a struct or map"))
    }
}

struct TopLevelObjectInterceptor<'a, S, Extra> {
    inner: S,
    extra: &'a Extra,
    doc_id: Option<Option<&'a str>>,
    emit_degraded_hints: bool,
    snapshot_version: Option<&'a str>,
    mark_context_verified: bool,
}

struct InterceptMap<'a, M, Extra> {
    map: M,
    extra: &'a Extra,
    doc_id: Option<Option<&'a str>>,
    doc_id_emitted: bool,
    emit_degraded_hints: bool,
    snapshot_version: Option<&'a str>,
    snapshot_emitted: bool,
    mark_context_verified: bool,
    units_source_emitted: bool,
    area_m2_is_number: bool,
    area_m2_confidence_emitted: bool,
    pending_key: Option<String>,
}

impl<'a, M: SerializeMap, Extra: Serialize> InterceptMap<'a, M, Extra> {
    fn emit_field<V: ?Sized + Serialize>(&mut self, key: &str, value: &V) -> Result<(), M::Error> {
        if self.emit_degraded_hints && key == crate::agent_hints::HINTS_FIELD {
            return Ok(());
        }
        if key == crate::doc_identity::DOC_ID_FIELD {
            if let Some(doc_id) = self.doc_id {
                self.doc_id_emitted = true;
                return self.map.serialize_entry(key, &doc_id);
            }
        }
        if key == "snapshot_version" {
            self.snapshot_emitted = true;
            if let Some(snap) = self.snapshot_version {
                return self.map.serialize_entry(key, snap);
            }
        }
        if self.mark_context_verified {
            if key == "units_source" {
                self.units_source_emitted = true;
                return self.map.serialize_entry(key, "context_verified");
            }
            if key == "total_net_area_m2" && value.serialize(IsNumberProbe).unwrap_or(false) {
                self.area_m2_is_number = true;
            }
            if key == "area_m2_confidence" && self.area_m2_is_number {
                self.area_m2_confidence_emitted = true;
                return self
                    .map
                    .serialize_entry(key, cad_plugin_api::CONFIDENCE_CONTEXT_VERIFIED);
            }
        }
        self.map.serialize_entry(key, value)?;
        if key == "ok" {
            if let Some(doc_id) = self.doc_id {
                if !self.doc_id_emitted {
                    self.doc_id_emitted = true;
                    self.map
                        .serialize_entry(crate::doc_identity::DOC_ID_FIELD, &doc_id)?;
                }
            }
        }
        if self.emit_degraded_hints && key == crate::agent_hints::REASONS_FIELD {
            if let Ok(Some(reasons)) = value.serialize(ReasonSeqExtractor) {
                let hints = crate::agent_hints::degraded_hints(&reasons);
                self.map
                    .serialize_entry(crate::agent_hints::HINTS_FIELD, &hints)?;
            }
        }
        Ok(())
    }

    fn finish(mut self) -> Result<M::Ok, M::Error> {
        if let Some(doc_id) = self.doc_id {
            if !self.doc_id_emitted {
                self.map
                    .serialize_entry(crate::doc_identity::DOC_ID_FIELD, &doc_id)?;
            }
        }
        if self.mark_context_verified {
            if !self.units_source_emitted {
                self.map
                    .serialize_entry("units_source", "context_verified")?;
            }
            if self.area_m2_is_number && !self.area_m2_confidence_emitted {
                self.map.serialize_entry(
                    "area_m2_confidence",
                    cad_plugin_api::CONFIDENCE_CONTEXT_VERIFIED,
                )?;
            }
        }
        if let Some(snap) = self.snapshot_version {
            if !self.snapshot_emitted {
                self.map.serialize_entry("snapshot_version", snap)?;
            }
        }
        self.extra.serialize(AppendFieldsSerializer {
            map: &mut self.map,
        })?;
        self.map.end()
    }
}

impl<M: SerializeMap, Extra: Serialize> SerializeStruct for InterceptMap<'_, M, Extra> {
    type Ok = M::Ok;
    type Error = M::Error;

    fn serialize_field<T: ?Sized + Serialize>(
        &mut self,
        key: &'static str,
        value: &T,
    ) -> Result<(), M::Error> {
        self.emit_field(key, value)
    }

    fn end(self) -> Result<M::Ok, M::Error> {
        self.finish()
    }
}

impl<M: SerializeMap, Extra: Serialize> SerializeMap for InterceptMap<'_, M, Extra> {
    type Ok = M::Ok;
    type Error = M::Error;

    fn serialize_key<T: ?Sized + Serialize>(&mut self, key: &T) -> Result<(), M::Error> {
        let k = key
            .serialize(KeyExtractor)
            .map_err(|e| ser::Error::custom(e.0))?;
        self.pending_key = Some(k);
        Ok(())
    }

    fn serialize_value<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<(), M::Error> {
        let key = self
            .pending_key
            .take()
            .ok_or_else(|| ser::Error::custom("serialize_value called without key"))?;
        self.emit_field(&key, value)
    }

    fn serialize_entry<K: ?Sized + Serialize, V: ?Sized + Serialize>(
        &mut self,
        key: &K,
        value: &V,
    ) -> Result<(), M::Error> {
        let k = key
            .serialize(KeyExtractor)
            .map_err(|e| ser::Error::custom(e.0))?;
        self.emit_field(&k, value)
    }

    fn end(self) -> Result<M::Ok, M::Error> {
        self.finish()
    }
}

impl<'a, S: serde::Serializer, Extra: Serialize> serde::Serializer
    for TopLevelObjectInterceptor<'a, S, Extra>
{
    type Ok = S::Ok;
    type Error = S::Error;
    type SerializeSeq = S::SerializeSeq;
    type SerializeTuple = S::SerializeTuple;
    type SerializeTupleStruct = S::SerializeTupleStruct;
    type SerializeTupleVariant = S::SerializeTupleVariant;
    type SerializeMap = InterceptMap<'a, S::SerializeMap, Extra>;
    type SerializeStruct = InterceptMap<'a, S::SerializeMap, Extra>;
    type SerializeStructVariant = S::SerializeStructVariant;

    fn serialize_map(self, _: Option<usize>) -> Result<Self::SerializeMap, S::Error> {
        let map = self.inner.serialize_map(None)?;
        Ok(InterceptMap {
            map,
            extra: self.extra,
            doc_id: self.doc_id,
            doc_id_emitted: false,
            emit_degraded_hints: self.emit_degraded_hints,
            snapshot_version: self.snapshot_version,
            snapshot_emitted: false,
            mark_context_verified: self.mark_context_verified,
            units_source_emitted: false,
            area_m2_is_number: false,
            area_m2_confidence_emitted: false,
            pending_key: None,
        })
    }

    fn serialize_struct(
        self,
        _: &'static str,
        _: usize,
    ) -> Result<Self::SerializeStruct, S::Error> {
        self.serialize_map(None)
    }

    fn serialize_some<T: ?Sized + Serialize>(self, value: &T) -> Result<S::Ok, S::Error> {
        value.serialize(self)
    }
    fn serialize_newtype_struct<T: ?Sized + Serialize>(
        self,
        _: &'static str,
        value: &T,
    ) -> Result<S::Ok, S::Error> {
        value.serialize(self)
    }
    fn serialize_bool(self, v: bool) -> Result<S::Ok, S::Error> {
        self.inner.serialize_bool(v)
    }
    fn serialize_i8(self, v: i8) -> Result<S::Ok, S::Error> {
        self.inner.serialize_i8(v)
    }
    fn serialize_i16(self, v: i16) -> Result<S::Ok, S::Error> {
        self.inner.serialize_i16(v)
    }
    fn serialize_i32(self, v: i32) -> Result<S::Ok, S::Error> {
        self.inner.serialize_i32(v)
    }
    fn serialize_i64(self, v: i64) -> Result<S::Ok, S::Error> {
        self.inner.serialize_i64(v)
    }
    fn serialize_u8(self, v: u8) -> Result<S::Ok, S::Error> {
        self.inner.serialize_u8(v)
    }
    fn serialize_u16(self, v: u16) -> Result<S::Ok, S::Error> {
        self.inner.serialize_u16(v)
    }
    fn serialize_u32(self, v: u32) -> Result<S::Ok, S::Error> {
        self.inner.serialize_u32(v)
    }
    fn serialize_u64(self, v: u64) -> Result<S::Ok, S::Error> {
        self.inner.serialize_u64(v)
    }
    fn serialize_f32(self, v: f32) -> Result<S::Ok, S::Error> {
        self.inner.serialize_f32(v)
    }
    fn serialize_f64(self, v: f64) -> Result<S::Ok, S::Error> {
        self.inner.serialize_f64(v)
    }
    fn serialize_char(self, v: char) -> Result<S::Ok, S::Error> {
        self.inner.serialize_char(v)
    }
    fn serialize_str(self, v: &str) -> Result<S::Ok, S::Error> {
        self.inner.serialize_str(v)
    }
    fn serialize_bytes(self, v: &[u8]) -> Result<S::Ok, S::Error> {
        self.inner.serialize_bytes(v)
    }
    fn serialize_none(self) -> Result<S::Ok, S::Error> {
        self.inner.serialize_none()
    }
    fn serialize_unit(self) -> Result<S::Ok, S::Error> {
        self.inner.serialize_unit()
    }
    fn serialize_unit_struct(self, name: &'static str) -> Result<S::Ok, S::Error> {
        self.inner.serialize_unit_struct(name)
    }
    fn serialize_unit_variant(
        self,
        name: &'static str,
        variant_index: u32,
        variant: &'static str,
    ) -> Result<S::Ok, S::Error> {
        self.inner
            .serialize_unit_variant(name, variant_index, variant)
    }
    fn serialize_newtype_variant<T: ?Sized + Serialize>(
        self,
        name: &'static str,
        variant_index: u32,
        variant: &'static str,
        value: &T,
    ) -> Result<S::Ok, S::Error> {
        self.inner
            .serialize_newtype_variant(name, variant_index, variant, value)
    }
    fn serialize_seq(self, len: Option<usize>) -> Result<Self::SerializeSeq, S::Error> {
        self.inner.serialize_seq(len)
    }
    fn serialize_tuple(self, len: usize) -> Result<Self::SerializeTuple, S::Error> {
        self.inner.serialize_tuple(len)
    }
    fn serialize_tuple_struct(
        self,
        name: &'static str,
        len: usize,
    ) -> Result<Self::SerializeTupleStruct, S::Error> {
        self.inner.serialize_tuple_struct(name, len)
    }
    fn serialize_tuple_variant(
        self,
        name: &'static str,
        variant_index: u32,
        variant: &'static str,
        len: usize,
    ) -> Result<Self::SerializeTupleVariant, S::Error> {
        self.inner
            .serialize_tuple_variant(name, variant_index, variant, len)
    }
    fn serialize_struct_variant(
        self,
        name: &'static str,
        variant_index: u32,
        variant: &'static str,
        len: usize,
    ) -> Result<Self::SerializeStructVariant, S::Error> {
        self.inner
            .serialize_struct_variant(name, variant_index, variant, len)
    }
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
            degraded_reasons: vec![],
            degraded_hints: vec![],
            units_source: None,
            native: None,
        };
        let env = ResponseEnvelope::new(Some("doc-42".to_string()), body);
        let mut val = serde_json::to_value(&env).expect("serialize measure body");
        for key in ["degraded_reasons", "degraded_hints", "units_source"] {
            assert!(
                val.get(key).is_none(),
                "empty summary provenance `{key}` must be omitted: {val}"
            );
        }
        let before = serde_json::to_string(&val).unwrap();
        crate::doc_identity::attach_agent_fields(&mut val, Some("doc-42"));
        let after = serde_json::to_string(&val).unwrap();
        assert_eq!(before, after, "ResponseEnvelope must be attach_agent_fields fixed point");
    }

    #[test]
    fn multi_layout_measure_body_serializes_summary_unit_conflict() {
        let reasons = vec![Value::from(crate::scene_ir::UNIT_CONTEXT_CONFLICT)];
        let hints = crate::agent_hints::degraded_hints(&reasons);
        assert_eq!(hints.len(), reasons.len(), "hints must mirror reasons one-to-one");
        assert_eq!(hints[0]["reason_code"], crate::scene_ir::UNIT_CONTEXT_CONFLICT);
        let body = MultiLayoutMeasureBody::<Value> {
            multi_layout: true,
            active_layout: "all",
            layout_count: 2,
            total_net_area: Some(12.5),
            total_linear_length: Some(3.0),
            layouts_data: vec![],
            total_net_area_unavailable_reason: None,
            total_linear_length_unavailable_reason: None,
            degraded_reasons: reasons.clone(),
            degraded_hints: hints.clone(),
            units_source: None,
            native: None,
        }
        // A conflicted summary must not claim the saved unit.
        .with_measure_finalize(false, None);
        let val = serde_json::to_value(&body).expect("serialize measure body");
        assert_eq!(val["degraded_reasons"], Value::Array(reasons));
        assert_eq!(val["degraded_hints"], Value::Array(hints));
        assert!(val.get("units_source").is_none(), "conflict must not claim units_source: {val}");
    }

    #[test]
    fn typed_agent_envelope_matches_attach_agent_fields_key_order_and_fixed_point() {
        #[derive(Serialize)]
        struct SampleOutcome {
            ok: bool,
            active_layout: &'static str,
            units_source: &'static str,
            total_net_area_m2: Option<f64>,
            degraded: bool,
            degraded_reasons: Vec<String>,
            tail: u32,
        }

        let sample = SampleOutcome {
            ok: true,
            active_layout: "Model",
            units_source: "insunits",
            total_net_area_m2: Some(12.5),
            degraded: true,
            degraded_reasons: vec!["missing_xrefs(1)".to_string()],
            tail: 9,
        };
        let env = TypedAgentEnvelope::with_doc_id(
            &sample,
            Some("doc-xyz"),
            Chain2 {
                a: ContextEnvelope::default(),
                b: ExecutedFlag { executed: true },
            },
        )
        .with_context_verified(true);

        let mut val = serde_json::to_value(&env).expect("serialize TypedAgentEnvelope");
        let keys: Vec<&str> = val
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(
            keys,
            vec![
                "ok",
                "doc_id",
                "active_layout",
                "units_source",
                "total_net_area_m2",
                "degraded",
                "degraded_reasons",
                "degraded_hints",
                "tail",
                "area_m2_confidence",
                "executed",
            ]
        );
        assert_eq!(val["doc_id"], "doc-xyz");
        assert_eq!(val["units_source"], "context_verified");
        assert_eq!(
            val["area_m2_confidence"],
            cad_plugin_api::CONFIDENCE_CONTEXT_VERIFIED
        );
        assert_eq!(val["degraded_hints"][0]["reason_code"], "missing_xrefs");
        assert_eq!(val["executed"], true);

        let before = serde_json::to_string(&val).unwrap();
        crate::doc_identity::attach_agent_fields(&mut val, Some("doc-xyz"));
        let after = serde_json::to_string(&val).unwrap();
        assert_eq!(
            before, after,
            "TypedAgentEnvelope must be a byte-identical attach_agent_fields fixed point"
        );
    }

    #[test]
    fn typed_agent_envelope_handles_empty_degraded_reasons_and_value_objects() {
        let raw = json!({
            "ok": true,
            "degraded": false,
            "degraded_reasons": [],
            "count": 4,
        });
        let env = TypedAgentEnvelope::with_doc_id(&raw, Some("tok-9"), EmptyExtra)
            .with_snapshot_version(Some("tok-9"));
        let mut val = serde_json::to_value(&env).expect("serialize value envelope");
        let keys: Vec<&str> = val
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(
            keys,
            vec![
                "ok",
                "doc_id",
                "degraded",
                "degraded_reasons",
                "degraded_hints",
                "count",
                "snapshot_version",
            ]
        );
        assert_eq!(val["degraded_hints"], json!([]));
        let before = serde_json::to_string(&val).unwrap();
        crate::doc_identity::attach_agent_fields(&mut val, Some("tok-9"));
        let after = serde_json::to_string(&val).unwrap();
        assert_eq!(before, after);
    }

    #[test]
    fn query_page_body_with_text_and_axes_shares_rows_without_dom_patching() {
        #[derive(Serialize)]
        struct FakeRow {
            x: f64,
            y: f64,
        }
        let qr = QueryResult {
            snapshot_version: Some("snap-q".to_string()),
            ok: true,
            active_layout: "Model".to_string(),
            units: crate::scene_ir::drawing_units_from_code(4),
            missing_shx_fonts: vec![],
            total: 1,
            offset: 0,
            returned: 1,
            truncated: false,
            next_offset: None,
            depth_truncated_count: 0,
            cycle_refs_count: 0,
            invalid_entities_skipped: 0,
            occluded_entities_count: 0,
            degraded: true,
            degraded_reasons: vec!["missing_shx_fonts(1)".to_string()],
            drawing_properties: None,
            entities: vec![FakeRow { x: 1.0, y: 2.0 }],
        };
        let body = QueryPageBody::from_query_result(&qr, Some("A")).with_axis_grid_summary(Some(
            AxisGridSummary {
                x_axes: 2,
                y_axes: 3,
                intersections: 6,
            },
        ));
        let env = ResponseEnvelope::with_snapshot(
            Some("snap-q".to_string()),
            Some("snap-q".to_string()),
            body,
            ContextEnvelope::default(),
        );
        let mut val = serde_json::to_value(&env).expect("serialize QueryPageBody");
        let keys: Vec<&str> = val
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(keys[0], "snapshot_version");
        assert_eq!(keys[1], "ok");
        assert_eq!(keys[2], "doc_id");
        assert_eq!(val["entities"], val["hits"]);
        assert_eq!(val["hit_count"], 1);
        assert_eq!(val["returned_hits"], 1);
        assert_eq!(val["axis_grid_summary"]["intersections"], 6);

        let before = serde_json::to_string(&val).unwrap();
        crate::doc_identity::attach_agent_fields(&mut val, Some("snap-q"));
        let after = serde_json::to_string(&val).unwrap();
        assert_eq!(before, after);
    }

    #[test]
    fn audit_layout_body_preserves_truncation_degraded_hints_and_fixed_point() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        std::fs::create_dir(tmp.path().join(".git")).expect("git boundary");
        let dxf_path = tmp.path().join("audit_body_test.dxf");
        let dxf = concat!(
            "0\nSECTION\n2\nHEADER\n9\n$INSUNITS\n70\n4\n0\nENDSEC\n",
            "0\nSECTION\n2\nENTITIES\n",
            "0\nLINE\n8\n0\n10\n0.0\n20\n0.0\n11\n100.0\n21\n0.0\n",
            "0\nLINE\n8\n0\n10\n100.0\n20\n0.0\n11\n100.0\n21\n50.0\n",
            "0\nLINE\n8\n0\n10\n100.0\n20\n50.0\n11\n0.0\n21\n50.0\n",
            "0\nLINE\n8\n0\n10\n0.0\n20\n50.0\n11\n0.0\n21\n0.0\n",
            "0\nENDSEC\n0\nEOF\n",
        );
        std::fs::write(&dxf_path, dxf).expect("write dxf");
        let file = dxf_path.to_str().expect("utf8 path");
        let (res, health) =
            crate::health_annotate::audit_with_health(file, "Model", false, None, &[], None)
                .expect("audit synthetic dxf");
        let domain_payload = AuditDomainPayload::default();
        let extra_reasons = vec!["synthetic_domain_note".to_string()];
        let body = AuditLayoutBody::from_opts(AuditLayoutBodyOpts {
            res: &res,
            health: &health,
            domain: "core",
            domain_payload: &domain_payload,
            extra_degraded_reasons: &extra_reasons,
            max_anomalies: Some(10),
            item_axis_grid: None,
            axis_grid_summary: Some(AxisGridSummary {
                x_axes: 1,
                y_axes: 2,
                intersections: 2,
            }),
            native: None,
            context: None,
            line_faces: None,
            spec_audit: None,
        });
        let env = ResponseEnvelope::new(Some("audit-tok-1".to_string()), body);
        let mut val = serde_json::to_value(&env).expect("serialize AuditLayoutBody");
        let keys: Vec<&str> = val
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(keys[0], "ok");
        assert_eq!(keys[1], "doc_id");
        let reasons_pos = keys
            .iter()
            .position(|&k| k == "degraded_reasons")
            .expect("degraded_reasons");
        let hints_pos = keys
            .iter()
            .position(|&k| k == "degraded_hints")
            .expect("degraded_hints");
        assert_eq!(reasons_pos + 1, hints_pos);
        assert_eq!(val["domain"], "core");
        assert_eq!(val["axis_grid_summary"]["intersections"], 2);

        let before = serde_json::to_string(&val).unwrap();
        crate::doc_identity::attach_agent_fields(&mut val, Some("audit-tok-1"));
        let after = serde_json::to_string(&val).unwrap();
        assert_eq!(
            before, after,
            "AuditLayoutBody must be a byte-identical attach_agent_fields fixed point"
        );
    }

    #[test]
    fn to_wire_value_preserves_f32_shortest_decimal_parity_with_cli_writer() {
        #[derive(Serialize)]
        struct PdfPageSample {
            ok: bool,
            width_pt: f32,
            height_pt: f32,
        }
        let sample = PdfPageSample {
            ok: true,
            width_pt: 1190.55_f32,
            height_pt: 841.89_f32,
        };
        let env = TypedAgentEnvelope::with_doc_id(&sample, Some("pdf-doc"), EmptyExtra);
        let cli_wire = serde_json::to_string(&env).expect("cli wire serialize");
        let mcp_val = env.to_wire_value().expect("mcp wire value");
        let mcp_wire = serde_json::to_string(&mcp_val).expect("mcp re-serialize");
        assert_eq!(cli_wire, mcp_wire);
        assert_eq!(mcp_val["width_pt"], json!(1190.55));
        assert_eq!(mcp_val["height_pt"], json!(841.89));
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
