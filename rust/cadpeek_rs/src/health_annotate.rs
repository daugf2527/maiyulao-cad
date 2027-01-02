//! Drawing Engineering Hygiene & Non-Destructive AI Review Annotator (`health` / `annotate`).
//!
//! Pure-Rust, zero-new-dependency objective hygiene reporter and non-destructive
//! DWG/DXF revision-cloud annotator powered by `acadrust`.

use crate::fidelity_ext::resolve_external_image_path;
use crate::render::compute_robust_bbox_for_doc;
use crate::topology::{audit_doc, AuditOutcome};
use crate::{
    build_layer_states, detect_ucs_deg, entity_is_visible, inspect_impl,
    resolve_active_layout, InspectOutput,
};
use acadrust::entities::ExtendedEntityData;
use acadrust::objects::ObjectType;
use acadrust::{
    CadDocument, Color, EntityType, Layer, Line, LwPolyline, Text, Vector2, Vector3,
};
use serde::{Deserialize, Serialize};
use std::f64::consts::TAU;
#[cfg(test)]
use std::fs;
use std::path::Path;

pub use crate::writeback::sanitize_doc_for_dwg_write;
use crate::writeback::{
    enforce_writeback_publication_gate, prepare_document_for_write, publish_document_checked_typed,
    same_review, same_target_path, verify_doc_settings, writeback_fidelity_report,
    PreflightOptions, PublishMode, SourceGuard,
};
#[cfg(test)]
use crate::writeback::{publish_annotation, writeback_differences};
use crate::writeback::spec_audit::{
    NameRule, ILLEGAL_SYMBOL_CHARS, SYMBOL_LEN_EXTNAMES, SYMBOL_LEN_LEGACY,
};

// ===========================================================================
// 1. DRAWING ENGINEERING HYGIENE (`compute_health_rs`)
// ===========================================================================

#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
pub struct HealthFinding {
    pub code: String,
    pub severity: String,
    pub count: usize,
    pub message: String,
    pub recommendation: String,
}

#[derive(Serialize, Clone, Debug)]
pub struct DrawingHealthReport {
    pub ok: bool,
    pub file: String,
    pub layout: String,
    pub status: String,
    pub finding_count: usize,
    pub critical_count: usize,
    pub warning_count: usize,
    pub info_count: usize,
    pub visible_entities: usize,
    pub text_count: usize,
    pub table_count: usize,
    pub needs_oda_fallback: bool,
    pub findings: Vec<HealthFinding>,
    pub summary: String,
    #[serde(default)]
    pub has_title_block: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub paper_title_block_layouts: Vec<String>,
    #[serde(default)]
    pub missing_shx_fonts: Vec<String>,
    #[serde(default)]
    pub advisories: Vec<String>,
    /// On a `--bbox` / `--layers` filtered report: the fields and finding codes still counted
    /// over the whole active layout instead of the filtered scope. Omitted when unfiltered.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub unfiltered_scope: Vec<&'static str>,
}

/// Report fields / finding codes a filtered health report still counts over the whole layout.
const FILTERED_HEALTH_WHOLE_LAYOUT_SCOPE: [&str; 4] = [
    "table_count",
    "MISSING_XREFS",
    "MISSING_EXTERNAL_IMAGES",
    "UNEXPLODED_PROXY_WITHOUT_GRAPHICS",
];

struct HealthInputs<'a> {
    file: &'a str,
    layout: &'a str,
    visible_entities: usize,
    text_count: usize,
    table_count: usize,
    has_bbox: bool,
    has_title_block: bool,
    paper_title_block_layouts: Vec<&'a str>,
    design_notes_empty: bool,
    needs_oda_fallback: bool,
    oda_fallback_reason: Option<&'a str>,
    overridden_dim_count: usize,
    missing_xref_names: Vec<&'a str>,
    missing_image_count: usize,
    layer_zero_count: usize,
    missing_shx_fonts: Vec<String>,
    zero_length_count: usize,
    unexploded_proxy_count: usize,
}

fn evaluate_health_inputs(inputs: &HealthInputs<'_>) -> DrawingHealthReport {
    let mut findings: Vec<HealthFinding> = Vec::new();
    let mut advisories: Vec<String> = Vec::new();

    if inputs.visible_entities == 0 {
        findings.push(HealthFinding {
            code: "UNBOUND_EMPTY_DRAWING".to_string(),
            severity: "critical".to_string(),
            count: 0,
            message: "Active layout contains 0 visible entities.".to_string(),
            recommendation: "Inspect another layout (e.g. PaperSpace/Model) or verify the source CAD file is not empty/all-frozen.".to_string(),
        });
    } else {
        if inputs.overridden_dim_count > 0 {
            findings.push(HealthFinding {
                code: "OVERRIDDEN_DIMENSIONS".to_string(),
                severity: if inputs.overridden_dim_count >= 3 {
                    "critical"
                } else {
                    "warning"
                }
                .to_string(),
                count: inputs.overridden_dim_count,
                message: format!(
                    "{} dimension(s) have displayed text disagreeing with CAD geometry.",
                    inputs.overridden_dim_count
                ),
                recommendation: "Run `audit` to locate overridden dimensions and restore associative measurement text (`<>`).".to_string(),
            });
        }

        if !inputs.missing_xref_names.is_empty() {
            let cnt = inputs.missing_xref_names.len();
            let sample = inputs
                .missing_xref_names
                .iter()
                .take(4)
                .copied()
                .collect::<Vec<_>>()
                .join(", ");
            findings.push(HealthFinding {
                code: "MISSING_XREFS".to_string(),
                severity: "critical".to_string(),
                count: cnt,
                message: format!("{cnt} external reference(s) could not be resolved ({sample})."),
                recommendation: "Bind missing XREFs or place referenced DWG/DXF files beside the host drawing.".to_string(),
            });
        }

        if inputs.missing_image_count > 0 {
            findings.push(HealthFinding {
                code: "MISSING_EXTERNAL_IMAGES".to_string(),
                severity: "warning".to_string(),
                count: inputs.missing_image_count,
                message: format!(
                    "{} referenced raster IMAGE / UNDERLAY file(s) not found on disk.",
                    inputs.missing_image_count
                ),
                recommendation: "Place referenced raster images / PDF underlays beside the drawing or bind/embed them.".to_string(),
            });
        }

        if inputs.zero_length_count > 0 {
            findings.push(HealthFinding {
                code: "ZERO_LENGTH_ENTITIES".to_string(),
                severity: "warning".to_string(),
                count: inputs.zero_length_count,
                message: format!(
                    "{} zero-length or degenerate geometric entity(s) detected.",
                    inputs.zero_length_count
                ),
                recommendation: "Purge/remove zero-length lines, arcs, or degenerate polylines (`OVERKILL`).".to_string(),
            });
        }

        if inputs.unexploded_proxy_count > 0 {
            findings.push(HealthFinding {
                code: "UNEXPLODED_PROXY_WITHOUT_GRAPHICS".to_string(),
                severity: "warning".to_string(),
                count: inputs.unexploded_proxy_count,
                message: format!(
                    "{} proxy/custom entity(s) lack embedded fallback graphics.",
                    inputs.unexploded_proxy_count
                ),
                recommendation: "Explode custom proxy objects in the authoring CAD application or enable proxy graphics saving.".to_string(),
            });
        }

        if !inputs.missing_shx_fonts.is_empty() {
            let sample = inputs
                .missing_shx_fonts
                .iter()
                .take(6)
                .cloned()
                .collect::<Vec<_>>()
                .join(", ");
            advisories.push(format!("missing_shx_fonts: {sample}"));
            findings.push(HealthFinding {
                code: "MISSING_SHX_FONTS".to_string(),
                severity: "info".to_string(),
                count: inputs.missing_shx_fonts.len(),
                message: format!(
                    "{} referenced SHX font file(s) not found on disk ({sample}); text rendering falls back to system TTF.",
                    inputs.missing_shx_fonts.len()
                ),
                recommendation: "Provide `--shx-dir` or install referenced `.shx` fonts for exact glyph fidelity.".to_string(),
            });
        }

        if inputs.needs_oda_fallback {
            let reason = inputs.oda_fallback_reason.unwrap_or("3D/proprietary entities");
            advisories.push(format!("needs_oda_fallback: {reason}"));
            findings.push(HealthFinding {
                code: "PROPRIETARY_OR_3D_FALLBACK".to_string(),
                severity: "info".to_string(),
                count: 1,
                message: format!("Drawing includes proprietary/3D geometry ({reason}); parser advisory only."),
                recommendation: "Use ODA File Converter or AutoCAD if full 3D ACIS/custom-object fidelity is required.".to_string(),
            });
        }

        if !inputs.has_title_block && inputs.paper_title_block_layouts.is_empty() && inputs.text_count >= 20 {
            advisories.push("no_title_block_detected".to_string());
            findings.push(HealthFinding {
                code: "MISSING_TITLE_BLOCK".to_string(),
                severity: "info".to_string(),
                count: 1,
                message: format!(
                    "No standard title block detected among {} text annotations (advisory).",
                    inputs.text_count
                ),
                recommendation: "Optional: verify sheet border/title block attributes if this drawing is a plotted sheet.".to_string(),
            });
        }

        if inputs.design_notes_empty && inputs.text_count >= 20 {
            advisories.push("no_design_notes_block".to_string());
            findings.push(HealthFinding {
                code: "MISSING_DESIGN_NOTES".to_string(),
                severity: "info".to_string(),
                count: 1,
                message: format!(
                    "No structured general-notes block identified among {} text annotations (advisory).",
                    inputs.text_count
                ),
                recommendation: "Optional: include a general notes / specification block if required by drawing conventions.".to_string(),
            });
        }

        if inputs.visible_entities >= 50
            && inputs.layer_zero_count * 100 > inputs.visible_entities * 75
        {
            let pct = (inputs.layer_zero_count as f64) * 100.0 / (inputs.visible_entities as f64);
            findings.push(HealthFinding {
                code: "HEAVY_LAYER_ZERO".to_string(),
                severity: "warning".to_string(),
                count: inputs.layer_zero_count,
                message: format!(
                    "{pct:.1}% of visible entities ({}/{}) are placed on layer \"0\".",
                    inputs.layer_zero_count, inputs.visible_entities
                ),
                recommendation: "Organize entities onto semantic layers instead of putting most geometry on layer 0.".to_string(),
            });
        }

        if !inputs.has_bbox {
            findings.push(HealthFinding {
                code: "UNBOUND_ENTITY_EXTENTS".to_string(),
                severity: "info".to_string(),
                count: inputs.visible_entities,
                message: "Visible entities yielded no finite 2D bounding box.".to_string(),
                recommendation: "Check for degenerate/zero-extent entities or entities placed far from origin.".to_string(),
            });
        }
    }

    let critical_count = findings.iter().filter(|f| f.severity == "critical").count();
    let warning_count = findings.iter().filter(|f| f.severity == "warning").count();
    let info_count = findings.iter().filter(|f| f.severity == "info").count();
    let finding_count = findings.len();
    let status = if inputs.visible_entities == 0 {
        "empty"
    } else if critical_count > 0 {
        "critical"
    } else if warning_count > 0 {
        "warning"
    } else if info_count > 0 {
        "advisory"
    } else {
        "clean"
    }
    .to_string();

    let summary = if findings.is_empty() {
        "Clean: no engineering hygiene findings detected.".to_string()
    } else {
        let codes = findings
            .iter()
            .map(|f| f.code.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        format!(
            "{finding_count} hygiene finding(s) (critical={critical_count}, warning={warning_count}, info={info_count}) [{codes}]"
        )
    };

    DrawingHealthReport {
        ok: true,
        file: inputs.file.to_string(),
        layout: inputs.layout.to_string(),
        status,
        finding_count,
        critical_count,
        warning_count,
        info_count,
        visible_entities: inputs.visible_entities,
        text_count: inputs.text_count,
        table_count: inputs.table_count,
        needs_oda_fallback: inputs.needs_oda_fallback,
        findings,
        summary,
        has_title_block: inputs.has_title_block,
        paper_title_block_layouts: inputs.paper_title_block_layouts.iter().map(|s| s.to_string()).collect(),
        missing_shx_fonts: inputs.missing_shx_fonts.clone(),
        advisories,
        unfiltered_scope: Vec::new(),
    }
}

fn resolve_external_asset_exists(raw_path: &str, host_path: &Path) -> bool {
    let trimmed = raw_path.trim();
    if trimmed.is_empty() {
        return false;
    }
    if resolve_external_image_path(trimmed, host_path).is_some() {
        return true;
    }
    let normalized = trimmed.replace('\\', "/");
    let raw_p = Path::new(&normalized);
    if raw_p.is_file() {
        return true;
    }
    let parent_dir = host_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    if parent_dir.join(raw_p).is_file() {
        return true;
    }
    if let Some(basename) = normalized.rsplit('/').find(|seg| !seg.is_empty()) {
        if parent_dir.join(basename).is_file() {
            return true;
        }
        for sub in ["images", "Images", "img", "assets", "underlays", "pdf", "xrefs"] {
            if parent_dir.join(sub).join(basename).is_file() {
                return true;
            }
        }
    }
    false
}

struct DocHygieneCounts {
    missing_image_count: usize,
    zero_length_count: usize,
    filtered_zero_length_count: usize,
    unexploded_proxy_count: usize,
    missing_shx_fonts: Vec<String>,
}

struct DocHygieneOpts<'a> {
    cached: &'a crate::CachedCadDoc,
    host_path: &'a Path,
    layout_arg: &'a str,
    kept_handles: Option<&'a std::collections::HashSet<String>>,
    precomputed_missing_shx: Option<&'a [String]>,
}

#[inline]
fn is_zero_length_entity(e: &EntityType) -> bool {
    match e {
        EntityType::Line(ln) => {
            (ln.end.x - ln.start.x)
                .hypot(ln.end.y - ln.start.y)
                .hypot(ln.end.z - ln.start.z)
                < 1e-6
        }
        EntityType::Circle(c) => c.radius.abs() < 1e-6,
        EntityType::Arc(a) => a.radius.abs() < 1e-6,
        EntityType::LwPolyline(lp) => lp.vertices.len() < 2,
        EntityType::Polyline2D(p2) => p2.vertices.len() < 2,
        _ => false,
    }
}

fn collect_doc_hygiene_counts(opts: &DocHygieneOpts<'_>) -> DocHygieneCounts {
    let doc = &opts.cached.doc;
    let layer_states = opts.cached.layer_states();
    let ents: Vec<&EntityType> = match resolve_active_layout(doc, opts.layout_arg, layer_states) {
        Ok((_name, _h, list, _summaries)) => list,
        Err(_) => doc.entities().collect(),
    };

    let decode_ctx = &opts.cached.decode_ctx;
    let mut missing_image_count = 0usize;
    let mut zero_length_count = 0usize;
    let mut filtered_zero_length_count = 0usize;
    let mut unexploded_proxy_count = 0usize;

    for e in ents {
        if !entity_is_visible(e, layer_states) {
            continue;
        }
        match e {
            EntityType::RasterImage(img) => {
                let mut raw = img.file_path.trim().to_string();
                if raw.is_empty() {
                    if let Some(dh) = img.definition_handle {
                        if let Some(ObjectType::ImageDefinition(def)) = doc.objects.get(&dh) {
                            raw = def.file_name.trim().to_string();
                        }
                    }
                }
                if !resolve_external_asset_exists(&raw, opts.host_path) {
                    missing_image_count += 1;
                }
            }
            EntityType::Underlay(ul) => {
                let raw = doc
                    .objects
                    .get(&ul.definition_handle)
                    .and_then(|o| match o {
                        ObjectType::UnderlayDefinition(def) => {
                            Some(def.file_path.trim().to_string())
                        }
                        _ => None,
                    })
                    .unwrap_or_default();
                if !resolve_external_asset_exists(&raw, opts.host_path) {
                    missing_image_count += 1;
                }
            }
            EntityType::Line(_)
            | EntityType::Circle(_)
            | EntityType::Arc(_)
            | EntityType::LwPolyline(_)
            | EntityType::Polyline2D(_) => {
                if is_zero_length_entity(e) {
                    zero_length_count += 1;
                    if let Some(kept) = opts.kept_handles {
                        let h_hex = format!("{:X}", e.common().handle.value());
                        if kept.contains(&h_hex) {
                            filtered_zero_length_count += 1;
                        }
                    }
                }
            }
            EntityType::Unknown(_) => {
                let has_gfx = crate::fidelity_ext::extract_proxy_fallback_with_ctx(e, decode_ctx)
                    .map(|pf| {
                        !pf.is_placeholder && (!pf.polylines.is_empty() || !pf.texts.is_empty())
                    })
                    .unwrap_or(false);
                if !has_gfx {
                    unexploded_proxy_count += 1;
                }
            }
            EntityType::Extended(ext) => {
                if matches!(ext.data, ExtendedEntityData::Proxy(_)) {
                    let has_gfx =
                        crate::fidelity_ext::extract_proxy_fallback_with_ctx(e, decode_ctx)
                            .map(|pf| {
                                !pf.is_placeholder
                                    && (!pf.polylines.is_empty() || !pf.texts.is_empty())
                            })
                            .unwrap_or(false);
                    if !has_gfx {
                        unexploded_proxy_count += 1;
                    }
                }
            }
            _ => {}
        }
    }

    let missing_shx_fonts = match opts.precomputed_missing_shx {
        Some(fonts) => fonts.to_vec(),
        None => crate::shx_font::find_missing_shx_fonts_with_registry(
            doc,
            &decode_ctx.shx_registry,
        ),
    };
    DocHygieneCounts {
        missing_image_count,
        zero_length_count,
        filtered_zero_length_count,
        unexploded_proxy_count,
        missing_shx_fonts,
    }
}

fn paper_titles(inspect: &InspectOutput) -> Vec<&str> {
    inspect.paper_layouts_summary.iter()
        .filter(|p| p.title_block.is_some())
        .map(|p| p.name.as_str())
        .collect()
}

fn design_notes_missing(inspect: &InspectOutput) -> bool {
    inspect.design_notes.is_empty()
        && inspect.paper_layouts_summary.iter().all(|p| p.design_notes_count == 0)
}

fn evaluate_health_from_inspect(
    file: &str,
    inspect: &InspectOutput,
    audit: Option<&AuditOutcome>,
    hygiene: &DocHygieneCounts,
    layers: &[String],
) -> DrawingHealthReport {
    let missing_xref_names: Vec<&str> = inspect
        .xref_status
        .iter()
        .filter(|x| !x.found)
        .map(|x| x.block_name.as_str())
        .collect();
    let layer_zero_count = if layers.is_empty() || layers.iter().any(|l| l.trim() == "0") {
        inspect.layers_counts.get("0").copied().unwrap_or(0)
    } else {
        0
    };
    let overridden_dim_count = audit
        .as_ref()
        .map(|a| {
            a.dim_anomalies
                .iter()
                .filter(|d| d.severity != "info" && d.severity != "low")
                .count()
        })
        .unwrap_or(0);
    let table_count = inspect.grid_tables.len() + inspect.native_tables.len();

    let inputs = HealthInputs {
        file,
        layout: &inspect.active_layout,
        visible_entities: inspect.visible_entities,
        text_count: inspect.texts.len(),
        table_count,
        has_bbox: inspect.bbox.is_some(),
        has_title_block: inspect.title_block.is_some(),
        paper_title_block_layouts: paper_titles(inspect),
        design_notes_empty: design_notes_missing(inspect),
        needs_oda_fallback: inspect.needs_oda_fallback,
        oda_fallback_reason: inspect.oda_fallback_reason.as_deref(),
        overridden_dim_count,
        missing_xref_names,
        missing_image_count: hygiene.missing_image_count,
        layer_zero_count,
        missing_shx_fonts: hygiene.missing_shx_fonts.clone(),
        zero_length_count: hygiene.zero_length_count,
        unexploded_proxy_count: hygiene.unexploded_proxy_count,
    };
    let mut report = evaluate_health_inputs(&inputs);
    if let Some(a) = audit {
        if a.drawing_regime == "schematic_or_diagram" {
            report.advisories.push("drawing_regime:schematic_or_diagram".to_string());
        }
        if a.dim_anchor_anomalies_total > 0 {
            report.advisories.push(format!(
                "dim_anchor_anomalies:{}",
                a.dim_anchor_anomalies_total
            ));
        }
        if a.dim_chain_anomalies_total > 0 {
            report.advisories.push(format!(
                "dim_chain_anomalies:{}",
                a.dim_chain_anomalies_total
            ));
        }
    }
    report
}

/// Evaluate objective CAD drawing engineering hygiene findings without subjective scoring.
pub fn compute_health_rs(
    path_str: &str,
    layout_arg: &str,
    auto_rotate: bool,
) -> Result<DrawingHealthReport, crate::CadError> {
    compute_health_filtered_rs(path_str, layout_arg, auto_rotate, None, &[])
}

pub fn compute_health_filtered_rs(
    path_str: &str,
    layout_arg: &str,
    auto_rotate: bool,
    bbox_filter: Option<[f64; 4]>,
    layers: &[String],
) -> Result<DrawingHealthReport, crate::CadError> {
    health_for_scope(path_str, layout_arg, auto_rotate, bbox_filter, layers, None)
}

/// Options for [`health_for_scope_with_precomputed`], allowing callers to inject already
/// computed [`InspectOutput`] and [`crate::scene_ir::NormalizedScene`] instances.
pub(crate) struct HealthScopeOpts<'a> {
    pub(crate) path_str: &'a str,
    pub(crate) layout_arg: &'a str,
    pub(crate) auto_rotate: bool,
    pub(crate) bbox_filter: Option<[f64; 4]>,
    pub(crate) layers: &'a [String],
    pub(crate) existing_audit: Option<&'a AuditOutcome>,
    pub(crate) precomputed_inspect: Option<&'a InspectOutput>,
    pub(crate) precomputed_scene: Option<&'a std::sync::Arc<crate::scene_ir::NormalizedScene>>,
}

/// Options for [`audit_with_health_and_context`].
pub(crate) struct AuditWithHealthOpts<'a> {
    pub(crate) path_str: &'a str,
    pub(crate) layout_arg: &'a str,
    pub(crate) auto_rotate: bool,
    pub(crate) bbox_filter: Option<[f64; 4]>,
    pub(crate) layers: &'a [String],
    pub(crate) gap_tol: Option<f64>,
}

/// Result of [`audit_with_health_and_context`] carrying the shared `InspectOutput` and
/// optional `NormalizedScene` alongside the audit outcome and health report.
pub(crate) struct AuditWithHealthContext {
    pub(crate) audit: AuditOutcome,
    pub(crate) health: DrawingHealthReport,
    pub(crate) inspect: Option<std::sync::Arc<InspectOutput>>,
    pub(crate) scene: Option<std::sync::Arc<crate::scene_ir::NormalizedScene>>,
}

/// Both transports compute health from the same audit before truncating its output.
pub fn audit_with_health(
    path_str: &str,
    layout_arg: &str,
    auto_rotate: bool,
    bbox_filter: Option<[f64; 4]>,
    layers: &[String],
    gap_tol: Option<f64>,
) -> Result<(AuditOutcome, DrawingHealthReport), crate::CadError> {
    let ctx = audit_with_health_and_context(&AuditWithHealthOpts {
        path_str,
        layout_arg,
        auto_rotate,
        bbox_filter,
        layers,
        gap_tol,
    })?;
    Ok((ctx.audit, ctx.health))
}

/// Run core topological audit + engineering health while sharing a single `InspectOutput`
/// (and any request-scoped `NormalizedScene`) with downstream audit domain enrichers.
pub(crate) fn audit_with_health_and_context(
    opts: &AuditWithHealthOpts<'_>,
) -> Result<AuditWithHealthContext, crate::CadError> {
    let audit = crate::topology::audit_impl_opts_with_gap_tol(
        opts.path_str,
        opts.layout_arg,
        opts.auto_rotate,
        opts.bbox_filter,
        opts.layers,
        opts.gap_tol,
    )?;
    let include_occluded = !(opts.bbox_filter.is_none() && opts.layers.is_empty());
    let scene = crate::doc_loader::request_cached_scene(
        opts.path_str,
        &audit.active_layout,
        opts.auto_rotate,
    );
    let inspect = if let Some(cached_ins) = crate::inspect_engine::request_cached_inspect(
        opts.path_str,
        &audit.active_layout,
        opts.auto_rotate,
        include_occluded,
    ) {
        cached_ins
    } else {
        let ins = std::sync::Arc::new(if include_occluded {
            crate::inspect_impl_with_opts(
                opts.path_str,
                &audit.active_layout,
                opts.auto_rotate,
                true,
            )?
        } else {
            inspect_impl(opts.path_str, &audit.active_layout, opts.auto_rotate)?
        });
        crate::inspect_engine::record_request_inspect(
            opts.path_str,
            &audit.active_layout,
            opts.auto_rotate,
            include_occluded,
            &ins,
        );
        ins
    };
    let health = health_for_scope_with_precomputed(&HealthScopeOpts {
        path_str: opts.path_str,
        layout_arg: &audit.active_layout,
        auto_rotate: opts.auto_rotate,
        bbox_filter: opts.bbox_filter,
        layers: opts.layers,
        existing_audit: Some(&audit),
        precomputed_inspect: Some(inspect.as_ref()),
        precomputed_scene: scene.as_ref(),
    })?;
    crate::cad_flow_step!(
        "audit.run",
        format!(
            "{},layout={}",
            crate::cad_trace::compact_path(opts.path_str),
            audit.active_layout
        ),
        format!(
            "status={},findings={},dim_anom={}",
            health.status,
            health.finding_count,
            audit.dim_anomalies.len()
        )
    );
    Ok(AuditWithHealthContext {
        audit,
        health,
        inspect: Some(inspect),
        scene,
    })
}

fn health_for_scope(
    path_str: &str,
    layout_arg: &str,
    auto_rotate: bool,
    bbox_filter: Option<[f64; 4]>,
    layers: &[String],
    existing: Option<&AuditOutcome>,
) -> Result<DrawingHealthReport, crate::CadError> {
    health_for_scope_with_precomputed(&HealthScopeOpts {
        path_str,
        layout_arg,
        auto_rotate,
        bbox_filter,
        layers,
        existing_audit: existing,
        precomputed_inspect: None,
        precomputed_scene: None,
    })
}

pub(crate) fn health_for_scope_with_precomputed(
    opts: &HealthScopeOpts<'_>,
) -> Result<DrawingHealthReport, crate::CadError> {
    let path_str = opts.path_str;
    let layout_arg = opts.layout_arg;
    let auto_rotate = opts.auto_rotate;
    let bbox_filter = opts.bbox_filter;
    let layers = opts.layers;
    let existing = opts.existing_audit;

    let include_occluded = !(bbox_filter.is_none() && layers.is_empty());
    let owned_inspect: std::sync::Arc<InspectOutput>;
    let inspect: &InspectOutput = if let Some(ins) = opts.precomputed_inspect {
        ins
    } else if let Some(cached_ins) = crate::inspect_engine::request_cached_inspect(
        path_str,
        layout_arg,
        auto_rotate,
        include_occluded,
    ) {
        owned_inspect = cached_ins;
        &owned_inspect
    } else {
        let ins = std::sync::Arc::new(if include_occluded {
            crate::inspect_impl_with_opts(path_str, layout_arg, auto_rotate, true)?
        } else {
            inspect_impl(path_str, layout_arg, auto_rotate)?
        });
        crate::inspect_engine::record_request_inspect(
            path_str,
            layout_arg,
            auto_rotate,
            include_occluded,
            &ins,
        );
        owned_inspect = ins;
        &owned_inspect
    };

    let p = Path::new(path_str);
    let cached = crate::doc_loader::load_cad_doc_cached_typed(path_str)?;
    let doc = &cached.doc;
    // Health only reads dimension anomalies and drawing regime, both determined
    // before gap repair. Preserve standalone health's best-effort fallback.
    let standalone = if existing.is_none() && inspect.visible_entities > 0 {
        crate::topology::audit_doc_filtered_with_source(
            doc,
            Some(p),
            layout_arg,
            auto_rotate,
            None,
            bbox_filter,
            layers,
        )
        .ok()
    } else {
        None
    };
    let audit = existing.or(standalone.as_ref()).filter(|_| inspect.visible_entities > 0);

    let request_scene = if opts.precomputed_scene.is_none() {
        crate::doc_loader::request_cached_scene(path_str, layout_arg, auto_rotate)
    } else {
        None
    };
    let active_scene = opts.precomputed_scene.or(request_scene.as_ref());
    let precomputed_missing_shx = active_scene.map(|s| s.missing_shx_fonts.as_slice());

    let nb = bbox_filter.map(|[x0, y0, x1, y1]| [x0.min(x1), y0.min(y1), x0.max(x1), y0.max(y1)]);
    // Identity bbox covering the full drawing extents with no layer filter MUST produce
    // the exact same health report as unfiltered health (#5.12).
    let is_identity_bbox = layers.is_empty()
        && nb.is_some_and(|b| {
            inspect
                .extents_bbox
                .as_ref()
                .or(inspect.bbox.as_ref())
                .is_some_and(|ext| {
                    b[0] <= ext.xmin && b[1] <= ext.ymin && b[2] >= ext.xmax && b[3] >= ext.ymax
                })
        });
    if (bbox_filter.is_none() && layers.is_empty()) || is_identity_bbox {
        let hygiene = collect_doc_hygiene_counts(&DocHygieneOpts {
            cached: cached.as_ref(),
            host_path: p,
            layout_arg,
            kept_handles: None,
            precomputed_missing_shx,
        });
        return Ok(evaluate_health_from_inspect(
            path_str,
            inspect,
            audit,
            &hygiene,
            layers,
        ));
    }

    // Filter the EXACT SAME top-level entity population (`inspect.entity_rows`) and
    // top-level zero-length hygiene criteria as unfiltered `health`, so switching between
    // filtered and unfiltered views never double-counts expanded block children (#5.12).
    let layer_set: std::collections::HashSet<String> = layers
        .iter()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect();
    let mut vis_filtered = 0usize;
    let mut layer_zero_filtered = 0usize;
    let mut kept_handles: std::collections::HashSet<String> = std::collections::HashSet::new();
    for row in &inspect.entity_rows {
        let ly = &row.layer;
        if !layer_set.is_empty() && !layer_set.contains(&ly.to_ascii_lowercase()) {
            continue;
        }
        if let Some(b) = nb {
            if row.xmax < b[0] || row.xmin > b[2] || row.ymax < b[1] || row.ymin > b[3] {
                continue;
            }
        }
        vis_filtered += 1;
        if ly == "0" {
            layer_zero_filtered += 1;
        }
        kept_handles.insert(row.handle.clone());
    }
    let text_filtered = inspect
        .texts
        .iter()
        .filter(|t| {
            if !layer_set.is_empty() && !layer_set.contains(&t.layer.to_ascii_lowercase()) {
                return false;
            }
            if let Some(b) = nb {
                if let Some(vb) = t.visual_bbox {
                    if vb[2] < b[0] || vb[0] > b[2] || vb[3] < b[1] || vb[1] > b[3] {
                        return false;
                    }
                } else if t.x < b[0] || t.x > b[2] || t.y < b[1] || t.y > b[3] {
                    return false;
                }
            }
            true
        })
        .count();
    // Single-pass hygiene scan computing missing images, proxies, missing SHX fonts, and
    // zero-length entities strictly among surviving top-level layout entities (#5.12).
    let hygiene = collect_doc_hygiene_counts(&DocHygieneOpts {
        cached: cached.as_ref(),
        host_path: p,
        layout_arg,
        kept_handles: Some(&kept_handles),
        precomputed_missing_shx,
    });
    let zero_len_filtered = hygiene.filtered_zero_length_count;
    let filtered_design_notes_empty = if inspect.design_notes.is_empty() {
        true
    } else if let Some(b) = nb {
        !inspect.design_notes.iter().any(|dn| {
            let db = dn.bbox;
            !(db[2] < b[0] || db[0] > b[2] || db[3] < b[1] || db[1] > b[3])
        })
    } else {
        false
    };
    let missing_xref_names: Vec<&str> = inspect
        .xref_status
        .iter()
        .filter(|x| !x.found)
        .map(|x| x.block_name.as_str())
        .collect();
    let overridden_dim_count = audit
        .as_ref()
        .map(|a| {
            a.dim_anomalies
                .iter()
                .filter(|d| d.severity != "info" && d.severity != "low")
                .count()
        })
        .unwrap_or(0);
    let table_count = inspect.grid_tables.len() + inspect.native_tables.len();
    let inputs = HealthInputs {
        file: path_str,
        layout: &inspect.active_layout,
        visible_entities: vis_filtered,
        text_count: text_filtered,
        table_count,
        has_bbox: inspect.bbox.is_some() && vis_filtered > 0,
        has_title_block: inspect.title_block.is_some(),
        paper_title_block_layouts: paper_titles(inspect),
        design_notes_empty: if nb.is_some() {
            filtered_design_notes_empty
                && inspect.paper_layouts_summary.iter().all(|p| p.design_notes_count == 0)
        } else {
            design_notes_missing(inspect)
        },
        needs_oda_fallback: inspect.needs_oda_fallback,
        oda_fallback_reason: inspect.oda_fallback_reason.as_deref(),
        overridden_dim_count,
        missing_xref_names,
        missing_image_count: hygiene.missing_image_count,
        layer_zero_count: layer_zero_filtered,
        missing_shx_fonts: hygiene.missing_shx_fonts.clone(),
        zero_length_count: zero_len_filtered,
        unexploded_proxy_count: hygiene.unexploded_proxy_count,
    };
    let mut report = evaluate_health_inputs(&inputs);
    report.unfiltered_scope = FILTERED_HEALTH_WHOLE_LAYOUT_SCOPE.to_vec();
    if let Some(a) = audit {
        if a.drawing_regime == "schematic_or_diagram" {
            report.advisories.push("drawing_regime:schematic_or_diagram".to_string());
        }
        if a.dim_anchor_anomalies_total > 0 {
            report.advisories.push(format!(
                "dim_anchor_anomalies:{}",
                a.dim_anchor_anomalies_total
            ));
        }
        if a.dim_chain_anomalies_total > 0 {
            report.advisories.push(format!(
                "dim_chain_anomalies:{}",
                a.dim_chain_anomalies_total
            ));
        }
    }
    Ok(report)
}

// ===========================================================================
// 2. NON-DESTRUCTIVE AI REVIEW ANNOTATOR (`annotate_review_dxf_rs`)
// ===========================================================================

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct ReviewAnnotation {
    pub x: f64,
    pub y: f64,
    pub message: String,
    #[serde(default)]
    pub radius: Option<f64>,
    #[serde(default)]
    pub severity: Option<String>,
}

#[derive(Serialize, Clone, Debug)]
pub struct AnnotateReviewOutcome {
    pub ok: bool,
    pub input_path: String,
    pub out_dxf_path: String,
    pub layer: String,
    pub annotations_added: usize,
    pub audit_anomalies_added: usize,
    #[serde(default)]
    pub target_layout: String,
    #[serde(default)]
    pub omitted_arch_records: usize,
    #[serde(default)]
    pub lossy_entities_count: usize,
    #[serde(default)]
    pub write_warnings: Vec<String>,
    #[serde(default)]
    pub degraded: bool,
    #[serde(default)]
    pub degraded_reasons: Vec<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub overlay_mode: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub xref_base_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub xref_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub xref_block_name: Option<String>,
}



fn severity_color(severity: Option<&str>) -> Color {
    match severity.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        Some("warning") | Some("warn") | Some("medium") => Color::YELLOW,
        Some("info") | Some("low") => Color::BLUE,
        _ => Color::RED,
    }
}

fn sanitize_dxf_single_line(msg: &str) -> String {
    msg.replace("\r\n", " ")
        .replace(['\r', '\n'], " ")
        .trim()
        .to_string()
}

fn pick_text_style(doc: &CadDocument) -> String {
    if let Some(style) = doc.text_styles.get("Standard") {
        // R12 omits the default text style and reads it back as the implicit default.
        if doc.version == acadrust::DxfVersion::AC1009 {
            return Text::new().style;
        }
        style.name.clone()
    } else {
        doc.text_styles
            .iter()
            .next()
            .map(|s| s.name.clone())
            .unwrap_or_else(|| "Standard".to_string())
    }
}

fn resolve_callout_scale(
    bbox: (f64, f64, f64, f64),
    explicit_radius: Option<f64>,
) -> (f64, f64, f64) {
    let bbox_w = (bbox.2 - bbox.0).abs();
    let bbox_h = (bbox.3 - bbox.1).abs();
    let span = bbox_w.max(bbox_h).max(1e-6);
    let default_r = (span * 0.025).max(1e-5);
    match explicit_radius {
        Some(rv) if rv.is_finite() && rv > 0.0 => {
            let text_h = (rv * 0.35).max(span * 0.006);
            (rv, text_h, span)
        }
        _ => {
            let text_h = (default_r * 0.45).max(span * 0.008);
            (default_r, text_h, span)
        }
    }
}

struct CalloutPlacement {
    cloud_x: f64,
    cloud_y: f64,
    text_x: f64,
    text_y: f64,
    message: String,
    radius: Option<f64>,
    severity: Option<String>,
    has_exact_coord: bool,
}

fn add_entity_in_target_layout(
    doc: &mut CadDocument,
    entity: EntityType,
    raw_layout: &str,
) -> Result<acadrust::Handle, crate::CadError> {
    if raw_layout.eq_ignore_ascii_case("Model") {
        doc.add_entity(entity).map_err(|e| {
            crate::CadError::runtime(format!("Failed adding entity to ModelSpace: {e}"))
        })
    } else {
        doc.add_entity_to_layout(entity, raw_layout).map_err(|e| {
            crate::CadError::runtime(format!("Failed adding entity to layout '{raw_layout}': {e}"))
        })
    }
}

fn add_revcloud_callout(
    doc: &mut CadDocument,
    raw_layout: &str,
    layer: &str,
    text_style: &str,
    bbox: (f64, f64, f64, f64),
    note: &CalloutPlacement,
) -> Result<[acadrust::Handle; 3], crate::CadError> {
    if !note.cloud_x.is_finite()
        || !note.cloud_y.is_finite()
        || !note.text_x.is_finite()
        || !note.text_y.is_finite()
    {
        return Err(crate::CadError::invalid_args(
            "ReviewAnnotation coordinates must be finite numbers",
        ));
    }
    let (r, text_h, _span) = resolve_callout_scale(bbox, note.radius);
    let color = severity_color(note.severity.as_deref());

    // 8-arc scalloped revision cloud pinned at exact defect coordinate (cloud_x, cloud_y)
    let mut cloud = LwPolyline::new();
    cloud.common.layer = layer.to_string();
    cloud.common.color = color;
    cloud.close();
    const REVCLOUD_VERTS: usize = 8;
    const REVCLOUD_BULGE: f64 = 0.45;
    for k in 0..REVCLOUD_VERTS {
        let theta = (k as f64) * (TAU / (REVCLOUD_VERTS as f64));
        let vx = note.cloud_x + r * theta.cos();
        let vy = note.cloud_y + r * theta.sin();
        cloud.add_point_with_bulge(Vector2::new(vx, vy), REVCLOUD_BULGE);
    }
    // A lightweight polyline forces a whole-document R12 down-save, which
    // discards unrelated entity handles. R12 vertices carry the same bulges.
    let entity = if doc.version == acadrust::DxfVersion::AC1009 {
        use acadrust::entities::{Polyline2D, Vertex2D};
        let mut native = Polyline2D::new();
        native.common = cloud.common;
        native.close();
        for vertex in cloud.vertices {
            native.add_vertex(Vertex2D::from_point(vertex.location).with_bulge(vertex.bulge));
        }
        EntityType::Polyline2D(Box::new(native))
    } else {
        EntityType::LwPolyline(cloud)
    };
    let cloud_h = add_entity_in_target_layout(doc, entity, raw_layout)?;

    // Leader line from cloud perimeter facing staggered text endpoint (text_x, text_y)
    let dx = note.text_x - note.cloud_x;
    let dy = note.text_y - note.cloud_y;
    let dist = dx.hypot(dy);
    let (edge_x, edge_y) = if dist > 1e-6 {
        (note.cloud_x + r * (dx / dist), note.cloud_y + r * (dy / dist))
    } else {
        let dir_len = (1.3_f64).hypot(0.9);
        (
            note.cloud_x + r * (1.3 / dir_len),
            note.cloud_y + r * (0.9 / dir_len),
        )
    };
    let mut leader = Line::from_coords(edge_x, edge_y, 0.0, note.text_x, note.text_y, 0.0);
    leader.common.layer = layer.to_string();
    leader.common.color = color;
    let leader_h = add_entity_in_target_layout(doc, EntityType::Line(leader), raw_layout)?;

    let msg_line = sanitize_dxf_single_line(&note.message);
    let mut label =
        Text::with_value(msg_line, Vector3::new(note.text_x, note.text_y, 0.0)).with_height(text_h);
    label.common.layer = layer.to_string();
    label.common.color = color;
    label.style = text_style.to_string();
    let label_h = add_entity_in_target_layout(doc, EntityType::Text(Box::new(label)), raw_layout)?;
    Ok([cloud_h, leader_h, label_h])
}

fn coord_near_bbox(x: f64, y: f64, bbox: (f64, f64, f64, f64), span: f64) -> bool {
    if !x.is_finite() || !y.is_finite() {
        return false;
    }
    let tol = span * 0.15;
    let in_bounds = x >= bbox.0 - tol
        && x <= bbox.2 + tol
        && y >= bbox.1 - tol
        && y <= bbox.3 + tol;
    if !in_bounds {
        return false;
    }
    // Treat exact (0, 0) as missing only when origin lies outside the core bbox
    if x.abs() < 1e-6
        && y.abs() < 1e-6
        && (0.0 < bbox.0 - span * 0.05
            || 0.0 > bbox.2 + span * 0.05
            || 0.0 < bbox.1 - span * 0.05
            || 0.0 > bbox.3 + span * 0.05)
    {
        return false;
    }
    true
}

fn stagger_overlapping_callouts(notes: &mut [CalloutPlacement], bbox: (f64, f64, f64, f64)) {
    let mut placed_anchors: Vec<(f64, f64, f64, f64)> = Vec::with_capacity(notes.len());
    let mut placed_labels: Vec<(f64, f64, f64)> = Vec::with_capacity(notes.len());

    for note in notes.iter_mut() {
        if !note.cloud_x.is_finite() || !note.cloud_y.is_finite() {
            continue;
        }
        let (r, text_h, span) = resolve_callout_scale(bbox, note.radius);
        let step_y = (r * 2.6).max(text_h * 3.0);

        if !note.has_exact_coord {
            // Margin findings with no exact coord: stagger the margin anchor itself
            let mut nx = note.cloud_x;
            let mut ny = note.cloud_y;
            for _ in 0..100 {
                let collides = placed_anchors.iter().any(|&(px, py, pr, pth)| {
                    let min_dx = r.max(pr) * 1.6;
                    let min_dy = (r.max(pr) * 2.5).max(text_h.max(pth) * 2.8);
                    (nx - px).abs() < min_dx && (ny - py).abs() < min_dy
                });
                if !collides {
                    break;
                }
                ny -= step_y;
                if ny - r < bbox.1 && bbox.3 - bbox.1 > step_y {
                    nx += span * 0.35;
                    ny = bbox.3 - span * 0.04;
                }
            }
            note.cloud_x = nx;
            note.cloud_y = ny;
            placed_anchors.push((nx, ny, r, text_h));
        }

        // Keep cloud pinned at (cloud_x, cloud_y); only stagger callout text endpoint (text_x, text_y)
        let mut tx = note.cloud_x + r * 1.3;
        let mut ty = note.cloud_y + r * 0.9;
        for _ in 0..100 {
            let collides = placed_labels.iter().any(|&(px, py, pth)| {
                let min_dx = (r * 2.2).max(text_h * 6.0);
                let min_dy = text_h.max(pth) * 2.8;
                (tx - px).abs() < min_dx && (ty - py).abs() < min_dy
            });
            if !collides {
                break;
            }
            ty -= step_y;
            if ty < bbox.1 && bbox.3 - bbox.1 > step_y {
                tx += (r * 3.2).max(span * 0.25);
                ty = note.cloud_y + r * 0.9;
            }
        }
        note.text_x = tx;
        note.text_y = ty;
        placed_labels.push((tx, ty, text_h));
    }
}

/// Verify all three generated entities and the layout where they were written.
fn verify_review_entities(
    expected: &CadDocument,
    reread: &CadDocument,
    handles: &[acadrust::Handle],
    layer: &str,
    layout: &str,
) -> Result<(), crate::CadError> {
    let layouts = crate::collect_layouts(reread);
    let Some((_, record)) = layouts.iter().find(|(name, _)| name.eq_ignore_ascii_case(layout)) else {
        return Err(crate::CadError::runtime("Annotated layout missing on readback"));
    };
    if !reread.layers.contains(layer) {
        return Err(crate::CadError::runtime("Review layer missing on readback"));
    }
    for &handle in handles {
        let Some(entity) = reread.get_entity(handle) else {
            return Err(crate::CadError::runtime("Review entity missing on readback"));
        };
        let valid = expected.get_entity(handle).is_some_and(|e| same_review(e, entity));
        if !valid || entity.common().layer != layer || entity.common().owner_handle != *record {
            return Err(crate::CadError::runtime(format!(
                "Review entity readback mismatch at handle {handle}"
            )));
        }
    }
    Ok(())
}

/// Clone the source and add review callouts on a dedicated layer.
/// This convenience entry point selects the layout and rotation automatically.
pub fn annotate_review_dxf_rs(
    input_path: &str,
    out_dxf_path: &str,
    notes: &[ReviewAnnotation],
    include_audit_anomalies: bool,
    layer_name: Option<&str>,
) -> Result<AnnotateReviewOutcome, crate::CadError> {
    annotate_review_dxf_with_opts(
        input_path,
        out_dxf_path,
        notes,
        include_audit_anomalies,
        layer_name,
        "auto",
        true,
    )
}

/// Structured options bundle for [`annotate_review_dxf_typed`].
#[derive(Debug, Clone, Copy)]
pub struct AnnotateReviewOpts<'a> {
    pub include_audit_anomalies: bool,
    pub layer_name: Option<&'a str>,
    pub layout: &'a str,
    pub auto_rotate: bool,
    pub allow_lossy_dwg: bool,
    pub strict_lossless: bool,
    pub overlay: bool,
}

impl Default for AnnotateReviewOpts<'_> {
    fn default() -> Self {
        Self {
            include_audit_anomalies: false,
            layer_name: None,
            layout: "auto",
            auto_rotate: true,
            allow_lossy_dwg: false,
            strict_lossless: false,
            overlay: false,
        }
    }
}

/// Non-destructively clone `input_path`, draw AI revision-cloud callouts on a dedicated layer,
/// and write an ASCII DXF to `out_dxf_path` (strictly refusing to overwrite `input_path`).
///
/// When `auto_rotate` is `true` and the active ModelSpace has a non-zero `$UCSXDIR` angle
/// (`ucs_deg`), incoming `notes` coordinates (typically obtained from `inspect`/`search`/`query`)
/// are inverse-rotated by `+ucs_deg` back into raw document WCS before writing to DXF.
pub fn annotate_review_dxf_with_opts(
    input_path: &str,
    out_dxf_path: &str,
    notes: &[ReviewAnnotation],
    include_audit_anomalies: bool,
    layer_name: Option<&str>,
    layout: &str,
    auto_rotate: bool,
) -> Result<AnnotateReviewOutcome, crate::CadError> {
    annotate_review_dxf_typed(
        input_path,
        out_dxf_path,
        notes,
        &AnnotateReviewOpts {
            include_audit_anomalies,
            layer_name,
            layout,
            auto_rotate,
            allow_lossy_dwg: false,
            strict_lossless: false,
            overlay: false,
        },
    )
}

#[allow(clippy::too_many_arguments)]
pub fn annotate_review_dxf_with_strict_opts(
    input_path: &str,
    out_dxf_path: &str,
    notes: &[ReviewAnnotation],
    include_audit_anomalies: bool,
    layer_name: Option<&str>,
    layout: &str,
    auto_rotate: bool,
    allow_lossy_dwg: bool,
    strict_lossless: bool,
) -> Result<AnnotateReviewOutcome, crate::CadError> {
    annotate_review_dxf_typed(
        input_path,
        out_dxf_path,
        notes,
        &AnnotateReviewOpts {
            include_audit_anomalies,
            layer_name,
            layout,
            auto_rotate,
            allow_lossy_dwg,
            strict_lossless,
            overlay: false,
        },
    )
}

fn map_annotate_publish_error(
    err: crate::CadError,
    strict_lossless: bool,
    is_dwg_out: bool,
    allow_lossy_dwg: bool,
) -> crate::CadError {
    match err {
        crate::CadError::LossyWriteRefused(_) => err,
        other => {
            let msg = other.to_string();
            let is_readback_or_writer = msg.starts_with("DWG writer")
                || msg.starts_with("DXF writer")
                || msg.starts_with("Readback")
                || msg.starts_with("Review ")
                || msg.starts_with("Annotated layout")
                || msg.starts_with("Annotation readback")
                || msg.starts_with("XREF overlay ");
            if strict_lossless && is_readback_or_writer {
                crate::CadError::lossy_write_refused(msg)
            } else if is_dwg_out && !allow_lossy_dwg && is_readback_or_writer && !msg.starts_with("DXF writer") {
                crate::CadError::lossy_dwg_write_refused(msg)
            } else {
                other
            }
        }
    }
}

struct PlacementContext<'a> {
    source_doc: &'a CadDocument,
    raw_layout: &'a str,
    ucs_deg: f64,
    robust_bbox: (f64, f64, f64, f64),
    include_audit_anomalies: bool,
}

fn build_review_placements(
    notes: &[ReviewAnnotation],
    ctx: &PlacementContext<'_>,
) -> (Vec<CalloutPlacement>, usize) {
    let do_inv_rot = ctx.ucs_deg.abs() > 1.0;
    let inv_rad = ctx.ucs_deg.to_radians();
    let (inv_cos, inv_sin) = (inv_rad.cos(), inv_rad.sin());
    let span = (ctx.robust_bbox.2 - ctx.robust_bbox.0)
        .abs()
        .max((ctx.robust_bbox.3 - ctx.robust_bbox.1).abs())
        .max(1e-6);
    let fallback_x = ctx.robust_bbox.0 + span * 0.04;
    let fallback_y = ctx.robust_bbox.3 - span * 0.04;

    let mut placements: Vec<CalloutPlacement> = notes
        .iter()
        .map(|n| {
            let (wx, wy) = if do_inv_rot {
                (
                    n.x * inv_cos - n.y * inv_sin,
                    n.x * inv_sin + n.y * inv_cos,
                )
            } else {
                (n.x, n.y)
            };
            CalloutPlacement {
                cloud_x: wx,
                cloud_y: wy,
                text_x: wx,
                text_y: wy,
                message: n.message.clone(),
                radius: n.radius,
                severity: n.severity.clone(),
                has_exact_coord: true,
            }
        })
        .collect();

    let mut audit_anomalies_added = 0usize;
    if ctx.include_audit_anomalies {
        if let Ok(audit) = audit_doc(ctx.source_doc, ctx.raw_layout, false) {
            const MAX_AUDIT_CALLOUTS: usize = 10;
            let total_anom = audit.dim_anomalies.len();
            let emit_count = if total_anom > MAX_AUDIT_CALLOUTS {
                MAX_AUDIT_CALLOUTS - 1
            } else {
                total_anom
            };
            for anom in audit.dim_anomalies.into_iter().take(emit_count) {
                let sev = match anom.severity {
                    "high" => "error",
                    "medium" => "warning",
                    _ => "info",
                };
                let exact = coord_near_bbox(anom.x, anom.y, ctx.robust_bbox, span);
                let (ax, ay) = if exact {
                    (anom.x, anom.y)
                } else {
                    (fallback_x, fallback_y)
                };
                placements.push(CalloutPlacement {
                    cloud_x: ax,
                    cloud_y: ay,
                    text_x: ax,
                    text_y: ay,
                    message: format!(
                        "[AI-AUDIT] Dim override: '{}' (CAD {:.2}, {})",
                        anom.shown, anom.measured_cad, anom.kind
                    ),
                    radius: None,
                    severity: Some(sev.to_string()),
                    has_exact_coord: exact,
                });
                audit_anomalies_added += 1;
            }
            if total_anom > MAX_AUDIT_CALLOUTS {
                let remaining = total_anom - emit_count;
                placements.push(CalloutPlacement {
                    cloud_x: fallback_x,
                    cloud_y: fallback_y,
                    text_x: fallback_x,
                    text_y: fallback_y,
                    message: format!(
                        "[AI-AUDIT] +{remaining} more dim override(s) (see `audit --json`)"
                    ),
                    radius: None,
                    severity: Some("warning".to_string()),
                    has_exact_coord: false,
                });
                audit_anomalies_added += 1;
            }
        }
    }

    stagger_overlapping_callouts(&mut placements, ctx.robust_bbox);
    (placements, audit_anomalies_added)
}

fn verify_overlay_xref_readback(
    reread: &CadDocument,
    block_name: &str,
    expected_path: &str,
    insert_handle: acadrust::Handle,
) -> Result<(), crate::CadError> {
    let Some(br) = reread.block_records.get(block_name) else {
        return Err(crate::CadError::runtime(format!(
            "XREF overlay block record '{block_name}' missing on readback"
        )));
    };
    if !br.flags.is_xref || !br.flags.is_xref_overlay {
        return Err(crate::CadError::runtime(format!(
            "XREF overlay block record '{block_name}' lost overlay flags on readback"
        )));
    }
    if br.xref_path != expected_path {
        return Err(crate::CadError::runtime(format!(
            "XREF overlay path mismatch on readback (expected '{expected_path}', got '{}')",
            br.xref_path
        )));
    }
    let Some(ins) = reread
        .get_entity(insert_handle)
        .and_then(cad_kernel::as_insert)
    else {
        return Err(crate::CadError::runtime(format!(
            "XREF overlay Insert entity missing on readback at handle {insert_handle}"
        )));
    };
    if ins.block_name != block_name {
        return Err(crate::CadError::runtime(format!(
            "XREF overlay Insert block mismatch on readback (expected '{block_name}', got '{}')",
            ins.block_name
        )));
    }
    Ok(())
}

/// The layer annotate draws on: the trimmed `--layer` name, else `AI_REVIEW_NOTES`.
fn review_layer_name(layer_name: Option<&str>) -> &str {
    layer_name
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("AI_REVIEW_NOTES")
}

/// Refuse a review layer name `audit --spec` flags under `rule`, naming the rule it breaks (#1730).
fn check_review_layer_name(
    name: &str,
    rule: NameRule,
    version: acadrust::DxfVersion,
) -> Result<(), crate::CadError> {
    let Some(violation) = rule.violation(name) else {
        return Ok(());
    };
    let requirement = if rule.is_legacy() {
        format!(
            "this {version:?} drawing keeps legacy symbol names (R14 and older, or $EXTNAMES off), where a layer name must be at most {SYMBOL_LEN_LEGACY} characters of A-Z, a-z, 0-9, $, _ and -"
        )
    } else {
        format!(
            "a layer name must be at most {SYMBOL_LEN_EXTNAMES} UTF-16 code units and contain no control characters and none of {ILLEGAL_SYMBOL_CHARS}"
        )
    };
    Err(crate::CadError::invalid_args(format!(
        "invalid review layer name '{name}': {violation}; {requirement}"
    )))
}

/// Check a review layer this run created against the rule of the drawing as it will be
/// written: preflight may move a legacy drawing to AC1027 (non-ASCII additions, R12 DWG
/// downsave), where extended names apply, so this runs after it and before publication.
fn check_new_review_layer_for_write(
    doc: &CadDocument,
    name: &str,
    created: bool,
) -> Result<(), crate::CadError> {
    if !created {
        return Ok(());
    }
    check_review_layer_name(name, NameRule::for_doc(doc), doc.version)
}

fn ensure_review_layer(
    doc: &mut CadDocument,
    layer_name: Option<&str>,
) -> Result<String, crate::CadError> {
    let target_layer = review_layer_name(layer_name).to_string();
    if !doc.layers.contains(&target_layer) {
        // The layer record this creates must pass `audit --spec`, like every other
        // symbol-table record the writers create (#1730). A name the extended rule refuses
        // fails in every output version; the drawing's own (possibly legacy) rule is checked
        // once preflight has settled the output version (`check_new_review_layer_for_write`).
        check_review_layer_name(&target_layer, NameRule::EXTENDED, doc.version)?;
        let mut layer = Layer::with_color(target_layer.clone(), Color::RED);
        if let Some(line_type) = doc.line_types.get(&layer.line_type) {
            layer.line_type.clone_from(&line_type.name);
        }
        layer.handle = doc.allocate_handle();
        doc.layers.add(layer).map_err(|e| {
            crate::CadError::runtime(format!("Failed to create layer '{target_layer}': {e}"))
        })?;
    }
    Ok(target_layer)
}

struct SourceOverlayAnalysis {
    robust_bbox: (f64, f64, f64, f64),
    placements: Vec<CalloutPlacement>,
    audit_anomalies_added: usize,
}

fn analyze_source_for_overlay(
    source_doc: &CadDocument,
    in_p: &Path,
    notes: &[ReviewAnnotation],
    opts: &AnnotateReviewOpts<'_>,
) -> Result<SourceOverlayAnalysis, crate::CadError> {
    let layout_arg = if opts.layout.trim().is_empty() {
        "auto"
    } else {
        opts.layout.trim()
    };
    let layer_states = build_layer_states(source_doc);
    let (analysis_layout, _br_h, ents, _) =
        resolve_active_layout(source_doc, layout_arg, &layer_states)?;
    // An XREF shows the model space of its file only: sheet coordinates would land somewhere in it.
    if !analysis_layout.eq_ignore_ascii_case("Model") {
        let name = crate::decode_ctx::DocDecodeCtx::from_doc(source_doc, Some(in_p))
            .decode_text(&analysis_layout, "");
        return Err(crate::CadError::invalid_args(format!(
            "overlay references the model space of the drawing and cannot place notes on paper layout '{name}'; use layout Model with model coordinates, or annotate a copy without overlay"
        )));
    }
    let ucs_deg = if opts.auto_rotate {
        detect_ucs_deg(source_doc, &analysis_layout, &ents, &layer_states)
    } else {
        0.0
    };
    let robust_bbox = compute_robust_bbox_for_doc(source_doc, in_p, &analysis_layout, false)
        .unwrap_or((0.0, 0.0, 100.0, 100.0));
    let (placements, audit_anomalies_added) = build_review_placements(
        notes,
        &PlacementContext {
            source_doc,
            raw_layout: &analysis_layout,
            ucs_deg,
            robust_bbox,
            include_audit_anomalies: opts.include_audit_anomalies,
        },
    );
    Ok(SourceOverlayAnalysis {
        robust_bbox,
        placements,
        audit_anomalies_added,
    })
}

fn annotate_xref_overlay_typed(
    input_path: &str,
    out_dxf_path: &str,
    notes: &[ReviewAnnotation],
    opts: &AnnotateReviewOpts<'_>,
) -> Result<AnnotateReviewOutcome, crate::CadError> {
    let in_p = Path::new(input_path);
    let out_p = Path::new(out_dxf_path);
    let is_dwg_out = out_p
        .extension()
        .and_then(|s| s.to_str())
        .is_some_and(|s| s.eq_ignore_ascii_case("dwg"));

    let source_version = crate::cache_version::FileVersion::read(in_p, None)?;
    let doc_arc = std::sync::Arc::clone(
        &crate::doc_loader::load_cad_doc_cached_typed(input_path)?.doc,
    );
    let source_doc = doc_arc.as_ref();
    let analysis = analyze_source_for_overlay(source_doc, in_p, notes, opts)?;
    let robust_bbox = analysis.robust_bbox;
    let placements = analysis.placements;
    let audit_anomalies_added = analysis.audit_anomalies_added;

    let bundle = crate::drawing::xref_overlay::build_xref_overlay_bundle(
        source_doc, in_p, out_p, None,
    )?;
    let mut overlay_doc = bundle.doc;
    let new_layer = !overlay_doc.layers.contains(review_layer_name(opts.layer_name));
    let target_layer = ensure_review_layer(&mut overlay_doc, opts.layer_name)?;

    let overlay_layout = "Model";
    let text_style = pick_text_style(&overlay_doc);
    let mut review_handles = Vec::new();
    for p in &placements {
        crate::cache_version::check_cancelled_typed()?;
        review_handles.extend(add_revcloud_callout(
            &mut overlay_doc,
            overlay_layout,
            &target_layer,
            &text_style,
            robust_bbox,
            p,
        )?);
    }

    let mut degraded_reasons: Vec<String> = Vec::new();
    let has_non_ascii_note = !target_layer.is_ascii()
        || !bundle.xref_block_name.is_ascii()
        || !bundle.xref_base_path.is_ascii()
        || placements.iter().any(|p| !p.message.is_ascii());
    let preflight = prepare_document_for_write(
        &mut overlay_doc,
        out_p,
        PreflightOptions {
            is_dwg_out,
            has_non_ascii_additions: has_non_ascii_note,
            allow_lossy_dwg: opts.allow_lossy_dwg,
            strict_lossless: opts.strict_lossless,
        },
        &mut degraded_reasons,
    )?;
    check_new_review_layer_for_write(&overlay_doc, &target_layer, new_layer)?;
    let omitted_arch_records = preflight.omitted_arch_records;
    let mut write_warnings = preflight.write_warnings;
    let mut lossy_entities_count = preflight.omitted_entities_count;

    publish_document_checked_typed(
        out_p,
        is_dwg_out,
        PublishMode::Replace,
        Some(SourceGuard {
            path: in_p,
            version: Some(source_version),
        }),
        &overlay_doc,
        |reread| {
            verify_review_entities(
                &overlay_doc,
                reread,
                &review_handles,
                &target_layer,
                overlay_layout,
            )?;
            verify_overlay_xref_readback(
                reread,
                &bundle.xref_block_name,
                &bundle.xref_base_path,
                bundle.insert_handle,
            )?;
            let fidelity = writeback_fidelity_report(&overlay_doc, reread);
            let mut issues = fidelity.issues;
            lossy_entities_count = preflight
                .omitted_entities_count
                .saturating_add(fidelity.lossy_entities_count);
            if let Err(setting_err) = verify_doc_settings(&overlay_doc, reread) {
                issues.push(format!("doc_settings({setting_err})"));
            }
            if !issues.is_empty() {
                degraded_reasons.push("writeback_metadata_changed".into());
                write_warnings.extend(issues.iter().cloned());
            }
            enforce_writeback_publication_gate(
                out_p,
                opts.strict_lossless,
                is_dwg_out,
                opts.allow_lossy_dwg,
                &degraded_reasons,
                &issues,
            )
        },
    )
    .map_err(|e| {
        map_annotate_publish_error(e, opts.strict_lossless, is_dwg_out, opts.allow_lossy_dwg)
    })?;

    Ok(AnnotateReviewOutcome {
        ok: true,
        input_path: input_path.to_string(),
        out_dxf_path: out_dxf_path.to_string(),
        layer: target_layer,
        annotations_added: placements.len(),
        audit_anomalies_added,
        target_layout: overlay_layout.to_string(),
        omitted_arch_records,
        lossy_entities_count,
        write_warnings,
        degraded: !degraded_reasons.is_empty(),
        degraded_reasons,
        overlay_mode: true,
        xref_base_path: Some(bundle.xref_base_path),
        xref_type: Some("overlay".to_string()),
        xref_block_name: Some(bundle.xref_block_name),
    })
}

/// Whether the review goes to a DWG. The output replaces an existing file, so a name that is not a
/// drawing, such as the notes file itself, is refused instead of receiving DXF content.
fn output_is_dwg(out_p: &Path) -> Result<bool, crate::CadError> {
    match out_p.extension().and_then(|s| s.to_str()) {
        Some(ext) if ext.eq_ignore_ascii_case("dwg") => Ok(true),
        Some(ext) if ext.eq_ignore_ascii_case("dxf") => Ok(false),
        _ => Err(crate::CadError::invalid_args(format!(
            "annotate writes a drawing; specify a .dxf or .dwg output instead of '{}'",
            out_p.display()
        ))),
    }
}

/// Strongly-typed core implementation of AI revision-cloud annotation writeback.
pub fn annotate_review_dxf_typed(
    input_path: &str,
    out_dxf_path: &str,
    notes: &[ReviewAnnotation],
    opts: &AnnotateReviewOpts<'_>,
) -> Result<AnnotateReviewOutcome, crate::CadError> {
    let AnnotateReviewOpts {
        include_audit_anomalies,
        layer_name,
        layout,
        auto_rotate,
        allow_lossy_dwg,
        strict_lossless,
        overlay,
    } = *opts;
    if strict_lossless && allow_lossy_dwg {
        return Err(crate::CadError::lossy_write_refused(
            "strict_lossless cannot be combined with allow_lossy_dwg",
        ));
    }
    if out_dxf_path.trim().is_empty() {
        return Err(crate::CadError::runtime(
            "Output DXF path must not be empty",
        ));
    }
    let in_p = Path::new(input_path);
    if in_p
        .extension()
        .and_then(|s| s.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("pdf"))
    {
        return Err(crate::CadError::unsupported_format(
            "PDF input is read-only; annotate requires .dwg or .dxf",
        ));
    }
    let out_p = Path::new(out_dxf_path);
    if same_target_path(in_p, out_p) {
        return Err(crate::CadError::runtime(
            "Refusing to overwrite original CAD file; specify a distinct output .dxf path",
        ));
    }
    let is_dwg_out = output_is_dwg(out_p)?;
    if overlay {
        return annotate_xref_overlay_typed(input_path, out_dxf_path, notes, opts);
    }

    let source_version = crate::cache_version::FileVersion::read(in_p, None)?;
    let (doc_arc, probe) = {
        let cached = crate::doc_loader::load_cad_doc_cached_typed(input_path)?;
        (std::sync::Arc::clone(&cached.doc), cached.probe.clone())
    };
    if is_dwg_out && !allow_lossy_dwg {
        crate::writeback::inventory::source(in_p, &doc_arc)?;
    }
    let clone_est = crate::doc_loader::estimate_doc_bytes_for_doc(probe.file_size_bytes, &doc_arc)
        .saturating_mul(2);
    let _annotate_budget =
        crate::memory_budget::reserve_typed("annotate clone & encode", clone_est)?;
    let xref_status = crate::fidelity_ext::collect_xref_status_rs(&doc_arc, in_p);
    let mut doc = (*doc_arc).clone();

    let layout_arg = if layout.trim().is_empty() {
        "auto"
    } else {
        layout.trim()
    };
    let (raw_layout, ucs_deg) = {
        let layer_states = build_layer_states(&doc);
        let (rl, _br_h, ents, _) = resolve_active_layout(&doc, layout_arg, &layer_states)?;
        let deg = if auto_rotate {
            detect_ucs_deg(&doc, &rl, &ents, &layer_states)
        } else {
            0.0
        };
        (rl, deg)
    };
    let new_layer = !doc.layers.contains(review_layer_name(layer_name));
    let target_layer = ensure_review_layer(&mut doc, layer_name)?;
    let robust_bbox = compute_robust_bbox_for_doc(&doc, in_p, &raw_layout, false)
        .unwrap_or((0.0, 0.0, 100.0, 100.0));
    let (placements, audit_anomalies_added) = build_review_placements(
        notes,
        &PlacementContext {
            source_doc: &doc,
            raw_layout: &raw_layout,
            ucs_deg,
            robust_bbox,
            include_audit_anomalies,
        },
    );
    let text_style = pick_text_style(&doc);
    let mut review_handles = Vec::new();
    for p in &placements {
        crate::cache_version::check_cancelled_typed()?;
        review_handles.extend(add_revcloud_callout(
            &mut doc, &raw_layout, &target_layer, &text_style, robust_bbox, p,
        )?);
    }

    let mut degraded_reasons: Vec<String> = Vec::new();
    crate::append_doc_degraded_reasons(&mut degraded_reasons, &probe, &xref_status);

    let has_non_ascii_note = !target_layer.is_ascii()
        || placements.iter().any(|p| !p.message.is_ascii());
    let preflight = prepare_document_for_write(
        &mut doc,
        out_p,
        PreflightOptions {
            is_dwg_out,
            has_non_ascii_additions: has_non_ascii_note,
            allow_lossy_dwg,
            strict_lossless,
        },
        &mut degraded_reasons,
    )?;
    check_new_review_layer_for_write(&doc, &target_layer, new_layer)?;
    let omitted_arch_records = preflight.omitted_arch_records;
    let mut write_warnings = preflight.write_warnings;
    let mut lossy_entities_count = preflight.omitted_entities_count;

    let target_layout = crate::decode_ctx::DocDecodeCtx::from_doc(&doc, Some(in_p))
        .decode_text(&raw_layout, "");
    publish_document_checked_typed(
        out_p,
        is_dwg_out,
        PublishMode::Replace,
        Some(SourceGuard {
            path: in_p,
            version: Some(source_version),
        }),
        &doc,
        |reread| {
            verify_review_entities(&doc, reread, &review_handles, &target_layer, &raw_layout)?;
            if !xref_status.is_empty() {
                let saved_refs = crate::fidelity_ext::collect_xref_status_rs(reread, out_p);
                let changed_refs = xref_status
                    .iter()
                    .filter(|a| {
                        !saved_refs.iter().any(|b| {
                            a.block_name == b.block_name
                                && a.resolved_path == b.resolved_path
                                && a.blocked_by_sandbox == b.blocked_by_sandbox
                        })
                    })
                    .count();
                if changed_refs > 0 {
                    degraded_reasons
                        .push(format!("writeback_xref_resolution_changed({changed_refs})"));
                }
            }
            let fidelity = writeback_fidelity_report(&doc, reread);
            let mut issues = fidelity.issues;
            lossy_entities_count = preflight
                .omitted_entities_count
                .saturating_add(fidelity.lossy_entities_count);
            if let Err(setting_err) = verify_doc_settings(&doc, reread) {
                issues.push(format!("doc_settings({setting_err})"));
            }
            if !issues.is_empty() {
                degraded_reasons.push("writeback_metadata_changed".into());
                write_warnings.extend(issues.iter().cloned());
            }
            // Single centralized publication decision BEFORE `persist(out_p)`:
            // any fidelity degradation (XREF resolution change, metadata/settings diff, omissions,
            // proxy substitutions, version upgrade, or DWG diagnostics) blocks strict_lossless.
            enforce_writeback_publication_gate(
                out_p,
                strict_lossless,
                is_dwg_out,
                allow_lossy_dwg,
                &degraded_reasons,
                &issues,
            )
        },
    )
    .map_err(|e| map_annotate_publish_error(e, strict_lossless, is_dwg_out, allow_lossy_dwg))?;
    Ok(AnnotateReviewOutcome {
        ok: true,
        input_path: input_path.to_string(),
        out_dxf_path: out_dxf_path.to_string(),
        layer: target_layer,
        annotations_added: placements.len(),
        audit_anomalies_added,
        target_layout,
        omitted_arch_records,
        lossy_entities_count,
        write_warnings,
        degraded: !degraded_reasons.is_empty(),
        degraded_reasons,
        overlay_mode: false,
        xref_base_path: None,
        xref_type: None,
        xref_block_name: None,
    })
}

/// Non-destructively annotate `input_path` and return the readback-verified `.dwg` or `.dxf`
/// bytes in memory. Routes through [`annotate_review_dxf_typed`] and `writeback/` using an
/// auto-cleaned temporary file of the matching suffix so `[P2-SINGLE-WRITEBACK-GATE]` and full
/// readback fidelity checks stay intact.
pub fn annotate_review_bytes_typed(
    input_path: &str,
    out_is_dwg: bool,
    notes: &[ReviewAnnotation],
    opts: &AnnotateReviewOpts<'_>,
) -> Result<(AnnotateReviewOutcome, Vec<u8>), crate::CadError> {
    let suffix = if out_is_dwg { ".dwg" } else { ".dxf" };
    let tmp = tempfile::Builder::new()
        .prefix(".cad-annotate-mem-")
        .suffix(suffix)
        .tempfile_in(std::env::temp_dir())
        .map_err(|e| {
            crate::CadError::runtime(format!("Failed creating temporary annotate file: {e}"))
        })?;
    let tmp_path = tmp.into_temp_path();
    let out_str = tmp_path
        .to_str()
        .ok_or_else(|| crate::CadError::runtime("Temporary annotate path is not valid UTF-8"))?;
    let mut outcome = annotate_review_dxf_typed(input_path, out_str, notes, opts)?;
    let bytes = std::fs::read(&tmp_path).map_err(|e| {
        crate::CadError::io(format!("Failed reading verified annotate bytes: {e}"), &e)
    })?;
    outcome.out_dxf_path.clear();
    drop(tmp_path);
    Ok((outcome, bytes))
}

// ===========================================================================
// 3. UNIT TESTS
// ===========================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use acadrust::{DwgWriter, DxfReader, DxfVersion, DxfWriter};
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEST_SEQ: AtomicU64 = AtomicU64::new(1);

    fn temp_dxf_path(tag: &str) -> PathBuf {
        let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!(
            "cadpeek_health_annotate_{}_{}_{}.dxf",
            std::process::id(),
            seq,
            tag
        ))
    }

    struct TempGuard(Vec<PathBuf>);
    impl Drop for TempGuard {
        fn drop(&mut self) {
            for p in &self.0 {
                let _ = fs::remove_file(p);
            }
        }
    }

    #[test]
    fn test_health_objective_finding_counts_and_severities() {
        let worst = HealthInputs {
            file: "worst.dwg",
            layout: "Model",
            visible_entities: 200,
            text_count: 30,
            table_count: 0,
            has_bbox: true,
            has_title_block: false,
            paper_title_block_layouts: vec![],
            design_notes_empty: true,
            needs_oda_fallback: true,
            oda_fallback_reason: Some("3d_solid_dominant"),
            overridden_dim_count: 10,
            missing_xref_names: vec!["X1", "X2", "X3", "X4"],
            missing_image_count: 5,
            layer_zero_count: 190,
            missing_shx_fonts: vec!["romans.shx".to_string()],
            zero_length_count: 2,
            unexploded_proxy_count: 3,
        };
        let rep = evaluate_health_inputs(&worst);
        assert_eq!(rep.status, "critical");
        assert_eq!(rep.finding_count, 10);
        assert_eq!(rep.critical_count, 2);
        assert_eq!(rep.warning_count, 4);
        assert_eq!(rep.info_count, 4);
        assert!(!rep.has_title_block);
        assert_eq!(rep.missing_shx_fonts, vec!["romans.shx".to_string()]);
    }

    #[test]
    fn test_health_objective_classification_without_noise() {
        let partial = HealthInputs {
            file: "partial.dwg",
            layout: "Model",
            visible_entities: 40,
            text_count: 10,
            table_count: 1,
            has_bbox: true,
            has_title_block: false, // ignored because text_count < 20
            paper_title_block_layouts: vec![],
            design_notes_empty: true, // ignored because text_count < 20
            needs_oda_fallback: false,
            oda_fallback_reason: None,
            overridden_dim_count: 2,
            missing_xref_names: vec!["BASE"],
            missing_image_count: 1,
            layer_zero_count: 40,             // ignored because visible_entities < 50
            missing_shx_fonts: Vec::new(),
            zero_length_count: 0,
            unexploded_proxy_count: 0,
        };
        let rep = evaluate_health_inputs(&partial);
        assert_eq!(rep.status, "critical");
        assert_eq!(rep.critical_count, 1);
        assert_eq!(rep.warning_count, 2);
        let codes: Vec<&str> = rep.findings.iter().map(|f| f.code.as_str()).collect();
        assert_eq!(
            codes,
            vec![
                "OVERRIDDEN_DIMENSIONS",
                "MISSING_XREFS",
                "MISSING_EXTERNAL_IMAGES"
            ]
        );
    }

    #[test]
    fn embedded_health_matches_standalone_for_the_same_scope() {
        let path = temp_dxf_path("health_scope");
        let _guard = TempGuard(vec![path.clone()]);
        let file = path.to_str().unwrap();
        let mut doc = CadDocument::new();
        doc.add_entity(EntityType::Line(Line::from_coords(
            0., 0., 0., 10., 0., 0.,
        ))).unwrap();
        DxfWriter::new(&doc).write_to_file(&path).unwrap();
        for (bbox, layers) in [
            (None, vec![]),
            (Some([-1., -1., 11., 1.]), vec!["0".into()]),
            (Some([20., 20., 30., 30.]), vec![]),
            (None, vec!["missing".into()]),
        ] {
            let (audit, embedded) =
                audit_with_health(file, "auto", true, bbox, &layers, Some(0.01)).unwrap();
            let standalone =
                compute_health_filtered_rs(file, &audit.active_layout, true, bbox, &layers).unwrap();
            assert_eq!(serde_json::to_value(embedded).unwrap(),
                       serde_json::to_value(standalone).unwrap());
        }
    }

    #[test]
    fn filtered_health_marks_whole_layout_fields() {
        // counts that a filter does not narrow are labeled, not silently mixed.
        let path = temp_dxf_path("health_unfiltered_scope");
        let _guard = TempGuard(vec![path.clone()]);
        let file = path.to_str().unwrap();
        let mut doc = CadDocument::new();
        doc.add_entity(EntityType::Line(Line::from_coords(
            0., 0., 0., 10., 0., 0.,
        ))).unwrap();
        DxfWriter::new(&doc).write_to_file(&path).unwrap();
        let unfiltered = compute_health_filtered_rs(file, "auto", true, None, &[]).unwrap();
        assert!(unfiltered.unfiltered_scope.is_empty());
        assert!(serde_json::to_value(&unfiltered).unwrap().get("unfiltered_scope").is_none());
        let filtered =
            compute_health_filtered_rs(file, "auto", true, Some([20., 20., 30., 30.]), &[]).unwrap();
        assert_eq!(filtered.unfiltered_scope, FILTERED_HEALTH_WHOLE_LAYOUT_SCOPE);
        assert_eq!(
            serde_json::to_value(&filtered).unwrap()["unfiltered_scope"][0],
            "table_count"
        );
    }

    #[test]
    fn test_health_empty_clean_and_heavy_layer_zero_dxf() {
        let empty_p = temp_dxf_path("empty");
        let clean_p = temp_dxf_path("clean");
        let messy_p = temp_dxf_path("messy");
        let _guard = TempGuard(vec![empty_p.clone(), clean_p.clone(), messy_p.clone()]);

        // 1. Empty drawing => status="empty", UNBOUND_EMPTY_DRAWING
        let empty_doc = CadDocument::new();
        DxfWriter::new(&empty_doc).write_to_file(&empty_p).unwrap();
        let rep_empty = compute_health_rs(empty_p.to_str().unwrap(), "auto", false).unwrap();
        let (_, embedded) = audit_with_health(
            empty_p.to_str().unwrap(), "auto", false, None, &[], None,
        ).unwrap();
        assert_eq!(serde_json::to_value(embedded).unwrap(),
                   serde_json::to_value(&rep_empty).unwrap());
        assert_eq!(rep_empty.status, "empty");
        assert_eq!(rep_empty.critical_count, 1);
        assert!(rep_empty
            .findings
            .iter()
            .any(|f| f.code == "UNBOUND_EMPTY_DRAWING" && f.severity == "critical"));

        // 2. Clean drawing on named layer => status="clean"
        let mut clean_doc = CadDocument::new();
        clean_doc
            .layers
            .add(Layer::with_color("WALLS", Color::GREEN))
            .unwrap();
        let mut line = Line::from_coords(0.0, 0.0, 0.0, 100.0, 0.0, 0.0);
        line.common.layer = "WALLS".to_string();
        clean_doc.add_entity(EntityType::Line(line)).unwrap();
        DxfWriter::new(&clean_doc).write_to_file(&clean_p).unwrap();
        let rep_clean = compute_health_rs(clean_p.to_str().unwrap(), "auto", false).unwrap();
        assert_eq!(rep_clean.status, "clean");
        assert_eq!(rep_clean.finding_count, 0);
        assert!(rep_clean.findings.is_empty());

        // 3. Heavy layer "0" (>=50 entities) + >=20 texts with no title block or design notes
        let mut messy_doc = CadDocument::new();
        for i in 0..30 {
            let x = (i as f64) * 100.0;
            let ln = Line::from_coords(x, 0.0, 0.0, x + 50.0, 50.0, 0.0);
            messy_doc.add_entity(EntityType::Line(ln)).unwrap();
        }
        for i in 0..25 {
            let txt = Text::with_value(
                format!("ITEM-{i}"),
                Vector3::new((i as f64) * 40.0, 200.0, 0.0),
            )
            .with_height(3.5);
            messy_doc.add_entity(EntityType::Text(Box::new(txt))).unwrap();
        }
        DxfWriter::new(&messy_doc).write_to_file(&messy_p).unwrap();
        let rep_messy = compute_health_rs(messy_p.to_str().unwrap(), "auto", false).unwrap();
        assert_eq!(rep_messy.status, "warning");
        assert!(rep_messy
            .findings
            .iter()
            .any(|f| f.code == "HEAVY_LAYER_ZERO"));
        assert!(rep_messy
            .findings
            .iter()
            .any(|f| f.code == "MISSING_TITLE_BLOCK" && f.severity == "info"));
        assert!(rep_messy
            .findings
            .iter()
            .any(|f| f.code == "MISSING_DESIGN_NOTES" && f.severity == "info"));
    }

    #[test]
    fn writeback_rejects_incomplete_data_cancel_and_input_change_without_publishing() {
        use crate::cache_version::FileVersion;
        use std::io::Write;
        use std::sync::{atomic::AtomicBool, Arc};
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("source.dxf");
        let output = dir.path().join("previous.dxf");
        let doc = CadDocument::new();
        DxfWriter::new(&doc).write_to_file(&input).unwrap();
        fs::write(&output, b"existing").unwrap();
        let original = fs::read(&input).unwrap();
        let version = FileVersion::read(&input, None).unwrap();

        for mode in ["partial", "invalid", "mismatch", "cancelled", "revised"] {
            let cancel = Arc::new(AtomicBool::new(false));
            let result = cad_kernel::request_ctx::with_request(Some(cancel.clone()), || {
                publish_annotation(&input, version, &output, false, |writer| {
                    if mode == "partial" || mode == "invalid" {
                        writer.write_all(b"broken").unwrap();
                        if mode == "partial" {
                            return Err("interrupted write".into());
                        }
                        return Ok(());
                    }
                    DxfWriter::new(&doc).write_to_writer(writer).map_err(|e| e.to_string())
                }, |_| {
                    match mode {
                        "mismatch" => return Err("readback mismatch".into()),
                        "cancelled" => cancel.store(true, Ordering::Release),
                        "revised" => fs::write(&input, b"updated externally").unwrap(),
                        _ => panic!("unreadable data reached verification"),
                    }
                    Ok(())
                })
            });
            let message = result.unwrap_err();
            if mode == "cancelled" {
                assert!(message.starts_with("Cancelled"));
            }
            if mode == "revised" {
                assert!(message.starts_with("InputChanged"));
            } else {
                assert_eq!(fs::read(&input).unwrap(), original);
            }
            assert_eq!(fs::read(&output).unwrap(), b"existing");
            assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
        }
    }

    #[test]
    fn writeback_reports_xdata_dstyle_units_and_blocks() {
        use acadrust::entities::{Dimension, DimensionAligned};
        use acadrust::tables::{AppId, BlockRecord};
        use acadrust::xdata::{ExtendedDataRecord, XDataValue};
        let mut expected = CadDocument::new();
        let mut dim = DimensionAligned::default();
        let mut data = ExtendedDataRecord::new("ACAD");
        for value in [
            XDataValue::String("DSTYLE".into()),
            XDataValue::ControlString("{".into()),
            XDataValue::Integer16(144),
            XDataValue::Real(27.0),
            XDataValue::ControlString("}".into()),
        ] {
            data.add_value(value);
        }
        dim.base.common.extended_data.add_record(data);
        let handle = expected.add_entity(EntityType::Dimension(Box::new(Dimension::Aligned(dim)))).unwrap();
        let mut actual = expected.clone();
        assert!(writeback_differences(&expected, &actual).is_empty());
        actual.get_entity_mut(handle).unwrap().common_mut().extended_data.remove_record("ACAD");
        expected.app_ids.add(AppId::new("REVIEW_METADATA")).unwrap();
        expected.block_records.add(BlockRecord::new("NESTED")).unwrap();
        expected.header.insertion_units = actual.header.insertion_units + 1;
        let issues = writeback_differences(&expected, &actual);
        for tag in ["insertion_units", "appids", "blocks(1)", "xdata(1)", "dstyle(1)"] {
            assert!(issues.iter().any(|s| s == tag), "{issues:?}");
        }
    }

    #[test]
    fn writeback_dwg_lossy_opt_in_and_repeated_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("legacy.dwg");
        let output = dir.path().join("review.dwg");
        let second = dir.path().join("second.dxf");
        let mut doc = CadDocument::with_version(DxfVersion::AC1018);
        doc.add_entity(EntityType::Line(Line::from_coords(0., 0., 0., 10., 15., 0.))).unwrap();
        DwgWriter::write_to_file(&input, &doc).unwrap();
        let old = fs::read(&input).unwrap();
        fs::write(&output, b"previous result").unwrap();
        let notes = [ReviewAnnotation {
            x: 1., y: 2., message: "复核".into(), radius: None, severity: None,
        }];
        let save = |source: &Path, target: &Path, lossy| {
            annotate_review_dxf_typed(
                source.to_str().unwrap(),
                target.to_str().unwrap(),
                &notes,
                &AnnotateReviewOpts {
                    layout: "Model",
                    auto_rotate: false,
                    allow_lossy_dwg: lossy,
                    ..Default::default()
                },
            )
            .map_err(String::from)
        };
        assert!(save(&input, &output, false).unwrap_err().contains("LOSSY_DWG_WRITE_REFUSED"));
        assert_eq!(fs::read(&output).unwrap(), b"previous result");
        let report = save(&input, &output, true).unwrap();
        assert!(report.degraded && report.degraded_reasons.iter().any(|s| s.contains("dwg_version_upgrade")));
        save(&output, &second, false).unwrap();
        let reread = DxfReader::from_file(&second).unwrap().read().unwrap();
        assert_eq!(reread.entities().filter(|e| matches!(e, EntityType::Text(t) if t.value == "复核")).count(), 2);
        assert_eq!(fs::read(&input).unwrap(), old);
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 3);
    }

    #[test]
    fn test_annotate_refuses_overwrite_original() {
        let in_p = temp_dxf_path("no_overwrite");
        let _guard = TempGuard(vec![in_p.clone()]);
        let doc = CadDocument::new();
        DxfWriter::new(&doc).write_to_file(&in_p).unwrap();

        let notes = [ReviewAnnotation {
            x: 10.0,
            y: 20.0,
            message: "Check clearance".to_string(),
            radius: Some(5.0),
            severity: Some("error".to_string()),
        }];

        // Exact same path
        let err1 = annotate_review_dxf_rs(
            in_p.to_str().unwrap(),
            in_p.to_str().unwrap(),
            &notes,
            false,
            None,
        )
        .unwrap_err();
        assert!(err1.to_string().contains("Refusing to overwrite original CAD file"));

        // Non-identical path string resolving to the same canonical file
        let alias = in_p
            .parent()
            .unwrap()
            .join(".")
            .join(in_p.file_name().unwrap());
        let err2 = annotate_review_dxf_rs(
            in_p.to_str().unwrap(),
            alias.to_str().unwrap(),
            &notes,
            false,
            None,
        )
        .unwrap_err();
        assert!(err2.to_string().contains("Refusing to overwrite original CAD file"));
    }

    #[test]
    fn test_annotate_revcloud_leader_text_roundtrip() {
        let in_p = temp_dxf_path("rt_in");
        let out_p = temp_dxf_path("rt_out");
        let _guard = TempGuard(vec![in_p.clone(), out_p.clone()]);

        let mut base_doc = CadDocument::new();
        base_doc
            .add_entity(EntityType::Line(Line::from_coords(
                0.0, 0.0, 0.0, 1000.0, 500.0, 0.0,
            )))
            .unwrap();
        DxfWriter::new(&base_doc).write_to_file(&in_p).unwrap();

        let notes = vec![
            ReviewAnnotation {
                x: 250.0,
                y: 125.0,
                message: "Missing fire damper\nVerify duct".to_string(),
                radius: None,
                severity: Some("error".to_string()),
            },
            ReviewAnnotation {
                x: 700.0,
                y: 350.0,
                message: "Confirm beam depth".to_string(),
                radius: Some(25.0),
                severity: Some("info".to_string()),
            },
        ];

        let outcome = annotate_review_dxf_rs(
            in_p.to_str().unwrap(),
            out_p.to_str().unwrap(),
            &notes,
            false,
            None,
        )
        .unwrap();

        assert!(outcome.ok);
        assert_eq!(outcome.layer, "AI_REVIEW_NOTES");
        assert_eq!(outcome.annotations_added, 2);
        assert_eq!(outcome.audit_anomalies_added, 0);

        // Original input file remains unmodified (1 entity, no AI_REVIEW_NOTES layer)
        let orig_reloaded = DxfReader::from_file(&in_p).unwrap().read().unwrap();
        assert_eq!(orig_reloaded.entities().count(), 1);
        assert!(!orig_reloaded.layers.contains("AI_REVIEW_NOTES"));

        // Output DXF round-trips cleanly with AI_REVIEW_NOTES layer + 2 revclouds + 2 leaders + 2 texts
        let reloaded = DxfReader::from_file(&out_p).unwrap().read().unwrap();
        let review_layer = reloaded
            .layers
            .get("AI_REVIEW_NOTES")
            .expect("AI_REVIEW_NOTES layer must exist");
        assert_eq!(review_layer.color, Color::RED);

        let mut clouds = Vec::new();
        let mut leaders = Vec::new();
        let mut texts = Vec::new();
        for e in reloaded.entities() {
            if e.common().layer != "AI_REVIEW_NOTES" {
                continue;
            }
            match e {
                EntityType::LwPolyline(lp) => clouds.push(lp),
                EntityType::Line(ln) => leaders.push(ln),
                EntityType::Text(t) => texts.push(t),
                _ => {}
            }
        }

        assert_eq!(clouds.len(), 2);
        for lp in &clouds {
            assert!(lp.is_closed);
            assert_eq!(lp.vertices.len(), 8);
            assert!(lp.vertices.iter().all(|v| (v.bulge - 0.45).abs() < 1e-6));
        }
        assert_eq!(leaders.len(), 2);
        assert_eq!(texts.len(), 2);
        assert!(texts
            .iter()
            .any(|t| t.value == "Missing fire damper Verify duct" && t.common.color == Color::RED));
        assert!(texts
            .iter()
            .any(|t| t.value == "Confirm beam depth" && t.common.color == Color::BLUE));
    }

    #[test]
    fn test_annotate_robust_bbox_ignores_outlier_and_scales_proportionally() {
        let in_p = temp_dxf_path("outlier_metric_in");
        let out_default_p = temp_dxf_path("outlier_metric_default_out");
        let out_explicit_p = temp_dxf_path("outlier_metric_explicit_out");
        let _guard = TempGuard(vec![
            in_p.clone(),
            out_default_p.clone(),
            out_explicit_p.clone(),
        ]);

        // Metric building spanning [5..45] x [0..25] (span = 40m) with 1 stray outlier at 100000
        let mut doc = CadDocument::new();
        for i in 0..16 {
            let x = 5.0 + (i as f64) * 2.5;
            doc.add_entity(EntityType::Line(Line::from_coords(x, 0.0, 0.0, x, 25.0, 0.0)))
                .unwrap();
        }
        doc.add_entity(EntityType::Line(Line::from_coords(5.0, 0.0, 0.0, 45.0, 0.0, 0.0)))
            .unwrap();
        doc.add_entity(EntityType::Line(Line::from_coords(5.0, 25.0, 0.0, 45.0, 25.0, 0.0)))
            .unwrap();
        // Stray outlier line far away
        doc.add_entity(EntityType::Line(Line::from_coords(
            100_000.0, 100_000.0, 0.0, 100_050.0, 100_050.0, 0.0,
        )))
        .unwrap();
        DxfWriter::new(&doc).write_to_file(&in_p).unwrap();

        // 1. Default radius must scale to ~40m building (r ~ 1.0, text_h ~ 0.45), NOT 500/200!
        let note_default = [ReviewAnnotation {
            x: 25.0,
            y: 12.0,
            message: "Check lobby door".to_string(),
            radius: None,
            severity: Some("error".to_string()),
        }];
        annotate_review_dxf_rs(
            in_p.to_str().unwrap(),
            out_default_p.to_str().unwrap(),
            &note_default,
            false,
            None,
        )
        .unwrap();
        let reloaded_def = DxfReader::from_file(&out_default_p).unwrap().read().unwrap();
        let def_cloud = reloaded_def
            .entities()
            .find_map(|e| match e {
                EntityType::LwPolyline(lp) if e.common().layer == "AI_REVIEW_NOTES" => Some(lp),
                _ => None,
            })
            .unwrap();
        let def_r = (def_cloud.vertices[0].location.x - 25.0).abs();
        assert!(
            def_r > 0.4 && def_r < 2.0,
            "Default revcloud radius {def_r} should match 40m building span, not outlier!"
        );
        let def_txt = reloaded_def
            .entities()
            .find_map(|e| match e {
                EntityType::Text(t) if e.common().layer == "AI_REVIEW_NOTES" => Some(t),
                _ => None,
            })
            .unwrap();
        assert!(
            def_txt.height > 0.2 && def_txt.height < 1.2,
            "Default text height {} should be proportional to 40m building",
            def_txt.height
        );

        // 2. Explicit radius 1.5 must scale text_h proportionally (no hardcoded 1.5 floor!)
        let note_explicit = [ReviewAnnotation {
            x: 25.0,
            y: 12.0,
            message: "Explicit small radius".to_string(),
            radius: Some(1.5),
            severity: Some("warning".to_string()),
        }];
        annotate_review_dxf_rs(
            in_p.to_str().unwrap(),
            out_explicit_p.to_str().unwrap(),
            &note_explicit,
            false,
            None,
        )
        .unwrap();
        let reloaded_exp = DxfReader::from_file(&out_explicit_p).unwrap().read().unwrap();
        let exp_txt = reloaded_exp
            .entities()
            .find_map(|e| match e {
                EntityType::Text(t) if e.common().layer == "AI_REVIEW_NOTES" => Some(t),
                _ => None,
            })
            .unwrap();
        assert!(
            exp_txt.height < 1.0 && exp_txt.height > 0.2,
            "Explicit radius=1.5 text_h {} should be ~0.525, not hardcoded 1.5 floor",
            exp_txt.height
        );
    }

    #[test]
    fn test_annotate_staggers_overlapping_callouts_inside_bbox() {
        let in_p = temp_dxf_path("stagger_in");
        let out_p = temp_dxf_path("stagger_out");
        let _guard = TempGuard(vec![in_p.clone(), out_p.clone()]);

        // Building spanning [200..800] x [100..700]
        let mut doc = CadDocument::new();
        for i in 0..15 {
            let x = 200.0 + (i as f64) * 40.0;
            doc.add_entity(EntityType::Line(Line::from_coords(x, 100.0, 0.0, x, 700.0, 0.0)))
                .unwrap();
        }
        DxfWriter::new(&doc).write_to_file(&in_p).unwrap();

        // 5 overlapping notes at the exact same coordinate (300, 500)
        let notes: Vec<ReviewAnnotation> = (0..5)
            .map(|i| ReviewAnnotation {
                x: 300.0,
                y: 500.0,
                message: format!("[AI-AUDIT] Finding #{i}"),
                radius: None,
                severity: Some("error".to_string()),
            })
            .collect();

        annotate_review_dxf_rs(in_p.to_str().unwrap(), out_p.to_str().unwrap(), &notes, false, None)
            .unwrap();

        let reloaded = DxfReader::from_file(&out_p).unwrap().read().unwrap();
        let mut ys: Vec<f64> = Vec::new();
        let mut text_h = 0.0f64;
        let mut cloud_centers: Vec<(f64, f64)> = Vec::new();
        for e in reloaded.entities() {
            if e.common().layer == "AI_REVIEW_NOTES" {
                match e {
                    EntityType::Text(t) => {
                        ys.push(t.insertion_point.y);
                        text_h = t.height;
                    }
                    EntityType::LwPolyline(lp) => {
                        let cx = lp.vertices.iter().map(|v| v.location.x).sum::<f64>()
                            / (lp.vertices.len().max(1) as f64);
                        let cy = lp.vertices.iter().map(|v| v.location.y).sum::<f64>()
                            / (lp.vertices.len().max(1) as f64);
                        cloud_centers.push((cx, cy));
                    }
                    _ => {}
                }
            }
        }
        assert_eq!(cloud_centers.len(), 5);
        for (cx, cy) in cloud_centers {
            assert!(
                (cx - 300.0).abs() < 1e-4 && (cy - 500.0).abs() < 1e-4,
                "Revision cloud must stay pinned at exact defect coord (300, 500), got ({cx}, {cy})"
            );
        }
        assert_eq!(ys.len(), 5);
        ys.sort_by(|a, b| a.total_cmp(b));
        for pair in ys.windows(2) {
            let gap = pair[1] - pair[0];
            assert!(
                gap >= text_h * 2.5,
                "Overlapping callouts not staggered enough: gap={gap}, text_h={text_h}"
            );
        }
    }

    #[test]
    fn test_annotate_legacy_dxf_chinese_utf8_and_paperspace() {
        let in_p = temp_dxf_path("legacy_cn_in");
        let out_p = temp_dxf_path("legacy_cn_out");
        let ps_in_p = temp_dxf_path("paperspace_in");
        let ps_out_p = temp_dxf_path("paperspace_out");
        let _guard = TempGuard(vec![
            in_p.clone(),
            out_p.clone(),
            ps_in_p.clone(),
            ps_out_p.clone(),
        ]);

        // 1. Legacy AC1015 (R2000) DXF + Chinese review note must upgrade to AC1027 UTF-8 without mojibake
        let mut legacy_doc = CadDocument::with_version(DxfVersion::AC1015);
        legacy_doc
            .add_entity(EntityType::Line(Line::from_coords(
                0.0, 0.0, 0.0, 500.0, 400.0, 0.0,
            )))
            .unwrap();
        DxfWriter::new(&legacy_doc).write_to_file(&in_p).unwrap();

        let cn_notes = [ReviewAnnotation {
            x: 200.0,
            y: 150.0,
            message: "消防通道宽度不足1.2m".to_string(),
            radius: None,
            severity: Some("error".to_string()),
        }];
        let cn_out = annotate_review_dxf_rs(
            in_p.to_str().unwrap(),
            out_p.to_str().unwrap(),
            &cn_notes,
            false,
            None,
        )
        .unwrap();
        assert_eq!(cn_out.omitted_arch_records, 0);
        let reloaded_cn = DxfReader::from_file(&out_p).unwrap().read().unwrap();
        assert!(reloaded_cn.version >= DxfVersion::AC1021);
        assert!(reloaded_cn.entities().any(|e| matches!(
            e,
            EntityType::Text(t) if t.value == "消防通道宽度不足1.2m"
        )));

        // 2. PaperSpace-dominant drawing must annotate inside PaperSpace layout, not ModelSpace
        let mut ps_doc = CadDocument::new();
        for i in 0..15 {
            let x = (i as f64) * 20.0;
            ps_doc
                .add_entity_to_layout(
                    EntityType::Line(Line::from_coords(x, 0.0, 0.0, x + 10.0, 100.0, 0.0)),
                    "Layout1",
                )
                .unwrap();
        }
        DxfWriter::new(&ps_doc).write_to_file(&ps_in_p).unwrap();
        let ps_notes = [ReviewAnnotation {
            x: 50.0,
            y: 50.0,
            message: "PaperSpace Callout".to_string(),
            radius: None,
            severity: Some("warning".to_string()),
        }];
        let ps_res = annotate_review_dxf_rs(
            ps_in_p.to_str().unwrap(),
            ps_out_p.to_str().unwrap(),
            &ps_notes,
            false,
            None,
        )
        .unwrap();
        assert_eq!(ps_res.target_layout, "Layout1");
        let reloaded_ps = DxfReader::from_file(&ps_out_p).unwrap().read().unwrap();
        let ms_review_cnt = reloaded_ps
            .block_records
            .get("*Model_Space")
            .map(|br| {
                br.entity_handles
                    .iter()
                    .filter(|h| {
                        reloaded_ps
                            .get_entity(**h)
                            .is_some_and(|e| e.common().layer == "AI_REVIEW_NOTES")
                    })
                    .count()
            })
            .unwrap_or(0);
        assert_eq!(ms_review_cnt, 0, "ModelSpace must have 0 PaperSpace review entities");
        let ps_review_cnt = reloaded_ps
            .entities()
            .filter(|e| e.common().layer == "AI_REVIEW_NOTES")
            .count();
        assert_eq!(ps_review_cnt, 3);
    }

    #[test]
    fn test_health_disk_verified_raster_image() {
        let dir = std::env::temp_dir().join(format!("cadpeek_img_health_{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let img_p = dir.join("site.png");
        let dxf_ok = dir.join("with_img.dxf");
        let dxf_miss = dir.join("missing_img.dxf");
        fs::write(&img_p, b"PNG_STUB").unwrap();
        let _guard = TempGuard(vec![img_p.clone(), dxf_ok.clone(), dxf_miss.clone()]);

        let build_img_dxf = |path: &Path, ref_name: &str| {
            let mut doc = CadDocument::new();
            doc.layers
                .add(Layer::with_color("PLAN", Color::GREEN))
                .unwrap();
            let mut img = acadrust::entities::RasterImage::new(
                ref_name,
                Vector3::new(0.0, 0.0, 0.0),
                100.0,
                100.0,
            );
            img.common.layer = "PLAN".to_string();
            let mut def = acadrust::objects::ImageDefinition::new(ref_name);
            let def_h = doc.allocate_handle();
            def.handle = def_h;
            doc.objects.insert(def_h, ObjectType::ImageDefinition(def));
            img.definition_handle = Some(def_h);
            doc.add_entity(EntityType::RasterImage(Box::new(img))).unwrap();
            DxfWriter::new(&doc).write_to_file(path).unwrap();
        };

        build_img_dxf(&dxf_ok, "site.png");
        build_img_dxf(&dxf_miss, "nonexistent_photo.png");

        let rep_ok = compute_health_rs(dxf_ok.to_str().unwrap(), "auto", false).unwrap();
        assert_eq!(rep_ok.status, "clean");
        assert!(
            !rep_ok.findings.iter().any(|f| f.code == "MISSING_EXTERNAL_IMAGES"),
            "Image exists on disk, must not penalize!"
        );

        let rep_miss = compute_health_rs(dxf_miss.to_str().unwrap(), "auto", false).unwrap();
        assert_eq!(rep_miss.status, "warning");
        assert_eq!(rep_miss.warning_count, 1);
        assert!(rep_miss
            .findings
            .iter()
            .any(|f| f.code == "MISSING_EXTERNAL_IMAGES"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn writeback_xdata_1005_live_handles_and_metadata_across_three_paths() {
        use acadrust::entities::{AttributeEntity, Dimension, DimensionAligned, Insert};
        use acadrust::objects::XRecord;
        use acadrust::tables::{AppId, BlockRecord};
        use acadrust::xdata::{ExtendedDataRecord, XDataValue};

        let dir = tempfile::tempdir().unwrap();
        let src_dxf = dir.path().join("full_meta_src.dxf");
        let src_dwg = dir.path().join("full_meta_src.dwg");

        let mut doc = CadDocument::with_version(DxfVersion::AC1027);
        doc.header.insertion_units = 6; // Meters

        // Custom layers with distinct frozen/off/locked/non-plot/color/transparency states
        let mut lay_frozen = Layer::with_color("ARCH_FROZEN", Color::GREEN);
        lay_frozen.freeze();
        lay_frozen.is_plottable = false;
        let frozen_h = doc.allocate_handle();
        lay_frozen.handle = frozen_h;
        doc.layers.add(lay_frozen).unwrap();

        let mut lay_off = Layer::with_color("ARCH_OFF", Color::CYAN);
        lay_off.turn_off();
        lay_off.lock();
        doc.layers.add(lay_off).unwrap();

        // Custom APPID
        let mut app = AppId::new("CADPEEK_LINK");
        app.handle = doc.allocate_handle();
        doc.app_ids.add(app).unwrap();

        // Reusable block + XREF block record
        let mut blk = BlockRecord::new("TAG_BLK");
        let blk_h = doc.allocate_handle();
        blk.handle = blk_h;
        doc.block_records.add(blk).unwrap();

        let mut xref_blk = BlockRecord::new("EXT_SITE");
        xref_blk.handle = doc.allocate_handle();
        xref_blk.flags.is_xref = true;
        xref_blk.flags.is_xref_overlay = true;
        xref_blk.xref_path = "missing_site_ref.dwg".to_string();
        doc.block_records.add(xref_blk).unwrap();

        // Live target entity
        let target_line = Line::from_coords(0.0, 0.0, 0.0, 200.0, 0.0, 0.0);
        let line_h = doc.add_entity(EntityType::Line(target_line)).unwrap();

        // Live XRecord object
        let mut xrec = XRecord::new();
        let xrec_h = doc.allocate_handle();
        xrec.handle = xrec_h;
        doc.objects.insert(xrec_h, ObjectType::XRecord(xrec));

        // Live INSERT with inline ATTRIB carrying XDATA 1005 -> line_h
        let mut ins = Insert::new("TAG_BLK", Vector3::new(50.0, 50.0, 0.0));
        let mut attr = AttributeEntity::new("MARK".to_string(), "A-01".to_string());
        attr.insertion_point = Vector3::new(50.0, 52.0, 0.0);
        let attr_h = doc.allocate_handle();
        attr.common.handle = attr_h;
        let mut attr_xd = ExtendedDataRecord::new("CADPEEK_LINK");
        attr_xd.add_value(XDataValue::String("attrib-ref".into()));
        attr_xd.add_value(XDataValue::Handle(line_h));
        attr.common.extended_data.add_record(attr_xd);
        ins.attributes.push(attr);
        let _ins_h = doc.add_entity(EntityType::Insert(Box::new(ins))).unwrap();

        // Entity carrying live XDATA 1005 handles to entity, layer, block_record, object, and inline ATTRIB
        let mut carrier = Line::from_coords(10.0, 10.0, 0.0, 100.0, 10.0, 0.0);
        let mut xd = ExtendedDataRecord::new("CADPEEK_LINK");
        xd.add_value(XDataValue::Integer16(1));
        xd.add_value(XDataValue::Handle(line_h));
        xd.add_value(XDataValue::Handle(frozen_h));
        xd.add_value(XDataValue::Handle(blk_h));
        xd.add_value(XDataValue::Handle(xrec_h));
        xd.add_value(XDataValue::Handle(attr_h));
        carrier.common.extended_data.add_record(xd);
        let carrier_h = doc.add_entity(EntityType::Line(carrier)).unwrap();

        // Dimension with explicit ACAD DSTYLE override
        let mut dim = DimensionAligned::default();
        dim.first_point = Vector3::new(0.0, 0.0, 0.0);
        dim.second_point = Vector3::new(200.0, 0.0, 0.0);
        let mut dstyle_xd = ExtendedDataRecord::new("ACAD");
        for v in [
            XDataValue::String("DSTYLE".into()),
            XDataValue::ControlString("{".into()),
            XDataValue::Integer16(144),
            XDataValue::Real(2.5),
            XDataValue::ControlString("}".into()),
        ] {
            dstyle_xd.add_value(v);
        }
        dim.base.common.extended_data.add_record(dstyle_xd);
        let dim_h = doc
            .add_entity(EntityType::Dimension(Box::new(Dimension::Aligned(dim))))
            .unwrap();

        // PaperSpace entity to ensure multi-layout preservation
        doc.add_entity_to_layout(
            EntityType::Line(Line::from_coords(0.0, 0.0, 0.0, 50.0, 50.0, 0.0)),
            "Layout1",
        )
        .unwrap();

        DxfWriter::new(&doc).write_to_file(&src_dxf).unwrap();
        DwgWriter::write_to_file(&src_dwg, &doc).unwrap();
        let src_dxf_bytes = fs::read(&src_dxf).unwrap();
        let src_dwg_bytes = fs::read(&src_dwg).unwrap();

        let note1 = [ReviewAnnotation {
            x: 20.0,
            y: 20.0,
            message: "PASS1_OK".into(),
            radius: Some(4.0),
            severity: Some("info".into()),
        }];
        let note2 = [ReviewAnnotation {
            x: 60.0,
            y: 20.0,
            message: "PASS2_OK".into(),
            radius: Some(4.0),
            severity: Some("warning".into()),
        }];

        // Test all 3 core format paths: DXF->DXF, DWG->DWG, DWG->DXF (each with strict_lossless + pass2)
        for (tag, src, ext) in [
            ("dxf_to_dxf", &src_dxf, "dxf"),
            ("dwg_to_dwg", &src_dwg, "dwg"),
            ("dwg_to_dxf", &src_dwg, "dxf"),
        ] {
            let out1 = dir.path().join(format!("{tag}_p1.{ext}"));
            let out2 = dir.path().join(format!("{tag}_p2.{ext}"));
            let r1 = annotate_review_dxf_with_strict_opts(
                src.to_str().unwrap(),
                out1.to_str().unwrap(),
                &note1,
                false,
                None,
                "Model",
                false,
                false,
                true,
            )
            .unwrap_or_else(|e| panic!("{tag} pass1 failed: {e}"));
            assert!(!r1.degraded, "{tag} pass1 degraded: {:?}", r1.degraded_reasons);
            assert!(r1.write_warnings.is_empty(), "{tag} pass1 warnings: {:?}", r1.write_warnings);

            let r2 = annotate_review_dxf_with_strict_opts(
                out1.to_str().unwrap(),
                out2.to_str().unwrap(),
                &note2,
                false,
                None,
                "Model",
                false,
                false,
                true,
            )
            .unwrap_or_else(|e| panic!("{tag} pass2 failed: {e}"));
            assert!(!r2.degraded, "{tag} pass2 degraded: {:?}", r2.degraded_reasons);

            let (reopened, _) = crate::load_cad_doc(&out2).unwrap();
            assert_eq!(reopened.header.insertion_units, 6, "{tag} insertion_units");
            assert!(reopened.app_ids.contains("CADPEEK_LINK"), "{tag} appid");
            let lf = reopened.layers.get("ARCH_FROZEN").unwrap();
            assert!(lf.is_frozen() && !lf.is_plottable && lf.color == Color::GREEN, "{tag} frozen layer");
            let lo = reopened.layers.get("ARCH_OFF").unwrap();
            assert!(lo.is_off() && lo.is_locked() && lo.color == Color::CYAN, "{tag} off layer");
            let xr = reopened.block_records.get("EXT_SITE").unwrap();
            assert!(xr.flags.is_xref && xr.flags.is_xref_overlay && xr.xref_path == "missing_site_ref.dwg", "{tag} xref");
            let layouts = crate::collect_layouts(&reopened);
            assert!(layouts.iter().any(|(n, _)| n.eq_ignore_ascii_case("Layout1")), "{tag} layout");
            let carrier_re = reopened.get_entity(carrier_h).unwrap();
            let rec_re = carrier_re
                .common()
                .extended_data
                .get_record("CADPEEK_LINK")
                .expect("carrier XDATA must survive");
            assert_eq!(
                rec_re.values,
                vec![
                    XDataValue::Integer16(1),
                    XDataValue::Handle(line_h),
                    XDataValue::Handle(frozen_h),
                    XDataValue::Handle(blk_h),
                    XDataValue::Handle(xrec_h),
                    XDataValue::Handle(attr_h),
                ],
                "{tag} live 1005 handles must survive roundtrip"
            );
            let dim_re = match reopened.get_entity(dim_h).unwrap() {
                EntityType::Dimension(d) => d,
                other => panic!("{tag} expected dimension, got {:?}", crate::dxftype_name(other)),
            };
            let ov = crate::dimensions_scale::resolve_dim_style_overrides(&reopened, dim_re);
            assert!(
                ov.0.is_some_and(|v| (v - 2.5).abs() < 1e-9),
                "{tag} DSTYLE dimlfac lost: {ov:?}"
            );
            assert_eq!(
                reopened
                    .entities()
                    .filter(|e| matches!(e, EntityType::Text(t) if t.value == "PASS1_OK" || t.value == "PASS2_OK"))
                    .count(),
                2,
                "{tag} both pass annotations must exist"
            );
        }

        // Source files must remain byte-for-byte identical
        assert_eq!(fs::read(&src_dxf).unwrap(), src_dxf_bytes);
        assert_eq!(fs::read(&src_dwg).unwrap(), src_dwg_bytes);
    }

    #[test]
    fn writeback_xdata_1005_dangling_handle_dwg_preserves_and_dxf_strict_refuses() {
        use acadrust::tables::AppId;
        use acadrust::xdata::{ExtendedDataRecord, XDataValue};

        let dir = tempfile::tempdir().unwrap();
        let src_dwg = dir.path().join("dangling_1005.dwg");
        let out_dwg = dir.path().join("out_strict.dwg");
        let out_dxf_default = dir.path().join("out_default.dxf");
        let out_dxf_strict = dir.path().join("out_strict.dxf");

        let mut doc = CadDocument::with_version(DxfVersion::AC1027);
        let mut app = AppId::new("AcDbBlockRepETag");
        app.handle = doc.allocate_handle();
        doc.app_ids.add(app).unwrap();
        let mut line = Line::from_coords(0.0, 0.0, 0.0, 100.0, 0.0, 0.0);
        let mut xd = ExtendedDataRecord::new("AcDbBlockRepETag");
        xd.add_value(XDataValue::Integer16(1));
        xd.add_value(XDataValue::Integer32(88));
        xd.add_value(XDataValue::Handle(acadrust::Handle::new(0x54B)));
        line.common.extended_data.add_record(xd);
        let line_h = doc.add_entity(EntityType::Line(line)).unwrap();
        DwgWriter::write_to_file(&src_dwg, &doc).unwrap();
        let src_bytes = fs::read(&src_dwg).unwrap();

        let notes = [ReviewAnnotation {
            x: 10.0,
            y: 10.0,
            message: "CHECK_1005".into(),
            radius: Some(3.0),
            severity: None,
        }];

        // 1. DWG -> DWG strict lossless preserves 0x54B verbatim
        let dwg_res = annotate_review_dxf_with_strict_opts(
            src_dwg.to_str().unwrap(),
            out_dwg.to_str().unwrap(),
            &notes,
            false,
            None,
            "Model",
            false,
            false,
            true,
        )
        .unwrap();
        assert!(!dwg_res.degraded);
        let (re_dwg, _) = crate::load_cad_doc(&out_dwg).unwrap();
        let xd_dwg = re_dwg
            .get_entity(line_h)
            .unwrap()
            .common()
            .extended_data
            .get_record("AcDbBlockRepETag")
            .unwrap();
        assert_eq!(
            xd_dwg.values[2],
            XDataValue::Handle(acadrust::Handle::new(0x54B))
        );

        // 2. DWG -> DXF default succeeds with explicit dangling-handle diagnostic
        let dxf_res = annotate_review_dxf_with_strict_opts(
            src_dwg.to_str().unwrap(),
            out_dxf_default.to_str().unwrap(),
            &notes,
            false,
            None,
            "Model",
            false,
            false,
            false,
        )
        .unwrap();
        assert!(dxf_res.degraded);
        assert!(
            dxf_res
                .write_warnings
                .iter()
                .any(|w| w.contains("xdata_dangling_handle_zeroed") && w.contains("0x54B->0")),
            "expected explicit 0x54B->0 diagnostic, got {:?}",
            dxf_res.write_warnings
        );

        // 3. DWG -> DXF strict lossless refuses and preserves pre-existing target untouched
        fs::write(&out_dxf_strict, b"PRE_EXISTING_TARGET").unwrap();
        let err = annotate_review_dxf_with_strict_opts(
            src_dwg.to_str().unwrap(),
            out_dxf_strict.to_str().unwrap(),
            &notes,
            false,
            None,
            "Model",
            false,
            false,
            true,
        )
        .unwrap_err();
        assert!(
            err.to_string().starts_with("LOSSY_WRITE_REFUSED:")
                && err.message().contains("0x54B->0"),
            "unexpected strict refusal: {err}"
        );
        assert_eq!(fs::read(&out_dxf_strict).unwrap(), b"PRE_EXISTING_TARGET");
        assert_eq!(fs::read(&src_dwg).unwrap(), src_bytes);
        // Zero leftover temp files
        let stray: Vec<_> = fs::read_dir(dir.path())
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with(".cad-review-"))
            .collect();
        assert!(stray.is_empty(), "leftover temp files: {stray:?}");
    }

    #[test]
    fn writeback_concurrent_same_target_preserves_integrity_and_cleans_tempfiles() {
        use std::sync::{atomic::AtomicBool, Arc, Barrier};

        let dir = tempfile::tempdir().unwrap();
        let src_dxf = dir.path().join("concurrent_src.dxf");
        let shared_out = dir.path().join("shared_target.dxf");

        let mut doc = CadDocument::with_version(DxfVersion::AC1027);
        doc.add_entity(EntityType::Line(Line::from_coords(0., 0., 0., 100., 50., 0.)))
            .unwrap();
        DxfWriter::new(&doc).write_to_file(&src_dxf).unwrap();
        let orig_bytes = fs::read(&src_dxf).unwrap();
        fs::write(&shared_out, b"OLD_SENTINEL").unwrap();

        let workers = 8usize;
        let barrier = Arc::new(Barrier::new(workers));
        let mut handles = Vec::new();
        for idx in 0..workers {
            let b = Arc::clone(&barrier);
            let src = src_dxf.clone();
            let out = shared_out.clone();
            handles.push(std::thread::spawn(move || {
                b.wait();
                let notes = [ReviewAnnotation {
                    x: 10.0 + idx as f64,
                    y: 20.0,
                    message: format!("WORKER-{idx}"),
                    radius: Some(3.0),
                    severity: None,
                }];
                if idx < 4 {
                    // Normal concurrent writers racing on same target
                    let res = annotate_review_dxf_with_strict_opts(
                        src.to_str().unwrap(),
                        out.to_str().unwrap(),
                        &notes,
                        false,
                        None,
                        "Model",
                        false,
                        false,
                        true,
                    );
                    assert!(res.is_ok(), "worker {idx} failed: {res:?}");
                } else if idx < 6 {
                    // Pre-cancelled concurrent workers must fail cleanly without corrupting target
                    let cancel = Arc::new(AtomicBool::new(true));
                    let res = cad_kernel::request_ctx::with_request(Some(cancel), || {
                        annotate_review_dxf_with_strict_opts(
                            src.to_str().unwrap(),
                            out.to_str().unwrap(),
                            &notes,
                            false,
                            None,
                            "Model",
                            false,
                            false,
                            true,
                        )
                    });
                    assert!(res.unwrap_err().to_string().starts_with("Cancelled"));
                } else {
                    // Contradictory strict+lossy workers must fail cleanly
                    let res = annotate_review_dxf_with_strict_opts(
                        src.to_str().unwrap(),
                        out.to_str().unwrap(),
                        &notes,
                        false,
                        None,
                        "Model",
                        false,
                        true,
                        true,
                    );
                    assert!(res.unwrap_err().to_string().starts_with("LOSSY_WRITE_REFUSED"));
                }
            }));
        }
        for h in handles {
            h.join().unwrap();
        }

        // Final target must be a complete, valid DXF from one of workers 0..4
        let (reloaded, probe) = crate::load_cad_doc(&shared_out).unwrap();
        assert_eq!(probe.recovered_errors, 0);
        assert_eq!(probe.skipped_records, 0);
        let texts: Vec<String> = reloaded
            .entities()
            .filter_map(|e| match e {
                EntityType::Text(t) if e.common().layer == "AI_REVIEW_NOTES" => Some(t.value.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(texts.len(), 1, "expected exactly one winner's review text, got {texts:?}");
        assert!(texts[0].starts_with("WORKER-"));
        assert_eq!(fs::read(&src_dxf).unwrap(), orig_bytes);

        let stray: Vec<_> = fs::read_dir(dir.path())
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with(".cad-review-"))
            .collect();
        assert!(stray.is_empty(), "leftover temp files: {stray:?}");
    }

    #[cfg(unix)]
    #[test]
    fn writeback_refuses_hardlink_and_symlink_to_original() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("orig.dxf");
        let hard = dir.path().join("orig_hardlink.dxf");
        let sym = dir.path().join("orig_symlink.dxf");

        let mut doc = CadDocument::new();
        doc.add_entity(EntityType::Line(Line::from_coords(0., 0., 0., 10., 0., 0.)))
            .unwrap();
        DxfWriter::new(&doc).write_to_file(&src).unwrap();
        let orig_bytes = fs::read(&src).unwrap();
        fs::hard_link(&src, &hard).unwrap();
        std::os::unix::fs::symlink(&src, &sym).unwrap();

        let notes = [ReviewAnnotation {
            x: 1.0,
            y: 1.0,
            message: "NO_OVERWRITE".into(),
            radius: None,
            severity: None,
        }];
        for alias in [&hard, &sym] {
            let err = annotate_review_dxf_rs(
                src.to_str().unwrap(),
                alias.to_str().unwrap(),
                &notes,
                false,
                None,
            )
            .unwrap_err();
            assert!(
                err.to_string().contains("Refusing to overwrite original CAD file"),
                "got: {err}"
            );
        }
        assert_eq!(fs::read(&src).unwrap(), orig_bytes);
    }

    #[test]
    fn writeback_cancelled_preserves_existing_target_and_leaves_no_temp() {
        use std::sync::atomic::AtomicBool;
        use std::sync::Arc;
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("cancel_src.dxf");
        let dst = dir.path().join("cancel_dst.dxf");

        let mut doc = CadDocument::new();
        doc.add_entity(EntityType::Line(Line::from_coords(0., 0., 0., 50., 0., 0.)))
            .unwrap();
        DxfWriter::new(&doc).write_to_file(&src).unwrap();

        let sentinel = b"PRE_EXISTING_TARGET_MUST_SURVIVE_CANCEL\n";
        fs::write(&dst, sentinel).unwrap();

        let notes = [ReviewAnnotation {
            x: 10.0,
            y: 10.0,
            message: "SHOULD_NOT_PUBLISH".into(),
            radius: None,
            severity: None,
        }];
        let cancel = Arc::new(AtomicBool::new(true));
        let err = cad_kernel::request_ctx::with_request(Some(cancel), || {
            annotate_review_dxf_rs(
                src.to_str().unwrap(),
                dst.to_str().unwrap(),
                &notes,
                false,
                None,
            )
        })
        .unwrap_err();
        assert!(err.to_string().contains("Cancelled"), "expected Cancelled error, got: {err}");
        assert_eq!(
            fs::read(&dst).unwrap(),
            sentinel,
            "existing target file must remain untouched when writeback is cancelled"
        );
        let stray: Vec<_> = fs::read_dir(dir.path())
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with(".cad-review-"))
            .collect();
        assert!(stray.is_empty(), "leftover temp files: {stray:?}");
    }

    #[test]
    fn annotate_review_bytes_typed_verifies_roundtrip_and_cleans_temp() {
        let dir = tempfile::tempdir().unwrap();
        let src_dxf = dir.path().join("mem_src.dxf");
        let src_dwg = dir.path().join("mem_legacy.dwg");
        let mut doc = CadDocument::with_version(DxfVersion::AC1018);
        doc.add_entity(EntityType::Line(Line::from_coords(0., 0., 0., 50., 50., 0.)))
            .unwrap();
        DxfWriter::new(&doc).write_to_file(&src_dxf).unwrap();
        DwgWriter::write_to_file(&src_dwg, &doc).unwrap();

        let notes = [ReviewAnnotation {
            x: 10.0,
            y: 20.0,
            message: "MEM_CALLOUT_中文".into(),
            radius: None,
            severity: Some("warning".into()),
        }];
        let opts = AnnotateReviewOpts {
            layout: "Model",
            auto_rotate: false,
            ..Default::default()
        };
        let (dxf_out, dxf_bytes) = annotate_review_bytes_typed(
            src_dxf.to_str().unwrap(),
            false,
            &notes,
            &opts,
        )
        .unwrap();
        assert!(dxf_out.ok && dxf_out.out_dxf_path.is_empty());
        let reread = DxfReader::from_reader(std::io::Cursor::new(dxf_bytes))
            .unwrap()
            .read()
            .unwrap();
        assert!(reread
            .entities()
            .any(|e| matches!(e, EntityType::Text(t) if t.value == "MEM_CALLOUT_中文")));

        let lossy_err = annotate_review_bytes_typed(
            src_dwg.to_str().unwrap(),
            true,
            &notes,
            &opts,
        )
        .unwrap_err();
        assert!(matches!(lossy_err, crate::CadError::LossyDwgWriteRefused(_)));

        let (dwg_out, dwg_bytes) = annotate_review_bytes_typed(
            src_dwg.to_str().unwrap(),
            true,
            &notes,
            &AnnotateReviewOpts {
                allow_lossy_dwg: true,
                ..opts
            },
        )
        .unwrap();
        assert!(dwg_out.ok && dwg_out.out_dxf_path.is_empty());
        assert!(dwg_bytes.starts_with(b"AC10"));
    }

    #[test]
    fn overlay_readback_errors_ignore_words_in_user_file_names() {
        use acadrust::tables::BlockRecord;
        let handle = acadrust::Handle::new(0x99);
        let missing =
            verify_overlay_xref_readback(&CadDocument::new(), "FileNotFound", "a.dwg", handle)
                .unwrap_err();
        assert_eq!(missing.code(), crate::CadErrorCode::RuntimeError);
        let missing_text = "XREF overlay block record 'FileNotFound' missing on readback";
        assert_eq!(missing.message(), missing_text);

        let mut doc = CadDocument::new();
        doc.block_records.add(BlockRecord::new("FileNotFound")).unwrap();
        let flags =
            verify_overlay_xref_readback(&doc, "FileNotFound", "a.dwg", handle).unwrap_err();
        assert_eq!(flags.code(), crate::CadErrorCode::RuntimeError);
        assert_eq!(
            flags.message(),
            "XREF overlay block record 'FileNotFound' lost overlay flags on readback"
        );

        let record = doc.block_records.get_mut("FileNotFound").unwrap();
        record.flags.is_xref = true;
        record.flags.is_xref_overlay = true;
        record.xref_path = "other.dwg".into();
        let path = verify_overlay_xref_readback(&doc, "FileNotFound", "empty drawing.dwg", handle)
            .unwrap_err();
        assert_eq!(path.code(), crate::CadErrorCode::RuntimeError);
        let path_text =
            "XREF overlay path mismatch on readback (expected 'empty drawing.dwg', got 'other.dwg')";
        assert_eq!(path.message(), path_text);

        let insert =
            verify_overlay_xref_readback(&doc, "FileNotFound", "other.dwg", handle).unwrap_err();
        assert_eq!(insert.code(), crate::CadErrorCode::RuntimeError);
        assert_eq!(
            insert.message(),
            format!("XREF overlay Insert entity missing on readback at handle {handle}")
        );

        let wrong_insert = doc
            .add_entity(crate::expander::insert_entity(
                acadrust::entities::Insert::new("OTHER", Vector3::ZERO),
            ))
            .unwrap();
        let block = verify_overlay_xref_readback(&doc, "FileNotFound", "other.dwg", wrong_insert)
            .unwrap_err();
        assert_eq!(block.code(), crate::CadErrorCode::RuntimeError);
        assert_eq!(
            block.message(),
            "XREF overlay Insert block mismatch on readback (expected 'FileNotFound', got 'OTHER')"
        );

        for err in [missing, flags, path, insert, block] {
            assert_publish_refusals(err);
        }
    }

    #[test]
    fn annotate_load_errors_keep_the_typed_loader_error() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("out.dxf");
        let out = out.to_str().unwrap();
        for (name, code) in [
            ("notes.txt", crate::CadErrorCode::UnsupportedFormat),
            ("bad_magic.dwg", crate::CadErrorCode::ParseError),
        ] {
            let src = dir.path().join(name);
            fs::write(&src, b"not a drawing\n").unwrap();
            let src = src.to_str().unwrap();
            let expected = crate::doc_loader::load_cad_doc_cached_typed(src)
                .err()
                .expect("load must fail");
            assert_eq!(expected.code(), code, "{name}");
            for overlay in [false, true] {
                let opts = AnnotateReviewOpts {
                    overlay,
                    ..Default::default()
                };
                let err = annotate_review_dxf_typed(src, out, &[], &opts).unwrap_err();
                assert_eq!(err.code(), expected.code(), "{name} overlay={overlay}");
                assert_eq!(err.message(), expected.message(), "{name} overlay={overlay}");
            }
        }
    }

    /// A `--layer` name `audit --spec` would flag is refused before anything is
    /// written, with and without overlay (#1730).
    #[test]
    fn annotate_refuses_review_layer_names_the_spec_audit_rejects() {
        let invalid = crate::CadErrorCode::InvalidArgs;
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("base.dxf");
        let mut base = CadDocument::new();
        let line = Line::from_coords(0.0, 0.0, 0.0, 100.0, 0.0, 0.0);
        base.add_entity(EntityType::Line(line)).unwrap();
        DxfWriter::new(&base).write_to_file(&src).unwrap();
        let src = src.to_str().unwrap();
        let notes = [ReviewAnnotation {
            x: 50.0,
            y: 10.0,
            message: "check".to_string(),
            radius: None,
            severity: None,
        }];
        let too_long = "L".repeat(260);
        for bad in ["REV/2027", "REV,NOTES", "A=B", "A:B", "A*", "A?", too_long.as_str()] {
            assert!(!crate::drawing::valid_name(bad), "{bad}");
            let mut doc = CadDocument::new();
            let err = ensure_review_layer(&mut doc, Some(bad)).unwrap_err();
            assert_eq!(err.code(), invalid, "{bad}");
            assert!(!doc.layers.contains(bad), "{bad}");
            for overlay in [false, true] {
                let out = dir.path().join(format!("out_{overlay}.dxf"));
                let out_s = out.to_str().unwrap();
                let opts = AnnotateReviewOpts {
                    layer_name: Some(bad),
                    overlay,
                    ..Default::default()
                };
                let err = annotate_review_dxf_typed(src, out_s, &notes, &opts).unwrap_err();
                assert_eq!(err.code(), invalid, "{bad} overlay={overlay}");
                assert!(err.message().contains("invalid review layer name"), "{err}");
                assert!(!out.exists(), "{bad} overlay={overlay}");
            }
        }
        for good in ["REV-2027", "墙 REV", "Owner's notes"] {
            let mut doc = CadDocument::new();
            assert_eq!(ensure_review_layer(&mut doc, Some(good)).unwrap(), good);
            assert!(doc.layers.contains(good), "{good}");
        }
    }

    /// The LAYER findings `audit --spec` reports on the written drawing for `layer`.
    fn review_layer_spec_findings(out: &Path, layer: &str) -> Vec<String> {
        let reread = DxfReader::from_file(out).unwrap().read().unwrap();
        crate::writeback::spec_audit::audit_dxf_spec(&reread)
            .findings
            .into_iter()
            .filter(|f| f.section == "LAYER" && f.code.starts_with("symbol_name_"))
            .filter(|f| f.message.contains(layer))
            .map(|f| f.code.to_string())
            .collect()
    }

    /// A legacy (R14) source keeps legacy symbol names, so a `--layer` name only the legacy
    /// rule flags is refused, unless the drawing as written takes extended names: an overlay
    /// is written as AC1032, and a non-ASCII addition moves the write to AC1027 (#1730).
    #[test]
    fn annotate_checks_review_layer_names_against_the_written_drawings_rule() {
        let invalid = crate::CadErrorCode::InvalidArgs;
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("r14.dxf");
        let mut base = CadDocument::with_version(DxfVersion::AC1014);
        let line = Line::from_coords(0.0, 0.0, 0.0, 100.0, 0.0, 0.0);
        base.add_entity(EntityType::Line(line)).unwrap();
        DxfWriter::new(&base).write_to_file(&src).unwrap();
        let src = src.to_str().unwrap();
        let source = DxfReader::from_file(src).unwrap().read().unwrap();
        assert!(NameRule::for_doc(&source).is_legacy());
        let run = |layer: &str, message: &str, overlay: bool| {
            let out = dir.path().join(format!("out_{overlay}.dxf"));
            let _ = fs::remove_file(&out);
            let notes = [ReviewAnnotation {
                x: 50.0,
                y: 10.0,
                message: message.to_string(),
                radius: None,
                severity: None,
            }];
            let opts = AnnotateReviewOpts {
                layer_name: Some(layer),
                overlay,
                ..Default::default()
            };
            (annotate_review_dxf_typed(src, out.to_str().unwrap(), &notes, &opts), out)
        };
        let legacy_too_long = "L".repeat(32);
        for bad in ["REV 2027", "Owner's notes", "REV.1", legacy_too_long.as_str()] {
            assert_eq!(NameRule::EXTENDED.violation(bad), None, "{bad}");
            let (res, out) = run(bad, "check", false);
            let err = res.unwrap_err();
            assert_eq!(err.code(), invalid, "{bad}");
            assert!(err.message().contains("invalid review layer name"), "{err}");
            assert!(err.message().contains("legacy symbol names"), "{err}");
            assert!(!out.exists(), "{bad}");
            let (res, out) = run(bad, "check", true);
            assert_eq!(res.unwrap().layer, bad);
            assert!(review_layer_spec_findings(&out, bad).is_empty(), "{bad} overlay");
        }
        let legacy_max = "L".repeat(31);
        for good in ["AI_REVIEW_NOTES", "REV-2027", "$PLAN_01", legacy_max.as_str()] {
            let (res, out) = run(good, "check", false);
            assert_eq!(res.unwrap().layer, good);
            assert!(review_layer_spec_findings(&out, good).is_empty(), "{good}");
        }
        for (layer, message) in [("REV 2027", "墙体 check"), ("墙 REV", "check")] {
            let (res, out) = run(layer, message, false);
            let outcome = res.unwrap();
            assert_eq!(outcome.layer, layer);
            let reread = DxfReader::from_file(&out).unwrap().read().unwrap();
            assert!(!NameRule::for_doc(&reread).is_legacy(), "{layer}");
            assert!(review_layer_spec_findings(&out, layer).is_empty(), "{layer}");
        }
    }

    #[test]
    fn review_readback_errors_keep_their_text_and_lossy_codes() {
        let mut expected = CadDocument::new();
        let layer = ensure_review_layer(&mut expected, None).unwrap();
        let mut line = Line::from_coords(0.0, 0.0, 0.0, 10.0, 0.0, 0.0);
        line.common.layer = layer.clone();
        let handle = expected.add_entity(EntityType::Line(line)).unwrap();
        let verify = |reread: &CadDocument, layout: &str| {
            verify_review_entities(&expected, reread, &[handle], &layer, layout)
        };
        verify(&expected, "Model").unwrap();

        let no_layer = CadDocument::new();
        let mut no_entity = CadDocument::new();
        ensure_review_layer(&mut no_entity, None).unwrap();
        let mut changed = expected.clone();
        changed.get_entity_mut(handle).unwrap().common_mut().layer = "0".into();
        for (reread, layout, text) in [
            (&expected, "NoSuch", "Annotated layout missing on readback".to_string()),
            (&no_layer, "Model", "Review layer missing on readback".to_string()),
            (&no_entity, "Model", "Review entity missing on readback".to_string()),
            (&changed, "Model", format!("Review entity readback mismatch at handle {handle}")),
        ] {
            let err = verify(reread, layout).unwrap_err();
            assert_eq!(err.code(), crate::CadErrorCode::RuntimeError);
            assert_eq!(err.message(), text);
            assert_publish_refusals(err);
        }
    }

    /// A readback failure refuses a strict or DWG publication and keeps its text.
    fn assert_publish_refusals(err: crate::CadError) {
        let text = err.message().to_owned();
        let strict = map_annotate_publish_error(err.clone(), true, false, false);
        assert_eq!(strict, crate::CadError::lossy_write_refused(text.clone()));
        let dwg = map_annotate_publish_error(err.clone(), false, true, false);
        assert_eq!(dwg, crate::CadError::lossy_dwg_write_refused(text));
        assert_eq!(map_annotate_publish_error(err.clone(), false, false, false), err);
    }
}
