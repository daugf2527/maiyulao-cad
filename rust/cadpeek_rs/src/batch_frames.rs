//! Pure-Rust multi-frame sheet detection, split export, and multi-core batch catalog.
//!
//! Provides:
//! - [`detect_frames_rs`]: Detect independent engineering drawing sheet frames (ModelSpace or layout),
//!   deduplicate concentric double borders, and extract per-frame title blocks & metadata.
//! - [`split_frames_export_rs`]: Export each detected frame to compressed JPEG (and optional vector PDF)
//!   plus a `frames.json` manifest.
//! - [`batch_catalog_rs`]: Parallel multi-core DWG/DXF indexing (`catalog.json`, UTF-8 BOM
//!   `catalog_summary.csv`, `catalog_search.jsonl`).
//! - [`search_catalog_rs`]: Instant offline cross-drawing search over `catalog_search.jsonl`.

use crate::bbox_overlap::{envelope, intersection_union};
use crate::pdf_export::{
    export_pdf_frame_crops, export_pdf_with_scale_bbox, PdfExportOpts, PdfFrameCrop,
    PdfFrameCropsOpts,
};
use crate::doc_loader::load_cached_doc;
use crate::{
    build_layer_states, compute_block_bboxes, detect_ucs_deg, entity_can_show, entity_is_visible,
    extract_design_notes_rs, extract_title_block_layered_rs, inspect_doc_rs, inspect_impl,
    load_cad_doc, maybe_trim_heap, resolve_active_layout, rot_xy, search_file_rs,
    BBoxDict, DesignNoteBlock, DimItem, GridTableItem, InspectOutput, LayerState, NativeTableItem,
    TextItem, TitleBlockInfo,
};
use acadrust::{CadDocument, DxfVersion, EntityType, Handle, Vector3};
use rayon::prelude::*;
use regex::{Regex, RegexBuilder};
use rstar::primitives::{GeomWithData, Rectangle};
use rstar::{Envelope, RTree, AABB};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::panic::{self, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

// ===========================================================================
// Public Output & Index Types
// ===========================================================================

#[derive(Serialize, Clone)]
pub struct SubViewRegion {
    pub sub_view_id: usize,
    pub frame_id: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub bbox: [f64; 4],
    pub width: f64,
    pub height: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inferred_scale: Option<f64>,
    pub entity_count: usize,
    pub text_count: usize,
    pub dims_count: usize,
}

#[derive(Serialize, Clone)]
pub struct FrameInfo {
    pub index: usize,
    pub bbox: [f64; 4],
    pub width: f64,
    pub height: f64,
    pub aspect_ratio: f64,
    pub source: String,
    pub layer: String,
    pub drawing_no: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub drawing_no_source: Option<&'static str>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub drawing_no_confidence: Option<&'static str>,
    pub drawing_title: Option<String>,
    pub text_count: usize,
    pub table_count: usize,
    #[serde(default)]
    pub dims_count: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub table_titles: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub table_indices: Vec<usize>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub design_notes: Vec<DesignNoteBlock>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub design_note_indices: Vec<usize>,
    #[serde(flatten)]
    pub design_note_counts: DesignNoteCounts,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inferred_scale: Option<f64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sub_views: Vec<SubViewRegion>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub sub_views_truncated: bool,
    #[serde(default, skip_serializing_if = "is_zero_usize")]
    pub total_sub_views_detected: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title_block: Option<TitleBlockInfo>,
}

/// A frame's own note and index counts before any output cap, so a `--fields frames`
/// reader can tell a short list from a cut one. Detection records the totals, so every
/// consumer of [`FramesOutput`] (CLI, MCP, PyO3, in-process) reports the same counts;
/// the inspect output cap only sets the `*_truncated` flags.
#[derive(Serialize, Clone, Default)]
pub struct DesignNoteCounts {
    #[serde(skip_serializing_if = "is_zero_usize")]
    pub design_notes_total: usize,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub design_notes_truncated: bool,
    #[serde(skip_serializing_if = "is_zero_usize")]
    pub design_note_indices_total: usize,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub design_note_indices_truncated: bool,
}

impl DesignNoteCounts {
    /// Totals of a frame's lists as detected, with nothing cut yet. Every `FrameInfo`
    /// constructor records them, so no consumer (detection, the smart-bbox fallback,
    /// split-frame export) can publish a list without its total.
    fn uncapped(notes: &[DesignNoteBlock], indices: &[usize]) -> Self {
        Self {
            design_notes_total: notes.len(),
            design_note_indices_total: indices.len(),
            ..Self::default()
        }
    }
}

fn is_zero_usize(v: &usize) -> bool {
    *v == 0
}

#[derive(Serialize, Clone)]
pub struct FramesOutput {
    pub ok: bool,
    pub file: String,
    pub active_layout: String,
    pub ucs_deg: f64,
    pub frame_count: usize,
    #[serde(default)]
    pub total_frames_detected: usize,
    #[serde(default)]
    pub frames_truncated: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub sub_views_truncated: bool,
    #[serde(default, skip_serializing_if = "is_zero_usize")]
    pub total_sub_views_detected: usize,
    pub frames: Vec<FrameInfo>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sub_views: Vec<SubViewRegion>,
    /// Sheet-sized candidates that were *not* published as frames, with the reason.
    /// Lets callers notice a sheet that was dropped instead of silently losing it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub frame_review_candidates: Vec<FrameReviewCandidate>,
    #[serde(flatten)]
    pub degradation: cad_kernel::DegradationMeta,
}

/// A sheet-sized rectangle that passed geometry/nesting filters but was excluded from
/// the published frame list because its own content and its structural peers did not
/// prove it is an independent sheet. Reported so a reviewer can confirm the exclusion.
#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct FrameReviewCandidate {
    pub bbox: [f64; 4],
    pub width: f64,
    pub height: f64,
    pub source: String,
    pub layer: String,
    pub text_count: usize,
    pub reason: &'static str,
}

#[derive(Serialize, Clone)]
pub struct SplitFrameExportItem {
    pub index: usize,
    pub bbox: [f64; 4],
    pub padded_bbox: [f64; 4],
    pub drawing_no: Option<String>,
    pub drawing_title: Option<String>,
    pub text_count: usize,
    pub table_count: usize,
    pub jpg_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub png_path: Option<String>,
    pub pdf_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cad_path: Option<String>,
    pub error: Option<String>,
    /// Diagnostics of this frame's raster image, such as `canonical_fill_fallback(n)`.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub raster_degraded_reasons: Vec<String>,
    pub frame: FrameInfo,
}

/// Files a previous split-frame export left in this directory that this manifest does not list
/// (#1447). They stay in place while the export that would supersede them failed, or could not
/// be removed; the next successful export into the directory retires `retained`.
#[derive(Serialize, Clone, Debug, Default, PartialEq, Eq)]
pub struct PreviousOutputs {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub retained: Vec<String>,
    /// The previous manifest could not be read, listed paths outside this directory, or left more
    /// stale files than one manifest tracks (the newest are kept in `retained`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unverified: bool,
}

#[derive(Serialize, Clone)]
pub struct SplitFramesOutcome {
    pub ok: bool,
    pub file: String,
    pub out_dir: String,
    pub active_layout: String,
    pub ucs_deg: f64,
    pub frame_count: usize,
    #[serde(default)]
    pub total_frames_detected: usize,
    #[serde(default)]
    pub frames_truncated: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub frame_review_candidates: Vec<FrameReviewCandidate>,
    pub frames_json_path: String,
    pub combined_pdf_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pdf_missing_glyphs: Option<crate::render::MissingGlyphsReport>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pdf_degraded_reasons: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_outputs: Option<PreviousOutputs>,
    pub items: Vec<SplitFrameExportItem>,
}

#[derive(Serialize, Clone)]
pub struct UnifiedFramesOutcome {
    pub ok: bool,
    pub file: String,
    pub active_layout: String,
    pub ucs_deg: f64,
    pub frame_count: usize,
    #[serde(default)]
    pub total_frames_detected: usize,
    #[serde(default)]
    pub frames_truncated: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub frame_review_candidates: Vec<FrameReviewCandidate>,
    pub frames: Vec<FrameInfo>,
    pub out_dir: Option<String>,
    pub frames_json_path: Option<String>,
    pub combined_pdf_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pdf_missing_glyphs: Option<crate::render::MissingGlyphsReport>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pdf_degraded_reasons: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_outputs: Option<PreviousOutputs>,
    pub items: Vec<SplitFrameExportItem>,
    /// The combined PDF the split exporter wrote into `out_dir` (`frames_all.pdf`), which the
    /// `out_dir` manifest keeps as its owner record. `combined_pdf_path` may instead name a
    /// caller-chosen `export_pdf_path`; a rewrite of that manifest must not record it there, or
    /// the next export can no longer retire `frames_all.pdf` (#1447).
    #[serde(skip)]
    pub(crate) manifest_combined_pdf_path: Option<String>,
}

#[derive(Serialize, Clone)]
pub struct CatalogEntry {
    pub index: usize,
    pub file: String,
    pub file_name: String,
    pub rel_path: String,
    pub size_kb: f64,
    pub version: Option<String>,
    pub ok: bool,
    pub doc_id: Option<String>,
    pub error: Option<String>,
    pub active_layout: String,
    pub visible_entities: usize,
    pub text_count: usize,
    pub table_count: usize,
    pub frame_count: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame_error: Option<String>,
    pub design_note_count: usize,
    pub title_block: Option<TitleBlockInfo>,
    pub table_titles: Vec<String>,
    pub design_notes_preview: Vec<String>,
    pub needs_oda_fallback: bool,
    pub elapsed_ms: Option<u64>,
    pub keywords: Vec<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct SkippedDirEntry {
    pub path: String,
    pub error: String,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct FailedSearchFile {
    pub rel_path: String,
    pub file: String,
    pub error: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct CatalogFileChecksum {
    pub bytes: u64,
    pub xxh3_128: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct CatalogIntegrityManifest {
    pub generation_id: String,
    pub build_id: String,
    pub catalog_search_jsonl: CatalogFileChecksum,
    pub catalog_summary_csv: CatalogFileChecksum,
}

#[derive(Serialize, Clone)]
struct CatalogIndexFile {
    ok: bool,
    generated_at_unix_s: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    manifest: Option<CatalogIntegrityManifest>,
    input_dir: String,
    total_files: usize,
    succeeded: usize,
    failed: usize,
    elapsed_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    skipped_dirs: Vec<SkippedDirEntry>,
    #[serde(flatten)]
    degradation: cad_kernel::DegradationMeta,
    entries: Vec<CatalogEntry>,
}

#[derive(Serialize, Clone, Debug)]
pub struct BatchCatalogOutcome {
    pub ok: bool,
    pub input_dir: String,
    pub out_dir: String,
    pub total_files: usize,
    pub succeeded: usize,
    pub failed: usize,
    pub elapsed_ms: Option<u64>,
    pub catalog_json_path: String,
    pub catalog_csv_path: String,
    pub catalog_jsonl_path: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub generation_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manifest: Option<CatalogIntegrityManifest>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project_graph: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skipped_dirs: Vec<SkippedDirEntry>,
    #[serde(flatten)]
    pub degradation: cad_kernel::DegradationMeta,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct SearchableTable {
    pub title: Option<String>,
    pub rows: Vec<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct CatalogSearchRecord {
    pub file: String,
    pub rel_path: String,
    pub drawing_no: Option<String>,
    pub drawing_title: Option<String>,
    pub ok: bool,
    pub title_block_fields: Vec<(String, String)>,
    pub tables: Vec<SearchableTable>,
    pub design_notes: Vec<String>,
    pub texts: Vec<String>,
}

#[derive(Serialize, Clone, Debug)]
pub struct CatalogFieldMatch {
    pub source: String,
    pub field: Option<String>,
    pub snippet: String,
    pub score: u32,
}

#[derive(Serialize, Clone, Debug)]
pub struct CatalogSearchHit {
    pub file: String,
    pub rel_path: String,
    pub drawing_no: Option<String>,
    pub drawing_title: Option<String>,
    pub source: String,
    pub score: u32,
    pub hit_count: usize,
    pub matched_snippet: String,
    pub matches: Vec<CatalogFieldMatch>,
}

#[derive(Serialize, Clone, Debug)]
pub struct CatalogSearchOutput {
    pub ok: bool,
    pub catalog_dir: String,
    pub query: String,
    pub is_regex: bool,
    pub total_drawings_searched: usize,
    pub matched_drawings: usize,
    pub total_hits: usize,
    pub offset: usize,
    pub limit: usize,
    pub truncated: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_offset: Option<usize>,
    #[serde(default, skip_serializing_if = "is_zero_usize")]
    pub failed_drawings: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failed_files: Vec<FailedSearchFile>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skipped_dirs: Vec<SkippedDirEntry>,
    #[serde(flatten)]
    pub degradation: cad_kernel::DegradationMeta,
    pub results: Vec<CatalogSearchHit>,
}

// ===========================================================================
// Geometry & Formatting Helpers
// ===========================================================================

#[derive(Clone, Debug)]
struct FrameCandidate {
    bbox: (f64, f64, f64, f64),
    source: String,
    layer: String,
}

fn round_bbox_array(bb: (f64, f64, f64, f64)) -> [f64; 4] {
    crate::geometry_core::round_bbox4_like_inspect(bb.into())
}

/// Published frame geometry on the shared `inspect` bbox contract (#889): each axis keeps its
/// own precision, bounds round outward, and width/height come from the published bounds, so a
/// thin frame never reports a zero extent and `bbox[0] + width == bbox[2]`.
fn published_frame_geometry(bb: (f64, f64, f64, f64)) -> ([f64; 4], f64, f64) {
    let d = crate::geometry_core::BBoxDict::from_bounds(bb.0, bb.1, bb.2, bb.3);
    ([d.xmin, d.ymin, d.xmax, d.ymax], d.width, d.height)
}

fn bbox_area(b: (f64, f64, f64, f64)) -> f64 {
    envelope(b).area()
}

fn intersection_area(a: (f64, f64, f64, f64), b: (f64, f64, f64, f64)) -> f64 {
    envelope(a).intersection_area(&envelope(b))
}

fn box_iou(inter: f64, union: f64, min_union: f64) -> f64 {
    if inter <= 0.0 || union <= min_union { 0.0 } else { inter / union }
}

fn coincident_table_iou(frame: [f64; 4], table: [f64; 4]) -> f64 {
    let (inter, union) = intersection_union(frame, table, 0.0);
    box_iou(inter, union, 0.0)
}

fn is_rect_vertices(pts: &[(f64, f64)]) -> Option<(f64, f64, f64, f64)> {
    if pts.len() < 4 || pts.len() > 6 {
        return None;
    }
    let mut xmin = f64::INFINITY;
    let mut ymin = f64::INFINITY;
    let mut xmax = f64::NEG_INFINITY;
    let mut ymax = f64::NEG_INFINITY;
    for &(x, y) in pts {
        if !x.is_finite() || !y.is_finite() {
            return None;
        }
        xmin = xmin.min(x);
        ymin = ymin.min(y);
        xmax = xmax.max(x);
        ymax = ymax.max(y);
    }
    let w = xmax - xmin;
    let h = ymax - ymin;
    let eps = f64::MIN_POSITIVE * 1e16;
    if w <= eps || h <= eps {
        return None;
    }
    let tol = w.max(h) * 0.015;
    let mut corner_hits = [false; 4];
    for &(x, y) in pts {
        let on_l = (x - xmin).abs() <= tol;
        let on_r = (x - xmax).abs() <= tol;
        let on_b = (y - ymin).abs() <= tol;
        let on_t = (y - ymax).abs() <= tol;
        if !(on_l || on_r) || !(on_b || on_t) {
            return None;
        }
        if on_l && on_b {
            corner_hits[0] = true;
        } else if on_r && on_b {
            corner_hits[1] = true;
        } else if on_r && on_t {
            corner_hits[2] = true;
        } else if on_l && on_t {
            corner_hits[3] = true;
        }
    }
    if corner_hits.iter().all(|&b| b) {
        Some((xmin, ymin, xmax, ymax))
    } else {
        None
    }
}

/// Optional domain hooks for localized border names and title-block CSV role columns,
/// keeping `batch_frames.rs` strictly zero-lexicon and with no imports from the domain modules.
pub type BorderNameHintFn = fn(&str) -> bool;
pub type FrameTbCsvRolesFn = fn(Option<&TitleBlockInfo>) -> [String; 8];

static BORDER_NAME_HINT_HOOK: std::sync::OnceLock<BorderNameHintFn> = std::sync::OnceLock::new();
static FRAME_TB_CSV_ROLES_HOOK: std::sync::OnceLock<FrameTbCsvRolesFn> = std::sync::OnceLock::new();

pub fn register_frame_domain_hooks(border_hint: BorderNameHintFn, tb_roles: FrameTbCsvRolesFn) {
    let _ = BORDER_NAME_HINT_HOOK.set(border_hint);
    let _ = FRAME_TB_CSV_ROLES_HOOK.set(tb_roles);
}

#[inline]
fn is_localized_border_name(name_lower: &str) -> bool {
    if crate::domain_lexicons_disabled() {
        return false;
    }
    crate::ensure_domain_hooks_registered();
    BORDER_NAME_HINT_HOOK.get().is_some_and(|f| f(name_lower))
}

#[inline]
fn extract_tb_csv_roles(tb: Option<&TitleBlockInfo>) -> [String; 8] {
    if !crate::domain_lexicons_disabled() {
        crate::ensure_domain_hooks_registered();
        if let Some(f) = FRAME_TB_CSV_ROLES_HOOK.get() {
            return f(tb);
        }
    }
    [
        tb.and_then(|t| t.drawing_no.clone()).unwrap_or_default(),
        tb.and_then(|t| t.drawing_title.clone()).unwrap_or_default(),
        tb.and_then(|t| t.project.clone()).unwrap_or_default(),
        String::new(),
        String::new(),
        String::new(),
        tb.and_then(|t| t.date.clone()).unwrap_or_default(),
        tb.and_then(|t| t.scale.clone()).unwrap_or_default(),
    ]
}

/// Check whether a block definition contains border-like lines/polylines along its bbox perimeter,
/// traversing nested block definitions through the single `cad_kernel::expander::SceneWalker`.
fn block_looks_like_border(
    doc: &CadDocument,
    bname: &str,
    local_bbox: (f64, f64, f64, f64),
    layer_states: &HashMap<String, LayerState>,
    parent_layer: &str,
) -> bool {
    if bname.is_empty() || cad_kernel::resolve_block_record(doc, bname).is_none() {
        return false;
    }
    let (bx0, by0, bx1, by1) = local_bbox;
    let bw = bx1 - bx0;
    let bh = by1 - by0;
    let dim_eps = f64::MIN_POSITIVE * 1e16;
    if bw <= dim_eps || bh <= dim_eps {
        return false;
    }
    struct BorderSink {
        bx0: f64,
        by0: f64,
        bx1: f64,
        by1: f64,
        bw: f64,
        bh: f64,
        tol_x: f64,
        tol_y: f64,
        hits: [bool; 4], // left, right, bottom, top
        matched_full: bool,
    }
    impl BorderSink {
        fn check_seg(&mut self, x1: f64, y1: f64, x2: f64, y2: f64) {
            let len = (x2 - x1).hypot(y2 - y1);
            if (y1 - y2).abs() <= self.tol_y * 0.5 && len >= self.bw * 0.5 {
                let ym = 0.5 * (y1 + y2);
                if (ym - self.by0).abs() <= self.tol_y {
                    self.hits[2] = true;
                }
                if (ym - self.by1).abs() <= self.tol_y {
                    self.hits[3] = true;
                }
            }
            if (x1 - x2).abs() <= self.tol_x * 0.5 && len >= self.bh * 0.5 {
                let xm = 0.5 * (x1 + x2);
                if (xm - self.bx0).abs() <= self.tol_x {
                    self.hits[0] = true;
                }
                if (xm - self.bx1).abs() <= self.tol_x {
                    self.hits[1] = true;
                }
            }
        }

        fn check_poly_pts(&mut self, pts: &[(f64, f64)], closed: bool) {
            if pts.len() < 4 {
                return;
            }
            let mut xmin = f64::INFINITY;
            let mut ymin = f64::INFINITY;
            let mut xmax = f64::NEG_INFINITY;
            let mut ymax = f64::NEG_INFINITY;
            for &(x, y) in pts {
                xmin = xmin.min(x);
                ymin = ymin.min(y);
                xmax = xmax.max(x);
                ymax = ymax.max(y);
            }
            if (xmax - xmin) >= self.bw * 0.85 && (ymax - ymin) >= self.bh * 0.85 {
                self.matched_full = true;
                return;
            }
            let seg_count = if closed { pts.len() } else { pts.len() - 1 };
            for i in 0..seg_count {
                let p0 = pts[i];
                let p1 = pts[(i + 1) % pts.len()];
                self.check_seg(p0.0, p0.1, p1.0, p1.1);
            }
        }
    }
    impl<'a> cad_kernel::expander::SceneSink<'a> for BorderSink {
        fn on_entity(
            &mut self,
            visit: &cad_kernel::expander::EntityVisit<'a, '_>,
        ) -> cad_kernel::WalkControl {
            let xf = visit.world_mat;
            match visit.entity {
                EntityType::LwPolyline(lp) if lp.vertices.len() >= 4 => {
                    let pts: Vec<(f64, f64)> = lp
                        .vertices
                        .iter()
                        .map(|v| xf.apply_ocs_xy(lp.normal, v.location.x, v.location.y, lp.elevation))
                        .collect();
                    self.check_poly_pts(&pts, lp.is_closed);
                }
                EntityType::Polyline2D(p2) if p2.vertices.len() >= 4 => {
                    let pts: Vec<(f64, f64)> = cad_kernel::entity_geom::polyline::polyline2d_curve(p2)
                        .iter()
                        .map(|v| xf.apply_ocs_xy(p2.normal, v.location.x, v.location.y, p2.elevation))
                        .collect();
                    self.check_poly_pts(&pts, p2.flags.is_closed());
                }
                EntityType::Line(ln) => {
                    let p0 = xf.apply_xyz_xy(ln.start.x, ln.start.y, ln.start.z);
                    let p1 = xf.apply_xyz_xy(ln.end.x, ln.end.y, ln.end.z);
                    self.check_seg(p0.0, p0.1, p1.0, p1.1);
                }
                _ => {}
            }
            if self.matched_full || self.hits.iter().filter(|&&b| b).count() >= 3 {
                cad_kernel::WalkControl::Stop
            } else {
                cad_kernel::WalkControl::Continue
            }
        }
    }

    let mut sink = BorderSink {
        bx0,
        by0,
        bx1,
        by1,
        bw,
        bh,
        tol_x: bw * 0.06,
        tol_y: bh * 0.06,
        hits: [false; 4],
        matched_full: false,
    };
    let mut walker = cad_kernel::expander::SceneWalker::new(cad_kernel::expander::WalkOptions {
        max_depth: 8,
        max_entities: 8_000,
        max_minsert_dim: 16,
        max_minsert_cells: 64,
        max_block_entities: usize::MAX,
        track_paths: false,
        emit_attribs_on_skip_children: false,
        attribs_after_children: false,
        include_hidden_layers: false,
    });
    let mut hooks = cad_kernel::expander::DefaultWalkHooks;
    walker.walk_block(
        doc,
        bname,
        layer_states,
        None,
        cad_kernel::transform::Mat4::IDENTITY,
        parent_layer,
        (7, None),
        1,
        "Model",
        &mut hooks,
        &mut sink,
    );
    sink.matched_full || sink.hits.iter().filter(|&&b| b).count() >= 3
}

/// Remove large rectangles that merely concatenate several same-size sheet frames.
///
/// Some exported Chinese multi-sheet DWGs keep one loose cyan boundary around a 2xN
/// arrangement of real drawing frames. Treating that outer convenience boundary as a
/// sheet makes every real frame look like a nested detail and collapses the export to
/// one unreadable overview. Only demote the container when at least three similar-size
/// inner rectangles tile a substantial part of it; ordinary title blocks/detail boxes
/// inside one legitimate sheet do not meet either threshold.
fn tiled_multi_sheet_container_members(
    cands: &[FrameCandidate],
    texts: &[TextItem],
) -> (HashSet<usize>, HashSet<usize>) {
    fn normalized_size(bbox: (f64, f64, f64, f64)) -> (f64, f64) {
        let w = bbox.2 - bbox.0;
        let h = bbox.3 - bbox.1;
        if w >= h {
            (w, h)
        } else {
            (h, w)
        }
    }

    fn size_similar_dims(a: (f64, f64), b: (f64, f64)) -> bool {
        let eps = f64::MIN_POSITIVE * 1e16;
        if a.0 <= eps || a.1 <= eps || b.0 <= eps || b.1 <= eps {
            return false;
        }
        let close = |x: f64, y: f64| {
            let ratio = x.max(y) / x.min(y).max(f64::MIN_POSITIVE);
            (0.86..=1.16).contains(&ratio)
        };
        close(a.0, b.0) && close(a.1, b.1)
    }

    let mut sorted_text_heights: Vec<f64> = texts
        .iter()
        .map(|t| t.height)
        .filter(|h| h.is_finite() && *h > 0.0)
        .collect();
    sorted_text_heights.sort_by(f64::total_cmp);
    let median_text_h = (!sorted_text_heights.is_empty())
        .then(|| sorted_text_heights[sorted_text_heights.len() / 2]);
    let plausible_sheet_member = |bbox: (f64, f64, f64, f64)| -> bool {
        let Some(text_h) = median_text_h else {
            return true;
        };
        let short_side = (bbox.2 - bbox.0).abs().min((bbox.3 - bbox.1).abs());
        // Across paper scales, frame short sides cluster around 100-200x annotation
        // height, but an A4 sheet annotated with 3-5 mm text is only ~42-70x.
        // Keep this as a conservative strip rejection floor; continuous-cover checks
        // above are what reject segmented table rows.
        let ratio = short_side / text_h;
        ratio >= 30.0
    };

    // Group same-size rectangles once up front. Keep representative-centered groups in
    // a small log-size grid so an unrelated detail rectangle sorted between sheet sizes
    // cannot split the sheet group. Doing this per outer rectangle makes detail/table-heavy
    // drawings cubic in the number of candidate rectangles.
    let sizes: Vec<(f64, f64)> = cands.iter().map(|c| normalized_size(c.bbox)).collect();
    let ln_tol = 1.16_f64.ln();
    let qdim = |v: f64| -> i64 { ((v.ln() / ln_tol).floor()).clamp(-1e9, 1e9) as i64 };
    let mut rep_cells: HashMap<(i64, i64), Vec<usize>> = HashMap::new();
    let mut cluster_reps: Vec<usize> = Vec::new();
    let mut cluster_id = vec![usize::MAX; cands.len()];
    let mut cluster_sizes: Vec<usize> = Vec::new();
    for (idx, &size) in sizes.iter().enumerate() {
        let key = if size.0.is_finite() && size.1.is_finite() && size.0 > 0.0 && size.1 > 0.0 {
            (qdim(size.0), qdim(size.1))
        } else {
            (i64::MAX, i64::MAX)
        };
        let mut assigned = usize::MAX;
        'cell_search: for dx in -1..=1 {
            for dy in -1..=1 {
                let Some(reps) = rep_cells.get(&(key.0.saturating_add(dx), key.1.saturating_add(dy))) else {
                    continue;
                };
                for &cid in reps {
                    if size_similar_dims(sizes[cluster_reps[cid]], size) {
                        assigned = cid;
                        break 'cell_search;
                    }
                }
            }
        }
        let cid = if assigned != usize::MAX {
            assigned
        } else {
            let cid = cluster_sizes.len();
            cluster_sizes.push(0);
            cluster_reps.push(idx);
            rep_cells.entry(key).or_default().push(cid);
            cid
        };
        cluster_id[idx] = cid;
        cluster_sizes[cid] += 1;
    }

    let rt_items: Vec<GeomWithData<Rectangle<[f64; 2]>, usize>> = cands
        .iter()
        .enumerate()
        .map(|(idx, c)| {
            GeomWithData::new(
                Rectangle::from_corners([c.bbox.0, c.bbox.1], [c.bbox.2, c.bbox.3]),
                idx,
            )
        })
        .collect();
    let rt = RTree::bulk_load(rt_items);
    let text_rt_items: Vec<GeomWithData<Rectangle<[f64; 2]>, usize>> = texts
        .iter()
        .enumerate()
        .map(|(idx, t)| GeomWithData::new(Rectangle::from_corners([t.cx, t.cy], [t.cx, t.cy]), idx))
        .collect();
    let text_rt = RTree::bulk_load(text_rt_items);

    let mut containers = HashSet::new();
    let mut members = HashSet::new();
    for (outer_idx, outer) in cands.iter().enumerate() {
        let outer_area = bbox_area(outer.bbox);
        if outer_area <= 0.0 {
            continue;
        }
        let outer_pad = (outer.bbox.2 - outer.bbox.0).max(outer.bbox.3 - outer.bbox.1) * 0.01;
        let outer_env = AABB::from_corners(
            [outer.bbox.0 - outer_pad, outer.bbox.1 - outer_pad],
            [outer.bbox.2 + outer_pad, outer.bbox.3 + outer_pad],
        );
        let mut nested_by_cluster: HashMap<usize, Vec<usize>> = HashMap::new();
        let mut nested_sheet_candidates: Vec<usize> = Vec::new();
        for hit in rt.locate_in_envelope_intersecting(outer_env) {
            let inner_idx = hit.data;
            if inner_idx == outer_idx {
                continue;
            }
            let inner = &cands[inner_idx];
            let cid = cluster_id[inner_idx];
            let cluster_valid = cid != usize::MAX && cluster_sizes[cid] >= 3;
            if !plausible_sheet_member(inner.bbox) {
                continue;
            }
            let inner_area = bbox_area(inner.bbox);
            let area_ratio = inner_area / outer_area;
            if !(0.005..0.72).contains(&area_ratio) {
                continue;
            }
            let inter = intersection_area(outer.bbox, inner.bbox);
            let inside_outer = inner.bbox.0 >= outer.bbox.0 - outer_pad
                && inner.bbox.1 >= outer.bbox.1 - outer_pad
                && inner.bbox.2 <= outer.bbox.2 + outer_pad
                && inner.bbox.3 <= outer.bbox.3 + outer_pad;
            if inside_outer && inner_area > 0.0 && inter / inner_area > 0.88 {
                nested_sheet_candidates.push(inner_idx);
                if cluster_valid {
                    nested_by_cluster.entry(cid).or_default().push(inner_idx);
                }
            }
        }

        let mut best_members: Vec<usize> = Vec::new();
        let mut best_nonoverlap_area = 0.0;
        for nested in nested_by_cluster.values() {
            if nested.len() < 3 {
                continue;
            }
            let mut ordered = nested.clone();
            ordered.sort_by(|&a, &b| bbox_area(cands[b].bbox).total_cmp(&bbox_area(cands[a].bbox)));
            let mut selected: Vec<usize> = Vec::new();
            let mut covered_area = 0.0;
            for idx in ordered {
                let area = bbox_area(cands[idx].bbox);
                let mut overlap = 0.0;
                let mut duplicate = false;
                for &prior in &selected {
                    let prior_area = bbox_area(cands[prior].bbox);
                    let inter = intersection_area(cands[idx].bbox, cands[prior].bbox);
                    let min_a = area.min(prior_area);
                    if min_a > 0.0 && inter / min_a > 0.35 {
                        duplicate = true;
                        break;
                    }
                    overlap += inter;
                }
                if !duplicate {
                    covered_area += (area - overlap).max(0.0);
                    selected.push(idx);
                }
            }
            if selected.len() >= 3 && covered_area > best_nonoverlap_area {
                best_members = selected;
                best_nonoverlap_area = covered_area;
            }
        }
        if best_members.len() >= 3 && best_nonoverlap_area / outer_area >= 0.25 {
            // The three-member similar-size cluster proves that this is a tiled set,
            // but mixed paper sizes can add smaller or larger sheets outside that
            // cluster. Include non-overlapping plausible nested sheets in ownership
            // and tiled-member filtering without letting them weaken the proof.
            let mut tiling_members = best_members.clone();
            let mut extra_members: Vec<usize> = nested_sheet_candidates
                .iter()
                .copied()
                .filter(|idx| !best_members.contains(idx))
                .collect();
            extra_members
                .sort_by(|&a, &b| bbox_area(cands[b].bbox).total_cmp(&bbox_area(cands[a].bbox)));
            for idx in extra_members {
                let area = bbox_area(cands[idx].bbox);
                let duplicate = tiling_members.iter().any(|&prior| {
                    let prior_area = bbox_area(cands[prior].bbox);
                    let inter = intersection_area(cands[idx].bbox, cands[prior].bbox);
                    let min_a = area.min(prior_area);
                    min_a > 0.0 && inter / min_a > 0.35
                });
                if !duplicate {
                    tiling_members.push(idx);
                }
            }

            // A real sheet can contain several large detail rectangles, but then its
            // title-block and notes remain outside those details. A loose container
            // around independently tiled sheets has nearly all annotation inside the
            // member sheets. Treat repeated annotation outside the members as proof
            // that the parent still carries content which must not be cropped away.
            let mut outside_member_texts = 0usize;
            for hit in text_rt.locate_in_envelope_intersecting(outer_env) {
                let t = &texts[hit.data];
                let inside_outer = t.cx >= outer.bbox.0
                    && t.cy >= outer.bbox.1
                    && t.cx <= outer.bbox.2
                    && t.cy <= outer.bbox.3;
                if !inside_outer {
                    continue;
                }
                let inside_member = tiling_members.iter().any(|&member_idx| {
                    let b = cands[member_idx].bbox;
                    t.cx >= b.0 && t.cy >= b.1 && t.cx <= b.2 && t.cy <= b.3
                });
                if !inside_member {
                    outside_member_texts += 1;
                }
            }
            if outside_member_texts >= 3 {
                continue;
            }
            containers.insert(outer_idx);
            members.extend(tiling_members);
        }
    }
    (containers, members)
}

fn frame_collection_min_side(min_side: f64, text_heights: &[f64], insunits: i16) -> f64 {
    let mut floor = min_side;
    let mut heights: Vec<f64> = text_heights
        .iter()
        .copied()
        .filter(|h| h.is_finite() && *h > 0.0)
        .collect();
    if !heights.is_empty() {
        heights.sort_by(f64::total_cmp);
        let median_h = heights[heights.len() / 2];
        // Sheet short sides are typically ~150-200x median annotation height. Use a
        // deliberately conservative lower multiple only for candidate discovery; the
        // stricter global-size filter still applies below unless a tiled-sheet cluster
        // independently confirms the candidate.
        let text_scaled_side = median_h * 100.0;
        if text_scaled_side.is_finite() && text_scaled_side > 0.0 {
            floor = floor.min(text_scaled_side);
        }
    }
    if let Some(conv) = cad_plugin_api::rule_pack::unit_conversion_from_insunits(insunits) {
        // Even an A5 sheet is 148 mm short-side; 100 mm is only a discovery floor,
        // not an acceptance threshold. It keeps distant survey geometry from making
        // ordinary paper-size line frames invisible when no usable text height exists.
        let physical_floor = 0.1 / conv.len_to_m;
        if physical_floor.is_finite() && physical_floor > 0.0 {
            floor = floor.min(physical_floor);
        }
    }
    floor
}

fn passes_frame_geometry_filter(
    cand: &FrameCandidate,
    min_side: f64,
    smart_area: f64,
    tiled_member_bboxes: &[(f64, f64, f64, f64)],
) -> bool {
    let w = cand.bbox.2 - cand.bbox.0;
    let h = cand.bbox.3 - cand.bbox.1;
    let tiled_member = tiled_member_bboxes.contains(&cand.bbox);
    if !tiled_member && (w < min_side || h < min_side) {
        return false;
    }
    let min_wh = w.min(h);
    if min_wh <= 0.0 {
        return false;
    }
    let asp_long = w.max(h) / min_wh;
    if !(1.0..=10.0).contains(&asp_long) {
        return false;
    }
    if tiled_member {
        return true;
    }
    let area = w * h;
    smart_area <= 0.0 || area >= smart_area * 0.002
}

/// Inner/outer area ratio above which two nested rectangles are one (double) border
/// rather than a sheet and its detail box. Shared by nesting dedupe and content counting.
const CONCENTRIC_BORDER_AREA_RATIO: f64 = 0.72;

/// Edge padding used when deciding what lies "inside" a sheet, as a fraction of the
/// sheet's longer side (same padding the per-frame text/table ownership uses).
const SHEET_EDGE_PAD_FRAC: f64 = 0.01;

/// Two sheets cut from one template/paper size agree in both dimensions far closer than
/// adjacent standard sizes do: ISO 216 neighbours differ by sqrt(2) (41%) and ANSI
/// neighbours by >= 29%. A 2% relative band absorbs drafting round-off while staying an
/// order of magnitude below any real size step, and is scale-free by construction.
const SHEET_PEER_SIZE_REL_TOL: f64 = 0.02;

/// Same row (column) means the sheets share at least half of the smaller sheet's height
/// (width); a staggered sheet that overlaps less than that is a different arrangement row.
const SHEET_PEER_MIN_BAND_OVERLAP: f64 = 0.5;

/// Relative area treated as "touching, not overlapping" so a shared drawn edge (gap 0)
/// survives floating-point round-off at any coordinate magnitude.
const SHEET_OVERLAP_REL_EPS: f64 = 1e-9;

/// Standard drawing paper proportions (long/short): ISO 216 A/B series (sqrt(2)),
/// ANSI/ASME Y14.1 A/C (11x8.5, 22x17 -> 1.294) and B/D (17x11, 34x22 -> 1.545), 3:2.
const STANDARD_PAPER_ASPECTS: [f64; 4] = [std::f64::consts::SQRT_2, 1.5, 1.294, 1.545];

/// Loose absolute tolerance: "looks like a paper/border rectangle" (single-table guard).
const PAPER_ASPECT_TOL: f64 = 0.04;

/// Strict relative tolerance for the anchor-free sheet-layout proof. Real formats are
/// exact up to drafting round-off (A1 841x594 is 0.11% off sqrt(2)), while the nearest
/// common non-paper proportion, 4:3 rooms/screens, sits 3% from ANSI 1.294; 1% keeps
/// the two apart, which the loose guard tolerance (0.04 absolute) does not.
const SHEET_LAYOUT_ASPECT_REL_TOL: f64 = 0.01;

fn is_standard_paper_aspect(long_over_short: f64) -> bool {
    STANDARD_PAPER_ASPECTS
        .iter()
        .any(|&p| (long_over_short - p).abs() <= PAPER_ASPECT_TOL)
}

fn is_exact_paper_format_aspect(long_over_short: f64) -> bool {
    STANDARD_PAPER_ASPECTS
        .iter()
        .any(|&p| (long_over_short - p).abs() <= SHEET_LAYOUT_ASPECT_REL_TOL * p)
}

/// Why a sheet-sized candidate failed its own (self-contained) evidence gates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SheetGateFailure {
    /// Smaller than the extent-relative area floor.
    BelowAreaThreshold,
    /// Large enough, but fewer than three texts, no title block and no repeated border block.
    SparseContent,
}

/// Geometry and content summary of a deferred candidate for the arrangement-level pass.
#[derive(Clone, Copy, Debug, PartialEq)]
struct SparseSheetCandidate {
    bbox: (f64, f64, f64, f64),
    gate: SheetGateFailure,
    /// Texts plus non-border entities owned by the candidate.
    inner_content: usize,
}

/// Outcome of judging one deferred candidate against the sheet arrangement.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SparseSheetVerdict {
    /// Same size as, disjoint from, and the next slot beside a confirmed sheet.
    PeerOfConfirmedSheet,
    /// No sheet was self-evidently confirmed, but same-size disjoint neighbouring
    /// paper-proportioned rectangles hold every visible entity of the drawing.
    SheetLayoutCoversContent,
    BelowAreaThreshold,
    NoInnerContent,
    NoSameSizeSheet,
    OverlapsSheet,
    NotAdjacentToSheet,
    ContentOutsideSheetLayout,
}

impl SparseSheetVerdict {
    fn is_rescued(self) -> bool {
        matches!(self, Self::PeerOfConfirmedSheet | Self::SheetLayoutCoversContent)
    }

    /// Reason published in `frame_review_candidates`. Small rectangles below the area
    /// floor with no same-size sheet peer are ordinary details and are not reported.
    fn review_reason(self) -> Option<&'static str> {
        match self {
            Self::PeerOfConfirmedSheet | Self::SheetLayoutCoversContent | Self::BelowAreaThreshold => {
                None
            }
            Self::NoInnerContent => Some("sheet_peer_without_content"),
            Self::NoSameSizeSheet => Some("sparse_content_no_same_size_sheet"),
            Self::OverlapsSheet => Some("sparse_content_overlaps_sheet"),
            Self::NotAdjacentToSheet => Some("sparse_content_not_adjacent_to_sheet"),
            Self::ContentOutsideSheetLayout => Some("sparse_layout_content_outside_sheets"),
        }
    }
}

fn normalized_sheet_dims(b: (f64, f64, f64, f64)) -> (f64, f64) {
    let w = (b.2 - b.0).abs();
    let h = (b.3 - b.1).abs();
    if w >= h {
        (w, h)
    } else {
        (h, w)
    }
}

fn same_sheet_size(a: (f64, f64, f64, f64), b: (f64, f64, f64, f64)) -> bool {
    let (al, as_) = normalized_sheet_dims(a);
    let (bl, bs) = normalized_sheet_dims(b);
    let close = |x: f64, y: f64| {
        x.is_finite() && y.is_finite() && x > 0.0 && y > 0.0
            && (x - y).abs() <= SHEET_PEER_SIZE_REL_TOL * x.max(y)
    };
    close(al, bl) && close(as_, bs)
}

fn sheets_overlap(a: (f64, f64, f64, f64), b: (f64, f64, f64, f64)) -> bool {
    let min_area = bbox_area(a).min(bbox_area(b));
    intersection_area(a, b) > SHEET_OVERLAP_REL_EPS * min_area
}

/// True when `a` and `b` are consecutive slots of one row or column: their cross-axis
/// bands overlap by at least half of the smaller sheet, and the free gap along the
/// arrangement axis is no wider than one sheet (a wider gap would leave room for a
/// missing sheet, i.e. a different, non-contiguous arrangement).
fn sheets_are_arrangement_neighbours(a: (f64, f64, f64, f64), b: (f64, f64, f64, f64)) -> bool {
    let (aw, ah) = ((a.2 - a.0).abs(), (a.3 - a.1).abs());
    let (bw, bh) = ((b.2 - b.0).abs(), (b.3 - b.1).abs());
    let y_overlap = a.3.min(b.3) - a.1.max(b.1);
    let x_overlap = a.2.min(b.2) - a.0.max(b.0);
    let same_row = y_overlap >= SHEET_PEER_MIN_BAND_OVERLAP * ah.min(bh);
    let same_col = x_overlap >= SHEET_PEER_MIN_BAND_OVERLAP * aw.min(bw);
    let x_gap = (b.0 - a.2).max(a.0 - b.2);
    let y_gap = (b.1 - a.3).max(a.1 - b.3);
    let row_neighbour = same_row && x_gap >= -SHEET_OVERLAP_REL_EPS * aw.max(bw) && x_gap <= aw.min(bw);
    let col_neighbour = same_col && y_gap >= -SHEET_OVERLAP_REL_EPS * ah.max(bh) && y_gap <= ah.min(bh);
    row_neighbour || col_neighbour
}

fn sheet_contains_box(sheet: (f64, f64, f64, f64), b: (f64, f64, f64, f64)) -> bool {
    let pad = (sheet.2 - sheet.0).abs().max((sheet.3 - sheet.1).abs()) * SHEET_EDGE_PAD_FRAC;
    b.0 >= sheet.0 - pad && b.1 >= sheet.1 - pad && b.2 <= sheet.2 + pad && b.3 <= sheet.3 + pad
}

/// Count text items strictly inside `bbox` so the 1% search padding cannot credit
/// a text owned by an adjacent touching sheet as evidence for an empty slot.
fn inner_text_count(texts: &[TextItem], bbox: (f64, f64, f64, f64)) -> usize {
    texts
        .iter()
        .filter(|t| t.cx > bbox.0 && t.cx < bbox.2 && t.cy > bbox.1 && t.cy < bbox.3)
        .count()
}

/// Count entity rows owned by a sheet candidate that are content rather than its border:
/// rows lying entirely inside the padded sheet, smaller than a concentric double border,
/// and not confined to the edge band where border lines/segments live.
fn count_inner_sheet_content(
    bbox: (f64, f64, f64, f64),
    rows: &[crate::EntityRow],
    tree: &RTree<GeomWithData<Rectangle<[f64; 2]>, usize>>,
) -> usize {
    let cand_area = bbox_area(bbox);
    if cand_area.is_nan() || cand_area <= 0.0 {
        return 0;
    }
    let pad = (bbox.2 - bbox.0).abs().max((bbox.3 - bbox.1).abs()) * SHEET_EDGE_PAD_FRAC;
    let env = AABB::from_corners([bbox.0 - pad, bbox.1 - pad], [bbox.2 + pad, bbox.3 + pad]);
    tree.locate_in_envelope(env)
        .filter(|hit| {
            let r = &rows[hit.data];
            let rb = (r.xmin, r.ymin, r.xmax, r.ymax);
            if bbox_area(rb) >= cand_area * CONCENTRIC_BORDER_AREA_RATIO {
                return false;
            }
            let on_edge_band = r.xmax <= bbox.0 + pad
                || r.xmin >= bbox.2 - pad
                || r.ymax <= bbox.1 + pad
                || r.ymin >= bbox.3 - pad;
            !on_edge_band
        })
        .count()
}

/// Anchor-free proof used only when no sheet confirmed itself: same-size, pairwise
/// disjoint, paper-proportioned neighbours (>= 2 per connected arrangement) that hold
/// every visible entity of the drawing. Returns `None` when no such arrangement exists,
/// `Some((members, proven))` otherwise.
fn prove_sparse_sheet_layout(
    pending: &[SparseSheetCandidate],
    content: &[(f64, f64, f64, f64)],
) -> Option<(Vec<usize>, bool)> {
    let eligible: Vec<usize> = (0..pending.len())
        .filter(|&i| {
            let c = &pending[i];
            let (l, s) = normalized_sheet_dims(c.bbox);
            c.gate == SheetGateFailure::SparseContent
                && c.inner_content > 0
                && s > 0.0
                && is_exact_paper_format_aspect(l / s)
        })
        .collect();
    let mut parent: Vec<usize> = (0..eligible.len()).collect();
    fn find(parent: &mut [usize], mut i: usize) -> usize {
        while parent[i] != i {
            parent[i] = parent[parent[i]];
            i = parent[i];
        }
        i
    }
    for (a, &ia) in eligible.iter().enumerate() {
        for (b, &ib) in eligible.iter().enumerate().skip(a + 1) {
            let (ba, bb) = (pending[ia].bbox, pending[ib].bbox);
            if same_sheet_size(ba, bb)
                && !sheets_overlap(ba, bb)
                && sheets_are_arrangement_neighbours(ba, bb)
            {
                let (ra, rb) = (find(&mut parent, a), find(&mut parent, b));
                if ra != rb {
                    parent[ra] = rb;
                }
            }
        }
    }
    let mut comp_sizes: HashMap<usize, usize> = HashMap::new();
    for i in 0..eligible.len() {
        *comp_sizes.entry(find(&mut parent, i)).or_insert(0) += 1;
    }
    let members: Vec<usize> = (0..eligible.len())
        .filter(|&i| comp_sizes[&find(&mut parent, i)] >= 2)
        .map(|i| eligible[i])
        .collect();
    if members.is_empty() {
        return None;
    }
    let pairwise_disjoint = members.iter().enumerate().all(|(k, &a)| {
        members[k + 1..]
            .iter()
            .all(|&b| !sheets_overlap(pending[a].bbox, pending[b].bbox))
    });
    let covers_all = pairwise_disjoint
        && !content.is_empty()
        && content
            .iter()
            .all(|&b| members.iter().any(|&m| sheet_contains_box(pending[m].bbox, b)));
    Some((members, covers_all))
}

fn entity_rows_rtree(rows: &[crate::EntityRow]) -> RTree<GeomWithData<Rectangle<[f64; 2]>, usize>> {
    RTree::bulk_load(
        rows.iter()
            .enumerate()
            .map(|(i, r)| {
                GeomWithData::new(Rectangle::from_corners([r.xmin, r.ymin], [r.xmax, r.ymax]), i)
            })
            .collect(),
    )
}

/// Arrangement-level pass over candidates that failed their own evidence gates.
///
/// A sheet whose own annotation is sparse (e.g. two labels on a mostly graphical sheet)
/// is still an independent sheet when it is structurally a peer of the confirmed sheets.
/// Rescued sheets are appended to `frames`; every other sheet-sized exclusion is
/// returned as a review candidate so it never vanishes silently from split/PDF/DWG.
fn resolve_deferred_sheets(
    inspect: &InspectOutput,
    confirmed: &[(f64, f64, f64, f64)],
    pending: Vec<(SparseSheetCandidate, FrameInfo)>,
    frames: &mut Vec<FrameInfo>,
) -> Vec<FrameReviewCandidate> {
    let mut review = Vec::new();
    if pending.is_empty() {
        return review;
    }
    // The anchor-free layout proof must see every visible entity; with partial rows it
    // could not tell an all-sheets drawing from one with content outside the boxes.
    let rows_complete =
        !inspect.entity_rows.is_empty() && inspect.entity_rows.len() >= inspect.entity_rows_total;
    let layout_content: Option<Vec<(f64, f64, f64, f64)>> = rows_complete.then(|| {
        inspect
            .entity_rows
            .iter()
            .map(|r| (r.xmin, r.ymin, r.xmax, r.ymax))
            .chain(inspect.texts.iter().map(|t| (t.cx, t.cy, t.cx, t.cy)))
            .collect()
    });
    let geoms: Vec<SparseSheetCandidate> = pending.iter().map(|(g, _)| *g).collect();
    let verdicts = classify_sparse_sheet_candidates(confirmed, &geoms, layout_content.as_deref());
    for ((geom, info), verdict) in pending.into_iter().zip(verdicts) {
        if verdict.is_rescued() {
            frames.push(info);
        } else if let Some(reason) = verdict.review_reason() {
            let (bbox, width, height) = published_frame_geometry(geom.bbox);
            review.push(FrameReviewCandidate {
                bbox,
                width,
                height,
                source: info.source,
                layer: info.layer,
                text_count: info.text_count,
                reason,
            });
        }
    }
    review
}

/// Judge every deferred (sparse or small) candidate against the sheet arrangement.
///
/// `confirmed` are sheets that passed their own evidence gates. A deferred candidate is
/// kept when it is a structural peer of an accepted sheet (same size, disjoint, adjacent
/// slot of the same row/column); kept peers become anchors themselves, so `[2,3,2]` and
/// longer sparse runs resolve from one confirmed sheet. When nothing confirmed itself,
/// `layout_content` (every visible entity, `None` when rows are incomplete) enables the
/// anchor-free layout proof. Verdicts are returned in `pending` order.
fn classify_sparse_sheet_candidates(
    confirmed: &[(f64, f64, f64, f64)],
    pending: &[SparseSheetCandidate],
    layout_content: Option<&[(f64, f64, f64, f64)]>,
) -> Vec<SparseSheetVerdict> {
    let n = pending.len();
    let mut verdicts = vec![SparseSheetVerdict::NoSameSizeSheet; n];
    let mut rescued = vec![false; n];
    let mut layout_refuted = vec![false; n];
    let mut accepted: Vec<(f64, f64, f64, f64)> = confirmed.to_vec();

    if confirmed.is_empty() {
        if let Some(content) = layout_content {
            if let Some((members, proven)) = prove_sparse_sheet_layout(pending, content) {
                for m in members {
                    if proven {
                        rescued[m] = true;
                        verdicts[m] = SparseSheetVerdict::SheetLayoutCoversContent;
                        accepted.push(pending[m].bbox);
                    } else {
                        layout_refuted[m] = true;
                    }
                }
            }
        }
    }

    loop {
        let mut changed = false;
        for (i, c) in pending.iter().enumerate() {
            if rescued[i] {
                continue;
            }
            let has_peer = accepted.iter().any(|&a| same_sheet_size(a, c.bbox));
            let verdict = if !has_peer {
                if layout_refuted[i] {
                    SparseSheetVerdict::ContentOutsideSheetLayout
                } else if c.gate == SheetGateFailure::BelowAreaThreshold {
                    SparseSheetVerdict::BelowAreaThreshold
                } else {
                    SparseSheetVerdict::NoSameSizeSheet
                }
            } else if accepted.iter().any(|&a| sheets_overlap(a, c.bbox)) {
                SparseSheetVerdict::OverlapsSheet
            } else if c.inner_content == 0 {
                SparseSheetVerdict::NoInnerContent
            } else if accepted
                .iter()
                .any(|&a| same_sheet_size(a, c.bbox) && sheets_are_arrangement_neighbours(a, c.bbox))
            {
                SparseSheetVerdict::PeerOfConfirmedSheet
            } else {
                SparseSheetVerdict::NotAdjacentToSheet
            };
            verdicts[i] = verdict;
            if verdict.is_rescued() {
                rescued[i] = true;
                accepted.push(c.bbox);
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    verdicts
}

#[cfg(test)]
fn drop_tiled_multi_sheet_containers(cands: Vec<FrameCandidate>) -> Vec<FrameCandidate> {
    let (containers, _) = tiled_multi_sheet_container_members(&cands, &[]);
    if containers.is_empty() {
        return cands;
    }
    cands
        .into_iter()
        .enumerate()
        .filter_map(|(idx, cand)| (!containers.contains(&idx)).then_some(cand))
        .collect()
}

/// Deduplicate concentric double-border frames (inner/outer ratio > 0.72 -> keep outer)
/// and skip small inner sub-rectangles completely nested inside a larger frame.
fn deduplicate_nested_frames_with_stats(
    mut cands: Vec<FrameCandidate>,
) -> (Vec<FrameCandidate>, usize, bool) {
    cands.sort_by(|a, b| bbox_area(b.bbox).total_cmp(&bbox_area(a.bbox)));
    let mut kept: Vec<FrameCandidate> = Vec::new();
    let mut total_detected = 0usize;
    let mut truncated = false;
    for cand in cands {
        let ca = bbox_area(cand.bbox);
        if ca <= 0.0 {
            continue;
        }
        let dominated = kept.iter().any(|outer| {
            let oa = bbox_area(outer.bbox);
            if oa <= 0.0 {
                return false;
            }
            let inter = intersection_area(outer.bbox, cand.bbox);
            let iou = box_iou(inter, oa + ca - inter, f64::MIN_POSITIVE);
            let contain_ratio = inter / ca;
            let area_ratio = ca / oa;
            // Double-border concentric frames (inner/outer > 0.72) or near-identical overlap
            if iou > CONCENTRIC_BORDER_AREA_RATIO
                || (contain_ratio > 0.85 && area_ratio > CONCENTRIC_BORDER_AREA_RATIO)
            {
                return true;
            }
            // Inner title-block/detail box completely nested inside an already-kept outer frame
            let pad = (outer.bbox.2 - outer.bbox.0).max(outer.bbox.3 - outer.bbox.1) * 0.01;
            let inside_outer = cand.bbox.0 >= outer.bbox.0 - pad
                && cand.bbox.1 >= outer.bbox.1 - pad
                && cand.bbox.2 <= outer.bbox.2 + pad
                && cand.bbox.3 <= outer.bbox.3 + pad;
            inside_outer && contain_ratio > 0.88 && area_ratio < CONCENTRIC_BORDER_AREA_RATIO
        });
        if !dominated {
            total_detected += 1;
            if kept.len() < MAX_KEPT_FRAMES {
                kept.push(cand);
            } else {
                truncated = true;
            }
        }
    }
    (kept, total_detected, truncated)
}

#[cfg(test)]
fn deduplicate_nested_frames(cands: Vec<FrameCandidate>) -> Vec<FrameCandidate> {
    deduplicate_nested_frames_with_stats(cands).0
}

fn is_subview_title_text(
    t: &TextItem,
    frame_lines: &[&[f64; 4]],
    med_h: f64,
) -> bool {
    let s = t.text.trim();
    let cc = s.chars().count();
    if cc < 2 || cc > 48 {
        return false;
    }
    if s.chars()
        .all(|c| c.is_ascii_digit() || matches!(c, '.' | '-' | '/' | ',' | '+' | '%' | 'm' | 'M'))
    {
        return false;
    }
    let up = s.to_ascii_uppercase();
    // Structural section-cut identifier: e.g. A-A, B-B, I-I, 1-1, Ⅱ-Ⅱ
    let section_pair = {
        let parts: Vec<&str> = up.split(['-', '－', '—']).collect();
        parts.len() == 2
            && !parts[0].is_empty()
            && parts[0].len() <= 3
            && parts[0] == parts[1]
            && parts[0].chars().all(|c| c.is_alphanumeric())
    };
    // Pure numeric scale ratio syntax: e.g. 1:50, 1:100
    let scale_ratio = up.split_once(':').is_some_and(|(lhs, rhs)| {
        let l = lhs.trim_start_matches(|c: char| !c.is_ascii_digit());
        let r = rhs.trim_end_matches(|c: char| !c.is_ascii_digit());
        !l.is_empty()
            && !r.is_empty()
            && l.chars().all(|c| c.is_ascii_digit())
            && r.chars().all(|c| c.is_ascii_digit())
    });
    if section_pair || scale_ratio || t.height.abs() >= med_h * 1.25 {
        return true;
    }
    // Structural underline detector: horizontal line directly below the text baseline covering >=45% width
    let h = t.height.abs().max(med_h).max(f64::MIN_POSITIVE * 1e16);
    let est_w = crate::estimate_cad_text_width(s, h, 0.85).max(h * 1.5);
    frame_lines.iter().any(|b| {
        let lw = b[2] - b[0];
        let lh = b[3] - b[1];
        lh <= h * 0.15
            && lw >= est_w * 0.45
            && lw <= est_w * 2.8
            && b[1] <= t.cy + h * 0.2
            && b[1] >= t.cy - h * 1.8
            && b[0] <= t.cx + est_w * 0.5
            && b[2] >= t.cx - est_w * 0.5
    })
}

fn infer_subview_scale(sub_dims: &[&DimItem]) -> Option<f64> {
    let mut ratios: Vec<f64> = Vec::with_capacity(sub_dims.len());
    for d in sub_dims {
        // An angle is not a length. Its degrees over its measurement would
        // still vote as a scale, so skip it as `calibrated_scale` does.
        if crate::dimensions_scale::is_angular_dim(d) {
            continue;
        }
        let Some(m) = d
            .measured_cad
            .filter(|v| v.is_finite() && v.abs() > f64::MIN_POSITIVE * 1e16)
        else {
            continue;
        };
        let eff_m = m.abs() * d.dimlfac.unwrap_or(1.0);
        // A dimension can start with a constraint name or a count; imperial feet-inches
        // and DIMALT dual-unit text resolve to the primary value, not its first digit.
        let shown = d.shown.trim();
        if shown.starts_with('-') {
            continue;
        }
        let Some(cap) = crate::cad_protocol::parse_dim_physical_value(shown)
            .or_else(|| crate::topology::parse_first_number(shown))
        else {
            continue;
        };
        if !cap.is_finite() || cap <= 0.0 {
            continue;
        }
        let r = cap / eff_m;
        if (1e-4..=1e5).contains(&r) {
            ratios.push(r);
        }
    }
    crate::scale_consensus::cluster_scale_ratios(&ratios)
        .first()
        .map(|(s, _)| *s)
}

struct SubViewExtractionResult {
    sub_views: Vec<SubViewRegion>,
    total_detected: usize,
    truncated: bool,
    geom_budget_capped: bool,
}

fn extract_sub_views_in_frame(
    frame_id: usize,
    frame_bbox: [f64; 4],
    entity_rows: &[crate::EntityRow],
    frame_texts: &[TextItem],
    frame_dims: &[&DimItem],
    exclude_boxes: &[[f64; 4]],
) -> SubViewExtractionResult {
    let fw = (frame_bbox[2] - frame_bbox[0]).abs();
    let fh = (frame_bbox[3] - frame_bbox[1]).abs();
    let frame_area = fw * fh;
    let frame_eps = f64::MIN_POSITIVE * 1e16;
    if fw <= frame_eps
        || fh <= frame_eps
        || frame_area <= cad_kernel::ScaleContext::area_zero_eps(frame_bbox)
    {
        return SubViewExtractionResult {
            sub_views: Vec::new(),
            total_detected: 0,
            truncated: false,
            geom_budget_capped: false,
        };
    }
    let frame_diag = fw.hypot(fh);
    let init_frame_sctx = cad_kernel::ScaleContext::from_span_and_text_h(fw, fh, 0.0);
    let mut hs: Vec<f64> = frame_texts
        .iter()
        .map(|t| t.height.abs())
        .filter(|&h| h.is_finite() && h > init_frame_sctx.geom_eps())
        .collect();
    hs.sort_by(f64::total_cmp);
    let med_h = hs.get(hs.len() / 2).copied().unwrap_or(frame_diag * 0.005);
    let frame_sctx = cad_kernel::ScaleContext::from_span_and_text_h(fw, fh, med_h);
    let pad = frame_diag * 0.005;

    let in_excluded = |x0: f64, y0: f64, x1: f64, y1: f64| -> bool {
        let cx = 0.5 * (x0 + x1);
        let cy = 0.5 * (y0 + y1);
        exclude_boxes.iter().any(|eb| {
            cx >= eb[0] - med_h && cx <= eb[2] + med_h && cy >= eb[1] - med_h && cy <= eb[3] + med_h
        })
    };

    let mut geom_boxes: Vec<([f64; 4], usize)> = Vec::new();
    let mut horiz_lines: Vec<[f64; 4]> = Vec::new();
    for row in entity_rows {
        let et = &row.dxftype;
        let (bx0, by0, bx1, by1) = (
            row.xmin.min(row.xmax),
            row.ymin.min(row.ymax),
            row.xmin.max(row.xmax),
            row.ymin.max(row.ymax),
        );
        if bx1 < frame_bbox[0] - pad
            || bx0 > frame_bbox[2] + pad
            || by1 < frame_bbox[1] - pad
            || by0 > frame_bbox[3] + pad
        {
            continue;
        }
        let ew = bx1 - bx0;
        let eh = by1 - by0;
        // Skip outer frame border rectangles & full-width border lines
        if (ew >= fw * 0.68 && eh >= fh * 0.68) || (ew >= fw * 0.85 && eh <= fw * 0.02) || (eh >= fh * 0.85 && ew <= fh * 0.02) {
            continue;
        }
        if matches!(
            et.as_str(),
            "VIEWPORT" | "TEXT" | "MTEXT" | "ATTDEF" | "ATTRIB" | "DIMENSION"
        ) {
            continue;
        }
        if in_excluded(bx0, by0, bx1, by1) {
            continue;
        }
        if et == "LINE" && eh <= med_h * 0.2 && ew >= med_h {
            horiz_lines.push([bx0, by0, bx1, by1]);
        }
        geom_boxes.push(([bx0, by0, bx1, by1], 1));
    }
    if geom_boxes.len() < 3 {
        return SubViewExtractionResult {
            sub_views: Vec::new(),
            total_detected: 0,
            truncated: false,
            geom_budget_capped: false,
        };
    }

    let gap = (frame_diag * 0.015).max(med_h * 2.8);
    let mut geom_budget_capped = false;
    // Order-independent spatial grid aggregation when raw entity count exceeds 8000 (#7.14):
    // dense micro-geometry collapses into cell-merged boxes (preserving exact entity_count)
    // so later-written sub-views never disappear regardless of DXF/DWG entity order.
    if geom_boxes.len() > 8000 {
        let cell_sz = (gap * 0.5).max(frame_diag / 256.0).max(frame_sctx.geom_eps());
        let mut cells: std::collections::BTreeMap<(i64, i64), ([f64; 4], usize)> =
            std::collections::BTreeMap::new();
        for (b, c) in geom_boxes {
            let cx = 0.5 * (b[0] + b[2]);
            let cy = 0.5 * (b[1] + b[3]);
            let gx = ((cx - frame_bbox[0]) / cell_sz).floor() as i64;
            let gy = ((cy - frame_bbox[1]) / cell_sz).floor() as i64;
            let e = cells.entry((gx, gy)).or_insert((b, 0));
            e.0[0] = e.0[0].min(b[0]);
            e.0[1] = e.0[1].min(b[1]);
            e.0[2] = e.0[2].max(b[2]);
            e.0[3] = e.0[3].max(b[3]);
            e.1 += c;
        }
        geom_boxes = cells.into_values().collect();
        if geom_boxes.len() > 8000 {
            geom_boxes.sort_by(|a, b| {
                a.0[0]
                    .total_cmp(&b.0[0])
                    .then_with(|| a.0[1].total_cmp(&b.0[1]))
                    .then_with(|| a.0[2].total_cmp(&b.0[2]))
                    .then_with(|| a.0[3].total_cmp(&b.0[3]))
            });
            geom_boxes.truncate(8000);
            geom_budget_capped = true;
        }
    }

    let n = geom_boxes.len();
    let mut sets = crate::components::UnionFind::new(n);

    let rt_items: Vec<GeomWithData<Rectangle<[f64; 2]>, usize>> = geom_boxes
        .iter()
        .enumerate()
        .map(|(i, (b, _))| GeomWithData::new(Rectangle::from_corners([b[0], b[1]], [b[2], b[3]]), i))
        .collect();
    let rt = RTree::bulk_load(rt_items);
    for (i, (b, _)) in geom_boxes.iter().enumerate() {
        let env = AABB::from_corners([b[0] - gap, b[1] - gap], [b[2] + gap, b[3] + gap]);
        for hit in rt.locate_in_envelope_intersecting(env) {
            if hit.data > i {
                sets.union(i, hit.data);
            }
        }
    }

    struct CompAcc {
        bbox: [f64; 4],
        count: usize,
    }
    let mut comps = std::collections::BTreeMap::<usize, CompAcc>::new();
    for (i, (b, c)) in geom_boxes.iter().enumerate() {
        let root = sets.find_mut(i);
        let entry = comps.entry(root).or_insert_with(|| CompAcc {
            bbox: *b,
            count: 0,
        });
        entry.bbox[0] = entry.bbox[0].min(b[0]);
        entry.bbox[1] = entry.bbox[1].min(b[1]);
        entry.bbox[2] = entry.bbox[2].max(b[2]);
        entry.bbox[3] = entry.bbox[3].max(b[3]);
        entry.count += *c;
    }

    let min_area = frame_area * 0.003;
    let valid_comps: Vec<CompAcc> = comps
        .into_values()
        .filter(|c| {
            let cw = c.bbox[2] - c.bbox[0];
            let ch = c.bbox[3] - c.bbox[1];
            c.count >= 3 && (cw * ch >= min_area || (cw > med_h * 4.0 && ch > med_h * 3.0))
        })
        .collect();
    if valid_comps.is_empty() {
        return SubViewExtractionResult {
            sub_views: Vec::new(),
            total_detected: 0,
            truncated: false,
            geom_budget_capped,
        };
    }

    // Collect view title candidates excluding tables/titleblocks
    let line_refs: Vec<&[f64; 4]> = horiz_lines.iter().collect();
    let mut title_cands: Vec<&TextItem> = frame_texts
        .iter()
        .filter(|t| {
            t.etype != "ACAD_TABLE_CELL"
                && !in_excluded(t.cx, t.cy, t.cx, t.cy)
                && is_subview_title_text(t, &line_refs, med_h)
        })
        .collect();
    title_cands.sort_by(|a, b| b.height.total_cmp(&a.height));

    // Attach titles to matching component (CAD typically puts section title directly ABOVE or BELOW the view)
    let mut comp_titles: Vec<Option<String>> = vec![None; valid_comps.len()];
    let max_title_gap = fh * 0.22;
    for t in title_cands {
        let mut best: Option<(f64, usize)> = None;
        for (idx, comp) in valid_comps.iter().enumerate() {
            if comp_titles[idx].is_some() {
                continue;
            }
            let b = comp.bbox;
            let cw = (b[2] - b[0]).max(med_h);
            let x_ok = t.cx >= b[0] - cw * 0.15 && t.cx <= b[2] + cw * 0.15;
            if !x_ok {
                continue;
            }
            let dist = if t.cy >= b[1] && t.cy <= b[3] {
                0.0
            } else if t.cy > b[3] {
                t.cy - b[3]
            } else {
                b[1] - t.cy
            };
            if dist <= max_title_gap {
                if best.as_ref().map(|(bd, _)| dist < *bd).unwrap_or(true) {
                    best = Some((dist, idx));
                }
            }
        }
        if let Some((_, idx)) = best {
            comp_titles[idx] = Some(t.text.trim().to_string());
        }
    }
    // Geometric caption fallback: for still-untitled components, bind compact standalone
    // non-numeric labels centered directly above or below the component extents.
    let cap_gap = (med_h * 4.0).min(max_title_gap).max(med_h);
    for (idx, comp) in valid_comps.iter().enumerate() {
        if comp_titles[idx].is_some() {
            continue;
        }
        let b = comp.bbox;
        let cw = (b[2] - b[0]).max(med_h);
        let mut best: Option<(f64, &str)> = None;
        for t in frame_texts {
            if t.etype == "ACAD_TABLE_CELL" || in_excluded(t.cx, t.cy, t.cx, t.cy) {
                continue;
            }
            let s = t.text.trim();
            let cc = s.chars().count();
            if cc < 2
                || cc > 32
                || s.chars()
                    .all(|c| c.is_ascii_digit() || matches!(c, '.' | '-' | '/' | ',' | '+' | '%' | 'm' | 'M'))
            {
                continue;
            }
            if t.cx < b[0] - cw * 0.15 || t.cx > b[2] + cw * 0.15 {
                continue;
            }
            let dist = if t.cy > b[3] {
                t.cy - b[3]
            } else if t.cy < b[1] {
                b[1] - t.cy
            } else {
                continue;
            };
            if dist <= cap_gap && best.as_ref().map(|(bd, _)| dist < *bd).unwrap_or(true) {
                best = Some((dist, s));
            }
        }
        if let Some((_, title)) = best {
            comp_titles[idx] = Some(title.to_string());
        }
    }

    let mut pairs: Vec<(CompAcc, Option<String>)> = valid_comps
        .into_iter()
        .zip(comp_titles.into_iter())
        .collect();
    sort_frames_reading_order(&mut pairs, |(c, _)| c.bbox);
    let total_detected = pairs.len();
    let truncated = total_detected > 24;
    pairs.truncate(24);

    let mut out = Vec::with_capacity(pairs.len());
    for (idx, (comp, title)) in pairs.into_iter().enumerate() {
        let b = comp.bbox;
        let sub_pad = gap * 0.6;
        let tc = frame_texts
            .iter()
            .filter(|t| {
                t.cx >= b[0] - sub_pad
                    && t.cx <= b[2] + sub_pad
                    && t.cy >= b[1] - sub_pad
                    && t.cy <= b[3] + sub_pad
            })
            .count();
        let sub_dims: Vec<&DimItem> = frame_dims
            .iter()
            .copied()
            .filter(|d| {
                d.x >= b[0] - sub_pad
                    && d.x <= b[2] + sub_pad
                    && d.y >= b[1] - sub_pad
                    && d.y <= b[3] + sub_pad
            })
            .collect();
        let scale = infer_subview_scale(&sub_dims);
        let (bbox, width, height) = published_frame_geometry((b[0], b[1], b[2], b[3]));
        out.push(SubViewRegion {
            sub_view_id: idx + 1,
            frame_id,
            title,
            bbox,
            width,
            height,
            inferred_scale: scale,
            entity_count: comp.count,
            text_count: tc,
            dims_count: sub_dims.len(),
        });
    }
    SubViewExtractionResult {
        sub_views: out,
        total_detected,
        truncated,
        geom_budget_capped,
    }
}

/// Sort frames in reading order: top-to-bottom rows, left-to-right within each row.
fn sort_frames_reading_order<T>(items: &mut Vec<T>, get_bbox: impl Fn(&T) -> [f64; 4]) {
    if items.len() <= 1 {
        return;
    }
    let avg_h = items
        .iter()
        .map(|it| {
            let b = get_bbox(it);
            (b[3] - b[1]).abs()
        })
        .sum::<f64>()
        / (items.len() as f64);
    let row_tol = cad_kernel::ScaleContext::relative_span_eps(avg_h, 0.45);

    // First sort strictly by ymax descending, then group into horizontal rows to guarantee strict weak ordering.
    items.sort_by(|a, b| get_bbox(b)[3].total_cmp(&get_bbox(a)[3]));
    let mut rows: Vec<Vec<T>> = Vec::new();
    for it in items.drain(..) {
        let ymax = get_bbox(&it)[3];
        if let Some(last_row) = rows.last_mut() {
            let anchor_ymax = get_bbox(&last_row[0])[3];
            if (anchor_ymax - ymax).abs() <= row_tol {
                last_row.push(it);
                continue;
            }
        }
        rows.push(vec![it]);
    }
    for mut row in rows {
        row.sort_by(|a, b| get_bbox(a)[0].total_cmp(&get_bbox(b)[0]));
        items.extend(row);
    }
}

/// Merge collinear touching/overlapping axis-aligned segments `(coord, start, end, layer)`
/// so a sheet border broken into 2+ segments (e.g. by a title block or notch) stitches cleanly.
fn merge_collinear_axis_segments(
    segs: Vec<(f64, f64, f64, String)>,
    coord_tol: f64,
    gap_tol: f64,
) -> Vec<(f64, f64, f64, String)> {
    if segs.len() <= 1 {
        return segs;
    }
    let mut sorted = segs;
    sorted.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.total_cmp(&b.1)));
    let mut out: Vec<(f64, f64, f64, String)> = Vec::with_capacity(sorted.len());
    let mut i = 0usize;
    while i < sorted.len() {
        let base_c = sorted[i].0;
        let mut group_end = i + 1;
        while group_end < sorted.len() && (sorted[group_end].0 - base_c).abs() <= coord_tol {
            group_end += 1;
        }
        let mut grp = sorted[i..group_end].to_vec();
        grp.sort_by(|a, b| a.1.total_cmp(&b.1));
        let mut cur = grp[0].clone();
        for item in grp.into_iter().skip(1) {
            // Scale collinear notch tolerance to the local segment pair (`min(L1, L2) * 0.08`)
            // so broken borders on larger sheets stitch cleanly even when `collection_min_side`
            // is lowered by a physical discovery floor or distant survey geometry, while never
            // merging separate adjacent frames across wide alleys.
            let local_gap_tol = gap_tol.max((cur.2 - cur.1).min(item.2 - item.1) * 0.08);
            if item.1 <= cur.2 + local_gap_tol {
                cur.2 = cur.2.max(item.2);
                cur.0 = 0.5 * (cur.0 + item.0);
            } else {
                out.push(cur);
                cur = item;
            }
        }
        out.push(cur);
        i = group_end;
    }
    out
}

fn collect_raw_frame_candidates(
    doc: &CadDocument,
    ents: &[&EntityType],
    layer_states: &HashMap<String, LayerState>,
    blk_bboxes: &HashMap<String, (f64, f64, f64, f64)>,
    cos_a: f64,
    sin_a: f64,
    do_rot: bool,
    collection_min_side: f64,
    stitch_min_side: f64,
) -> Vec<FrameCandidate> {
    let apply_r = |x: f64, y: f64| -> (f64, f64) {
        if do_rot {
            rot_xy(x, y, cos_a, sin_a)
        } else {
            (x, y)
        }
    };

    let decode_ctx = crate::decode_ctx::DocDecodeCtx::from_doc(doc, None);
    let mut raw_cands: Vec<FrameCandidate> = Vec::new();
    let mut h_lines: Vec<(f64, f64, f64, String)> = Vec::new();
    let mut v_lines: Vec<(f64, f64, f64, String)> = Vec::new();
    // Anchor local polyline/stitch tolerances to `collection_min_side` (never the mosaic-inflated
    // global `stitch_min_side`) so multi-frame canvases never widen local closure tolerances to meters.
    let local_anchor = collection_min_side
        .min(stitch_min_side)
        .max(f64::MIN_POSITIVE * 1e16);
    let local_sctx = cad_kernel::ScaleContext::from_span_and_text_h(local_anchor, local_anchor, 0.0);
    let seg_min = (collection_min_side * 0.20).max(local_sctx.geom_eps());
    let poly_span = |pts: &[(f64, f64)]| -> f64 {
        let (mut x0, mut y0, mut x1, mut y1) = (
            f64::INFINITY,
            f64::INFINITY,
            f64::NEG_INFINITY,
            f64::NEG_INFINITY,
        );
        for &(x, y) in pts {
            if x.is_finite() && y.is_finite() {
                x0 = x0.min(x);
                y0 = y0.min(y);
                x1 = x1.max(x);
                y1 = y1.max(y);
            }
        }
        if x0 <= x1 && y0 <= y1 {
            (x1 - x0).max(y1 - y0)
        } else {
            0.0
        }
    };

    let mut push_hv_seg = |p0: (f64, f64), p1: (f64, f64), ly: &str| {
        let dx = (p1.0 - p0.0).abs();
        let dy = (p1.1 - p0.1).abs();
        if dx >= seg_min && dy <= dx * 0.008 {
            h_lines.push((0.5 * (p0.1 + p1.1), p0.0.min(p1.0), p0.0.max(p1.0), ly.to_string()));
        } else if dy >= seg_min && dx <= dy * 0.008 {
            v_lines.push((0.5 * (p0.0 + p1.0), p0.1.min(p1.1), p0.1.max(p1.1), ly.to_string()));
        }
    };

    for &e in ents {
        if !entity_is_visible(e, layer_states) {
            continue;
        }
        let ly = e.common().layer.clone();
        match e {
            EntityType::LwPolyline(lp) => {
                if lp.vertices.len() < 2 {
                    continue;
                }
                let pts: Vec<(f64, f64)> = lp
                    .vertices
                    .iter()
                    .map(|v| {
                        let (ox, oy) = cad_kernel::transform::ocs_to_wcs_2d(lp.normal, v.location.x, v.location.y, lp.elevation);
                        apply_r(ox, oy)
                    })
                    .collect();
                let mut matched_rect = false;
                if lp.vertices.len() >= 4
                    && lp.vertices.len() <= 6
                    && !lp.vertices.iter().any(|v| v.bulge.abs() > 0.05)
                {
                    let p_span = poly_span(&pts);
                    let close_tol = cad_kernel::ScaleContext::relative_span_eps(p_span, 0.015);
                    let is_closed = lp.is_closed
                        || (pts.len() >= 5
                            && p_span > 0.0
                            && (pts[0].0 - pts[pts.len() - 1].0)
                                .hypot(pts[0].1 - pts[pts.len() - 1].1)
                                <= close_tol);
                    if is_closed {
                        if let Some(bb) = is_rect_vertices(&pts) {
                            raw_cands.push(FrameCandidate {
                                bbox: bb,
                                source: "lwpolyline".to_string(),
                                layer: ly.clone(),
                            });
                            matched_rect = true;
                        }
                    }
                }
                // Also harvest long orthogonal edges from open/multi-segment polylines (scatter-line frames)
                if !matched_rect && pts.len() <= 32 {
                    for w in pts.windows(2) {
                        push_hv_seg(w[0], w[1], &ly);
                    }
                    if lp.is_closed && pts.len() >= 3 {
                        push_hv_seg(pts[pts.len() - 1], pts[0], &ly);
                    }
                }
            }
            EntityType::Polyline2D(p2) => {
                let curve = cad_kernel::entity_geom::polyline::polyline2d_curve(p2);
                if curve.len() < 2 {
                    continue;
                }
                let pts: Vec<(f64, f64)> = curve
                    .iter()
                    .map(|v| {
                        let (ox, oy) = cad_kernel::transform::ocs_to_wcs_2d(p2.normal, v.location.x, v.location.y, p2.elevation);
                        apply_r(ox, oy)
                    })
                    .collect();
                let mut matched_rect = false;
                if curve.len() >= 4
                    && curve.len() <= 6
                    && !curve.iter().any(|v| v.bulge.abs() > 0.05)
                {
                    let p_span = poly_span(&pts);
                    let close_tol = cad_kernel::ScaleContext::relative_span_eps(p_span, 0.015);
                    let is_closed = p2.flags.is_closed()
                        || (pts.len() >= 5
                            && p_span > 0.0
                            && (pts[0].0 - pts[pts.len() - 1].0)
                                .hypot(pts[0].1 - pts[pts.len() - 1].1)
                                <= close_tol);
                    if is_closed {
                        if let Some(bb) = is_rect_vertices(&pts) {
                            raw_cands.push(FrameCandidate {
                                bbox: bb,
                                source: "polyline2d".to_string(),
                                layer: ly.clone(),
                            });
                            matched_rect = true;
                        }
                    }
                }
                if !matched_rect && pts.len() <= 32 {
                    for w in pts.windows(2) {
                        push_hv_seg(w[0], w[1], &ly);
                    }
                }
            }
            EntityType::Polyline(p) => {
                if p.vertices.len() < 2 {
                    continue;
                }
                let pts: Vec<(f64, f64)> = p
                    .vertices
                    .iter()
                    .map(|v| apply_r(v.location.x, v.location.y))
                    .collect();
                let mut matched_rect = false;
                if p.vertices.len() >= 4 && p.vertices.len() <= 6 {
                    let p_span = poly_span(&pts);
                    let close_tol = cad_kernel::ScaleContext::relative_span_eps(p_span, 0.015);
                    let is_closed = p.flags.is_closed()
                        || (pts.len() >= 5
                            && p_span > 0.0
                            && (pts[0].0 - pts[pts.len() - 1].0)
                                .hypot(pts[0].1 - pts[pts.len() - 1].1)
                                <= close_tol);
                    if is_closed {
                        if let Some(bb) = is_rect_vertices(&pts) {
                            raw_cands.push(FrameCandidate {
                                bbox: bb,
                                source: "polyline".to_string(),
                                layer: ly.clone(),
                            });
                            matched_rect = true;
                        }
                    }
                }
                if !matched_rect && pts.len() <= 32 {
                    for w in pts.windows(2) {
                        push_hv_seg(w[0], w[1], &ly);
                    }
                }
            }
            EntityType::Line(ln) => {
                let p0 = apply_r(ln.start.x, ln.start.y);
                let p1 = apply_r(ln.end.x, ln.end.y);
                push_hv_seg(p0, p1, &ly);
            }
            other if cad_kernel::is_insert(other) => {
                let Some(ins) = cad_kernel::as_insert(other) else {
                    continue;
                };
                let Some(&local_bb) = blk_bboxes.get(&ins.block_name).or_else(|| {
                    blk_bboxes
                        .iter()
                        .find_map(|(k, v)| k.eq_ignore_ascii_case(&ins.block_name).then_some(v))
                }) else {
                    continue;
                };
                let ins_ly = if ly.is_empty() { "0" } else { ly.as_str() };
                if !block_looks_like_border(doc, &ins.block_name, local_bb, layer_states, ins_ly) {
                    continue;
                }
                let base_pt = cad_kernel::block_base_point(doc, &ins.block_name);
                let ins_mat = crate::transform::Mat4::from_insert_cell(ins, base_pt, 0, 0, None);
                let corners_local = [
                    (local_bb.0, local_bb.1),
                    (local_bb.2, local_bb.1),
                    (local_bb.2, local_bb.3),
                    (local_bb.0, local_bb.3),
                ];
                let corners_world: Vec<(f64, f64)> = corners_local
                    .iter()
                    .map(|&(cx, cy)| {
                        let (wx, wy) = ins_mat.apply_xy(cx, cy);
                        apply_r(wx, wy)
                    })
                    .collect();
                if let Some(bb) = is_rect_vertices(&corners_world) {
                    raw_cands.push(FrameCandidate {
                        bbox: bb,
                        source: format!("insert:{}", decode_ctx.decode_text(&ins.block_name, "")),
                        layer: ly,
                    });
                }
            }
            _ => {}
        }
    }

    // Stitch closed rectangular frames from 4 independent (or collinearly-broken) H/V edges.
    if h_lines.len() >= 2 && v_lines.len() >= 2 {
        let coord_tol = (collection_min_side * 0.015).max(local_sctx.collinear_tol());
        let gap_tol = (collection_min_side * 0.08).max(local_sctx.snap_tol());
        let raw_v_lines = v_lines.clone();
        let merged_h = merge_collinear_axis_segments(h_lines, coord_tol, gap_tol);
        let merged_v = merge_collinear_axis_segments(v_lines, coord_tol, gap_tol);
        let mut h_lines: Vec<(f64, f64, f64, String)> = merged_h
            .into_iter()
            .filter(|&(_, xa, xb, _)| (xb - xa) >= collection_min_side * 0.85)
            .collect();
        let mut v_lines: Vec<(f64, f64, f64, String)> = merged_v
            .into_iter()
            .filter(|&(_, ya, yb, _)| (yb - ya) >= collection_min_side * 0.85)
            .collect();
        h_lines.sort_by(|a, b| (b.2 - b.1).total_cmp(&(a.2 - a.1)));
        // Sort vertical lines by `vx` ascending so `has_l` / `has_r` use O(log V) binary search
        // instead of O(V) linear scans inside the O(H^2) pair loop!
        v_lines.sort_by(|a, b| a.0.total_cmp(&b.0));
        let raw_v_endpoint_near = |x_target: f64, y_target: f64, tol: f64| -> bool {
            raw_v_lines.iter().any(|&(vx, vy0, vy1, _)| {
                (vx - x_target).abs() <= tol
                    && ((vy0 - y_target).abs() <= tol || (vy1 - y_target).abs() <= tol)
            })
        };
        let has_v_covering = |x_target: f64, ymin: f64, ymax: f64, tol: f64| -> bool {
            let lo = v_lines.partition_point(|v| v.0 < x_target - tol);
            for &(vx, vy0, vy1, _) in &v_lines[lo..] {
                if vx > x_target + tol {
                    break;
                }
                // A frame edge may stitch into a longer collinear line when an outside
                // segment touches it, so the merged segment only has to cover the pair.
                // Requiring original endpoint witnesses at both horizontal boundaries keeps
                // a continuous full-height table rail from validating every row pair.
                if vy0 <= ymin + tol
                    && vy1 >= ymax - tol
                    && raw_v_endpoint_near(x_target, ymin, tol)
                    && raw_v_endpoint_near(x_target, ymax, tol)
                {
                    let merged_edge_ends_here = vy0 >= ymin - tol && vy1 <= ymax + tol;
                    let longest_raw_cover = raw_v_lines
                        .iter()
                        .filter(|&&(rx, ry0, ry1, _)| {
                            (rx - x_target).abs() <= tol && ry0 < ymax && ry1 > ymin
                        })
                        .fold(0.0_f64, |best, &(_, ry0, ry1, _)| {
                            best.max(ry1.min(ymax) - ry0.max(ymin))
                        });
                    // Row-segmented table rails have an endpoint at every row, but no
                    // single segment covers a multi-row span. Broken sheet borders either
                    // merge back to the exact edge or contain one substantial segment.
                    if merged_edge_ends_here || longest_raw_cover >= (ymax - ymin) * 0.45 {
                        return true;
                    }
                }
            }
            false
        };
        for i in 0..h_lines.len() {
            let (y1, x1a, x1b, ref ly1) = h_lines[i];
            let w1 = x1b - x1a;
            let min_w2 = w1 * 0.95;
            for j in (i + 1)..h_lines.len() {
                let (y2, x2a, x2b, _) = h_lines[j];
                let w2 = x2b - x2a;
                // Since `h_lines` is sorted by width descending and `|x1a-x2a| <= 0.025*w1 && |x1b-x2b| <= 0.025*w1`
                // implies `w2 >= 0.95 * w1`, we can safely `break` as soon as `w2 < 0.95 * w1`!
                if w2 < min_w2 {
                    break;
                }
                let tol = w1.max(w2) * 0.025;
                if (x1a - x2a).abs() <= tol && (x1b - x2b).abs() <= tol {
                    let ymin = y1.min(y2);
                    let ymax = y1.max(y2);
                    let h = ymax - ymin;
                    let w = 0.5 * (w1 + w2);
                    if h < collection_min_side || w < collection_min_side {
                        continue;
                    }
                    let min_wh = w.min(h);
                    if min_wh <= 0.0 {
                        continue;
                    }
                    let asp = w.max(h) / min_wh;
                    if !(1.0..=10.0).contains(&asp) {
                        continue;
                    }
                    let xmin = 0.5 * (x1a + x2a);
                    let xmax = 0.5 * (x1b + x2b);
                    if has_v_covering(xmin, ymin, ymax, tol) && has_v_covering(xmax, ymin, ymax, tol) {
                        raw_cands.push(FrameCandidate {
                            bbox: (xmin, ymin, xmax, ymax),
                            source: "line_rect".to_string(),
                            layer: ly1.clone(),
                        });
                    }
                }
            }
        }
    }

    raw_cands
}

// Only auto Model appends tables and design notes from other layouts, in those
// layouts' paper coordinates. A paper layout can include viewport projections in
// its own coordinates, so keep those items there.
fn item_in_frame_space(inspect: &InspectOutput, space: Option<&str>) -> bool {
    !inspect.raw_layout.eq_ignore_ascii_case("Model")
        || space.is_none_or(|name| name.eq_ignore_ascii_case("Model"))
}

// Enumerate before filtering: frame indices refer to the full inspect arrays.
fn frame_grid_entries(inspect: &InspectOutput) -> impl Iterator<Item = (usize, &GridTableItem)> {
    inspect
        .grid_tables
        .iter()
        .enumerate()
        .filter(move |(_, table)| item_in_frame_space(inspect, table.space.as_deref()))
}

fn frame_native_entries(
    inspect: &InspectOutput,
) -> impl Iterator<Item = (usize, &NativeTableItem)> {
    inspect
        .native_tables
        .iter()
        .enumerate()
        .filter(move |(_, table)| item_in_frame_space(inspect, table.space.as_deref()))
}

fn frame_note_entries(
    inspect: &InspectOutput,
) -> impl Iterator<Item = (usize, &DesignNoteBlock)> {
    inspect
        .design_notes
        .iter()
        .enumerate()
        .filter(move |(_, note)| item_in_frame_space(inspect, note.space.as_deref()))
}

pub fn detect_frames_from_loaded(
    path_str: &str,
    doc: &CadDocument,
    inspect: &InspectOutput,
    layout_arg: &str,
    auto_rotate: bool,
) -> Result<FramesOutput, String> {
    crate::rule_telemetry::record_hit("batch_frames.detect_frames");
    let layer_states = build_layer_states(doc);
    let (raw_layout, _br_h, ents, _layouts) = resolve_active_layout(doc, layout_arg, &layer_states)?;
    let do_layout_rot = inspect.layout_rot_rad.abs() > 2.0_f64.to_radians();
    let ucs_deg = if auto_rotate {
        detect_ucs_deg(doc, &raw_layout, &ents, &layer_states)
    } else {
        0.0
    };
    let do_rot = ucs_deg.abs() > 1.0 || do_layout_rot;
    let rad = (if ucs_deg.abs() > 1.0 {
        -ucs_deg.to_radians()
    } else {
        0.0
    }) - if do_layout_rot {
        inspect.layout_rot_rad
    } else {
        0.0
    };
    let (cos_a, sin_a) = (rad.cos(), rad.sin());
    let blk_bboxes = compute_block_bboxes(doc, &layer_states);

    // When layout rotation normalization was active in `inspect`, run frame and sub-view
    // detection inside the exact canonical horizontal frame and transform output boxes back.
    let canon_inspect_owned: Option<InspectOutput> = if do_layout_rot {
        let lcos = (-inspect.layout_rot_rad).cos();
        let lsin = (-inspect.layout_rot_rad).sin();
        let r2 = |v: f64| (v * 100.0).round() / 100.0;
        let xclip_index = crate::scene_ir::build_xclip_index(doc);
        let mut ci = inspect.clone();
        ci.bbox = inspect.layout_canon_bbox.clone().or_else(|| inspect.bbox.clone());
        ci.texts = inspect
            .texts
            .iter()
            .map(|t| crate::rotate_text_item_copy(t, lcos, lsin))
            .collect();
        for d in &mut ci.dims {
            let (nx, ny) = crate::rot_xy(d.x, d.y, lcos, lsin);
            d.x = r2(nx);
            d.y = r2(ny);
        }
        for (i, gt) in ci.grid_tables.iter_mut().enumerate() {
            if let Some(&bb) = inspect.layout_canon_grid_bboxes.get(i) {
                gt.bbox = bb;
            } else {
                gt.bbox = crate::rot_bbox_aabb(gt.bbox, lcos, lsin);
            }
        }
        for nt in &mut ci.native_tables {
            nt.bbox = crate::rot_bbox_aabb(nt.bbox, lcos, lsin);
        }
        for ot in &mut ci.ole_tables {
            ot.bbox = crate::rot_bbox_aabb(ot.bbox, lcos, lsin);
        }
        for (i, dn) in ci.design_notes.iter_mut().enumerate() {
            if let Some(&bb) = inspect.layout_canon_note_bboxes.get(i) {
                dn.bbox = bb;
            } else {
                dn.bbox = crate::rot_bbox_aabb(dn.bbox, lcos, lsin);
            }
        }
        if let Some(ref mut tb) = ci.title_block {
            tb.attribute_bbox = tb.attribute_bbox.map(|b| crate::rot_bbox_aabb(b, lcos, lsin));
            if let Some(bb) = inspect.layout_canon_tb_bbox {
                tb.bbox = bb;
            } else {
                tb.bbox = crate::rot_bbox_aabb(tb.bbox, lcos, lsin);
            }
        }
        let mut canon_rows = Vec::with_capacity(inspect.entity_rows.len());
        for &e in &ents {
            if !entity_can_show(e, &layer_states) {
                continue;
            }
            if let Some(eb) = crate::geometry_core::entity_bbox_rotated_indexed_with_layers(doc, e, &blk_bboxes, Some(&layer_states), Some(&xclip_index), cos_a, sin_a, true) {
                let h_hex = format!("{:X}", e.common().handle.value());
                let dt = crate::dxftype_name(e).to_string();
                let ly = e.common().layer.clone();
                let aci = crate::entity_aci_rs(e, &layer_states);
                canon_rows.push(crate::EntityRow::from_bbox(h_hex, dt, ly, aci, eb));
            }
        }
        ci.entity_rows = canon_rows;
        Some(ci)
    } else {
        None
    };
    let inspect = canon_inspect_owned.as_ref().unwrap_or(inspect);

    let (smart_area, smart_max_dim, smart_min_dim) = match &inspect.bbox {
        Some(sb) => (
            (sb.width * sb.height)
                .max(cad_kernel::ScaleContext::area_zero_eps([sb.xmin, sb.ymin, sb.xmax, sb.ymax])),
            sb.width.max(sb.height),
            sb.width.min(sb.height),
        ),
        None => (0.0, 0.0, 0.0),
    };
    let text_heights: Vec<f64> = inspect.texts.iter().map(|t| t.height).collect();
    let min_side = if smart_max_dim > 0.0 {
        (smart_max_dim * 0.03).min((smart_min_dim * 0.15).max(smart_max_dim * 0.015))
    } else {
        cad_kernel::ScaleContext::new(0.0, 0.0, &text_heights, doc.header.insertion_units, None)
            .characteristic_scale()
            * 10.0
    };

    let collection_min_side =
        frame_collection_min_side(min_side, &text_heights, doc.header.insertion_units);
    let raw_cands = collect_raw_frame_candidates(
        doc,
        &ents,
        &layer_states,
        &blk_bboxes,
        cos_a,
        sin_a,
        do_rot,
        collection_min_side,
        min_side,
    );

    let (tiled_containers, tiled_members) =
        tiled_multi_sheet_container_members(&raw_cands, &inspect.texts);
    let tiled_member_bboxes: Vec<(f64, f64, f64, f64)> = tiled_members
        .iter()
        .map(|&idx| raw_cands[idx].bbox)
        .collect();
    let raw_cands: Vec<FrameCandidate> = if tiled_containers.is_empty() {
        raw_cands
    } else {
        raw_cands
            .into_iter()
            .enumerate()
            .filter_map(|(idx, cand)| (!tiled_containers.contains(&idx)).then_some(cand))
            .collect()
    };

    // Filter geometric aspect ratio & minimum size (allow slightly smaller frames if they carry a full title block)
    let geom_filtered: Vec<FrameCandidate> = raw_cands
        .into_iter()
        .filter(|c| passes_frame_geometry_filter(c, min_side, smart_area, &tiled_member_bboxes))
        .collect();

    let (deduped, total_frames_detected_raw, frames_truncated) =
        deduplicate_nested_frames_with_stats(geom_filtered);

    // Track repeated identical border-block sources (e.g. elongated road/railway sheets inserted >= 2 times)
    let mut border_source_counts: HashMap<String, usize> = HashMap::new();
    for c in &deduped {
        if c.source.starts_with("insert:") {
            *border_source_counts.entry(c.source.clone()).or_insert(0) += 1;
        }
    }

    // Build R*-tree over inspect.texts for O(log N) per-frame text lookup
    let text_rtree_items: Vec<GeomWithData<Rectangle<[f64; 2]>, usize>> = inspect
        .texts
        .iter()
        .enumerate()
        .map(|(i, t)| GeomWithData::new(Rectangle::from_corners([t.cx, t.cy], [t.cx, t.cy]), i))
        .collect();
    let text_tree = RTree::bulk_load(text_rtree_items);

    let mut frames: Vec<FrameInfo> = Vec::new();
    let decode_ctx = crate::decode_ctx::DocDecodeCtx::from_doc(doc, None);
    let text_style_fonts: HashMap<String, (String, String)> = doc
        .text_styles
        .iter()
        .map(|ts| {
            (
                ts.name.to_ascii_lowercase(),
                (ts.font_file.clone(), ts.big_font_file.clone()),
            )
        })
        .collect();
    let mut pslg_budget_capped = false;
    let mut rows_tree: Option<RTree<GeomWithData<Rectangle<[f64; 2]>, usize>>> = None;
    let mut confirmed_bboxes: Vec<(f64, f64, f64, f64)> = Vec::new();
    let mut pending_sheets: Vec<(SparseSheetCandidate, FrameInfo)> = Vec::new();
    for cand in deduped {
        let (xmin, ymin, xmax, ymax) = cand.bbox;
        let w = xmax - xmin;
        let h = ymax - ymin;
        let area = w * h;
        let pad = w.max(h) * 0.01;
        let env = AABB::from_corners([xmin - pad, ymin - pad], [xmax + pad, ymax + pad]);

        let mut frame_texts: Vec<TextItem> = Vec::new();
        for item in text_tree.locate_in_envelope_intersecting(env) {
            frame_texts.push(inspect.texts[item.data].clone());
        }

        let frame_grid_with_idx: Vec<(usize, &GridTableItem)> = frame_grid_entries(inspect)
            .filter(|(_, gt)| {
                gt.bbox[0] >= xmin - pad
                    && gt.bbox[2] <= xmax + pad
                    && gt.bbox[1] >= ymin - pad
                    && gt.bbox[3] <= ymax + pad
            })
            .collect();
        let frame_grid_tables: Vec<GridTableItem> = frame_grid_with_idx
            .iter()
            .map(|(_, gt)| (*gt).clone())
            .collect();

        let frame_native_with_idx: Vec<(usize, &NativeTableItem)> = frame_native_entries(inspect)
            .filter(|(_, nt)| {
                nt.bbox[0] >= xmin - pad
                    && nt.bbox[2] <= xmax + pad
                    && nt.bbox[1] >= ymin - pad
                    && nt.bbox[3] <= ymax + pad
            })
            .collect();
        let frame_native_tables: Vec<NativeTableItem> = frame_native_with_idx
            .iter()
            .map(|(_, nt)| (*nt).clone())
            .collect();
        let table_indices: Vec<usize> = frame_native_with_idx
            .iter()
            .map(|(idx, _)| *idx)
            .chain(frame_grid_with_idx.iter().map(|(idx, _)| inspect.native_tables.len() + *idx))
            .collect();
        let design_note_indices: Vec<usize> = frame_note_entries(inspect)
            .filter(|(_, dn)| {
                dn.bbox[0] >= xmin - pad
                    && dn.bbox[2] <= xmax + pad
                    && dn.bbox[1] >= ymin - pad
                    && dn.bbox[3] <= ymax + pad
            })
            .map(|(idx, _)| idx)
            .collect();

        let frame_bbox_dict = BBoxDict {
            xmin,
            ymin,
            xmax,
            ymax,
            width: w,
            height: h,
        };
        let matched_tb = extract_title_block_layered_rs(
            doc,
            &decode_ctx,
            &ents,
            &layer_states,
            &text_style_fonts,
            &blk_bboxes,
            &frame_texts,
            &frame_grid_tables,
            &frame_native_tables,
            Some(&frame_bbox_dict),
            do_rot,
            cos_a,
            sin_a,
            &mut pslg_budget_capped,
        );

        // Require >= 1.5% extent for general frames, or a verified title block when raw terrain inflates smart_area.
        // Repeated topologically-closed border-block inserts (e.g. elongated A1x3/A1x4 road profile sheets)
        // are recognized as distinct sheets even without inner text annotations.
        let is_repeated_border_block = cand.source.starts_with("insert:")
            && border_source_counts.get(&cand.source).copied().unwrap_or(0) >= 2
            && (smart_area <= 0.0 || area >= smart_area * 0.10);
        let passes_area = smart_area <= 0.0
            || tiled_member_bboxes.contains(&cand.bbox)
            || area >= smart_area * 0.015
            || (matched_tb.is_some() && area >= smart_area * 0.002);
        let passes_content =
            frame_texts.len() >= 3 || matched_tb.is_some() || is_repeated_border_block;
        // Failing the self-contained gates defers (never drops) a candidate: the
        // arrangement pass below judges it against the confirmed same-size sheets.
        let gate_failure = (!passes_area)
            .then_some(SheetGateFailure::BelowAreaThreshold)
            .or((!passes_content).then_some(SheetGateFailure::SparseContent));
        let inner_content = gate_failure.map_or(0, |_| {
            let rows = rows_tree.get_or_insert_with(|| entity_rows_rtree(&inspect.entity_rows));
            inner_text_count(&frame_texts, cand.bbox) + count_inner_sheet_content(cand.bbox, &inspect.entity_rows, rows)
        });

        let frame_dims: Vec<&DimItem> = inspect
            .dims
            .iter()
            .filter(|d| d.x >= xmin - pad && d.x <= xmax + pad && d.y >= ymin - pad && d.y <= ymax + pad)
            .collect();
        let frame_notes = extract_design_notes_rs(
            &frame_texts,
            &frame_grid_tables,
            &frame_native_tables,
            &inspect.ole_tables,
            matched_tb.as_ref(),
        );
        let mut table_titles: Vec<String> = frame_grid_tables
            .iter()
            .filter_map(|t| t.table_title.clone())
            .chain(frame_native_tables.iter().filter_map(|t| t.table_title.clone()))
            .collect();
        table_titles.dedup();
        let mut excl: Vec<[f64; 4]> = Vec::new();
        if let Some(ref tb) = matched_tb {
            excl.push(tb.text_bbox());
        }
        for gt in &frame_grid_tables {
            excl.push(gt.bbox);
        }
        for nt in &frame_native_tables {
            excl.push(nt.bbox);
        }

        let drawing_no = matched_tb.as_ref().and_then(|tb| tb.drawing_no.clone());
        let drawing_title = matched_tb.as_ref().and_then(|tb| tb.drawing_title.clone());
        let frame_inferred_scale = infer_subview_scale(&frame_dims);

        let _ = (&frame_dims, &excl);
        let cand_bbox = cand.bbox;
        let (bbox, width, height) = published_frame_geometry(cand.bbox);
        let design_note_counts = DesignNoteCounts::uncapped(&frame_notes, &design_note_indices);
        let frame_info = FrameInfo {
            index: 0,
            bbox,
            width,
            height,
            aspect_ratio: if h > 0.0 {
                ((w / h) * 1000.0).round() / 1000.0
            } else {
                0.0
            },
            source: cand.source,
            layer: cand.layer,
            drawing_no,
            drawing_no_source: None,
            drawing_no_confidence: None,
            drawing_title,
            text_count: frame_texts.len(),
            table_count: frame_grid_tables.len() + frame_native_tables.len(),
            dims_count: frame_dims.len(),
            table_titles,
            table_indices,
            design_notes: frame_notes,
            design_note_indices,
            design_note_counts,
            inferred_scale: frame_inferred_scale,
            sub_views: Vec::new(),
            sub_views_truncated: false,
            total_sub_views_detected: 0,
            title_block: matched_tb,
        };
        match gate_failure {
            None => {
                confirmed_bboxes.push(cand_bbox);
                frames.push(frame_info);
            }
            Some(gate) => {
                let geom = SparseSheetCandidate { bbox: cand_bbox, gate, inner_content };
                pending_sheets.push((geom, frame_info));
            }
        }
    }

    // Sparse sheets are kept when they are structural peers of the confirmed sheets;
    // whatever stays excluded is reported for review instead of vanishing silently.
    let mut frame_review_candidates =
        resolve_deferred_sheets(inspect, &confirmed_bboxes, pending_sheets, &mut frames);

    // Guard against isolated schedule tables on frameless drawings (e.g. a small right-side
    // room-area table occupying < 35% of the drawing extent when the box coincides with a detected
    // table or is structurally a standalone schedule grid). Never reject a legitimate border/frame
    // merely because external survey markers lie outside it.
    let mut single_table_frame_rejected = false;
    if frames.len() == 1 && !frames_truncated && smart_area > 0.0 {
        let f = &frames[0];
        let [fx0, fy0, fx1, fy1] = f.bbox;
        let f_area = ((fx1 - fx0).abs() * (fy1 - fy0).abs()).max(0.0);
        let area_ratio = f_area / smart_area;
        if area_ratio < 0.35 && f.title_block.is_none() {
            let coincides_with_table = frame_grid_entries(inspect)
                .any(|(_, gt)| coincident_table_iou(f.bbox, gt.bbox) >= 0.80)
                || frame_native_entries(inspect)
                    .any(|(_, nt)| coincident_table_iou(f.bbox, nt.bbox) >= 0.80);
            let fw = (fx1 - fx0).abs();
            let fh = (fy1 - fy0).abs();
            let is_border_or_paper = {
                let ly = f.layer.to_ascii_lowercase();
                let layer_border = is_localized_border_name(&ly);
                let src_border = f.source.starts_with("insert:");
                let asp = if fw.min(fh) > 0.0 {
                    fw.max(fh) / fw.min(fh)
                } else {
                    0.0
                };
                layer_border || src_border || is_standard_paper_aspect(asp)
            };
            let frame_dim_eps = f64::MIN_POSITIVE * 1e16;
            let is_structural_table_grid = if !is_border_or_paper && fw > frame_dim_eps && fh > frame_dim_eps {
                let tol_x = fw * 0.02;
                let tol_y = fh * 0.02;
                let mut h_ys: Vec<f64> = Vec::new();
                let mut v_xs: Vec<f64> = Vec::new();
                for row in &inspect.entity_rows {
                    let dt = &row.dxftype;
                    let (ex0, ey0, ex1, ey1) = (row.xmin, row.ymin, row.xmax, row.ymax);
                    if !matches!(dt.as_str(), "LINE" | "LWPOLYLINE" | "POLYLINE") {
                        continue;
                    }
                    let ew = (ex1 - ex0).abs();
                    let eh = (ey1 - ey0).abs();
                    if ex0 >= fx0 - tol_x
                        && ex1 <= fx1 + tol_x
                        && ey0 >= fy0 - tol_y
                        && ey1 <= fy1 + tol_y
                    {
                        if ew >= fw * 0.70
                            && eh <= fh * 0.02
                            && ey0 > fy0 + tol_y
                            && ey1 < fy1 - tol_y
                        {
                            let ym = 0.5 * (ey0 + ey1);
                            if !h_ys.iter().any(|&y| (y - ym).abs() <= tol_y) {
                                h_ys.push(ym);
                            }
                        } else if eh >= fh * 0.70
                            && ew <= fw * 0.02
                            && ex0 > fx0 + tol_x
                            && ex1 < fx1 - tol_x
                        {
                            let xm = 0.5 * (ex0 + ex1);
                            if !v_xs.iter().any(|&x| (x - xm).abs() <= tol_x) {
                                v_xs.push(xm);
                            }
                        }
                    }
                }
                h_ys.len() >= 3 && !v_xs.is_empty()
            } else {
                false
            };
            if coincides_with_table || is_structural_table_grid {
                frames.clear();
                single_table_frame_rejected = true;
            }
        }
    }

    let mut sub_views_geom_capped = false;
    if frames.is_empty() && !single_table_frame_rejected {
        if let Some((fb, geom_capped)) = build_smart_bbox_fallback_frame(inspect) {
            sub_views_geom_capped |= geom_capped;
            frames.push(fb);
        }
    } else if !frames.is_empty() {
        sort_frames_reading_order(&mut frames, |f| f.bbox);
        for (i, f) in frames.iter_mut().enumerate() {
            f.index = i + 1;
            let fpad = f.width.max(f.height) * 0.01;
            let [xmin, ymin, xmax, ymax] = f.bbox;
            let f_texts: Vec<TextItem> = inspect
                .texts
                .iter()
                .filter(|t| {
                    t.cx >= xmin - fpad && t.cx <= xmax + fpad && t.cy >= ymin - fpad && t.cy <= ymax + fpad
                })
                .cloned()
                .collect();
            let f_dims: Vec<&DimItem> = inspect
                .dims
                .iter()
                .filter(|d| {
                    d.x >= xmin - fpad && d.x <= xmax + fpad && d.y >= ymin - fpad && d.y <= ymax + fpad
                })
                .collect();
            let mut excl: Vec<[f64; 4]> = Vec::new();
            if let Some(ref t) = f.title_block {
                excl.push(t.bbox);
            }
            for (_, gt) in frame_grid_entries(inspect) {
                let cx = 0.5 * (gt.bbox[0] + gt.bbox[2]);
                let cy = 0.5 * (gt.bbox[1] + gt.bbox[3]);
                if cx >= xmin - fpad && cx <= xmax + fpad && cy >= ymin - fpad && cy <= ymax + fpad {
                    excl.push(gt.bbox);
                }
            }
            for (_, nt) in frame_native_entries(inspect) {
                let cx = 0.5 * (nt.bbox[0] + nt.bbox[2]);
                let cy = 0.5 * (nt.bbox[1] + nt.bbox[3]);
                if cx >= xmin - fpad && cx <= xmax + fpad && cy >= ymin - fpad && cy <= ymax + fpad {
                    excl.push(nt.bbox);
                }
            }
            let sv_res = extract_sub_views_in_frame(
                f.index,
                f.bbox,
                &inspect.entity_rows,
                &f_texts,
                &f_dims,
                &excl,
            );
            f.sub_views = sv_res.sub_views;
            f.sub_views_truncated = sv_res.truncated;
            f.total_sub_views_detected = sv_res.total_detected;
            sub_views_geom_capped |= sv_res.geom_budget_capped;
        }
        backfill_corner_drawing_nos_from_tables(&mut frames, inspect);
    }

    if do_layout_rot {
        let icos = inspect.layout_rot_rad.cos();
        let isin = inspect.layout_rot_rad.sin();
        for f in &mut frames {
            let r = crate::rot_bbox_aabb(f.bbox, icos, isin);
            let w = (r[2] - r[0]).abs();
            let h = (r[3] - r[1]).abs();
            (f.bbox, f.width, f.height) = published_frame_geometry((r[0], r[1], r[2], r[3]));
            f.aspect_ratio = if h > 0.0 {
                ((w / h) * 1000.0).round() / 1000.0
            } else {
                0.0
            };
            if let Some(ref mut tb) = f.title_block {
                tb.bbox = crate::rot_bbox_aabb(tb.bbox, icos, isin);
                tb.attribute_bbox = tb.attribute_bbox.map(|b| crate::rot_bbox_aabb(b, icos, isin));
            }
            for dn in &mut f.design_notes {
                dn.bbox = crate::rot_bbox_aabb(dn.bbox, icos, isin);
            }
            for sv in &mut f.sub_views {
                sv.bbox = crate::rot_bbox_aabb(sv.bbox, icos, isin);
            }
        }
        // Review candidates share the canonical frame of `frames`; publish them alike.
        for rc in &mut frame_review_candidates {
            let r = crate::rot_bbox_aabb(rc.bbox, icos, isin);
            (rc.bbox, rc.width, rc.height) = published_frame_geometry((r[0], r[1], r[2], r[3]));
        }
    }

    let sub_views: Vec<SubViewRegion> = frames
        .iter()
        .flat_map(|f| f.sub_views.iter().cloned())
        .collect();
    let sub_views_truncated = frames.iter().any(|f| f.sub_views_truncated);
    let total_sub_views_detected: usize = frames.iter().map(|f| f.total_sub_views_detected).sum();
    let total_frames_detected = if frames_truncated {
        total_frames_detected_raw
    } else {
        frames.len()
    };
    let mut degradation = cad_kernel::DegradationMeta::default();
    if pslg_budget_capped {
        degradation.push("titleblock_pslg_budget_capped".to_string());
    }
    if frames_truncated {
        degradation.push(format!(
            "frames_truncated(kept={},total={})",
            frames.len(),
            total_frames_detected
        ));
    }
    if sub_views_truncated {
        degradation.push(format!(
            "sub_views_truncated(kept={},total={})",
            sub_views.len(),
            total_sub_views_detected
        ));
    }
    if sub_views_geom_capped {
        degradation.push("sub_views_geom_budget_capped".to_string());
    }
    Ok(FramesOutput {
        ok: true,
        file: path_str.to_string(),
        active_layout: inspect.active_layout.clone(),
        ucs_deg: inspect.ucs_deg,
        frame_count: frames.len(),
        total_frames_detected,
        frames_truncated,
        sub_views_truncated,
        total_sub_views_detected,
        frames,
        sub_views,
        frame_review_candidates,
        degradation,
    })
}

fn build_smart_bbox_fallback_frame(inspect: &InspectOutput) -> Option<(FrameInfo, bool)> {
    let sb = inspect.bbox.as_ref()?;
    let tb = inspect.title_block.clone();
    let drawing_no = tb.as_ref().and_then(|t| t.drawing_no.clone());
    let drawing_title = tb.as_ref().and_then(|t| t.drawing_title.clone());
    let fallback_table_indices: Vec<usize> = frame_native_entries(inspect)
        .map(|(idx, _)| idx)
        .chain(frame_grid_entries(inspect).map(|(idx, _)| inspect.native_tables.len() + idx))
        .collect();
    let (fallback_note_indices, fallback_notes): (Vec<usize>, Vec<DesignNoteBlock>) =
        frame_note_entries(inspect).map(|(idx, note)| (idx, note.clone())).unzip();
    let fallback_note_counts = DesignNoteCounts::uncapped(&fallback_notes, &fallback_note_indices);
    let dim_refs: Vec<&DimItem> = inspect.dims.iter().collect();
    let fallback_scale = infer_subview_scale(&dim_refs);
    let mut table_titles: Vec<String> = frame_grid_entries(inspect)
        .filter_map(|(_, t)| t.table_title.clone())
        .chain(frame_native_entries(inspect).filter_map(|(_, t)| t.table_title.clone()))
        .collect();
    table_titles.dedup();
    let mut excl: Vec<[f64; 4]> = Vec::new();
    if let Some(ref t) = tb {
        excl.push(t.bbox);
    }
    for (_, gt) in frame_grid_entries(inspect) {
        excl.push(gt.bbox);
    }
    for (_, nt) in frame_native_entries(inspect) {
        excl.push(nt.bbox);
    }
    let sv_res = extract_sub_views_in_frame(
        1,
        [sb.xmin, sb.ymin, sb.xmax, sb.ymax],
        &inspect.entity_rows,
        &inspect.texts,
        &dim_refs,
        &excl,
    );
    Some((
        FrameInfo {
            index: 1,
            // `sb` is already a published BBoxDict; reuse it instead of rounding a second time.
            bbox: [sb.xmin, sb.ymin, sb.xmax, sb.ymax],
            width: sb.width,
            height: sb.height,
            aspect_ratio: if sb.height > 0.0 {
                ((sb.width / sb.height) * 1000.0).round() / 1000.0
            } else {
                0.0
            },
            source: "smart_bbox_fallback".to_string(),
            layer: String::new(),
            drawing_no,
            drawing_no_source: None,
            drawing_no_confidence: None,
            drawing_title,
            text_count: inspect.texts.len(),
            table_count: fallback_table_indices.len(),
            dims_count: inspect.dims.len(),
            table_titles,
            table_indices: fallback_table_indices,
            design_notes: fallback_notes,
            design_note_indices: fallback_note_indices,
            design_note_counts: fallback_note_counts,
            inferred_scale: fallback_scale,
            sub_views: sv_res.sub_views,
            sub_views_truncated: sv_res.truncated,
            total_sub_views_detected: sv_res.total_detected,
            title_block: tb,
        },
        sv_res.geom_budget_capped,
    ))
}

/// Pure-structural cross-validation (#117): on multi-frame drawings where some frames lack a
/// bordered title block (`drawing_no == None`), check whether isolated short codes stamped in
/// each frame's bottom-right corner match a unique-code column of a document table (e.g. a
/// drawing index table on sheet 1). Zero domain lexicon required when >= 2 frames corroborate
/// distinct codes from the same table column; marks results as low-confidence with explicit source.
pub(crate) fn backfill_corner_drawing_nos_from_tables(
    frames: &mut [FrameInfo],
    inspect: &InspectOutput,
) {
    if frames.len() < 2 {
        return;
    }
    let missing_indices: Vec<usize> = frames
        .iter()
        .enumerate()
        .filter(|(_, f)| f.drawing_no.is_none())
        .map(|(i, _)| i)
        .collect();
    if missing_indices.is_empty() {
        return;
    }

    let is_code_like = |raw: &str| -> bool {
        let trimmed = raw.trim();
        if trimmed.is_empty()
            || trimmed.contains(':')
            || trimmed.contains('：')
            || trimmed.contains(';')
            || trimmed.contains('；')
        {
            return false;
        }
        let compact: String = trimmed.chars().filter(|c| !c.is_whitespace()).collect();
        let len = compact.chars().count();
        if !(2..=24).contains(&len) {
            return false;
        }
        if crate::cad_protocol::is_strict_ratio_scale_bnf(&compact)
            || crate::cad_protocol::is_valid_date_bnf(&compact)
            || crate::cad_protocol::exact_grid_tb_label(&compact).is_some()
        {
            return false;
        }
        let has_digit = compact.chars().any(|c| c.is_ascii_digit());
        let all_digit_or_dot = compact
            .chars()
            .all(|c| c.is_ascii_digit() || matches!(c, '.' | '、'));
        has_digit && !all_digit_or_dot
    };

    struct CandidateCol {
        unique_codes: HashMap<String, String>,
        header_is_drawing_no: bool,
    }

    let mut table_bboxes: Vec<[f64; 4]> = Vec::new();
    let mut grids: Vec<&[Vec<String>]> = Vec::new();
    for (_, gt) in frame_grid_entries(inspect) {
        table_bboxes.push(gt.bbox);
        if gt.grid.len() >= 3 {
            grids.push(&gt.grid);
        }
    }
    for (_, nt) in frame_native_entries(inspect) {
        table_bboxes.push(nt.bbox);
        if nt.grid.len() >= 3 {
            grids.push(&nt.grid);
        }
    }
    if grids.is_empty() {
        return;
    }

    let mut cols: Vec<CandidateCol> = Vec::new();
    for grid in grids {
        let max_cols = grid.iter().map(|r| r.len()).max().unwrap_or(0);
        for c in 0..max_cols {
            let mut counts: HashMap<String, usize> = HashMap::new();
            let mut display: HashMap<String, String> = HashMap::new();
            let mut header_is_drawing_no = false;
            for (r, row) in grid.iter().enumerate() {
                let Some(raw) = row.get(c) else {
                    continue;
                };
                let t = raw.trim();
                if t.is_empty() {
                    continue;
                }
                if r <= 1 && !header_is_drawing_no {
                    if let Some((kl, _)) = crate::cad_protocol::exact_tb_label(t) {
                        let mut probe = std::collections::BTreeMap::new();
                        probe.insert(kl.to_string(), "X".to_string());
                        if crate::cad_protocol::tb_lookup_slot(
                            &probe,
                            crate::cad_protocol::CanonicalTbSlot::DrawingNo,
                        )
                        .is_some()
                        {
                            header_is_drawing_no = true;
                        }
                    }
                }
                if is_code_like(t) {
                    let compact: String = t.chars().filter(|ch| !ch.is_whitespace()).collect();
                    *counts.entry(compact.clone()).or_insert(0) += 1;
                    display.entry(compact).or_insert_with(|| t.to_string());
                }
            }
            // Keep strictly unique codes in this column (automatically rejects repeated
            // sheet-size values such as `A2+1/2` that recur on every row).
            let mut unique_codes: HashMap<String, String> = HashMap::new();
            for (k, cnt) in counts {
                if cnt == 1 {
                    if let Some(orig) = display.remove(&k) {
                        unique_codes.insert(k, orig);
                    }
                }
            }
            if unique_codes.len() >= 2 {
                cols.push(CandidateCol {
                    unique_codes,
                    header_is_drawing_no,
                });
            }
        }
    }
    if cols.is_empty() {
        return;
    }

    // Collect isolated bottom-right corner candidate tokens per missing frame.
    let mut frame_corner_tokens: Vec<(usize, Vec<String>)> = Vec::with_capacity(missing_indices.len());
    for &fi in &missing_indices {
        let [xmin, ymin, xmax, ymax] = frames[fi].bbox;
        let fw = (xmax - xmin).abs();
        let fh = (ymax - ymin).abs();
        let dim_eps = f64::MIN_POSITIVE * 1e16;
        if fw <= dim_eps || fh <= dim_eps {
            continue;
        }
        let cx_min = xmin + fw * 0.65;
        let cy_max = ymin + fh * 0.25;
        let pad = fw.max(fh) * 0.005;
        let mut tokens: Vec<String> = Vec::new();
        for t in &inspect.texts {
            if t.cx < cx_min || t.cx > xmax + pad || t.cy < ymin - pad || t.cy > cy_max {
                continue;
            }
            let inside_table = table_bboxes.iter().any(|tb| {
                let tpad = cad_kernel::ScaleContext::bbox_pad_rel(*tb, 0.01);
                t.cx >= tb[0] - tpad
                    && t.cx <= tb[2] + tpad
                    && t.cy >= tb[1] - tpad
                    && t.cy <= tb[3] + tpad
            });
            if inside_table {
                continue;
            }
            let trimmed = t.text.trim();
            if is_code_like(trimmed) {
                let compact: String = trimmed.chars().filter(|ch| !ch.is_whitespace()).collect();
                if !tokens.contains(&compact) {
                    tokens.push(compact);
                }
            }
        }
        if !tokens.is_empty() {
            frame_corner_tokens.push((fi, tokens));
        }
    }
    if frame_corner_tokens.is_empty() {
        return;
    }

    let mut best_matches: Vec<(usize, String)> = Vec::new();
    let mut best_header_bonus = false;
    for col in &cols {
        let mut matches: Vec<(usize, String)> = Vec::new();
        let mut used_codes: HashSet<&str> = HashSet::new();
        for (fi, tokens) in &frame_corner_tokens {
            let mut hits: Vec<(&str, &String)> = Vec::new();
            for tok in tokens {
                if let Some(orig) = col.unique_codes.get(tok) {
                    hits.push((tok.as_str(), orig));
                }
            }
            if hits.len() == 1 && used_codes.insert(hits[0].0) {
                matches.push((*fi, hits[0].1.clone()));
            }
        }
        let qualifies = matches.len() >= 2 || (matches.len() == 1 && col.header_is_drawing_no);
        if !qualifies {
            continue;
        }
        let better = matches.len() > best_matches.len()
            || (matches.len() == best_matches.len() && col.header_is_drawing_no && !best_header_bonus);
        if better {
            best_matches = matches;
            best_header_bonus = col.header_is_drawing_no;
        }
    }

    for (fi, code) in best_matches {
        frames[fi].drawing_no = Some(code);
        frames[fi].drawing_no_source = Some("corner_text_index_cross_validated");
        frames[fi].drawing_no_confidence = Some("low");
    }
}

/// Detect all independent engineering drawing sheet frames inside ModelSpace or active layout.
pub fn detect_frames_rs(
    path_str: &str,
    layout_arg: &str,
    auto_rotate: bool,
) -> Result<FramesOutput, String> {
    let (doc, _probe, _hit) = load_cached_doc(Path::new(path_str))?;
    let inspect = inspect_impl(path_str, layout_arg, auto_rotate)?;
    detect_frames_from_loaded(path_str, &doc, &inspect, layout_arg, auto_rotate)
}

// ===========================================================================
// 2. Split-Frames Exporter
// ===========================================================================

pub fn sanitize_filename_part(raw: &str) -> String {
    let mut out = String::new();
    let mut prev_underscore = false;
    for ch in raw.trim().chars() {
        let keep = ch.is_ascii_alphanumeric()
            || ('\u{4E00}'..='\u{9FFF}').contains(&ch)
            || ch == '-'
            || ch == '_'
            || ch == '.';
        if keep {
            out.push(ch);
            prev_underscore = ch == '_';
        } else if !prev_underscore && !out.is_empty() {
            out.push('_');
            prev_underscore = true;
        }
    }
    let trimmed = out.trim_matches(|c| c == '_' || c == '.');
    let mut clipped = String::new();
    for ch in trimmed.chars().take(48) {
        clipped.push(ch);
    }
    let final_s = clipped.trim_matches(|c| c == '_' || c == '.');
    if final_s.is_empty() {
        "sheet".to_string()
    } else {
        final_s.to_string()
    }
}

#[allow(clippy::too_many_arguments)]
pub fn split_frames_export_rs(
    path_str: &str,
    out_dir: &str,
    layout_arg: &str,
    auto_rotate: bool,
    theme: &str,
    max_px: u32,
    max_kb: usize,
    export_pdf: bool,
    ctb_path: Option<&str>,
    font_path: Option<&str>,
    grid: bool,
) -> Result<SplitFramesOutcome, String> {
    split_frames_export_with_shx_rs(
        path_str,
        out_dir,
        layout_arg,
        auto_rotate,
        theme,
        max_px,
        max_kb,
        export_pdf,
        ctb_path,
        font_path,
        grid,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn split_frames_export_with_shx_rs(
    path_str: &str,
    out_dir: &str,
    layout_arg: &str,
    auto_rotate: bool,
    theme: &str,
    max_px: u32,
    max_kb: usize,
    export_pdf: bool,
    ctb_path: Option<&str>,
    font_path: Option<&str>,
    grid: bool,
    shx_dir: Option<&str>,
) -> Result<SplitFramesOutcome, String> {
    split_frames_export_impl(
        path_str, out_dir, layout_arg, auto_rotate, theme, max_px, max_kb, export_pdf,
        ctb_path, font_path, grid, shx_dir, true,
    )
}

/// Options for splitting detected drawing frames into per-frame JPG/PNG/PDF files.
pub struct SplitFramesExportOpts<'a> {
    pub path_str: &'a str,
    pub out_dir: &'a str,
    pub layout_arg: &'a str,
    pub auto_rotate: bool,
    pub theme: &'a str,
    pub max_px: u32,
    pub max_kb: usize,
    pub export_pdf: bool,
    pub raster_ext: &'a str,
    pub ctb_path: Option<&'a str>,
    pub font_path: Option<&'a str>,
    pub grid: bool,
    pub shx_dir: Option<&'a str>,
    pub require_default_combined_pdf: bool,
}

/// Export each detected drawing frame to JPG or PNG (plus optional per-frame/combined PDF).
pub fn split_frames_export_with_opts(
    opts: &SplitFramesExportOpts<'_>,
) -> Result<SplitFramesOutcome, crate::CadError> {
    let detected = detect_frames_rs(opts.path_str, opts.layout_arg, opts.auto_rotate)?;
    let fallback_frames: Vec<FrameInfo>;
    let export_frames: &[FrameInfo] = if detected.frames.is_empty() {
        let inspect = inspect_impl(opts.path_str, opts.layout_arg, opts.auto_rotate)?;
        fallback_frames = build_smart_bbox_fallback_frame(&inspect)
            .map(|(f, _)| f)
            .into_iter()
            .collect();
        &fallback_frames
    } else {
        &detected.frames
    };
    let out_root = Path::new(opts.out_dir);
    create_output_dir(SPLIT_FRAMES_OUT_LABEL, opts.out_dir)?;

    let frames_json = out_root.join("frames.json");
    let all_pdf = out_root.join("frames_all.pdf");
    let combined_pdf_expected =
        opts.require_default_combined_pdf && opts.export_pdf && !export_frames.is_empty();
    for target in std::iter::once(&frames_json).chain(combined_pdf_expected.then_some(&all_pdf)) {
        if target.is_dir() {
            return Err(crate::CadError::invalid_args(format!(
                "split-frame output '{}' must be a file, but is a directory",
                target.display()
            )));
        }
    }

    let is_png = opts.raster_ext.eq_ignore_ascii_case("png");
    let raster_ext = if is_png { "png" } else { "jpg" };
    let raster_results = render_split_frame_jpgs_shared(
        &SplitFrameJpgBatchOpts {
            path_str: opts.path_str,
            out_root,
            layout_arg: opts.layout_arg,
            auto_rotate: opts.auto_rotate,
            theme: opts.theme,
            max_px: opts.max_px,
            max_kb: opts.max_kb,
            raster_ext,
            font_path: opts.font_path,
            ctb_path: opts.ctb_path,
            grid: opts.grid,
            shx_dir: opts.shx_dir,
        },
        export_frames,
    );

    let (items, pdf_frame_args) = assemble_split_frame_items(opts, out_root, export_frames, raster_results, is_png);
    finalize_split_frames_manifest(opts, detected, out_root, items, &pdf_frame_args)
}

fn split_frame_pdf_crop(
    drawing_title: Option<&str>,
    drawing_no: Option<&str>,
    index: usize,
    crop_bbox: (f64, f64, f64, f64),
    frame_bbox: [f64; 4],
) -> PdfFrameCrop {
    let label = drawing_title
        .map(str::to_owned)
        .or_else(|| drawing_no.map(str::to_owned))
        .unwrap_or_else(|| format!("Frame_{index}"));
    PdfFrameCrop {
        label,
        crop_bbox,
        scale_bbox: Some((frame_bbox[0], frame_bbox[1], frame_bbox[2], frame_bbox[3])),
    }
}

fn assemble_split_frame_items(
    opts: &SplitFramesExportOpts<'_>,
    out_root: &Path,
    export_frames: &[FrameInfo],
    raster_results: Vec<((f64, f64, f64, f64), String, Result<(String, usize), crate::CadError>)>,
    is_png: bool,
) -> (Vec<SplitFrameExportItem>, Vec<PdfFrameCrop>) {
    let mut items = Vec::with_capacity(export_frames.len());
    let mut pdf_frame_args = Vec::with_capacity(export_frames.len());
    for (frame, (padded, stem, raster_res)) in export_frames.iter().zip(raster_results) {
        let mut errs: Vec<String> = Vec::new();
        let mut raster_degraded_reasons = Vec::new();
        let (jpg_path, png_path) = match raster_res {
            Ok((p, fill_fallbacks)) => {
                crate::rich_ir::report_fill_fallbacks(fill_fallbacks, &mut raster_degraded_reasons);
                if is_png { (None, Some(p)) } else { (Some(p), None) }
            }
            Err(e) => {
                errs.push(format!("{}: {e}", if is_png { "png" } else { "jpg" }));
                (None, None)
            }
        };
        let pdf_path = if opts.export_pdf {
            let pdf_target_str = out_root.join(format!("{stem}.pdf")).to_string_lossy().into_owned();
            match export_pdf_with_scale_bbox(
                &PdfExportOpts {
                    path: opts.path_str,
                    out_path: &pdf_target_str,
                    layout: opts.layout_arg,
                    auto_rotate: opts.auto_rotate,
                    theme: opts.theme,
                    bbox_opt: Some(padded),
                    font_path: opts.font_path,
                    ctb_path: opts.ctb_path,
                    coord_grid: opts.grid,
                    layers: None,
                    physical: false,
                    stb_layers: None,
                    shx_dir: opts.shx_dir,
                    lines_merge: false,
                },
                Some((frame.bbox[0], frame.bbox[1], frame.bbox[2], frame.bbox[3])),
            ) {
                Ok(_) => Some(pdf_target_str),
                Err(e) => {
                    errs.push(format!("pdf: {e}"));
                    None
                }
            }
        } else {
            None
        };
        pdf_frame_args.push(split_frame_pdf_crop(
            frame.drawing_title.as_deref(),
            frame.drawing_no.as_deref(),
            frame.index,
            padded,
            frame.bbox,
        ));
        items.push(SplitFrameExportItem {
            index: frame.index,
            bbox: frame.bbox,
            padded_bbox: round_bbox_array(padded),
            drawing_no: frame.drawing_no.clone(),
            drawing_title: frame.drawing_title.clone(),
            text_count: frame.text_count,
            table_count: frame.table_count,
            jpg_path,
            png_path,
            pdf_path,
            cad_path: None,
            error: (!errs.is_empty()).then(|| errs.join("; ")),
            raster_degraded_reasons,
            frame: frame.clone(),
        });
    }
    (items, pdf_frame_args)
}

fn finalize_split_frames_manifest(
    opts: &SplitFramesExportOpts<'_>,
    detected: FramesOutput,
    out_root: &Path,
    items: Vec<SplitFrameExportItem>,
    pdf_frame_args: &[PdfFrameCrop],
) -> Result<SplitFramesOutcome, crate::CadError> {
    let all_pdf = out_root.join("frames_all.pdf");
    let frames_json = out_root.join("frames.json");
    let mut pdf_missing_glyphs: Option<crate::render::MissingGlyphsReport> = None;
    let mut pdf_degraded_reasons: Vec<String> = Vec::new();
    let mut ok = items.iter().all(|item| item.error.is_none());
    let mut combined_failed = false;
    let combined_pdf_path = if opts.export_pdf && !pdf_frame_args.is_empty() {
        let all_pdf_str = all_pdf.to_string_lossy().into_owned();
        match export_pdf_frame_crops(&PdfFrameCropsOpts {
            path_str: opts.path_str,
            out_path_str: &all_pdf_str,
            layout_arg: opts.layout_arg,
            auto_rotate: opts.auto_rotate,
            theme_str: opts.theme,
            frames: pdf_frame_args,
            font_path: opts.font_path,
            ctb_path: opts.ctb_path,
            shx_dir: opts.shx_dir,
            coord_grid: opts.grid,
        }) {
            Ok(outcome) => {
                pdf_missing_glyphs = outcome.missing_glyphs.clone();
                pdf_degraded_reasons = outcome.degraded_reasons.clone();
                Some(all_pdf_str)
            }
            Err(e) => {
                // A custom combined destination makes this legacy copy optional.
                ok &= !opts.require_default_combined_pdf;
                combined_failed = true;
                pdf_degraded_reasons.push(format!("frames_all.pdf: {e}"));
                None
            }
        }
    } else {
        None
    };

    let frames_json_str = frames_json.to_string_lossy().into_owned();
    let mut outcome = SplitFramesOutcome {
        ok,
        file: opts.path_str.to_string(),
        out_dir: opts.out_dir.to_string(),
        active_layout: detected.active_layout,
        ucs_deg: detected.ucs_deg,
        frame_count: items.len(),
        total_frames_detected: detected.total_frames_detected,
        frames_truncated: detected.frames_truncated,
        frame_review_candidates: detected.frame_review_candidates,
        frames_json_path: frames_json_str,
        combined_pdf_path,
        pdf_missing_glyphs,
        pdf_degraded_reasons,
        previous_outputs: None,
        items,
    };
    stale_outputs::publish(out_root, &mut outcome, combined_failed)?;
    Ok(outcome)
}

struct SplitFrameJpgBatchOpts<'a> {
    path_str: &'a str,
    out_root: &'a Path,
    layout_arg: &'a str,
    auto_rotate: bool,
    theme: &'a str,
    max_px: u32,
    max_kb: usize,
    raster_ext: &'a str,
    font_path: Option<&'a str>,
    ctb_path: Option<&'a str>,
    grid: bool,
    shx_dir: Option<&'a str>,
}

const MAX_KEPT_FRAMES: usize = 256;
mod stale_outputs;
pub(crate) use stale_outputs::write_json_atomic;

fn frame_padded_and_stem(frame: &FrameInfo) -> ((f64, f64, f64, f64), String) {
    let [x0, y0, x1, y1] = frame.bbox;
    let pad_x = (x1 - x0).abs() * 0.015;
    let pad_y = (y1 - y0).abs() * 0.015;
    let padded = (x0 - pad_x, y0 - pad_y, x1 + pad_x, y1 + pad_y);
    let stem = frame_stem(frame.index, frame.drawing_no.as_deref(), frame.drawing_title.as_deref());
    (padded, stem)
}

fn frame_stem(index: usize, drawing_no: Option<&str>, drawing_title: Option<&str>) -> String {
    let name_hint = drawing_no
        .filter(|s| !s.trim().is_empty())
        .or_else(|| drawing_title.filter(|s| !s.trim().is_empty()))
        .unwrap_or("sheet");
    format!("frame_{index:02}_{}", sanitize_filename_part(name_hint))
}

/// Prepare the host drawing's `PreparedLayout`, palette, font, and SHX registry ONCE and render
/// every frame's JPG in parallel using the isolated `batch_rayon_pool()` (<= 4 workers).
fn render_split_frame_jpgs_shared(
    opts: &SplitFrameJpgBatchOpts<'_>,
    export_frames: &[FrameInfo],
) -> Vec<((f64, f64, f64, f64), String, Result<(String, usize), crate::CadError>)> {
    let planned: Vec<((f64, f64, f64, f64), String, String)> = export_frames
        .iter()
        .map(|frame| {
            let (padded, stem) = frame_padded_and_stem(frame);
            let target = opts
                .out_root
                .join(format!("{stem}.{}", opts.raster_ext))
                .to_string_lossy()
                .into_owned();
            (padded, stem, target)
        })
        .collect();
    if planned.is_empty() {
        return Vec::new();
    }
    let cached = match crate::load_cad_doc_cached(opts.path_str) {
        Ok(c) => c,
        Err(e) => {
            return planned
                .into_iter()
                .map(|(padded, stem, _)| (padded, stem, Err(crate::CadError::from(e.clone()))))
                .collect();
        }
    };
    let batch = match crate::render::PreparedFrameRenderBatch::prepare(
        &cached.doc,
        Path::new(opts.path_str),
        &crate::render::PreparedFrameBatchOpts {
            layout: opts.layout_arg,
            auto_rotate: opts.auto_rotate,
            theme: opts.theme,
            max_px: opts.max_px,
            max_kb: opts.max_kb,
            font_path: opts.font_path,
            ctb_path: opts.ctb_path,
            coord_grid: opts.grid,
            shx_dir: opts.shx_dir,
        },
    ) {
        Ok(b) => b,
        Err(e) => {
            return planned
                .into_iter()
                .map(|(padded, stem, _)| (padded, stem, Err(crate::CadError::from(e.clone()))))
                .collect();
        }
    };
    let request = cad_kernel::request_ctx::RequestContext::capture();
    let pool = if planned.len() >= 2 {
        batch_rayon_pool()
    } else {
        None
    };
    let run_one = |(padded, stem, target): &((f64, f64, f64, f64), String, String)| {
        let res = request
            .run(|| batch.render_frame_jpg(target, *padded))
            .map(|fill_fallbacks| (target.clone(), fill_fallbacks))
            .map_err(crate::CadError::from);
        (*padded, stem.clone(), res)
    };
    let out = if let Some(pool) = pool.as_ref() {
        pool.install(|| planned.par_iter().map(run_one).collect())
    } else {
        planned.iter().map(run_one).collect()
    };
    if let Some(pool) = pool {
        pool.broadcast(|_| crate::maybe_trim_heap(60_000));
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn split_frames_export_impl(
    path_str: &str,
    out_dir: &str,
    layout_arg: &str,
    auto_rotate: bool,
    theme: &str,
    max_px: u32,
    max_kb: usize,
    export_pdf: bool,
    ctb_path: Option<&str>,
    font_path: Option<&str>,
    grid: bool,
    shx_dir: Option<&str>,
    require_default_combined_pdf: bool,
) -> Result<SplitFramesOutcome, String> {
    split_frames_export_with_opts(&SplitFramesExportOpts {
        path_str,
        out_dir,
        layout_arg,
        auto_rotate,
        theme,
        max_px,
        max_kb,
        export_pdf,
        raster_ext: "jpg",
        ctb_path,
        font_path,
        grid,
        shx_dir,
        require_default_combined_pdf,
    })
    .map_err(String::from)
}

struct UnifiedPdfCtx<'a> {
    path_str: &'a str,
    layout_arg: &'a str,
    auto_rotate: bool,
    theme: &'a str,
    ctb_path: Option<&'a str>,
    font_path: Option<&'a str>,
    /// Same SHX search directory the per-frame raster/PDF export uses, so a
    /// custom combined PDF resolves the same compiled fonts and reports the
    /// same `missing_shx_fonts(N)` diagnostics as `frames_all.pdf`.
    shx_dir: Option<&'a str>,
    /// `--grid`, drawn on the combined PDF exactly as on the per-frame JPG/PDF of the same run.
    grid: bool,
}

impl UnifiedPdfCtx<'_> {
    fn export_custom(
        &self,
        custom_pdf: &str,
        frames: &[PdfFrameCrop],
    ) -> Result<Option<(String, Option<crate::render::MissingGlyphsReport>, Vec<String>)>, crate::CadError> {
        if frames.is_empty() {
            return Ok(None);
        }
        let outcome = export_pdf_frame_crops(&PdfFrameCropsOpts {
            path_str: self.path_str,
            out_path_str: custom_pdf,
            layout_arg: self.layout_arg,
            auto_rotate: self.auto_rotate,
            theme_str: self.theme,
            frames,
            font_path: self.font_path,
            ctb_path: self.ctb_path,
            shx_dir: self.shx_dir,
            coord_grid: self.grid,
        })?;
        Ok(Some((
            custom_pdf.to_string(),
            outcome.missing_glyphs,
            outcome.degraded_reasons,
        )))
    }
}

/// Unified sheet-frame detection + optional JPEG/PDF export backed by `detect_frames_rs`.
///
/// `shx_dir` is the explicit SHX search directory (`--shx-dir`); `None` keeps the
/// renderer's default SHX lookup (`MAIYULAO_SHX_DIR` / `CADPEEK_SHX_DIR`).
/// It is honoured by every artifact of the run: per-frame JPG/PDF, `frames_all.pdf`
/// and the custom combined PDF, together with their `missing_shx_fonts` diagnostics.
#[allow(clippy::too_many_arguments)]
pub fn export_frames_unified_rs(
    path_str: &str,
    layout_arg: &str,
    auto_rotate: bool,
    export_dir: Option<&str>,
    export_pdf_path: Option<&str>,
    theme: &str,
    max_px: u32,
    max_kb: usize,
    ctb_path: Option<&str>,
    font_path: Option<&str>,
    grid: bool,
    shx_dir: Option<&str>,
) -> Result<UnifiedFramesOutcome, String> {
    let custom_pdf = export_pdf_path.filter(|s| !s.trim().is_empty());
    if let Some(target) = custom_pdf.filter(|s| Path::new(s).is_dir()) {
        return Err(format!(
            "InvalidArgs: combined PDF output '{target}' must be a file, but is a directory"
        ));
    }
    let pdf_ctx = UnifiedPdfCtx {
        path_str,
        layout_arg,
        auto_rotate,
        theme,
        ctb_path,
        font_path,
        shx_dir,
        grid,
    };
    if let Some(dir) = export_dir.filter(|s| !s.trim().is_empty()) {
        // A caller asking for a custom combined PDF does not require the
        // legacy frames_all.pdf copy in the per-frame output directory.
        let default_combined_required = custom_pdf.is_none();
        let split = split_frames_export_impl(
            path_str,
            dir,
            layout_arg,
            auto_rotate,
            theme,
            max_px,
            max_kb,
            export_pdf_path.is_some(),
            ctb_path,
            font_path,
            grid,
            shx_dir,
            default_combined_required,
        )?;
        let mut combined_pdf_path = split.combined_pdf_path.clone();
        let mut pdf_missing_glyphs = split.pdf_missing_glyphs.clone();
        let mut pdf_degraded_reasons = split.pdf_degraded_reasons.clone();
        if let Some(custom_pdf) = custom_pdf {
            let pdf_args: Vec<PdfFrameCrop> = split
                .items
                .iter()
                .map(|it| {
                    let [x0, y0, x1, y1] = it.padded_bbox;
                    split_frame_pdf_crop(
                        it.drawing_title.as_deref(),
                        it.drawing_no.as_deref(),
                        it.index,
                        (x0, y0, x1, y1),
                        it.bbox,
                    )
                })
                .collect();
            if let Some((path, glyphs, reasons)) = pdf_ctx.export_custom(custom_pdf, &pdf_args)? {
                combined_pdf_path = Some(path);
                pdf_missing_glyphs = glyphs;
                pdf_degraded_reasons = reasons;
            }
        }
        let frames: Vec<FrameInfo> = split.items.iter().map(|it| it.frame.clone()).collect();
        return Ok(UnifiedFramesOutcome {
            ok: split.ok,
            file: split.file,
            active_layout: split.active_layout,
            ucs_deg: split.ucs_deg,
            frame_count: split.frame_count,
            total_frames_detected: split.total_frames_detected,
            frames_truncated: split.frames_truncated,
            frame_review_candidates: split.frame_review_candidates,
            frames,
            out_dir: Some(split.out_dir),
            frames_json_path: Some(split.frames_json_path),
            combined_pdf_path,
            pdf_missing_glyphs,
            pdf_degraded_reasons,
            previous_outputs: split.previous_outputs,
            items: split.items,
            manifest_combined_pdf_path: split.combined_pdf_path,
        });
    }

    let detected = detect_frames_rs(path_str, layout_arg, auto_rotate)?;
    let mut pdf_missing_glyphs: Option<crate::render::MissingGlyphsReport> = None;
    let mut pdf_degraded_reasons: Vec<String> = Vec::new();
    let combined_pdf_path = if let Some(custom_pdf) = custom_pdf {
        let pdf_args: Vec<PdfFrameCrop> = detected
            .frames
            .iter()
            .map(|f| {
                let [x0, y0, x1, y1] = f.bbox;
                let px = (x1 - x0).abs() * 0.015;
                let py = (y1 - y0).abs() * 0.015;
                split_frame_pdf_crop(
                    f.drawing_title.as_deref(),
                    f.drawing_no.as_deref(),
                    f.index,
                    (x0 - px, y0 - py, x1 + px, y1 + py),
                    f.bbox,
                )
            })
            .collect();
        pdf_ctx
            .export_custom(custom_pdf, &pdf_args)?
            .map(|(path, glyphs, reasons)| {
                pdf_missing_glyphs = glyphs;
                pdf_degraded_reasons = reasons;
                path
            })
    } else {
        None
    };

    Ok(UnifiedFramesOutcome {
        ok: detected.ok,
        file: detected.file,
        active_layout: detected.active_layout,
        ucs_deg: detected.ucs_deg,
        frame_count: detected.frame_count,
        total_frames_detected: detected.total_frames_detected,
        frames_truncated: detected.frames_truncated,
        frame_review_candidates: detected.frame_review_candidates,
        frames: detected.frames,
        out_dir: None,
        frames_json_path: None,
        combined_pdf_path,
        pdf_missing_glyphs,
        pdf_degraded_reasons,
        previous_outputs: None,
        items: Vec::new(),
        manifest_combined_pdf_path: None,
    })
}

/// CLI/MCP label of the `--split-frames` output directory, as named in `INVALID_ARGS` messages.
pub const SPLIT_FRAMES_OUT_LABEL: &str = "--split-frames out (-o)";
/// CLI/MCP label of the `--tiles` output directory, as named in `INVALID_ARGS` messages.
pub const TILES_OUT_LABEL: &str = "--tiles out (-o)";
/// CLI label of the directory catalog output directory, as named in `INVALID_ARGS` messages.
pub const CATALOG_OUT_LABEL: &str = "catalog out (-o)";
const EXPORT_CAD_DIR_LABEL: &str = "export-cad-dir";

/// True when `path` names an entry that can never be used as a directory: an existing file
/// (or other non-directory), or a dangling symlink. Unreadable entries are left to the OS.
fn is_non_directory_entry(path: &Path) -> bool {
    match fs::metadata(path) {
        Ok(meta) => !meta.is_dir(),
        Err(_) => fs::symlink_metadata(path).is_ok(),
    }
}

/// Reject an output directory argument that `create_dir_all` can never create: the path itself
/// already exists and is not a directory (`EEXIST`), or one of its ancestors is (`ENOTDIR`).
/// Call it while routing, before any drawing is loaded, so a usage error exits 2 with
/// `INVALID_ARGS` naming `label` rather than 1 with `RUNTIME_ERROR` after the work ran (#997).
///
/// The check inspects exactly the path the writers hand to `create_dir_all` / `Path::join`.
/// Leading or trailing whitespace is part of a POSIX/NTFS file name, so trimming it here would
/// judge a different entry than the one later created: `"out "` would be refused because a file
/// `out` exists although `out ` is creatable, and a file named `out ` would slip past routing
/// and fail at `mkdir` with exit 1. Only a whitespace-only value counts as "not given".
pub fn validate_output_dir_path(label: &str, dir: &str) -> Result<(), crate::CadError> {
    if dir.trim().is_empty() {
        return Ok(());
    }
    let root = Path::new(dir);
    if is_non_directory_entry(root) {
        return Err(crate::CadError::invalid_args(format!(
            "{label} '{dir}' must be a directory, but is not a directory"
        )));
    }
    if let Some(bad_parent) = root
        .ancestors()
        .skip(1)
        .find(|anc| !anc.as_os_str().is_empty() && is_non_directory_entry(anc))
    {
        return Err(crate::CadError::invalid_args(format!(
            "{label} parent '{}' exists and is not a directory",
            bad_parent.display()
        )));
    }
    Ok(())
}

/// `fs::create_dir_all` for a user-supplied output directory. When creation fails because the
/// path (or an ancestor) is not a directory — including one turned into a file after routing —
/// the error is `INVALID_ARGS` naming `label`; it is decided from the filesystem, not from the OS
/// error text or kind, which differ across platforms. Every other failure stays a runtime error.
pub fn create_output_dir(label: &str, dir: &str) -> Result<(), crate::CadError> {
    fs::create_dir_all(Path::new(dir)).map_err(|e| {
        validate_output_dir_path(label, dir)
            .err()
            .unwrap_or_else(|| {
                crate::CadError::runtime(format!("Failed creating output dir {dir}: {e}"))
            })
    })
}

/// Rejects a split-frame manifest path `<dir>/frames.json` that is a directory. Like
/// [`validate_output_dir_path`], it checks the literal `dir` the writer joins `frames.json` onto.
fn validate_frames_manifest_slot(dir: &str, what: &str) -> Result<(), crate::CadError> {
    if !dir.trim().is_empty() && Path::new(dir).join("frames.json").is_dir() {
        return Err(crate::CadError::invalid_args(format!(
            "{what} '{dir}/frames.json' must be a file, but is a directory"
        )));
    }
    Ok(())
}

/// Route-time check of the `--split-frames` output directory (`-o` / MCP `out`): it must be
/// creatable as a directory and its `frames.json` manifest slot must not be a directory.
pub fn validate_split_frames_out_dir(out_dir: &str) -> Result<(), crate::CadError> {
    validate_output_dir_path(SPLIT_FRAMES_OUT_LABEL, out_dir)?;
    validate_frames_manifest_slot(out_dir, "split-frame output")
}

pub fn validate_cad_dir_path(cad_dir: &str) -> Result<(), crate::CadError> {
    validate_output_dir_path(EXPORT_CAD_DIR_LABEL, cad_dir)?;
    validate_frames_manifest_slot(cad_dir, "split-frame CAD manifest")
}

fn normalize_cad_export_format(cad_format: &str) -> Result<(&'static str, bool), crate::CadError> {
    match cad_format.trim().to_ascii_lowercase().as_str() {
        "" | "dwg" => Ok(("dwg", true)),
        "dxf" => Ok(("dxf", false)),
        other => Err(crate::CadError::invalid_args(format!(
            "UnsupportedCadFormat: '{other}' (expected 'dwg' or 'dxf')"
        ))),
    }
}

/// Inputs for writing standalone per-frame `.dwg`/`.dxf` artifacts alongside split output.
pub struct FrameCadExportJob<'a> {
    pub path_str: &'a str,
    pub layout_arg: &'a str,
    pub ucs_deg: f64,
    pub frames: &'a [FrameInfo],
    pub export_cad_dir: &'a str,
    pub cad_format: &'a str,
}

struct FrameCadInputs<'a> {
    path_str: &'a str,
    doc: &'a CadDocument,
    active_br_h: Handle,
    is_model: bool,
    views: Option<&'a crate::frame_viewports::FrameViews<'a>>,
    paper_defaults: &'a [Handle],
    ent_boxes: &'a [(Handle, Option<(f64, f64, f64, f64)>, Option<(f64, f64, f64, f64)>)],
}

fn prune_frame_entities(
    sub_doc: &mut CadDocument,
    active_br_h: Handle,
    keep_handles: &HashSet<Handle>,
) {
    // Preserve non-layout block definitions referenced by kept inserts while pruning all
    // top-level entities outside the frame (active layout, other layouts, orphan entities)
    // and any UnknownEntity that did not fall into this frame.
    let layout_br_handles: HashSet<Handle> = crate::collect_layouts(sub_doc)
        .into_iter()
        .map(|(_, h)| h)
        .collect();
    let mut block_def_br_handles: HashSet<Handle> = HashSet::new();
    let mut block_def_ent_handles: HashSet<Handle> = HashSet::new();
    for br in sub_doc.block_records.iter() {
        if !layout_br_handles.contains(&br.handle)
            && !br.is_model_space()
            && !br.is_paper_space()
        {
            block_def_br_handles.insert(br.handle);
            block_def_ent_handles.extend(br.entity_handles.iter().copied());
        }
    }
    let mut doomed_set = HashSet::new();
    for e in sub_doc.entities() {
        let h = e.common().handle;
        if keep_handles.contains(&h) {
            continue;
        }
        let in_block_def = block_def_ent_handles.contains(&h)
            || block_def_br_handles.contains(&e.common().owner_handle);
        if !in_block_def || matches!(e, EntityType::Unknown(_)) {
            doomed_set.insert(h);
        }
    }
    // acadrust updates object ownership, layout.viewports and the active viewport together.
    sub_doc.remove_entities(doomed_set.iter().copied());
    crate::writeback::purge_dangling_handles(sub_doc, &doomed_set);
    for br in sub_doc.block_records.iter_mut() {
        if br.handle == active_br_h {
            br.entity_handles.retain(|h| keep_handles.contains(h));
        } else if layout_br_handles.contains(&br.handle) {
            br.entity_handles.retain(|h| !doomed_set.contains(h));
        }
    }
}

/// Clone `doc` and prune every entity outside the frame's bbox and selected viewports, preserving
/// referenced non-layout block definitions. The caller writes and verifies the returned document.
fn isolated_frame_document(
    inputs: &FrameCadInputs<'_>,
    keep_handles: &HashSet<Handle>,
    ext_min: (f64, f64),
    ext_max: (f64, f64),
) -> CadDocument {
    let mut sub_doc: CadDocument = inputs.doc.clone();
    if sub_doc.version < DxfVersion::AC1021 {
        sub_doc.version = DxfVersion::AC1027;
    }
    prune_frame_entities(&mut sub_doc, inputs.active_br_h, keep_handles);
    if ext_min.0.is_finite()
        && ext_min.1.is_finite()
        && ext_max.0.is_finite()
        && ext_max.1.is_finite()
    {
        let emin = Vector3::new(ext_min.0, ext_min.1, 0.0);
        let emax = Vector3::new(ext_max.0, ext_max.1, 0.0);
        if inputs.is_model {
            sub_doc.header.model_space_extents_min = emin;
            sub_doc.header.model_space_extents_max = emax;
        } else {
            sub_doc.header.paper_space_extents_min = emin;
            sub_doc.header.paper_space_extents_max = emax;
        }
    }
    sub_doc
}

/// Write one standalone native `.dwg`/`.dxf` file for `frame` and verify viewport/model readback.
fn write_isolated_frame_cad(
    inputs: &FrameCadInputs<'_>,
    frame: &FrameInfo,
    cad_root: &Path,
    fmt: &str,
    is_dwg: bool,
) -> (Option<String>, Option<String>) {
    let [x0, y0, x1, y1] = frame.bbox;
    let pad_x = (x1 - x0).abs() * 0.015;
    let pad_y = (y1 - y0).abs() * 0.015;
    let padded = (x0 - pad_x, y0 - pad_y, x1 + pad_x, y1 + pad_y);

    let name_hint = frame
        .drawing_no
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| frame.drawing_title.as_deref().filter(|s| !s.trim().is_empty()))
        .unwrap_or("sheet");
    let sanitized = sanitize_filename_part(name_hint);
    let stem = format!("frame_{:02}_{}", frame.index, sanitized);
    let out_file = cad_root.join(format!("{stem}.{fmt}"));
    let out_file_str = out_file.to_string_lossy().into_owned();

    let mut keep_handles: HashSet<Handle> = HashSet::new();
    let deps = inputs.views.map(|v| v.select(frame.bbox)).transpose();
    if let Ok(Some(selected)) = &deps {
        selected.retain(&mut keep_handles);
    }
    keep_handles.extend(inputs.paper_defaults.iter().copied());
    let mut ext_min = (f64::INFINITY, f64::INFINITY);
    let mut ext_max = (f64::NEG_INFINITY, f64::NEG_INFINITY);
    for &(h, rot_b_opt, raw_b_opt) in inputs.ent_boxes {
        let intersects = rot_b_opt
            .map(|b| b.2 >= padded.0 && b.0 <= padded.2 && b.3 >= padded.1 && b.1 <= padded.3)
            .unwrap_or(false);
        if intersects {
            keep_handles.insert(h);
            if let Some(rb) = raw_b_opt {
                ext_min.0 = ext_min.0.min(rb.0);
                ext_min.1 = ext_min.1.min(rb.1);
                ext_max.0 = ext_max.0.max(rb.2);
                ext_max.1 = ext_max.1.max(rb.3);
            }
        }
    }

    let mut sub_doc = isolated_frame_document(inputs, &keep_handles, ext_min, ext_max);
    if Path::new(inputs.path_str)
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("pdf"))
    {
        crate::drawing::settings::restore_default_standard_text_style_if_empty(&mut sub_doc);
    }
    if is_dwg {
        crate::writeback::sanitize_doc_for_dwg_write(&mut sub_doc);
    }
    let write_res = deps.map_err(crate::CadError::from).and_then(|selection| {
        let selected = selection.unwrap_or_default();
        crate::writeback::publish_document_checked_typed(
            &out_file,
            is_dwg,
            crate::writeback::PublishMode::Replace,
            Some(crate::writeback::SourceGuard {
                path: Path::new(inputs.path_str),
                version: None,
            }),
            &sub_doc,
            |reread| selected.verify(inputs.doc, reread, inputs.active_br_h),
        )
    });
    match write_res {
        Ok(_) => (Some(out_file_str), None),
        Err(e) => (None, Some(String::from(e))),
    }
}

/// Export standalone `.dwg`/`.dxf` files for each frame into `job.export_cad_dir`, attaching
/// `cad_path` to the matching `items` (creating CAD-only items when there are none).
/// Returns the normalized format (`"dwg"` / `"dxf"`).
pub fn write_frame_cad_files(
    job: &FrameCadExportJob<'_>,
    items: &mut Vec<SplitFrameExportItem>,
) -> Result<&'static str, crate::CadError> {
    let (fmt, is_dwg) = normalize_cad_export_format(job.cad_format)?;
    validate_cad_dir_path(job.export_cad_dir)?;
    let export_cad_dir = job.export_cad_dir;
    // A directory replaced by a file after the route-time check is still a usage error (#997).
    let cad_root = Path::new(export_cad_dir);
    create_output_dir(EXPORT_CAD_DIR_LABEL, export_cad_dir)?;

    let (doc_arc, _probe, _hit) =
        load_cached_doc(Path::new(job.path_str)).map_err(crate::CadError::from)?;
    let layer_states = build_layer_states(&doc_arc);
    let (raw_layout, active_br_h, layout_ents, _) =
        resolve_active_layout(&doc_arc, job.layout_arg, &layer_states)
            .map_err(crate::CadError::from)?;
    let is_model = raw_layout.eq_ignore_ascii_case("Model");
    let do_rot = job.ucs_deg.abs() > 1.0;
    let rad = -job.ucs_deg.to_radians();
    let (cos_a, sin_a) = (rad.cos(), rad.sin());

    // CAD membership must survive thawing or switching layers on after export.
    // An empty lookup hides no layers. Passing None to the exact INSERT walk
    // would reapply the source layer table, unlike the cache and viewport index.
    let export_layers = HashMap::new();
    let blk_bboxes = compute_block_bboxes(&doc_arc, &export_layers);
    let views = crate::frame_viewports::FrameViews::build(
        &doc_arc,
        &layout_ents,
        &export_layers,
        if do_rot { (cos_a, sin_a) } else { (1., 0.) },
    );
    let mut paper_defaults = Vec::new();
    let mut unresolved = Vec::new();
    let mut ent_boxes: Vec<(Handle, Option<(f64, f64, f64, f64)>, Option<(f64, f64, f64, f64)>)> =
        Vec::with_capacity(layout_ents.len());
    for &e in &layout_ents {
        let h = e.common().handle;
        if let EntityType::Viewport(vp) = e {
            if vp.id == 1 {
                paper_defaults.push(h);
            }
            continue;
        }
        let bounds = |cos, sin, rotate| {
            crate::geometry_core::entity_bbox_rotated_indexed_with_layers(
                &doc_arc,
                e,
                &blk_bboxes,
                Some(&export_layers),
                None,
                cos,
                sin,
                rotate,
            )
        };
        let rot_b = bounds(cos_a, sin_a, do_rot);
        let raw_b = if do_rot {
            bounds(1.0, 0.0, false)
        } else {
            rot_b
        };
        // An attached attribute can provide a box even when the block body failed.
        if cad_kernel::as_insert(e).is_some_and(|ins| !blk_bboxes.contains_key(&ins.block_name))
            || (rot_b.is_none() && matches!(e, EntityType::MText(_) | EntityType::Dimension(_)))
        {
            unresolved.push(e);
        }
        ent_boxes.push((h, rot_b, raw_b));
    }
    crate::geometry_core::check_unresolved_cad_bounds(&doc_arc, &unresolved)?;
    let inputs = FrameCadInputs {
        path_str: job.path_str,
        doc: &doc_arc,
        active_br_h,
        is_model,
        views: views.as_ref(),
        paper_defaults: &paper_defaults,
        ent_boxes: &ent_boxes,
    };

    let mut cad_items: Vec<SplitFrameExportItem> = Vec::with_capacity(job.frames.len());
    for (idx, frame) in job.frames.iter().enumerate() {
        let (cad_path, err_opt) = write_isolated_frame_cad(&inputs, frame, cad_root, fmt, is_dwg);
        if let Some(existing) = items.get_mut(idx) {
            existing.cad_path = cad_path;
            if let Some(e) = err_opt {
                existing.error = match existing.error.take() {
                    Some(prev) => Some(format!("{prev}; {e}")),
                    None => Some(e),
                };
            }
        } else {
            let [x0, y0, x1, y1] = frame.bbox;
            let pad_x = (x1 - x0).abs() * 0.015;
            let pad_y = (y1 - y0).abs() * 0.015;
            cad_items.push(SplitFrameExportItem {
                index: frame.index,
                bbox: frame.bbox,
                padded_bbox: round_bbox_array((x0 - pad_x, y0 - pad_y, x1 + pad_x, y1 + pad_y)),
                drawing_no: frame.drawing_no.clone(),
                drawing_title: frame.drawing_title.clone(),
                text_count: frame.text_count,
                table_count: frame.table_count,
                jpg_path: None,
                png_path: None,
                pdf_path: None,
                cad_path,
                error: err_opt,
                raster_degraded_reasons: Vec::new(),
                frame: frame.clone(),
            });
        }
    }
    if items.is_empty() && !cad_items.is_empty() {
        *items = cad_items;
    }
    Ok(fmt)
}

/// Fail when any frame in `items` failed standalone CAD export, preserving valid siblings (#922).
pub fn check_frame_cad_failures(
    items: &[SplitFrameExportItem],
    fmt: &str,
    cad_dir: &str,
) -> Result<(), crate::CadError> {
    let failed = items.iter().filter(|item| item.cad_path.is_none()).count();
    if failed == 0 {
        return Ok(());
    }
    let errors: Vec<_> = items
        .iter()
        .filter(|item| item.cad_path.is_none())
        .map(|it| format!("frame {}: {}", it.index, it.error.as_deref().unwrap_or("no CAD output")))
        .collect();
    Err(crate::CadError::runtime(format!(
        "Failed to export {failed} of {} {fmt} frames to '{cad_dir}': {}",
        items.len(),
        errors.join("; ")
    )))
}

/// Attach standalone per-frame `.dwg`/`.dxf` exports to a standard split-frames outcome.
pub fn export_split_frames_cad(
    job: &FrameCadExportJob<'_>,
    items: &mut Vec<SplitFrameExportItem>,
) -> Result<&'static str, crate::CadError> {
    let fmt = write_frame_cad_files(job, items)?;
    check_frame_cad_failures(items, fmt, job.export_cad_dir)?;
    Ok(fmt)
}

/// Export each detected sheet frame as an independent native binary `.dwg` or `.dxf` file
/// by cloning the document (preserving all layers, linetypes, styles, and block definitions),
/// pruning layout entities outside the frame bbox, updating extents, and writing via `DwgWriter` / `DxfWriter`.
#[allow(clippy::too_many_arguments)]
pub fn export_frames_unified_with_cad_rs(
    path_str: &str,
    layout_arg: &str,
    auto_rotate: bool,
    export_dir: Option<&str>,
    export_pdf_path: Option<&str>,
    export_cad_dir: Option<&str>,
    cad_format: &str,
    theme: &str,
    max_px: u32,
    max_kb: usize,
    ctb_path: Option<&str>,
    font_path: Option<&str>,
    grid: bool,
    shx_dir: Option<&str>,
) -> Result<UnifiedFramesOutcome, String> {
    let mut outcome = export_frames_unified_rs(
        path_str,
        layout_arg,
        auto_rotate,
        export_dir,
        export_pdf_path,
        theme,
        max_px,
        max_kb,
        ctb_path,
        font_path,
        grid,
        shx_dir,
    )?;

    let Some(cad_dir_str) = export_cad_dir.filter(|s| !s.trim().is_empty()) else {
        return Ok(outcome);
    };
    let frames = outcome.frames.clone();
    let job = FrameCadExportJob {
        path_str,
        layout_arg,
        ucs_deg: outcome.ucs_deg,
        frames: &frames,
        export_cad_dir: cad_dir_str,
        cad_format,
    };
    let fmt = write_frame_cad_files(&job, &mut outcome.items).map_err(|e| e.to_string())?;
    if outcome.out_dir.is_none() {
        outcome.out_dir = Some(cad_dir_str.to_string());
    }
    outcome.ok &= outcome
        .items
        .iter()
        .all(|item| item.cad_path.is_some() && item.error.is_none());
    let cad_manifest = Path::new(cad_dir_str).join("frames.json");
    let serialize = |value: &UnifiedFramesOutcome| {
        serde_json::to_string_pretty(value)
            .map_err(|e| format!("Failed serializing frames.json: {e}"))
    };
    // Both manifests are replaced atomically: `publish` already retired superseded outputs, so a
    // torn out_dir manifest would orphan every file listed in `previous_outputs.retained`.
    if let Some(primary_manifest) = outcome.frames_json_path.clone() {
        let primary_path = Path::new(&primary_manifest);
        let same_manifest = match (
            std::fs::canonicalize(primary_path),
            std::fs::canonicalize(cad_dir_str),
        ) {
            (Ok(a), Ok(b)) => a == b.join("frames.json"),
            _ => primary_path == cad_manifest.as_path(),
        };
        // The out_dir manifest keeps the split's own `frames_all.pdf` as the combined-PDF owner;
        // a custom `export_pdf_path` stays in the returned outcome and the separate CAD manifest.
        let mut primary = outcome.clone();
        primary.combined_pdf_path = outcome.manifest_combined_pdf_path.clone();
        write_json_atomic(primary_path, &serialize(&primary)?)
            .map_err(|e| format!("Failed updating frames.json: {e}"))?;
        if !same_manifest {
            write_json_atomic(&cad_manifest, &serialize(&outcome)?)
                .map_err(|e| format!("Failed writing frames.json: {e}"))?;
        }
    } else {
        // Record the manifest's own path inside it, like every split manifest, so a later split
        // export into this directory can parse it instead of reporting it `unverified`.
        outcome.frames_json_path = Some(cad_manifest.to_string_lossy().into_owned());
        write_json_atomic(&cad_manifest, &serialize(&outcome)?)
            .map_err(|e| format!("Failed writing frames.json: {e}"))?;
    }

    check_frame_cad_failures(&outcome.items, fmt, cad_dir_str).map_err(|e| e.to_string())?;
    Ok(outcome)
}

// ===========================================================================
// 3. Multi-Core Batch Catalog Builder & Cross-Drawing Search
// ===========================================================================

fn should_skip_dir_name(name: &str) -> bool {
    name.starts_with('.')
        || name.eq_ignore_ascii_case("node_modules")
        || name.eq_ignore_ascii_case("target")
        || name.eq_ignore_ascii_case("__pycache__")
}

/// Project-walk extensions: an optional directory depth limit and `.dst` collection. The
/// default leaves the catalog and directory-search walks unchanged.
#[derive(Default)]
struct ProjectWalk {
    /// Subdirectories whose own depth (1 directly under the root) reaches this are skipped.
    max_depth: Option<usize>,
    /// `Some` collects `.dst` sheet sets as `(rel, path)` pairs.
    dst_files: Option<Vec<(String, PathBuf)>>,
    /// Set when `max_depth` skipped at least one subdirectory.
    depth_limited: bool,
}

/// Format a root-relative path losslessly: on Unix, literal backslashes are valid
/// filename characters and must stay distinct from nested `/` directories (#1606).
fn format_rel_path(root: &Path, path: &Path) -> String {
    let raw = path.strip_prefix(root).unwrap_or(path).to_string_lossy();
    #[cfg(windows)]
    {
        raw.replace('\\', "/")
    }
    #[cfg(not(windows))]
    {
        raw.into_owned()
    }
}

fn collect_cad_files_walk(
    root: &Path,
    cur: &Path,
    recursive: bool,
    exclude: Option<&Path>,
    out: &mut Vec<(String, PathBuf)>,
    skipped_dirs: &mut Vec<SkippedDirEntry>,
    walk: &mut ProjectWalk,
) -> Result<(), String> {
    let entries = match fs::read_dir(cur) {
        Ok(rd) => rd,
        Err(e) => {
            if cur == root {
                return Err(format!("Failed reading directory {}: {e}", cur.display()));
            }
            let rel = format_rel_path(root, cur);
            skipped_dirs.push(SkippedDirEntry {
                path: rel,
                error: e.to_string(),
            });
            return Ok(());
        }
    };
    for entry in entries {
        crate::cache_version::check_cancelled()?;
        let entry = match entry {
            Ok(e) => e,
            Err(e) => {
                let rel = format_rel_path(root, cur);
                skipped_dirs.push(SkippedDirEntry {
                    path: rel,
                    error: format!("Failed reading directory entry: {e}"),
                });
                continue;
            }
        };
        let path = entry.path();
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        let ft = match entry.file_type() {
            Ok(ft) => ft,
            Err(e) => {
                let rel = format_rel_path(root, &path);
                skipped_dirs.push(SkippedDirEntry {
                    path: rel,
                    error: format!("Failed reading file type: {e}"),
                });
                continue;
            }
        };
        if ft.is_dir() {
            if recursive && !should_skip_dir_name(&name_str) {
                if exclude.is_some_and(|dir| path.canonicalize().as_deref().ok() == Some(dir)) {
                    continue;
                }
                let depth = path.strip_prefix(root).map_or(0, |rel| rel.components().count());
                if walk.max_depth.is_some_and(|max| depth >= max) {
                    walk.depth_limited = true;
                    continue;
                }
                collect_cad_files_walk(root, &path, recursive, exclude, out, skipped_dirs, walk)?;
            }
            continue;
        }
        if !ft.is_file() || name_str.starts_with('.') {
            continue;
        }
        let ext = path.extension().and_then(|e| e.to_str());
        let is_cad = ext
            .map(|ext| ext.eq_ignore_ascii_case("dwg") || ext.eq_ignore_ascii_case("dxf"))
            .unwrap_or(false);
        let is_dst = ext.is_some_and(|ext| ext.eq_ignore_ascii_case("dst"));
        if is_cad || (is_dst && walk.dst_files.is_some()) {
            let rel = format_rel_path(root, &path);
            match walk.dst_files.as_mut() {
                Some(dst_files) if is_dst => dst_files.push((rel, path)),
                _ => out.push((rel, path)),
            }
        }
    }
    Ok(())
}

/// Sorted (and possibly `max_files`-truncated) discovery result; `total_found` is the
/// count before truncation so callers can report how many drawings were skipped.
pub(crate) struct DiscoveredCadFiles {
    pub(crate) files: Vec<(String, PathBuf)>,
    pub(crate) skipped_dirs: Vec<SkippedDirEntry>,
    pub(crate) total_found: usize,
    /// `.dst` sheet sets (collected by [`discover_project_files`] and a directory inspect).
    pub(crate) dst_files: Vec<(String, PathBuf)>,
    /// Whether the depth limit of [`discover_project_files`] skipped a subdirectory.
    pub(crate) depth_limited: bool,
}

/// With `collect_dst`, `.dst` sheet sets are also collected, sorted by relative path and never
/// truncated by `max_files`.
fn discover_cad_files(
    input_dir: &str,
    out_root: &Path,
    recursive: bool,
    max_files: Option<usize>,
    collect_dst: bool,
) -> Result<DiscoveredCadFiles, String> {
    let root = Path::new(input_dir);
    if !root.exists() || !root.is_dir() {
        return Err(format!("Input directory does not exist: {input_dir}"));
    }
    let mut files = Vec::new();
    let mut skipped_dirs = Vec::new();
    let exclude = out_root.canonicalize().ok().filter(|p| root.canonicalize().as_ref().ok() != Some(p));
    let mut walk = ProjectWalk { dst_files: collect_dst.then(Vec::new), ..ProjectWalk::default() };
    collect_cad_files_walk(
        root,
        root,
        recursive,
        exclude.as_deref(),
        &mut files,
        &mut skipped_dirs,
        &mut walk,
    )?;
    files.sort_by(|a, b| a.0.cmp(&b.0));
    skipped_dirs.sort_by(|a, b| a.path.cmp(&b.path));
    let total_found = files.len();
    if let Some(limit) = max_files {
        files.truncate(limit);
    }
    let mut dst_files = walk.dst_files.unwrap_or_default();
    dst_files.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(DiscoveredCadFiles { files, skipped_dirs, total_found, dst_files, depth_limited: false })
}

/// Project discovery for `audit <dir>`: the same walk as [`discover_cad_files`] (hidden,
/// `node_modules`, `target`, `__pycache__` and symlinked directories skipped) plus `.dst`
/// sheet sets, without descending into subdirectories whose depth reaches `max_depth`.
/// Both lists are sorted by relative path and never truncated here.
pub(crate) fn discover_project_files(
    input_dir: &str,
    recursive: bool,
    max_depth: usize,
) -> Result<DiscoveredCadFiles, String> {
    let root = Path::new(input_dir);
    if !root.is_dir() {
        return Err(format!("Input directory does not exist: {input_dir}"));
    }
    let mut files = Vec::new();
    let mut skipped_dirs = Vec::new();
    let mut walk = ProjectWalk {
        max_depth: Some(max_depth),
        dst_files: Some(Vec::new()),
        depth_limited: false,
    };
    collect_cad_files_walk(root, root, recursive, None, &mut files, &mut skipped_dirs, &mut walk)?;
    files.sort_by(|a, b| a.0.cmp(&b.0));
    skipped_dirs.sort_by(|a, b| a.path.cmp(&b.path));
    let mut dst_files = walk.dst_files.unwrap_or_default();
    dst_files.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(DiscoveredCadFiles {
        total_found: files.len(),
        files,
        skipped_dirs,
        dst_files,
        depth_limited: walk.depth_limited,
    })
}

mod csv_export;
pub use csv_export::{export_stats_csv_bytes, write_stats_csv, StatsCsvKind};

fn truncate_chars(s: &str, max_chars: usize) -> String {
    let count = s.chars().count();
    if count <= max_chars {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max_chars).collect();
        out.push('…');
        out
    }
}

fn push_keyword_tokens(raw: &str, seen: &mut HashSet<String>, out: &mut Vec<String>) {
    if out.len() >= 120 {
        return;
    }
    for part in raw.split(|c: char| {
        c.is_whitespace() || matches!(c, '|' | '/' | ',' | '，' | ';' | '；' | ':' | '：')
    }) {
        let tok = part.trim();
        let cc = tok.chars().count();
        if cc >= 2 && cc <= 32 && seen.insert(tok.to_lowercase()) {
            out.push(tok.to_string());
            if out.len() >= 120 {
                return;
            }
        }
    }
}

fn build_keywords_for_inspect(inspect: &InspectOutput) -> Vec<String> {
    let mut seen: HashSet<String> = HashSet::new();
    let mut out: Vec<String> = Vec::new();
    if let Some(tb) = &inspect.title_block {
        if let Some(v) = &tb.drawing_no {
            push_keyword_tokens(v, &mut seen, &mut out);
        }
        if let Some(v) = &tb.drawing_title {
            push_keyword_tokens(v, &mut seen, &mut out);
        }
        if let Some(v) = &tb.project {
            push_keyword_tokens(v, &mut seen, &mut out);
        }
        if let Some(v) = &tb.company {
            push_keyword_tokens(v, &mut seen, &mut out);
        }
        for v in tb.fields.values() {
            push_keyword_tokens(v, &mut seen, &mut out);
        }
    }
    for gt in &inspect.grid_tables {
        if let Some(t) = &gt.table_title {
            push_keyword_tokens(t, &mut seen, &mut out);
        }
    }
    for nt in &inspect.native_tables {
        if let Some(t) = &nt.table_title {
            push_keyword_tokens(t, &mut seen, &mut out);
        }
    }
    for dn in &inspect.design_notes {
        push_keyword_tokens(&dn.header, &mut seen, &mut out);
    }
    for cc in inspect.callout_clusters.iter().take(40) {
        if out.len() >= 120 {
            break;
        }
        push_keyword_tokens(&cc.text, &mut seen, &mut out);
    }
    for t in inspect.texts.iter().take(80) {
        if out.len() >= 120 {
            break;
        }
        push_keyword_tokens(&t.text, &mut seen, &mut out);
    }
    out
}

fn build_search_record(
    file_str: &str,
    rel_path: &str,
    inspect: &InspectOutput,
) -> CatalogSearchRecord {
    let mut tb_fields: Vec<(String, String)> = Vec::new();
    let mut drawing_no = None;
    let mut drawing_title = None;
    if let Some(tb) = &inspect.title_block {
        drawing_no = tb.drawing_no.clone();
        drawing_title = tb.drawing_title.clone();
        if let Some(v) = &tb.company {
            tb_fields.push(("company".to_string(), v.clone()));
        }
        if let Some(v) = &tb.project {
            tb_fields.push(("project".to_string(), v.clone()));
        }
        if let Some(v) = &drawing_title {
            tb_fields.push(("drawing_title".to_string(), v.clone()));
        }
        if let Some(v) = &drawing_no {
            tb_fields.push(("drawing_no".to_string(), v.clone()));
        }
        if let Some(v) = &tb.scale {
            tb_fields.push(("scale".to_string(), v.clone()));
        }
        if let Some(v) = &tb.date {
            tb_fields.push(("date".to_string(), v.clone()));
        }
        let mut keys: Vec<_> = tb.fields.keys().cloned().collect();
        keys.sort();
        for k in keys {
            if let Some(v) = tb.fields.get(&k) {
                tb_fields.push((k, v.clone()));
            }
        }
        for row in &tb.raw_rows {
            if !row.trim().is_empty() {
                tb_fields.push(("raw_row".to_string(), row.clone()));
            }
        }
    }

    let mut tables = Vec::new();
    for gt in &inspect.grid_tables {
        tables.push(SearchableTable {
            title: gt.table_title.clone(),
            rows: gt.rows.clone(),
        });
    }
    for nt in &inspect.native_tables {
        tables.push(SearchableTable {
            title: nt.table_title.clone(),
            rows: nt.rows.clone(),
        });
    }

    let mut design_notes = Vec::new();
    for dn in &inspect.design_notes {
        if !dn.header.trim().is_empty() {
            design_notes.push(dn.header.clone());
        }
        for line in &dn.lines {
            if !line.trim().is_empty() {
                design_notes.push(line.clone());
            }
        }
    }

    let mut seen_texts = HashSet::new();
    let mut texts = Vec::new();
    for t in &inspect.texts {
        let s = t.text.trim();
        if !s.is_empty() && seen_texts.insert(s.to_string()) {
            texts.push(s.to_string());
        }
    }

    CatalogSearchRecord {
        file: file_str.to_string(),
        rel_path: rel_path.to_string(),
        drawing_no,
        drawing_title,
        ok: true,
        title_block_fields: tb_fields,
        tables,
        design_notes,
        texts,
    }
}

/// The third item is `None` without a project graph; `Some(Err)` means the member could not be
/// reduced into the graph (including drawings that failed to load). A catalog row that fails
/// only under the caller's layout or rotation still yields its reduced member.
type CatalogRow = (
    CatalogEntry,
    CatalogSearchRecord,
    Option<Result<crate::project_audit::ReducedMember, String>>,
);

/// Catalog inspect of one drawing under the caller's layout: the inspect, its frame count and
/// its frame-detection error.
type CatalogInspect = (InspectOutput, Option<usize>, Option<String>);

/// Inspect one drawing for its catalog row (caller's `layout_arg` / `auto_rotate`) and, with
/// `with_graph`, reduce it into the project graph through the shared member reduction of
/// `project_audit` (`reduce_loaded_member`) under the project layout and rotation. The
/// catalog inspect is reused when the caller's arguments equal the project ones; otherwise
/// the project inspect runs in the same request scope, so the document identity is derived
/// once per request.
fn process_single_catalog_file(
    idx: usize,
    rel_path: &str,
    path: &Path,
    layout_arg: &str,
    auto_rotate: bool,
    with_graph: bool,
    dst: Option<&crate::project_audit::DstSheet>,
) -> CatalogRow {
    use crate::project_audit::{PROJECT_AUTO_ROTATE, PROJECT_LAYOUT};
    let file_str = path.to_string_lossy().into_owned();
    let file_name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| rel_path.to_string());
    let size_kb = fs::metadata(path)
        .map(|m| ((m.len() as f64 / 1024.0) * 100.0).round() / 100.0)
        .unwrap_or(0.0);
    let reuse_catalog =
        layout_arg.eq_ignore_ascii_case(PROJECT_LAYOUT) && auto_rotate == PROJECT_AUTO_ROTATE;

    type Loaded = (Result<CatalogInspect, String>, Option<Result<crate::project_audit::ReducedMember, String>>);
    let res = panic::catch_unwind(AssertUnwindSafe(|| -> Result<Loaded, String> {
        crate::cache_version::check_cancelled()?;
        // Version reads around the uncached parse give each member its own request identity.
        let version = crate::cache_version::FileVersion::read(path, None)?;
        let (doc, probe) = load_cad_doc(path)?;
        if !version.unchanged(path) {
            return Err("InputChanged: drawing changed during request".into());
        }
        let project_probe = with_graph.then(|| probe.clone());
        // The project graph keeps the book-level probe; the catalog row reports its own sheet.
        let mut probe = probe;
        probe.project_layout(layout_arg);
        let (catalog, project) = crate::doc_loader::with_request_version(&file_str, version, || {
            let catalog = inspect_doc_rs(&file_str, &doc, probe, layout_arg, auto_rotate);
            let project = project_probe
                .filter(|_| !(reuse_catalog && catalog.is_ok()))
                .map(|probe| crate::project_audit::project_inspect(&file_str, &doc, probe));
            (catalog, project)
        });
        let catalog_frames = catalog
            .as_ref()
            .ok()
            .map(|inspect| detect_frames_from_loaded(&file_str, &doc, inspect, layout_arg, auto_rotate));
        crate::cache_version::check_cancelled()?;
        // A failed reduction only keeps this member out of the project graph.
        let member = with_graph.then(|| {
            let project_frames;
            let (inspect, frames) = match &project {
                Some(project) => {
                    let inspect = project.as_ref().map_err(Clone::clone)?;
                    project_frames = detect_frames_from_loaded(
                        &file_str,
                        &doc,
                        inspect,
                        PROJECT_LAYOUT,
                        PROJECT_AUTO_ROTATE,
                    );
                    (inspect, project_frames.as_ref().ok())
                }
                None => {
                    let inspect = catalog.as_ref().map_err(Clone::clone)?;
                    (inspect, catalog_frames.as_ref().and_then(|f| f.as_ref().ok()))
                }
            };
            crate::project_audit::reduce_loaded_member(rel_path, &file_str, &doc, inspect, frames, dst, false)
        });
        let vis = catalog.as_ref().map_or(0, |inspect| inspect.visible_entities);
        let catalog = catalog.map(|inspect| {
            let (frame_count, frame_error) = match &catalog_frames {
                Some(Ok(f)) => (Some(f.frame_count), None),
                Some(Err(err)) => (None, Some(err.clone())),
                None => (None, None),
            };
            (inspect, frame_count, frame_error)
        });
        drop(catalog_frames);
        drop(project);
        drop(doc);
        maybe_trim_heap(vis);
        Ok((catalog, member))
    }));

    let (catalog, member) = match res {
        Ok(Ok(loaded)) => loaded,
        Ok(Err(err_msg)) => (Err(err_msg.clone()), with_graph.then(|| Err(err_msg))),
        Err(_) => {
            let err_msg = "Internal panic while parsing drawing".to_string();
            (Err(err_msg.clone()), with_graph.then(|| Err(err_msg)))
        }
    };
    let elapsed_ms: Option<u64> = None;
    match catalog {
        Ok((inspect, frame_count, frame_error)) => {
            let mut table_titles: Vec<String> = Vec::new();
            for gt in &inspect.grid_tables {
                if let Some(t) = &gt.table_title {
                    table_titles.push(t.clone());
                }
            }
            for nt in &inspect.native_tables {
                if let Some(t) = &nt.table_title {
                    table_titles.push(t.clone());
                }
            }
            let design_note_count: usize = inspect
                .design_notes
                .iter()
                .map(|d| d.line_count.max(1))
                .sum();
            let design_notes_preview: Vec<String> = inspect
                .design_notes
                .iter()
                .flat_map(|d| {
                    if d.lines.is_empty() {
                        vec![truncate_chars(&d.header, 120)]
                    } else {
                        d.lines.iter().take(2).map(|l| truncate_chars(l, 120)).collect()
                    }
                })
                .take(5)
                .collect();

            let search_rec = build_search_record(&file_str, rel_path, &inspect);
            let entry = CatalogEntry {
                index: idx + 1,
                file: file_str,
                file_name,
                rel_path: rel_path.to_string(),
                size_kb,
                version: inspect.probe.version_code.clone(),
                ok: true,
                doc_id: inspect.doc_id.clone(),
                error: None,
                active_layout: inspect.active_layout.clone(),
                visible_entities: inspect.visible_entities,
                text_count: inspect.texts.len(),
                table_count: inspect.grid_tables.len() + inspect.native_tables.len(),
                frame_count,
                frame_error,
                design_note_count,
                title_block: inspect.title_block.clone(),
                table_titles,
                design_notes_preview,
                needs_oda_fallback: inspect.needs_oda_fallback,
                elapsed_ms,
                keywords: build_keywords_for_inspect(&inspect),
            };
            (entry, search_rec, member)
        }
        Err(err_msg) => {
            let entry = CatalogEntry {
                index: idx + 1,
                file: file_str.clone(),
                file_name,
                rel_path: rel_path.to_string(),
                size_kb,
                version: None,
                ok: false,
                doc_id: None,
                error: Some(err_msg),
                active_layout: String::new(),
                visible_entities: 0,
                text_count: 0,
                table_count: 0,
                frame_count: None,
                frame_error: None,
                design_note_count: 0,
                title_block: None,
                table_titles: Vec::new(),
                design_notes_preview: Vec::new(),
                needs_oda_fallback: false,
                elapsed_ms,
                keywords: Vec::new(),
            };
            let rec = CatalogSearchRecord {
                file: file_str,
                rel_path: rel_path.to_string(),
                drawing_no: None,
                drawing_title: None,
                ok: false,
                title_block_fields: Vec::new(),
                tables: Vec::new(),
                design_notes: Vec::new(),
                texts: Vec::new(),
            };
            (entry, rec, member)
        }
    }
}

/// Discover all `.dwg`/`.dxf` drawings in `input_dir`, inspect them in parallel with `rayon`,
/// and write `catalog.json`, UTF-8 BOM `catalog_summary.csv`, and `catalog_search.jsonl` into `out_dir`.
/// Dedicated bounded Rayon pool for outer multi-file batch jobs.
/// Isolates outer file-level parallelism (<= 4 workers, 8 MiB stack) from inner `acadrust` /
/// `i_overlay` global-pool parallelism so work-stealing never stacks many half-decoded mega
/// drawings in RAM. Transient OS thread-spawn failures do not permanently poison the pool slot.
pub(crate) fn batch_rayon_pool() -> Option<std::sync::Arc<rayon::ThreadPool>> {
    static POOL: std::sync::OnceLock<std::sync::Mutex<Option<std::sync::Arc<rayon::ThreadPool>>>> =
        std::sync::OnceLock::new();
    let cell = POOL.get_or_init(|| std::sync::Mutex::new(None));
    let mut guard = cell.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(ref p) = *guard {
        return Some(std::sync::Arc::clone(p));
    }
    let cores = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(2);
    let threads = cad_runtime::runtime_config::RuntimeConfig::from_env()
        .batch_threads
        .unwrap_or(cores.div_ceil(2))
        .clamp(1, 4);
    let built = rayon::ThreadPoolBuilder::new()
        .num_threads(threads)
        .stack_size(8 * 1024 * 1024)
        .thread_name(|i| format!("cadpeek-batch-{i}"))
        .build()
        .ok()
        .map(std::sync::Arc::new)?;
    *guard = Some(std::sync::Arc::clone(&built));
    Some(built)
}

/// Process-wide serialization gate for mega drawings (>= 10 MB) so concurrent MCP workers
/// invoking `batch_catalog_rs` never decode multiple mega drawings in RAM simultaneously.
pub(crate) fn mega_file_gate() -> &'static std::sync::Mutex<()> {
    static GATE: std::sync::OnceLock<std::sync::Mutex<()>> = std::sync::OnceLock::new();
    GATE.get_or_init(|| std::sync::Mutex::new(()))
}

pub fn batch_catalog_rs(
    input_dir: &str,
    out_dir: &str,
    recursive: bool,
    layout_arg: &str,
    auto_rotate: bool,
    max_files: Option<usize>,
) -> Result<BatchCatalogOutcome, String> {
    catalog_impl(input_dir, out_dir, recursive, layout_arg, auto_rotate, max_files, false)
}

pub fn inspect_directory_rs(
    input_dir: &str, out_dir: &str, recursive: bool, layout_arg: &str,
    auto_rotate: bool, max_files: Option<usize>,
) -> Result<BatchCatalogOutcome, String> {
    catalog_impl(input_dir, out_dir, recursive, layout_arg, auto_rotate, max_files, true)
}

fn catalog_impl(
    input_dir: &str, out_dir: &str, recursive: bool, layout_arg: &str,
    auto_rotate: bool, max_files: Option<usize>, with_graph: bool,
) -> Result<BatchCatalogOutcome, String> {
    crate::rule_telemetry::record_hit("batch_frames.batch_catalog");
    let DiscoveredCadFiles { files, skipped_dirs, total_found, dst_files, .. } =
        discover_cad_files(input_dir, Path::new(out_dir), recursive, max_files, with_graph)?;
    let out_root = Path::new(out_dir);
    create_output_dir(CATALOG_OUT_LABEL, out_dir).map_err(String::from)?;

    use crate::cache_version::{check_cancelled, wait_for_key};
    use tempfile::NamedTempFile;

    // Sheet sets in the directory apply to the project graph only; one that cannot be parsed
    // counts as a failed project file instead of failing the catalog.
    let mut dst_sheets = Vec::new();
    let mut dst_failed = 0usize;
    if !dst_files.is_empty() {
        let canon_root = Path::new(input_dir)
            .canonicalize()
            .map_err(|e| format!("Failed resolving input dir {input_dir}: {e}"))?;
        for (_, dst_path) in &dst_files {
            check_cancelled()?;
            match crate::project_audit::read_dst_index(dst_path, &canon_root) {
                Ok(index) => dst_sheets.extend(index.sheets),
                Err(_) => dst_failed += 1,
            }
        }
    }
    let dst_by_key = crate::project_audit::dst_sheets_by_key(&dst_sheets);

    check_cancelled()?;
    let search_tmp = NamedTempFile::new_in(out_root)
        .map_err(|e| format!("Failed creating temp catalog_search.jsonl: {e}"))?;
    let mut search_out = BufWriter::with_capacity(64 * 1024, search_tmp.as_file());
    let request = cad_kernel::request_ctx::RequestContext::capture();
    let pool = batch_rayon_pool();
    let batch_size = pool.as_ref().map_or(1, |pool| pool.current_num_threads());
    let mut entries = Vec::with_capacity(files.len());
    let mut sheets = Vec::new();
    let mut members = Vec::new();
    let mut graph_failed = 0usize;

    // Discovery already sorted and truncated the list. Collect only one worker
    // window, preserving indexed Rayon order even when a later file finishes first.
    const MEGA_FILE_THRESHOLD_BYTES: u64 = 10 * 1024 * 1024;
    while entries.len() < files.len() {
        check_cancelled()?;
        let first = entries.len();
        let window = &files[first..files.len().min(first + batch_size)];
        let count = window.iter().position(|(_, path)| {
            fs::metadata(path).is_ok_and(|m| m.len() >= MEGA_FILE_THRESHOLD_BYTES)
        }).unwrap_or(window.len());
        let process = |i: usize| {
            let (rel, path) = &window[i];
            let dst = dst_by_key.get(rel.as_str()).copied();
            process_single_catalog_file(first + i, rel, path, layout_arg, auto_rotate, with_graph, dst)
        };
        let rows: Vec<CatalogRow> = if count == 0 {
            // Keep the large-file permit outside the Rayon pool and release it before I/O.
            let _permit = wait_for_key(mega_file_gate())?;
            check_cancelled()?;
            vec![process(0)]
        } else if let Some(pool) = pool.as_ref() {
            pool.install(|| {
                (0..count).into_par_iter().map(|i| request.run(|| process(i))).collect()
            })
        } else {
            vec![process(0)]
        };
        for (entry, record, member) in rows {
            check_cancelled()?;
            serde_json::to_writer(&mut search_out, &record)
                .map_err(|e| format!("Failed writing search record: {e}"))?;
            search_out.write_all(b"\n")
                .map_err(|e| format!("Failed writing newline to catalog_search.jsonl: {e}"))?;
            entries.push(entry);
            match member {
                Some(Ok(reduced)) => {
                    sheets.push(reduced.summary);
                    members.push(reduced.member);
                }
                Some(Err(_)) => graph_failed += 1,
                None => {}
            }
        }
    }
    search_out.flush().map_err(|e| format!("Failed flushing catalog_search.jsonl: {e}"))?;
    drop(search_out);
    drop(files);
    if let Some(pool) = pool {
        pool.broadcast(|_| crate::maybe_trim_heap(60_000));
    }
    check_cancelled()?;
    let succeeded = entries.iter().filter(|e| e.ok).count();
    let failed = entries.len().saturating_sub(succeeded);
    let elapsed_ms: Option<u64> = None;
    let mut degradation = cad_kernel::DegradationMeta::default();
    if !skipped_dirs.is_empty() {
        degradation.push(format!("skipped_unreadable_dirs({})", skipped_dirs.len()));
    }
    if let Some(limit) = max_files {
        if total_found > limit {
            degradation.push(format!("max_files_truncated(limit={limit},total={total_found})"));
        }
    }
    let frame_errors = entries.iter().filter(|e| e.frame_error.is_some()).count();
    if frame_errors > 0 {
        degradation.push(format!("frame_detection_failed({frame_errors})"));
    }

    let catalog_json_path = out_root.join("catalog.json");
    let catalog_csv_path = out_root.join("catalog_summary.csv");
    let catalog_jsonl_path = out_root.join("catalog_search.jsonl");

    let csv_tmp = NamedTempFile::new_in(out_root)
        .map_err(|e| format!("Failed creating temp catalog_summary.csv: {e}"))?
        .into_temp_path();
    csv_export::write_catalog_csv(&csv_tmp, &entries)?;

    let search_tmp_path = search_tmp.into_temp_path();
    let jsonl_checksum = checksum_file_xxh3(&search_tmp_path)?;
    let csv_checksum = checksum_file_xxh3(&csv_tmp)?;

    let now_dur = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let unix_s = now_dur.as_secs();
    let generation_id = next_catalog_generation_id(
        &jsonl_checksum.xxh3_128,
        &csv_checksum.xxh3_128,
        now_dur.as_nanos(),
    );
    let manifest = CatalogIntegrityManifest {
        generation_id: generation_id.clone(),
        build_id: crate::BUILD_ID.to_string(),
        catalog_search_jsonl: jsonl_checksum,
        catalog_summary_csv: csv_checksum,
    };

    let total_files = entries.len();
    let index_file = CatalogIndexFile {
        ok: true,
        generated_at_unix_s: unix_s,
        manifest: Some(manifest.clone()),
        input_dir: input_dir.to_string(),
        total_files,
        succeeded,
        failed,
        elapsed_ms,
        skipped_dirs: skipped_dirs.clone(),
        degradation: degradation.clone(),
        entries,
    };
    let json_tmp = NamedTempFile::new_in(out_root)
        .map_err(|e| format!("Failed creating temp catalog.json: {e}"))?;
    {
        let mut out = BufWriter::new(json_tmp.as_file());
        serde_json::to_writer_pretty(&mut out, &index_file)
            .map_err(|e| format!("Failed writing catalog.json: {e}"))?;
        out.flush().map_err(|e| format!("Failed flushing catalog.json: {e}"))?;
    }
    drop(index_file);
    check_cancelled()?;
    let project_graph = with_graph.then(|| {
        let graph = crate::project_audit::join_project_graph(sheets, &dst_sheets);
        crate::project_audit::directory_graph_summary(graph, &members, graph_failed + dst_failed)
    });

    // Stage all output before publication. Serialize competing writers in this
    // process and publish the manifest (`catalog.json`) last. Each rename is individually atomic,
    // and `manifest` checksums let readers detect any cross-process mix or partial replace.
    static PUBLISH: crate::cache_version::KeyLocks = crate::cache_version::KeyLocks::new();
    let directory = out_root.canonicalize()
        .map_err(|e| format!("Failed resolving output dir {out_dir}: {e}"))?;
    let publish = PUBLISH.acquire(&directory.to_string_lossy());
    let _publication = wait_for_key(&publish)?;
    let outputs = [
        (search_tmp_path, &catalog_jsonl_path),
        (csv_tmp, &catalog_csv_path),
        (json_tmp.into_temp_path(), &catalog_json_path),
    ];
    for (_, path) in &outputs {
        if path.is_dir() {
            return Err(format!("Catalog target is a directory: {}", path.display()));
        }
    }
    check_cancelled()?;
    for (tmp, path) in outputs {
        crate::cache_version::persist_temp_path_with_umask(tmp, path)
            .map_err(|e| format!("Failed finalizing {}: {}", path.display(), e.error))?;
    }
    Ok(BatchCatalogOutcome {
        project_graph,
        ok: true,
        input_dir: input_dir.to_string(),
        out_dir: out_dir.to_string(),
        total_files,
        succeeded,
        failed,
        elapsed_ms,
        catalog_json_path: catalog_json_path.to_string_lossy().into_owned(),
        catalog_csv_path: catalog_csv_path.to_string_lossy().into_owned(),
        catalog_jsonl_path: catalog_jsonl_path.to_string_lossy().into_owned(),
        generation_id,
        manifest: Some(manifest),
        skipped_dirs,
        degradation,
    })
}

fn validate_hex_digest(name: &str, digest: &str) -> Result<(), String> {
    if digest.len() != 32 || !digest.bytes().all(|b| b.is_ascii_hexdigit()) {
        let preview: String = digest.chars().take(12).collect();
        return Err(format!(
            "CatalogIntegrityError: malformed xxh3_128 digest for {name} in catalog.json manifest \
             (expected 32 ASCII hex chars, got {} bytes / {:?})",
            digest.len(),
            preview,
        ));
    }
    Ok(())
}

fn digest_prefix(digest: &str) -> String {
    digest.chars().take(12).collect()
}

fn checksum_reader_xxh3<R: std::io::Read>(
    reader: &mut R,
    label: &str,
) -> Result<CatalogFileChecksum, String> {
    let mut hasher = xxhash_rust::xxh3::Xxh3::new();
    let mut buf = [0u8; 64 * 1024];
    let mut total: u64 = 0;
    loop {
        let n = reader
            .read(&mut buf)
            .map_err(|e| format!("CatalogIntegrityError: failed reading {label}: {e}"))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        total = total.saturating_add(n as u64);
    }
    Ok(CatalogFileChecksum {
        bytes: total,
        xxh3_128: format!("{:032x}", hasher.digest128()),
    })
}

fn checksum_file_xxh3(path: &Path) -> Result<CatalogFileChecksum, String> {
    let mut f = File::open(path)
        .map_err(|e| format!("CatalogIntegrityError: failed opening {}: {e}", path.display()))?;
    checksum_reader_xxh3(&mut f, &path.display().to_string())
}

fn next_catalog_generation_id(jsonl_hash: &str, csv_hash: &str, unix_ns: u128) -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(1);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let mut hasher = xxhash_rust::xxh3::Xxh3::new();
    hasher.update(jsonl_hash.as_bytes());
    hasher.update(b":");
    hasher.update(csv_hash.as_bytes());
    hasher.update(&unix_ns.to_le_bytes());
    hasher.update(&std::process::id().to_le_bytes());
    hasher.update(&seq.to_le_bytes());
    format!("{:032x}", hasher.digest128())
}

const MAX_CATALOG_DEGRADED_REASONS: usize = 32;
const MAX_CATALOG_DEGRADED_REASON_BYTES: usize = 256;

#[derive(Default)]
struct CatalogDegradedReason(Option<String>);

impl<'de> Deserialize<'de> for CatalogDegradedReason {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        struct ReasonVisitor;
        impl<'de> serde::de::Visitor<'de> for ReasonVisitor {
            type Value = CatalogDegradedReason;

            fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
                formatter.write_str("a catalog degradation reason string or any ignored JSON value")
            }

            fn visit_str<E>(self, value: &str) -> Result<Self::Value, E>
            where
                E: serde::de::Error,
            {
                Ok(CatalogDegradedReason(
                    (value.len() <= MAX_CATALOG_DEGRADED_REASON_BYTES
                        && value.starts_with("max_files_truncated("))
                        .then(|| value.to_owned()),
                ))
            }

            fn visit_borrowed_str<E>(self, value: &'de str) -> Result<Self::Value, E>
            where
                E: serde::de::Error,
            {
                self.visit_str(value)
            }

            fn visit_string<E>(self, value: String) -> Result<Self::Value, E>
            where
                E: serde::de::Error,
            {
                if value.len() <= MAX_CATALOG_DEGRADED_REASON_BYTES
                    && value.starts_with("max_files_truncated(")
                {
                    Ok(CatalogDegradedReason(Some(value)))
                } else {
                    Ok(CatalogDegradedReason(None))
                }
            }

            fn visit_unit<E>(self) -> Result<Self::Value, E>
            where
                E: serde::de::Error,
            {
                Ok(CatalogDegradedReason(None))
            }

            fn visit_none<E>(self) -> Result<Self::Value, E>
            where
                E: serde::de::Error,
            {
                Ok(CatalogDegradedReason(None))
            }

            fn visit_bool<E>(self, _value: bool) -> Result<Self::Value, E>
            where
                E: serde::de::Error,
            {
                Ok(CatalogDegradedReason(None))
            }

            fn visit_i64<E>(self, _value: i64) -> Result<Self::Value, E>
            where
                E: serde::de::Error,
            {
                Ok(CatalogDegradedReason(None))
            }

            fn visit_u64<E>(self, _value: u64) -> Result<Self::Value, E>
            where
                E: serde::de::Error,
            {
                Ok(CatalogDegradedReason(None))
            }

            fn visit_f64<E>(self, _value: f64) -> Result<Self::Value, E>
            where
                E: serde::de::Error,
            {
                Ok(CatalogDegradedReason(None))
            }

            fn visit_bytes<E>(self, _value: &[u8]) -> Result<Self::Value, E>
            where
                E: serde::de::Error,
            {
                Ok(CatalogDegradedReason(None))
            }

            fn visit_seq<A>(self, mut seq: A) -> Result<Self::Value, A::Error>
            where
                A: serde::de::SeqAccess<'de>,
            {
                while seq.next_element::<serde::de::IgnoredAny>()?.is_some() {}
                Ok(CatalogDegradedReason(None))
            }

            fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
            where
                A: serde::de::MapAccess<'de>,
            {
                while map
                    .next_entry::<serde::de::IgnoredAny, serde::de::IgnoredAny>()?
                    .is_some()
                {}
                Ok(CatalogDegradedReason(None))
            }
        }

        deserializer.deserialize_any(ReasonVisitor)
    }
}

#[derive(Default)]
struct CatalogDegradedReasons(Vec<String>);

impl<'de> Deserialize<'de> for CatalogDegradedReasons {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        struct ReasonsVisitor;
        impl<'de> serde::de::Visitor<'de> for ReasonsVisitor {
            type Value = CatalogDegradedReasons;

            fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
                formatter.write_str("optional catalog degradation reason array")
            }

            fn visit_unit<E>(self) -> Result<Self::Value, E>
            where
                E: serde::de::Error,
            {
                Ok(CatalogDegradedReasons::default())
            }

            fn visit_none<E>(self) -> Result<Self::Value, E>
            where
                E: serde::de::Error,
            {
                Ok(CatalogDegradedReasons::default())
            }

            fn visit_str<E>(self, _value: &str) -> Result<Self::Value, E>
            where
                E: serde::de::Error,
            {
                Ok(CatalogDegradedReasons::default())
            }

            fn visit_bool<E>(self, _value: bool) -> Result<Self::Value, E>
            where
                E: serde::de::Error,
            {
                Ok(CatalogDegradedReasons::default())
            }

            fn visit_i64<E>(self, _value: i64) -> Result<Self::Value, E>
            where
                E: serde::de::Error,
            {
                Ok(CatalogDegradedReasons::default())
            }

            fn visit_u64<E>(self, _value: u64) -> Result<Self::Value, E>
            where
                E: serde::de::Error,
            {
                Ok(CatalogDegradedReasons::default())
            }

            fn visit_f64<E>(self, _value: f64) -> Result<Self::Value, E>
            where
                E: serde::de::Error,
            {
                Ok(CatalogDegradedReasons::default())
            }

            fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
            where
                A: serde::de::MapAccess<'de>,
            {
                while map
                    .next_entry::<serde::de::IgnoredAny, serde::de::IgnoredAny>()?
                    .is_some()
                {}
                Ok(CatalogDegradedReasons::default())
            }

            fn visit_seq<A>(self, mut seq: A) -> Result<Self::Value, A::Error>
            where
                A: serde::de::SeqAccess<'de>,
            {
                let mut reasons = Vec::new();
                while let Some(reason) = seq.next_element::<CatalogDegradedReason>()? {
                    if let Some(reason) = reason.0 {
                        if reasons.len() < MAX_CATALOG_DEGRADED_REASONS {
                            reasons.push(reason);
                        }
                    }
                }
                Ok(CatalogDegradedReasons(reasons))
            }
        }

        deserializer.deserialize_any(ReasonsVisitor)
    }
}

#[derive(Default, Deserialize)]
struct CatalogHeader {
    #[serde(default)]
    manifest: Option<CatalogIntegrityManifest>,
    #[serde(default)]
    degraded_reasons: CatalogDegradedReasons,
}

fn load_catalog_header(catalog_dir: &Path) -> Result<CatalogHeader, String> {
    let path = catalog_dir.join("catalog.json");
    if !path.is_file() {
        return Ok(CatalogHeader::default());
    }
    let file = File::open(path)
        .map_err(|e| format!("CatalogIntegrityError: failed opening catalog.json: {e}"))?;
    let header: CatalogHeader = serde_json::from_reader(BufReader::new(file))
        .map_err(|e| format!("CatalogIntegrityError: invalid catalog.json: {e}"))?;
    if let Some(manifest) = &header.manifest {
        validate_hex_digest("catalog_search.jsonl", &manifest.catalog_search_jsonl.xxh3_128)?;
        validate_hex_digest("catalog_summary.csv", &manifest.catalog_summary_csv.xxh3_128)?;
    }
    Ok(header)
}

fn catalog_coverage_from_header(header: &CatalogHeader) -> cad_kernel::DegradationMeta {
    let reasons = header.degraded_reasons.0.clone();
    cad_kernel::DegradationMeta::from_reasons(
        reasons.into_iter().filter(|reason| reason.starts_with("max_files_truncated(")),
    )
}

fn load_catalog_manifest(catalog_dir: &Path) -> Result<Option<CatalogIntegrityManifest>, String> {
    Ok(load_catalog_header(catalog_dir)?.manifest)
}

fn check_digest_match(
    name: &str,
    generation_id: &str,
    expected: &CatalogFileChecksum,
    actual: &CatalogFileChecksum,
) -> Result<(), String> {
    if actual.bytes != expected.bytes || !actual.xxh3_128.eq_ignore_ascii_case(&expected.xxh3_128) {
        return Err(format!(
            "CatalogIntegrityError: {name} checksum/size mismatch against catalog.json manifest \
             (generation={generation_id}; expected {} bytes/{}, got {} bytes/{}) — possible cross-process mix or partial write; rebuild catalog",
            expected.bytes,
            digest_prefix(&expected.xxh3_128),
            actual.bytes,
            digest_prefix(&actual.xxh3_128),
        ));
    }
    Ok(())
}

/// Streaming reader wrapper that incrementally computes XXH3-128 and byte count over every byte
/// consumed during scan, detecting in-place writes made to the same inode mid-scan.
struct VerifyingStreamReader<R: std::io::Read> {
    inner: R,
    hasher: xxhash_rust::xxh3::Xxh3,
    bytes: u64,
}

impl<R: std::io::Read> VerifyingStreamReader<R> {
    fn new(inner: R) -> Self {
        Self {
            inner,
            hasher: xxhash_rust::xxh3::Xxh3::new(),
            bytes: 0,
        }
    }

    fn finish_checksum(&self) -> CatalogFileChecksum {
        CatalogFileChecksum {
            bytes: self.bytes,
            xxh3_128: format!("{:032x}", self.hasher.digest128()),
        }
    }
}

impl<R: std::io::Read> std::io::Read for VerifyingStreamReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.inner.read(buf)?;
        if n > 0 {
            self.hasher.update(&buf[..n]);
            self.bytes = self.bytes.saturating_add(n as u64);
        }
        Ok(n)
    }
}

/// Verified catalog JSONL source immune to both atomic replacement AND in-place overwrites.
enum VerifiedCatalogSource {
    /// Immutable in-memory snapshot verified once against `catalog.json` (used for <= 64 MiB).
    Snapshot {
        bytes: Vec<u8>,
        _budget: crate::memory_budget::Reservation<'static>,
    },
    /// Streaming verified descriptor with post-scan XXH3-128 re-verification (used for > 64 MiB).
    VerifiedStream {
        file: File,
        expected: CatalogFileChecksum,
        generation_id: String,
    },
    /// Legacy standalone JSONL without a manifest.
    UnverifiedFile(File),
}

const MAX_CATALOG_SNAPSHOT_BYTES: u64 = 64 * 1024 * 1024;
/// Bound one JSONL record independently of the total catalog snapshot.
/// A malformed or hostile standalone catalog must not make `read_line` grow
/// an unbounded allocation before JSON parsing can reject it.
const MAX_CATALOG_RECORD_BYTES: usize = 8 * 1024 * 1024;

fn open_verified_catalog_source(
    catalog_dir: &Path,
    manifest: Option<CatalogIntegrityManifest>,
) -> Result<VerifiedCatalogSource, String> {
    use std::io::{Read, Seek, SeekFrom};
    let jsonl_path = catalog_dir.join("catalog_search.jsonl");
    let mut jsonl_file = File::open(&jsonl_path).map_err(|e| {
        if let Some(ref m) = manifest {
            format!(
                "CatalogIntegrityError: missing/unreadable catalog_search.jsonl required by catalog.json manifest (generation={}): {e}",
                m.generation_id
            )
        } else {
            format!("Catalog search index not found: {}", jsonl_path.display())
        }
    })?;
    let Some(m) = manifest else {
        return Ok(VerifiedCatalogSource::UnverifiedFile(jsonl_file));
    };

    let csv_path = catalog_dir.join("catalog_summary.csv");
    if !csv_path.is_file() {
        return Err(format!(
            "CatalogIntegrityError: missing catalog_summary.csv required by catalog.json manifest (generation={})",
            m.generation_id
        ));
    }

    // Prefer an immutable in-memory verified snapshot when within budget (<= 64 MiB) so
    // neither atomic rename NOR in-place writes to the same inode can mutate scanned bytes.
    if m.catalog_search_jsonl.bytes <= MAX_CATALOG_SNAPSHOT_BYTES {
        let cap = (m.catalog_search_jsonl.bytes as usize).saturating_add(1);
        if let Ok(budget_guard) = crate::memory_budget::reserve("catalog search", cap) {
            let mut bytes = Vec::with_capacity(m.catalog_search_jsonl.bytes as usize);
            let mut hasher = xxhash_rust::xxh3::Xxh3::new();
            let mut buf = [0u8; 64 * 1024];
            let mut total: u64 = 0;
            loop {
                let n = jsonl_file.read(&mut buf).map_err(|e| {
                    format!("CatalogIntegrityError: failed reading catalog_search.jsonl: {e}")
                })?;
                if n == 0 {
                    break;
                }
                total = total.saturating_add(n as u64);
                if total > m.catalog_search_jsonl.bytes {
                    return Err(format!(
                        "CatalogIntegrityError: catalog_search.jsonl size exceeded catalog.json manifest \
                         (generation={}; expected {} bytes, got >={} bytes) — possible concurrent write; rebuild catalog",
                        m.generation_id, m.catalog_search_jsonl.bytes, total
                    ));
                }
                hasher.update(&buf[..n]);
                bytes.extend_from_slice(&buf[..n]);
            }
            let actual_jsonl = CatalogFileChecksum {
                bytes: total,
                xxh3_128: format!("{:032x}", hasher.digest128()),
            };
            check_digest_match(
                "catalog_search.jsonl",
                &m.generation_id,
                &m.catalog_search_jsonl,
                &actual_jsonl,
            )?;
            let actual_csv = checksum_file_xxh3(&csv_path)?;
            check_digest_match(
                "catalog_summary.csv",
                &m.generation_id,
                &m.catalog_summary_csv,
                &actual_csv,
            )?;
            return Ok(VerifiedCatalogSource::Snapshot {
                bytes,
                _budget: budget_guard,
            });
        }
    }

    // Large catalog (> 64 MiB or tight budget): verify descriptor now AND re-verify every byte
    // actually consumed during the streaming scan via `VerifyingStreamReader`.
    let actual_jsonl = checksum_reader_xxh3(&mut jsonl_file, "catalog_search.jsonl")?;
    check_digest_match(
        "catalog_search.jsonl",
        &m.generation_id,
        &m.catalog_search_jsonl,
        &actual_jsonl,
    )?;
    let actual_csv = checksum_file_xxh3(&csv_path)?;
    check_digest_match(
        "catalog_summary.csv",
        &m.generation_id,
        &m.catalog_summary_csv,
        &actual_csv,
    )?;
    jsonl_file.seek(SeekFrom::Start(0)).map_err(|e| {
        format!("CatalogIntegrityError: failed rewinding verified catalog_search.jsonl: {e}")
    })?;
    Ok(VerifiedCatalogSource::VerifiedStream {
        file: jsonl_file,
        expected: m.catalog_search_jsonl,
        generation_id: m.generation_id,
    })
}

/// Open `catalog_search.jsonl` inside `catalog_dir` and verify it (plus `catalog_summary.csv`)
/// against `catalog.json`'s `manifest` on the **same open file descriptor**.
///
/// The returned `File` is rewound to offset 0 so callers scan the exact verified inode with zero
/// TOCTOU window even if another writer atomically replaces `catalog_search.jsonl` afterward.
pub fn open_verified_catalog_jsonl(
    catalog_dir: &Path,
) -> Result<(File, Option<CatalogIntegrityManifest>), String> {
    use std::io::{Seek, SeekFrom};
    let manifest = load_catalog_manifest(catalog_dir)?;
    let jsonl_path = catalog_dir.join("catalog_search.jsonl");
    let mut jsonl_file = File::open(&jsonl_path).map_err(|e| {
        if let Some(ref m) = manifest {
            format!(
                "CatalogIntegrityError: missing/unreadable catalog_search.jsonl required by catalog.json manifest (generation={}): {e}",
                m.generation_id
            )
        } else {
            format!("Catalog search index not found: {}", jsonl_path.display())
        }
    })?;
    if let Some(ref m) = manifest {
        let actual_jsonl = checksum_reader_xxh3(&mut jsonl_file, "catalog_search.jsonl")?;
        check_digest_match(
            "catalog_search.jsonl",
            &m.generation_id,
            &m.catalog_search_jsonl,
            &actual_jsonl,
        )?;
        let csv_path = catalog_dir.join("catalog_summary.csv");
        if !csv_path.is_file() {
            return Err(format!(
                "CatalogIntegrityError: missing catalog_summary.csv required by catalog.json manifest (generation={})",
                m.generation_id
            ));
        }
        let actual_csv = checksum_file_xxh3(&csv_path)?;
        check_digest_match(
            "catalog_summary.csv",
            &m.generation_id,
            &m.catalog_summary_csv,
            &actual_csv,
        )?;
        jsonl_file
            .seek(SeekFrom::Start(0))
            .map_err(|e| format!("CatalogIntegrityError: failed rewinding verified catalog_search.jsonl: {e}"))?;
    }
    Ok((jsonl_file, manifest))
}

/// Verify that `catalog.json`, `catalog_search.jsonl`, and `catalog_summary.csv` inside
/// `catalog_dir` belong to the same generation when `catalog.json` carries a `manifest`.
///
/// Returns `Ok(None)` for standalone legacy `.jsonl` directories without `catalog.json` or
/// without a `manifest` block, `Ok(Some(manifest))` when all three files match, or
/// `Err("CatalogIntegrityError: ...")` on cross-process mix, truncation, or corruption.
pub fn verify_catalog_integrity(
    catalog_dir: &Path,
) -> Result<Option<CatalogIntegrityManifest>, String> {
    let Some(manifest) = load_catalog_manifest(catalog_dir)? else {
        return Ok(None);
    };
    let (_, verified) = open_verified_catalog_jsonl(catalog_dir)?;
    Ok(verified.or(Some(manifest)))
}

// ===========================================================================
// 4. Cross-Drawing Catalog Search
// ===========================================================================

impl CatalogSearchHit {
    fn ranked(
        file: String,
        rel_path: String,
        hit_count: usize,
        mut matches: Vec<CatalogFieldMatch>,
    ) -> Option<Self> {
        matches.sort_by(|a, b| b.score.cmp(&a.score));
        matches.truncate(12);
        let top = matches.first()?;
        Some(Self {
            file,
            rel_path,
            drawing_no: None,
            drawing_title: None,
            source: top.source.clone(),
            score: top.score + hit_count.min(20) as u32,
            hit_count,
            matched_snippet: top.snippet.clone(),
            matches,
        })
    }
}

impl CatalogSearchOutput {
    fn empty(dir: &str, query: &str, is_regex: bool, offset: usize, limit: usize) -> Self {
        Self {
            ok: true,
            catalog_dir: dir.to_string(),
            query: query.to_string(),
            is_regex,
            total_drawings_searched: 0,
            matched_drawings: 0,
            total_hits: 0,
            offset,
            limit,
            truncated: false,
            next_offset: None,
            failed_drawings: 0,
            failed_files: Vec::new(),
            skipped_dirs: Vec::new(),
            degradation: cad_kernel::DegradationMeta::default(),
            results: Vec::new(),
        }
    }

    fn finish(mut self) -> Self {
        self.results.sort_by(|a, b| {
            b.score
                .cmp(&a.score)
                .then_with(|| b.hit_count.cmp(&a.hit_count))
                .then_with(|| a.rel_path.cmp(&b.rel_path))
        });
        self.matched_drawings = self.results.len();
        self.total_hits = self.results.iter().map(|hit| hit.hit_count).sum();
        let limit = if self.limit == 0 { self.matched_drawings } else { self.limit };
        self.results = self.results.into_iter().skip(self.offset).take(limit).collect();
        let end = self.offset.saturating_add(self.results.len());
        self.truncated = end < self.matched_drawings;
        self.next_offset = self.truncated.then_some(end);

        self.failed_files.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));
        self.failed_drawings = self.failed_files.len();
        if !self.skipped_dirs.is_empty() {
            self.degradation.push(format!("skipped_unreadable_dirs({})", self.skipped_dirs.len()));
        }
        if self.failed_drawings > 0 {
            self.degradation.push(format!("search_failed_files({})", self.failed_drawings));
        }
        self
    }
}

enum QueryMatcher {
    Substring(String),
    Regex(Regex),
}

impl QueryMatcher {
    fn find_range(&self, text: &str) -> Option<(usize, usize)> {
        match self {
            QueryMatcher::Substring(needle_lower) => {
                // Match case-insensitively on char-safe lowercased text via byte search when lengths match,
                // or map lowercased byte offsets back to original text byte offsets by walking chars
                // when Unicode case folding changes UTF-8 byte length (e.g. `İ` U+0130 -> `i\u{307}`) (#5.28).
                let hay_lower = text.to_lowercase();
                if let Some(pos) = hay_lower.find(needle_lower.as_str()) {
                    if hay_lower.len() == text.len() {
                        return Some((pos, (pos + needle_lower.len()).min(text.len())));
                    }
                    let match_end_lower = pos + needle_lower.len();
                    let mut lower_byte = 0usize;
                    let mut orig_start: Option<usize> = None;
                    let mut orig_end: Option<usize> = None;
                    for (orig_b, ch) in text.char_indices() {
                        let ch_lower_len: usize = ch.to_lowercase().map(char::len_utf8).sum();
                        let next_lower = lower_byte + ch_lower_len;
                        if orig_start.is_none() && next_lower > pos {
                            orig_start = Some(orig_b);
                        }
                        if next_lower >= match_end_lower {
                            orig_end = Some(orig_b + ch.len_utf8());
                            break;
                        }
                        lower_byte = next_lower;
                    }
                    let s = orig_start.unwrap_or(0);
                    let e = orig_end.unwrap_or(text.len()).max(s);
                    return Some((s, e));
                }
                None
            }
            QueryMatcher::Regex(re) => re.find(text).map(|m| (m.start(), m.end())),
        }
    }
}

fn make_snippet(text: &str, match_start: usize, match_end: usize, max_chars: usize) -> String {
    let trimmed = text.trim();
    if trimmed.chars().count() <= max_chars {
        return trimmed.to_string();
    }
    let char_indices: Vec<(usize, char)> = text.char_indices().collect();
    let total = char_indices.len();
    let start_ci = char_indices
        .partition_point(|&(b, _)| b < match_start)
        .min(total.saturating_sub(1));
    let end_ci = char_indices
        .partition_point(|&(b, _)| b < match_end)
        .clamp(start_ci, total);
    let half = max_chars / 2;
    let win_start = start_ci.saturating_sub(half / 2);
    let win_end = (win_start + max_chars).max(end_ci).min(total);
    let win_start = win_end.saturating_sub(max_chars);

    let b0 = char_indices[win_start].0;
    let b1 = if win_end < total {
        char_indices[win_end].0
    } else {
        text.len()
    };
    let mut s = String::new();
    if win_start > 0 {
        s.push('…');
    }
    s.push_str(text[b0..b1].trim());
    if win_end < total {
        s.push('…');
    }
    s
}

/// Search across all drawings in `{catalog_dir}/catalog_search.jsonl` (case-insensitive substring or regex),
/// ranking hits by engineering relevance (`title_block` > `table` > `design_note` > `text`).
pub fn search_catalog_rs(
    catalog_dir: &str,
    query: &str,
    is_regex: bool,
    limit: usize,
) -> Result<CatalogSearchOutput, String> {
    search_catalog_paged_rs(catalog_dir, query, is_regex, 0, limit)
}

/// Read one JSONL record without allowing a missing newline to grow memory
/// without bound. `BufRead::read_line` allocates until it sees a newline, so a
/// byte-by-byte limit must be enforced while consuming the buffered chunks.
fn read_catalog_record_limited(
    reader: &mut dyn BufRead,
    line: &mut String,
) -> Result<Option<usize>, String> {
    let mut bytes = Vec::with_capacity(8 * 1024);
    loop {
        let chunk = reader
            .fill_buf()
            .map_err(|e| format!("Failed reading catalog_search.jsonl: {e}"))?;
        if chunk.is_empty() {
            if bytes.is_empty() {
                return Ok(None);
            }
            break;
        }
        let take = chunk
            .iter()
            .position(|b| *b == b'\n')
            .map(|pos| pos + 1)
            .unwrap_or(chunk.len());
        if bytes.len().saturating_add(take) > MAX_CATALOG_RECORD_BYTES {
            return Err(format!(
                "CatalogIntegrityError: catalog_search.jsonl record exceeds maximum size of {} bytes",
                MAX_CATALOG_RECORD_BYTES
            ));
        }
        let finished = take < chunk.len() || chunk[take - 1] == b'\n';
        bytes.extend_from_slice(&chunk[..take]);
        reader.consume(take);
        if finished {
            break;
        }
    }
    *line = String::from_utf8(bytes)
        .map_err(|e| format!("Invalid UTF-8 in catalog_search.jsonl record: {e}"))?;
    Ok(Some(line.len()))
}

pub fn search_catalog_paged_rs(
    catalog_dir: &str,
    query: &str,
    is_regex: bool,
    offset: usize,
    limit: usize,
) -> Result<CatalogSearchOutput, String> {
    let q_trimmed = query.trim();
    if q_trimmed.is_empty() {
        return Err("Search query cannot be empty".to_string());
    }
    let matcher = if is_regex {
        if q_trimmed.len() > 2048 {
            return Err("Regex pattern exceeds maximum length of 2048 bytes".to_string());
        }
        let re = RegexBuilder::new(q_trimmed)
            .case_insensitive(true)
            .size_limit(2 * 1024 * 1024)
            .dfa_size_limit(2 * 1024 * 1024)
            .build()
            .map_err(|e| format!("Invalid regex pattern: {e}"))?;
        QueryMatcher::Regex(re)
    } else {
        QueryMatcher::Substring(q_trimmed.to_lowercase())
    };

    let cat_path = Path::new(catalog_dir);
    let (jsonl_path, source, degradation) = if cat_path.is_file() {
        let f = File::open(cat_path)
            .map_err(|e| format!("Failed opening {}: {e}", cat_path.display()))?;
        (
            cat_path.to_path_buf(),
            VerifiedCatalogSource::UnverifiedFile(f),
            cad_kernel::DegradationMeta::default(),
        )
    } else {
        // Use the header read for this generation; do not re-open it after scanning.
        let header = load_catalog_header(cat_path)?;
        let coverage = catalog_coverage_from_header(&header);
        let src = open_verified_catalog_source(cat_path, header.manifest)?;
        (cat_path.join("catalog_search.jsonl"), src, coverage)
    };

    let mut output = CatalogSearchOutput::empty(catalog_dir, query, is_regex, offset, limit);
    output.degradation = degradation;
    let mut scan_reader = |reader: &mut dyn std::io::BufRead| -> Result<(), String> {
        let mut line = String::new();
        loop {
            if read_catalog_record_limited(reader, &mut line)?.is_none() {
                break;
            }
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let rec: CatalogSearchRecord = serde_json::from_str(trimmed)
                .map_err(|e| format!("Corrupt JSONL record in {}: {e}", jsonl_path.display()))?;
            if !rec.ok {
                // Legacy and current search records carry the build status, not
                // the original parser error. Don't count failed builds as searched.
                output.failed_files.push(FailedSearchFile {
                    rel_path: rec.rel_path,
                    file: rec.file,
                    error: "Drawing failed to index when this catalog was built".to_string(),
                });
                continue;
            }
            output.total_drawings_searched += 1;

            let mut matches: Vec<CatalogFieldMatch> = Vec::new();
            let mut seen_snippets: HashSet<String> = HashSet::new();

            // 1. Title block (highest relevance)
            for (field, val) in &rec.title_block_fields {
                if let Some((s, e)) = matcher.find_range(val) {
                    let snip = make_snippet(val, s, e, 160);
                    if seen_snippets.insert(format!("tb:{snip}")) {
                        let bonus = if field == "drawing_no" || field == "drawing_title" {
                            20
                        } else {
                            0
                        };
                        matches.push(CatalogFieldMatch {
                            source: "title_block".to_string(),
                            field: Some(field.clone()),
                            snippet: snip,
                            score: 100 + bonus,
                        });
                    }
                }
            }

            // 2. Tables (high relevance)
            for tbl in &rec.tables {
                if let Some(title) = &tbl.title {
                    if let Some((s, e)) = matcher.find_range(title) {
                        let snip = make_snippet(title, s, e, 160);
                        if seen_snippets.insert(format!("tbl:{snip}")) {
                            matches.push(CatalogFieldMatch {
                                source: "table".to_string(),
                                field: Some("table_title".to_string()),
                                snippet: snip,
                                score: 90,
                            });
                        }
                    }
                }
                for row in &tbl.rows {
                    if let Some((s, e)) = matcher.find_range(row) {
                        let snip = make_snippet(row, s, e, 160);
                        if seen_snippets.insert(format!("tbl:{snip}")) {
                            matches.push(CatalogFieldMatch {
                                source: "table".to_string(),
                                field: tbl.title.clone(),
                                snippet: snip,
                                score: 75,
                            });
                        }
                    }
                }
            }

            // 3. Design notes (medium-high relevance)
            for note in &rec.design_notes {
                if let Some((s, e)) = matcher.find_range(note) {
                    let snip = make_snippet(note, s, e, 160);
                    if seen_snippets.insert(format!("dn:{snip}")) {
                        matches.push(CatalogFieldMatch {
                            source: "design_note".to_string(),
                            field: None,
                            snippet: snip,
                            score: 50,
                        });
                    }
                }
            }

            // 4. General texts
            for txt in &rec.texts {
                if let Some((s, e)) = matcher.find_range(txt) {
                    let snip = make_snippet(txt, s, e, 160);
                    if seen_snippets.insert(format!("tx:{snip}")) {
                        matches.push(CatalogFieldMatch {
                            source: "text".to_string(),
                            field: None,
                            snippet: snip,
                            score: 25,
                        });
                    }
                }
            }

            // Catalog hit counts refer to the deduplicated snippets before the display cap.
            if let Some(mut hit) = CatalogSearchHit::ranked(rec.file, rec.rel_path, matches.len(), matches) {
                hit.drawing_no = rec.drawing_no;
                hit.drawing_title = rec.drawing_title;
                output.results.push(hit);
            }
        }
        Ok(())
    };

    match source {
        VerifiedCatalogSource::Snapshot { bytes, .. } => {
            let mut reader = BufReader::new(std::io::Cursor::new(bytes));
            scan_reader(&mut reader)?;
        }
        VerifiedCatalogSource::VerifiedStream {
            file,
            expected,
            generation_id,
        } => {
            let mut reader = BufReader::new(VerifyingStreamReader::new(file));
            scan_reader(&mut reader)?;
            let post_checksum = reader.into_inner().finish_checksum();
            check_digest_match(
                "catalog_search.jsonl",
                &generation_id,
                &expected,
                &post_checksum,
            )?;
        }
        VerifiedCatalogSource::UnverifiedFile(file) => {
            let mut reader = BufReader::new(file);
            scan_reader(&mut reader)?;
        }
    }

    Ok(output.finish())
}

/// Search either a prebuilt catalog index (`catalog_search.jsonl`) or, when absent, walk a
/// directory of `.dwg`/`.dxf` files directly in parallel via [`search_file_rs`].
pub fn search_dir_or_catalog_rs(
    dir_or_catalog: &str,
    query: &str,
    is_regex: bool,
    layout_arg: &str,
    auto_rotate: bool,
    limit: usize,
) -> Result<CatalogSearchOutput, String> {
    search_dir_or_catalog_paged_rs(dir_or_catalog, query, is_regex, layout_arg, auto_rotate, 0, limit)
}

/// Cursor-paginated variant of [`search_dir_or_catalog_rs`] where `limit == 0` means unlimited.
pub fn search_dir_or_catalog_paged_rs(
    dir_or_catalog: &str,
    query: &str,
    is_regex: bool,
    layout_arg: &str,
    auto_rotate: bool,
    offset: usize,
    limit: usize,
) -> Result<CatalogSearchOutput, String> {
    let q_trimmed = query.trim();
    if q_trimmed.is_empty() {
        return Err("Search query cannot be empty".to_string());
    }
    let matcher = if is_regex {
        if q_trimmed.len() > 2048 {
            return Err("Invalid regex pattern: exceeds maximum length of 2048 bytes".to_string());
        }
        let re = RegexBuilder::new(q_trimmed)
            .case_insensitive(true)
            .size_limit(2 * 1024 * 1024)
            .dfa_size_limit(2 * 1024 * 1024)
            .build()
            .map_err(|e| format!("Invalid regex pattern: {e}"))?;
        QueryMatcher::Regex(re)
    } else {
        QueryMatcher::Substring(q_trimmed.to_lowercase())
    };
    if layout_arg.eq_ignore_ascii_case("all") {
        return Err(
            "InvalidArgs: directory text search requires one layout; use a layout name or auto (layout 'all' is supported for individual drawings)"
                .to_string(),
        );
    }

    let requested = Path::new(dir_or_catalog);
    let explicit_layout = !layout_arg.is_empty() && !layout_arg.eq_ignore_ascii_case("auto");
    let direct_index = requested.is_file()
        || requested.join("catalog_search.jsonl").is_file()
        || requested.join("catalog.json").is_file();
    if explicit_layout && requested.is_file() {
        return Err(
            "InvalidArgs: a standalone catalog index cannot select a layout; query the drawing directory with that layout or use auto to search indexed text"
                .to_string(),
        );
    }

    // An index stores text from the layout selected at build time, not each
    // drawing's layouts. An explicit layout needs source drawings instead.
    let nested = requested.join(".cadpeek_catalog");
    let root = if !explicit_layout
        && !direct_index
        && (nested.join("catalog_search.jsonl").is_file() || nested.join("catalog.json").is_file())
    {
        nested.as_path()
    } else {
        requested
    };
    let dir_or_catalog = root.to_string_lossy();
    if !explicit_layout && (root.is_file() || root.join("catalog_search.jsonl").is_file()) {
        return search_catalog_paged_rs(&dir_or_catalog, q_trimmed, is_regex, offset, limit);
    }
    if !root.is_dir() {
        return Err(format!(
            "Search target is neither a catalog index nor a directory: {}",
            root.display()
        ));
    }
    let mut files: Vec<(String, PathBuf)> = Vec::new();
    let mut skipped_dirs: Vec<SkippedDirEntry> = Vec::new();
    collect_cad_files_walk(
        root,
        root,
        true,
        None,
        &mut files,
        &mut skipped_dirs,
        &mut ProjectWalk::default(),
    )?;
    skipped_dirs.sort_by(|a, b| a.path.cmp(&b.path));
    let mut output = CatalogSearchOutput::empty(&dir_or_catalog, q_trimmed, is_regex, offset, limit);
    output.skipped_dirs = skipped_dirs;
    if files.is_empty() {
        if explicit_layout && direct_index {
            return Err(
                "InvalidArgs: a standalone catalog index cannot select a layout without source drawings; query the drawing directory or use auto to search indexed text"
                    .to_string(),
            );
        }
        return Ok(output.finish());
    }
    const MEGA_FILE_THRESHOLD_BYTES: u64 = 10 * 1024 * 1024;
    let (mega_files, small_files): (Vec<_>, Vec<_>) = files.into_iter().partition(|(_, p)| {
        fs::metadata(p)
            .map(|m| m.len() >= MEGA_FILE_THRESHOLD_BYTES)
            .unwrap_or(false)
    });
    let request = cad_kernel::request_ctx::RequestContext::capture();

    let search_one = |(rel_path, p): &(String, PathBuf)|
        -> Result<Option<(String, PathBuf, crate::SearchOutput)>, FailedSearchFile> {
        let p_str = p.to_string_lossy();
        match panic::catch_unwind(AssertUnwindSafe(|| {
            search_file_rs(&p_str, q_trimmed, is_regex, layout_arg, auto_rotate, 32)
        })) {
            Ok(Ok(res)) => {
                if res.hits.is_empty() {
                    Ok(None)
                } else {
                    Ok(Some((rel_path.clone(), p.clone(), res)))
                }
            }
            Ok(Err(err)) => Err(FailedSearchFile {
                rel_path: rel_path.clone(),
                file: p_str.into_owned(),
                error: err,
            }),
            Err(_) => Err(FailedSearchFile {
                rel_path: rel_path.clone(),
                file: p_str.into_owned(),
                error: "Internal panic while searching drawing".to_string(),
            }),
        }
    };

    let run_small = || -> Vec<Result<Option<(String, PathBuf, crate::SearchOutput)>, FailedSearchFile>> {
        small_files
            .par_iter()
            .map(|item| request.run(|| search_one(item)))
            .collect()
    };
    let mut raw_outcomes: Vec<Result<Option<(String, PathBuf, crate::SearchOutput)>, FailedSearchFile>> =
        if let Some(pool) = batch_rayon_pool() {
            pool.install(run_small)
        } else {
            run_small()
        };
    // Process mega drawings (>= 10 MB) sequentially so peak memory stays bounded to one mega doc.
    for item in &mega_files {
        let _permit = crate::cache_version::wait_for_key(mega_file_gate())?;
        crate::cache_version::check_cancelled()?;
        raw_outcomes.push(search_one(item));
    }

    crate::cache_version::check_cancelled()?;
    for outcome in raw_outcomes {
        let hit = match outcome {
            Ok(hit) => hit,
            Err(fail) => {
                output.failed_files.push(fail);
                continue;
            }
        };
        output.total_drawings_searched += 1;
        let Some((rel_path, p, sr)) = hit else { continue };
        let mut seen_snippets: HashSet<String> = HashSet::new();
        let mut matches: Vec<CatalogFieldMatch> = Vec::new();
        for h in &sr.hits {
            let score = match h.source {
                "table" => 75,
                "design_note" => 50,
                _ => 30,
            };
            const MAX_SNIPPET_CHARS: usize = 200;
            let prefix_end = h.text.char_indices().nth(MAX_SNIPPET_CHARS)
                .map_or(h.text.len(), |(byte, _)| byte);
            let prefix = &h.text[..prefix_end];
            // Keep the existing de-duplication, but do not display a prefix
            // that cuts off the term found in a long text entity.
            if seen_snippets.insert(format!("{}:{prefix}", h.source)) {
                let snippet = if prefix_end < h.text.len() {
                    matcher.find_range(&h.text)
                        .filter(|&(_, end)| end > prefix_end)
                        .map_or_else(|| prefix.to_string(), |(start, end)| {
                            // Reserve space for the optional leading/trailing ellipses.
                            make_snippet(&h.text, start, end, MAX_SNIPPET_CHARS - 2)
                        })
                } else {
                    prefix.to_string()
                };
                matches.push(CatalogFieldMatch {
                    source: h.source.to_string(),
                    field: h.handle.clone(),
                    snippet,
                    score,
                });
            }
        }
        // Live scans count every source hit, including duplicates and undisplayed snippets.
        if let Some(hit) = CatalogSearchHit::ranked(
            p.to_string_lossy().into_owned(), rel_path, sr.hit_count, matches,
        ) {
            output.results.push(hit);
        }
    }
    Ok(output.finish())
}

// ===========================================================================
// Unit Tests
// ===========================================================================

#[cfg(test)]
mod tests {
    use super::*;

    /// Each frame's raster reports its own fill fallbacks, and a clean frame keeps the exact
    /// manifest shape it had before the field existed.
    #[test]
    fn split_frame_item_reports_raster_fill_fallbacks_only_when_present() {
        let item = |fallbacks: usize| {
            let mut raster_degraded_reasons = Vec::new();
            crate::rich_ir::report_fill_fallbacks(fallbacks, &mut raster_degraded_reasons);
            SplitFrameExportItem {
                index: 1,
                bbox: [0.0, 0.0, 10.0, 5.0],
                padded_bbox: [-1.0, -1.0, 11.0, 6.0],
                drawing_no: None,
                drawing_title: None,
                text_count: 0,
                table_count: 0,
                jpg_path: Some("out/frame_1.jpg".into()),
                png_path: None,
                pdf_path: None,
                cad_path: None,
                error: None,
                raster_degraded_reasons,
                frame: FrameInfo {
                    index: 1,
                    bbox: [0.0, 0.0, 10.0, 5.0],
                    width: 10.0,
                    height: 5.0,
                    aspect_ratio: 2.0,
                    source: "test".into(),
                    layer: String::new(),
                    drawing_no: None,
                    drawing_no_source: None,
                    drawing_no_confidence: None,
                    drawing_title: None,
                    text_count: 0,
                    table_count: 0,
                    dims_count: 0,
                    table_titles: Vec::new(),
                    table_indices: Vec::new(),
                    design_notes: Vec::new(),
                    design_note_indices: Vec::new(),
                    design_note_counts: DesignNoteCounts::default(),
                    inferred_scale: None,
                    sub_views: Vec::new(),
                    sub_views_truncated: false,
                    total_sub_views_detected: 0,
                    title_block: None,
                },
            }
        };
        let clean = serde_json::to_value(item(0)).unwrap();
        assert!(clean.get("raster_degraded_reasons").is_none(), "{clean}");
        let single = serde_json::to_value(item(1)).unwrap();
        assert_eq!(
            single["raster_degraded_reasons"],
            serde_json::json!(["canonical_fill_fallback(1)"])
        );
        let many = serde_json::to_value(item(usize::MAX)).unwrap();
        let expected = format!("canonical_fill_fallback({})", usize::MAX);
        assert_eq!(many["raster_degraded_reasons"], serde_json::json!([expected]));
    }

    #[test]
    fn bbox_overlap_preserves_inverted_and_tiny_frame_rules() {
        let unit = [0.0, 0.0, 1.0, 1.0];
        for invalid in [[1.0, 0.0, 0.0, 1.0], [0.0, 1.0, 1.0, 0.0], [1.0, 0.0, 2.0, 1.0]] {
            assert_eq!(coincident_table_iou(invalid, unit), 0.0);
            assert_eq!(crate::symbol_match::bbox_iou(invalid, unit), 0.0);
        }
        let tiny = [0.0, 0.0, f64::MIN_POSITIVE, 0.5];
        let (inter, union) = intersection_union(tiny, tiny, 0.0);
        assert_eq!(box_iou(inter, union, f64::MIN_POSITIVE), 0.0);
        assert_eq!(coincident_table_iou(tiny, tiny), 1.0);
        let symbol = [0.0, 0.0, 1e-7, 1e-7];
        let area = 1e-7 * 1e-7;
        assert_eq!(crate::symbol_match::bbox_iou(symbol, symbol), area / (2e-9 - area));
    }

    #[test]
    fn subview_scale_reads_imperial_and_dual_unit_dimension_text() {
        let dim = |shown: &str, measured: f64| DimItem {
            shown: shown.to_string(),
            measured_cad: Some(measured),
            ..DimItem::default()
        };
        // 1:1 imperial details: the primary value, not the first digit or the
        // DIMALT conversion, decides the scale.
        let imperial = [
            dim(r#"9'-0" [2743]"#, 108.0),
            dim(r#"8'-8"\P[2642]"#, 104.0),
            dim(r#"0'-4""#, 4.0),
        ];
        let refs: Vec<&DimItem> = imperial.iter().collect();
        assert_eq!(infer_subview_scale(&refs), Some(1.0));
        // A 1:50 metric detail keeps reading the plain number.
        let metric = [dim("2000", 40.0), dim("1500", 30.0), dim("%%c20", 0.4)];
        let refs: Vec<&DimItem> = metric.iter().collect();
        assert_eq!(infer_subview_scale(&refs), Some(50.0));
        // A note or DIMPOST suffix around the conversion does not drop the
        // label to its first digit (9 / 108 would snap to 0.08, not 1:1).
        for shown in [
            r#"9'-0" [2 PLACES]"#,
            r#"9'-0" TYP [2743]"#,
            r#"9'-0" [2743]\PTYP"#,
        ] {
            let note = [dim(shown, 108.0)];
            let refs: Vec<&DimItem> = note.iter().collect();
            assert_eq!(infer_subview_scale(&refs), Some(1.0), "{shown}");
        }
    }

    fn text_at(x: f64, y: f64, height: f64) -> TextItem {
        let mut text = TextItem::default();
        text.cx = x;
        text.cy = y;
        text.height = height;
        text
    }

    fn mk_entry(idx: usize, no: &str, title: &str, table_titles: Vec<&str>) -> CatalogEntry {
        let mut fields = std::collections::BTreeMap::new();
        fields.insert("设计".to_string(), "张三".to_string());
        fields.insert("校核".to_string(), "李四".to_string());
        CatalogEntry {
            index: idx,
            file: format!("/tmp/dwg/sheet_{idx}.dwg"),
            file_name: format!("sheet_{idx}.dwg"),
            rel_path: format!("sub/sheet_{idx}.dwg"),
            size_kb: 123.45,
            version: Some("AC1032".to_string()),
            ok: true,
            doc_id: None,
            error: None,
            active_layout: "Model".to_string(),
            visible_entities: 420,
            text_count: 30,
            table_count: table_titles.len(),
            frame_count: Some(1),
            frame_error: None,
            design_note_count: 4,
            title_block: Some(TitleBlockInfo {
                attribute_bbox: None,
                source: "grid_table",
                bbox: [0.0, 0.0, 180.0, 60.0],
                company: Some("测试设计院".to_string()),
                project: Some("某水电站工程".to_string()),
                drawing_title: Some(title.to_string()),
                drawing_title_candidate: None,
                drawing_no: Some(no.to_string()),
                scale: Some("1:100".to_string()),
                date: Some("2026.10".to_string()),
                author: None,
                fields,
                fields_rejected: vec![],
                raw_rows: vec![],
                title_block_raw_cells: vec![],
                grid: vec![],
            }),
            table_titles: table_titles.into_iter().map(String::from).collect(),
            design_notes_preview: vec!["1. 混凝土强度等级C30".to_string()],
            needs_oda_fallback: false,
            elapsed_ms: Some(15),
            keywords: vec![no.to_string(), title.to_string()],
        }
    }

    #[test]
    fn test_nested_double_border_deduplication() {
        let cands = vec![
            // Sheet 1 outer border (841 x 594) + inner neatline border (inner/outer = 0.903 > 0.72)
            FrameCandidate {
                bbox: (0.0, 0.0, 841.0, 594.0),
                source: "lwpolyline".to_string(),
                layer: "TK".to_string(),
            },
            FrameCandidate {
                bbox: (25.0, 10.0, 831.0, 584.0),
                source: "lwpolyline".to_string(),
                layer: "TK".to_string(),
            },
            // Small title-block box nested inside Sheet 1 (area ratio < 0.1)
            FrameCandidate {
                bbox: (650.0, 10.0, 831.0, 80.0),
                source: "line_rect".to_string(),
                layer: "TK".to_string(),
            },
            // Sheet 2 side-by-side to the right (disjoint)
            FrameCandidate {
                bbox: (1000.0, 0.0, 1841.0, 594.0),
                source: "insert:A1".to_string(),
                layer: "0".to_string(),
            },
        ];

        let mut deduped = deduplicate_nested_frames(cands);
        sort_frames_reading_order(&mut deduped, |c| [c.bbox.0, c.bbox.1, c.bbox.2, c.bbox.3]);

        assert_eq!(deduped.len(), 2);
        assert_eq!(deduped[0].bbox, (0.0, 0.0, 841.0, 594.0));
        assert_eq!(deduped[0].source, "lwpolyline");
        assert_eq!(deduped[1].bbox, (1000.0, 0.0, 1841.0, 594.0));
        assert_eq!(deduped[1].source, "insert:A1");
    }

    #[test]
    fn test_tiled_multi_sheet_container_is_not_a_frame() {
        let mut cands = vec![FrameCandidate {
            bbox: (0.0, 0.0, 700.0, 700.0),
            source: "lwpolyline".to_string(),
            layer: "0".to_string(),
        }];
        for row in 0..3 {
            for col in 0..2 {
                let x = 35.0 + col as f64 * 330.0;
                let y = 35.0 + row as f64 * 220.0;
                cands.push(FrameCandidate {
                    bbox: (x, y, x + 300.0, y + 190.0),
                    source: "lwpolyline".to_string(),
                    layer: "TK".to_string(),
                });
            }
        }

        let filtered = drop_tiled_multi_sheet_containers(cands);
        assert_eq!(filtered.len(), 6);
        assert!(filtered.iter().all(|c| c.layer == "TK"));
        let deduped = deduplicate_nested_frames(filtered);
        assert_eq!(deduped.len(), 6);
    }

    #[test]
    fn test_a4_sheets_with_small_annotation_text_remain_tiled_members() {
        let mut cands = vec![FrameCandidate {
            bbox: (0.0, 0.0, 1000.0, 300.0),
            source: "lwpolyline".to_string(),
            layer: "0".to_string(),
        }];
        for col in 0..3 {
            let x = 30.0 + col as f64 * 310.0;
            cands.push(FrameCandidate {
                bbox: (x, 50.0, x + 297.0, 260.0),
                source: "lwpolyline".to_string(),
                layer: "TK".to_string(),
            });
        }

        let mut annotation = TextItem::default();
        annotation.cx = 100.0;
        annotation.cy = 100.0;
        annotation.height = 3.0;
        let (containers, members) = tiled_multi_sheet_container_members(&cands, &[annotation]);
        assert!(containers.contains(&0));
        assert_eq!(members.len(), 3);
    }

    #[test]
    fn test_mixed_size_tiled_sheets_include_singleton_size_in_annotation_ownership() {
        let mut cands = vec![FrameCandidate {
            bbox: (0.0, 0.0, 720.0, 500.0),
            source: "lwpolyline".to_string(),
            layer: "0".to_string(),
        }];
        for (x, y) in [(30.0, 260.0), (370.0, 260.0), (30.0, 30.0)] {
            cands.push(FrameCandidate {
                bbox: (x, y, x + 300.0, y + 210.0),
                source: "lwpolyline".to_string(),
                layer: "TK".to_string(),
            });
        }
        cands.push(FrameCandidate {
            bbox: (370.0, 60.0, 582.0, 210.0),
            source: "lwpolyline".to_string(),
            layer: "TK".to_string(),
        });
        let mut texts = vec![
            text_at(40.0, 270.0, 3.0),
            text_at(380.0, 270.0, 3.0),
            text_at(40.0, 40.0, 3.0),
        ];
        for row in 0..3 {
            texts.push(text_at(380.0, 70.0 + row as f64 * 10.0, 3.0));
        }

        let (containers, members) = tiled_multi_sheet_container_members(&cands, &texts);
        assert!(containers.contains(&0));
        assert_eq!(members.len(), 4);
    }

    #[test]
    fn test_detail_boxes_with_sheet_annotation_outside_do_not_demote_parent() {
        let mut cands = vec![FrameCandidate {
            bbox: (0.0, 0.0, 841.0, 594.0),
            source: "lwpolyline".to_string(),
            layer: "TK".to_string(),
        }];
        for col in 0..3 {
            let x = 50.0 + col as f64 * 260.0;
            cands.push(FrameCandidate {
                bbox: (x, 200.0, x + 220.0, 400.0),
                source: "line_rect".to_string(),
                layer: "detail".to_string(),
            });
        }
        let mut texts = Vec::new();
        for col in 0..3 {
            let x = 60.0 + col as f64 * 260.0;
            for row in 0..20 {
                texts.push(text_at(x, 205.0 + row as f64 * 9.0, 3.0));
            }
        }
        // The parent sheet still carries its title block and notes outside the details.
        for idx in 0..4 {
            texts.push(text_at(650.0, 40.0 + idx as f64 * 12.0, 3.0));
        }

        let (containers, members) = tiled_multi_sheet_container_members(&cands, &texts);
        assert!(containers.is_empty());
        assert!(members.is_empty());
    }

    #[test]
    fn test_interleaved_detail_sizes_do_not_split_tiled_sheet_cluster() {
        let mut cands = vec![FrameCandidate {
            bbox: (0.0, 0.0, 700.0, 450.0),
            source: "lwpolyline".to_string(),
            layer: "0".to_string(),
        }];
        for (row, col, w) in [
            (0, 0, 298.0),
            (0, 1, 312.0),
            (1, 0, 312.0),
            (1, 1, 298.0),
        ] {
            let x = 35.0 + col as f64 * 330.0;
            let y = 35.0 + row as f64 * 210.0;
            cands.push(FrameCandidate {
                bbox: (x, y, x + w, y + 190.0),
                source: "lwpolyline".to_string(),
                layer: "TK".to_string(),
            });
        }
        // These narrow detail boxes sort between the slightly different sheet widths but
        // must not split the compatible sheet-size cluster.
        for x in [90.0, 420.0] {
            cands.push(FrameCandidate {
                bbox: (x, 250.0, x + 305.0, 300.0),
                source: "line_rect".to_string(),
                layer: "detail".to_string(),
            });
        }

        let filtered = drop_tiled_multi_sheet_containers(cands);
        assert!(!filtered.iter().any(|c| c.bbox == (0.0, 0.0, 700.0, 450.0)));
        assert_eq!(filtered.iter().filter(|c| c.layer == "TK").count(), 4);
    }

    #[test]
    fn test_tiled_member_survives_inflated_extent_filter() {
        let member = FrameCandidate {
            bbox: (35.0, 35.0, 335.0, 225.0),
            source: "lwpolyline".to_string(),
            layer: "TK".to_string(),
        };
        let tiled = [member.bbox];
        assert!(passes_frame_geometry_filter(&member, 500.0, 4_000_000.0, &tiled));
        assert!(!passes_frame_geometry_filter(&member, 500.0, 4_000_000.0, &[]));
    }

    // ---- Issue #917: sparse sheets in a same-size arrangement -------------------------

    fn sheet_bbox(s: f64, ox: f64, oy: f64, col: f64, row: f64) -> (f64, f64, f64, f64) {
        // 841x594 (A1 landscape) slots on a 1000 x 800 pitch, scaled and translated.
        let x0 = ox + (col * 1000.0) * s;
        let y0 = oy + (row * 800.0) * s;
        (x0, y0, x0 + 841.0 * s, y0 + 594.0 * s)
    }

    fn sparse(bbox: (f64, f64, f64, f64), inner_content: usize) -> SparseSheetCandidate {
        SparseSheetCandidate {
            bbox,
            gate: SheetGateFailure::SparseContent,
            inner_content,
        }
    }

    /// Scales from micro-units to survey-sized coordinates, each with a far origin, so the
    /// arrangement rules are proven scale/translation free (no absolute epsilon).
    const ARRANGEMENT_SCALES: [(f64, f64); 4] =
        [(1e-6, 3e-3), (1.0, 0.0), (1.0, -5e5), (1e6, 4.2e11)];

    #[test]
    fn test_sparse_middle_sheet_is_peer_of_confirmed_neighbours_at_all_scales() {
        for (s, o) in ARRANGEMENT_SCALES {
            let b = |c: f64| sheet_bbox(s, o, o, c, 0.0);
            // [3,2,3]: outer sheets confirmed themselves, middle one is sparse.
            let v = classify_sparse_sheet_candidates(&[b(0.0), b(2.0)], &[sparse(b(1.0), 3)], None);
            assert_eq!(v, [SparseSheetVerdict::PeerOfConfirmedSheet], "scale {s}");
            // [2,3,2]: only the middle confirmed; both ends are rescued from it.
            let v = classify_sparse_sheet_candidates(
                &[b(1.0)],
                &[sparse(b(0.0), 3), sparse(b(2.0), 3)],
                None,
            );
            assert!(v.iter().all(|x| *x == SparseSheetVerdict::PeerOfConfirmedSheet), "{v:?}");
            // A long sparse run resolves transitively, independent of candidate order.
            let v = classify_sparse_sheet_candidates(
                &[b(0.0)],
                &[sparse(b(4.0), 1), sparse(b(3.0), 1), sparse(b(2.0), 2), sparse(b(1.0), 1)],
                None,
            );
            assert!(v.iter().all(|x| x.is_rescued()), "scale {s}: {v:?}");
            // Column arrangement (sheets stacked vertically) is the same rule on the other axis.
            let c = |r: f64| sheet_bbox(s, o, o, 0.0, r);
            let v = classify_sparse_sheet_candidates(&[c(0.0)], &[sparse(c(1.0), 2)], None);
            assert_eq!(v, [SparseSheetVerdict::PeerOfConfirmedSheet], "scale {s}");
        }
    }

    #[test]
    fn test_touching_and_portrait_peers_are_accepted() {
        for (s, o) in ARRANGEMENT_SCALES {
            let a = (o, o, o + 841.0 * s, o + 594.0 * s);
            // Shared drawn edge (zero gap) is adjacency, not overlap.
            let touching = (a.2, a.1, a.2 + 841.0 * s, a.3);
            let v = classify_sparse_sheet_candidates(&[a], &[sparse(touching, 2)], None);
            assert_eq!(v, [SparseSheetVerdict::PeerOfConfirmedSheet], "scale {s}");
            // Same paper turned to portrait in the same row is still the same sheet size.
            let portrait = (a.2 + 100.0 * s, a.1, a.2 + 694.0 * s, a.1 + 841.0 * s);
            let v = classify_sparse_sheet_candidates(&[a], &[sparse(portrait, 2)], None);
            assert_eq!(v, [SparseSheetVerdict::PeerOfConfirmedSheet], "scale {s}");
        }
    }

    #[test]
    fn test_sparse_rectangles_without_sheet_evidence_are_reported_not_rescued() {
        for (s, o) in ARRANGEMENT_SCALES {
            let a = sheet_bbox(s, o, o, 0.0, 0.0);
            let w = 841.0 * s;
            let h = 594.0 * s;
            // Ordinary room rectangle beside a real sheet: different size.
            let room = (a.2 + 50.0 * s, a.1, a.2 + 450.0 * s, a.1 + 300.0 * s);
            // A size step of 5% is not the same template.
            let near_size = (a.2 + 100.0 * s, a.1, a.2 + 100.0 * s + w * 1.05, a.3);
            // Same size but a whole sheet-wide hole away.
            let far = (a.2 + w * 1.5, a.1, a.2 + w * 2.5, a.3);
            // Same size, staggered by 70% of the height: not the same row.
            let staggered = (a.2 + 100.0 * s, a.1 + 0.7 * h, a.2 + 100.0 * s + w, a.3 + 0.7 * h);
            // Same size, half overlapping the confirmed sheet.
            let overlapping = (a.0 + 0.5 * w, a.1, a.2 + 0.5 * w, a.3);
            // Same size, adjacent, but empty (an unused template slot).
            let empty = sheet_bbox(s, o, o, 0.0, -1.0);
            let pending = [
                sparse(room, 1),
                sparse(near_size, 2),
                sparse(far, 2),
                sparse(staggered, 2),
                sparse(overlapping, 2),
                sparse(empty, 0),
            ];
            let v = classify_sparse_sheet_candidates(&[a], &pending, None);
            assert_eq!(
                v,
                [
                    SparseSheetVerdict::NoSameSizeSheet,
                    SparseSheetVerdict::NoSameSizeSheet,
                    SparseSheetVerdict::NotAdjacentToSheet,
                    SparseSheetVerdict::NotAdjacentToSheet,
                    SparseSheetVerdict::OverlapsSheet,
                    SparseSheetVerdict::NoInnerContent,
                ],
                "scale {s}"
            );
            assert!(v.iter().all(|x| x.review_reason().is_some()));
        }
    }

    #[test]
    fn test_small_details_below_area_floor_stay_silent() {
        let a = sheet_bbox(1.0, 0.0, 0.0, 0.0, 0.0);
        let detail = SparseSheetCandidate {
            bbox: (900.0, 0.0, 1000.0, 60.0),
            gate: SheetGateFailure::BelowAreaThreshold,
            inner_content: 4,
        };
        let v = classify_sparse_sheet_candidates(&[a], &[detail], None);
        assert_eq!(v, [SparseSheetVerdict::BelowAreaThreshold]);
        assert_eq!(v[0].review_reason(), None);
        assert!(!v[0].is_rescued());
    }

    #[test]
    fn test_anchor_free_layout_requires_every_entity_inside_paper_sheets() {
        for (s, o) in ARRANGEMENT_SCALES {
            let b = |c: f64| sheet_bbox(s, o, o, c, 0.0);
            let pending = [sparse(b(0.0), 2), sparse(b(1.0), 1), sparse(b(2.0), 2)];
            let inside: Vec<(f64, f64, f64, f64)> = (0..3)
                .flat_map(|i| {
                    let bb = b(i as f64);
                    let p = (bb.0 + 100.0 * s, bb.1 + 300.0 * s);
                    [bb, (p.0, p.1, p.0, p.1)]
                })
                .collect();
            let v = classify_sparse_sheet_candidates(&[], &pending, Some(inside.as_slice()));
            assert!(
                v.iter().all(|x| *x == SparseSheetVerdict::SheetLayoutCoversContent),
                "scale {s}: {v:?}"
            );

            // One wall line outside the boxes refutes the "these are the sheets" proof.
            let mut with_wall = inside.clone();
            let bb = b(0.0);
            with_wall.push((bb.0, bb.1 - 300.0 * s, b(2.0).2, bb.1 - 300.0 * s));
            let v = classify_sparse_sheet_candidates(&[], &pending, Some(with_wall.as_slice()));
            assert!(
                v.iter().all(|x| *x == SparseSheetVerdict::ContentOutsideSheetLayout),
                "scale {s}: {v:?}"
            );

            // Without complete entity rows the proof is not attempted.
            let v = classify_sparse_sheet_candidates(&[], &pending, None);
            assert!(v.iter().all(|x| *x == SparseSheetVerdict::NoSameSizeSheet));

            // A single sparse sheet is no arrangement.
            let v = classify_sparse_sheet_candidates(&[], &pending[..1], Some(&inside[..2]));
            assert_eq!(v, [SparseSheetVerdict::NoSameSizeSheet]);
        }
    }

    #[test]
    fn test_anchor_free_layout_rejects_non_paper_room_rows() {
        // Three identical 4000 x 3000 rooms sharing walls, each labelled once, nothing else:
        // the row is contiguous and self-contained, but 4:3 is not a drawing paper format.
        for s in [1e-3, 1.0, 1e4] {
            let room = |i: f64| (i * 4000.0 * s, 0.0, (i + 1.0) * 4000.0 * s, 3000.0 * s);
            let pending = [sparse(room(0.0), 1), sparse(room(1.0), 1), sparse(room(2.0), 1)];
            let content: Vec<_> = (0..3).map(|i| room(i as f64)).collect();
            let v = classify_sparse_sheet_candidates(&[], &pending, Some(content.as_slice()));
            assert!(v.iter().all(|x| !x.is_rescued()), "scale {s}: {v:?}");
        }
    }

    #[test]
    fn test_standard_paper_aspect_table() {
        for asp in [841.0 / 594.0, 420.0 / 297.0, 11.0 / 8.5, 17.0 / 11.0, 36.0 / 24.0] {
            assert!(is_exact_paper_format_aspect(asp), "{asp}");
            assert!(is_standard_paper_aspect(asp), "{asp}");
        }
        // 4:3 is within the loose guard band of ANSI 1.294 but is not a paper format.
        assert!(is_standard_paper_aspect(4.0 / 3.0));
        assert!(!is_exact_paper_format_aspect(4.0 / 3.0));
        for asp in [1.0, 2.0, f64::NAN, f64::INFINITY] {
            assert!(!is_exact_paper_format_aspect(asp), "{asp}");
            assert!(!is_standard_paper_aspect(asp), "{asp}");
        }
    }

    fn build_sheet_row_doc(counts: &[usize], s: f64, origin: f64) -> CadDocument {
        use acadrust::entities::{Circle, LwPolyline, LwVertex, Text};
        use acadrust::Vector3;

        let mut doc = CadDocument::new();
        doc.header.insertion_units = 4;
        for (i, &n) in counts.iter().enumerate() {
            let x = origin + i as f64 * 1000.0 * s;
            let y = origin;
            let mut frame = LwPolyline::new();
            frame.is_closed = true;
            frame.vertices = vec![
                LwVertex::from_coords(x, y),
                LwVertex::from_coords(x + 841.0 * s, y),
                LwVertex::from_coords(x + 841.0 * s, y + 594.0 * s),
                LwVertex::from_coords(x, y + 594.0 * s),
            ];
            doc.add_entity(EntityType::LwPolyline(frame)).unwrap();
            doc.add_entity(EntityType::Circle(Circle::from_coords(
                x + 350.0 * s,
                y + 150.0 * s,
                0.0,
                25.0 * (i as f64 + 1.0) * s,
            )))
            .unwrap();
            for j in 0..n {
                let label = if j == 0 {
                    format!("SHEET-0{}", i + 1)
                } else {
                    format!("PLAN-{j}")
                };
                doc.add_entity(EntityType::Text(
                    Box::new(Text::with_value(label, Vector3::new(x + 100.0 * s, y + (300.0 + j as f64 * 45.0) * s, 0.0))
                        .with_height(24.0 * s)),
                ))
                .unwrap();
            }
        }
        doc
    }

    /// Detect frames and assert one frame per sheet, in order, each owning exactly its
    /// own `SHEET-0n` label at its own position (not just `frame_count >= 1`).
    fn assert_every_sheet_split(counts: &[usize], s: f64, origin: f64) {
        let doc = build_sheet_row_doc(counts, s, origin);
        let probe = crate::ProbeInfo::default();
        let ins = inspect_doc_rs("issue917.dxf", &doc, probe, "Model", false).unwrap();
        let fr = detect_frames_from_loaded("issue917.dxf", &doc, &ins, "Model", false).unwrap();
        let ctx = format!("counts={counts:?} scale={s} origin={origin}");
        assert_eq!(fr.frame_count, counts.len(), "{ctx}");
        assert_eq!(fr.total_frames_detected, counts.len(), "{ctx}");
        assert!(!fr.frames_truncated, "{ctx}");
        assert!(fr.frame_review_candidates.is_empty(), "{ctx}: {:?}", fr.frame_review_candidates);
        for (i, f) in fr.frames.iter().enumerate() {
            let x0 = origin + i as f64 * 1000.0 * s;
            let tol = 1e-6 * (841.0 * s).max(x0.abs());
            assert!((f.bbox[0] - x0).abs() <= tol, "{ctx}: frame {i} bbox {:?}", f.bbox);
            assert!((f.width - 841.0 * s).abs() <= tol, "{ctx}: frame {i}");
            assert_eq!(f.text_count, counts[i], "{ctx}: frame {i}");
            let own: Vec<&TextItem> = ins
                .texts
                .iter()
                .filter(|t| t.text.starts_with("SHEET-"))
                .filter(|t| t.cx >= f.bbox[0] && t.cx <= f.bbox[2] && t.cy >= f.bbox[1] && t.cy <= f.bbox[3])
                .collect();
            assert_eq!(own.len(), 1, "{ctx}: frame {i} labels");
            assert_eq!(own[0].text, format!("SHEET-0{}", i + 1), "{ctx}: frame {i}");
        }
    }

    #[test]
    fn test_issue_917_sparse_sheets_in_same_size_row_are_all_split() {
        for (s, origin) in [(1.0, 0.0), (1000.0, 0.0), (1.0, 1.0e6)] {
            for counts in [[3, 2, 3], [2, 3, 2], [3, 3, 3], [3, 1, 1], [2, 2, 2], [1, 1, 1]] {
                assert_every_sheet_split(&counts, s, origin);
            }
        }
    }

    #[test]
    fn test_issue_917_room_row_inside_walls_is_not_split_into_sheets() {
        use acadrust::entities::{Line, LwPolyline, LwVertex, Text};
        use acadrust::Vector3;

        // Three identical sqrt(2) rooms sharing walls, one label each, plus the outer wall
        // lines 240 mm outside them: plan content, not a sheet set.
        let mut doc = CadDocument::new();
        doc.header.insertion_units = 4;
        for i in 0..3 {
            let x = i as f64 * 4200.0;
            let mut room = LwPolyline::new();
            room.is_closed = true;
            room.vertices = vec![
                LwVertex::from_coords(x, 0.0),
                LwVertex::from_coords(x + 4200.0, 0.0),
                LwVertex::from_coords(x + 4200.0, 2970.0),
                LwVertex::from_coords(x, 2970.0),
            ];
            doc.add_entity(EntityType::LwPolyline(room)).unwrap();
            doc.add_entity(EntityType::Text(
                Box::new(Text::with_value(format!("ROOM-{i}"), Vector3::new(x + 1800.0, 1400.0, 0.0))
                    .with_height(300.0)),
            ))
            .unwrap();
        }
        for y in [-240.0, 2970.0 + 240.0] {
            doc.add_entity(EntityType::Line(Line::from_coords(-240.0, y, 0.0, 12840.0, y, 0.0)))
                .unwrap();
        }
        let probe = crate::ProbeInfo::default();
        let ins = inspect_doc_rs("rooms.dxf", &doc, probe, "Model", false).unwrap();
        let fr = detect_frames_from_loaded("rooms.dxf", &doc, &ins, "Model", false).unwrap();
        assert_eq!(fr.frame_count, 1, "rooms must not become sheets: {:?}", fr.frames.iter().map(|f| f.bbox).collect::<Vec<_>>());
        assert!(fr.frames[0].width > 3.0 * 4200.0 - 1.0, "{:?}", fr.frames[0].bbox);
    }

    /// Two touching A1 slots in a row (or stacked in a column) at scale `s` and offset
    /// `o`, holding `labels` as `(text, x, y, height)` in unscaled sheet units.
    fn detect_touching_pair(vertical: bool, labels: &[(&str, f64, f64, f64)], s: f64, o: f64) -> FramesOutput {
        use acadrust::entities::{LwPolyline, LwVertex, Text};
        use acadrust::Vector3;

        let mut doc = CadDocument::new();
        doc.header.insertion_units = 4;
        for i in 0..2 {
            let (dx, dy) = if vertical { (0.0, i as f64 * 594.0) } else { (i as f64 * 841.0, 0.0) };
            let (x, y) = (o + dx * s, o + dy * s);
            let mut frame = LwPolyline::new();
            frame.is_closed = true;
            frame.vertices = vec![
                LwVertex::from_coords(x, y),
                LwVertex::from_coords(x + 841.0 * s, y),
                LwVertex::from_coords(x + 841.0 * s, y + 594.0 * s),
                LwVertex::from_coords(x, y + 594.0 * s),
            ];
            doc.add_entity(EntityType::LwPolyline(frame)).unwrap();
        }
        for &(t, x, y, h) in labels {
            doc.add_entity(EntityType::Text(
                Box::new(Text::with_value(t, Vector3::new(o + x * s, o + y * s, 0.0)).with_height(h * s)),
            ))
            .unwrap();
        }
        let ins = inspect_doc_rs("pair.dxf", &doc, crate::ProbeInfo::default(), "Model", false).unwrap();
        detect_frames_from_loaded("pair.dxf", &doc, &ins, "Model", false).unwrap()
    }

    fn frame_bboxes(fr: &FramesOutput) -> Vec<([f64; 4], &str)> {
        fr.frames.iter().map(|f| (f.bbox, f.source.as_str())).collect()
    }

    #[test]
    fn test_issue_917_empty_touching_slot_near_neighbor_text_is_not_rescued() {
        // Only the first sheet is populated. Its last label is short enough that its whole
        // glyph box stays inside that sheet, yet its centre falls in the empty neighbour's 1%
        // search padding: padded ownership would credit it to the empty slot and rescue it.
        let row = [("LEFT-0", 120.0, 300.0, 10.0), ("LEFT-1", 400.0, 300.0, 10.0), ("2", 834.0, 300.0, 10.0)];
        let col = [("LOW-0", 120.0, 100.0, 10.0), ("LOW-1", 400.0, 300.0, 10.0), ("2", 400.0, 587.0, 5.0)];
        for (s, o) in [(1.0, 0.0), (1000.0, 0.0), (1.0, 1.0e6)] {
            for (vertical, labels) in [(false, &row), (true, &col)] {
                let ctx = format!("vertical={vertical} s={s} o={o}");
                let fr = detect_touching_pair(vertical, labels, s, o);
                assert_eq!(fr.frame_count, 1, "{ctx}: empty touching slot must stay rejected: {:?}", frame_bboxes(&fr));
                let kept = fr.frames[0].bbox;
                let tol = 1e-6 * (841.0 * s).max(o.abs());
                assert!((kept[0] - o).abs() <= tol && (kept[1] - o).abs() <= tol, "{ctx}: {kept:?}");
                assert!((kept[2] - (o + 841.0 * s)).abs() <= tol, "{ctx}: {kept:?}");
                assert!((kept[3] - (o + 594.0 * s)).abs() <= tol, "{ctx}: {kept:?}");
                assert_eq!(fr.frames[0].text_count, 3, "{ctx}: the edge label belongs to the populated sheet");
                // The empty slot is reported for review, never silently dropped.
                let review = &fr.frame_review_candidates;
                assert_eq!(review.len(), 1, "{ctx}: {review:?}");
                let (ex, ey) = if vertical { (o, o + 594.0 * s) } else { (o + 841.0 * s, o) };
                assert!((review[0].bbox[0] - ex).abs() <= tol && (review[0].bbox[1] - ey).abs() <= tol, "{ctx}: {review:?}");
            }
        }
    }

    #[test]
    fn test_issue_917_sparse_slot_with_own_label_at_shared_edge_is_still_rescued() {
        // Positive control: the second slot's single label lies inside its own sheet just past
        // the shared edge, so it is genuine evidence and the sparse slot is still split out.
        let labels = [
            ("LEFT-0", 120.0, 300.0, 10.0),
            ("LEFT-1", 400.0, 300.0, 10.0),
            ("LEFT-2", 600.0, 300.0, 10.0),
            ("R", 845.0, 300.0, 10.0),
        ];
        for (s, o) in [(1.0, 0.0), (1000.0, 0.0), (1.0, 1.0e6)] {
            let fr = detect_touching_pair(false, &labels, s, o);
            let ctx = format!("s={s} o={o}");
            assert_eq!(fr.frame_count, 2, "{ctx}: {:?}", frame_bboxes(&fr));
            assert!(fr.frame_review_candidates.is_empty(), "{ctx}: {:?}", fr.frame_review_candidates);
            let tol = 1e-6 * (841.0 * s).max(o.abs());
            let mut xs: Vec<f64> = fr.frames.iter().map(|f| f.bbox[0]).collect();
            xs.sort_by(f64::total_cmp);
            assert!((xs[0] - o).abs() <= tol && (xs[1] - (o + 841.0 * s)).abs() <= tol, "{ctx}: {xs:?}");
        }
    }

    #[test]
    fn test_inner_text_count_owns_only_text_centres_strictly_inside() {
        for (s, o) in [(1.0, 0.0), (1000.0, 0.0), (1.0, 1.0e6)] {
            let sheet = (o + 841.0 * s, o, o + 1682.0 * s, o + 594.0 * s);
            let at = |x: f64, y: f64| text_at(o + x * s, o + y * s, 10.0 * s);
            let cases = [
                (at(836.9, 300.0), 0, "centre in the neighbour, inside the 1% pad"),
                (at(841.0, 300.0), 0, "centre exactly on the shared edge"),
                (at(1682.0, 300.0), 0, "centre exactly on the outer edge"),
                (at(1200.0, 0.0), 0, "centre exactly on the bottom edge"),
                (at(1690.0, 300.0), 0, "centre in the outer 1% pad"),
                (at(845.0, 300.0), 1, "centre just inside"),
                (at(1200.0, 300.0), 1, "interior"),
            ];
            for (t, want, what) in cases {
                assert_eq!(inner_text_count(std::slice::from_ref(&t), sheet), want, "{what} s={s} o={o}");
            }
        }
        assert_eq!(inner_text_count(&[], (0.0, 0.0, 10.0, 10.0)), 0);
        // Degenerate and NaN sheets own nothing.
        assert_eq!(inner_text_count(&[text_at(5.0, 5.0, 1.0)], (5.0, 0.0, 5.0, 10.0)), 0);
        assert_eq!(inner_text_count(&[text_at(5.0, 5.0, 1.0)], (f64::NAN, 0.0, 10.0, 10.0)), 0);
    }

    #[test]
    fn test_dense_detail_table_rectangles_do_not_demote_parent_sheet() {
        use acadrust::entities::{Line, LwPolyline, LwVertex, Text};
        use acadrust::Vector3;

        let mut doc = CadDocument::new();
        doc.header.insertion_units = 4;
        let mut sheet = LwPolyline::new();
        sheet.is_closed = true;
        sheet.vertices = vec![
            LwVertex::from_coords(0.0, 0.0),
            LwVertex::from_coords(841.0, 0.0),
            LwVertex::from_coords(841.0, 594.0),
            LwVertex::from_coords(0.0, 594.0),
        ];
        doc.add_entity(EntityType::LwPolyline(sheet)).unwrap();

        let x0 = 80.0;
        let x1 = 330.0;
        let y0 = 300.0;
        let row_h = 1.8;
        for i in 0..100 {
            let y = y0 + i as f64 * row_h;
            doc.add_entity(EntityType::Line(Line::from_coords(x0, y, 0.0, x1, y, 0.0)))
                .unwrap();
        }
        for x in [x0, x1] {
            for i in 0..99 {
                let ya = y0 + i as f64 * row_h;
                let yb = ya + row_h;
                doc.add_entity(EntityType::Line(Line::from_coords(x, ya, 0.0, x, yb, 0.0)))
                    .unwrap();
            }
        }
        for text_idx in 0..3 {
            doc.add_entity(EntityType::Text(
                Box::new(Text::with_value(
                    format!("T{text_idx}"),
                    Vector3::new(500.0, 100.0 + text_idx as f64 * 20.0, 0.0),
                )
                .with_height(3.0)),
            ))
            .unwrap();
        }

        let probe = crate::ProbeInfo::default();
        let ins = inspect_doc_rs("dense_table_test.dxf", &doc, probe, "Model", false).unwrap();
        let fr =
            detect_frames_from_loaded("dense_table_test.dxf", &doc, &ins, "Model", false).unwrap();
        assert_eq!(fr.frame_count, 1);
        assert_eq!(fr.frames[0].width, 841.0);
        assert_eq!(fr.frames[0].height, 594.0);
    }

    #[test]
    fn test_double_line_detail_rectangles_do_not_count_as_extra_sheets() {
        let mut cands = vec![FrameCandidate {
            bbox: (0.0, 0.0, 841.0, 594.0),
            source: "lwpolyline".to_string(),
            layer: "TK".to_string(),
        }];
        for x in [80.0, 380.0] {
            cands.push(FrameCandidate {
                bbox: (x, 300.0, x + 250.0, 480.0),
                source: "line_rect".to_string(),
                layer: "0".to_string(),
            });
            cands.push(FrameCandidate {
                bbox: (x + 5.0, 305.0, x + 245.0, 475.0),
                source: "line_rect".to_string(),
                layer: "0".to_string(),
            });
        }

        let filtered = drop_tiled_multi_sheet_containers(cands);
        assert_eq!(filtered.len(), 5);
        let deduped = deduplicate_nested_frames(filtered);
        assert_eq!(deduped.len(), 1);
        assert_eq!(deduped[0].bbox, (0.0, 0.0, 841.0, 594.0));
    }

    #[test]
    fn test_text_scaled_collection_floor_ignores_distant_outliers() {
        assert_eq!(frame_collection_min_side(91_316.0, &[324.7], 0), 32_470.0);
        assert_eq!(frame_collection_min_side(91_316.0, &[], 0), 91_316.0);
        assert_eq!(frame_collection_min_side(91_316.0, &[], 4), 100.0);
    }

    #[test]
    fn test_two_detail_rectangles_do_not_demote_parent_sheet() {
        let cands = vec![
            FrameCandidate {
                bbox: (0.0, 0.0, 841.0, 594.0),
                source: "lwpolyline".to_string(),
                layer: "TK".to_string(),
            },
            FrameCandidate {
                bbox: (80.0, 300.0, 300.0, 500.0),
                source: "line_rect".to_string(),
                layer: "0".to_string(),
            },
            FrameCandidate {
                bbox: (380.0, 300.0, 600.0, 500.0),
                source: "line_rect".to_string(),
                layer: "0".to_string(),
            },
        ];
        let filtered = drop_tiled_multi_sheet_containers(cands);
        assert_eq!(filtered.len(), 3);
        let deduped = deduplicate_nested_frames(filtered);
        assert_eq!(deduped.len(), 1);
        assert_eq!(deduped[0].bbox, (0.0, 0.0, 841.0, 594.0));
    }

    #[test]
    fn test_csv_bom_and_escaping() {
        let e = mk_entry(
            1,
            "JG-01",
            "厂房 \"主厂房\", 剖面图\n第1页",
            vec!["工程量表", "材料,汇总表"],
        );
        let mut bytes = Vec::new();
        csv_export::catalog(&mut bytes, &[e]).unwrap();
        let csv = String::from_utf8(bytes).unwrap();
        assert!(csv.starts_with('\u{FEFF}'), "CSV must begin with UTF-8 BOM");
        let lines: Vec<&str> = csv.trim_start_matches('\u{FEFF}').lines().collect();
        assert_eq!(lines.len(), 2, "Newlines inside fields must be flattened");
        assert!(lines[0].starts_with("index,filename,rel_path,drawing_no,drawing_title,project"));
        assert!(lines[1].contains("\"厂房 \"\"主厂房\"\", 剖面图 第1页\""));
        assert!(lines[1].ends_with(",420,30,2,false\r") || lines[1].ends_with(",420,30,2,false"));
    }

    #[test]
    fn test_border_block_tk_boundary_and_title_scoring() {
        let doc = CadDocument::new();
        let ls = HashMap::new();
        assert!(!block_looks_like_border(&doc, "tank_300", (0.0, 0.0, 100.0, 100.0), &ls, "0"));
        assert!(!block_looks_like_border(&doc, "stack_unit", (0.0, 0.0, 100.0, 100.0), &ls, "0"));
        assert!(!block_looks_like_border(&doc, "sketch_box", (0.0, 0.0, 100.0, 100.0), &ls, "0"));
        for name in ["TK", "tk_A1", "std_tk"] {
            assert!(is_localized_border_name(&name.to_ascii_lowercase()));
            assert!(!block_looks_like_border(&doc, name, (0., 0., 100., 100.), &ls, "0"));
        }
        for name in ["doorframe", "untitled", "A1234"] {
            assert!(!is_localized_border_name(&name.to_ascii_lowercase()));
        }
    }

    #[test]
    fn test_sanitize_filename_part() {
        assert_eq!(sanitize_filename_part("JG/04: 主厂房 *图?"), "JG_04_主厂房_图");
        assert_eq!(sanitize_filename_part("  ..//..  "), "sheet");
        assert_eq!(sanitize_filename_part("S-01_A1"), "S-01_A1");
        let long_cjk = "水电站地下厂房岩壁吊车梁配筋详图第一张超长图名测试编号一二三四五六七八九十";
        let sanitized = sanitize_filename_part(long_cjk);
        assert!(sanitized.chars().count() <= 48);
    }

    #[test]
    fn test_catalog_search_ranking_and_regex() {
        let unique = format!(
            "cadpeek_batch_search_test_{}_{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        );
        let tmp_dir = std::env::temp_dir().join(unique);
        fs::create_dir_all(&tmp_dir).unwrap();
        let jsonl = tmp_dir.join("catalog_search.jsonl");

        let recs = vec![
            // Drawing A: only general text match (rank 4)
            CatalogSearchRecord {
                file: "/tmp/a.dwg".to_string(),
                rel_path: "a.dwg".to_string(),
                drawing_no: Some("A-01".to_string()),
                drawing_title: Some("平面图".to_string()),
                ok: true,
                title_block_fields: vec![],
                tables: vec![],
                design_notes: vec![],
                texts: vec!["此处采用C35混凝土".to_string()],
            },
            // Drawing B: design note match (rank 3)
            CatalogSearchRecord {
                file: "/tmp/b.dwg".to_string(),
                rel_path: "b.dwg".to_string(),
                drawing_no: Some("B-01".to_string()),
                drawing_title: Some("配筋图".to_string()),
                ok: true,
                title_block_fields: vec![],
                tables: vec![],
                design_notes: vec!["2. 衬砌采用C35抗渗混凝土。".to_string()],
                texts: vec![],
            },
            // Drawing C: table match (rank 2)
            CatalogSearchRecord {
                file: "/tmp/c.dwg".to_string(),
                rel_path: "c.dwg".to_string(),
                drawing_no: Some("C-01".to_string()),
                drawing_title: Some("结构图".to_string()),
                ok: true,
                title_block_fields: vec![],
                tables: vec![SearchableTable {
                    title: Some("C35混凝土工程量表".to_string()),
                    rows: vec!["C35 | 120 m3".to_string()],
                }],
                design_notes: vec![],
                texts: vec![],
            },
            // Drawing D: title block match (rank 1)
            CatalogSearchRecord {
                file: "/tmp/d.dwg".to_string(),
                rel_path: "d.dwg".to_string(),
                drawing_no: Some("D-01".to_string()),
                drawing_title: Some("C35混凝土大样图".to_string()),
                ok: true,
                title_block_fields: vec![("drawing_title".to_string(), "C35混凝土大样图".to_string())],
                tables: vec![],
                design_notes: vec![],
                texts: vec![],
            },
        ];

        {
            let mut f = File::create(&jsonl).unwrap();
            for r in &recs {
                writeln!(f, "{}", serde_json::to_string(r).unwrap()).unwrap();
            }
        }

        let out = search_catalog_rs(tmp_dir.to_str().unwrap(), "c35", false, 10).unwrap();
        assert_eq!(out.total_drawings_searched, 4);
        assert_eq!(out.matched_drawings, 4);
        assert_eq!(out.results[0].rel_path, "d.dwg");
        assert_eq!(out.results[0].source, "title_block");
        assert_eq!(out.results[1].rel_path, "c.dwg");
        assert_eq!(out.results[1].source, "table");
        assert_eq!(out.results[2].rel_path, "b.dwg");
        assert_eq!(out.results[2].source, "design_note");
        assert_eq!(out.results[3].rel_path, "a.dwg");
        assert_eq!(out.results[3].source, "text");

        let page = |offset, limit| {
            search_catalog_paged_rs(tmp_dir.to_str().unwrap(), "c35", false, offset, limit).unwrap()
        };
        let second = page(1, 1);
        assert_eq!(second.next_offset, Some(2));
        assert_eq!(second.results[0].rel_path, "c.dwg");
        assert_eq!(second.total_hits, out.total_hits);
        let rest = page(2, 0);
        assert_eq!(rest.results.len(), 2);
        assert_eq!(rest.next_offset, None);
        let past = page(usize::MAX, 1);
        assert!(past.results.is_empty() && !past.truncated);
        assert_eq!(past.matched_drawings, 4);

        let re_out = search_catalog_rs(tmp_dir.to_str().unwrap(), r"C3\d.*表", true, 2).unwrap();
        assert_eq!(re_out.matched_drawings, 1);
        assert_eq!(re_out.results[0].rel_path, "c.dwg");

        let _ = fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn test_batch_catalog_is_zero_cache() {
        use acadrust::entities::Line;
        use acadrust::{DxfWriter, Vector3};

        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let in_dir = std::env::temp_dir().join(format!("cadpeek_batch_nocache_in_{ts}"));
        let out_dir = std::env::temp_dir().join(format!("cadpeek_batch_nocache_out_{ts}"));
        fs::create_dir_all(&in_dir).unwrap();

        let mut created = Vec::new();
        for i in 0..3 {
            let mut doc = CadDocument::new();
            let mut ln = Line::default();
            ln.start = Vector3::new(0.0, 0.0, 0.0);
            ln.end = Vector3::new((i + 1) as f64 * 10.0, 10.0, 0.0);
            doc.add_entity(EntityType::Line(ln)).unwrap();
            let p = in_dir.join(format!("d{i}.dxf"));
            DxfWriter::new(&doc).write_to_file(&p).unwrap();
            created.push(p);
        }

        let res = batch_catalog_rs(
            in_dir.to_str().unwrap(),
            out_dir.to_str().unwrap(),
            false,
            "auto",
            true,
            None,
        )
        .unwrap();
        assert!(res.ok);
        assert_eq!(res.succeeded, 3);
        for p in &created {
            assert!(
                !crate::doc_cache_contains_path_for_test(p.to_str().unwrap()),
                "batch_catalog_rs must NOT pin {} in CORE_DOC_CACHE",
                p.display()
            );
        }

        let _ = fs::remove_dir_all(&in_dir);
        let _ = fs::remove_dir_all(&out_dir);
    }

    #[test]
    fn test_split_frames_native_dwg_and_dxf_roundtrip() {
        use acadrust::entities::{LwPolyline, Text};
        use acadrust::{DwgReader, DxfWriter, Vector2, Vector3};

        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let src_dxf = std::env::temp_dir().join(format!("cadpeek_split_src_{ts}.dxf"));
        let out_dwg_dir = std::env::temp_dir().join(format!("cadpeek_split_dwg_{ts}"));

        let mut doc = CadDocument::new();
        // Sheet 1: [0..841] x [0..594] with unique label "SHEET-ALPHA-01"
        let mut f1 = LwPolyline::new();
        f1.close();
        for (x, y) in [(0.0, 0.0), (841.0, 0.0), (841.0, 594.0), (0.0, 594.0)] {
            f1.add_point(Vector2::new(x, y));
        }
        doc.add_entity(EntityType::LwPolyline(f1)).unwrap();
        for (txt, x, y) in [
            ("SHEET-ALPHA-01", 400.0, 300.0),
            ("FLOOR PLAN 1F", 400.0, 260.0),
            ("SCALE 1:100", 650.0, 60.0),
        ] {
            doc.add_entity(EntityType::Text(
                Box::new(Text::with_value(txt.to_string(), Vector3::new(x, y, 0.0)).with_height(15.0)),
            ))
            .unwrap();
        }

        // Sheet 2: [1200..2041] x [0..594] with unique label "SHEET-BETA-02"
        let mut f2 = LwPolyline::new();
        f2.close();
        for (x, y) in [(1200.0, 0.0), (2041.0, 0.0), (2041.0, 594.0), (1200.0, 594.0)] {
            f2.add_point(Vector2::new(x, y));
        }
        doc.add_entity(EntityType::LwPolyline(f2)).unwrap();
        for (txt, x, y) in [
            ("SHEET-BETA-02", 1600.0, 300.0),
            ("FLOOR PLAN 2F", 1600.0, 260.0),
            ("SCALE 1:100", 1850.0, 60.0),
        ] {
            doc.add_entity(EntityType::Text(
                Box::new(Text::with_value(txt.to_string(), Vector3::new(x, y, 0.0)).with_height(15.0)),
            ))
            .unwrap();
        }
        DxfWriter::new(&doc).write_to_file(&src_dxf).unwrap();

        let res = export_frames_unified_with_cad_rs(
            src_dxf.to_str().unwrap(),
            "Model",
            false,
            None,
            None,
            Some(out_dwg_dir.to_str().unwrap()),
            "dwg",
            "color",
            800,
            100,
            None,
            None,
            false,
            None,
        )
        .unwrap();
        assert_eq!(res.frame_count, 2);
        assert_eq!(res.items.len(), 2);

        let p1 = res.items[0].cad_path.as_ref().expect("sheet 1 dwg path");
        let p2 = res.items[1].cad_path.as_ref().expect("sheet 2 dwg path");
        assert!(p1.ends_with(".dwg"));
        assert!(p2.ends_with(".dwg"));

        // Reload both native binary .dwg files with DwgReader and verify strict isolation
        let d1 = DwgReader::from_file(p1).unwrap().read().unwrap();
        let d2 = DwgReader::from_file(p2).unwrap().read().unwrap();
        let texts_of = |d: &CadDocument| -> Vec<String> {
            d.entities()
                .filter_map(|e| match e {
                    EntityType::Text(t) => Some(t.value.clone()),
                    _ => None,
                })
                .collect()
        };
        let t1 = texts_of(&d1);
        let t2 = texts_of(&d2);
        assert!(t1.iter().any(|s| s.contains("SHEET-ALPHA-01")), "t1={:?}", t1);
        assert!(!t1.iter().any(|s| s.contains("SHEET-BETA-02")), "t1={:?}", t1);
        assert!(t2.iter().any(|s| s.contains("SHEET-BETA-02")), "t2={:?}", t2);
        assert!(!t2.iter().any(|s| s.contains("SHEET-ALPHA-01")), "t2={:?}", t2);

        let _ = fs::remove_file(&src_dxf);
        let _ = fs::remove_dir_all(&out_dwg_dir);
    }

    #[test]
    fn test_line_frames_survive_distant_survey_geometry() {
        use acadrust::entities::{Line, LwPolyline, LwVertex, Text};
        use acadrust::Vector3;

        let mut doc = CadDocument::new();
        doc.header.insertion_units = 4;
        let mut outer = LwPolyline::new();
        outer.is_closed = true;
        outer.vertices = vec![
            LwVertex::from_coords(0.0, 0.0),
            LwVertex::from_coords(3300.0, 0.0),
            LwVertex::from_coords(3300.0, 700.0),
            LwVertex::from_coords(0.0, 700.0),
        ];
        doc.add_entity(EntityType::LwPolyline(outer)).unwrap();

        for (sheet_idx, x0) in [50.0, 1200.0, 2350.0].into_iter().enumerate() {
            let x1 = x0 + 841.0;
            let y0 = 50.0;
            let y1 = 644.0;
            let xmid = x0 + 400.0;
            let xresume = xmid + 30.0;
            for (a, b) in [
                ((x0, y0), (xmid, y0)),
                ((xresume, y0), (x1, y0)),
                ((x0, y1), (xmid, y1)),
                ((xresume, y1), (x1, y1)),
                ((x0, y0), (x0, y1)),
                ((x1, y0), (x1, y1)),
            ] {
                doc.add_entity(EntityType::Line(Line::from_coords(
                    a.0, a.1, 0.0, b.0, b.1, 0.0,
                )))
                .unwrap();
            }
            for text_idx in 0..3 {
                doc.add_entity(EntityType::Text(
                    Box::new(Text::with_value(
                        format!("S{}-{text_idx}", sheet_idx + 1),
                        Vector3::new(x0 + 100.0, y0 + 100.0 + text_idx as f64 * 30.0, 0.0),
                    )
                    .with_height(3.0)),
                ))
                .unwrap();
            }
        }
        doc.add_entity(EntityType::Line(Line::from_coords(
            50.0, 644.0, 0.0, 50.0, 790.0, 0.0,
        )))
        .unwrap();
        for (a, b) in [
            ((100_000.0, 0.0), (200_000.0, 0.0)),
            ((200_000.0, 0.0), (200_000.0, 10_000.0)),
            ((200_000.0, 10_000.0), (100_000.0, 0.0)),
        ] {
            doc.add_entity(EntityType::Line(Line::from_coords(
                a.0, a.1, 0.0, b.0, b.1, 0.0,
            )))
            .unwrap();
        }

        let probe = crate::ProbeInfo::default();
        let ins = inspect_doc_rs("line_frames_test.dxf", &doc, probe, "Model", false).unwrap();
        assert!(ins.bbox.as_ref().map(|b| b.width).unwrap_or(0.0) > 100_000.0);
        let fr =
            detect_frames_from_loaded("line_frames_test.dxf", &doc, &ins, "Model", false).unwrap();
        assert_eq!(fr.frame_count, 3);
        assert!(fr.frames.iter().all(|f| (f.width - 841.0).abs() < 0.01));
        assert!(fr.frames.iter().all(|f| (f.height - 594.0).abs() < 0.01));
    }

    fn dimensioned_sheet(left: &str, right: &str) -> CadDocument {
        use acadrust::entities::{Dimension, DimensionAligned, Line, LwPolyline, LwVertex, Text};
        let mut doc = CadDocument::new();

        // Sheet border [0,0]..[1000,700]
        let mut border = LwPolyline::new();
        border.is_closed = true;
        border.vertices = vec![
            LwVertex::from_coords(0.0, 0.0),
            LwVertex::from_coords(1000.0, 0.0),
            LwVertex::from_coords(1000.0, 700.0),
            LwVertex::from_coords(0.0, 700.0),
        ];
        doc.add_entity(EntityType::LwPolyline(border)).unwrap();

        // Left sub-view A-A [50..350, 200..600]
        let mut rect_a = LwPolyline::new();
        rect_a.is_closed = true;
        rect_a.vertices = vec![
            LwVertex::from_coords(50.0, 220.0),
            LwVertex::from_coords(350.0, 220.0),
            LwVertex::from_coords(350.0, 560.0),
            LwVertex::from_coords(50.0, 560.0),
        ];
        doc.add_entity(EntityType::LwPolyline(rect_a)).unwrap();
        doc.add_entity(EntityType::Line(Line::from_coords(50.0, 390.0, 0.0, 350.0, 390.0, 0.0))).unwrap();
        doc.add_entity(EntityType::Line(Line::from_coords(200.0, 220.0, 0.0, 200.0, 560.0, 0.0))).unwrap();
        let mut dim_a = DimensionAligned::new(Vector3::new(50.0, 220.0, 0.0), Vector3::new(350.0, 220.0, 0.0));
        dim_a.base.text = left.to_string();
        dim_a.base.text_middle_point = Vector3::new(200.0, 250.0, 0.0);
        doc.add_entity(EntityType::Dimension(Box::new(Dimension::Aligned(dim_a)))).unwrap();
        doc.add_entity(EntityType::Text(Box::new(Text::with_value("A-A".to_string(), Vector3::new(190.0, 580.0, 0.0)).with_height(14.0)))).unwrap();

        // Right sub-view 键槽大样图 [600..900, 220..560]
        let mut rect_b = LwPolyline::new();
        rect_b.is_closed = true;
        rect_b.vertices = vec![
            LwVertex::from_coords(600.0, 220.0),
            LwVertex::from_coords(900.0, 220.0),
            LwVertex::from_coords(900.0, 560.0),
            LwVertex::from_coords(600.0, 560.0),
        ];
        doc.add_entity(EntityType::LwPolyline(rect_b)).unwrap();
        doc.add_entity(EntityType::Line(Line::from_coords(600.0, 390.0, 0.0, 900.0, 390.0, 0.0))).unwrap();
        doc.add_entity(EntityType::Line(Line::from_coords(750.0, 220.0, 0.0, 750.0, 560.0, 0.0))).unwrap();
        let mut dim_b = DimensionAligned::new(Vector3::new(600.0, 220.0, 0.0), Vector3::new(900.0, 220.0, 0.0));
        dim_b.base.text = right.to_string();
        dim_b.base.text_middle_point = Vector3::new(750.0, 250.0, 0.0);
        doc.add_entity(EntityType::Dimension(Box::new(Dimension::Aligned(dim_b)))).unwrap();
        doc.add_entity(EntityType::Text(Box::new(Text::with_value("键槽大样图".to_string(), Vector3::new(720.0, 580.0, 0.0)).with_height(14.0)))).unwrap();

        doc
    }

    fn dimensioned_subviews(left: &str, right: &str) -> FramesOutput {
        let doc = dimensioned_sheet(left, right);
        let probe = crate::ProbeInfo::default();
        let ins = inspect_doc_rs("subview_test.dxf", &doc, probe, "Model", false).unwrap();
        detect_frames_from_loaded("subview_test.dxf", &doc, &ins, "Model", false).unwrap()
    }

    #[test]
    fn test_sub_views_use_only_tables_in_the_frame_space() {
        use acadrust::entities::Text;

        // Three text items qualify the border independently of any title block.
        let mut doc = dimensioned_sheet("300", "300");
        let label = Text::with_value("Sheet".to_string(), Vector3::new(475.0, 650.0, 0.0));
        doc.add_entity(EntityType::Text(Box::new(label.with_height(14.0)))).unwrap();
        let mut ins = inspect_doc_rs(
            "tables.dxf",
            &doc,
            crate::ProbeInfo::default(),
            "auto",
            false,
        )
        .unwrap();
        assert_eq!(ins.raw_layout, "Model");
        let outside = [400.0, 30.0, 460.0, 90.0];
        let native = NativeTableItem {
            source: "native",
            layer: "0".into(),
            table_title: Some("model native".into()),
            bbox: outside,
            row_count: 2,
            col_count: 2,
            cell_count: 4,
            rows: vec![],
            grid: vec![],
            cells: vec![],
            handle: None,
            space: None,
        };
        let grid = GridTableItem {
            source: "grid",
            table_title: Some("model grid".into()),
            bbox: outside,
            row_count: 2,
            col_count: 2,
            cell_count: 4,
            rows: vec![],
            grid: vec![],
            cells: vec![],
            handle: None,
            space: Some("Model".into()),
            angle_deg: None,
            table_style: None,
        };
        // Paper tables overlap both Model details by coordinates alone.
        ins.native_tables = vec![
            native.clone(),
            NativeTableItem {
                bbox: [50.0, 220.0, 350.0, 560.0],
                table_title: Some("paper native".into()),
                space: Some("PaperA".into()),
                ..native
            },
        ];
        ins.grid_tables = vec![
            grid.clone(),
            GridTableItem {
                bbox: [600.0, 220.0, 900.0, 560.0],
                table_title: Some("paper grid".into()),
                space: Some("PaperA".into()),
                ..grid
            },
        ];
        let detect = |ins: &InspectOutput| {
            detect_frames_from_loaded("tables.dxf", &doc, ins, "auto", false).unwrap()
        };
        let out = detect(&ins);
        assert_eq!(out.frames.len(), 1);
        assert_ne!(out.frames[0].source, "smart_bbox_fallback");
        assert_eq!(out.sub_views.len(), 2);
        for frame in [
            &out.frames[0],
            &build_smart_bbox_fallback_frame(&ins).unwrap().0,
        ] {
            assert_eq!(frame.table_indices, [0, 2]);
            assert_eq!(frame.table_count, 2);
            assert_eq!(frame.table_titles, ["model grid", "model native"]);
            assert_eq!(frame.sub_views.len(), 2);
        }
        // Moving the same tables into Model must still suppress those details.
        ins.native_tables[1].space = None;
        ins.grid_tables[1].space = None;
        let out = detect(&ins);
        assert_eq!(out.frames[0].table_indices, [0, 1, 2, 3]);
        assert!(out.sub_views.is_empty());
        let fallback = build_smart_bbox_fallback_frame(&ins).unwrap().0;
        assert!(fallback.sub_views.is_empty());

        // Viewport projections already have paper coordinates.
        ins.raw_layout = "PaperA".into();
        ins.active_layout = "PaperA".into();
        ins.native_tables[1].space = Some("PaperA:VP2".into());
        ins.grid_tables[0].space = None;
        ins.grid_tables[1].space = Some("PaperA:VP2".into());
        let paper = build_smart_bbox_fallback_frame(&ins).unwrap().0;
        assert_eq!(paper.table_indices, [0, 1, 2, 3]);
        assert!(paper.sub_views.is_empty());
    }

    #[test]
    fn test_design_notes_use_only_the_frame_space() {
        use acadrust::entities::Text;

        let mut doc = dimensioned_sheet("300", "300");
        let label = Text::with_value("Sheet".to_string(), Vector3::new(475.0, 650.0, 0.0));
        doc.add_entity(EntityType::Text(Box::new(label.with_height(14.0)))).unwrap();
        let mut ins = inspect_doc_rs(
            "notes.dxf",
            &doc,
            crate::ProbeInfo::default(),
            "auto",
            false,
        )
        .unwrap();
        assert_eq!(ins.raw_layout, "Model");
        let note = |header: &str, bbox: [f64; 4], space: Option<&str>| DesignNoteBlock {
            header: header.into(),
            bbox,
            line_count: 1,
            lines: vec![format!("{header} 1")],
            text: format!("{header} 1"),
            space: space.map(Into::into),
        };
        // The paper note overlaps the Model sheet by coordinates alone; the explicit
        // "Model" and upper-case "PAPERA" spellings pin the case-insensitive match.
        ins.design_notes = vec![
            note("model", [400.0, 30.0, 460.0, 90.0], None),
            note("paper", [420.0, 40.0, 480.0, 100.0], Some("PAPERA")),
            note("model named", [500.0, 30.0, 560.0, 90.0], Some("model")),
        ];
        let detect = |ins: &InspectOutput| {
            detect_frames_from_loaded("notes.dxf", &doc, ins, "auto", false).unwrap()
        };
        let out = detect(&ins);
        assert_eq!(out.frames.len(), 1);
        assert_ne!(out.frames[0].source, "smart_bbox_fallback");
        let frame = &out.frames[0];
        assert_eq!(frame.design_note_indices, [0, 2]);
        assert_eq!(frame.design_note_counts.design_note_indices_total, 2);
        assert_eq!(
            frame.design_note_counts.design_notes_total,
            frame.design_notes.len()
        );

        let fallback = build_smart_bbox_fallback_frame(&ins).unwrap().0;
        assert_eq!(fallback.design_note_indices, [0, 2]);
        let headers: Vec<&str> = fallback.design_notes.iter().map(|n| n.header.as_str()).collect();
        assert_eq!(headers, ["model", "model named"]);
        assert_eq!(fallback.design_note_counts.design_notes_total, 2);
        assert_eq!(fallback.design_note_counts.design_note_indices_total, 2);

        // The same note drawn in Model belongs to the sheet again.
        ins.design_notes[1].space = None;
        assert_eq!(detect(&ins).frames[0].design_note_indices, [0, 1, 2]);
        assert_eq!(build_smart_bbox_fallback_frame(&ins).unwrap().0.design_notes.len(), 3);

        // A paper layout keeps its own and viewport notes, already in paper coordinates.
        ins.raw_layout = "PaperA".into();
        ins.active_layout = "PaperA".into();
        ins.design_notes[1].space = Some("PaperA:VP2".into());
        let paper = build_smart_bbox_fallback_frame(&ins).unwrap().0;
        assert_eq!(paper.design_note_indices, [0, 1, 2]);
        assert_eq!(paper.design_notes.len(), 3);

        // No notes at all: empty lists and zero totals, in both paths.
        ins.raw_layout = "Model".into();
        ins.active_layout = "Model".into();
        ins.design_notes.clear();
        assert!(detect(&ins).frames[0].design_note_indices.is_empty());
        let empty = build_smart_bbox_fallback_frame(&ins).unwrap().0;
        assert!(empty.design_note_indices.is_empty() && empty.design_notes.is_empty());
        assert_eq!(empty.design_note_counts.design_notes_total, 0);
    }

    #[test]
    fn test_sub_views_parse_physical_dimensions_before_voting() {
        // Both spans are 300 units. The label digit and the foot count
        // must not outvote 25 feet, or 300 inches, at full scale.
        let fr = dimensioned_subviews(r#"Room3=25'-0""#, r#"25'-0""#);
        assert_eq!(fr.frames.len(), 1);
        assert_eq!(fr.frames[0].inferred_scale, Some(1.0));
        assert_eq!(fr.sub_views.len(), 2);
        for view in &fr.sub_views {
            assert_eq!(view.inferred_scale, Some(1.0));
        }

        let scale = |shown: &str, measured, factor| infer_subview_scale(&[&DimItem {
            shown: shown.to_string(),
            measured_cad: Some(measured),
            dimlfac: Some(factor),
            ..Default::default()
        }]);
        assert_eq!(scale(r#"12'-0""#, 3.0, 1.0), Some(48.0));
        assert_eq!(scale(r#"12'-6 1/2""#, 75.25, 2.0), Some(1.0));
        assert_eq!(scale(r#"12'-0""#, 2.999, 1.0), Some(48.0));
        assert_eq!(scale("4910", 100.0, 1.0), Some(50.0));
        assert_eq!(scale("10", 20.0, 1.0), Some(0.5));
        assert_eq!(scale("4x500=2000", 20.0, 1.0), Some(100.0));
        assert_eq!(scale("100", 0.0, 1.0), None);
        assert_eq!(scale("-100", 10.0, 1.0), None);
        assert_eq!(scale("NTS", 10.0, 1.0), None);
    }

    #[test]
    fn test_infer_subview_scale_preserves_enlargement_precision() {
        let scale = |shown: &str, measured, factor| infer_subview_scale(&[&DimItem {
            dim_type: Some("linear".to_string()),
            shown: shown.to_string(),
            measured_cad: Some(measured),
            dimlfac: Some(factor),
            ..Default::default()
        }]);
        for (shown, expected) in [
            ("0.5", 0.001),
            ("1", 0.002),
            ("1.5", 0.003),
            ("2", 0.004),
            ("2.5", 0.005),
            ("5", 0.01),
            ("0.05", 0.0001),
        ] {
            let got = scale(shown, 500.0, 1.0).expect("scale");
            assert!(
                (got - expected).abs() <= 1e-12,
                "shown={shown}: expected {expected}, got {got}"
            );
        }
        // Standard snap targets remain unchanged within the 2.5% tolerance.
        assert_eq!(scale("0.505", 500.0, 1.0), Some(0.001));
        assert_eq!(scale("4.95", 500.0, 1.0), Some(0.01));
        // Non-terminating enlargement ratios keep scale-invariant precision.
        let third = scale("1", 300.0, 1.0).expect("1/300");
        assert!((third - cad_kernel::round_sig12(1.0 / 300.0)).abs() <= 1e-15);
        // Clustering groups close non-snapped enlargement ratios.
        let d1 = DimItem {
            dim_type: Some("linear".to_string()),
            shown: "1".to_string(),
            measured_cad: Some(500.0),
            dimlfac: Some(1.0),
            ..Default::default()
        };
        let d2 = DimItem {
            dim_type: Some("linear".to_string()),
            shown: "1.005".to_string(),
            measured_cad: Some(500.0),
            dimlfac: Some(1.0),
            ..Default::default()
        };
        let d3 = DimItem {
            dim_type: Some("linear".to_string()),
            shown: "2.5".to_string(),
            measured_cad: Some(500.0),
            dimlfac: Some(1.0),
            ..Default::default()
        };
        assert_eq!(infer_subview_scale(&[&d1, &d2, &d3]), Some(0.002));
    }

    #[test]
    fn test_sub_views_ignore_angular_dimensions_when_voting() {
        let dim = |kind: Option<&str>, shown: &str, measured: f64| DimItem {
            dim_type: kind.map(str::to_string),
            shown: shown.to_string(),
            measured_cad: Some(measured),
            ..Default::default()
        };
        // Three angles in radians agree on 180/pi and would outvote two
        // full-scale lengths.
        let dims = [
            dim(Some("linear"), "300", 300.0),
            dim(Some("aligned"), "300", 300.0),
            dim(Some("angular_3pt"), "90", std::f64::consts::FRAC_PI_2),
            dim(Some("angular_2ln"), "45", std::f64::consts::FRAC_PI_4),
            dim(None, "30°", std::f64::consts::FRAC_PI_6),
        ];
        let refs: Vec<&DimItem> = dims.iter().collect();
        assert_eq!(infer_subview_scale(&refs), Some(1.0));
        assert_eq!(infer_subview_scale(&refs[2..]), None);

        // Degree text marks an angle even without the subtype.
        let marked = dim(None, "%%D45", 45.0);
        assert_eq!(infer_subview_scale(&[&marked]), None);
        let length = dim(Some("linear"), "4500", 90.0);
        assert_eq!(infer_subview_scale(&[&length]), Some(50.0));
    }

    #[test]
    fn test_sub_views_in_frame_and_scale_separation() {
        let fr = dimensioned_subviews("30000", "3000");
        assert_eq!(fr.frame_count, 1);
        assert!(
            fr.sub_views.len() >= 2,
            "expected >=2 decoupled sub_views in frame, got {:?}",
            fr.sub_views.iter().map(|s| (&s.title, s.inferred_scale)).collect::<Vec<_>>()
        );
        let sv_a = fr.sub_views.iter().find(|s| s.title.as_deref() == Some("A-A")).expect("subview A-A");
        let sv_b = fr.sub_views.iter().find(|s| s.title.as_deref() == Some("键槽大样图")).expect("subview 键槽大样图");
        assert_eq!(sv_a.inferred_scale, Some(100.0));
        assert_eq!(sv_b.inferred_scale, Some(10.0));
    }

    #[test]
    fn test_catalog_search_rejects_oversized_jsonl_record() {
        let unique = format!(
            "cadpeek_catalog_oversized_record_{}_{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        );
        let tmp_dir = std::env::temp_dir().join(unique);
        fs::create_dir_all(&tmp_dir).unwrap();
        let mut record = vec![b'a'; MAX_CATALOG_RECORD_BYTES + 1];
        record.push(b'\n');
        fs::write(tmp_dir.join("catalog_search.jsonl"), record).unwrap();

        let err = search_catalog_rs(tmp_dir.to_str().unwrap(), "anything", false, 10)
            .expect_err("oversized JSONL records must be rejected before parsing");
        assert!(err.contains("record exceeds maximum size"), "err={err}");
        let _ = fs::remove_dir_all(tmp_dir);
    }

    #[test]
    fn test_catalog_three_file_manifest_detects_cross_process_mix() {
        use acadrust::entities::Text;
        use acadrust::types::Vector3;
        let root = std::env::temp_dir().join(format!(
            "cadpeek_cat_manifest_{}_{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let in_dir = root.join("in");
        let out_dir = root.join("out");
        fs::create_dir_all(&in_dir).unwrap();
        let dxf = in_dir.join("sheet_a.dxf");
        let mut doc = CadDocument::new();
        doc.add_entity(EntityType::Text(
            Box::new(Text::with_value("PHASE6_MANIFEST_TOKEN".to_string(), Vector3::new(10.0, 20.0, 0.0))
                .with_height(5.0)),
        ))
        .unwrap();
        acadrust::DxfWriter::new(&doc).write_to_file(&dxf).unwrap();

        let outcome = batch_catalog_rs(
            in_dir.to_str().unwrap(),
            out_dir.to_str().unwrap(),
            true,
            "auto",
            true,
            Some(10),
        )
        .expect("build catalog");
        assert!(outcome.ok);
        assert!(!outcome.generation_id.is_empty());
        let manifest = outcome.manifest.expect("manifest returned");
        assert_eq!(manifest.generation_id, outcome.generation_id);
        assert_eq!(
            verify_catalog_integrity(&out_dir).unwrap().as_ref(),
            Some(&manifest)
        );
        let hits = search_catalog_rs(out_dir.to_str().unwrap(), "PHASE6_MANIFEST_TOKEN", false, 5)
            .expect("search healthy catalog");
        assert_eq!(hits.total_hits, 1);

        // 1. Simulate cross-process equal-length overwrite of catalog_search.jsonl
        let jsonl_p = out_dir.join("catalog_search.jsonl");
        let orig_jsonl = fs::read(&jsonl_p).unwrap();
        let mut tampered_jsonl = orig_jsonl.clone();
        if let Some(pos) = tampered_jsonl
            .windows(b"PHASE6".len())
            .position(|w| w == b"PHASE6")
        {
            tampered_jsonl[pos..pos + 6].copy_from_slice(b"PHASE9");
        }
        fs::write(&jsonl_p, &tampered_jsonl).unwrap();
        let err_j = search_catalog_rs(out_dir.to_str().unwrap(), "PHASE9", false, 5)
            .expect_err("mixed jsonl must fail integrity check");
        assert!(err_j.contains("CatalogIntegrityError"), "err={err_j}");
        assert!(err_j.contains("catalog_search.jsonl"), "err={err_j}");
        fs::write(&jsonl_p, &orig_jsonl).unwrap();

        // 2. Simulate cross-process mix on catalog_summary.csv
        let csv_p = out_dir.join("catalog_summary.csv");
        let orig_csv = fs::read(&csv_p).unwrap();
        let mut tampered_csv = orig_csv.clone();
        tampered_csv.extend_from_slice(b"stale_row\r\n");
        fs::write(&csv_p, &tampered_csv).unwrap();
        let err_c = search_catalog_rs(out_dir.to_str().unwrap(), "PHASE6_MANIFEST_TOKEN", false, 5)
            .expect_err("mixed csv must fail integrity check");
        assert!(err_c.contains("CatalogIntegrityError"), "err={err_c}");
        assert!(err_c.contains("catalog_summary.csv"), "err={err_c}");
        fs::write(&csv_p, &orig_csv).unwrap();

        // 3. Restored files pass cleanly again
        let hits2 = search_catalog_rs(out_dir.to_str().unwrap(), "PHASE6_MANIFEST_TOKEN", false, 5)
            .expect("restored catalog passes");
        assert_eq!(hits2.total_hits, 1);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn batch_catalog_has_no_project_graph() {
        use acadrust::entities::{EntityType, Text};
        use acadrust::types::Vector3;
        let dir = tempfile::tempdir().unwrap();
        let in_dir = dir.path().join("in");
        fs::create_dir_all(&in_dir).unwrap();
        let mut doc = CadDocument::new();
        doc.add_entity(EntityType::Text(
            Box::new(Text::with_value("GRAPH_GATE".to_string(), Vector3::new(0.0, 0.0, 0.0)).with_height(5.0)),
        ))
        .unwrap();
        acadrust::DxfWriter::new(&doc).write_to_file(in_dir.join("sheet.dxf")).unwrap();
        let input = in_dir.to_str().unwrap();

        let batch_out = dir.path().join("batch");
        let outcome = batch_catalog_rs(input, batch_out.to_str().unwrap(), true, "auto", true, Some(10))
            .expect("batch catalog");
        assert_eq!(outcome.succeeded, 1);
        assert!(outcome.project_graph.is_none(), "batch catalogs never build a project graph");

        // Directory inspect of the same input lists the member with its own doc_id first.
        let inspect_out = dir.path().join("inspect");
        let outcome = inspect_directory_rs(input, inspect_out.to_str().unwrap(), true, "auto", true, Some(10))
            .expect("inspect directory");
        let graph = outcome.project_graph.expect("directory inspect builds a project graph");
        let sheets = graph["sheets"].as_array().expect("project_graph.sheets");
        assert_eq!(sheets.len(), 1);
        let first_key = sheets[0].as_object().and_then(|o| o.keys().next()).map(String::as_str);
        assert_eq!(first_key, Some("doc_id"));
        assert!(sheets[0]["doc_id"].is_string(), "member doc_id: {}", sheets[0]);
    }

    #[test]
    fn test_catalog_corrupt_multibyte_manifest_returns_error_without_panic() {
        use acadrust::entities::{EntityType, Text};
        use acadrust::types::Vector3;
        let dir = tempfile::tempdir().unwrap();
        let in_dir = dir.path().join("in");
        let out_dir = dir.path().join("out");
        fs::create_dir_all(&in_dir).unwrap();
        let dxf = in_dir.join("mb.dxf");
        let mut doc = CadDocument::new();
        doc.add_entity(EntityType::Text(
            Box::new(Text::with_value("MULTIBYTE_GUARD".to_string(), Vector3::new(0.0, 0.0, 0.0))
                .with_height(5.0)),
        ))
        .unwrap();
        acadrust::DxfWriter::new(&doc).write_to_file(&dxf).unwrap();

        batch_catalog_rs(
            in_dir.to_str().unwrap(),
            out_dir.to_str().unwrap(),
            true,
            "auto",
            true,
            Some(10),
        )
        .unwrap();

        // Inject a corrupt multi-byte UTF-8 checksum string (previously panicked slicing &s[..12])
        let manifest_path = out_dir.join("catalog.json");
        let mut val: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&manifest_path).unwrap()).unwrap();
        val["manifest"]["catalog_search_jsonl"]["xxh3_128"] =
            serde_json::Value::String("中文非法校验值不是十六进制字符".to_string());
        fs::write(&manifest_path, serde_json::to_vec(&val).unwrap()).unwrap();

        let err = verify_catalog_integrity(&out_dir)
            .expect_err("corrupt multibyte checksum must return structured error, not panic");
        assert!(err.contains("CatalogIntegrityError"), "got: {err}");
        assert!(err.contains("malformed xxh3_128"), "got: {err}");

        let err2 = search_catalog_rs(out_dir.to_str().unwrap(), "MULTIBYTE_GUARD", false, 5)
            .expect_err("search must also reject corrupt multibyte manifest cleanly");
        assert!(err2.contains("CatalogIntegrityError"), "got: {err2}");
    }

    #[test]
    fn test_catalog_open_verified_jsonl_holds_verified_inode_against_atomic_replace() {
        use acadrust::entities::{EntityType, Text};
        use acadrust::types::Vector3;
        use std::io::Read;
        let dir = tempfile::tempdir().unwrap();
        let in_dir = dir.path().join("in");
        let out_dir = dir.path().join("out");
        fs::create_dir_all(&in_dir).unwrap();
        let dxf = in_dir.join("toctou.dxf");
        let mut doc = CadDocument::new();
        doc.add_entity(EntityType::Text(
            Box::new(Text::with_value("VERIFIED_GEN1_TOKEN".to_string(), Vector3::new(0.0, 0.0, 0.0))
                .with_height(5.0)),
        ))
        .unwrap();
        acadrust::DxfWriter::new(&doc).write_to_file(&dxf).unwrap();

        batch_catalog_rs(
            in_dir.to_str().unwrap(),
            out_dir.to_str().unwrap(),
            true,
            "auto",
            true,
            Some(10),
        )
        .unwrap();

        // Open and verify the descriptor once.
        let (mut verified_fd, manifest) = open_verified_catalog_jsonl(&out_dir).unwrap();
        assert!(manifest.is_some());

        // Atomically replace catalog_search.jsonl with unverified generation-2 content AFTER verification.
        let jsonl_path = out_dir.join("catalog_search.jsonl");
        let staged = out_dir.join(".rogue_gen2.jsonl");
        fs::write(&staged, "{\"ok\":true,\"path\":\"rogue.dxf\",\"texts\":[\"UNVERIFIED_GEN2_ROGUE\"]}\n")
            .unwrap();
        fs::rename(&staged, &jsonl_path).unwrap();

        // Reading from the already-verified fd MUST yield the verified generation-1 content, NOT rogue gen2.
        let mut content = String::new();
        verified_fd.read_to_string(&mut content).unwrap();
        assert!(content.contains("VERIFIED_GEN1_TOKEN"), "content={content}");
        assert!(!content.contains("UNVERIFIED_GEN2_ROGUE"), "TOCTOU leaked rogue gen2!");

        // Any subsequent search opening the replaced path MUST fail integrity verification.
        let err = search_catalog_rs(out_dir.to_str().unwrap(), "UNVERIFIED_GEN2_ROGUE", false, 5)
            .expect_err("subsequent search must reject replaced unverified index");
        assert!(err.contains("CatalogIntegrityError"), "got: {err}");
    }

    #[test]
    fn test_catalog_verified_snapshot_immune_to_in_place_overwrite() {
        use acadrust::entities::{EntityType, Text};
        use acadrust::types::Vector3;
        use std::io::Write;
        let dir = tempfile::tempdir().unwrap();
        let in_dir = dir.path().join("in");
        let out_dir = dir.path().join("out");
        fs::create_dir_all(&in_dir).unwrap();
        let dxf = in_dir.join("inplace.dxf");
        let mut doc = CadDocument::new();
        doc.add_entity(EntityType::Text(
            Box::new(Text::with_value("IMMUTABLE_SNAPSHOT_OK".to_string(), Vector3::new(0.0, 0.0, 0.0))
                .with_height(5.0)),
        ))
        .unwrap();
        acadrust::DxfWriter::new(&doc).write_to_file(&dxf).unwrap();

        batch_catalog_rs(
            in_dir.to_str().unwrap(),
            out_dir.to_str().unwrap(),
            true,
            "auto",
            true,
            Some(10),
        )
        .unwrap();

        // Acquire verified immutable snapshot source.
        let manifest = load_catalog_manifest(&out_dir).unwrap();
        let src = open_verified_catalog_source(&out_dir, manifest).unwrap();
        let VerifiedCatalogSource::Snapshot { bytes, .. } = src else {
            panic!("expected Snapshot variant for small catalog");
        };

        // Mutate catalog_search.jsonl IN PLACE on the exact same inode (truncate + write).
        let jsonl_path = out_dir.join("catalog_search.jsonl");
        let mut f = fs::OpenOptions::new().write(true).truncate(true).open(&jsonl_path).unwrap();
        f.write_all(b"{\"ok\":true,\"file\":\"evil.dxf\",\"texts\":[\"INPLACE_ROGUE\"]}\n")
            .unwrap();
        f.sync_all().unwrap();
        drop(f);

        // Verified snapshot bytes MUST still contain the verified content, completely immune to in-place overwrite.
        let snap_text = String::from_utf8_lossy(&bytes);
        assert!(snap_text.contains("IMMUTABLE_SNAPSHOT_OK"), "snap={snap_text}");
        assert!(!snap_text.contains("INPLACE_ROGUE"));

        // Any subsequent search MUST detect the in-place overwrite and reject cleanly.
        let err = search_catalog_rs(out_dir.to_str().unwrap(), "INPLACE_ROGUE", false, 5)
            .expect_err("subsequent search must reject in-place mutated index");
        assert!(err.contains("CatalogIntegrityError"), "got: {err}");
    }

    #[test]
    fn collect_raw_frame_candidates_uses_local_poly_span_closure_not_mosaic_side() {
        use acadrust::entities::{LwPolyline, LwVertex};
        use acadrust::types::Vector2;

        let doc = CadDocument::new();
        let layer_states = build_layer_states(&doc);
        let blk_bboxes = HashMap::new();

        // Open 5-vertex LWPOLYLINE (40 x 30) with a 5.0-unit gap (12.5% of local span).
        // Under a mosaic-inflated global stitch_min_side=162.0 (legacy 8.1-unit tol), this
        // open polyline was falsely closed into a bogus frame candidate; with local poly_span * 0.015
        // (= 0.6), it must stay rejected.
        let mut open_lp = LwPolyline::new();
        open_lp.is_closed = false;
        open_lp.vertices = vec![
            LwVertex::new(Vector2::new(0.0, 0.0)),
            LwVertex::new(Vector2::new(40.0, 0.0)),
            LwVertex::new(Vector2::new(40.0, 30.0)),
            LwVertex::new(Vector2::new(0.0, 30.0)),
            LwVertex::new(Vector2::new(0.0, 5.0)),
        ];
        let mut nearly_closed_lp = LwPolyline::new();
        nearly_closed_lp.is_closed = false;
        nearly_closed_lp.vertices = vec![
            LwVertex::new(Vector2::new(100.0, 0.0)),
            LwVertex::new(Vector2::new(140.0, 0.0)),
            LwVertex::new(Vector2::new(140.0, 30.0)),
            LwVertex::new(Vector2::new(100.0, 30.0)),
            LwVertex::new(Vector2::new(100.0, 0.4)),
        ];
        let e1 = EntityType::LwPolyline(open_lp);
        let e2 = EntityType::LwPolyline(nearly_closed_lp);
        let ents = vec![&e1, &e2];

        let cands = collect_raw_frame_candidates(
            &doc,
            &ents,
            &layer_states,
            &blk_bboxes,
            1.0,
            0.0,
            false,
            25.0,
            162.0,
        );
        let lw_cands: Vec<&FrameCandidate> = cands
            .iter()
            .filter(|c| c.source == "lwpolyline")
            .collect();
        assert_eq!(
            lw_cands.len(),
            1,
            "only the genuinely closed local polyline (gap 0.4 <= 0.6) should match: {lw_cands:?}"
        );
        assert!((lw_cands[0].bbox.0 - 100.0).abs() < 1e-6);
    }

    #[test]
    fn frame_detection_primitives_are_linearly_homogeneous_across_scales() {
        use acadrust::entities::{LwPolyline, LwVertex};
        use acadrust::types::Vector2;

        let doc = CadDocument::new();
        let layer_states = build_layer_states(&doc);
        let blk_bboxes = HashMap::new();

        for &k in &[1e-4_f64, 1.0, 1e3, 1e7] {
            let mut lp = LwPolyline::new();
            lp.is_closed = true;
            lp.vertices = vec![
                LwVertex::new(Vector2::new(0.0, 0.0)),
                LwVertex::new(Vector2::new(10.0 * k, 0.0)),
                LwVertex::new(Vector2::new(10.0 * k, 7.0 * k)),
                LwVertex::new(Vector2::new(0.0, 7.0 * k)),
            ];
            let ent = EntityType::LwPolyline(lp);
            let cands = collect_raw_frame_candidates(
                &doc,
                &[&ent],
                &layer_states,
                &blk_bboxes,
                1.0,
                0.0,
                false,
                5.0 * k,
                5.0 * k,
            );
            assert_eq!(cands.len(), 1, "expected 1 frame candidate at scale k={k}");
            let bb = cands[0].bbox;
            assert!(((bb.2 - bb.0) / (10.0 * k) - 1.0).abs() < 1e-9, "width drift at k={k}");
            assert!(((bb.3 - bb.1) / (7.0 * k) - 1.0).abs() < 1e-9, "height drift at k={k}");
            let (inter, union) = intersection_union(bb.into(), bb.into(), 0.0);
            assert!((box_iou(inter, union, f64::MIN_POSITIVE) - 1.0).abs() < 1e-9, "box_iou drift at k={k}");
        }
    }

    /// #997: output directories that can never be created are usage errors, both when checked
    /// up front and when `create_dir_all` hits them (a file appearing after routing).
    #[test]
    fn output_dir_validation_and_creation_classify_non_directories_as_invalid_args() {
        use crate::CadErrorCode;
        let dir = tempfile::tempdir().expect("tempdir");
        let file = dir.path().join("occupied");
        fs::write(&file, b"x").expect("write file");
        let mut deep = file.clone();
        for level in 0..96 {
            deep.push(format!("z{level}"));
        }
        for bad in [file.clone(), file.join("child"), deep] {
            let bad_s = bad.to_str().unwrap();
            for result in [
                validate_output_dir_path(TILES_OUT_LABEL, bad_s),
                create_output_dir(TILES_OUT_LABEL, bad_s),
                validate_split_frames_out_dir(bad_s),
                validate_cad_dir_path(bad_s),
            ] {
                let err = result.unwrap_err();
                assert_eq!(err.code(), CadErrorCode::InvalidArgs, "{bad:?}: {err}");
                assert!(err.to_string().contains(file.to_str().unwrap()), "{err}");
            }
        }
        assert_eq!(fs::read(&file).unwrap(), b"x", "the occupying file is never touched");

        // Empty / whitespace-only paths are left to the caller's own required-argument check.
        assert!(validate_output_dir_path(TILES_OUT_LABEL, "").is_ok());
        assert!(validate_output_dir_path(TILES_OUT_LABEL, "   ").is_ok());

        // Creatable paths: an existing directory and a deep, missing, non-ASCII nest.
        let mut fresh = dir.path().join("出图 out");
        for level in 0..32 {
            fresh.push(format!("n{level}"));
        }
        for good in [dir.path().to_path_buf(), fresh.clone()] {
            let good_s = good.to_str().unwrap();
            validate_output_dir_path(SPLIT_FRAMES_OUT_LABEL, good_s).expect("valid dir");
            create_output_dir(SPLIT_FRAMES_OUT_LABEL, good_s).expect("create dir");
            assert!(good.is_dir());
        }
        // Idempotent on an existing directory.
        create_output_dir(SPLIT_FRAMES_OUT_LABEL, fresh.to_str().unwrap()).expect("re-create");
    }

    #[cfg(unix)]
    #[test]
    fn output_dir_validation_rejects_dangling_symlink_and_accepts_symlinked_dir() {
        use crate::CadErrorCode;
        let dir = tempfile::tempdir().expect("tempdir");
        let dangling = dir.path().join("dangling");
        std::os::unix::fs::symlink(dir.path().join("missing-target"), &dangling).unwrap();
        let err = create_output_dir(CATALOG_OUT_LABEL, dangling.to_str().unwrap()).unwrap_err();
        assert_eq!(err.code(), CadErrorCode::InvalidArgs, "{err}");

        let real = dir.path().join("real");
        fs::create_dir(&real).unwrap();
        let linked = dir.path().join("linked");
        std::os::unix::fs::symlink(&real, &linked).unwrap();
        let nested = linked.join("a").join("b");
        create_output_dir(CATALOG_OUT_LABEL, nested.to_str().unwrap()).expect("through symlink");
        assert!(real.join("a").join("b").is_dir());
    }

    /// #997: the route-time check must judge the very path the writers create. Surrounding
    /// whitespace is part of a POSIX file name, so `"occupied "` is a different (creatable)
    /// entry from the file `occupied`, and a file literally named `"padded "` must be refused.
    /// (Win32 strips trailing blanks itself, so these names are only exercised on unix.)
    #[cfg(unix)]
    #[test]
    fn output_dir_validation_checks_the_literal_path_including_surrounding_whitespace() {
        use crate::CadErrorCode;
        let dir = tempfile::tempdir().expect("tempdir");
        let base = dir.path().to_str().unwrap();
        fs::write(dir.path().join("occupied"), b"x").expect("write file");
        fs::write(dir.path().join("padded "), b"y").expect("write padded file");
        fs::write(dir.path().join(" lead"), b"z").expect("write leading-blank file");

        // Negative: an existing file whose own name carries blanks, as the path, as an ancestor
        // (one level and 40 levels down), for every validator and for creation itself.
        for name in ["padded ", " lead"] {
            let file = format!("{base}/{name}");
            let mut deep = format!("{file}/sub");
            for level in 0..40 {
                deep.push_str(&format!("/w{level}"));
            }
            for bad in [file.clone(), format!("{file}/sub"), deep] {
                for result in [
                    validate_output_dir_path(TILES_OUT_LABEL, &bad),
                    create_output_dir(TILES_OUT_LABEL, &bad),
                    validate_split_frames_out_dir(&bad),
                    validate_cad_dir_path(&bad),
                ] {
                    let err = result.unwrap_err();
                    assert_eq!(err.code(), CadErrorCode::InvalidArgs, "{bad:?}: {err}");
                    assert!(err.to_string().contains(&format!("'{file}")), "{err}");
                }
            }
        }

        // Positive: padding a file's name yields a different, creatable directory; the file
        // itself and the padded directory both survive side by side.
        for good in [
            format!("{base}/occupied "),
            format!("{base}/ occupied"),
            format!("{base}/occupied /n1/n2"),
        ] {
            validate_output_dir_path(SPLIT_FRAMES_OUT_LABEL, &good).expect("creatable padded");
            validate_split_frames_out_dir(&good).expect("creatable padded split out");
            validate_cad_dir_path(&good).expect("creatable padded cad dir");
            create_output_dir(SPLIT_FRAMES_OUT_LABEL, &good).expect("create padded");
            assert!(Path::new(&good).is_dir(), "{good:?}");
        }
        assert_eq!(fs::read(dir.path().join("occupied")).unwrap(), b"x");

        // The manifest slot is judged under the literal directory too.
        let slot = format!("{base}/slot ");
        fs::create_dir_all(Path::new(&slot).join("frames.json")).unwrap();
        let err = validate_split_frames_out_dir(&slot).unwrap_err();
        assert_eq!(err.code(), CadErrorCode::InvalidArgs, "{err}");
        assert!(err.to_string().contains(&format!("'{slot}/frames.json'")), "{err}");
        validate_split_frames_out_dir(&format!("{base}/slot")).expect("unpadded slot is free");

        // Whitespace-only values remain "not given" for the caller's own required-arg check.
        for blank in ["", " ", "\t", "  \n "] {
            assert!(validate_output_dir_path(TILES_OUT_LABEL, blank).is_ok(), "{blank:?}");
            assert!(validate_split_frames_out_dir(blank).is_ok(), "{blank:?}");
        }
    }
}
