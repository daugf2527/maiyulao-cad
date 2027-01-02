//! Unified CLI & MCP Command Execution Layer (`command_dispatch`).
//!
//! Eliminates CLI/MCP behavioral drift (`#15`) by providing a single typed Request + Handler
//! execution layer shared by `bin/cadpeek_rs.rs` (Clap adapter) and `mcp_stdio.rs` (JSON-RPC
//! adapter):
//! - Single context/rule-pack transaction wrapper (`resolve_rule_pack_readonly` ->
//!   explicit `&RulePack` -> execute -> attach `context_applied` -> persist ONLY on `Ok`)
//! - Strongly-typed Request structs with `validate()` (`InspectRequest`, `RenderRequest`,
//!   `RasterRenderRequest`, `PdfRenderRequest`, `SvgRenderRequest`, `TileRenderRequest`,
//!   `QueryFlagSpec`, `MeasureFlagSpec`, `StatsRequest`, `LoopsRequest`, `MatchSymbolRequest`,
//!   `DiffRequest`, `AnnotateRequest`)
//! - Identical argument validation (`clash_tol`, `locate`, `files.len() >= 2`, `out` PDF/JPG
//!   routing, split-frames/plot/format rules, query/measure mode conflicts, bbox/norm validation)
//! - Identical JSON payload enrichment (`with_axes`, `located`, `elicitation`, `context_applied`)

use std::borrow::Cow;
use std::path::Path;

use cad_plugin_api::{RulePack, VerbKind};
use serde::Serialize;
use serde_json::{json, Map, Value};

use crate::batch_frames::{
    check_frame_cad_failures, inspect_directory_rs, split_frames_export_with_opts,
    split_frames_export_with_shx_rs, validate_cad_dir_path, validate_output_dir_path,
    validate_split_frames_out_dir, write_frame_cad_files, BatchCatalogOutcome, FramesOutput,
    SplitFramesExportOpts, SplitFramesOutcome,
};
use crate::dimensions_scale::StatsOutput;
use crate::plugin_host::{
    attach_axis_locations_to_json_with_pack, compute_audit_domain_payload,
    extract_point_locator_with_pack, AxisGridSummary, BoxedPointLocator, DomainAuditFilter,
    DomainAuditResult,
};
use crate::elicitation_eval::{
    self, ContextEnvelope, EnvelopeFinalizeOpts, SceneSummarySignals,
};
use crate::error_classify::{self, CadError};
use crate::health_annotate::{
    annotate_review_dxf_typed, AnnotateReviewOpts, AnnotateReviewOutcome,
    DrawingHealthReport, ReviewAnnotation,
};
use crate::native_enablers_bridge::{
    self, AuditComplianceMetrics, AuditNativeEnrichments, AuditNativeOpts, InspectNativeOpts,
    MeasureNativeEnrichments,
};
use crate::pdf_export::{validate_split_frame_pdf_crop, PdfExportOutcome};
use crate::render::{
    compute_robust_bbox_with_shx_dir, overview_window, render_scene, RenderBackend, RenderOutcome,
    RenderSceneOpts,
};
use crate::scene_ir::{extract_closed_loops_rs_with_all_opts, ClosedLoopsResult};
use crate::svg_labels::{LabelsExportOutcome, SvgExportOutcome};
use crate::symbol_match::{match_symbol_file_paged_rs, SymbolMatchPage};
use crate::tiles::{generate_tiles_with_opts_and_layers_rs, GcpPoint, TilePyramidOutcome};
use crate::topology::{diff_impl_opts_with_theme, AuditOutcome, DiffOutcome};
use crate::json_projection;
use crate::response_envelope::{
    format_inspect_typed_value, AuditLayoutBody, AuditLayoutBodyOpts, AuditLayoutItemEnvelope,
    Chain2, Chain3, ExecutedFlag, InspectFormatOpts, InspectFramesSection, MultiLayoutInspectBody,
    MultiLayoutMeasureBody, ResponseEnvelope, TypedAgentEnvelope,
};
use crate::{
    inspect_for_output_with_aliases, list_target_layouts_for_all,
    load_cad_doc_cached, project_audit, resolve_measure_layout_with_reason, rule_pack_ctx,
    stats_impl_with_all_opts, CachedCadDoc, InspectOutput, InspectOutputOpts,
};

pub mod query;
pub mod measure;
mod measure_bom;
pub(crate) use measure_bom::PlacementScope;
pub(crate) mod unit_prior;

/// CLI streams borrowed rows directly. MCP needs an owned JSON result for its transport.
pub trait JsonOutput: Sized {
    type Output;
    const DEGRADE_AXES: bool;
    fn write(self, label: &str, value: &impl Serialize) -> Result<Self::Output, CadError>;
    fn write_measure(self, label: &str, value: &impl Serialize, _cacheable: bool) -> Result<Self::Output, CadError> {
        self.write(label, value)
    }
}

pub const DEFAULT_INSPECT_MAX_TEXTS: usize = 80;
pub const DEFAULT_RENDER_MAX_PX: u32 = 1200;
pub const DEFAULT_RENDER_MAX_KB: usize = 100;
pub const DEFAULT_SVG_MAX_PX: u32 = 1600;
pub const DEFAULT_TILE_MIN_ZOOM: u32 = 0;
pub const DEFAULT_TILE_MAX_ZOOM: u32 = 4;
pub const DEFAULT_TILE_SIZE: u32 = 256;
pub const DEFAULT_QUERY_LIMIT: usize = 200;

/// Shared context resolution & persistence options across CLI and MCP commands.
#[derive(Debug, Clone, Copy, Default)]
pub struct ContextOpts<'a> {
    pub context: Option<&'a str>,
    pub save_context: bool,
}

/// Serialize a strongly-typed enrichment or envelope struct into an existing JSON object map,
/// preserving exact struct field order without ad-hoc `Map::insert` mutations.
pub fn merge_typed_into_map(obj: &mut Map<String, Value>, payload: &impl Serialize) {
    if let Ok(Value::Object(extra)) = serde_json::to_value(payload) {
        obj.extend(extra);
    }
}

/// Execute a command inside the canonical read-only rule-pack -> explicit `&RulePack` ->
/// post-success context persistence + typed [`ContextEnvelope`] transaction.
///
/// Guarantees failed commands NEVER persist `.maiyulao-context.toml`, and when
/// `save_context == true`, persists BEFORE building [`ContextEnvelope`] so
/// `context_applied.source_file` carries the saved path upfront without post-hoc JSON patching.
fn finalize_command_context_envelope(
    target_file: &Path,
    source_file: Option<&Path>,
    pack: &RulePack,
    save_context: bool,
    attach_elicitation_verb: Option<VerbKind>,
) -> Result<ContextEnvelope, CadError> {
    let env_opts = EnvelopeFinalizeOpts {
        target_path: target_file,
        source_file,
        pack,
        save_context,
        fields_filter: None,
    };
    let envelope = if let Some(verb) = attach_elicitation_verb {
        if let Some(target_str) = target_file.to_str() {
            if let Ok(cached) = load_cad_doc_cached(target_str) {
                let signals = SceneSummarySignals::from_file(target_file);
                elicitation_eval::finalize_context_and_envelope(
                    Some(verb),
                    Some(&cached.doc),
                    Some(&signals),
                    &env_opts,
                )?
            } else {
                elicitation_eval::finalize_context_only(&env_opts)?
            }
        } else {
            elicitation_eval::finalize_context_only(&env_opts)?
        }
    } else {
        elicitation_eval::finalize_context_only(&env_opts)?
    };
    Ok(envelope)
}

pub fn with_command_context<T>(
    target_file: &Path,
    ctx: ContextOpts<'_>,
    attach_elicitation_verb: Option<VerbKind>,
    build: impl FnOnce(&RulePack) -> Result<(T, Value), CadError>,
) -> Result<(T, Value), CadError> {
    let (source_file, pack) =
        rule_pack_ctx::resolve_rule_pack_readonly(target_file, ctx.context)?;
    let (outcome, val) = build(&pack)?;
    let envelope = finalize_command_context_envelope(
        target_file,
        source_file.as_deref(),
        &pack,
        ctx.save_context,
        attach_elicitation_verb,
    )?;
    let out = serde_json::to_value(&TypedAgentEnvelope::append_only(&val, &envelope))
        .map_err(|e| CadError::runtime(format!("Failed serializing command envelope: {e}")))?;
    Ok((outcome, out))
}

/// The exported CSV/XLSX tables summarize one layout's full statistics.
pub fn validate_stats_export_mode(
    export_requested: bool,
    export_label: &str,
    layout: &str,
    full_stats: bool,
) -> Result<(), CadError> {
    if export_requested && (layout.eq_ignore_ascii_case("all") || !full_stats) {
        return Err(CadError::invalid_args(format!(
            "{export_label} requires full statistics for one layout; choose Model or a named layout without loops or instances"
        )));
    }
    Ok(())
}

/// The two exported CSV tables summarize one layout's full statistics.
pub fn validate_stats_csv_mode(
    csv_requested: bool,
    layout: &str,
    full_stats: bool,
) -> Result<(), CadError> {
    validate_stats_export_mode(
        csv_requested,
        "CSV export (--csv-dir / csv_dir)",
        layout,
        full_stats,
    )
}

/// Canonicalize `measure --only` / `cad_measure(only=...)` mode values.
pub fn canonical_measure_only(value: &str) -> Option<&'static str> {
    let value = value.trim();
    ["blocks", "lengths", "layer-areas"]
        .into_iter()
        .find(|mode| mode.eq_ignore_ascii_case(value))
}

/// Canonicalize `query --group-by` / `cad_query(group_by=...)` grouping keys.
pub fn canonical_query_group(value: &str) -> Option<&'static str> {
    let value = value.trim();
    ["layer", "type", "block_name"]
        .into_iter()
        .find(|group| group.eq_ignore_ascii_case(value))
}

/// Parse a `"xmin,ymin,xmax,ymax"` string strictly into 4 finite coordinates.
pub fn parse_bbox4_str(s: &str) -> Result<(f64, f64, f64, f64), CadError> {
    let parts: Vec<&str> = s.split(',').map(|x| x.trim()).collect();
    if parts.len() != 4 {
        return Err(CadError::invalid_bbox(format!(
            "Expected 4 comma-separated numbers, got: '{s}'"
        )));
    }
    let x0: f64 = parts[0]
        .parse()
        .map_err(|_| CadError::invalid_bbox(format!("Invalid float: {}", parts[0])))?;
    let y0: f64 = parts[1]
        .parse()
        .map_err(|_| CadError::invalid_bbox(format!("Invalid float: {}", parts[1])))?;
    let x1: f64 = parts[2]
        .parse()
        .map_err(|_| CadError::invalid_bbox(format!("Invalid float: {}", parts[2])))?;
    let y1: f64 = parts[3]
        .parse()
        .map_err(|_| CadError::invalid_bbox(format!("Invalid float: {}", parts[3])))?;
    if !x0.is_finite() || !y0.is_finite() || !x1.is_finite() || !y1.is_finite() {
        return Err(CadError::invalid_bbox("BBox coordinates must be finite"));
    }
    Ok((x0, y0, x1, y1))
}

/// Resolve an optional explicit CAD world `bbox` or normalized `[0..1]` `norm` box into CAD world
/// coordinates using the cached drawing's robust bounding box.
///
/// Shared by both CLI (`bin/cadpeek_rs.rs`) and MCP (`mcp_stdio.rs`) so `--norm` range validation,
/// full-sheet unbounded handling (`full_norm_unbounded`), and `overview_window` projection stay
/// identical.
pub fn resolve_bbox_or_norm_coords(
    file: &str,
    layout: &str,
    auto_rotate: bool,
    bbox: Option<(f64, f64, f64, f64)>,
    norm: Option<(f64, f64, f64, f64)>,
    full_norm_unbounded: bool,
) -> Result<Option<(f64, f64, f64, f64)>, CadError> {
    resolve_render_bbox_or_norm_coords(
        file,
        layout,
        auto_rotate,
        bbox,
        norm,
        full_norm_unbounded,
        None,
    )
}

/// [`resolve_bbox_or_norm_coords`] for a render: `norm` is a fraction of the sheet framed with the
/// render's own `shx_dir`, the one its text is painted with.
pub fn resolve_render_bbox_or_norm_coords(
    file: &str,
    layout: &str,
    auto_rotate: bool,
    bbox: Option<(f64, f64, f64, f64)>,
    norm: Option<(f64, f64, f64, f64)>,
    full_norm_unbounded: bool,
    shx_dir: Option<&str>,
) -> Result<Option<(f64, f64, f64, f64)>, CadError> {
    if let Some((x0, y0, x1, y1)) = bbox {
        if !(x0.is_finite() && y0.is_finite() && x1.is_finite() && y1.is_finite()) {
            return Err(CadError::invalid_bbox("coordinates must be finite"));
        }
        return Ok(Some((x0, y0, x1, y1)));
    }
    if let Some((u0, v0, u1, v1)) = norm {
        error_classify::validate_norm4_typed(u0, v0, u1, v1)?;
        if full_norm_unbounded && norm_covers_whole_sheet((u0, v0, u1, v1)) {
            return Ok(None);
        }
        let cached = load_cad_doc_cached(file)?;
        let (xmin, ymin, xmax, ymax) = compute_robust_bbox_with_shx_dir(
            &cached.doc,
            Path::new(file),
            layout,
            auto_rotate,
            shx_dir,
        )?;
        return Ok(Some(overview_window(
            (xmin, ymin, xmax, ymax),
            [u0, v0, u1, v1],
        )));
    }
    Ok(None)
}

/// Whether a validated `norm` `(u0, v0, u1, v1)` spans the whole sheet on both axes, in either
/// corner order, so it selects every entity and needs no projection onto any layout.
pub fn norm_covers_whole_sheet((u0, v0, u1, v1): (f64, f64, f64, f64)) -> bool {
    u0.min(u1) <= 0.0 && v0.min(v1) <= 0.0 && u0.max(u1) >= 1.0 && v0.max(v1) >= 1.0
}

/// Resolve `"auto"` layout for measure/audit `--norm` projection using the cached drawing's measure
/// layout policy, returning `(effective_layout, selection_reason_when_auto)`.
pub fn resolve_measure_norm_layout(
    file: &str,
    layout: &str,
) -> Result<(String, Option<String>), CadError> {
    if !layout.is_empty() && !layout.eq_ignore_ascii_case("auto") {
        return Ok((layout.to_string(), None));
    }
    let cached = load_cad_doc_cached(file)?;
    let (resolved, reason, _) =
        resolve_measure_layout_with_reason(&cached.doc, layout, cached.layer_states())?;
    Ok((resolved, Some(reason)))
}

/// Validate `audit --line-faces` / `cad_audit(line_faces=true)` single-drawing / single-layout contract.
pub fn validate_audit_line_faces(
    file: &str,
    layout: &str,
    line_faces: bool,
) -> Result<(), CadError> {
    if line_faces
        && (layout.eq_ignore_ascii_case("all")
            || Path::new(file).is_dir()
            || project_audit::is_dst_path(Path::new(file)))
    {
        return Err(CadError::invalid_args(
            "line_faces requires one drawing and a single layout",
        ));
    }
    Ok(())
}

/// Parse a `"x,y"` / `"x y"` point string strictly, returning `InvalidPoint` on malformed input.
pub fn parse_xy_str(pt_str: &str) -> Result<(f64, f64), CadError> {
    let parts: Vec<&str> = pt_str
        .split(|c: char| c == ',' || c.is_whitespace())
        .filter(|s| !s.is_empty())
        .collect();
    if parts.len() != 2 {
        return Err(CadError::invalid_point(format!(
            "expected 'x,y', got '{pt_str}'"
        )));
    }
    let x: f64 = parts[0]
        .parse()
        .map_err(|_| CadError::invalid_point(format!("non-numeric x in '{pt_str}'")))?;
    let y: f64 = parts[1]
        .parse()
        .map_err(|_| CadError::invalid_point(format!("non-numeric y in '{pt_str}'")))?;
    if !x.is_finite() || !y.is_finite() {
        return Err(CadError::invalid_point(format!(
            "non-finite coordinate in '{pt_str}'"
        )));
    }
    Ok((x, y))
}

// ---------------------------------------------------------------------------
// Inspect: strongly-typed request & single-source layout/directory/dst helpers
// ---------------------------------------------------------------------------

/// JPEG size target of an `inspect --preview` overview when `max_kb` is not given. The Python
/// `render_file` / `frames_file` bindings default to the same 98 KB target.
pub const DEFAULT_INSPECT_PREVIEW_MAX_KB: usize = 98;

#[derive(Debug, Clone, Copy)]
pub struct InspectPreviewOpts<'a> {
    pub out: &'a str,
    pub theme: &'a str,
    pub ctb: Option<&'a str>,
    pub grid: bool,
    pub max_px: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InspectTarget {
    SheetSetDst,
    Directory,
    FileAllLayouts,
    FileSingleLayout,
}

#[derive(Debug, Clone)]
pub struct InspectRequest<'a> {
    pub file: &'a str,
    pub layout: &'a str,
    pub auto_rotate: bool,
    pub fields: Option<&'a str>,
    pub full: bool,
    pub include_entities: bool,
    pub include_occluded: bool,
    pub max_texts: usize,
    pub budget_tokens: Option<usize>,
    pub sheet_set: Option<&'a str>,
    pub out: Option<&'a str>,
    pub recursive: bool,
    pub max_files: Option<usize>,
    pub preview: Option<InspectPreviewOpts<'a>>,
    /// Explicit JPEG size target. Only a `.jpg` preview reads it, so it lives on the request
    /// (not the preview) to be refused when no preview is written at all.
    pub max_kb: Option<usize>,
    pub ctx: ContextOpts<'a>,
}

impl<'a> InspectRequest<'a> {
    /// Fail-closed validation for `inspect` requests shared by CLI and MCP.
    pub fn validate(&self) -> Result<(), CadError> {
        if self.file.trim().is_empty() {
            return Err(CadError::invalid_args(
                "missing required string argument 'file'",
            ));
        }
        if self.layout.trim().is_empty() {
            return Err(CadError::invalid_args("'layout' must not be empty"));
        }
        if let Some(preview) = self.preview {
            if preview.out.trim().is_empty() {
                return Err(CadError::invalid_args(
                    "--preview output path must not be empty",
                ));
            }
            error_classify::validate_theme_typed(preview.theme)?;
            // Only the single-drawing branches render the overview; the `.dst` sheet-set and
            // directory catalog branches never read `preview` (or `max_kb`), so the request is
            // refused instead of exiting 0 with no image written (#1341, #1643).
            if let Some(mode) = self.target_without_preview() {
                return Err(CadError::invalid_args(format!(
                    "--preview only applies to a single drawing; {mode} writes no preview, so omit --preview and --max-kb"
                )));
            }
        }
        // The preview is written by `render::encode_pixmap` like a `render` raster, so the same
        // rule applies: a `.png` preview is lossless and no preview writes no image (#1643).
        let non_jpeg_output = match self.preview {
            None => Some(self.target_without_preview().unwrap_or("inspect without --preview")),
            Some(preview) if raster_out_is_png(preview.out, None) => Some(".png preview"),
            Some(_) => None,
        };
        refuse_unused_max_kb(self.max_kb.is_some(), non_jpeg_output)?;
        Ok(())
    }

    /// The target modes that never render an overview, named for error messages; `None` for the
    /// single-drawing modes (one layout or `--layout all`) that honour `--preview`.
    fn target_without_preview(&self) -> Option<&'static str> {
        match self.target_kind() {
            InspectTarget::SheetSetDst => Some("a .dst sheet set inspect"),
            InspectTarget::Directory => Some("a directory inspect"),
            InspectTarget::FileAllLayouts | InspectTarget::FileSingleLayout => None,
        }
    }

    /// JPEG size target the preview encoder uses: the explicit `max_kb` or the inspect default.
    pub fn preview_max_kb(&self) -> usize {
        self.max_kb.unwrap_or(DEFAULT_INSPECT_PREVIEW_MAX_KB)
    }

    /// Resolve the catalog output directory for directory mode (`out` or `<file>/.cadpeek_catalog`).
    pub fn default_catalog_out_dir(&self) -> String {
        self.out.map(str::to_string).unwrap_or_else(|| {
            Path::new(self.file)
                .join(".cadpeek_catalog")
                .to_string_lossy()
                .into_owned()
        })
    }

    /// Classify the target mode (`.dst` sheet set, directory catalog, all-layouts, or single layout).
    pub fn target_kind(&self) -> InspectTarget {
        let p = Path::new(self.file);
        if project_audit::is_dst_path(p) {
            InspectTarget::SheetSetDst
        } else if p.is_dir() {
            InspectTarget::Directory
        } else if self.layout.eq_ignore_ascii_case("all") {
            InspectTarget::FileAllLayouts
        } else {
            InspectTarget::FileSingleLayout
        }
    }
}

/// Inspect a single layout and attach strongly-typed native enrichments, persisted context &
/// elicitation envelope (via [`SceneSummarySignals::from_inspect`]), and optional token budget.
pub fn inspect_single_layout_enriched(
    req: &InspectRequest<'_>,
    cached: &CachedCadDoc,
    layout: &str,
    single_layout: bool,
    source_file: Option<&Path>,
    pack: &RulePack,
) -> Result<Value, CadError> {
    let tb_aliases = rule_pack_ctx::compile_titleblock_aliases_arc(pack);
    let (res, mut frames) = inspect_for_output_with_aliases(
        req.file,
        cached,
        InspectOutputOpts {
            layout,
            rotate: req.auto_rotate,
            include_occluded: req.include_occluded,
            fields: req.fields,
            include_entities: req.include_entities,
            single_layout,
            exact_raw_layout: false,
            tb_aliases,
        },
    )?;
    let fields_set = json_projection::parse_fields_set(req.fields);
    let file_path = Path::new(req.file);
    let signals = SceneSummarySignals::from_inspect(Some(file_path), &res, frames.as_ref());
    let native = native_enablers_bridge::build_inspect_native_enrichments(
        &cached.doc,
        &InspectNativeOpts {
            texts_total: res.texts.len(),
            fields_filter: fields_set.as_ref(),
            dwg_path: Some(file_path),
            sheet_set_path: req.sheet_set.map(Path::new),
        },
    );
    let envelope = elicitation_eval::finalize_context_and_envelope(
        Some(VerbKind::Inspect),
        Some(&cached.doc),
        Some(&signals),
        &EnvelopeFinalizeOpts {
            target_path: file_path,
            source_file,
            pack,
            save_context: req.ctx.save_context,
            fields_filter: fields_set.as_ref(),
        },
    )?;

    if let Some(fr) = &mut frames {
        fr.limit_inspect_notes(req.full, req.max_texts);
    }
    let mut val = format_inspect_typed_value(
        &res,
        res.doc_id.clone(),
        &InspectFormatOpts {
            frames_out: frames.as_ref(),
            fields: req.fields,
            full: req.full,
            max_texts: req.max_texts,
            include_entities: req.include_entities,
            native: Some(&native),
        },
        envelope,
    );
    if let Some(bt) = req.budget_tokens.filter(|&n| n > 0) {
        let recovery = json_projection::InspectRecoveryContext {
            file_hint: req.file,
            raw_layout: Some(&res.raw_layout),
            layout_selection_reason: Some(&res.layout_selection_reason),
            include_occluded: req.include_occluded,
        };
        json_projection::apply_token_budget_with_context(&mut val, bt, recovery, false);
    }
    Ok(val)
}

fn inspect_single_layout_raw(
    req: &InspectRequest<'_>,
    cached: &CachedCadDoc,
    lay: &str,
    tb_aliases: Option<std::sync::Arc<crate::cad_protocol::TitleBlockAliasMap>>,
) -> Result<(InspectOutput, Option<FramesOutput>, Box<serde_json::value::RawValue>), CadError> {
    let (res, mut frames) = inspect_for_output_with_aliases(
        req.file,
        cached,
        InspectOutputOpts {
            layout: lay,
            rotate: req.auto_rotate,
            include_occluded: req.include_occluded,
            fields: req.fields,
            include_entities: req.include_entities,
            single_layout: false,
            exact_raw_layout: true,
            tb_aliases,
        },
    )?;
    if let Some(fr) = &mut frames {
        fr.limit_inspect_notes(req.full, req.max_texts);
    }
    let obj_val = format_inspect_typed_value(
        &res,
        res.doc_id.clone(),
        &InspectFormatOpts {
            frames_out: frames.as_ref(),
            fields: req.fields,
            full: req.full,
            max_texts: req.max_texts,
            include_entities: req.include_entities,
            native: None,
        },
        ContextEnvelope::default(),
    );
    let raw_str = serde_json::to_string(&obj_val)
        .map_err(|e| CadError::runtime(format!("Failed serializing layout inspect: {e}")))?;
    let raw = serde_json::value::RawValue::from_string(raw_str)
        .map_err(|e| CadError::runtime(format!("Failed wrapping layout RawValue: {e}")))?;
    Ok((res, frames, raw))
}

struct LayoutRecoveryMeta {
    raw_layout: String,
    reason: String,
}

type AllLayoutsParts = (
    InspectOutput,
    Option<FramesOutput>,
    Vec<Box<serde_json::value::RawValue>>,
    Vec<LayoutRecoveryMeta>,
);

fn inspect_all_layouts_parts_raw(
    req: &InspectRequest<'_>,
    cached: &CachedCadDoc,
    pack: Option<&RulePack>,
) -> Result<AllLayoutsParts, CadError> {
    use rayon::prelude::*;
    let tb_aliases = pack.and_then(rule_pack_ctx::compile_titleblock_aliases_arc);
    let layout_names = list_target_layouts_for_all(&cached.doc, cached.layer_states());
    let mut primary_res: Option<InspectOutput> = None;
    let mut primary_frames: Option<FramesOutput> = None;
    let mut layouts_inspected = Vec::with_capacity(layout_names.len());
    let mut layout_metas = Vec::with_capacity(layout_names.len());
    let request = cad_kernel::request_ctx::RequestContext::capture();
    let pool = if layout_names.len() >= 4 {
        crate::batch_frames::batch_rayon_pool()
    } else {
        None
    };
    let batch_size = pool.as_ref().map_or(1, |p| p.current_num_threads());
    let mut idx = 0usize;
    while idx < layout_names.len() {
        crate::cache_version::check_cancelled_typed()?;
        let window = &layout_names[idx..layout_names.len().min(idx + batch_size)];
        let batch_out: Vec<
            Result<
                (
                    Option<(InspectOutput, Option<FramesOutput>)>,
                    LayoutRecoveryMeta,
                    Box<serde_json::value::RawValue>,
                ),
                CadError,
            >,
        > =
            if let Some(pool) = pool.as_ref() {
                pool.install(|| {
                    (0..window.len())
                        .into_par_iter()
                        .map(|i| {
                            let need_primary = idx == 0 && i == 0;
                            let lay = &window[i];
                            request.run(|| {
                                let (res, frames, raw) = inspect_single_layout_raw(
                                    req,
                                    cached,
                                    lay,
                                    tb_aliases.clone(),
                                )?;
                                let meta = LayoutRecoveryMeta {
                                    raw_layout: res.raw_layout.clone(),
                                    reason: res.layout_selection_reason.clone(),
                                };
                                Ok((need_primary.then_some((res, frames)), meta, raw))
                            })
                        })
                        .collect()
                })
            } else {
                let need_primary = idx == 0;
                let (res, frames, raw) =
                    inspect_single_layout_raw(req, cached, &window[0], tb_aliases.clone())?;
                let meta = LayoutRecoveryMeta {
                    raw_layout: res.raw_layout.clone(),
                    reason: res.layout_selection_reason.clone(),
                };
                vec![Ok((need_primary.then_some((res, frames)), meta, raw))]
            };
        for item in batch_out {
            let (maybe_primary, meta, raw) = item?;
            if let Some((res, frames)) = maybe_primary {
                primary_res = Some(res);
                primary_frames = frames;
            }
            layout_metas.push(meta);
            layouts_inspected.push(raw);
        }
        idx += window.len();
    }
    if let Some(pool) = pool {
        pool.broadcast(|_| crate::maybe_trim_heap(60_000));
    }
    let res0 = primary_res.ok_or_else(|| CadError::empty_drawing("no inspectable layouts found"))?;
    Ok((res0, primary_frames, layouts_inspected, layout_metas))
}

/// Inspect every target layout and also retain the primary layout's [`FramesOutput`] so
/// CLI and MCP build identical strongly-typed [`SceneSummarySignals`] from the first layout.
pub fn inspect_all_layouts_with_frames_and_pack(
    req: &InspectRequest<'_>,
    cached: &CachedCadDoc,
    pack: Option<&RulePack>,
) -> Result<(InspectOutput, Option<FramesOutput>, Value), CadError> {
    let (res0, primary_frames, layouts_inspected, _metas) =
        inspect_all_layouts_parts_raw(req, cached, pack)?;
    let env = ResponseEnvelope::new(
        res0.doc_id.clone(),
        MultiLayoutInspectBody {
            multi_layout: true,
            active_layout: "all",
            layout_count: layouts_inspected.len(),
            layouts_inspected,
            native: None,
        },
    );
    let top_obj = serde_json::to_value(&env)
        .map_err(|e| CadError::runtime(format!("Failed serializing multi-layout inspect: {e}")))?;
    Ok((res0, primary_frames, top_obj))
}

/// Streaming multi-layout inspect envelope backed by compact [`serde_json::value::RawValue`]
/// strings so CLI `--layout all --json` streams directly to `stdout` without materializing a
/// redundant `serde_json::Value` DOM tree across hundreds of layouts/pages.
pub fn inspect_all_layouts_streaming_envelope(
    req: &InspectRequest<'_>,
    cached: &CachedCadDoc,
    source_file: Option<&Path>,
    pack: &RulePack,
    include_json_enrichments: bool,
) -> Result<
    (
        InspectOutput,
        ResponseEnvelope<MultiLayoutInspectBody<Box<serde_json::value::RawValue>>>,
    ),
    CadError,
> {
    let (primary_res, env, _metas) = inspect_all_layouts_envelope_with_meta(
        req,
        cached,
        source_file,
        pack,
        include_json_enrichments,
    )?;
    Ok((primary_res, env))
}

fn inspect_all_layouts_envelope_with_meta(
    req: &InspectRequest<'_>,
    cached: &CachedCadDoc,
    source_file: Option<&Path>,
    pack: &RulePack,
    include_json_enrichments: bool,
) -> Result<
    (
        InspectOutput,
        ResponseEnvelope<MultiLayoutInspectBody<Box<serde_json::value::RawValue>>>,
        Vec<LayoutRecoveryMeta>,
    ),
    CadError,
> {
    let (primary_res, primary_frames, layouts_inspected, layout_metas) =
        inspect_all_layouts_parts_raw(req, cached, Some(pack))?;
    let file_path = Path::new(req.file);
    let fields_set = json_projection::parse_fields_set(req.fields);
    let (native, envelope) = if include_json_enrichments {
        let signals = SceneSummarySignals::from_inspect(
            Some(file_path),
            &primary_res,
            primary_frames.as_ref(),
        );
        let native = native_enablers_bridge::build_inspect_native_enrichments(
            &cached.doc,
            &InspectNativeOpts {
                texts_total: primary_res.texts.len(),
                fields_filter: fields_set.as_ref(),
                dwg_path: Some(file_path),
                sheet_set_path: req.sheet_set.map(Path::new),
            },
        );
        let envelope = elicitation_eval::finalize_context_and_envelope(
            Some(VerbKind::Inspect),
            Some(&cached.doc),
            Some(&signals),
            &EnvelopeFinalizeOpts {
                target_path: file_path,
                source_file,
                pack,
                save_context: req.ctx.save_context,
                fields_filter: fields_set.as_ref(),
            },
        )?;
        (Some(native), envelope)
    } else {
        if req.ctx.save_context {
            rule_pack_ctx::persist_rule_pack_context(file_path, pack)?;
        }
        (None, ContextEnvelope::default())
    };
    let env = ResponseEnvelope::with_context(
        primary_res.doc_id.clone(),
        MultiLayoutInspectBody {
            multi_layout: true,
            active_layout: "all",
            layout_count: layouts_inspected.len(),
            layouts_inspected,
            native,
        },
        envelope,
    );
    Ok((primary_res, env, layout_metas))
}

/// Inspect all layouts and enrich the top-level multi-layout object with strongly-typed
/// signals extracted from the first layout, native enablers, persisted context & elicitation,
/// and optional token budget. Shared by CLI (`--layout all --json`) and MCP (`layout="all"`).
pub fn inspect_all_layouts_enriched(
    req: &InspectRequest<'_>,
    cached: &CachedCadDoc,
    source_file: Option<&Path>,
    pack: &RulePack,
    include_json_enrichments: bool,
) -> Result<(InspectOutput, Value), CadError> {
    let (primary_res, env, layout_metas) = inspect_all_layouts_envelope_with_meta(
        req,
        cached,
        source_file,
        pack,
        include_json_enrichments,
    )?;
    let mut top_val = serde_json::to_value(&env)
        .map_err(|e| CadError::runtime(format!("Failed serializing multi-layout inspect: {e}")))?;
    if let Some(bt) = req.budget_tokens.filter(|&n| n > 0) {
        let root_ctx = json_projection::InspectRecoveryContext {
            file_hint: req.file,
            raw_layout: None,
            layout_selection_reason: None,
            include_occluded: req.include_occluded,
        };
        let per_layout: Vec<json_projection::InspectRecoveryContext<'_>> = layout_metas
            .iter()
            .map(|m| json_projection::InspectRecoveryContext {
                file_hint: req.file,
                raw_layout: Some(&m.raw_layout),
                layout_selection_reason: Some(&m.reason),
                include_occluded: req.include_occluded,
            })
            .collect();
        json_projection::apply_multi_layout_value_with_contexts(
            &mut top_val,
            bt,
            root_ctx,
            &per_layout,
        );
    }
    Ok((primary_res, top_val))
}

/// Execute `.dst` Sheet Set inspection with shared context attachment and persistence.
pub fn execute_inspect_dst(
    req: &InspectRequest<'_>,
    source_file: Option<&Path>,
    pack: &RulePack,
) -> Result<Value, CadError> {
    let path = Path::new(req.file);
    let val = project_audit::inspect_dst_path(path)?;
    let envelope = elicitation_eval::finalize_context_only(&EnvelopeFinalizeOpts {
        target_path: path,
        source_file,
        pack,
        save_context: req.ctx.save_context,
        fields_filter: None,
    })?;
    serde_json::to_value(&TypedAgentEnvelope::with_doc_id(&val, None, &envelope))
        .map_err(|e| CadError::runtime(format!("Failed serializing sheet-set inspect result: {e}")))
}

/// Execute directory batch-catalog inspection with shared timing, context attachment, and persistence.
pub fn execute_inspect_directory(
    req: &InspectRequest<'_>,
    out_dir: &str,
    source_file: Option<&Path>,
    pack: &RulePack,
) -> Result<(BatchCatalogOutcome, Value), CadError> {
    let t0 = std::time::Instant::now();
    let mut batch_res = inspect_directory_rs(
        req.file,
        out_dir,
        req.recursive,
        req.layout,
        req.auto_rotate,
        req.max_files,
    )?;
    batch_res.elapsed_ms = Some(t0.elapsed().as_millis() as u64);
    let envelope = elicitation_eval::finalize_context_only(&EnvelopeFinalizeOpts {
        target_path: Path::new(req.file),
        source_file,
        pack,
        save_context: req.ctx.save_context,
        fields_filter: None,
    })?;
    let val = serde_json::to_value(&TypedAgentEnvelope::with_doc_id(
        &batch_res,
        None,
        &envelope,
    ))
    .map_err(|e| CadError::runtime(format!("Failed serializing batch catalog result: {e}")))?;
    Ok((batch_res, val))
}

// ---------------------------------------------------------------------------
// Unified Query / Measure / Render / Audit Enrichment & Envelope Helpers
// ---------------------------------------------------------------------------

/// Parameters for [`finalize_query_context_and_enrich`].
#[derive(Debug, Clone, Copy)]
pub struct QueryFinalizeOpts<'a> {
    pub file: &'a str,
    pub layout: &'a str,
    pub auto_rotate: bool,
    pub instances: bool,
    pub source_file: Option<&'a Path>,
    pub pack: &'a RulePack,
    pub save_context: bool,
}

/// Unified query enrichment & context-envelope builder shared across CLI, MCP, and PyO3.
///
/// Always addresses [`SCENE_CACHE`] using the exact `(file, layout, auto_rotate)` key when
/// querying a single layout so PaperSpace and ModelSpace enrichments never alias across layouts.
///
/// `dynamic_blocks` are not decided here: they describe the instance rows a response lists, so
/// each caller derives them from its own rows with
/// [`native_enablers_bridge::listed_dynamic_blocks`] (never by building another scene).
pub fn finalize_query_context_and_enrich(
    extra_missing_shx_fonts: &[String],
    opts: &QueryFinalizeOpts<'_>,
) -> Result<ContextEnvelope, CadError> {
    let env_opts = EnvelopeFinalizeOpts {
        target_path: Path::new(opts.file),
        source_file: opts.source_file,
        pack: opts.pack,
        save_context: opts.save_context,
        fields_filter: None,
    };
    let cached_enrich = if !opts.layout.eq_ignore_ascii_case("all") {
        crate::elicitation_eval::get_or_init_cached_query_enrich(
            opts.file,
            opts.layout,
            opts.auto_rotate,
        )
    } else {
        None
    };
    if let Some(qe) = cached_enrich {
        return Ok(elicitation_eval::finalize_query_envelope_from_cache(
            &qe,
            extra_missing_shx_fonts,
            &env_opts,
        )?);
    }
    if let Ok(cached) = load_cad_doc_cached(opts.file) {
        let mut signals =
            SceneSummarySignals::from_file_and_layout(Some(Path::new(opts.file)), Some(opts.layout));
        signals.missing_shx_fonts = extra_missing_shx_fonts.to_vec();
        return Ok(elicitation_eval::finalize_context_and_envelope(
            Some(VerbKind::Query),
            Some(&cached.doc),
            Some(&signals),
            &env_opts,
        )?);
    }
    Ok(elicitation_eval::finalize_context_only(&env_opts)?)
}

/// Parameters for [`finalize_measure_enrichments`] and [`finalize_measure_value`].
#[derive(Debug, Clone, Copy)]
pub struct MeasureFinalizeOpts<'a> {
    pub file: &'a str,
    pub active_layout: Option<&'a str>,
    pub unit_name: Option<&'a str>,
    /// Metres per CAD unit this measure calibrated from *drawing evidence*; a `$INSUNITS = 0`
    /// drawing with one is not asked for its base unit. Never a `--unit`/`--scale` override.
    pub calibrated_m_per_unit: Option<f64>,
    pub region_bbox: Option<[f64; 4]>,
    pub skip_block_enrichments: bool,
    pub unit_from_context: bool,
    pub source_file: Option<&'a Path>,
    pub pack: &'a RulePack,
    pub save_context: bool,
}

/// Only a unit actually used for the measurement can verify an area. Keep an
/// unavailable area unavailable even when there is also a project-unit conflict.
fn apply_unit_provenance(
    from_context: bool,
    reasons: &[String],
    area: Option<f64>,
    source: &mut String,
    confidence: &mut String,
) {
    if !from_context {
        return;
    }
    let conflict = reasons.iter().any(|r| r == crate::scene_ir::UNIT_CONTEXT_CONFLICT);
    if !conflict {
        *source = "context_verified".into();
    }
    if area.is_some() {
        *confidence = if conflict { "conflicted" } else { cad_plugin_api::CONFIDENCE_CONTEXT_VERIFIED }.into();
    }
}

pub fn apply_measure_context_verified_to_stats(res: &mut StatsOutput, unit_from_context: bool) {
    apply_unit_provenance(
        unit_from_context, &res.degraded_reasons, res.total_net_area_m2,
        &mut res.units_source, &mut res.area_m2_confidence,
    );
}

pub fn apply_measure_context_verified_to_loops(
    res: &mut ClosedLoopsResult,
    unit_from_context: bool,
) {
    apply_unit_provenance(
        unit_from_context, &res.degraded_reasons, res.total_net_area_m2,
        &mut res.units_source, &mut res.area_m2_confidence,
    );
}

/// Build strongly-typed [`MeasureNativeEnrichments`] and [`ContextEnvelope`] for `measure`
/// across CLI, MCP, and PyO3, persisting `save_context` before constructing `context_applied`.
pub fn finalize_measure_enrichments(
    opts: &MeasureFinalizeOpts<'_>,
) -> Result<(MeasureNativeEnrichments, ContextEnvelope), CadError> {
    finalize_scoped_measure(opts, None)
}

/// [`finalize_measure_enrichments`] for a response that counted block placements: the block
/// enrichments describe exactly the placements `selection` names (see [`PlacementScope`]).
/// Without a selection no placements were counted, so no `dynamic_bom_variants` are reported.
fn finalize_scoped_measure(
    opts: &MeasureFinalizeOpts<'_>,
    selection: Option<&PlacementScope<'_>>,
) -> Result<(MeasureNativeEnrichments, ContextEnvelope), CadError> {
    let cached = load_cad_doc_cached(opts.file)?;
    let native = match selection {
        Some(scope) if !opts.skip_block_enrichments => scope.native(opts.file, &cached.doc)?,
        _ => native_enablers_bridge::build_measure_native_enrichments(
            &cached.doc,
            opts.region_bbox,
            opts.skip_block_enrichments,
        ),
    };
    let signals = SceneSummarySignals::from_measure_units(
        Some(Path::new(opts.file)),
        opts.active_layout,
        opts.unit_name,
        opts.calibrated_m_per_unit,
    );
    let envelope = elicitation_eval::finalize_context_and_envelope(
        Some(VerbKind::Measure),
        Some(&cached.doc),
        Some(&signals),
        &EnvelopeFinalizeOpts {
            target_path: Path::new(opts.file),
            source_file: opts.source_file,
            pack: opts.pack,
            save_context: opts.save_context,
            fields_filter: None,
        },
    )?;
    Ok((native, envelope))
}

/// Finalize a JSON-shaped `measure` response (`measure_only`, multi-layout `measure`, or
/// compatibility callers) with identical `units_source`, native enrichments, and persisted
/// context/elicitation envelope without mutating a `serde_json::Map` in place.
pub fn finalize_measure_value(
    val: &mut Value,
    opts: &MeasureFinalizeOpts<'_>,
) -> Result<(), CadError> {
    let (native, envelope) = finalize_measure_enrichments(opts)?;
    if !val.is_object() {
        return Err(CadError::runtime("missing measure summary"));
    }
    *val = serde_json::to_value(
        &TypedAgentEnvelope::append_only(
            &*val,
            Chain2 {
                a: &native,
                b: &envelope,
            },
        )
        .with_context_verified(opts.unit_from_context),
    )
    .map_err(|e| CadError::runtime(format!("Failed serializing finalized measure value: {e}")))?;
    Ok(())
}

/// Unified `render` context persistence & [`ContextEnvelope`] builder shared by CLI and MCP.
/// Always persists `save_context` after rendering succeeds and BEFORE constructing `context_applied`.
pub fn finalize_render_envelope(
    file: &str,
    layout: &str,
    source_file: Option<&Path>,
    pack: &RulePack,
    save_context: bool,
) -> Result<ContextEnvelope, CadError> {
    let env_opts = EnvelopeFinalizeOpts {
        target_path: Path::new(file),
        source_file,
        pack,
        save_context,
        fields_filter: None,
    };
    if let Ok(cached) = load_cad_doc_cached(file) {
        let signals = SceneSummarySignals::from_file_and_layout(Some(Path::new(file)), Some(layout));
        Ok(elicitation_eval::finalize_context_and_envelope(
            Some(VerbKind::Render),
            Some(&cached.doc),
            Some(&signals),
            &env_opts,
        )?)
    } else {
        Ok(elicitation_eval::finalize_context_only(&env_opts)?)
    }
}

/// The specification applies to the drawing, not to each sheet. Attach one report
/// to the outer result while the caller still holds its request snapshot.
#[derive(Serialize)]
pub struct DrawingAudit<T> {
    #[serde(flatten)]
    body: T,
    #[serde(skip_serializing_if = "Option::is_none")]
    spec_audit: Option<crate::SpecAuditReport>,
}

pub fn with_drawing_spec<T: Serialize>(
    body: T,
    path: &Path,
    requested: bool,
) -> Result<DrawingAudit<T>, CadError> {
    let spec_audit = requested.then(|| crate::audit_dxf_spec_path(path)).transpose()?;
    Ok(DrawingAudit { body, spec_audit })
}

/// Options for [`prepare_audit_layout`] and [`build_audit_layout_value`].
#[derive(Debug, Clone, Copy)]
pub struct AuditLayoutBuildOpts<'a> {
    pub file: &'a str,
    pub layout: &'a str,
    pub auto_rotate: bool,
    pub domain: &'a str,
    pub bbox_filter: Option<[f64; 4]>,
    pub layers: &'a [String],
    pub max_anomalies: Option<usize>,
    pub pack: &'a RulePack,
}

/// Strongly-typed prepared audit layout carrying domain payloads, compliance metrics,
/// elicitation signals, and axis grids ready for zero-DOM [`AuditLayoutBody`] serialization.
pub struct PreparedAuditLayout {
    pub domain_result: DomainAuditResult,
    pub metrics: AuditComplianceMetrics,
    pub signals: SceneSummarySignals,
}

/// Strongly-typed outputs from [`build_audit_layout_value`] preserving compliance metrics,
/// elicitation signals, and optional [`BoxedPointLocator`] without reverse-scraping audit JSON.
pub struct BuiltAuditLayout {
    pub val: Value,
    pub axis_grid: Option<BoxedPointLocator>,
    pub metrics: AuditComplianceMetrics,
    pub signals: SceneSummarySignals,
}

/// Optional precomputed IR shared between `audit_with_health` and `prepare_audit_layout`.
#[derive(Default, Clone, Copy)]
pub struct AuditLayoutPrecomputed<'a> {
    pub inspect: Option<&'a InspectOutput>,
    pub scene: Option<&'a std::sync::Arc<crate::scene_ir::NormalizedScene>>,
}

pub fn audit_all_layouts<'a>(
    opts: AuditLayoutBuildOpts<'a>,
    gap_tol: Option<f64>,
    with_axes: bool,
    json: bool,
    bounds: impl Fn(&str) -> Result<Option<[f64; 4]>, CadError>,
) -> Result<(crate::response_envelope::MultiLayoutAuditBody<'a, Value>, SceneSummarySignals, AuditComplianceMetrics), CadError> {
    let names = crate::list_target_layouts_for_all_file(opts.file)?;
    let mut body = crate::response_envelope::MultiLayoutAuditBody {
        multi_layout: true,
        active_layout: "all",
        layout_count: names.len(),
        domain: opts.domain,
        total_dims: 0,
        dim_anomalies_total: 0,
        dim_anchor_anomalies_total: 0,
        dim_chain_anomalies_total: 0,
        layouts_data: Vec::with_capacity(names.len()),
        native: None,
    };
    let mut metrics = AuditComplianceMetrics::default();
    let mut areas = MultiLayoutMeasureAggregator::new(true);
    let mut signals = None;
    for layout in &names {
        let bbox_filter = bounds(layout)?;
        let (res, health) = crate::health_annotate::audit_with_health(
            opts.file, layout, opts.auto_rotate, bbox_filter, opts.layers, gap_tol,
        )?;
        body.total_dims += res.total_dims;
        body.dim_anomalies_total += res.dim_anomalies.len();
        body.dim_anchor_anomalies_total += res.dim_anchor_anomalies_total;
        body.dim_chain_anomalies_total += res.dim_chain_anomalies_total;
        let prepared = prepare_audit_layout(&res, &AuditLayoutBuildOpts { layout, bbox_filter, ..opts })?;
        if json {
            let (grid, summary) = resolve_audit_axis_grid(
                with_axes, &prepared.domain_result, opts.file, layout, opts.auto_rotate, opts.pack,
            )?;
            let item = AuditLayoutBody::from_opts(AuditLayoutBodyOpts {
                res: &res,
                health: &health,
                domain: opts.domain,
                domain_payload: &prepared.domain_result.payload,
                extra_degraded_reasons: &prepared.domain_result.extra_degraded_reasons,
                max_anomalies: opts.max_anomalies,
                item_axis_grid: grid.as_deref().map(|v| v.as_ref()),
                axis_grid_summary: summary,
                native: None,
                context: None,
                line_faces: None,
                spec_audit: None,
            });
            body.layouts_data.push(
                serde_json::to_value(AuditLayoutItemEnvelope { ok: true, body: item })
                    .map_err(|e| CadError::runtime(format!("Failed serializing layout audit result: {e}")))?,
            );
        }
        metrics.merge_from(&prepared.metrics);
        areas.push_space(res.paper_space_breakdown.is_none(), prepared.metrics.total_net_area_cad, None);
        signals.get_or_insert(prepared.signals);
    }
    // Same rule as `measure --layout all`: model and paper areas use different coordinate
    // systems and an unavailable area leaves the total unknown, so rules on it stay pending.
    metrics.total_net_area_cad = areas.resolved_net_area().0;
    Ok((body, signals.unwrap_or_else(|| SceneSummarySignals::from_file(opts.file)), metrics))
}

/// Compute vertical-domain audit enrichments, compliance metrics, and elicitation signals
/// purely in typed Rust structs without intermediate `serde_json::Value` DOM construction.
pub fn prepare_audit_layout(
    res: &AuditOutcome,
    opts: &AuditLayoutBuildOpts<'_>,
) -> Result<PreparedAuditLayout, CadError> {
    prepare_audit_layout_with_precomputed(res, opts, AuditLayoutPrecomputed::default())
}

/// Same as [`prepare_audit_layout`], accepting precomputed [`InspectOutput`] and
/// [`crate::scene_ir::NormalizedScene`] instances (falling back to the active
/// `with_request_snapshot` cache when not explicitly supplied).
pub fn prepare_audit_layout_with_precomputed(
    res: &AuditOutcome,
    opts: &AuditLayoutBuildOpts<'_>,
    precomputed: AuditLayoutPrecomputed<'_>,
) -> Result<PreparedAuditLayout, CadError> {
    let req_inspect = if precomputed.inspect.is_none() {
        crate::inspect_engine::request_cached_inspect(
            opts.file,
            opts.layout,
            opts.auto_rotate,
            false,
        )
    } else {
        None
    };
    let req_scene = if precomputed.scene.is_none() {
        crate::doc_loader::request_cached_scene(opts.file, opts.layout, opts.auto_rotate)
    } else {
        None
    };
    let eff_inspect = precomputed.inspect.or(req_inspect.as_deref());
    let eff_scene = precomputed.scene.or(req_scene.as_ref());
    let domain_result = compute_audit_domain_payload(
        opts.file,
        opts.layout,
        opts.auto_rotate,
        opts.domain,
        &DomainAuditFilter {
            bbox_filter: opts.bbox_filter,
            layers: opts.layers,
            pack: Some(opts.pack),
            precomputed_inspect: eff_inspect,
            precomputed_scene: eff_scene,
        },
    )?;
    let metrics = AuditComplianceMetrics {
        total_net_area_cad: res.total_net_area_cad,
        total_net_area_m2: None,
        door_min_clear_width_mm: domain_result.door_min_clear_width_mm,
    };
    let signals = SceneSummarySignals::from_audit(Some(Path::new(opts.file)), res);
    Ok(PreparedAuditLayout {
        domain_result,
        metrics,
        signals,
    })
}

/// Resolve the active [`BoxedPointLocator`] and optional [`AxisGridSummary`] for an audit layout:
/// - When `with_axes == true`, reuses the unfiltered AEC `axis_grid` or extracts one with
///   `pack`, returning both the item-tagging locator and `axis_grid_summary`.
/// - When `with_axes == false`, reuses only the filtered AEC axis grid (when `domain == "aec"`)
///   for anomaly `axis_location` tagging, omitting `axis_grid_summary`.
pub fn resolve_audit_axis_grid<'a>(
    with_axes: bool,
    domain_result: &'a DomainAuditResult,
    file: &str,
    layout: &str,
    auto_rotate: bool,
    pack: &RulePack,
) -> Result<(Option<Cow<'a, BoxedPointLocator>>, Option<AxisGridSummary>), CadError> {
    if with_axes {
        let grid = match domain_result.axis_grid.as_ref() {
            Some(g) => Cow::Borrowed(g),
            None => Cow::Owned(extract_point_locator_with_pack(
                file,
                layout,
                auto_rotate,
                Some(pack),
            )?),
        };
        let summary = grid.summary();
        Ok((Some(grid), Some(summary)))
    } else {
        Ok((
            domain_result.filtered_axis_grid.as_ref().map(Cow::Borrowed),
            None,
        ))
    }
}

/// Build strongly-typed [`AuditNativeEnrichments`] and optional [`ContextEnvelope`] without
/// mutating any `serde_json::Map`, propagating `load_cad_doc_cached` errors identically across
/// CLI, MCP, and PyO3.
pub fn build_audit_enablers_and_envelope(
    file: &str,
    signals: &SceneSummarySignals,
    metrics: &AuditComplianceMetrics,
    native_opts: &AuditNativeOpts<'_>,
    env_opts: &EnvelopeFinalizeOpts<'_>,
    include_envelope: bool,
) -> Result<(AuditNativeEnrichments, Option<ContextEnvelope>), CadError> {
    let cached = load_cad_doc_cached(file)?;
    let native =
        native_enablers_bridge::build_audit_native_enrichments(&cached.doc, metrics, native_opts)?;
    let envelope = if include_envelope {
        Some(elicitation_eval::finalize_context_and_envelope(
            Some(VerbKind::Audit),
            Some(&cached.doc),
            Some(signals),
            env_opts,
        )?)
    } else {
        if env_opts.save_context {
            rule_pack_ctx::persist_rule_pack_context(env_opts.target_path, env_opts.pack)?;
        }
        None
    };
    Ok((native, envelope))
}

/// Build one layout's audit JSON object via strongly-typed [`AuditLayoutBody`] without
/// post-hoc JSON DOM patching.
pub fn build_audit_layout_value(
    res: &AuditOutcome,
    health: &DrawingHealthReport,
    opts: &AuditLayoutBuildOpts<'_>,
) -> Result<BuiltAuditLayout, CadError> {
    let prepared = prepare_audit_layout(res, opts)?;
    let body = AuditLayoutBody::from_opts(AuditLayoutBodyOpts {
        res,
        health,
        domain: opts.domain,
        domain_payload: &prepared.domain_result.payload,
        extra_degraded_reasons: &prepared.domain_result.extra_degraded_reasons,
        max_anomalies: opts.max_anomalies,
        item_axis_grid: prepared.domain_result.filtered_axis_grid.as_deref(),
        axis_grid_summary: None,
        native: None,
        context: None,
        line_faces: None,
        spec_audit: None,
    });
    let val = serde_json::to_value(&AuditLayoutItemEnvelope { ok: true, body })
        .map_err(|e| CadError::runtime(format!("Failed serializing audit result: {e}")))?;
    Ok(BuiltAuditLayout {
        val,
        axis_grid: prepared.domain_result.axis_grid,
        metrics: prepared.metrics,
        signals: prepared.signals,
    })
}

// ---------------------------------------------------------------------------
// Unified PyO3 Core Builders (3-End Parity: CLI == MCP == PyO3)
// ---------------------------------------------------------------------------

/// `multi_frame` / `frames` fields appended to the PyO3 `inspect_file` result.
#[derive(Serialize)]
struct Pyo3InspectFrames<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    multi_frame: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    frames: Option<InspectFramesSection<'a>>,
}

/// Serialize a PyO3 result with `doc_id` after `ok`, live `degraded_hints` after
/// `degraded_reasons`, and the `extra` fields appended, like the CLI and MCP responses.
fn pyo3_agent_json(
    doc_id: Option<&str>,
    body: &impl Serialize,
    extra: impl Serialize,
) -> Result<String, CadError> {
    serde_json::to_string(&TypedAgentEnvelope::with_doc_id(body, doc_id, extra))
        .map_err(|e| CadError::runtime(e.to_string()))
}

/// Core implementation of PyO3 `inspect_file`, wired into read-only `.maiyulao-context.toml`
/// discovery, custom titleblock aliases, native enablers, and typed [`ContextEnvelope`].
///
/// `frames` and `multi_frame` are only appended: unlike CLI/MCP, frame degradation is not merged
/// into the top-level `degraded` fields and frames do not feed `elicitation`, so fields Python
/// callers already read keep their values.
pub fn pyo3_inspect_json(
    path: &str,
    layout: &str,
    auto_rotate: bool,
    include_occluded: bool,
) -> Result<(String, usize), CadError> {
    crate::with_request_layout_snapshot(path, layout, || {
        pyo3_inspect_in_request(path, layout, auto_rotate, include_occluded)
    })
}

fn pyo3_inspect_in_request(
    path: &str,
    layout: &str,
    auto_rotate: bool,
    include_occluded: bool,
) -> Result<(String, usize), CadError> {
    let file_path = Path::new(path);
    let (source_file, pack) = rule_pack_ctx::resolve_rule_pack_readonly(file_path, None)?;
    let cached = load_cad_doc_cached(path)?;
    let tb_aliases = rule_pack_ctx::compile_titleblock_aliases_arc(&pack);
    let res = crate::inspect_doc_rs_with_aliases(
        path,
        &cached.doc,
        cached.probe.for_layout(layout).into_owned(),
        layout,
        auto_rotate,
        include_occluded,
        tb_aliases,
    )?;
    let vis = res.visible_entities;
    let frames = if vis > 0 {
        crate::cache_version::check_cancelled_typed()?;
        Some(crate::batch_frames::detect_frames_from_loaded(
            path,
            &cached.doc,
            &res,
            layout,
            auto_rotate,
        )?)
    } else {
        None
    };
    let signals = SceneSummarySignals::from_inspect(Some(file_path), &res, None);
    let native = native_enablers_bridge::build_inspect_native_enrichments(
        &cached.doc,
        &InspectNativeOpts {
            texts_total: res.texts.len(),
            fields_filter: None,
            dwg_path: Some(file_path),
            sheet_set_path: None,
        },
    );
    let envelope = elicitation_eval::finalize_context_and_envelope(
        Some(VerbKind::Inspect),
        Some(&cached.doc),
        Some(&signals),
        &EnvelopeFinalizeOpts {
            target_path: file_path,
            source_file: source_file.as_deref(),
            pack: &pack,
            save_context: false,
            fields_filter: None,
        },
    )?;
    let out = serde_json::to_string(&TypedAgentEnvelope::with_doc_id(
        &res,
        res.doc_id.as_deref(),
        Chain3 {
            a: Pyo3InspectFrames {
                multi_frame: frames.as_ref().map(|fr| fr.frame_count > 1),
                frames: frames.as_ref().map(InspectFramesSection::from_frames),
            },
            b: &native,
            c: &envelope,
        },
    ))
    .map_err(|e| CadError::runtime(e.to_string()))?;
    Ok((out, vis))
}

/// Options for [`pyo3_stats_json`].
#[derive(Debug, Clone, Copy)]
pub struct Pyo3StatsOpts<'a> {
    pub path: &'a str,
    pub layout: &'a str,
    pub auto_rotate: bool,
    pub layer_filter: Option<&'a str>,
    pub region_bbox: Option<(f64, f64, f64, f64)>,
    pub unit: Option<&'a str>,
    pub scale: Option<f64>,
    pub include_nonplot_layers: bool,
    pub gap_tol: Option<f64>,
    pub include_occluded: bool,
    pub source: Option<&'a str>,
}

/// Core implementation of PyO3 `stats_file`, wired into read-only `.maiyulao-context.toml`
/// priors (`base_unit`/`scale`), native measure enrichments, and typed [`ContextEnvelope`].
pub fn pyo3_stats_json(opts: &Pyo3StatsOpts<'_>) -> Result<(String, usize), CadError> {
    crate::with_request_layout_snapshot(opts.path, opts.layout, || pyo3_stats_in_request(opts))
}

fn pyo3_stats_in_request(opts: &Pyo3StatsOpts<'_>) -> Result<(String, usize), CadError> {
    let file_path = Path::new(opts.path);
    let (source_file, pack) = rule_pack_ctx::resolve_rule_pack_readonly(file_path, None)?;
    if let Some(selector) = opts.source {
        if opts.layer_filter.is_some()
            || opts.region_bbox.is_some()
            || opts.unit.is_some()
            || opts.scale.is_some()
            || opts.include_nonplot_layers
            || opts.gap_tol.is_some()
            || opts.include_occluded
        {
            return Err(CadError::invalid_args(
                "source conflicts with measurement filters or overrides",
            ));
        }
        let value = crate::scene_ir::source::run(
            opts.path,
            opts.layout,
            opts.auto_rotate,
            selector,
            crate::scene_ir::source::Action::Measure,
        )?;
        let envelope = elicitation_eval::finalize_context_only(&EnvelopeFinalizeOpts {
            target_path: file_path,
            source_file: source_file.as_deref(),
            pack: &pack,
            save_context: false,
            fields_filter: None,
        })?;
        let doc_id = crate::request_doc_id_or_derive(opts.path);
        return pyo3_agent_json(doc_id.as_deref(), &value, &envelope).map(|s| (s, 0));
    }
    let (eff_unit, eff_scale, unit_from_context) =
        rule_pack_ctx::resolve_measure_priors(opts.unit, opts.scale, &pack);
    let decision = unit_prior::UnitScope {
        file: opts.path,
        layout: opts.layout,
        auto_rotate: opts.auto_rotate,
        bounds: opts.region_bbox.map(Into::into),
        include_occluded: opts.include_occluded,
    }.decide(eff_unit, unit_from_context, unit_prior::ScalePrior::new(opts.scale, eff_scale), false)?;
    let mut res = stats_impl_with_all_opts(
        opts.path,
        opts.layout,
        opts.auto_rotate,
        opts.layer_filter,
        opts.region_bbox,
        decision.unit,
        decision.scale,
        opts.include_nonplot_layers,
        opts.gap_tol,
        opts.include_occluded,
    )?;
    decision.report(&mut res.degraded, &mut res.degraded_reasons);
    apply_measure_context_verified_to_stats(&mut res, unit_from_context);
    let vis = res.total_visible_entities;
    let finalize = MeasureFinalizeOpts {
        file: opts.path,
        active_layout: Some(&res.active_layout),
        unit_name: Some(&res.units.name),
        calibrated_m_per_unit: res.calibrated_m_per_unit(),
        region_bbox: opts.region_bbox.map(|(x0, y0, x1, y1)| [x0, y0, x1, y1]),
        skip_block_enrichments: false,
        unit_from_context: decision.from_context,
        source_file: source_file.as_deref(),
        pack: &pack,
        save_context: false,
    };
    let layers = crate::scene_ir::split_layer_filter_csv(opts.layer_filter);
    let scope = measure_bom::PlacementScope {
        layouts: &[(&res.active_layout, finalize.region_bbox)],
        auto_rotate: opts.auto_rotate,
        layers: &layers,
        instances: false,
        block: None,
    };
    let (native, envelope) = finalize_scoped_measure(&finalize, Some(&scope))?;
    let doc_id = crate::request_doc_id_or_derive(opts.path);
    let out = pyo3_agent_json(doc_id.as_deref(), &res, Chain2 { a: &native, b: &envelope })?;
    Ok((out, vis))
}

/// Options for [`pyo3_query_json`].
#[derive(Debug, Clone, Copy)]
pub struct Pyo3QueryOpts<'a> {
    pub path: &'a str,
    pub layout: &'a str,
    pub bbox: Option<[f64; 4]>,
    pub layers: &'a [String],
    pub types: &'a [String],
    pub block_name: Option<&'a str>,
    pub include_points: bool,
    pub limit: usize,
    pub auto_rotate: bool,
    pub offset: usize,
    pub include_occluded: bool,
    pub source: Option<&'a str>,
    pub count_only: bool,
    pub group_by: Option<&'a str>,
    pub suggest_links: Option<&'a str>,
    pub dependencies: Option<&'a str>,
    pub include_blocks: bool,
    pub include_properties: bool,
}

/// Core implementation of PyO3 `query_file`, wired into read-only `.maiyulao-context.toml`
/// discovery, exact `(file, layout, auto_rotate)` query enrichment caching, typed `blocks`
/// and `dynamic_blocks` on [`crate::scene_ir::BlockInstancesResult`], and non-slow-path
/// `context_applied` on `count_only` / `group_by` / `source`.
pub fn pyo3_query_json(opts: &Pyo3QueryOpts<'_>) -> Result<String, CadError> {
    if let Some(key) = opts.dependencies.or(opts.suggest_links) {
        let filters = opts.bbox.is_some()
            || (opts.dependencies.is_some() && opts.suggest_links.is_some())
            || !opts.layers.is_empty()
            || !opts.types.is_empty()
            || opts.block_name.is_some()
            || opts.include_points
            || opts.include_occluded
            || opts.include_blocks
            || opts.include_properties
            || opts.count_only
            || opts.group_by.is_some()
            || opts.source.is_some()
            || opts.offset != 0
            || opts.limit != 200;
        let query = if opts.dependencies.is_some() {
            crate::drawing::dependencies
        } else {
            crate::drawing::suggest_links
        };
        // Edit-preparation results carry no doc_id on any of the three surfaces.
        return Ok(query(opts.path, key, opts.layout, filters)?.to_string());
    }
    crate::with_request_layout_snapshot(opts.path, opts.layout, || pyo3_query_rows_json(opts))
}

/// The flags of a Python row query for the conflict check that CLI and MCP use. `source` queries
/// have returned before.
fn pyo3_query_flags<'a>(opts: &Pyo3QueryOpts<'a>, has_instances: bool) -> QueryFlagSpec<'a> {
    QueryFlagSpec {
        has_instances,
        include_points: opts.include_points,
        include_blocks: opts.include_blocks,
        include_properties: opts.include_properties,
        all_layouts: opts.layout.eq_ignore_ascii_case("all"),
        has_block: opts.block_name.is_some(),
        count_only: opts.count_only,
        group_by: opts.group_by,
        offset: opts.offset,
        is_dir: Path::new(opts.path).is_dir(),
        has_spatial_filter: opts.bbox.is_some(),
        has_layer_filter: !opts.layers.is_empty(),
        has_type_filter: !opts.types.is_empty(),
        ..Default::default()
    }
}

/// Query results already carry the drawing identity as `snapshot_version`; `doc_id` repeats it.
fn pyo3_query_rows_json(opts: &Pyo3QueryOpts<'_>) -> Result<String, CadError> {
    let file_path = Path::new(opts.path);
    let (source_file, pack) = rule_pack_ctx::resolve_rule_pack_readonly(file_path, None)?;

    if let Some(selector) = opts.source {
        if opts.bbox.is_some()
            || !opts.layers.is_empty()
            || !opts.types.is_empty()
            || opts.block_name.is_some()
            || opts.include_points
            || opts.include_occluded
            || opts.include_blocks
            || opts.include_properties
            || opts.count_only
            || opts.group_by.is_some()
        {
            return Err(CadError::invalid_args("source conflicts with query filters"));
        }
        let value = crate::scene_ir::source::run(
            opts.path,
            opts.layout,
            opts.auto_rotate,
            selector,
            crate::scene_ir::source::Action::Query {
                offset: opts.offset,
                limit: opts.limit,
            },
        )?;
        let envelope = elicitation_eval::finalize_context_only(&EnvelopeFinalizeOpts {
            target_path: file_path,
            source_file: source_file.as_deref(),
            pack: &pack,
            save_context: false,
            fields_filter: None,
        })?;
        return pyo3_agent_json(value["snapshot_version"].as_str(), &value, &envelope);
    }

    let group_hint = opts.group_by.and_then(canonical_query_group);
    let instances = crate::scene_ir::instance_mode(opts.types, false, group_hint)?;
    if opts.include_blocks && (!instances || opts.count_only || opts.group_by.is_some()) {
        return Err(CadError::invalid_args(
            "include_blocks requires INSERT instance mode",
        ));
    }
    let group = pyo3_query_flags(opts, instances).validate()?;
    if opts.count_only || group.is_some() {
        let value = crate::scene_ir::QueryPage::counts(
            opts.path,
            opts.layout,
            opts.auto_rotate,
            opts.bbox,
            opts.layers,
            opts.types,
            opts.block_name,
            instances,
            opts.include_occluded,
            group,
        )?;
        let envelope = elicitation_eval::finalize_context_only(&EnvelopeFinalizeOpts {
            target_path: file_path,
            source_file: source_file.as_deref(),
            pack: &pack,
            save_context: false,
            fields_filter: None,
        })?;
        return pyo3_agent_json(value["snapshot_version"].as_str(), &value, &envelope);
    }

    let query = crate::scene_ir::QueryPage::load(
        opts.path,
        opts.layout,
        opts.auto_rotate,
        opts.bbox,
        opts.layers,
        if instances { &[] } else { opts.types },
        opts.block_name,
        None,
        instances,
        opts.offset,
        opts.limit,
    )?
    .with_properties(opts.path, opts.layout, opts.include_properties)?;
    if instances {
        let mut res = query.instances()?;
        if opts.include_blocks {
            res.blocks = query::instance_blocks(opts.path, &res.instances);
        }
        let envelope = finalize_query_context_and_enrich(
            &[],
            &QueryFinalizeOpts {
                file: opts.path,
                layout: opts.layout,
                auto_rotate: opts.auto_rotate,
                instances: true,
                source_file: source_file.as_deref(),
                pack: &pack,
                save_context: false,
            },
        )?;
        res.dynamic_blocks = native_enablers_bridge::listed_dynamic_blocks(
            opts.path,
            res.instances.iter().map(|r| (r.source_document_id, r.handle)),
        );
        return pyo3_agent_json(res.snapshot_version.as_deref(), &res, &envelope);
    }

    let page = query.entities(opts.include_points, opts.include_occluded)?;
    let envelope = finalize_query_context_and_enrich(
        &page.missing_shx_fonts,
        &QueryFinalizeOpts {
            file: opts.path,
            layout: opts.layout,
            auto_rotate: opts.auto_rotate,
            instances: false,
            source_file: source_file.as_deref(),
            pack: &pack,
            save_context: false,
        },
    )?;
    pyo3_agent_json(page.snapshot_version.as_deref(), &page, &envelope)
}

/// Options for [`pyo3_block_instances_json`].
#[derive(Debug, Clone, Copy)]
pub struct Pyo3BlockInstancesOpts<'a> {
    pub path: &'a str,
    pub layout: &'a str,
    pub auto_rotate: bool,
    pub block_filter: Option<&'a str>,
    pub bbox: Option<[f64; 4]>,
    pub layer_filter: Option<&'a str>,
    pub offset: usize,
    pub limit: usize,
}

/// Core implementation of PyO3 `block_instances_file`, wired into read-only
/// `.maiyulao-context.toml` discovery, typed `dynamic_blocks`, and [`ContextEnvelope`].
pub fn pyo3_block_instances_json(opts: &Pyo3BlockInstancesOpts<'_>) -> Result<String, CadError> {
    let file_path = Path::new(opts.path);
    let (source_file, pack) = rule_pack_ctx::resolve_rule_pack_readonly(file_path, None)?;
    let mut res = crate::scene_ir::list_block_instances_rs_paged(
        opts.path,
        opts.layout,
        opts.auto_rotate,
        opts.block_filter,
        opts.bbox,
        opts.layer_filter,
        opts.offset,
        opts.limit,
    )?;
    let envelope = finalize_query_context_and_enrich(
        &[],
        &QueryFinalizeOpts {
            file: opts.path,
            layout: opts.layout,
            auto_rotate: opts.auto_rotate,
            instances: true,
            source_file: source_file.as_deref(),
            pack: &pack,
            save_context: false,
        },
    )?;
    res.dynamic_blocks = native_enablers_bridge::listed_dynamic_blocks(
        opts.path,
        res.instances.iter().map(|r| (r.source_document_id, r.handle)),
    );
    pyo3_agent_json(res.snapshot_version.as_deref(), &res, &envelope)
}

/// Core implementation of PyO3 `audit_file`, wired into read-only `.maiyulao-context.toml`
/// discovery, domain auto-selection, `dim_anomalies_total`/`dim_anomalies_truncated`,
/// `AuditNativeEnrichments`, and typed [`ContextEnvelope`].
pub fn pyo3_audit_json(
    path: &str,
    layout: &str,
    auto_rotate: bool,
    gap_tol: Option<f64>,
) -> Result<String, CadError> {
    pyo3_audit_json_with_spec(path, layout, auto_rotate, gap_tol, false)
}

pub fn pyo3_audit_json_with_spec(
    path: &str,
    layout: &str,
    auto_rotate: bool,
    gap_tol: Option<f64>,
    spec: bool,
) -> Result<String, CadError> {
    crate::with_request_layout_snapshot(path, layout, || -> Result<String, CadError> {
        let file_path = Path::new(path);
        let (source_file, pack) = rule_pack_ctx::resolve_rule_pack_readonly(file_path, None)?;
        let eff_domain = rule_pack_ctx::resolve_audit_domain("core", &pack);
        let ctx = crate::health_annotate::audit_with_health_and_context(
            &crate::health_annotate::AuditWithHealthOpts {
                path_str: path,
                layout_arg: layout,
                auto_rotate,
                bbox_filter: None,
                layers: &[],
                gap_tol,
            },
        )?;
        let prepared = prepare_audit_layout_with_precomputed(
            &ctx.audit,
            &AuditLayoutBuildOpts {
                file: path,
                layout: &ctx.audit.active_layout,
                auto_rotate,
                domain: eff_domain,
                bbox_filter: None,
                layers: &[],
                max_anomalies: None,
                pack: &pack,
            },
            AuditLayoutPrecomputed {
                inspect: ctx.inspect.as_deref(),
                scene: ctx.scene.as_ref(),
            },
        )?;
        let (native, envelope) = build_audit_enablers_and_envelope(
            path,
            &prepared.signals,
            &prepared.metrics,
            &AuditNativeOpts {
                dwg_path: Some(file_path),
                layout: Some(&ctx.audit.active_layout),
                ..AuditNativeOpts::default()
            },
            &EnvelopeFinalizeOpts {
                target_path: file_path,
                source_file: source_file.as_deref(),
                pack: &pack,
                save_context: false,
                fields_filter: None,
            },
            true,
        )?;
        let body = AuditLayoutBody::from_opts(AuditLayoutBodyOpts {
            res: &ctx.audit,
            health: &ctx.health,
            domain: eff_domain,
            domain_payload: &prepared.domain_result.payload,
            extra_degraded_reasons: &prepared.domain_result.extra_degraded_reasons,
            max_anomalies: None,
            item_axis_grid: prepared.domain_result.filtered_axis_grid.as_deref(),
            axis_grid_summary: None,
            native: Some(&native),
            context: envelope.as_ref(),
            line_faces: None,
            spec_audit: None,
        });
        let checked = with_drawing_spec(body, file_path, spec)?;
        serde_json::to_string(&ResponseEnvelope::new(
            crate::request_doc_id_or_derive(path),
            checked,
        ))
        .map_err(|e| CadError::runtime(e.to_string()))
    })
}

// ---------------------------------------------------------------------------
// Render / PDF / SVG / Tiles: strongly-typed requests & shared validation/routing
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SplitFramesFormat {
    #[default]
    Jpg,
    Png,
    Pdf,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RenderRoute {
    Source,
    Preview,
    Tiles,
    ExportCad,
    SplitFrames { format: SplitFramesFormat },
    Pdf,
    Svg,
    Raster,
}

/// The one PDF page a PDF to CAD import writes, resolved strictly from `--layout`.
///
/// The importer converts a single whole page, so the selection is either `auto` (page 1) or an
/// explicit 1-based page number. Anything else is refused instead of falling back to page 1.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PdfImportPage {
    /// 1-based page number handed to the importer.
    pub page: usize,
    /// `true` when the caller asked for `auto` rather than naming a page.
    pub auto: bool,
}

impl PdfImportPage {
    /// Parse `auto`, `Page N` (also `page_N`, `page-N`) or a bare `N`, with `N >= 1`.
    pub fn parse(layout: &str) -> Result<Self, CadError> {
        let raw = layout.trim();
        if raw.eq_ignore_ascii_case("auto") {
            return Ok(Self { page: 1, auto: true });
        }
        if raw.eq_ignore_ascii_case("all") || raw == "*" {
            return Err(CadError::invalid_args(
                "PDF to CAD import writes one page per drawing; --layout all is not supported. \
                 Pass --layout \"Page N\" and convert each page to its own .dwg/.dxf",
            ));
        }
        // `Page` is followed by whitespace or by one `_` / `-` separator, so `Page -2` stays
        // invalid instead of reading as page 2.
        let digits = match raw.get(..4) {
            Some(prefix) if prefix.eq_ignore_ascii_case("page") => {
                let rest = &raw[4..];
                rest.strip_prefix(['_', '-']).unwrap_or_else(|| rest.trim_start())
            }
            _ => raw,
        };
        let page = if !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) {
            digits.parse::<usize>().ok().filter(|&n| n >= 1)
        } else {
            None
        };
        page.map(|page| Self { page, auto: false }).ok_or_else(|| {
            CadError::invalid_args(format!(
                "invalid --layout '{raw}' for PDF to CAD import: expected 'auto', 'Page N' or N, \
                 with pages numbered from 1"
            ))
        })
    }

    /// How the page was chosen, for trajectories and messages.
    pub fn selection(&self) -> &'static str {
        if self.auto {
            "auto"
        } else {
            "explicit"
        }
    }
}

/// `true` for a `.pdf` input written to a `.dwg` / `.dxf` drawing (PDF to CAD import).
pub fn is_pdf_to_cad(file: &str, out: &str) -> bool {
    let ext = |p: &str| {
        Path::new(p)
            .extension()
            .and_then(|e| e.to_str())
            .map(str::to_ascii_lowercase)
    };
    ext(file).as_deref() == Some("pdf") && matches!(ext(out).as_deref(), Some("dwg" | "dxf"))
}

#[derive(Debug, Clone)]
pub struct RenderRequest<'a> {
    pub file: &'a str,
    pub out: &'a str,
    pub layout: &'a str,
    pub auto_rotate: bool,
    pub theme: &'a str,
    pub bbox: Option<(f64, f64, f64, f64)>,
    pub norm: Option<(f64, f64, f64, f64)>,
    pub layers: &'a [String],
    pub max_px: u32,
    /// Preserve an explicit limit, even when it equals the raster default.
    pub max_kb: Option<usize>,
    pub ctb: Option<&'a str>,
    pub grid: bool,
    pub font: Option<&'a str>,
    pub shx_dir: Option<&'a str>,
    pub labels_json: Option<&'a str>,
    pub overwrite: bool,
    pub plot: bool,
    pub stb_layers: Option<&'a str>,
    pub source: Option<&'a str>,
    pub preview: bool,
    pub close_gaps: Option<f64>,
    pub split_frames: bool,
    pub export_cad_dir: Option<&'a str>,
    pub cad_format: &'a str,
    pub tiles: bool,
    pub min_zoom: u32,
    pub max_zoom: u32,
    pub tile_size: u32,
    pub format: Option<&'a str>,
    pub epsg: Option<u32>,
    pub renderer: RenderBackend,
    pub ctx: ContextOpts<'a>,
}

/// Refuse a region in a mode that does not draw one, instead of ignoring it.
fn refuse_region(has_region: bool, mode: &str) -> Result<(), CadError> {
    if has_region {
        return Err(CadError::invalid_args(format!(
            "{mode} does not support bbox or norm; omit the crop or render a cropped image, .pdf or .svg"
        )));
    }
    Ok(())
}

/// Validate `split_frames` output directory path, format (`jpg|jpeg|png|pdf`), and crop rejection.
pub fn validate_split_frames_out_and_format(
    out: &str,
    format: Option<&str>,
    has_crop: bool,
) -> Result<SplitFramesFormat, CadError> {
    let ext = Path::new(out)
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase());
    if matches!(
        ext.as_deref(),
        Some("pdf" | "jpg" | "jpeg" | "png" | "svg")
    ) {
        return Err(CadError::invalid_args(format!(
            "--split-frames expects --out (-o) to be an output directory, not a file path '{out}'; use '-o <dir> --split-frames --format pdf' for per-frame PDFs and <dir>/frames_all.pdf"
        )));
    }
    let fmt = match format.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        None | Some("jpg") | Some("jpeg") => SplitFramesFormat::Jpg,
        Some("png") => SplitFramesFormat::Png,
        Some("pdf") => SplitFramesFormat::Pdf,
        Some(other) => {
            return Err(CadError::invalid_format(format!(
                "--split-frames supports --format jpg|jpeg|png|pdf (got '{other}')"
            )));
        }
    };
    if fmt == SplitFramesFormat::Pdf {
        validate_split_frame_pdf_crop(has_crop)?;
    }
    refuse_region(has_crop, "split_frames")?;
    Ok(fmt)
}

/// Validate `format` against non-split, non-tile output extension routing.
pub fn validate_render_format_for_ext(
    ext_lower: Option<&str>,
    format: Option<&str>,
) -> Result<(), CadError> {
    let Some(fmt) = format else {
        return Ok(());
    };
    let normalized = fmt.trim().to_ascii_lowercase();
    if matches!(ext_lower, Some("pdf" | "svg" | "glb")) {
        if (ext_lower == Some("pdf") && normalized == "pdf")
            || (ext_lower == Some("svg") && normalized == "svg")
        {
            return Ok(());
        }
        return Err(CadError::invalid_format(
            "--format (png/jpg/jpeg) only applies to raster render output; omit it for .pdf/.svg",
        ));
    }
    match normalized.as_str() {
        "png" | "jpg" | "jpeg" | "pdf" | "svg" => Ok(()),
        other => Err(CadError::invalid_format(format!(
            "invalid 'format' '{other}' (expected 'png', 'jpg', 'jpeg', 'pdf', or 'svg')"
        ))),
    }
}

/// Refuse `labels_json` / `grid` on a route that never consumes them, instead of exiting 0 with
/// the option silently dropped (and a stale labels file from an earlier render left in place).
///
/// Only the single-image raster route exports pixel-space labels (`render_scene`), and the SVG
/// writer, the tile pyramid and the native preview thumbnail never draw the coordinate grid.
/// `export_cad_dir` without `--split-frames` draws it only on the combined PDF it writes for a
/// `.pdf` / `--format pdf` output; otherwise it writes CAD sheets alone and has nothing to draw on.
fn refuse_unconsumed_overlays(
    route: RenderRoute,
    labels_json: Option<&str>,
    grid: bool,
    export_cad_writes_pdf: bool,
) -> Result<(), CadError> {
    let mode = match route {
        RenderRoute::Raster => return Ok(()),
        RenderRoute::Source => "source",
        RenderRoute::Preview => "preview",
        RenderRoute::Tiles => "tiles",
        RenderRoute::ExportCad => "export_cad_dir",
        RenderRoute::SplitFrames { .. } => "split_frames",
        RenderRoute::Pdf => ".pdf output",
        RenderRoute::Svg => ".svg output",
    };
    if labels_json.is_some() {
        return Err(CadError::invalid_args(format!(
            "{mode} does not write labels_json; labels are exported only for a single .png/.jpg render, so render to .png/.jpg or omit labels_json"
        )));
    }
    let draws_grid = match route {
        RenderRoute::Pdf | RenderRoute::SplitFrames { .. } => true,
        RenderRoute::ExportCad => export_cad_writes_pdf,
        _ => false,
    };
    if grid && !draws_grid {
        let hint = if route == RenderRoute::ExportCad {
            " without a .pdf output (it writes CAD sheets only); add a .pdf output or --split-frames"
        } else {
            "; render a .png, .jpg or .pdf"
        };
        return Err(CadError::invalid_args(format!(
            "{mode} does not draw the grid{hint}, or omit grid"
        )));
    }
    Ok(())
}

/// Whether a layer filter was given: blank entries, which the CSV parser drops, do not count.
fn has_layer_filter(layers: &[String]) -> bool {
    layers.iter().any(|l| !l.trim().is_empty())
}

fn layer_filter_not_applied(mode: &str) -> CadError {
    CadError::invalid_args(format!(
        "{mode} does not apply the layer filter and would draw every layer; omit layer, or render a single .png/.jpg/.pdf/.svg or tiles"
    ))
}

/// Refuse `layers` on a route that never filters by layer, instead of exiting 0 with the excluded
/// layers drawn into its images or written into its CAD sheets (#1757, completing #1341).
///
/// The single raster, `.pdf` and `.svg` writers and the tile pyramid filter by layer. The
/// split-frame plan (per-frame rasters and PDFs, the combined PDF and the `export_cad_dir` sheets
/// that may accompany it), `export_cad_dir` alone, the embedded DWG preview and the source
/// highlight draw or copy every layer.
fn refuse_unconsumed_layers(route: RenderRoute, layers: &[String]) -> Result<(), CadError> {
    if !has_layer_filter(layers) {
        return Ok(());
    }
    let mode = match route {
        RenderRoute::SplitFrames { .. } => "split_frames",
        RenderRoute::ExportCad => "export_cad_dir",
        RenderRoute::Preview => "preview",
        RenderRoute::Source => "source",
        RenderRoute::Raster | RenderRoute::Pdf | RenderRoute::Svg => return Ok(()),
        RenderRoute::Tiles => return Ok(()),
    };
    Err(layer_filter_not_applied(mode))
}

/// Only the JPEG encoder (`render::encode_pixmap`) reads `max_kb`. PNG is written lossless, and
/// the PDF/SVG writers, the tile pyramid, the embedded DWG preview, source highlights (PNG) and
/// CAD-only exports never see it. `output` names the non-JPEG output of the request, or is `None`
/// when JPEG files are written. An explicit limit on any other output is refused instead of being
/// dropped (#1341, #1643). Scripts and the CLI share this rule and message.
pub(crate) fn refuse_unused_max_kb(specified: bool, output: Option<&str>) -> Result<(), CadError> {
    match output {
        Some(output) if specified => Err(CadError::invalid_args(format!(
            "max_kb only applies to JPEG output; {output} does not use it, so omit max_kb or render a .jpg"
        ))),
        _ => Ok(()),
    }
}

/// Whether a single raster render writes PNG bytes: the extension of the path
/// `render::resolve_raster_out_path` returns decides, exactly as `encode_pixmap` does
/// (`.jpg`, `.jpeg` and extensionless paths are JPEG).
pub(crate) fn raster_out_is_png(out: &str, format: Option<&str>) -> bool {
    crate::render::resolve_raster_out_path(out, format)
        .ok()
        .and_then(|p| Path::new(&p).extension().map(|e| e.eq_ignore_ascii_case("png")))
        .unwrap_or(false)
}

impl<'a> RenderRequest<'a> {
    /// Fail-closed validation and polymorphic route resolution shared by CLI `render` and MCP `cad_render`.
    ///
    /// An option the resolved route would drop is refused rather than ignored (#1341).
    pub fn validate_and_route(&self) -> Result<RenderRoute, CadError> {
        let route = self.resolve_route()?;
        // Every split-frame plan writes one JPG per frame unless `--format png`; `--format pdf`
        // adds the PDFs next to those JPGs. `export_cad_dir` without `--split-frames` writes no
        // raster at all, whether or not it also writes a combined PDF.
        let non_jpeg_output = match route {
            RenderRoute::Raster if raster_out_is_png(self.out, self.format) => Some(".png output"),
            RenderRoute::Raster
            | RenderRoute::SplitFrames { format: SplitFramesFormat::Jpg | SplitFramesFormat::Pdf } => None,
            RenderRoute::SplitFrames { format: SplitFramesFormat::Png } => Some("split_frames --format png"),
            RenderRoute::Pdf => Some(".pdf output"),
            RenderRoute::Svg => Some(".svg output"),
            RenderRoute::Tiles => Some("tiles"),
            RenderRoute::Preview => Some("preview"),
            RenderRoute::Source => Some("source"),
            RenderRoute::ExportCad => Some("export_cad_dir"),
        };
        refuse_unused_max_kb(self.max_kb.is_some(), non_jpeg_output)?;
        refuse_unconsumed_overlays(
            route,
            self.labels_json,
            self.grid,
            self.export_cad_writes_pdf(),
        )?;
        refuse_unconsumed_layers(route, self.layers)?;
        Ok(route)
    }

    /// Whether the `ExportCad` route also writes a combined frames PDF: a `.pdf` output path or
    /// `--format pdf`. The CLI dispatch and the route-time `--grid` check share this one rule.
    pub fn export_cad_writes_pdf(&self) -> bool {
        let ext_is_pdf = Path::new(self.out)
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("pdf"));
        ext_is_pdf || self.format.is_some_and(|f| f.eq_ignore_ascii_case("pdf"))
    }

    /// `source`, `preview`, `tiles`, `split_frames` and `export_cad_dir` each select their own
    /// output plan and the router serves exactly one of them, so a second mode is refused instead
    /// of exiting 0 with its artifacts never written (#1738, completing #1341). `export_cad_dir`
    /// next to `split_frames` is not a conflict: it is an extra artifact of that plan (#918).
    fn refuse_conflicting_output_modes(&self) -> Result<(), CadError> {
        let modes: Vec<&str> = [
            (self.source.is_some(), "source"),
            (self.preview, "preview"),
            (self.tiles, "tiles"),
            (self.split_frames, "split_frames"),
            (
                self.export_cad_dir.is_some_and(|s| !s.trim().is_empty()),
                "export_cad_dir",
            ),
        ]
        .into_iter()
        .filter_map(|(on, name)| on.then_some(name))
        .collect();
        if modes.len() < 2 || modes == ["split_frames", "export_cad_dir"] {
            return Ok(());
        }
        Err(CadError::invalid_args(format!(
            "render modes {} cannot be combined; each writes its own output, so choose one (export_cad_dir may only accompany split_frames)",
            modes.join(" + ")
        )))
    }

    fn resolve_route(&self) -> Result<RenderRoute, CadError> {
        if self.file.trim().is_empty() {
            return Err(CadError::invalid_args(
                "missing required string argument 'file'",
            ));
        }
        if self.out.trim().is_empty() {
            return Err(CadError::invalid_args(
                "missing required string argument 'out'",
            ));
        }
        if self.layout.trim().is_empty() {
            return Err(CadError::invalid_args("'layout' must not be empty"));
        }
        if self.stb_layers.is_some() && !self.plot {
            return Err(CadError::invalid_args("stb_layers requires plot"));
        }
        if self.plot
            && (!self.out.to_ascii_lowercase().ends_with(".pdf")
                || self.preview
                || self.tiles
                || self.split_frames
                || self.source.is_some()
                || self.export_cad_dir.is_some())
        {
            return Err(CadError::invalid_args(
                "plot requires full layout PDF output",
            ));
        }
        if let Some((x0, y0, x1, y1)) = self.bbox {
            if !(x0.is_finite() && y0.is_finite() && x1.is_finite() && y1.is_finite()) {
                return Err(CadError::invalid_bbox("coordinates must be finite"));
            }
        }
        if let Some((u0, v0, u1, v1)) = self.norm {
            error_classify::validate_norm4_typed(u0, v0, u1, v1)?;
        }
        if is_pdf_to_cad(self.file, self.out) {
            return Err(CadError::invalid_args(
                "PDF to CAD import moved to `maiyulao-cad import-pdf <in.pdf> -o <out.dwg|dxf>` \
                 (defaults: --mode recover, useSourceIdentity=true). Use `render` for .jpg/.png/.pdf/.svg output.",
            ));
        }
        // Mode conflicts and the theme are checked before any route returns early, so `--source`
        // and `--preview` cannot skip them (#1738).
        self.refuse_conflicting_output_modes()?;
        error_classify::validate_theme_typed(self.theme)?;
        if self.source.is_some() {
            return Ok(RenderRoute::Source);
        }
        let has_region = self.bbox.is_some() || self.norm.is_some();
        if self.preview {
            refuse_region(has_region, "preview")?;
            return Ok(RenderRoute::Preview);
        }
        if self.tiles {
            refuse_region(has_region, "tiles")?;
            if let Some(fmt) = self.format {
                let low = fmt.trim().to_ascii_lowercase();
                if !matches!(low.as_str(), "png" | "jpg" | "jpeg" | "geojson") {
                    return Err(CadError::unsupported_format_usage(format!(
                        "'{fmt}' (expected 'png', 'jpg', or 'geojson')"
                    )));
                }
            }
            validate_output_dir_path(crate::batch_frames::TILES_OUT_LABEL, self.out)?;
            return Ok(RenderRoute::Tiles);
        }
        if self.split_frames {
            // `--split-frames` owns the output plan (directory, raster/PDF format, manifest);
            // `--export-cad-dir` is an additional artifact of that plan, never a separate
            // `ExportCad` route that could bypass split-frames validation (#918).
            let format = validate_split_frames_out_and_format(
                self.out,
                self.format,
                has_region,
            )?;
            // The `-o` directory of the same plan gets the same route-time path check as
            // `--export-cad-dir`, so neither is reported only after frame detection (#997).
            validate_split_frames_out_dir(self.out)?;
            if let Some(cad_dir) = self.export_cad_dir.filter(|s| !s.trim().is_empty()) {
                let cad_fmt = if self.cad_format.trim().is_empty() {
                    "dwg"
                } else {
                    self.cad_format
                };
                error_classify::validate_cad_format_typed(cad_fmt)?;
                validate_cad_dir_path(cad_dir)?;
            }
            return Ok(RenderRoute::SplitFrames { format });
        }
        if let Some(cad_dir) = self.export_cad_dir.filter(|s| !s.trim().is_empty()) {
            refuse_region(has_region, "export_cad_dir")?;
            error_classify::validate_cad_format_typed(self.cad_format)?;
            validate_cad_dir_path(cad_dir)?;
            return Ok(RenderRoute::ExportCad);
        }
        let ext = Path::new(self.out)
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase());
        validate_render_format_for_ext(ext.as_deref(), self.format)?;
        if ext.as_deref() == Some("glb") {
            return Err(CadError::unsupported_format(
                "3D .glb export is no longer supported; use .png, .jpg, .pdf, or .svg",
            ));
        }
        if self
            .format
            .is_some_and(|f| f.trim().eq_ignore_ascii_case("pdf"))
            || ext.as_deref() == Some("pdf")
        {
            Ok(RenderRoute::Pdf)
        } else if self
            .format
            .is_some_and(|f| f.trim().eq_ignore_ascii_case("svg"))
            || ext.as_deref() == Some("svg")
        {
            Ok(RenderRoute::Svg)
        } else {
            Ok(RenderRoute::Raster)
        }
    }
}

/// Strongly-typed raster / crop render request (eliminates `too_many_arguments` in CLI & MCP).
#[derive(Debug, Clone, Default)]
pub struct RasterRenderRequest<'a> {
    pub file: &'a str,
    pub out: &'a str,
    pub layout: &'a str,
    pub auto_rotate: bool,
    pub theme: &'a str,
    pub bbox: Option<(f64, f64, f64, f64)>,
    pub norm: Option<(f64, f64, f64, f64)>,
    pub max_px: u32,
    pub max_kb: usize,
    pub ctb: Option<&'a str>,
    pub grid: bool,
    pub font: Option<&'a str>,
    pub split_frames: bool,
    pub split_frames_pdf: bool,
    pub split_frames_png: bool,
    /// Optional directory for standalone per-frame `.dwg`/`.dxf` files alongside split output.
    pub export_cad_dir: Option<&'a str>,
    pub cad_format: &'a str,
    pub shx_dir: Option<&'a str>,
    pub labels_json: Option<&'a str>,
    pub allow_labels_overwrite: bool,
    pub revclouds: &'a [(f64, f64, f64, f64, [u8; 3])],
    pub layers: Option<&'a [String]>,
    pub renderer: RenderBackend,
}

pub enum RasterRenderOutput {
    SplitFrames(SplitFramesOutcome),
    Image(RenderOutcome, Option<LabelsExportOutcome>),
}

impl<'a> RasterRenderRequest<'a> {
    pub fn validate(&self) -> Result<(), CadError> {
        if self.file.trim().is_empty() {
            return Err(CadError::invalid_args(
                "missing required string argument 'file'",
            ));
        }
        if self.out.trim().is_empty() {
            return Err(CadError::invalid_args(
                "missing required string argument 'out'",
            ));
        }
        error_classify::validate_theme_typed(self.theme)?;
        // The split-frame plan and its CAD sheets never read `layers` (#1757).
        if self.split_frames && self.layers.is_some_and(has_layer_filter) {
            return Err(layer_filter_not_applied("split_frames"));
        }
        if self.export_cad_dir.is_some() {
            if !self.split_frames {
                return Err(CadError::invalid_args(
                    "export_cad_dir requires split_frames on the raster render path",
                ));
            }
            if let Some(cad_dir) = self.export_cad_dir.filter(|s| !s.trim().is_empty()) {
                let cad_fmt = if self.cad_format.trim().is_empty() {
                    "dwg"
                } else {
                    self.cad_format
                };
                error_classify::validate_cad_format_typed(cad_fmt)?;
                validate_cad_dir_path(cad_dir)?;
            }
        }
        if self.split_frames {
            validate_split_frames_out_dir(self.out)?;
        }
        let has_region = self.bbox.is_some() || self.norm.is_some();
        if self.split_frames && self.split_frames_pdf {
            validate_split_frame_pdf_crop(has_region)?;
        } else if self.split_frames {
            refuse_region(has_region, "split_frames")?;
        } else if let Some((u0, v0, u1, v1)) = self.norm {
            error_classify::validate_norm4_typed(u0, v0, u1, v1)?;
        }
        Ok(())
    }
}

// Delay the runtime error until valid sibling outputs and all manifests have been written.
// Only the first failure goes into the command error. The manifest retains every detail.
fn check_split_render(outcome: &SplitFramesOutcome) -> Result<(), CadError> {
    if outcome.ok {
        return Ok(());
    }
    let detail = outcome
        .items
        .iter()
        .find_map(|item| item.error.as_ref().map(|e| format!("frame {}: {e}", item.index)))
        .or_else(|| outcome.pdf_degraded_reasons.first().cloned())
        .unwrap_or_else(|| "missing output".to_owned());
    Err(CadError::runtime(format!(
        "Split-frame export failed ({detail}). See '{}'", outcome.frames_json_path
    )))
}

pub fn execute_raster_render(req: &RasterRenderRequest<'_>) -> Result<RasterRenderOutput, CadError> {
    req.validate()?;
    if req.split_frames {
        let mut res = split_frames_export_with_opts(&SplitFramesExportOpts {
            path_str: req.file,
            out_dir: req.out,
            layout_arg: req.layout,
            auto_rotate: req.auto_rotate,
            theme: req.theme,
            max_px: req.max_px,
            max_kb: req.max_kb,
            export_pdf: req.split_frames_pdf,
            raster_ext: if req.split_frames_png { "png" } else { "jpg" },
            ctb_path: req.ctb,
            font_path: req.font,
            grid: req.grid,
            shx_dir: req.shx_dir,
            require_default_combined_pdf: true,
        })?;
        if let Some(cad_dir) = req.export_cad_dir.filter(|s| !s.trim().is_empty()) {
            let frames: Vec<crate::batch_frames::FrameInfo> =
                res.items.iter().map(|it| it.frame.clone()).collect();
            let job = crate::batch_frames::FrameCadExportJob {
                path_str: req.file,
                layout_arg: req.layout,
                ucs_deg: res.ucs_deg,
                frames: &frames,
                export_cad_dir: cad_dir,
                cad_format: req.cad_format,
            };
            let fmt = write_frame_cad_files(&job, &mut res.items)?;
            res.ok &= res
                .items
                .iter()
                .all(|it| it.cad_path.is_some() && it.error.is_none());
            // Keep both the primary out_dir manifest and export_cad_dir manifest in sync,
            // even when partial CAD export fails (#922/#918).
            let manifest = serde_json::to_string_pretty(&res).map_err(|e| {
                CadError::runtime(format!("Failed serializing split-frames manifest: {e}"))
            })?;
            // Atomic: `publish` already retired superseded outputs on the strength of this file.
            let out_manifest = Path::new(&res.frames_json_path);
            crate::batch_frames::write_json_atomic(out_manifest, &manifest).map_err(|e| {
                CadError::runtime(format!(
                    "Failed updating split-frames manifest '{}': {e}",
                    res.frames_json_path
                ))
            })?;
            let cad_manifest = Path::new(cad_dir).join("frames.json");
            let write_cad_manifest = match (
                std::fs::canonicalize(&res.frames_json_path),
                std::fs::canonicalize(cad_dir),
            ) {
                (Ok(out_manifest), Ok(cad_root)) => {
                    out_manifest != cad_root.join("frames.json")
                }
                _ => Path::new(&res.frames_json_path) != cad_manifest.as_path(),
            };
            if write_cad_manifest {
                crate::batch_frames::write_json_atomic(&cad_manifest, &manifest).map_err(|e| {
                    CadError::runtime(format!(
                        "Failed writing CAD split-frames manifest '{}': {e}",
                        cad_manifest.display()
                    ))
                })?;
            }
            check_frame_cad_failures(&res.items, fmt, cad_dir)?;
        }
        check_split_render(&res)?;
        return Ok(RasterRenderOutput::SplitFrames(res));
    }
    let resolved_bbox = resolve_render_bbox_or_norm_coords(
        req.file,
        req.layout,
        req.auto_rotate,
        req.bbox,
        req.norm,
        false,
        req.shx_dir,
    )?;
    let (outcome, labels) = render_scene(&RenderSceneOpts {
        path: req.file,
        out_path: req.out,
        layout: req.layout,
        auto_rotate: req.auto_rotate,
        theme: req.theme,
        bbox_override: resolved_bbox,
        max_px: req.max_px,
        max_kb: req.max_kb,
        font_path: req.font,
        ctb_path: req.ctb,
        coord_grid: req.grid,
        revcloud_boxes: req.revclouds,
        shx_dir: req.shx_dir,
        layers: req.layers,
        labels_path: req.labels_json,
        allow_labels_overwrite: req.allow_labels_overwrite,
        renderer: req.renderer,
    })?;
    Ok(RasterRenderOutput::Image(outcome, labels))
}

/// Strongly-typed PDF render request shared by CLI (`render`/`pdf`) and MCP (`cad_render`/`cad_pdf`).
#[derive(Debug, Clone, Default)]
pub struct PdfRenderRequest<'a> {
    pub file: &'a str,
    pub out: &'a str,
    pub layout: &'a str,
    pub auto_rotate: bool,
    pub theme: &'a str,
    pub bbox: Option<(f64, f64, f64, f64)>,
    pub norm: Option<(f64, f64, f64, f64)>,
    pub full_norm_unbounded: bool,
    pub ctb: Option<&'a str>,
    pub grid: bool,
    pub font: Option<&'a str>,
    pub split_frames: bool,
    pub layers: Option<&'a [String]>,
    pub plot: bool,
    pub stb_layers: Option<&'a str>,
    pub shx_dir: Option<&'a str>,
}

pub enum PdfRenderOutput {
    SplitFrames(SplitFramesOutcome),
    Document(PdfExportOutcome),
}

impl<'a> PdfRenderRequest<'a> {
    pub fn validate(&self) -> Result<(), CadError> {
        if self.file.trim().is_empty() {
            return Err(CadError::invalid_args(
                "missing required string argument 'file'",
            ));
        }
        if self.out.trim().is_empty() {
            return Err(CadError::invalid_args(
                "missing required string argument 'out'",
            ));
        }
        if self.stb_layers.is_some() && !self.plot {
            return Err(CadError::invalid_args("stb_layers requires plot"));
        }
        error_classify::validate_theme_typed(self.theme)?;
        if self.split_frames {
            // Split-frame PDFs are drawn without `layers` (#1757).
            if self.layers.is_some_and(has_layer_filter) {
                return Err(layer_filter_not_applied("split_frames"));
            }
            validate_split_frame_pdf_crop(self.bbox.is_some() || self.norm.is_some())?;
            // Same route-time `-o` directory check as the CLI and raster split routes (#997).
            validate_split_frames_out_dir(self.out)?;
        } else if let Some((u0, v0, u1, v1)) = self.norm {
            error_classify::validate_norm4_typed(u0, v0, u1, v1)?;
        }
        Ok(())
    }
}

pub fn execute_pdf_render(req: &PdfRenderRequest<'_>) -> Result<PdfRenderOutput, CadError> {
    req.validate()?;
    if req.split_frames {
        let res = split_frames_export_with_shx_rs(
            req.file,
            req.out,
            req.layout,
            req.auto_rotate,
            req.theme,
            1200,
            150,
            true,
            req.ctb,
            req.font,
            req.grid,
            req.shx_dir,
        )?;
        check_split_render(&res)?;
        return Ok(PdfRenderOutput::SplitFrames(res));
    }
    let bb = resolve_render_bbox_or_norm_coords(
        req.file,
        req.layout,
        req.auto_rotate,
        req.bbox,
        req.norm,
        req.full_norm_unbounded,
        req.shx_dir,
    )?;
    let res = crate::pdf_export::export_pdf(&crate::pdf_export::PdfExportOpts {
        path: req.file,
        out_path: req.out,
        layout: req.layout,
        auto_rotate: req.auto_rotate,
        theme: req.theme,
        bbox_opt: bb,
        font_path: req.font,
        ctb_path: req.ctb,
        coord_grid: req.grid,
        layers: req.layers,
        physical: req.plot,
        stb_layers: req.stb_layers,
        shx_dir: req.shx_dir,
        lines_merge: false,
    })?;
    Ok(PdfRenderOutput::Document(res))
}

/// Strongly-typed SVG render request shared by CLI (`render`/`svg`) and MCP (`cad_render`/`cad_svg`).
#[derive(Debug, Clone, Default)]
pub struct SvgRenderRequest<'a> {
    pub file: &'a str,
    pub out: &'a str,
    pub layout: &'a str,
    pub auto_rotate: bool,
    pub theme: &'a str,
    pub bbox: Option<(f64, f64, f64, f64)>,
    pub norm: Option<(f64, f64, f64, f64)>,
    pub max_px: u32,
    pub ctb: Option<&'a str>,
    pub font: Option<&'a str>,
    pub shx_dir: Option<&'a str>,
    pub layers: Option<&'a [String]>,
}

impl<'a> SvgRenderRequest<'a> {
    pub fn validate(&self) -> Result<(), CadError> {
        if self.file.trim().is_empty() {
            return Err(CadError::invalid_args(
                "missing required string argument 'file'",
            ));
        }
        if self.out.trim().is_empty() {
            return Err(CadError::invalid_args(
                "missing required string argument 'out'",
            ));
        }
        error_classify::validate_theme_typed(self.theme)?;
        if let Some((u0, v0, u1, v1)) = self.norm {
            error_classify::validate_norm4_typed(u0, v0, u1, v1)?;
        }
        Ok(())
    }
}

pub fn execute_svg_render(req: &SvgRenderRequest<'_>) -> Result<SvgExportOutcome, CadError> {
    req.validate()?;
    let resolved_bbox = resolve_render_bbox_or_norm_coords(
        req.file,
        req.layout,
        req.auto_rotate,
        req.bbox,
        req.norm,
        false,
        req.shx_dir,
    )?;
    crate::svg_labels::export_svg(&crate::svg_labels::SvgExportOpts {
        path: req.file,
        out_svg_path: req.out,
        layout: req.layout,
        auto_rotate: req.auto_rotate,
        theme: req.theme,
        bbox_override: resolved_bbox,
        max_px: req.max_px,
        ctb_path: req.ctb,
        layers: req.layers,
        font_path: req.font,
        shx_dir: req.shx_dir,
    })
    .map_err(CadError::from)
}

/// Strongly-typed tile pyramid render request shared by CLI (`render --tiles`/`tile`) and MCP (`cad_render`/`cad_tile`).
#[derive(Debug, Clone)]
pub struct TileRenderRequest<'a> {
    pub file: &'a str,
    pub out: &'a str,
    pub layout: &'a str,
    pub auto_rotate: bool,
    pub theme: &'a str,
    pub min_zoom: u32,
    pub max_zoom: u32,
    pub tile_size: u32,
    pub format: &'a str,
    pub epsg: Option<u32>,
    pub gcps: &'a [GcpPoint],
    pub ctb: Option<&'a str>,
    pub font: Option<&'a str>,
    pub shx_dir: Option<&'a str>,
    pub layers: Option<&'a [String]>,
}

impl<'a> TileRenderRequest<'a> {
    pub fn validate(&self) -> Result<(), CadError> {
        if self.file.trim().is_empty() {
            return Err(CadError::invalid_args(
                "missing required string argument 'file'",
            ));
        }
        if self.out.trim().is_empty() {
            return Err(CadError::invalid_args(
                "missing required string argument 'out'",
            ));
        }
        error_classify::validate_theme_typed(self.theme)?;
        let low = self.format.trim().to_ascii_lowercase();
        if !matches!(low.as_str(), "png" | "jpg" | "jpeg" | "geojson") {
            return Err(CadError::unsupported_format_usage(format!(
                "'{}' (expected 'png', 'jpg', or 'geojson')",
                self.format
            )));
        }
        // #1777: --gcp fits into EPSG:3857 on its own; refuse a co-passed --epsg before reading the file.
        if let (Some(ep), false) = (self.epsg, self.gcps.is_empty()) {
            return Err(CadError::invalid_args(crate::tiles::gcp_epsg_conflict_message(ep)));
        }
        validate_output_dir_path(crate::batch_frames::TILES_OUT_LABEL, self.out)?;
        Ok(())
    }
}

pub fn execute_tile_render(req: &TileRenderRequest<'_>) -> Result<TilePyramidOutcome, CadError> {
    req.validate()?;
    generate_tiles_with_opts_and_layers_rs(
        req.file,
        req.out,
        req.layout,
        req.auto_rotate,
        req.theme,
        req.min_zoom,
        req.max_zoom,
        req.tile_size,
        req.format,
        req.epsg,
        req.font,
        req.ctb,
        req.shx_dir,
        req.gcps,
        req.layers,
    )
    .map_err(CadError::from)
}

// ---------------------------------------------------------------------------
// Query / MatchSymbol / Measure (Stats & Loops): shared validation & execution
// ---------------------------------------------------------------------------

const PROPERTIES_SCOPE: &str =
    "`include_properties` needs the rows of one layout; it cannot be combined with counts, `source`, `like_bbox`, layout `all` or a directory";

/// Shared query flag conflict contract enforced identically by CLI `query` and MCP `cad_query`.
#[derive(Debug, Clone, Copy, Default)]
pub struct QueryFlagSpec<'a> {
    pub has_source: bool,
    pub has_text: bool,
    pub has_like_bbox: bool,
    pub has_instances: bool,
    pub include_points: bool,
    pub include_blocks: bool,
    pub include_properties: bool,
    pub all_layouts: bool,
    pub has_block: bool,
    pub count_only: bool,
    pub group_by: Option<&'a str>,
    pub offset: usize,
    pub is_dir: bool,
    pub has_spatial_filter: bool,
    pub has_layer_filter: bool,
    pub has_type_filter: bool,
}

impl<'a> QueryFlagSpec<'a> {
    /// Validate mutually exclusive query flags and return the canonical `group_by` key if set.
    pub fn validate(&self) -> Result<Option<&'static str>, CadError> {
        let group = match self.group_by {
            Some(raw) => Some(canonical_query_group(raw).ok_or_else(|| {
                CadError::invalid_args(format!(
                    "invalid 'group_by' '{raw}' (expected 'layer', 'type', or 'block_name')"
                ))
            })?),
            None => None,
        };
        let aggregate = group.is_some() || self.count_only;
        if aggregate && (self.has_text || self.has_like_bbox || self.has_source || self.offset != 0)
        {
            return Err(CadError::invalid_args(
                "counts cannot combine with text, source, like_bbox or offset",
            ));
        }
        if self.has_like_bbox && (self.has_spatial_filter || self.has_type_filter) {
            return Err(CadError::invalid_args(
                "`like_bbox` cannot be combined with `bbox`, `norm`, or `type`",
            ));
        }
        if self.has_like_bbox && (self.has_text || self.has_instances || self.has_block) {
            return Err(CadError::invalid_args(
                "`like_bbox` cannot be combined with `text`, `instances`, or `block`",
            ));
        }
        if self.has_instances && self.has_text {
            return Err(CadError::invalid_args(
                "`instances` cannot be combined with `text`; omit `instances` to filter entities by both `block` and `text`",
            ));
        }
        // `include_points` only feeds expanded entity rows. Counts never read points, and an
        // INSERT instance row (`instances`, or `type: INSERT`, which `instance_mode` turns into
        // instance mode) already carries its insertion point.
        if self.include_points && aggregate {
            return Err(CadError::invalid_args(
                "`include_points` cannot be combined with `count_only` or `group_by`; counts carry no point data, so omit `include_points`",
            ));
        }
        if self.include_points && self.has_instances {
            return Err(CadError::invalid_args(
                "`include_points` does not apply to INSERT instance rows (`instances` or `type: INSERT`); each row already carries its insertion point as `x`/`y`, so omit `include_points`",
            ));
        }
        if self.include_blocks && (!self.has_instances || aggregate) {
            return Err(CadError::invalid_args(
                "`include_blocks` requires `instances` (without `count_only` or `group_by`)",
            ));
        }
        if self.include_properties
            && (aggregate || self.has_source || self.has_like_bbox || self.all_layouts || self.is_dir)
        {
            return Err(CadError::invalid_args(PROPERTIES_SCOPE));
        }
        if self.has_text
            && self.is_dir
            && (self.has_spatial_filter
                || self.has_block
                || self.has_layer_filter
                || self.has_type_filter)
        {
            return Err(CadError::invalid_args(
                "directory catalog text search does not accept `block`, `bbox`, `norm`, `layer`, or `type`",
            ));
        }
        Ok(group)
    }
}

/// Strongly-typed symbol matching request shared by CLI and MCP.
#[derive(Debug, Clone)]
pub struct MatchSymbolRequest<'a> {
    pub file: &'a str,
    pub sample_bbox: [f64; 4],
    pub layout: &'a str,
    pub auto_rotate: bool,
    pub min_score: f64,
    pub allow_scale: bool,
    pub allow_mirror: bool,
    pub layers: &'a [String],
    pub offset: usize,
    pub limit: usize,
}

impl<'a> MatchSymbolRequest<'a> {
    pub fn validate(&self) -> Result<(), CadError> {
        if self.file.trim().is_empty() {
            return Err(CadError::invalid_args(
                "missing required string argument 'file'",
            ));
        }
        let [x0, y0, x1, y1] = self.sample_bbox;
        error_classify::validate_region_bbox_typed((x0, y0, x1, y1))?;
        error_classify::validate_min_score_typed(self.min_score)?;
        Ok(())
    }
}

pub fn execute_match_symbol(req: &MatchSymbolRequest<'_>) -> Result<SymbolMatchPage, CadError> {
    req.validate()?;
    match_symbol_file_paged_rs(
        req.file,
        req.sample_bbox,
        req.layout,
        req.auto_rotate,
        req.min_score,
        req.allow_scale,
        req.allow_mirror,
        req.layers,
        req.offset,
        req.limit,
    )
    .map_err(CadError::from)
}

/// Shared measure flag conflict & numeric contract enforced identically by CLI `measure` and MCP `cad_measure`.
#[derive(Debug, Clone, Copy, Default)]
pub struct MeasureFlagSpec<'a> {
    pub layout: &'a str,
    pub only: Option<&'a str>,
    pub loops: bool,
    pub rooms: bool,
    pub symbols: bool,
    pub instances: bool,
    pub line_faces: bool,
    pub mixed_faces: bool,
    pub has_csv_dir: bool,
    pub has_xlsx: bool,
    pub has_gap_tol: bool,
    pub has_block: bool,
    pub has_source: bool,
    pub unit: Option<&'a str>,
    pub scale: Option<f64>,
    pub gap_tol: Option<f64>,
    pub min_area: Option<f64>,
}

impl<'a> MeasureFlagSpec<'a> {
    /// Validate measure options and return the canonical projection if set.
    pub fn validate(&self) -> Result<Option<&'static str>, CadError> {
        let only_canon = self.only.and_then(canonical_measure_only);
        let has_stats_export = self.has_csv_dir || self.has_xlsx;
        let full_stats = !self.loops && !self.instances && !self.rooms && !self.symbols;
        if self.only.is_some()
            && (only_canon.is_none()
                || self.loops
                || self.rooms
                || self.symbols
                || self.instances
                || self.line_faces
                || self.mixed_faces
                || has_stats_export
                || self.has_gap_tol
                || self.has_block
                || self.has_source
                || self.layout.eq_ignore_ascii_case("all"))
        {
            return Err(CadError::invalid_args(
                "only requires a single layout without other measurement modes",
            ));
        }
        if self.rooms
            && (self.loops
                || self.symbols
                || self.instances
                || self.line_faces
                || self.mixed_faces
                || has_stats_export
                || self.has_gap_tol
                || self.has_block
                || self.has_source
                || self.layout.eq_ignore_ascii_case("all"))
        {
            return Err(CadError::invalid_args(
                "rooms requires a single layout without other measurement modes",
            ));
        }
        if self.symbols
            && (self.loops
                || self.rooms
                || self.instances
                || self.line_faces
                || self.mixed_faces
                || has_stats_export
                || self.has_block
                || self.has_source
                || self.layout.eq_ignore_ascii_case("all"))
        {
            return Err(CadError::invalid_args(
                "symbols requires a single layout without other measurement modes",
            ));
        }
        // A route drops what it does not read, so an option it cannot honor changes the answer
        // silently: `instances` would be lost to loops, `block` to whole-drawing totals (#1725).
        if self.loops && self.instances {
            return Err(CadError::invalid_args(
                "loops and instances are separate measurement modes; choose one",
            ));
        }
        if self.has_block && !self.instances {
            return Err(CadError::invalid_args(
                "block filters instances only; add instances or drop block",
            ));
        }
        validate_stats_csv_mode(self.has_csv_dir, self.layout, full_stats)?;
        validate_stats_export_mode(self.has_xlsx, "XLSX export (--xlsx)", self.layout, full_stats)?;
        if (self.line_faces || self.mixed_faces)
            && (self.instances || self.layout.eq_ignore_ascii_case("all"))
        {
            return Err(CadError::invalid_args(
                "face reports require a single layout without instances",
            ));
        }
        if let Some(u) = self.unit {
            error_classify::validate_unit_typed(u)?;
        }
        error_classify::validate_scale_typed(self.scale)?;
        error_classify::validate_gap_tol_typed(self.gap_tol)?;
        error_classify::validate_finite_nonneg_typed("--min-area", self.min_area)?;
        Ok(only_canon)
    }
}

/// Strongly-typed request for `measure --rooms` / `cad_measure(rooms=true)`.
#[derive(Debug, Clone)]
pub struct MeasureRoomsRequest<'a> {
    pub file: &'a str,
    pub layout: &'a str,
    pub auto_rotate: bool,
    pub layers: &'a [String],
    pub bbox: Option<(f64, f64, f64, f64)>,
    pub include_vertices: bool,
    pub limit: usize,
    /// Unit given for this call; without one, the unit in the context of `pack` applies.
    pub unit: Option<&'a str>,
    /// Scale given for this call; without one, the scale in the context of `pack` applies.
    pub scale: Option<f64>,
    pub pack: &'a RulePack,
}

/// Execute semantic enclosed-room takeoff with automatic room-area and seat-capacity
/// schedule reconciliation, shared identically by CLI `measure --rooms` and MCP `cad_measure(rooms=true)`.
pub fn execute_measure_rooms(
    req: &MeasureRoomsRequest<'_>,
) -> Result<crate::response_envelope::MeasureRoomsBody, CadError> {
    crate::plugin_host::execute_measure_rooms(&crate::plugin_host::MeasureRoomsArgs {
        file: req.file,
        layout: req.layout,
        auto_rotate: req.auto_rotate,
        layers: req.layers,
        bbox: req.bbox,
        include_vertices: req.include_vertices,
        limit: req.limit,
        unit: req.unit,
        scale: req.scale,
        pack: req.pack,
    })
}

/// Strongly-typed request for `measure --symbols`.
#[derive(Debug, Clone)]
pub struct MeasureSymbolsRequest<'a> {
    pub file: &'a str,
    pub layout: &'a str,
    pub auto_rotate: bool,
    pub layers: &'a [String],
    pub bbox: Option<(f64, f64, f64, f64)>,
    pub limit: usize,
    /// Unit given for this call; without one, the unit in the context of `pack` applies.
    pub unit: Option<&'a str>,
    /// Scale given for this call; without one, the scale in the context of `pack` applies.
    pub scale: Option<f64>,
    pub pack: &'a RulePack,
}

/// Return the first page of exploded-symbol evidence.
pub fn execute_measure_symbols(
    req: &MeasureSymbolsRequest<'_>,
) -> Result<crate::response_envelope::MeasureSymbolsBody, CadError> {
    execute_measure_symbols_at(req, 0)
}

fn execute_measure_symbols_at(
    req: &MeasureSymbolsRequest<'_>,
    offset: usize,
) -> Result<crate::response_envelope::MeasureSymbolsBody, CadError> {
    let units = rule_pack_ctx::MeasureUnits::with_context(req.unit, req.scale, &req.pack.context)?;
    let cached = load_cad_doc_cached(req.file)?;
    let layer_states = crate::build_layer_states(&cached.doc);
    let (active_layout, _, _) =
        resolve_measure_layout_with_reason(&cached.doc, req.layout, &layer_states)?;
    let scene = crate::scene_ir::load_or_build_scene_with_rotate(
        req.file,
        &active_layout,
        req.auto_rotate,
    )
    .map_err(CadError::runtime)?;
    let inspect = crate::inspect_impl(req.file, &active_layout, req.auto_rotate).ok();
    let (native_tables, grid_tables) = match inspect.as_ref() {
        Some(ins) => (ins.native_tables.as_slice(), ins.grid_tables.as_slice()),
        None => (&[][..], &[][..]),
    };

    let mut rep = crate::symbol_takeoff::extract_exploded_symbols_from_scene(
        &scene,
        native_tables,
        grid_tables,
        req.layers,
        req.bbox,
        crate::symbol_takeoff::SymbolTakeoffContext { pack: Some(req.pack), units },
    )
    .map_err(CadError::runtime)?;

    let next_offset = measure::retain_symbol_page(&mut rep, offset, req.limit);
    let mut degraded_reasons = rep.degradation.degraded_reasons.clone();
    // An all-pages cache entry serves this sheet too; report the sheet's own scale evidence.
    crate::dimensions_scale::append_pdf_degraded_reasons(
        &mut degraded_reasons,
        &cached.probe.for_layout(&active_layout),
    );
    let degraded = rep.degradation.degraded || !degraded_reasons.is_empty();
    let degraded_hints =
        crate::response_envelope::degraded_hints_from_strings(&degraded_reasons);

    Ok(crate::response_envelope::MeasureSymbolsBody {
        active_layout: rep.active_layout,
        total: rep.total_symbol_groups,
        returned: rep.symbols.len(),
        returned_field_instances: rep.symbols.iter().map(|group| group.instances.len()).sum(),
        truncated: next_offset.is_some(),
        next_offset,
        legend_tables_found: rep.legend_tables_found,
        legend_templates_count: rep.legend_templates_count,
        unlabeled_clusters_count: rep.unlabeled_clusters_count,
        total_symbol_groups: rep.total_symbol_groups,
        total_field_instances: rep.total_field_instances,
        total_legend_excluded: rep.total_legend_excluded,
        symbols: rep.symbols,
        calibrated_m_per_unit: crate::measure_search::drawing_calibrated_m_per_unit(
            (!rep.unit_inferred).then_some(rep.unit_to_mm / 1000.0),
            &rep.scale_source,
        ),
        degraded,
        degraded_reasons,
        degraded_hints,
    })
}

/// Strongly-typed full-statistics request (eliminates `too_many_arguments` in CLI `execute_stats_cmd`).
#[derive(Debug, Clone)]
pub struct StatsRequest<'a> {
    pub file: &'a str,
    pub layout: &'a str,
    pub auto_rotate: bool,
    pub layer_csv: Option<&'a str>,
    pub bbox: Option<(f64, f64, f64, f64)>,
    pub unit: Option<&'a str>,
    pub scale: Option<f64>,
    pub csv_dir: Option<&'a str>,
    pub xlsx: Option<&'a str>,
    pub include_nonplot_layers: bool,
    pub gap_tol: Option<f64>,
    pub include_occluded: bool,
    pub skip_closed_loops: bool,
}

impl<'a> StatsRequest<'a> {
    pub fn validate(&self) -> Result<(), CadError> {
        if self.file.trim().is_empty() {
            return Err(CadError::invalid_args(
                "missing required string argument 'file'",
            ));
        }
        validate_stats_csv_mode(self.csv_dir.is_some(), self.layout, true)?;
        validate_stats_export_mode(self.xlsx.is_some(), "XLSX export (--xlsx)", self.layout, true)?;
        if let Some(u) = self.unit {
            error_classify::validate_unit_typed(u)?;
        }
        error_classify::validate_scale_typed(self.scale)?;
        error_classify::validate_gap_tol_typed(self.gap_tol)?;
        if let Some(bb) = self.bbox {
            error_classify::validate_region_bbox_typed(bb)?;
        }
        Ok(())
    }
}

pub fn execute_stats(req: &StatsRequest<'_>) -> Result<StatsOutput, CadError> {
    execute_stats_annotated(req, |_| {})
}

/// Like [`execute_stats`], but `annotate` runs before CSV/XLSX export so exported
/// status and provenance match the returned result.
pub fn execute_stats_annotated(
    req: &StatsRequest<'_>,
    annotate: impl FnOnce(&mut StatsOutput),
) -> Result<StatsOutput, CadError> {
    req.validate()?;
    let mut res = crate::measure_search::stats_impl_with_opts(
        req.file,
        req.layout,
        &crate::measure_search::MeasureStatsOpts {
            auto_rotate: req.auto_rotate,
            layer_filter: req.layer_csv,
            region_bbox: req.bbox,
            unit_arg: req.unit,
            scale_arg: req.scale,
            include_nonplot_layers: req.include_nonplot_layers,
            gap_tol: req.gap_tol,
            include_occluded: req.include_occluded,
            skip_closed_loops: req.skip_closed_loops,
        },
    )?;
    annotate(&mut res);
    if let Some(dir) = req.csv_dir {
        crate::batch_frames::write_stats_csv(Path::new(dir), &res)?;
    }
    if let Some(xlsx_path) = req.xlsx {
        crate::xlsx_export::write_measure_stats_xlsx(Path::new(xlsx_path), &res, req.file)?;
    }
    Ok(res)
}

/// Strongly-typed closed-loops request (eliminates `too_many_arguments` in CLI `execute_loops_cmd`).
#[derive(Debug, Clone)]
pub struct LoopsRequest<'a> {
    pub file: &'a str,
    pub layout: &'a str,
    pub auto_rotate: bool,
    pub layers: &'a [String],
    pub bbox: Option<[f64; 4]>,
    pub min_area: f64,
    pub include_vertices: bool,
    pub limit: usize,
    pub unit: Option<&'a str>,
    pub scale: Option<f64>,
    pub include_nonplot_layers: bool,
    pub gap_tol: Option<f64>,
    pub include_occluded: bool,
}

impl<'a> LoopsRequest<'a> {
    pub fn validate(&self) -> Result<(), CadError> {
        if self.file.trim().is_empty() {
            return Err(CadError::invalid_args(
                "missing required string argument 'file'",
            ));
        }
        error_classify::validate_finite_nonneg_typed("--min-area", Some(self.min_area))?;
        if let Some(u) = self.unit {
            error_classify::validate_unit_typed(u)?;
        }
        error_classify::validate_scale_typed(self.scale)?;
        error_classify::validate_gap_tol_typed(self.gap_tol)?;
        if let Some([x0, y0, x1, y1]) = self.bbox {
            error_classify::validate_region_bbox_typed((x0, y0, x1, y1))?;
        }
        Ok(())
    }
}

pub fn execute_loops(req: &LoopsRequest<'_>) -> Result<ClosedLoopsResult, CadError> {
    req.validate()?;
    extract_closed_loops_rs_with_all_opts(
        req.file,
        req.layout,
        req.auto_rotate,
        req.layers,
        req.bbox,
        req.min_area,
        req.include_vertices,
        req.limit,
        req.unit,
        req.scale,
        req.include_nonplot_layers,
        req.gap_tol,
        req.include_occluded,
    )
    .map_err(CadError::from)
}

// ---------------------------------------------------------------------------
// Write Verbs (Diff / Annotate)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct DiffRequest<'a> {
    pub file_a: &'a str,
    pub file_b: &'a str,
    pub layout: &'a str,
    pub auto_rotate: bool,
    pub tol: Option<f64>,
    pub auto_align: bool,
    pub with_axes: bool,
    pub out: Option<&'a str>,
    pub pdf: Option<&'a str>,
    pub jpg: Option<&'a str>,
    pub theme: &'a str,
    pub ctx: ContextOpts<'a>,
}

/// The response `doc_id` is file_b's identity, recorded in the request slot by the diff
/// itself; file_a's identity is not reported.
pub fn execute_diff(req: DiffRequest<'_>) -> Result<(DiffOutcome, Value), CadError> {
    crate::with_request_layout_snapshot(req.file_b, req.layout, || {
        let target = Path::new(req.file_b);
        let (source_file, pack) =
            rule_pack_ctx::resolve_rule_pack_readonly(target, req.ctx.context)?;
        let out_is_pdf = req
            .out
            .and_then(|p| Path::new(p).extension().and_then(|e| e.to_str()))
            .map(|e| e.eq_ignore_ascii_case("pdf"))
            .unwrap_or(false);
        let eff_pdf = req.pdf.or_else(|| if out_is_pdf { req.out } else { None });
        let eff_jpg = req.jpg.or_else(|| if !out_is_pdf { req.out } else { None });
        let res = diff_impl_opts_with_theme(
            req.file_a,
            req.file_b,
            req.layout,
            req.auto_rotate,
            req.tol,
            eff_pdf,
            eff_jpg,
            req.auto_align,
            req.theme,
        )?;
        let envelope = finalize_command_context_envelope(
            target,
            source_file.as_deref(),
            &pack,
            req.ctx.save_context,
            Some(VerbKind::Diff),
        )?;
        let doc_id = crate::request_doc_id(req.file_b);
        let val = if req.with_axes {
            let mut v = serde_json::to_value(&res)
                .map_err(|e| CadError::runtime(format!("Failed serializing diff result: {e}")))?;
            attach_axis_locations_to_json_with_pack(
                &mut v,
                req.file_b,
                &res.target_layout,
                req.auto_rotate,
                Some(&pack),
            )?;
            serde_json::to_value(&TypedAgentEnvelope::with_doc_id(
                &v,
                doc_id.as_deref(),
                &envelope,
            ))
            .map_err(|e| CadError::runtime(format!("Failed serializing diff envelope: {e}")))?
        } else {
            serde_json::to_value(&TypedAgentEnvelope::with_doc_id(
                &res,
                doc_id.as_deref(),
                &envelope,
            ))
            .map_err(|e| CadError::runtime(format!("Failed serializing diff result: {e}")))?
        };
        Ok((res, val))
    })
}

#[derive(Debug, Clone)]
pub struct AnnotateRequest<'a> {
    pub file: &'a str,
    pub out: &'a str,
    pub notes: &'a [ReviewAnnotation],
    pub include_audit: bool,
    pub layer: Option<&'a str>,
    pub layout: &'a str,
    pub auto_rotate: bool,
    pub allow_lossy_dwg: bool,
    pub strict_lossless: bool,
    pub overlay: bool,
    pub ctx: ContextOpts<'a>,
}

pub fn execute_annotate(
    req: AnnotateRequest<'_>,
) -> Result<(AnnotateReviewOutcome, Value), CadError> {
    execute_annotate_with_status(req).0
}

/// [`execute_annotate`] that also reports whether the annotated drawing was published:
/// a failure after publication (such as saving the context) still wrote the output.
/// A successful result ends with `"executed": true`.
pub fn execute_annotate_with_status(
    req: AnnotateRequest<'_>,
) -> (Result<(AnnotateReviewOutcome, Value), CadError>, bool) {
    let mut published = false;
    let result = (|| -> Result<(AnnotateReviewOutcome, Value), CadError> {
        let target = Path::new(req.file);
        let (source_file, pack) =
            rule_pack_ctx::resolve_rule_pack_readonly(target, req.ctx.context)?;
        let res = annotate_review_dxf_typed(
            req.file,
            req.out,
            req.notes,
            &AnnotateReviewOpts {
                include_audit_anomalies: req.include_audit,
                layer_name: req.layer,
                layout: req.layout,
                auto_rotate: req.auto_rotate,
                allow_lossy_dwg: req.allow_lossy_dwg,
                strict_lossless: req.strict_lossless,
                overlay: req.overlay,
            },
        )?;
        published = true;
        let envelope = finalize_command_context_envelope(
            target,
            source_file.as_deref(),
            &pack,
            req.ctx.save_context,
            Some(VerbKind::Annotate),
        )?;
        let val = serde_json::to_value(&TypedAgentEnvelope::append_only(
            &res,
            Chain2 {
                a: &envelope,
                b: ExecutedFlag { executed: true },
            },
        ))
        .map_err(|e| CadError::runtime(format!("Failed serializing annotate result: {e}")))?;
        Ok((res, val))
    })();
    (result, published)
}

/// Shared multi-layout measure aggregator used by both CLI (`measure --layout all`) and MCP
/// (`cad_measure` / `cad_loops` with `layout="all"`) so neither sums incompatible ModelSpace
/// world coordinates with PaperSpace sheet coordinates (#6.24) nor fabricates
/// `total_linear_length: 0.0` in `--loops` mode (#6.23).
#[derive(Debug, Clone)]
pub struct MultiLayoutMeasureAggregator {
    pub is_loops_mode: bool,
    pub layout_count: usize,
    pub has_model: bool,
    pub has_paper: bool,
    pub net_area_acc: Option<f64>,
    pub linear_length_acc: f64,
    /// Some layout set the saved project unit aside for its own calibration.
    pub context_conflict: bool,
    /// Every measured layout converted with the saved project unit.
    pub layouts_used_context: bool,
    /// Metres per CAD unit each measured layout resolved from drawing evidence
    /// ([`crate::measure_search::drawing_calibrated_m_per_unit`]); PaperSpace layouts report none.
    pub calibrated_scales: Vec<f64>,
}

pub struct LayoutMeasureRequest<'a> {
    pub file: &'a str,
    pub auto_rotate: bool,
    pub layers: &'a [String],
    pub layer_csv: Option<&'a str>,
    pub min_area: f64,
    pub include_vertices: bool,
    pub limit: usize,
    pub unit: Option<&'a str>,
    pub scale: Option<f64>,
    pub include_nonplot_layers: bool,
    pub gap_tol: Option<f64>,
    pub include_occluded: bool,
    pub unit_from_context: bool,
    /// `scale` is the one saved in the drawing context, not one the caller gave.
    pub scale_from_context: bool,
    pub skip_closed_loops: bool,
}

impl<'a> LayoutMeasureRequest<'a> {
    fn decide_unit(
        &self,
        layout: &str,
        bbox: Option<(f64, f64, f64, f64)>,
        lengths_only: bool,
    ) -> Result<unit_prior::UnitDecision<'a>, CadError> {
        unit_prior::UnitScope {
            file: self.file,
            layout,
            auto_rotate: self.auto_rotate,
            bounds: bbox.map(Into::into),
            include_occluded: self.include_occluded,
        }.decide(
            self.unit,
            self.unit_from_context,
            unit_prior::ScalePrior { value: self.scale, from_context: self.scale_from_context },
            lengths_only,
        )
    }
}

#[derive(Serialize)]
#[serde(untagged)]
enum LayoutMeasurement {
    Loops(ClosedLoopsResult),
    Stats(StatsOutput),
}

impl MultiLayoutMeasureAggregator {
    pub fn measure_layout(
        &mut self,
        req: &LayoutMeasureRequest<'_>,
        layout: &str,
        bbox: Option<(f64, f64, f64, f64)>,
    ) -> Result<impl Serialize + use<>, CadError> {
        let decision = req.decide_unit(layout, bbox, false)?;
        // Every transport builds its summary from these, so a per-layout conflict
        // can never be hidden behind a summary that claims the saved unit.
        self.context_conflict |= decision.conflicts();
        self.layouts_used_context &= decision.from_context;
        let result = if self.is_loops_mode {
            let mut res = extract_closed_loops_rs_with_all_opts(
                req.file, layout, req.auto_rotate, req.layers,
                bbox.map(|(x0, y0, x1, y1)| [x0, y0, x1, y1]),
                req.min_area, req.include_vertices, req.limit, decision.unit, decision.scale,
                req.include_nonplot_layers, req.gap_tol, req.include_occluded,
            )?;
            decision.report(&mut res.degraded, &mut res.degraded_reasons);
            apply_measure_context_verified_to_loops(&mut res, req.unit_from_context);
            self.push_space(res.paper.is_none(), res.total_net_area, None);
            self.push_calibration(crate::measure_search::drawing_calibrated_m_per_unit(
                res.meters_per_scaled_unit,
                &res.scale_source,
            ));
            LayoutMeasurement::Loops(res)
        } else {
            let mut res = stats_impl_with_all_opts(
                req.file, layout, req.auto_rotate, req.layer_csv, bbox, decision.unit, decision.scale,
                req.include_nonplot_layers, req.gap_tol, req.include_occluded,
            )?;
            decision.report(&mut res.degraded, &mut res.degraded_reasons);
            apply_measure_context_verified_to_stats(&mut res, req.unit_from_context);
            self.push_space(res.paper.is_none(), res.total_net_area, Some(res.total_linear_length));
            self.push_calibration(res.calibrated_m_per_unit());
            LayoutMeasurement::Stats(res)
        };
        Ok(TypedAgentEnvelope::hints_only(result, crate::response_envelope::EmptyExtra))
    }
    pub fn new(is_loops_mode: bool) -> Self {
        Self {
            is_loops_mode,
            layout_count: 0,
            has_model: false,
            has_paper: false,
            net_area_acc: Some(0.0),
            linear_length_acc: 0.0,
            context_conflict: false,
            layouts_used_context: true,
            calibrated_scales: Vec::new(),
        }
    }

    fn push_calibration(&mut self, m_per_unit: Option<f64>) {
        self.calibrated_scales.extend(m_per_unit);
    }

    /// The one scale every calibrated layout agrees on, for the drawing-wide `base_unit`
    /// question of `--layout all`. Layouts that disagree leave the base unit open (None), as
    /// does a set with no calibrated layout at all.
    pub fn calibrated_m_per_unit(&self) -> Option<f64> {
        let (&first, rest) = self.calibrated_scales.split_first()?;
        let key = crate::round_sig12(first);
        rest.iter().all(|&m| crate::round_sig12(m) == key).then_some(first)
    }

    /// Compatibility entry point for callers with canonical space labels only.
    pub fn push_layout(
        &mut self,
        layout_name: &str,
        net_area: Option<f64>,
        linear_length: Option<f64>,
    ) {
        self.push_space(layout_name.eq_ignore_ascii_case("Model"), net_area, linear_length);
    }

    fn push_space(
        &mut self,
        is_model: bool,
        net_area: Option<f64>,
        linear_length: Option<f64>,
    ) {
        self.layout_count += 1;
        if is_model {
            self.has_model = true;
        } else {
            self.has_paper = true;
        }
        self.net_area_acc = match (self.net_area_acc, net_area) {
            (Some(acc), Some(v)) => Some(acc + v),
            _ => None,
        };
        if let Some(len) = linear_length {
            self.linear_length_acc += len;
        }
    }

    pub fn mixed_coordinate_systems(&self) -> bool {
        self.has_model && self.has_paper
    }

    pub fn resolved_net_area(&self) -> (Option<f64>, Option<&'static str>) {
        if self.mixed_coordinate_systems() {
            (None, Some("mixed_layout_coordinate_systems"))
        } else {
            (self.net_area_acc.map(crate::round_sig12), None)
        }
    }

    pub fn resolved_linear_length(&self) -> (Option<f64>, Option<&'static str>) {
        if self.is_loops_mode {
            (None, Some("not_computed_in_loops_mode"))
        } else if self.mixed_coordinate_systems() {
            (None, Some("mixed_layout_coordinate_systems"))
        } else {
            (Some(crate::round_sig12(self.linear_length_acc)), None)
        }
    }

    pub fn into_body<L: Serialize>(self, layouts_data: Vec<L>) -> MultiLayoutMeasureBody<L> {
        let (total_net_area, total_net_area_unavailable_reason) = self.resolved_net_area();
        let (total_linear_length, total_linear_length_unavailable_reason) =
            self.resolved_linear_length();
        let degraded_reasons: Vec<Value> = self
            .context_conflict
            .then(|| Value::from(crate::scene_ir::UNIT_CONTEXT_CONFLICT))
            .into_iter()
            .collect();
        MultiLayoutMeasureBody {
            multi_layout: true,
            active_layout: "all",
            layout_count: self.layout_count,
            total_net_area,
            total_linear_length,
            layouts_data,
            total_net_area_unavailable_reason,
            total_linear_length_unavailable_reason,
            degraded_hints: crate::agent_hints::degraded_hints(&degraded_reasons),
            degraded_reasons,
            units_source: None,
            native: None,
        }
    }

    pub fn into_json(self, layouts_data: Vec<Value>) -> Value {
        serde_json::to_value(ResponseEnvelope::new(None, self.into_body(layouts_data)))
            .unwrap_or_else(|_| json!({}))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error_classify::CadErrorCode;

    #[test]
    fn layout_all_feeds_base_unit_only_the_scale_every_calibrated_layout_agrees_on() {
        let calibrated = |scales: &[Option<f64>]| {
            let mut agg = MultiLayoutMeasureAggregator::new(false);
            for &m in scales {
                agg.push_calibration(m);
            }
            agg.calibrated_m_per_unit()
        };
        assert_eq!(calibrated(&[]), None);
        // PaperSpace layouts resolve no scale and do not veto the ModelSpace calibration.
        assert_eq!(calibrated(&[Some(0.01), None, None]), Some(0.01));
        assert_eq!(calibrated(&[None, Some(0.01), Some(0.01)]), Some(0.01));
        // Same scale up to 12 significant digits still agrees; a real difference leaves it open.
        assert_eq!(calibrated(&[Some(0.01), Some(0.010_000_000_000_001)]), Some(0.01));
        assert_eq!(calibrated(&[Some(0.01), Some(0.001)]), None);
        assert_eq!(calibrated(&[None, None]), None);
    }

    #[test]
    fn only_drawing_evidence_calibrates_the_base_unit() {
        use crate::measure_search::drawing_calibrated_m_per_unit as cal;
        assert_eq!(cal(Some(0.01), "dimlfac×area_label_corroborated"), Some(0.01));
        assert_eq!(cal(Some(0.001), "insunits"), Some(0.001));
        assert_eq!(cal(Some(0.001), "explicit_override"), None);
        for bad in [None, Some(0.0), Some(-0.0), Some(-1e-12), Some(f64::NAN), Some(f64::INFINITY)] {
            assert_eq!(cal(bad, "dimlfac×area_label_corroborated"), None, "{bad:?}");
        }
    }

    fn sample_inspect_req<'a>() -> InspectRequest<'a> {
        InspectRequest {
            file: "plan.dxf",
            layout: "auto",
            auto_rotate: true,
            fields: None,
            full: false,
            include_entities: false,
            include_occluded: false,
            max_texts: DEFAULT_INSPECT_MAX_TEXTS,
            budget_tokens: None,
            sheet_set: None,
            out: None,
            recursive: true,
            max_files: None,
            preview: None,
            max_kb: None,
            ctx: ContextOpts::default(),
        }
    }

    fn sample_render_req<'a>() -> RenderRequest<'a> {
        RenderRequest {
            file: "plan.dxf",
            out: "out.jpg",
            layout: "auto",
            auto_rotate: true,
            theme: "color",
            bbox: None,
            norm: None,
            layers: &[],
            max_px: DEFAULT_RENDER_MAX_PX,
            max_kb: None,
            ctb: None,
            grid: false,
            font: None,
            shx_dir: None,
            labels_json: None,
            overwrite: false,
            plot: false,
            stb_layers: None,
            source: None,
            preview: false,
            close_gaps: None,
            split_frames: false,
            export_cad_dir: None,
            cad_format: "dwg",
            tiles: false,
            min_zoom: DEFAULT_TILE_MIN_ZOOM,
            max_zoom: DEFAULT_TILE_MAX_ZOOM,
            tile_size: DEFAULT_TILE_SIZE,
            format: None,
            epsg: None,
            renderer: RenderBackend::TinySkia,
            ctx: ContextOpts::default(),
        }
    }

    #[test]
    fn inspect_request_validation_and_targets() {
        let mut req = sample_inspect_req();
        assert!(req.validate().is_ok());
        assert_eq!(req.target_kind(), InspectTarget::FileSingleLayout);

        req.layout = "ALL";
        assert_eq!(req.target_kind(), InspectTarget::FileAllLayouts);

        req.file = "project.dst";
        assert_eq!(req.target_kind(), InspectTarget::SheetSetDst);

        req.file = "   ";
        let err = req.validate().unwrap_err();
        assert_eq!(err.code(), CadErrorCode::InvalidArgs);

        let mut bad_layout = sample_inspect_req();
        bad_layout.layout = "";
        assert!(bad_layout.validate().is_err());

        let mut bad_preview = sample_inspect_req();
        bad_preview.preview = Some(InspectPreviewOpts {
            out: "prev.jpg",
            theme: "neon-rainbow",
            ctb: None,
            grid: false,
            max_px: 980,
        });
        let err = bad_preview.validate().unwrap_err();
        assert_eq!(err.code(), CadErrorCode::InvalidArgs);
    }

    #[test]
    fn inspect_max_kb_is_kept_only_for_a_jpeg_preview() {
        let preview = |out| InspectPreviewOpts {
            out,
            theme: "color",
            ctb: None,
            grid: false,
            max_px: 980,
        };
        // Refused: no preview at all, or a PNG preview in any extension case. `max_kb: 0` is an
        // explicit value too, so it is refused rather than read as "unset".
        for (p, kb) in [(None, 50), (None, 0), (Some("a.png"), 50), (Some("a.PNG"), 98), (Some("dir/a.Png"), 0)] {
            let req = InspectRequest {
                preview: p.map(preview),
                max_kb: Some(kb),
                ..sample_inspect_req()
            };
            let err = req.validate().expect_err("max_kb is unused");
            assert_eq!(err.code(), CadErrorCode::InvalidArgs);
            assert!(String::from(err).contains("max_kb only applies to JPEG"), "{p:?}");
            // Leaving it unset keeps every one of these requests valid.
            assert!(InspectRequest { max_kb: None, ..req }.validate().is_ok(), "{p:?}");
        }
        // Kept: JPEG previews (`.jpg`, `.jpeg`, no extension) read it, down to `max_kb: 0`.
        for p in ["a.jpg", "a.JPEG", "a"] {
            for kb in [0, 1, usize::MAX] {
                let req = InspectRequest {
                    preview: Some(preview(p)),
                    max_kb: Some(kb),
                    ..sample_inspect_req()
                };
                assert!(req.validate().is_ok(), "{p} {kb}");
                assert_eq!(req.preview_max_kb(), kb);
            }
        }
        assert_eq!(sample_inspect_req().preview_max_kb(), DEFAULT_INSPECT_PREVIEW_MAX_KB);
    }

    #[test]
    fn inspect_preview_and_max_kb_are_refused_where_no_preview_is_written() {
        let jpg = InspectPreviewOpts {
            out: "a.jpg",
            theme: "color",
            ctb: None,
            grid: false,
            max_px: 980,
        };
        let dir = std::env::temp_dir();
        let dir = dir.to_str().expect("utf-8 temp dir");
        // `.dst` is matched case-insensitively by extension; the directory must exist.
        for (file, mode) in [("set.dst", ".dst sheet set"), ("SET.DST", ".dst sheet set"), (dir, "directory")] {
            for layout in ["auto", "all"] {
                for (preview, max_kb, needle) in [
                    (Some(jpg), Some(50), "--preview only applies to a single drawing"),
                    (Some(jpg), Some(0), "--preview only applies to a single drawing"),
                    (Some(jpg), None, "--preview only applies to a single drawing"),
                    (None, Some(50), "max_kb only applies to JPEG"),
                ] {
                    let req = InspectRequest { file, layout, preview, max_kb, ..sample_inspect_req() };
                    let err = req.validate().expect_err("nothing reads it");
                    assert_eq!(err.code(), CadErrorCode::InvalidArgs);
                    let msg = String::from(err);
                    assert!(msg.contains(needle) && msg.contains(mode), "{file} {layout}: {msg}");
                }
                let plain = InspectRequest { file, layout, ..sample_inspect_req() };
                assert!(plain.validate().is_ok(), "{file} {layout}");
            }
        }
        // A single drawing keeps both, including `--layout all`.
        for layout in ["auto", "all"] {
            let req = InspectRequest { layout, preview: Some(jpg), max_kb: Some(50), ..sample_inspect_req() };
            assert!(req.validate().is_ok(), "{layout}");
        }
    }

    #[test]
    fn pdf_import_page_parses_auto_and_positive_pages_only() {
        let ok = |layout: &str| PdfImportPage::parse(layout).unwrap();
        assert_eq!(ok("auto"), PdfImportPage { page: 1, auto: true });
        assert_eq!(ok(" AUTO "), PdfImportPage { page: 1, auto: true });
        for (layout, page) in [
            ("Page 1", 1),
            ("Page 2", 2),
            ("page 2", 2),
            ("PAGE_12", 12),
            ("page-3", 3),
            ("Page2", 2),
            ("2", 2),
            (" 7 ", 7),
        ] {
            assert_eq!(ok(layout), PdfImportPage { page, auto: false }, "{layout}");
        }
        assert_eq!(ok("auto").selection(), "auto");
        assert_eq!(ok("Page 2").selection(), "explicit");
        for layout in [
            "Page 0", "0", "Page X", "Page", "page ", "all", "ALL", "*", "Model", "Layout1",
            "-1", "+2", "Page -2", "2.0", "2 3", "Pages 2", "99999999999999999999999",
        ] {
            let err = PdfImportPage::parse(layout).unwrap_err();
            assert_eq!(err.code(), CadErrorCode::InvalidArgs, "{layout}");
        }
        assert!(PdfImportPage::parse("all")
            .unwrap_err()
            .to_string()
            .contains("one page per drawing"));
    }

    #[test]
    fn pdf_to_cad_render_rejects_and_points_to_import_pdf() {
        assert!(is_pdf_to_cad("in.PDF", "out.dwg"));
        assert!(is_pdf_to_cad("dir/in.pdf", "out.DXF"));
        assert!(!is_pdf_to_cad("in.pdf", "out.pdf"));
        assert!(!is_pdf_to_cad("in.pdf", "out.png"));
        assert!(!is_pdf_to_cad("in.dwg", "out.dxf"));
        assert!(!is_pdf_to_cad("in.pdf.bak", "out.dwg"));

        let mut req = sample_render_req();
        req.file = "pages.pdf";
        for out in ["result.dwg", "result.dxf"] {
            req.out = out;
            let err = req.validate_and_route().unwrap_err();
            assert_eq!(err.code(), CadErrorCode::InvalidArgs);
            assert!(err.to_string().contains("import-pdf"), "{err}");
        }

        // Control: an invalid norm still keeps its own typed error ahead of routing,
        // and raster rendering of the same PDF stays valid.
        let mut region = sample_render_req();
        region.file = "pages.pdf";
        region.out = "result.dwg";
        region.norm = Some((1.5, 0.0, 0.2, 0.2));
        assert_eq!(region.validate_and_route().unwrap_err().code(), CadErrorCode::InvalidBBox);

        let layers = ["A-WALL".to_owned()];
        let mut opts = sample_render_req();
        opts.file = "pages.pdf";
        opts.out = "page.png";
        opts.layers = &layers[..];
        opts.grid = true;
        opts.format = Some("png");
        assert_eq!(opts.validate_and_route().unwrap(), RenderRoute::Raster);
    }

    #[test]
    fn render_request_routing_and_fail_closed_boundaries() {
        let mut req = sample_render_req();
        assert_eq!(req.validate_and_route().unwrap(), RenderRoute::Raster);

        req.out = "sheet.pdf";
        assert_eq!(req.validate_and_route().unwrap(), RenderRoute::Pdf);

        req.out = "sheet.svg";
        assert_eq!(req.validate_and_route().unwrap(), RenderRoute::Svg);

        req.out = "model.glb";
        assert!(req.validate_and_route().is_err());

        // Format rejected for non-raster extensions
        req.out = "sheet.pdf";
        req.format = Some("png");
        let err = req.validate_and_route().unwrap_err();
        assert_eq!(err.code(), CadErrorCode::InvalidArgs);

        // Plot rules
        let mut plot_bad = sample_render_req();
        plot_bad.stb_layers = Some("{\"0\":\"Normal\"}");
        let err = plot_bad.validate_and_route().unwrap_err();
        assert_eq!(err.code(), CadErrorCode::InvalidArgs);
        assert!(err.to_string().contains("stb_layers requires plot"));

        plot_bad.plot = true;
        plot_bad.out = "out.png";
        assert!(plot_bad.validate_and_route().is_err());

        plot_bad.out = "out.pdf";
        assert_eq!(plot_bad.validate_and_route().unwrap(), RenderRoute::Pdf);

        // Split-frames rules
        let mut sf = sample_render_req();
        sf.split_frames = true;
        sf.out = "bad.pdf";
        let err = sf.validate_and_route().unwrap_err();
        assert_eq!(err.code(), CadErrorCode::InvalidArgs);
        let err_str = err.to_string();
        assert!(err_str.contains("InvalidArgs") && err_str.contains("--format pdf"));

        sf.out = "./frames_dir";
        sf.format = Some("pdf");
        assert_eq!(
            sf.validate_and_route().unwrap(),
            RenderRoute::SplitFrames {
                format: SplitFramesFormat::Pdf
            }
        );
        // Split-frames PDF rejects bbox/norm crop
        sf.bbox = Some((0.0, 0.0, 10.0, 10.0));
        assert!(sf.validate_and_route().is_err());

        sf.bbox = None;
        sf.format = Some("png");
        assert_eq!(
            sf.validate_and_route().unwrap(),
            RenderRoute::SplitFrames {
                format: SplitFramesFormat::Png
            }
        );

        sf.format = Some("webp");
        let err = sf.validate_and_route().unwrap_err();
        assert_eq!(err.code(), CadErrorCode::InvalidArgs);
        assert!(err.to_string().starts_with("InvalidFormat:"));

        // Tiles format rejection
        let mut tile = sample_render_req();
        tile.tiles = true;
        tile.out = "./tiles";
        tile.format = Some("webp");
        let err = tile.validate_and_route().unwrap_err();
        assert_eq!(err.code(), CadErrorCode::UnsupportedFormat);
        assert_eq!(err.classify().exit_code, 2);

        // Export CAD format rejection
        let mut cad = sample_render_req();
        cad.export_cad_dir = Some("./sheets");
        cad.cad_format = "step";
        assert!(cad.validate_and_route().is_err());
        cad.cad_format = "dxf";
        assert_eq!(cad.validate_and_route().unwrap(), RenderRoute::ExportCad);

        // #918: --split-frames owns the validation/out plan; --export-cad-dir is an extra artifact.
        cad.out = "./split_out";
        cad.split_frames = true;
        cad.format = Some("png");
        cad.cad_format = "dwg";
        assert_eq!(
            cad.validate_and_route().unwrap(),
            RenderRoute::SplitFrames {
                format: SplitFramesFormat::Png
            }
        );
        cad.format = Some("bogus");
        let err = cad.validate_and_route().unwrap_err();
        assert_eq!(err.code(), CadErrorCode::InvalidArgs);
        assert!(err.to_string().starts_with("InvalidFormat:"), "{err}");
        cad.format = Some("png");
        cad.cad_format = "step";
        assert!(cad.validate_and_route().is_err());

        // Non-finite bbox / out-of-range norm rejected before I/O
        let mut bad_bb = sample_render_req();
        bad_bb.bbox = Some((0.0, f64::NAN, 10.0, 10.0));
        assert_eq!(
            bad_bb.validate_and_route().unwrap_err().code(),
            CadErrorCode::InvalidBBox
        );
        let mut bad_norm = sample_render_req();
        bad_norm.norm = Some((0.5, 0.0, 0.5, 1.0));
        assert_eq!(
            bad_norm.validate_and_route().unwrap_err().code(),
            CadErrorCode::InvalidBBox
        );
    }

    /// #1738: each of source / preview / tiles / split_frames / export_cad_dir owns its output, so
    /// asking for two of them is refused at route time (exit 2) instead of exiting 0 with the
    /// second artifact missing; `--preview` and `--source` no longer skip that check or `--theme`.
    #[test]
    fn render_refuses_conflicting_output_modes_and_checks_theme_before_early_routes() {
        let mut tiles_split = sample_render_req();
        tiles_split.out = "./tiles_split";
        tiles_split.tiles = true;
        tiles_split.split_frames = true;
        let mut tiles_cad = sample_render_req();
        tiles_cad.out = "./tiles_cad";
        tiles_cad.tiles = true;
        tiles_cad.export_cad_dir = Some("./exported_cad");
        let mut preview_all = sample_render_req();
        preview_all.out = "prev.jpg";
        preview_all.preview = true;
        preview_all.tiles = true;
        preview_all.split_frames = true;
        preview_all.theme = "invalid_theme";
        let mut preview_split = sample_render_req();
        preview_split.preview = true;
        preview_split.split_frames = true;
        let mut preview_cad = sample_render_req();
        preview_cad.preview = true;
        preview_cad.export_cad_dir = Some("./exported_cad");
        let mut split_cad_tiles = sample_render_req();
        split_cad_tiles.out = "./frames";
        split_cad_tiles.split_frames = true;
        split_cad_tiles.export_cad_dir = Some("./exported_cad");
        split_cad_tiles.tiles = true;
        let mut source_preview = sample_render_req();
        source_preview.source = Some("1A.deadbeef");
        source_preview.preview = true;
        let mut source_tiles = sample_render_req();
        source_tiles.source = Some("1A.deadbeef");
        source_tiles.tiles = true;

        for (req, expect) in [
            (tiles_split, "tiles + split_frames"),
            (tiles_cad, "tiles + export_cad_dir"),
            (preview_all, "preview + tiles + split_frames"),
            (preview_split, "preview + split_frames"),
            (preview_cad, "preview + export_cad_dir"),
            (split_cad_tiles, "tiles + split_frames + export_cad_dir"),
            (source_preview, "source + preview"),
            (source_tiles, "source + tiles"),
        ] {
            let err = req.validate_and_route().unwrap_err();
            assert_eq!(err.code(), CadErrorCode::InvalidArgs, "{expect}: {err}");
            assert_eq!(err.classify().exit_code, 2, "{expect}");
            let msg = err.to_string();
            assert!(msg.contains(expect) && msg.contains("cannot be combined"), "{msg}");
        }

        // `--preview` and `--source` now validate the theme like every other route.
        for (preview, source) in [(true, None), (false, Some("1A.deadbeef"))] {
            let mut req = sample_render_req();
            req.preview = preview;
            req.source = source;
            req.theme = "invalid_theme";
            let err = req.validate_and_route().unwrap_err();
            assert_eq!(err.code(), CadErrorCode::InvalidArgs, "{err}");
            assert_eq!(err.classify().exit_code, 2);
            assert!(err.to_string().contains("theme"), "{err}");
        }

        // Positive: single modes keep routing, split_frames keeps export_cad_dir as its extra
        // artifact (#918), and a blank export_cad_dir stays "not requested".
        let mut preview = sample_render_req();
        preview.preview = true;
        preview.theme = "dark";
        assert_eq!(preview.validate_and_route().unwrap(), RenderRoute::Preview);
        let mut source = sample_render_req();
        source.source = Some("1A.deadbeef");
        assert_eq!(source.validate_and_route().unwrap(), RenderRoute::Source);
        let mut tiles = sample_render_req();
        tiles.out = "./tiles_only";
        tiles.tiles = true;
        assert_eq!(tiles.validate_and_route().unwrap(), RenderRoute::Tiles);
        tiles.export_cad_dir = Some("  ");
        assert_eq!(tiles.validate_and_route().unwrap(), RenderRoute::Tiles);
        let mut split_cad = sample_render_req();
        split_cad.out = "./frames_with_cad";
        split_cad.split_frames = true;
        split_cad.export_cad_dir = Some("./exported_cad_ok");
        assert_eq!(
            split_cad.validate_and_route().unwrap(),
            RenderRoute::SplitFrames {
                format: SplitFramesFormat::Jpg
            }
        );
        let mut cad = sample_render_req();
        cad.export_cad_dir = Some("./exported_cad_ok");
        assert_eq!(cad.validate_and_route().unwrap(), RenderRoute::ExportCad);
    }

    /// #1341: `labels_json` is written only by the single-image raster route, and `grid` is never
    /// drawn by SVG, tiles, preview or source; every other route refuses them instead of exiting 0
    /// with the option dropped. Routes that do consume them keep accepting them.
    #[test]
    fn render_refuses_labels_json_and_grid_on_routes_that_drop_them() {
        let dir = tempfile::tempdir().expect("tempdir");
        let split_dir = dir.path().join("frames");
        let tiles_dir = dir.path().join("tiles");
        let cad_dir = dir.path().join("cad");
        let split_s = split_dir.to_str().unwrap();
        let tiles_s = tiles_dir.to_str().unwrap();
        let cad_s = cad_dir.to_str().unwrap();
        let route_req = |kind: &str| {
            let mut req = sample_render_req();
            match kind {
                "png" => req.out = "sheet.png",
                "jpg_ext_less" => req.out = "sheet",
                "pdf" => req.out = "sheet.pdf",
                "pdf_fmt" => {
                    req.out = "sheet.png";
                    req.format = Some("pdf");
                }
                "svg" => req.out = "sheet.svg",
                "svg_fmt" => {
                    req.out = "sheet";
                    req.format = Some("svg");
                }
                "split_jpg" | "split_png" | "split_pdf" => {
                    req.out = split_s;
                    req.split_frames = true;
                    req.format = Some(match kind {
                        "split_png" => "png",
                        "split_pdf" => "pdf",
                        _ => "jpg",
                    });
                }
                "tiles" => {
                    req.out = tiles_s;
                    req.tiles = true;
                }
                "preview" => {
                    req.out = "thumb.png";
                    req.preview = true;
                }
                "source" => req.source = Some("1A2B"),
                "export_cad" => {
                    req.out = "frames.pdf";
                    req.export_cad_dir = Some(cad_s);
                }
                "export_cad_upper_pdf" => {
                    req.out = "FRAMES.PDF";
                    req.export_cad_dir = Some(cad_s);
                }
                "export_cad_fmt_pdf" => {
                    req.out = "frames";
                    req.format = Some("PDF");
                    req.export_cad_dir = Some(cad_s);
                }
                "export_cad_no_pdf" => {
                    req.out = "frames";
                    req.export_cad_dir = Some(cad_s);
                }
                "export_cad_png" => {
                    req.out = "frames.png";
                    req.export_cad_dir = Some(cad_s);
                }
                other => unreachable!("{other}"),
            }
            req
        };

        // Positive: the raster route writes labels and draws the grid.
        for kind in ["png", "jpg_ext_less"] {
            let mut req = route_req(kind);
            req.labels_json = Some("labels.json");
            req.grid = true;
            assert_eq!(req.validate_and_route().unwrap(), RenderRoute::Raster, "{kind}");
        }
        // Positive: PDF, split frames and frame export with a combined PDF keep drawing the grid.
        for kind in [
            "pdf", "pdf_fmt", "split_jpg", "split_png", "split_pdf", "export_cad",
            "export_cad_upper_pdf", "export_cad_fmt_pdf",
        ] {
            let mut req = route_req(kind);
            req.grid = true;
            assert!(req.validate_and_route().is_ok(), "{kind} grid must stay accepted");
        }
        // Positive: no overlay option changes nothing on any route.
        for kind in [
            "svg", "svg_fmt", "tiles", "preview", "source", "export_cad_no_pdf", "export_cad_png",
        ] {
            assert!(route_req(kind).validate_and_route().is_ok(), "{kind}");
        }

        // Negative: every non-raster route refuses labels_json, with or without grid.
        for kind in [
            "pdf", "pdf_fmt", "svg", "svg_fmt", "split_jpg", "split_png", "split_pdf", "tiles",
            "preview", "source", "export_cad", "export_cad_fmt_pdf", "export_cad_no_pdf",
        ] {
            for path in ["labels.json", ""] {
                let mut req = route_req(kind);
                req.labels_json = Some(path);
                let err = req.validate_and_route().unwrap_err();
                assert_eq!(err.code(), CadErrorCode::InvalidArgs, "{kind}: {err}");
                assert_eq!(err.classify().exit_code, 2, "{kind}");
                assert!(err.to_string().contains("labels_json"), "{kind}: {err}");
                assert!(err.to_string().contains(".png/.jpg"), "{kind}: {err}");
            }
        }
        // Negative: SVG, tiles, preview and source refuse grid.
        for kind in ["svg", "svg_fmt", "tiles", "preview", "source"] {
            let mut req = route_req(kind);
            req.grid = true;
            let err = req.validate_and_route().unwrap_err();
            assert_eq!(err.code(), CadErrorCode::InvalidArgs, "{kind}: {err}");
            assert!(err.to_string().contains("grid"), "{kind}: {err}");
        }
        // Negative: frame export without a combined PDF writes CAD sheets only, so grid is refused.
        for kind in ["export_cad_no_pdf", "export_cad_png"] {
            let mut req = route_req(kind);
            req.grid = true;
            let err = req.validate_and_route().unwrap_err();
            assert_eq!(err.code(), CadErrorCode::InvalidArgs, "{kind}: {err}");
            assert_eq!(err.classify().exit_code, 2, "{kind}");
            assert!(err.to_string().contains("grid"), "{kind}: {err}");
            assert!(err.to_string().contains(".pdf"), "{kind}: {err}");
        }
        // The dispatch and the route check share one combined-PDF rule for frame export.
        assert!(route_req("export_cad").export_cad_writes_pdf());
        assert!(route_req("export_cad_upper_pdf").export_cad_writes_pdf());
        assert!(route_req("export_cad_fmt_pdf").export_cad_writes_pdf());
        assert!(!route_req("export_cad_no_pdf").export_cad_writes_pdf());
        assert!(!route_req("export_cad_png").export_cad_writes_pdf());

        // Route errors keep precedence over the overlay refusal.
        let mut glb = route_req("png");
        glb.out = "model.glb";
        glb.labels_json = Some("labels.json");
        assert_eq!(glb.validate_and_route().unwrap_err().code(), CadErrorCode::UnsupportedFormat);
    }

    /// `--format pdf|svg` is the explicit vector selector that replaces the retired `pdf`/`svg`
    /// verbs: it may restate a matching `.pdf`/`.svg` extension or force a vector route for a
    /// raster/extension-less `-o`, but it must never contradict a vector extension.
    #[test]
    fn render_explicit_vector_format_routes_and_refuses_contradictions() {
        let routed = |out: &'static str, fmt: &'static str| {
            let mut req = sample_render_req();
            req.out = out;
            req.format = Some(fmt);
            req.validate_and_route()
        };
        // Accepted: format agrees with the vector extension (case/whitespace-insensitive).
        assert_eq!(routed("sheet.svg", "svg").unwrap(), RenderRoute::Svg);
        assert_eq!(routed("sheet.pdf", "pdf").unwrap(), RenderRoute::Pdf);
        assert_eq!(routed("SHEET.SVG", " SVG ").unwrap(), RenderRoute::Svg);
        assert_eq!(routed("SHEET.PDF", "Pdf").unwrap(), RenderRoute::Pdf);
        // Accepted: explicit vector format wins over a raster or missing extension.
        assert_eq!(routed("sheet.png", "pdf").unwrap(), RenderRoute::Pdf);
        assert_eq!(routed("-sheet", "pdf").unwrap(), RenderRoute::Pdf);
        assert_eq!(routed("sheet", "svg").unwrap(), RenderRoute::Svg);
        // Control: raster formats keep the raster route.
        assert_eq!(routed("sheet.png", "png").unwrap(), RenderRoute::Raster);
        assert_eq!(routed("sheet.jpg", "jpeg").unwrap(), RenderRoute::Raster);
        // Refused: the format contradicts the vector extension, or targets .glb.
        for (out, fmt) in [
            ("sheet.pdf", "svg"),
            ("sheet.svg", "pdf"),
            ("model.glb", "pdf"),
            ("model.glb", "svg"),
            ("sheet.svg", "png"),
            ("sheet.pdf", "jpg"),
        ] {
            let err = routed(out, fmt).unwrap_err();
            assert_eq!(err.code(), CadErrorCode::InvalidArgs, "{out} --format {fmt}");
            assert!(err.to_string().contains("InvalidFormat"), "{out} --format {fmt}: {err}");
        }
        // Refused: unknown formats on any extension.
        for out in ["sheet.png", "sheet", "sheet.pdf"] {
            let err = routed(out, "webp").unwrap_err();
            assert!(err.to_string().contains("InvalidFormat"), "{out}: {err}");
        }
        let err = routed("sheet", "").unwrap_err();
        assert!(err.to_string().contains("InvalidFormat"), "{err}");
    }

    #[test]
    fn query_and_measure_flag_specs_fail_closed() {
        // Query combinations
        let ok_q = QueryFlagSpec {
            count_only: true,
            group_by: Some("LAYER"),
            ..Default::default()
        };
        assert_eq!(ok_q.validate().unwrap(), Some("layer"));

        let bad_group = QueryFlagSpec {
            group_by: Some("color"),
            ..Default::default()
        };
        assert!(bad_group.validate().is_err());

        let count_with_offset = QueryFlagSpec {
            count_only: true,
            offset: 10,
            ..Default::default()
        };
        assert!(count_with_offset.validate().is_err());

        let like_with_text = QueryFlagSpec {
            has_like_bbox: true,
            has_text: true,
            ..Default::default()
        };
        assert!(like_with_text.validate().is_err());

        let inst_with_text = QueryFlagSpec {
            has_instances: true,
            has_text: true,
            ..Default::default()
        };
        assert!(inst_with_text.validate().is_err());

        let blocks_without_inst = QueryFlagSpec {
            include_blocks: true,
            ..Default::default()
        };
        assert!(blocks_without_inst.validate().is_err());

        let points = QueryFlagSpec {
            include_points: true,
            ..Default::default()
        };
        assert!(points.validate().is_ok());
        for (conflict, want) in [
            (QueryFlagSpec { count_only: true, ..points }, "counts carry no point data"),
            (QueryFlagSpec { group_by: Some("layer"), ..points }, "counts carry no point data"),
            (QueryFlagSpec { group_by: Some("block_name"), has_instances: true, ..points }, "counts carry no point data"),
            (QueryFlagSpec { has_instances: true, ..points }, "already carries its insertion point"),
        ] {
            let err = conflict.validate().unwrap_err().to_string();
            assert!(err.contains(want), "{conflict:?}: {err}");
        }

        let properties = QueryFlagSpec {
            include_properties: true,
            ..Default::default()
        };
        assert!(properties.validate().is_ok());
        assert!(QueryFlagSpec { has_instances: true, ..properties }.validate().is_ok());
        assert!(QueryFlagSpec { has_text: true, ..properties }.validate().is_ok());
        for conflict in [
            QueryFlagSpec { count_only: true, ..properties },
            QueryFlagSpec { group_by: Some("layer"), ..properties },
            QueryFlagSpec { has_source: true, ..properties },
            QueryFlagSpec { has_like_bbox: true, ..properties },
            QueryFlagSpec { all_layouts: true, ..properties },
            QueryFlagSpec { is_dir: true, has_text: true, ..properties },
        ] {
            assert!(conflict.validate().is_err(), "{conflict:?}");
        }

        let dir_with_spatial = QueryFlagSpec {
            has_text: true,
            is_dir: true,
            has_spatial_filter: true,
            ..Default::default()
        };
        assert!(dir_with_spatial.validate().is_err());

        // Measure combinations
        let ok_m = MeasureFlagSpec {
            layout: "Model",
            only: Some("BLOCKS"),
            unit: Some("mm"),
            scale: Some(1.0),
            ..Default::default()
        };
        assert_eq!(ok_m.validate().unwrap(), Some("blocks"));

        let only_all = MeasureFlagSpec {
            layout: "all",
            only: Some("lengths"),
            ..Default::default()
        };
        assert!(only_all.validate().is_err());

        let csv_loops = MeasureFlagSpec {
            layout: "Model",
            loops: true,
            has_csv_dir: true,
            ..Default::default()
        };
        assert!(csv_loops.validate().is_err());

        let faces_inst = MeasureFlagSpec {
            layout: "Model",
            instances: true,
            line_faces: true,
            ..Default::default()
        };
        assert!(faces_inst.validate().is_err());

        let rooms_ok = MeasureFlagSpec {
            layout: "Model",
            rooms: true,
            ..Default::default()
        };
        assert_eq!(rooms_ok.validate().unwrap(), None);

        let rooms_loops = MeasureFlagSpec {
            layout: "Model",
            rooms: true,
            loops: true,
            ..Default::default()
        };
        assert!(rooms_loops.validate().is_err());

        let rooms_all = MeasureFlagSpec {
            layout: "all",
            rooms: true,
            ..Default::default()
        };
        assert!(rooms_all.validate().is_err());

        let bad_unit = MeasureFlagSpec {
            layout: "Model",
            unit: Some("cubit"),
            ..Default::default()
        };
        assert_eq!(bad_unit.validate().unwrap_err().code(), CadErrorCode::InvalidArgs);

        // #1725: an option the chosen route would drop is refused, on one layout and on all.
        for layout in ["Model", "all"] {
            let loops_inst = MeasureFlagSpec { layout, loops: true, instances: true, ..Default::default() };
            assert_eq!(loops_inst.validate().unwrap_err().code(), CadErrorCode::InvalidArgs, "{layout}");
            for loops in [false, true] {
                let stray_block = MeasureFlagSpec { layout, loops, has_block: true, ..Default::default() };
                assert_eq!(stray_block.validate().unwrap_err().code(), CadErrorCode::InvalidArgs, "{layout}");
            }
            let inst_block = MeasureFlagSpec { layout, instances: true, has_block: true, ..Default::default() };
            assert_eq!(inst_block.validate().unwrap(), None, "{layout}");
        }
        let rooms_gap = MeasureFlagSpec {
            layout: "Model",
            rooms: true,
            has_gap_tol: true,
            gap_tol: Some(5.0),
            ..Default::default()
        };
        assert_eq!(rooms_gap.validate().unwrap_err().code(), CadErrorCode::InvalidArgs);
    }

    #[test]
    fn sub_request_validators_and_bbox_parser() {
        assert_eq!(parse_bbox4_str("-10, 20, 30.5, 40").unwrap(), (-10.0, 20.0, 30.5, 40.0));
        assert_eq!(
            parse_bbox4_str("1,2").unwrap_err().code(),
            CadErrorCode::InvalidBBox
        );
        assert_eq!(
            parse_bbox4_str("nan,0,1,1").unwrap_err().code(),
            CadErrorCode::InvalidBBox
        );

        let bad_stats = StatsRequest {
            file: "a.dxf",
            layout: "all",
            auto_rotate: true,
            layer_csv: None,
            bbox: None,
            unit: None,
            scale: None,
            csv_dir: Some("./csv"),
            xlsx: None,
            include_nonplot_layers: false,
            gap_tol: None,
            include_occluded: false,
            skip_closed_loops: false,
        };
        assert!(bad_stats.validate().is_err());

        let bad_loops = LoopsRequest {
            file: "a.dxf",
            layout: "Model",
            auto_rotate: true,
            layers: &[],
            bbox: None,
            min_area: -1.0,
            include_vertices: true,
            limit: 100,
            unit: None,
            scale: None,
            include_nonplot_layers: false,
            gap_tol: None,
            include_occluded: false,
        };
        assert!(bad_loops.validate().is_err());

        let bad_sym = MatchSymbolRequest {
            file: "a.dxf",
            sample_bbox: [0.0, 0.0, 10.0, 10.0],
            layout: "auto",
            auto_rotate: true,
            min_score: 1.5,
            allow_scale: false,
            allow_mirror: false,
            layers: &[],
            offset: 0,
            limit: 200,
        };
        assert!(bad_sym.validate().is_err());

        assert!(validate_audit_line_faces("a.dxf", "all", true).is_err());
        assert!(validate_audit_line_faces("a.dst", "Model", true).is_err());
        assert!(validate_audit_line_faces("a.dxf", "Model", true).is_ok());
    }

    #[test]
    fn split_frames_export_cad_dir_rejects_bad_paths_upfront() {
        let dir = tempfile::tempdir().expect("tempdir");
        let regular_file = dir.path().join("not-a-dir");
        std::fs::write(&regular_file, b"occupied").expect("write file");
        let nested_under_file = regular_file.join("nested");
        let bad_manifest_dir = dir.path().join("bad-manifest");
        std::fs::create_dir_all(bad_manifest_dir.join("frames.json"))
            .expect("create dir at frames.json");
        let good_dir = dir.path().join("good-cad-dir");

        for bad in [&regular_file, &nested_under_file, &bad_manifest_dir] {
            let bad_s = bad.to_str().unwrap();
            let mut req = sample_render_req();
            req.out = "./split_out";
            req.split_frames = true;
            req.format = Some("pdf");
            req.export_cad_dir = Some(bad_s);
            let err = req.validate_and_route().unwrap_err();
            assert_eq!(err.code(), CadErrorCode::InvalidArgs, "{bad:?}: {err}");

            let raster = RasterRenderRequest {
                file: "sample.dxf",
                out: "./split_out",
                layout: "Model",
                auto_rotate: true,
                theme: "dark",
                split_frames: true,
                split_frames_pdf: true,
                export_cad_dir: Some(bad_s),
                cad_format: "dwg",
                ..Default::default()
            };
            let err = raster.validate().unwrap_err();
            assert_eq!(err.code(), CadErrorCode::InvalidArgs, "{bad:?}: {err}");
        }

        let mut ok_req = sample_render_req();
        ok_req.out = "./split_out";
        ok_req.split_frames = true;
        ok_req.format = Some("png");
        ok_req.export_cad_dir = Some(good_dir.to_str().unwrap());
        assert_eq!(
            ok_req.validate_and_route().unwrap(),
            RenderRoute::SplitFrames {
                format: SplitFramesFormat::Png
            }
        );
    }

    /// #1757: a layer filter on a route that draws every layer is refused, never dropped; the
    /// routes that filter by layer keep it, and blank entries are no filter.
    #[test]
    fn render_routes_that_ignore_layers_refuse_a_layer_filter() {
        let dir = tempfile::tempdir().expect("tempdir");
        let out = dir.path().join("out");
        let cad = dir.path().join("cad");
        let (out_s, cad_s) = (out.to_str().unwrap(), cad.to_str().unwrap());
        let layers = vec!["L1".to_owned()];
        let blank = vec![" ".to_owned()];
        let base = RenderRequest {
            layers: &layers,
            ..sample_render_req()
        };
        let refused = [
            RenderRequest { split_frames: true, out: out_s, ..base.clone() },
            RenderRequest { split_frames: true, out: out_s, format: Some("png"), ..base.clone() },
            RenderRequest { split_frames: true, out: out_s, format: Some("pdf"), ..base.clone() },
            RenderRequest {
                split_frames: true,
                out: out_s,
                export_cad_dir: Some(cad_s),
                cad_format: "dxf",
                ..base.clone()
            },
            RenderRequest {
                export_cad_dir: Some(cad_s),
                cad_format: "dxf",
                out: "frames.pdf",
                ..base.clone()
            },
            RenderRequest { export_cad_dir: Some(cad_s), out: out_s, ..base.clone() },
            RenderRequest { preview: true, ..base.clone() },
            RenderRequest { source: Some("1A.deadbeef"), ..base.clone() },
        ];
        for req in refused {
            let err = req.validate_and_route().expect_err("the layer filter is not applied");
            assert_eq!(err.code(), CadErrorCode::InvalidArgs, "{req:?}");
            assert!(
                err.to_string().contains("does not apply the layer filter"),
                "{req:?}: {err}"
            );
            let unfiltered = RenderRequest {
                layers: &blank,
                ..req.clone()
            };
            assert!(unfiltered.validate_and_route().is_ok(), "{unfiltered:?}");
        }
        for (req, route) in [
            (base.clone(), RenderRoute::Raster),
            (RenderRequest { out: "out.pdf", ..base.clone() }, RenderRoute::Pdf),
            (RenderRequest { out: "out.svg", ..base.clone() }, RenderRoute::Svg),
            (RenderRequest { tiles: true, out: out_s, ..base.clone() }, RenderRoute::Tiles),
        ] {
            assert_eq!(req.validate_and_route().unwrap(), route, "{req:?}");
        }

        // The sub-request validators behind MCP refuse the same drop.
        let raster = RasterRenderRequest {
            file: "sample.dxf",
            out: out_s,
            layout: "Model",
            auto_rotate: true,
            theme: "dark",
            split_frames: true,
            split_frames_png: true,
            layers: Some(&layers),
            ..Default::default()
        };
        let err = raster.validate().unwrap_err();
        assert_eq!(err.code(), CadErrorCode::InvalidArgs, "{err}");
        assert!(err.to_string().contains("does not apply the layer filter"), "{err}");
        let raster_blank = RasterRenderRequest {
            layers: Some(&blank),
            ..raster.clone()
        };
        raster_blank.validate().expect("blank layers are no filter");
        let single = RasterRenderRequest {
            out: "out.png",
            split_frames: false,
            split_frames_png: false,
            ..raster.clone()
        };
        single.validate().expect("a single raster render filters by layer");

        let pdf = PdfRenderRequest {
            file: "sample.dxf",
            out: out_s,
            layout: "Model",
            auto_rotate: true,
            theme: "dark",
            split_frames: true,
            layers: Some(&layers),
            ..Default::default()
        };
        let err = pdf.validate().unwrap_err();
        assert_eq!(err.code(), CadErrorCode::InvalidArgs, "{err}");
        assert!(err.to_string().contains("does not apply the layer filter"), "{err}");
        let doc_pdf = PdfRenderRequest {
            out: "out.pdf",
            split_frames: false,
            ..pdf.clone()
        };
        doc_pdf.validate().expect("a single PDF filters by layer");
    }

    /// #997: `-o` of `--split-frames` and `--tiles` gets the same route-time directory check
    /// as `--export-cad-dir`, on the CLI route and on both MCP request validators.
    #[test]
    fn split_frames_and_tiles_out_reject_non_directory_paths_upfront() {
        let dir = tempfile::tempdir().expect("tempdir");
        let regular_file = dir.path().join("not-a-dir");
        std::fs::write(&regular_file, b"occupied").expect("write file");
        let nested_under_file = regular_file.join("nested");
        let mut deep_under_file = regular_file.clone();
        for level in 0..64 {
            deep_under_file.push(format!("d{level}"));
        }
        let manifest_slot = dir.path().join("manifest-slot");
        std::fs::create_dir_all(manifest_slot.join("frames.json")).expect("dir at frames.json");

        for bad in [&regular_file, &nested_under_file, &deep_under_file] {
            let bad_s = bad.to_str().unwrap();
            for tiles in [false, true] {
                let mut req = sample_render_req();
                req.out = bad_s;
                req.split_frames = !tiles;
                req.tiles = tiles;
                req.format = Some(if tiles { "geojson" } else { "png" });
                let err = req.validate_and_route().unwrap_err();
                assert_eq!(err.code(), CadErrorCode::InvalidArgs, "{bad:?} tiles={tiles}: {err}");
                let label = if tiles {
                    crate::batch_frames::TILES_OUT_LABEL
                } else {
                    crate::batch_frames::SPLIT_FRAMES_OUT_LABEL
                };
                assert!(err.to_string().contains(label), "{err}");
                assert!(
                    err.to_string().contains(regular_file.to_str().unwrap()),
                    "{err}"
                );
            }

            let raster = RasterRenderRequest {
                file: "sample.dxf",
                out: bad_s,
                layout: "Model",
                auto_rotate: true,
                theme: "dark",
                split_frames: true,
                split_frames_png: true,
                ..Default::default()
            };
            assert_eq!(raster.validate().unwrap_err().code(), CadErrorCode::InvalidArgs);

            let tile = TileRenderRequest {
                file: "sample.dxf",
                out: bad_s,
                layout: "Model",
                auto_rotate: true,
                theme: "dark",
                min_zoom: 0,
                max_zoom: 0,
                tile_size: 256,
                format: "png",
                epsg: None,
                gcps: &[],
                ctb: None,
                font: None,
                shx_dir: None,
                layers: None,
            };
            assert_eq!(tile.validate().unwrap_err().code(), CadErrorCode::InvalidArgs);

            let pdf = PdfRenderRequest {
                file: "sample.dxf",
                out: bad_s,
                layout: "Model",
                auto_rotate: true,
                theme: "dark",
                split_frames: true,
                ..Default::default()
            };
            assert_eq!(pdf.validate().unwrap_err().code(), CadErrorCode::InvalidArgs);
        }

        // The split manifest slot is part of the same `-o` plan.
        let mut slot_req = sample_render_req();
        slot_req.out = manifest_slot.to_str().unwrap();
        slot_req.split_frames = true;
        slot_req.format = Some("pdf");
        assert_eq!(
            slot_req.validate_and_route().unwrap_err().code(),
            CadErrorCode::InvalidArgs
        );

        let slot_pdf = PdfRenderRequest {
            file: "sample.dxf",
            out: manifest_slot.to_str().unwrap(),
            layout: "Model",
            auto_rotate: true,
            theme: "dark",
            split_frames: true,
            ..Default::default()
        };
        assert_eq!(slot_pdf.validate().unwrap_err().code(), CadErrorCode::InvalidArgs);

        // Positive: missing nested paths and existing directories still route.
        let mut deep_missing = dir.path().join("fresh");
        for level in 0..64 {
            deep_missing.push(format!("m{level}"));
        }
        for good in [dir.path().to_path_buf(), deep_missing] {
            let good_s = good.to_str().unwrap();
            let mut req = sample_render_req();
            req.out = good_s;
            req.split_frames = true;
            req.format = Some("png");
            assert_eq!(
                req.validate_and_route().unwrap(),
                RenderRoute::SplitFrames {
                    format: SplitFramesFormat::Png
                }
            );
            let mut tiles_req = sample_render_req();
            tiles_req.out = good_s;
            tiles_req.tiles = true;
            tiles_req.format = Some("png");
            assert_eq!(tiles_req.validate_and_route().unwrap(), RenderRoute::Tiles);
            let pdf = PdfRenderRequest {
                file: "sample.dxf",
                out: good_s,
                layout: "Model",
                auto_rotate: true,
                theme: "dark",
                split_frames: true,
                ..Default::default()
            };
            pdf.validate().expect("creatable split PDF out dir");
        }
        // A non-split PDF `-o` is a file path, so an existing regular file there stays allowed.
        let doc_pdf = PdfRenderRequest {
            file: "sample.dxf",
            out: regular_file.to_str().unwrap(),
            layout: "Model",
            auto_rotate: true,
            theme: "dark",
            ..Default::default()
        };
        doc_pdf.validate().expect("non-split PDF out is a file path");
        // A non-split raster `-o` is a file path, so a regular file there stays allowed.
        let mut raster_req = sample_render_req();
        raster_req.out = regular_file.to_str().unwrap();
        assert_eq!(raster_req.validate_and_route().unwrap(), RenderRoute::Raster);
    }

    #[test]
    fn multi_layout_summary_carries_unit_context_conflict_with_adjacent_hint() {
        let clean = serde_json::to_value(
            MultiLayoutMeasureAggregator::new(false).into_body::<Value>(vec![]),
        )
        .unwrap();
        assert!(clean.get("degraded_reasons").is_none(), "{clean}");
        assert!(clean.get("degraded_hints").is_none(), "{clean}");

        let mut agg = MultiLayoutMeasureAggregator::new(false);
        agg.push_layout("Model", Some(1.0), Some(2.0));
        agg.context_conflict = true;
        let val = serde_json::to_value(agg.into_body::<Value>(vec![])).unwrap();
        assert_eq!(
            val["degraded_reasons"],
            json!([crate::scene_ir::UNIT_CONTEXT_CONFLICT]),
            "{val}"
        );
        let hints = val["degraded_hints"].as_array().expect("hints mirror reasons");
        assert_eq!(hints.len(), 1, "{val}");
        assert_eq!(hints[0]["reason_code"], crate::scene_ir::UNIT_CONTEXT_CONFLICT, "{val}");
        let keys: Vec<&str> = val.as_object().unwrap().keys().map(String::as_str).collect();
        let at = |k: &str| keys.iter().position(|x| *x == k).unwrap();
        assert_eq!(at("degraded_hints"), at("degraded_reasons") + 1, "{keys:?}");
    }
}
