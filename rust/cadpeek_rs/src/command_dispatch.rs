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
//!   `DiffRequest`, `AnnotateRequest`, `AxesRequest`, `CrossCheckRequest`, `OverlayCheckRequest`,
//!   `PmiRequest`, `HealthRequest`)
//! - Identical argument validation (`clash_tol`, `locate`, `files.len() >= 2`, `out` PDF/JPG
//!   routing, split-frames/plot/format rules, query/measure mode conflicts, bbox/norm validation)
//! - Identical JSON payload enrichment (`with_axes`, `located`, `elicitation`, `context_applied`)

use std::path::Path;

use cad_plugin_api::{RulePack, VerbKind};
use serde_json::{json, Value};

use crate::batch_frames::{
    inspect_directory_rs, split_frames_export_rs, split_frames_export_with_shx_rs,
    BatchCatalogOutcome, SplitFramesOutcome,
};
use crate::dimensions_scale::StatsOutput;
use crate::domains::aec::{self, AxisGrid, AxisLocation, CrossCheckReport, OverlayCheckReport};
use crate::domains::attach_axis_locations_to_json_with_pack;
use crate::domains::mcad::{self, PmiReport};
use crate::error_classify::{self, CadError};
use crate::health_annotate::{
    annotate_review_dxf_with_strict_opts, compute_health_rs, AnnotateReviewOutcome,
    DrawingHealthReport, ReviewAnnotation,
};
use crate::pdf_export::{export_pdf_options, validate_split_frame_pdf_crop, PdfExportOutcome};
use crate::render::{
    compute_robust_bbox_for_doc, overview_window, render_file_with_labels_opts, RenderOutcome,
};
use crate::scene_ir::{extract_closed_loops_rs_with_all_opts, ClosedLoopsResult};
use crate::svg_labels::{export_svg_with_font, LabelsExportOutcome, SvgExportOutcome};
use crate::symbol_match::{match_symbol_file_paged_rs, SymbolMatchPage};
use crate::tiles::{generate_tiles_with_opts_and_layers_rs, GcpPoint, TilePyramidOutcome};
use crate::topology::{diff_impl_opts_with_theme, DiffOutcome};
use crate::{
    attach_frames_to_inspect_obj, build_layer_states, format_inspect_obj_value,
    inspect_for_output_with_aliases, list_target_layouts_for_all, load_cad_doc_cached,
    project_audit, resolve_measure_layout_with_reason, rule_pack_ctx, stats_impl_with_all_opts,
    v7_bridge, CachedCadDoc, InspectOutput, InspectOutputOpts,
};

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

/// Execute a command inside the canonical read-only rule-pack -> explicit `&RulePack` ->
/// post-success context persistence transaction.
///
/// Guarantees failed commands NEVER persist `.maiyulao-context.toml` and that both
/// CLI and MCP attach identical `context_applied` / `saved_context_path` fields.
pub fn with_command_context<T>(
    target_file: &Path,
    ctx: ContextOpts<'_>,
    attach_elicitation_verb: Option<VerbKind>,
    build: impl FnOnce(&RulePack) -> Result<(T, Value), CadError>,
) -> Result<(T, Value), CadError> {
    let (source_file, pack) =
        rule_pack_ctx::resolve_rule_pack_readonly(target_file, ctx.context)?;
    let (outcome, mut val) = build(&pack)?;

    let mut attached_via_elicitation = false;
    if let Some(verb) = attach_elicitation_verb {
        if let (Some(target_str), Some(obj)) = (target_file.to_str(), val.as_object_mut()) {
            if let Ok(cached) = load_cad_doc_cached(target_str) {
                let snap = Value::Object(obj.clone());
                v7_bridge::attach_elicitation_and_context(
                    obj,
                    verb,
                    &cached.doc,
                    Some(&snap),
                    None,
                    source_file.as_deref(),
                    &pack,
                    None,
                );
                attached_via_elicitation = true;
            }
        }
    }
    if !attached_via_elicitation {
        if let (Some(obj), Some(ctx_val)) = (
            val.as_object_mut(),
            rule_pack_ctx::build_context_applied_json(source_file.as_deref(), &pack),
        ) {
            obj.insert("context_applied".into(), ctx_val);
        }
    }

    rule_pack_ctx::finalize_saved_context_in_json(
        target_file,
        &pack,
        ctx.save_context,
        Some(&mut val),
    )?;
    Ok((outcome, val))
}

/// The two exported CSV tables summarize one layout's full statistics.
pub fn validate_stats_csv_mode(
    csv_requested: bool,
    layout: &str,
    full_stats: bool,
) -> Result<(), CadError> {
    if csv_requested && (layout.eq_ignore_ascii_case("all") || !full_stats) {
        return Err(CadError::invalid_args(
            "CSV export (--csv-dir / csv_dir) requires full statistics for one layout; choose Model or a named layout without loops or instances",
        ));
    }
    Ok(())
}

/// Canonicalize `measure --only` / `cad_measure(only=...)` mode values.
pub fn canonical_measure_only(value: &str) -> Option<&'static str> {
    let value = value.trim();
    ["blocks", "lengths"]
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
    if let Some((x0, y0, x1, y1)) = bbox {
        if !(x0.is_finite() && y0.is_finite() && x1.is_finite() && y1.is_finite()) {
            return Err(CadError::invalid_bbox("coordinates must be finite"));
        }
        return Ok(Some((x0, y0, x1, y1)));
    }
    if let Some((u0, v0, u1, v1)) = norm {
        error_classify::validate_norm4_typed(u0, v0, u1, v1)?;
        if full_norm_unbounded
            && u0.min(u1) <= 0.0
            && v0.min(v1) <= 0.0
            && u0.max(u1) >= 1.0
            && v0.max(v1) >= 1.0
        {
            return Ok(None);
        }
        let cached = load_cad_doc_cached(file)?;
        let (xmin, ymin, xmax, ymax) =
            compute_robust_bbox_for_doc(&cached.doc, Path::new(file), layout, auto_rotate)?;
        return Ok(Some(overview_window(
            (xmin, ymin, xmax, ymax),
            [u0, v0, u1, v1],
        )));
    }
    Ok(None)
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
    let layer_states = build_layer_states(&cached.doc);
    let (resolved, reason, _) = resolve_measure_layout_with_reason(&cached.doc, layout, &layer_states)?;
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

#[derive(Debug, Clone, Copy)]
pub struct InspectPreviewOpts<'a> {
    pub out: &'a str,
    pub theme: &'a str,
    pub ctb: Option<&'a str>,
    pub grid: bool,
    pub max_px: u32,
    pub max_kb: usize,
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
        }
        Ok(())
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

/// Inspect a single layout and return its formatted base JSON value plus full `texts.len()`.
pub fn inspect_single_layout_base(
    req: &InspectRequest<'_>,
    cached: &CachedCadDoc,
    layout: &str,
    single_layout: bool,
) -> Result<(Value, usize), CadError> {
    inspect_single_layout_base_with_pack(req, cached, layout, single_layout, None)
}

pub fn inspect_single_layout_base_with_pack(
    req: &InspectRequest<'_>,
    cached: &CachedCadDoc,
    layout: &str,
    single_layout: bool,
    pack: Option<&RulePack>,
) -> Result<(Value, usize), CadError> {
    let tb_aliases = pack.and_then(rule_pack_ctx::compile_titleblock_aliases_arc);
    let (res, frames) = inspect_for_output_with_aliases(
        req.file,
        cached,
        InspectOutputOpts {
            layout,
            rotate: req.auto_rotate,
            include_occluded: req.include_occluded,
            fields: req.fields,
            include_entities: req.include_entities,
            single_layout,
            tb_aliases,
        },
    )?;
    let texts_len = res.texts.len();
    let mut val = format_inspect_obj_value(
        &res,
        req.fields,
        req.full,
        req.max_texts,
        req.include_entities,
    );
    if let (Some(fr), Some(obj)) = (frames.as_ref(), val.as_object_mut()) {
        attach_frames_to_inspect_obj(obj, fr);
    }
    Ok((val, texts_len))
}

/// Inspect a single layout and attach native enrichments, elicitation/context, and optional token budget.
pub fn inspect_single_layout_enriched(
    req: &InspectRequest<'_>,
    cached: &CachedCadDoc,
    layout: &str,
    single_layout: bool,
    source_file: Option<&Path>,
    pack: &RulePack,
) -> Result<Value, CadError> {
    let (mut val, texts_len) =
        inspect_single_layout_base_with_pack(req, cached, layout, single_layout, Some(pack))?;
    let fields_set = crate::inspect_engine::parse_fields_set(req.fields);
    {
        let snap = v7_bridge::summary_inputs(&val);
        if let Some(obj) = val.as_object_mut() {
            v7_bridge::attach_inspect_native_enrichments_with_opts(
                obj,
                &cached.doc,
                texts_len,
                fields_set.as_ref(),
                Some(Path::new(req.file)),
                req.sheet_set.map(Path::new),
            );
            v7_bridge::attach_elicitation_and_context(
                obj,
                VerbKind::Inspect,
                &cached.doc,
                Some(&snap),
                None,
                source_file,
                pack,
                fields_set.as_ref(),
            );
        }
    }
    if let Some(bt) = req.budget_tokens.filter(|&n| n > 0) {
        if let Some(obj) = val.as_object_mut() {
            crate::apply_inspect_token_budget(obj, bt, req.file);
        }
    }
    Ok(val)
}

/// Inspect every target layout for `--layout all` / `layout="all"`, returning the primary
/// [`InspectOutput`] alongside the canonical multi-layout JSON object (`layouts_inspected`).
pub fn inspect_all_layouts_base(
    req: &InspectRequest<'_>,
    cached: &CachedCadDoc,
) -> Result<(InspectOutput, Value), CadError> {
    inspect_all_layouts_base_with_pack(req, cached, None)
}

pub fn inspect_all_layouts_base_with_pack(
    req: &InspectRequest<'_>,
    cached: &CachedCadDoc,
    pack: Option<&RulePack>,
) -> Result<(InspectOutput, Value), CadError> {
    let tb_aliases = pack.and_then(rule_pack_ctx::compile_titleblock_aliases_arc);
    let layout_names = list_target_layouts_for_all(&cached.doc, &build_layer_states(&cached.doc));
    let mut primary_res: Option<InspectOutput> = None;
    let mut layouts_inspected = Vec::with_capacity(layout_names.len());
    for lay in &layout_names {
        let (res, frames) = inspect_for_output_with_aliases(
            req.file,
            cached,
            InspectOutputOpts {
                layout: lay,
                rotate: req.auto_rotate,
                include_occluded: req.include_occluded,
                fields: req.fields,
                include_entities: req.include_entities,
                single_layout: false,
                tb_aliases: tb_aliases.clone(),
            },
        )?;
        let mut obj_val = format_inspect_obj_value(
            &res,
            req.fields,
            req.full,
            req.max_texts,
            req.include_entities,
        );
        if let (Some(fr), Some(m)) = (frames.as_ref(), obj_val.as_object_mut()) {
            attach_frames_to_inspect_obj(m, fr);
        }
        if primary_res.is_none() {
            primary_res = Some(res);
        }
        layouts_inspected.push(obj_val);
    }
    let res0 = primary_res.ok_or_else(|| CadError::empty_drawing("no inspectable layouts found"))?;
    let top_obj = json!({
        "ok": true,
        "multi_layout": true,
        "active_layout": "all",
        "layout_count": layouts_inspected.len(),
        "layouts_inspected": layouts_inspected,
    });
    Ok((res0, top_obj))
}

/// Execute `.dst` Sheet Set inspection with shared context attachment and persistence.
pub fn execute_inspect_dst(
    req: &InspectRequest<'_>,
    source_file: Option<&Path>,
    pack: &RulePack,
) -> Result<Value, CadError> {
    let path = Path::new(req.file);
    let mut val = project_audit::inspect_dst_path(path)?;
    if let Some(ctx_v) = rule_pack_ctx::build_context_applied_json(source_file, pack) {
        if let Some(obj) = val.as_object_mut() {
            obj.insert("context_applied".into(), ctx_v);
        }
    }
    rule_pack_ctx::finalize_saved_context_in_json(
        path,
        pack,
        req.ctx.save_context,
        Some(&mut val),
    )?;
    Ok(val)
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
    let mut val = serde_json::to_value(&batch_res)
        .map_err(|e| CadError::runtime(format!("Failed serializing batch catalog result: {e}")))?;
    if let Some(ctx_v) = rule_pack_ctx::build_context_applied_json(source_file, pack) {
        if let Some(obj) = val.as_object_mut() {
            obj.insert("context_applied".into(), ctx_v);
        }
    }
    rule_pack_ctx::finalize_saved_context_in_json(
        Path::new(req.file),
        pack,
        req.ctx.save_context,
        Some(&mut val),
    )?;
    Ok((batch_res, val))
}

// ---------------------------------------------------------------------------
// Render / PDF / SVG / Tiles: strongly-typed requests & shared validation/routing
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RenderRoute {
    Source,
    Preview,
    Tiles,
    ExportCad,
    SplitFrames { export_pdf: bool },
    Glb,
    Pdf,
    Svg,
    Raster,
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
    pub max_kb: usize,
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
    pub chord_tol: Option<f64>,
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
    pub ctx: ContextOpts<'a>,
}

/// Validate `split_frames` output directory path, format (`jpg|jpeg|pdf`), and PDF crop rejection.
/// Returns `Ok(true)` for PDF split frames and `Ok(false)` for JPEG split frames.
pub fn validate_split_frames_out_and_format(
    out: &str,
    format: Option<&str>,
    has_crop: bool,
) -> Result<bool, CadError> {
    let ext = Path::new(out)
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase());
    if matches!(
        ext.as_deref(),
        Some("pdf" | "jpg" | "jpeg" | "png" | "svg" | "glb")
    ) {
        return Err(CadError::invalid_args(format!(
            "--split-frames expects --out (-o) to be an output directory, not a file path '{out}'; use '-o <dir> --split-frames --format pdf' for per-frame PDFs and <dir>/frames_all.pdf"
        )));
    }
    let export_pdf = match format.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        None | Some("jpg") | Some("jpeg") => false,
        Some("pdf") => true,
        Some(other) => {
            return Err(CadError::invalid_format(format!(
                "--split-frames supports --format jpg|jpeg|pdf (got '{other}')"
            )));
        }
    };
    if export_pdf {
        validate_split_frame_pdf_crop(has_crop)?;
    }
    Ok(export_pdf)
}

/// Validate `format` against non-split, non-tile output extension routing.
pub fn validate_render_format_for_ext(
    ext_lower: Option<&str>,
    format: Option<&str>,
) -> Result<(), CadError> {
    let Some(fmt) = format else {
        return Ok(());
    };
    if matches!(ext_lower, Some("pdf" | "svg" | "glb")) {
        return Err(CadError::invalid_format(
            "--format (png/jpg/jpeg) only applies to raster render output; omit it for .pdf/.svg/.glb",
        ));
    }
    match fmt.trim().to_ascii_lowercase().as_str() {
        "png" | "jpg" | "jpeg" => Ok(()),
        other => Err(CadError::invalid_format(format!(
            "invalid 'format' '{other}' (expected 'png', 'jpg', or 'jpeg')"
        ))),
    }
}

impl<'a> RenderRequest<'a> {
    /// Fail-closed validation and polymorphic route resolution shared by CLI `render` and MCP `cad_render`.
    pub fn validate_and_route(&self) -> Result<RenderRoute, CadError> {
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
        if self.source.is_some() {
            return Ok(RenderRoute::Source);
        }
        if self.preview {
            return Ok(RenderRoute::Preview);
        }
        error_classify::validate_theme_typed(self.theme)?;
        if self.tiles {
            if let Some(fmt) = self.format {
                let low = fmt.trim().to_ascii_lowercase();
                if !matches!(low.as_str(), "png" | "jpg" | "jpeg" | "geojson") {
                    return Err(CadError::unsupported_format_usage(format!(
                        "'{fmt}' (expected 'png', 'jpg', or 'geojson')"
                    )));
                }
            }
            return Ok(RenderRoute::Tiles);
        }
        if self.export_cad_dir.is_some() {
            error_classify::validate_cad_format_typed(self.cad_format)?;
            return Ok(RenderRoute::ExportCad);
        }
        if self.split_frames {
            let export_pdf = validate_split_frames_out_and_format(
                self.out,
                self.format,
                self.bbox.is_some() || self.norm.is_some(),
            )?;
            return Ok(RenderRoute::SplitFrames { export_pdf });
        }
        let ext = Path::new(self.out)
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase());
        validate_render_format_for_ext(ext.as_deref(), self.format)?;
        match ext.as_deref() {
            Some("glb") => Ok(RenderRoute::Glb),
            Some("pdf") => Ok(RenderRoute::Pdf),
            Some("svg") => Ok(RenderRoute::Svg),
            _ => Ok(RenderRoute::Raster),
        }
    }
}

/// Strongly-typed raster / crop render request (eliminates `too_many_arguments` in CLI & MCP).
#[derive(Debug, Clone)]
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
    pub shx_dir: Option<&'a str>,
    pub labels_json: Option<&'a str>,
    pub allow_labels_overwrite: bool,
    pub revclouds: &'a [(f64, f64, f64, f64, [u8; 3])],
    pub layers: Option<&'a [String]>,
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
        if self.split_frames && self.split_frames_pdf {
            validate_split_frame_pdf_crop(self.bbox.is_some() || self.norm.is_some())?;
        } else if let Some((u0, v0, u1, v1)) = self.norm {
            error_classify::validate_norm4_typed(u0, v0, u1, v1)?;
        }
        Ok(())
    }
}

pub fn execute_raster_render(req: &RasterRenderRequest<'_>) -> Result<RasterRenderOutput, CadError> {
    req.validate()?;
    if req.split_frames {
        let res = split_frames_export_with_shx_rs(
            req.file,
            req.out,
            req.layout,
            req.auto_rotate,
            req.theme,
            req.max_px,
            req.max_kb,
            req.split_frames_pdf,
            req.ctb,
            req.font,
            req.grid,
            req.shx_dir,
        )?;
        return Ok(RasterRenderOutput::SplitFrames(res));
    }
    let resolved_bbox = resolve_bbox_or_norm_coords(
        req.file,
        req.layout,
        req.auto_rotate,
        req.bbox,
        req.norm,
        false,
    )?;
    let (outcome, labels) = render_file_with_labels_opts(
        req.file,
        req.out,
        req.layout,
        req.auto_rotate,
        req.theme,
        resolved_bbox,
        req.max_px,
        req.max_kb,
        req.font,
        req.ctb,
        req.grid,
        req.revclouds,
        req.shx_dir,
        req.layers,
        req.labels_json,
        req.allow_labels_overwrite,
    )?;
    Ok(RasterRenderOutput::Image(outcome, labels))
}

/// Strongly-typed PDF render request shared by CLI (`render`/`pdf`) and MCP (`cad_render`/`cad_pdf`).
#[derive(Debug, Clone)]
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
            validate_split_frame_pdf_crop(self.bbox.is_some() || self.norm.is_some())?;
        } else if let Some((u0, v0, u1, v1)) = self.norm {
            error_classify::validate_norm4_typed(u0, v0, u1, v1)?;
        }
        Ok(())
    }
}

pub fn execute_pdf_render(req: &PdfRenderRequest<'_>) -> Result<PdfRenderOutput, CadError> {
    req.validate()?;
    if req.split_frames {
        let res = split_frames_export_rs(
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
        )?;
        return Ok(PdfRenderOutput::SplitFrames(res));
    }
    let bb = resolve_bbox_or_norm_coords(
        req.file,
        req.layout,
        req.auto_rotate,
        req.bbox,
        req.norm,
        req.full_norm_unbounded,
    )?;
    let res = export_pdf_options(
        req.file,
        req.out,
        req.layout,
        req.auto_rotate,
        req.theme,
        bb,
        req.font,
        req.ctb,
        req.grid,
        req.layers,
        req.plot,
        req.stb_layers,
    )?;
    Ok(PdfRenderOutput::Document(res))
}

/// Strongly-typed SVG render request shared by CLI (`render`/`svg`) and MCP (`cad_render`/`cad_svg`).
#[derive(Debug, Clone)]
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
    let resolved_bbox = resolve_bbox_or_norm_coords(
        req.file,
        req.layout,
        req.auto_rotate,
        req.bbox,
        req.norm,
        false,
    )?;
    export_svg_with_font(
        req.file,
        req.out,
        req.layout,
        req.auto_rotate,
        req.theme,
        resolved_bbox,
        req.max_px,
        req.ctb,
        req.layers,
        req.font,
    )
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

/// Shared query flag conflict contract enforced identically by CLI `query` and MCP `cad_query`.
#[derive(Debug, Clone, Copy, Default)]
pub struct QueryFlagSpec<'a> {
    pub has_source: bool,
    pub has_text: bool,
    pub has_like_bbox: bool,
    pub has_instances: bool,
    pub include_blocks: bool,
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
        if self.include_blocks && (!self.has_instances || aggregate) {
            return Err(CadError::invalid_args(
                "`include_blocks` requires `instances` (without `count_only` or `group_by`)",
            ));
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
    pub instances: bool,
    pub line_faces: bool,
    pub mixed_faces: bool,
    pub has_csv_dir: bool,
    pub has_gap_tol: bool,
    pub has_block: bool,
    pub has_source: bool,
    pub unit: Option<&'a str>,
    pub scale: Option<f64>,
    pub gap_tol: Option<f64>,
    pub min_area: Option<f64>,
}

impl<'a> MeasureFlagSpec<'a> {
    /// Validate measure options and return canonical `only` mode (`Some("blocks"|"lengths")`) if set.
    pub fn validate(&self) -> Result<Option<&'static str>, CadError> {
        let only_canon = self.only.and_then(canonical_measure_only);
        if self.only.is_some()
            && (only_canon.is_none()
                || self.loops
                || self.instances
                || self.line_faces
                || self.mixed_faces
                || self.has_csv_dir
                || self.has_gap_tol
                || self.has_block
                || self.has_source
                || self.layout.eq_ignore_ascii_case("all"))
        {
            return Err(CadError::invalid_args(
                "only requires a single layout without other measurement modes",
            ));
        }
        validate_stats_csv_mode(self.has_csv_dir, self.layout, !self.loops && !self.instances)?;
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
    pub include_nonplot_layers: bool,
    pub gap_tol: Option<f64>,
    pub include_occluded: bool,
}

impl<'a> StatsRequest<'a> {
    pub fn validate(&self) -> Result<(), CadError> {
        if self.file.trim().is_empty() {
            return Err(CadError::invalid_args(
                "missing required string argument 'file'",
            ));
        }
        validate_stats_csv_mode(self.csv_dir.is_some(), self.layout, true)?;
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
    req.validate()?;
    let res = stats_impl_with_all_opts(
        req.file,
        req.layout,
        req.auto_rotate,
        req.layer_csv,
        req.bbox,
        req.unit,
        req.scale,
        req.include_nonplot_layers,
        req.gap_tol,
        req.include_occluded,
    )?;
    if let Some(dir) = req.csv_dir {
        crate::batch_frames::write_stats_csv(Path::new(dir), &res)?;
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
// Domain & Write Verbs (Axes / CrossCheck / OverlayCheck / PMI / Diff / Annotate / Health)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct AxesRequest<'a> {
    pub file: &'a str,
    pub layout: &'a str,
    pub auto_rotate: bool,
    pub locate: Option<(f64, f64)>,
    pub ctx: ContextOpts<'a>,
}

pub fn execute_axes(req: AxesRequest<'_>) -> Result<(AxisGrid, Option<AxisLocation>, Value), CadError> {
    let ((grid, located), val) =
        with_command_context(Path::new(req.file), req.ctx, None, |pack| {
            let grid =
                aec::extract_axis_grid_rs_with_pack(req.file, req.layout, req.auto_rotate, Some(pack))?;
            let located = req.locate.and_then(|(x, y)| grid.locate_point(x, y));
            let mut val = serde_json::to_value(&grid)
                .map_err(|e| CadError::runtime(format!("Failed serializing axis grid: {e}")))?;
            if let Some(ref loc) = located {
                if let Some(obj) = val.as_object_mut() {
                    obj.insert(
                        "located".into(),
                        serde_json::to_value(loc).unwrap_or(json!(null)),
                    );
                }
            }
            Ok(((grid, located), val))
        })?;
    Ok((grid, located, val))
}

#[derive(Debug, Clone)]
pub struct CrossCheckRequest<'a> {
    pub file: &'a str,
    pub layout: &'a str,
    pub auto_rotate: bool,
    pub ctx: ContextOpts<'a>,
}

pub fn execute_cross_check(
    req: CrossCheckRequest<'_>,
) -> Result<(CrossCheckReport, Value), CadError> {
    with_command_context(Path::new(req.file), req.ctx, None, |pack| {
        let rep = aec::cross_check_schedule_rs_with_pack(
            req.file,
            req.layout,
            req.auto_rotate,
            Some(pack),
        )?;
        let val = serde_json::to_value(&rep).map_err(|e| {
            CadError::runtime(format!("Failed serializing cross_check result: {e}"))
        })?;
        Ok((rep, val))
    })
}

#[derive(Debug, Clone)]
pub struct OverlayCheckRequest<'a> {
    pub files: &'a [String],
    pub layout: &'a str,
    pub auto_rotate: bool,
    pub base_layers: &'a [String],
    pub other_layers: &'a [String],
    pub clash_tol: f64,
    pub limit: usize,
    pub ctx: ContextOpts<'a>,
}

pub fn execute_overlay_check(
    req: OverlayCheckRequest<'_>,
) -> Result<(OverlayCheckReport, Value), CadError> {
    if req.files.len() < 2 {
        return Err(CadError::invalid_args(
            "'files' must contain at least 2 CAD paths",
        ));
    }
    error_classify::validate_finite_nonneg_typed("--clash-tol", Some(req.clash_tol))?;
    with_command_context(Path::new(&req.files[0]), req.ctx, None, |pack| {
        let rep = aec::overlay_check_rs_with_pack(&aec::OverlayCheckOpts {
            files: req.files,
            layout_arg: req.layout,
            auto_rotate: req.auto_rotate,
            base_layers: req.base_layers,
            other_layers: req.other_layers,
            clash_tol: req.clash_tol,
            limit: req.limit,
            pack: Some(pack),
        })?;
        let val = serde_json::to_value(&rep).map_err(|e| {
            CadError::runtime(format!("Failed serializing overlay_check result: {e}"))
        })?;
        Ok((rep, val))
    })
}

#[derive(Debug, Clone)]
pub struct PmiRequest<'a> {
    pub file: &'a str,
    pub layout: &'a str,
    pub auto_rotate: bool,
    pub ctx: ContextOpts<'a>,
}

pub fn execute_pmi(req: PmiRequest<'_>) -> Result<(PmiReport, Value), CadError> {
    with_command_context(Path::new(req.file), req.ctx, None, |pack| {
        let rep =
            mcad::extract_pmi_rs_with_pack(req.file, req.layout, req.auto_rotate, Some(pack))?;
        let val = serde_json::to_value(&rep)
            .map_err(|e| CadError::runtime(format!("Failed serializing pmi result: {e}")))?;
        Ok((rep, val))
    })
}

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
    crate::with_request_snapshot(req.file_b, || {
        let (res, mut val) = with_command_context(
            Path::new(req.file_b),
            req.ctx,
            Some(VerbKind::Diff),
            |pack| {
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
                let mut val = serde_json::to_value(&res).map_err(|e| {
                    CadError::runtime(format!("Failed serializing diff result: {e}"))
                })?;
                if req.with_axes {
                    attach_axis_locations_to_json_with_pack(
                        &mut val,
                        req.file_b,
                        req.layout,
                        req.auto_rotate,
                        Some(pack),
                    )?;
                }
                Ok((res, val))
            },
        )?;
        // Last step: with_axes, elicitation/context_applied and the saved context are final.
        crate::doc_identity::attach_agent_fields(
            &mut val,
            crate::request_doc_id(req.file_b).as_deref(),
        );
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
    let published = std::cell::Cell::new(false);
    let result = with_command_context(
        Path::new(req.file),
        req.ctx,
        Some(VerbKind::Annotate),
        |_pack| {
            let res = annotate_review_dxf_with_strict_opts(
                req.file,
                req.out,
                req.notes,
                req.include_audit,
                req.layer,
                req.layout,
                req.auto_rotate,
                req.allow_lossy_dwg,
                req.strict_lossless,
            )?;
            published.set(true);
            let val = serde_json::to_value(&res).map_err(|e| {
                CadError::runtime(format!("Failed serializing annotate result: {e}"))
            })?;
            Ok((res, val))
        },
    )
    .map(|(res, mut val)| {
        if let Some(obj) = val.as_object_mut() {
            obj.insert("executed".into(), Value::Bool(true));
        }
        (res, val)
    });
    (result, published.get())
}

#[derive(Debug, Clone)]
pub struct HealthRequest<'a> {
    pub file: &'a str,
    pub layout: &'a str,
    pub auto_rotate: bool,
}

pub fn execute_health(req: HealthRequest<'_>) -> Result<(DrawingHealthReport, Value), CadError> {
    let res = compute_health_rs(req.file, req.layout, req.auto_rotate)?;
    let val = serde_json::to_value(&res)
        .map_err(|e| CadError::runtime(format!("Failed serializing health result: {e}")))?;
    Ok((res, val))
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
}

impl MultiLayoutMeasureAggregator {
    pub fn new(is_loops_mode: bool) -> Self {
        Self {
            is_loops_mode,
            layout_count: 0,
            has_model: false,
            has_paper: false,
            net_area_acc: Some(0.0),
            linear_length_acc: 0.0,
        }
    }

    pub fn push_layout(
        &mut self,
        layout_name: &str,
        net_area: Option<f64>,
        linear_length: Option<f64>,
    ) {
        self.layout_count += 1;
        if layout_name.eq_ignore_ascii_case("Model") {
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

    pub fn into_json(self, layouts_data: Vec<Value>) -> Value {
        let (total_net_area, net_reason) = self.resolved_net_area();
        let (total_linear_length, len_reason) = self.resolved_linear_length();
        let mut val = json!({
            "ok": true,
            "multi_layout": true,
            "active_layout": "all",
            "layout_count": self.layout_count,
            "total_net_area": total_net_area,
            "total_linear_length": total_linear_length,
            "layouts_data": layouts_data,
        });
        if let Some(obj) = val.as_object_mut() {
            if let Some(reason) = net_reason {
                obj.insert(
                    "total_net_area_unavailable_reason".to_string(),
                    Value::String(reason.to_string()),
                );
            }
            if let Some(reason) = len_reason {
                obj.insert(
                    "total_linear_length_unavailable_reason".to_string(),
                    Value::String(reason.to_string()),
                );
            }
        }
        val
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error_classify::CadErrorCode;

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
            max_kb: DEFAULT_RENDER_MAX_KB,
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
            chord_tol: None,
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
            max_kb: 98,
        });
        let err = bad_preview.validate().unwrap_err();
        assert_eq!(err.code(), CadErrorCode::InvalidArgs);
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
        assert_eq!(req.validate_and_route().unwrap(), RenderRoute::Glb);

        // Format rejected for non-raster extensions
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
            RenderRoute::SplitFrames { export_pdf: true }
        );
        // Split-frames PDF rejects bbox/norm crop
        sf.bbox = Some((0.0, 0.0, 10.0, 10.0));
        assert!(sf.validate_and_route().is_err());

        sf.bbox = None;
        sf.format = Some("png");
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

        let bad_unit = MeasureFlagSpec {
            layout: "Model",
            unit: Some("cubit"),
            ..Default::default()
        };
        assert_eq!(bad_unit.validate().unwrap_err().code(), CadErrorCode::InvalidArgs);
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
            include_nonplot_layers: false,
            gap_tol: None,
            include_occluded: false,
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
}
