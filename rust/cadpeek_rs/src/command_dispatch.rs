//! Unified CLI & MCP Command Execution Layer (`command_dispatch`).
//!
//! Eliminates CLI/MCP behavioral drift (`#15`) by providing a single typed Request + Handler
//! execution layer shared by `bin/cadpeek_rs.rs` (Clap adapter) and `mcp_stdio.rs` (JSON-RPC
//! adapter):
//! - Single context/rule-pack transaction wrapper (`resolve_rule_pack_readonly` ->
//!   `enter_active_rule_pack` -> execute -> attach `context_applied` -> persist ONLY on `Ok`)
//! - Identical argument validation (`clash_tol`, `locate`, `files.len() >= 2`, `out` PDF/JPG routing)
//! - Identical JSON payload enrichment (`with_axes`, `located`, `elicitation`, `context_applied`)

use std::path::Path;

use cad_plugin_api::{RulePack, VerbKind};
use serde_json::{json, Value};

use crate::domains::aec::{
    self, AxisGrid, AxisLocation, CrossCheckReport, OverlayCheckReport,
};
use crate::domains::attach_axis_locations_to_json;
use crate::domains::mcad::{self, PmiReport};
use crate::health_annotate::{
    annotate_review_dxf_with_strict_opts, compute_health_rs, AnnotateReviewOutcome,
    DrawingHealthReport, ReviewAnnotation,
};
use crate::topology::{diff_impl_opts_with_theme, DiffOutcome};
use crate::{load_cad_doc_cached, v7_bridge};

/// Shared context resolution & persistence options across CLI and MCP commands.
#[derive(Debug, Clone, Copy, Default)]
pub struct ContextOpts<'a> {
    pub context: Option<&'a str>,
    pub save_context: bool,
}

/// Execute a command inside the canonical read-only rule-pack -> active guard ->
/// post-success context persistence transaction.
///
/// Guarantees failed commands NEVER persist `.maiyulao-context.toml` and that both
/// CLI and MCP attach identical `context_applied` / `saved_context_path` fields.
pub fn with_command_context<T>(
    target_file: &Path,
    ctx: ContextOpts<'_>,
    attach_elicitation_verb: Option<VerbKind>,
    build: impl FnOnce(&RulePack) -> Result<(T, Value), String>,
) -> Result<(T, Value), String> {
    let (source_file, pack) =
        v7_bridge::resolve_rule_pack_readonly(target_file, ctx.context)?;
    let _rule_pack_guard = v7_bridge::enter_active_rule_pack(&pack);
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
            v7_bridge::build_context_applied_json(source_file.as_deref(), &pack),
        ) {
            obj.insert("context_applied".into(), ctx_val);
        }
    }

    v7_bridge::finalize_saved_context_in_json(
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
) -> Result<(), String> {
    if csv_requested && (layout.eq_ignore_ascii_case("all") || !full_stats) {
        return Err(
            "InvalidArgs: CSV export (--csv-dir / csv_dir) requires full statistics for one layout; choose Model or a named layout without loops or instances"
                .into(),
        );
    }
    Ok(())
}

/// Parse a `"x,y"` / `"x y"` point string strictly, returning `InvalidPoint` on malformed input.
pub fn parse_xy_str(pt_str: &str) -> Result<(f64, f64), String> {
    let parts: Vec<&str> = pt_str
        .split(|c: char| c == ',' || c.is_whitespace())
        .filter(|s| !s.is_empty())
        .collect();
    if parts.len() != 2 {
        return Err(format!("InvalidPoint: expected 'x,y', got '{pt_str}'"));
    }
    let x: f64 = parts[0]
        .parse()
        .map_err(|_| format!("InvalidPoint: non-numeric x in '{pt_str}'"))?;
    let y: f64 = parts[1]
        .parse()
        .map_err(|_| format!("InvalidPoint: non-numeric y in '{pt_str}'"))?;
    if !x.is_finite() || !y.is_finite() {
        return Err(format!("InvalidPoint: non-finite coordinate in '{pt_str}'"));
    }
    Ok((x, y))
}

#[derive(Debug, Clone)]
pub struct AxesRequest<'a> {
    pub file: &'a str,
    pub layout: &'a str,
    pub auto_rotate: bool,
    pub locate: Option<(f64, f64)>,
    pub ctx: ContextOpts<'a>,
}

pub fn execute_axes(req: AxesRequest<'_>) -> Result<(AxisGrid, Option<AxisLocation>, Value), String> {
    let ((grid, located), val) =
        with_command_context(Path::new(req.file), req.ctx, None, |_pack| {
            let grid = aec::extract_axis_grid_rs(req.file, req.layout, req.auto_rotate)?;
            let located = req.locate.and_then(|(x, y)| grid.locate_point(x, y));
            let mut val = serde_json::to_value(&grid)
                .map_err(|e| format!("Failed serializing axis grid: {e}"))?;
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

pub fn execute_cross_check(req: CrossCheckRequest<'_>) -> Result<(CrossCheckReport, Value), String> {
    with_command_context(Path::new(req.file), req.ctx, None, |_pack| {
        let rep = aec::cross_check_schedule_rs(req.file, req.layout, req.auto_rotate)?;
        let val = serde_json::to_value(&rep)
            .map_err(|e| format!("Failed serializing cross_check result: {e}"))?;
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
) -> Result<(OverlayCheckReport, Value), String> {
    if req.files.len() < 2 {
        return Err("InvalidArgs: 'files' must contain at least 2 CAD paths".to_string());
    }
    crate::error_classify::validate_finite_nonneg("--clash-tol", Some(req.clash_tol))?;
    with_command_context(Path::new(&req.files[0]), req.ctx, None, |_pack| {
        let rep = aec::overlay_check_rs(
            req.files,
            req.layout,
            req.auto_rotate,
            req.base_layers,
            req.other_layers,
            req.clash_tol,
            req.limit,
        )?;
        let val = serde_json::to_value(&rep)
            .map_err(|e| format!("Failed serializing overlay_check result: {e}"))?;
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

pub fn execute_pmi(req: PmiRequest<'_>) -> Result<(PmiReport, Value), String> {
    with_command_context(Path::new(req.file), req.ctx, None, |_pack| {
        let rep = mcad::extract_pmi_rs(req.file, req.layout, req.auto_rotate)?;
        let val = serde_json::to_value(&rep)
            .map_err(|e| format!("Failed serializing pmi result: {e}"))?;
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
pub fn execute_diff(req: DiffRequest<'_>) -> Result<(DiffOutcome, Value), String> {
    crate::with_request_snapshot(req.file_b, || {
        let (res, mut val) = with_command_context(
            Path::new(req.file_b),
            req.ctx,
            Some(VerbKind::Diff),
            |_pack| {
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
                let mut val = serde_json::to_value(&res)
                    .map_err(|e| format!("Failed serializing diff result: {e}"))?;
                if req.with_axes {
                    attach_axis_locations_to_json(&mut val, req.file_b, req.layout, req.auto_rotate)?;
                }
                Ok((res, val))
            },
        )?;
        // Last step: with_axes, elicitation/context_applied and the saved context are final.
        crate::doc_identity::attach_agent_fields(&mut val, crate::request_doc_id(req.file_b).as_deref());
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
) -> Result<(AnnotateReviewOutcome, Value), String> {
    execute_annotate_with_status(req).0
}

/// [`execute_annotate`] that also reports whether the annotated drawing was published:
/// a failure after publication (such as saving the context) still wrote the output.
/// A successful result ends with `"executed": true`.
pub fn execute_annotate_with_status(
    req: AnnotateRequest<'_>,
) -> (Result<(AnnotateReviewOutcome, Value), String>, bool) {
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
            let val = serde_json::to_value(&res)
                .map_err(|e| format!("Failed serializing annotate result: {e}"))?;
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

pub fn execute_health(req: HealthRequest<'_>) -> Result<(DrawingHealthReport, Value), String> {
    let res = compute_health_rs(req.file, req.layout, req.auto_rotate)?;
    let val = serde_json::to_value(&res)
        .map_err(|e| format!("Failed serializing health result: {e}"))?;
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

    pub fn push_layout(&mut self, layout_name: &str, net_area: Option<f64>, linear_length: Option<f64>) {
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
