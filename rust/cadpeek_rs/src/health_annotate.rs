//! Drawing Engineering Hygiene & Non-Destructive AI Review Annotator (`health` / `annotate`).
//!
//! Pure-Rust, zero-new-dependency objective hygiene reporter and non-destructive
//! DWG/DXF revision-cloud annotator powered by `acadrust`.

use crate::fidelity_ext::resolve_external_image_path;
use crate::render::{compute_robust_bbox_for_doc, load_cached_doc};
use crate::topology::{audit_doc, AuditOutcome};
use crate::{
    build_layer_states, detect_ucs_deg, entity_is_visible, inspect_impl,
    resolve_active_layout, InspectOutput,
};
use acadrust::entities::ExtendedEntityData;
use acadrust::objects::ObjectType;
use acadrust::{
    CadDocument, Color, DwgWriter, DxfVersion, DxfWriter, EntityType, Layer, Line, LwPolyline,
    Text, Vector2, Vector3,
};
use serde::{Deserialize, Serialize};
use std::f64::consts::TAU;
use std::fs;
use std::path::Path;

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
    #[serde(default)]
    pub missing_shx_fonts: Vec<String>,
    #[serde(default)]
    pub advisories: Vec<String>,
}

struct HealthInputs<'a> {
    file: &'a str,
    layout: &'a str,
    visible_entities: usize,
    text_count: usize,
    table_count: usize,
    has_bbox: bool,
    has_title_block: bool,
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

        if !inputs.has_title_block && inputs.text_count >= 20 {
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
        missing_shx_fonts: inputs.missing_shx_fonts.clone(),
        advisories,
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
    unexploded_proxy_count: usize,
    missing_shx_fonts: Vec<String>,
}

fn collect_doc_hygiene_counts(
    doc: &CadDocument,
    host_path: &Path,
    layout_arg: &str,
) -> DocHygieneCounts {
    let layer_states = build_layer_states(doc);
    let ents: Vec<&EntityType> = match resolve_active_layout(doc, layout_arg, &layer_states) {
        Ok((_name, _h, list, _summaries)) => list,
        Err(_) => doc.entities().collect(),
    };

    let decode_ctx = crate::decode_ctx::DocDecodeCtx::from_doc(doc, Some(host_path));
    let mut missing_image_count = 0usize;
    let mut zero_length_count = 0usize;
    let mut unexploded_proxy_count = 0usize;

    for e in ents {
        if !entity_is_visible(e, &layer_states) {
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
                if !resolve_external_asset_exists(&raw, host_path) {
                    missing_image_count += 1;
                }
            }
            EntityType::Underlay(ul) => {
                let raw = doc
                    .objects
                    .get(&ul.definition_handle)
                    .and_then(|o| match o {
                        ObjectType::UnderlayDefinition(def) => Some(def.file_path.trim().to_string()),
                        _ => None,
                    })
                    .unwrap_or_default();
                if !resolve_external_asset_exists(&raw, host_path) {
                    missing_image_count += 1;
                }
            }
            EntityType::Line(ln) => {
                if (ln.end.x - ln.start.x)
                    .hypot(ln.end.y - ln.start.y)
                    .hypot(ln.end.z - ln.start.z)
                    < 1e-6
                {
                    zero_length_count += 1;
                }
            }
            EntityType::Circle(c) => {
                if c.radius.abs() < 1e-6 {
                    zero_length_count += 1;
                }
            }
            EntityType::Arc(a) => {
                if a.radius.abs() < 1e-6 {
                    zero_length_count += 1;
                }
            }
            EntityType::LwPolyline(lp) => {
                if lp.vertices.len() < 2 {
                    zero_length_count += 1;
                }
            }
            EntityType::Polyline2D(p2) => {
                if p2.vertices.len() < 2 {
                    zero_length_count += 1;
                }
            }
            EntityType::Unknown(_) => {
                let has_gfx = crate::fidelity_ext::extract_proxy_fallback_with_ctx(e, &decode_ctx)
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
                        crate::fidelity_ext::extract_proxy_fallback_with_ctx(e, &decode_ctx)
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

    let shx_reg = crate::shx_font::ShxFontRegistry::for_doc_dir(host_path.parent());
    let missing_shx_fonts =
        crate::shx_font::find_missing_shx_fonts_with_registry(doc, &shx_reg);
    DocHygieneCounts {
        missing_image_count,
        zero_length_count,
        unexploded_proxy_count,
        missing_shx_fonts,
    }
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
        design_notes_empty: inspect.design_notes.is_empty(),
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
    }
    report
}

/// Evaluate objective CAD drawing engineering hygiene findings without subjective scoring.
pub fn compute_health_rs(
    path_str: &str,
    layout_arg: &str,
    auto_rotate: bool,
) -> Result<DrawingHealthReport, String> {
    compute_health_filtered_rs(path_str, layout_arg, auto_rotate, None, &[])
}

pub fn compute_health_filtered_rs(
    path_str: &str,
    layout_arg: &str,
    auto_rotate: bool,
    bbox_filter: Option<[f64; 4]>,
    layers: &[String],
) -> Result<DrawingHealthReport, String> {
    let inspect = inspect_impl(path_str, layout_arg, auto_rotate)?;
    let p = Path::new(path_str);
    let (doc, _probe, _) = load_cached_doc(p)?;
    let audit = if inspect.visible_entities > 0 {
        crate::topology::audit_doc_filtered_with_source(
            &doc,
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
    let hygiene = collect_doc_hygiene_counts(&doc, Path::new(path_str), layout_arg);
    if bbox_filter.is_none() && layers.is_empty() {
        return Ok(evaluate_health_from_inspect(
            path_str,
            &inspect,
            audit.as_ref(),
            &hygiene,
            layers,
        ));
    }

    // Apply spatial/layer filter counts via shared NormalizedScene so `audit` embedded `health` reflects filters.
    let scene = crate::scene_ir::load_or_build_scene_with_rotate(path_str, layout_arg, auto_rotate)?;
    let layer_set: std::collections::HashSet<String> = layers
        .iter()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect();
    let nb = bbox_filter.map(|[x0, y0, x1, y1]| [x0.min(x1), y0.min(y1), x0.max(x1), y0.max(y1)]);
    let mut vis_filtered = 0usize;
    let mut text_filtered = 0usize;
    let mut layer_zero_filtered = 0usize;
    let mut zero_len_filtered = 0usize;
    for ent in &scene.entities {
        if !layer_set.is_empty() && !layer_set.contains(&ent.layer.to_ascii_lowercase()) {
            continue;
        }
        if let Some(b) = nb {
            if ent.bbox[2] < b[0] || ent.bbox[0] > b[2] || ent.bbox[3] < b[1] || ent.bbox[1] > b[3] {
                continue;
            }
        }
        vis_filtered += 1;
        if ent.text.as_deref().is_some_and(|t| !t.trim().is_empty()) {
            text_filtered += 1;
        }
        if ent.layer == "0" {
            layer_zero_filtered += 1;
        }
        if matches!(ent.etype.as_str(), "LINE" | "ARC" | "CIRCLE" | "LWPOLYLINE" | "POLYLINE")
            && ent.length <= 1e-6
        {
            zero_len_filtered += 1;
        }
    }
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
        design_notes_empty: text_filtered == 0 && inspect.design_notes.is_empty(),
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
    if let Some(a) = audit {
        if a.drawing_regime == "schematic_or_diagram" {
            report.advisories.push("drawing_regime:schematic_or_diagram".to_string());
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
    pub write_warnings: Vec<String>,
    #[serde(default)]
    pub degraded: bool,
    #[serde(default)]
    pub degraded_reasons: Vec<String>,
}

fn same_target_path(input: &Path, output: &Path) -> bool {
    if input == output {
        return true;
    }
    #[cfg(unix)]
    if let (Ok(a), Ok(b)) = (input.metadata(), output.metadata()) {
        use std::os::unix::fs::MetadataExt;
        if a.dev() == b.dev() && a.ino() == b.ino() {
            return true;
        }
    }
    let Ok(in_canon) = input.canonicalize() else {
        return false;
    };
    if let Ok(out_canon) = output.canonicalize() {
        return in_canon == out_canon;
    }
    if let (Some(parent), Some(name)) = (output.parent(), output.file_name()) {
        let parent_dir = if parent.as_os_str().is_empty() {
            Path::new(".")
        } else {
            parent
        };
        if let Ok(parent_canon) = parent_dir.canonicalize() {
            return parent_canon.join(name) == in_canon;
        }
    }
    false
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
    if doc.text_styles.contains("Standard") {
        "Standard".to_string()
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
) -> Result<acadrust::Handle, String> {
    if raw_layout.eq_ignore_ascii_case("Model") {
        doc.add_entity(entity)
            .map_err(|e| format!("Failed adding entity to ModelSpace: {e}"))
    } else {
        doc.add_entity_to_layout(entity, raw_layout)
            .map_err(|e| format!("Failed adding entity to layout '{raw_layout}': {e}"))
    }
}

fn add_revcloud_callout(
    doc: &mut CadDocument,
    raw_layout: &str,
    layer: &str,
    text_style: &str,
    bbox: (f64, f64, f64, f64),
    note: &CalloutPlacement,
) -> Result<[acadrust::Handle; 3], String> {
    if !note.cloud_x.is_finite()
        || !note.cloud_y.is_finite()
        || !note.text_x.is_finite()
        || !note.text_y.is_finite()
    {
        return Err("ReviewAnnotation coordinates must be finite numbers".to_string());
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
    let cloud_h = add_entity_in_target_layout(doc, EntityType::LwPolyline(cloud), raw_layout)?;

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
    let label_h = add_entity_in_target_layout(doc, EntityType::Text(label), raw_layout)?;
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

/// Non-destructively clone `input_path`, draw AI revision-cloud callouts on a dedicated layer,
/// and write an ASCII DXF to `out_dxf_path` (strictly refusing to overwrite `input_path`).
///
/// Convenience wrapper using `layout = "auto"` and `auto_rotate = true`.
/// Strip custom/architecture/unknown entities and objects that `acadrust::DwgWriter`
/// cannot encode for `doc.version` (e.g., `DATATABLE`, plugin dictionaries, or raw records
/// from an older DWG version after upgrading to `AC1027`), and purge their dangling handle
/// references from parent `Dictionary` objects and `BlockRecord` entity lists.
/// Non-destructively inspect which entities/objects in `doc` cannot be encoded cleanly
/// by `acadrust::DwgWriter` at `target_ver` without being stripped.
fn inspect_dwg_write_losses(
    doc: &CadDocument,
    target_ver: DxfVersion,
) -> (Vec<(acadrust::Handle, String)>, Vec<(acadrust::Handle, String)>) {
    use acadrust::entities::ExtendedEntityData;
    use acadrust::objects::{BlockPropertiesTableValue, DynamicBlockData, ObjectType};

    let ver = target_ver;
    let mut bad_entities: Vec<(acadrust::Handle, String)> = Vec::new();
    for e in doc.entities() {
        let h = e.common().handle;
        let bad_reason: Option<String> = match e {
            EntityType::Unknown(u) => {
                if u.raw_dwg_data.is_none()
                    || u.dwg_source_version.is_some_and(|v| v != ver)
                    || ver == DxfVersion::AC1009
                {
                    Some(format!("custom entity {} (handle {:X})", u.dxf_name, h.value()))
                } else {
                    None
                }
            }
            EntityType::Extended(ext) => match &ext.data {
                ExtendedEntityData::Arch(d) => {
                    if d.raw_dwg_data.is_none()
                        || d.dwg_source_version.is_some_and(|v| v != ver)
                        || ver == DxfVersion::AC1009
                    {
                        Some(format!("Arch entity {} (handle {:X})", d.dxf_name, h.value()))
                    } else {
                        None
                    }
                }
                ExtendedEntityData::Format(d) => {
                    if d.raw_dwg_data.is_none()
                        || d.raw_dwg_version.is_some_and(|v| v != ver)
                        || ver == DxfVersion::AC1009
                    {
                        Some(format!("SPDS format entity (handle {:X})", h.value()))
                    } else {
                        None
                    }
                }
                _ => None,
            },
            _ => None,
        };
        if let Some(r) = bad_reason {
            bad_entities.push((h, r));
        }
    }

    let mut bad_objects: Vec<(acadrust::Handle, String)> = Vec::new();
    for (h, obj) in crate::iter_object_entries_deterministic(doc) {
        let bad_reason: Option<String> = match obj {
            ObjectType::Unknown {
                type_name,
                raw_dwg_data,
                raw_dwg_version,
                ..
            } => {
                if raw_dwg_data.is_none()
                    || raw_dwg_version.is_some_and(|v| v != ver)
                    || ver == DxfVersion::AC1009
                {
                    Some(format!("custom object {} (handle {:X})", type_name, h.value()))
                } else {
                    None
                }
            }
            ObjectType::Arch(a) => {
                if a.raw_dwg_data.is_none()
                    || a.raw_dwg_version.is_some_and(|v| v != ver)
                    || ver == DxfVersion::AC1009
                {
                    Some(format!("Arch object {} (handle {:X})", a.dxf_name, h.value()))
                } else {
                    None
                }
            }
            ObjectType::DynamicBlock(val) => {
                if let DynamicBlockData::PropertiesTable(tbl) = &val.data {
                    let supported = tbl.fields.iter().all(|field| {
                        matches!(
                            (field.code, &field.value),
                            (90..=99, BlockPropertiesTableValue::Integer(_))
                                | (170..=179, BlockPropertiesTableValue::Integer(_))
                                | (290..=299, BlockPropertiesTableValue::Boolean(_))
                                | (140..=149, BlockPropertiesTableValue::Real(_))
                                | (300..=309, BlockPropertiesTableValue::Text(_))
                                | (340..=349, BlockPropertiesTableValue::Handle(_))
                        )
                    });
                    if !supported {
                        Some(format!("DynamicBlock PropertiesTable (handle {:X})", h.value()))
                    } else {
                        None
                    }
                } else {
                    None
                }
            }
            _ => None,
        };
        if let Some(r) = bad_reason {
            bad_objects.push((h, r));
        }
    }
    (bad_entities, bad_objects)
}

pub fn sanitize_doc_for_dwg_write(doc: &mut CadDocument) -> (usize, Vec<String>) {
    use acadrust::objects::ObjectType;
    use std::collections::HashSet;

    let ver = doc.version;
    let (bad_entities, bad_objects) = inspect_dwg_write_losses(doc, ver);

    let mut warnings: Vec<String> = Vec::new();
    let total_omitted = bad_entities.len() + bad_objects.len();

    if !bad_entities.is_empty() {
        let doomed: HashSet<acadrust::Handle> = bad_entities.iter().map(|(h, _)| *h).collect();
        for (h, reason) in &bad_entities {
            doc.remove_entity(*h);
            if warnings.len() < 20 {
                warnings.push(format!("Omitted non-encodable {reason} for DWG {ver:?}"));
            }
        }
        for br in doc.block_records.iter_mut() {
            br.entity_handles.retain(|h| !doomed.contains(h));
        }
    }

    if !bad_objects.is_empty() {
        let doomed_objs: HashSet<acadrust::Handle> = bad_objects.iter().map(|(h, _)| *h).collect();
        for (h, reason) in &bad_objects {
            doc.objects.remove(h);
            if warnings.len() < 20 {
                warnings.push(format!("Omitted non-encodable {reason} for DWG {ver:?}"));
            }
        }
        for obj in doc.objects.values_mut() {
            if let ObjectType::Dictionary(dict) = obj {
                dict.entries.retain(|(_, target_h)| !doomed_objs.contains(target_h));
            }
        }
    }

    if total_omitted > 20 {
        warnings.push(format!(
            "... and {} more omitted custom/unknown record(s) for DWG {ver:?}",
            total_omitted - 20
        ));
    }
    (total_omitted, warnings)
}

fn collect_known_handles(doc: &CadDocument) -> std::collections::HashSet<acadrust::Handle> {
    let mut handles = std::collections::HashSet::new();
    for h in doc.objects.keys() {
        if !h.is_null() {
            handles.insert(*h);
        }
    }
    for br in doc.block_records.iter() {
        for h in [br.handle, br.block_entity_handle, br.block_end_handle] {
            if !h.is_null() {
                handles.insert(h);
            }
        }
        for &eh in &br.entity_handles {
            if !eh.is_null() {
                handles.insert(eh);
            }
        }
    }
    for e in doc.entities() {
        let h = e.common().handle;
        if !h.is_null() {
            handles.insert(h);
        }
        if let Some(ins) = cad_kernel::as_insert(e) {
            for attr in &ins.attributes {
                if !attr.common.handle.is_null() {
                    handles.insert(attr.common.handle);
                }
            }
            if let Some(sh) = ins.seqend_handle.filter(|h| !h.is_null()) {
                handles.insert(sh);
            }
        } else {
            match e {
                EntityType::Polyline2D(p) => {
                    for v in &p.vertices {
                        if !v.handle.is_null() {
                            handles.insert(v.handle);
                        }
                    }
                    if let Some(sh) = p.seqend_handle.filter(|h| !h.is_null()) {
                        handles.insert(sh);
                    }
                }
                EntityType::Polyline3D(p) => {
                    for v in &p.vertices {
                        if !v.handle.is_null() {
                            handles.insert(v.handle);
                        }
                    }
                }
                _ => {}
            }
        }
    }
    for r in doc.layers.iter() {
        handles.insert(r.handle);
    }
    for r in doc.line_types.iter() {
        handles.insert(r.handle);
    }
    for r in doc.text_styles.iter() {
        handles.insert(r.handle);
    }
    for r in doc.dim_styles.iter() {
        handles.insert(r.handle);
    }
    for r in doc.app_ids.iter() {
        handles.insert(r.handle);
    }
    for r in doc.views.iter() {
        handles.insert(r.handle);
    }
    for r in doc.vports.iter() {
        handles.insert(r.handle);
    }
    for r in doc.ucss.iter() {
        handles.insert(r.handle);
    }
    for th in [
        doc.layers.handle(),
        doc.line_types.handle(),
        doc.text_styles.handle(),
        doc.dim_styles.handle(),
        doc.app_ids.handle(),
        doc.views.handle(),
        doc.vports.handle(),
        doc.ucss.handle(),
        doc.block_records.handle(),
    ] {
        if !th.is_null() {
            handles.insert(th);
        }
    }
    handles.remove(&acadrust::Handle::NULL);
    handles
}

fn classify_xdata_diff(
    owner_label: &str,
    expected: &acadrust::xdata::ExtendedData,
    actual: &acadrust::xdata::ExtendedData,
    known_handles: &std::collections::HashSet<acadrust::Handle>,
    dangling_zeroed: &mut Vec<String>,
    live_handle_lost: &mut Vec<String>,
    other_xdata: &mut usize,
) {
    use acadrust::xdata::XDataValue;
    for rec in expected.records() {
        let Some(saved) = actual.get_record(&rec.application_name) else {
            *other_xdata += 1;
            continue;
        };
        if saved == rec {
            continue;
        }
        // Layer `AcCmTransparency` raw 0 (default opaque) canonicalizes to `Transparency::OPAQUE`
        // (`0x020000FF`) on write while `Layer::transparency` itself is checked explicitly below.
        if rec.application_name.eq_ignore_ascii_case("AcCmTransparency")
            && rec.values.as_slice() == [XDataValue::Integer32(0)]
            && saved.values.as_slice()
                == [XDataValue::Integer32(acadrust::types::Transparency::OPAQUE.to_dxf_value())]
        {
            continue;
        }
        if saved.values.len() != rec.values.len() {
            *other_xdata += 1;
            continue;
        }
        let mut only_zeroed_handles = true;
        let mut local_dangling: Vec<u64> = Vec::new();
        let mut local_live: Vec<u64> = Vec::new();
        for (a, b) in rec.values.iter().zip(&saved.values) {
            if a == b {
                continue;
            }
            match (a, b) {
                (XDataValue::Handle(h_exp), XDataValue::Handle(h_act))
                    if !h_exp.is_null() && h_act.is_null() =>
                {
                    if known_handles.contains(h_exp) {
                        local_live.push(h_exp.value());
                    } else {
                        local_dangling.push(h_exp.value());
                    }
                }
                _ => {
                    only_zeroed_handles = false;
                    break;
                }
            }
        }
        if only_zeroed_handles && (!local_dangling.is_empty() || !local_live.is_empty()) {
            for h in local_dangling {
                dangling_zeroed.push(format!("{owner_label} {} 0x{h:X}->0", rec.application_name));
            }
            for h in local_live {
                live_handle_lost.push(format!("{owner_label} {} 0x{h:X}->0", rec.application_name));
            }
        } else {
            *other_xdata += 1;
        }
    }
}

/// Compare the document after intentional changes with a fresh, uncached read.
/// Do not use entity counts alone: losing XDATA can leave counts unchanged.
fn writeback_differences(expected: &CadDocument, actual: &CadDocument) -> Vec<String> {
    let mut issues = Vec::new();
    let known_handles = collect_known_handles(expected);
    if expected.version != actual.version {
        issues.push(format!("version({:?}->{:?})", expected.version, actual.version));
    }
    if expected.header.insertion_units != actual.header.insertion_units {
        issues.push("insertion_units".into());
    }
    let layouts = crate::collect_layouts(actual);
    if crate::collect_layouts(expected).iter().any(|(name, _)| {
        !layouts.iter().any(|(out, _)| out.eq_ignore_ascii_case(name))
    }) {
        issues.push("layouts".into());
    }
    let mut layers_missing = 0usize;
    let mut layers_changed = 0usize;
    for l in expected.layers.iter() {
        let Some(saved) = actual.layers.get(&l.name) else {
            layers_missing += 1;
            continue;
        };
        if l.is_frozen() != saved.is_frozen()
            || l.is_off() != saved.is_off()
            || l.is_locked() != saved.is_locked()
            || l.is_plottable != saved.is_plottable
            || l.color != saved.color
            || l.transparency != saved.transparency
        {
            layers_changed += 1;
        }
    }
    if layers_missing > 0 {
        issues.push("layers".into());
    }
    if layers_changed > 0 {
        issues.push(format!("layer_props({layers_changed})"));
    }
    if expected.app_ids.iter().any(|a| !actual.app_ids.contains(&a.name)) {
        issues.push("appids".into());
    }
    if expected.dim_styles.iter().any(|s| !actual.dim_styles.contains(&s.name)) {
        issues.push("dim_styles".into());
    }
    let mut blocks = 0usize;
    let mut xrefs = 0usize;
    for br in expected.block_records.iter() {
        let Some(saved) = actual.block_records.get(&br.name) else {
            blocks += 1;
            continue;
        };
        if br.xref_path != saved.xref_path
            || br.flags.is_xref != saved.flags.is_xref
            || br.flags.is_xref_overlay != saved.flags.is_xref_overlay
        {
            xrefs += 1;
        }
    }
    let mut changed = 0usize;
    let mut dangling_xdata: Vec<String> = Vec::new();
    let mut live_xdata_lost: Vec<String> = Vec::new();
    let mut other_xdata = 0usize;
    let mut dstyle = 0usize;
    for e in expected.entities() {
        let handle = e.common().handle;
        let Some(saved) = actual.get_entity(handle) else {
            changed += 1;
            continue;
        };
        if crate::dxftype_name(e) != crate::dxftype_name(saved)
            || e.common().layer != saved.common().layer
        {
            changed += 1;
        }
        classify_xdata_diff(
            &format!("entity {:X}", handle.value()),
            &e.common().extended_data,
            &saved.common().extended_data,
            &known_handles,
            &mut dangling_xdata,
            &mut live_xdata_lost,
            &mut other_xdata,
        );
        if let (Some(a), Some(b)) = (cad_kernel::as_insert(e), cad_kernel::as_insert(saved)) {
            for attr_a in &a.attributes {
                if attr_a.common.extended_data.is_empty() {
                    continue;
                }
                let matched_b = b
                    .attributes
                    .iter()
                    .find(|x| x.common.handle == attr_a.common.handle);
                if let Some(attr_b) = matched_b {
                    classify_xdata_diff(
                        &format!("attrib {:X}", attr_a.common.handle.value()),
                        &attr_a.common.extended_data,
                        &attr_b.common.extended_data,
                        &known_handles,
                        &mut dangling_xdata,
                        &mut live_xdata_lost,
                        &mut other_xdata,
                    );
                } else {
                    other_xdata += 1;
                }
            }
        }
        if let (EntityType::Dimension(a), EntityType::Dimension(b)) = (e, saved) {
            if a.base().style_name != b.base().style_name
                || crate::dimensions_scale::resolve_dim_style_overrides(expected, a)
                    != crate::dimensions_scale::resolve_dim_style_overrides(actual, b)
            {
                dstyle += 1;
            }
        }
    }
    let actual_known_handles = collect_known_handles(actual);
    let mut obj_xdata_keys: Vec<acadrust::Handle> = expected.object_xdata.keys().copied().collect();
    obj_xdata_keys.sort_by_key(|h| h.value());
    for h in obj_xdata_keys {
        if !actual_known_handles.contains(&h) {
            continue;
        }
        let Some(exp_xd) = expected.object_xdata.get(&h) else {
            continue;
        };
        if exp_xd.is_empty() {
            continue;
        }
        let empty = acadrust::xdata::ExtendedData::default();
        let act_xd = actual.object_xdata.get(&h).unwrap_or(&empty);
        classify_xdata_diff(
            &format!("object {:X}", h.value()),
            exp_xd,
            act_xd,
            &known_handles,
            &mut dangling_xdata,
            &mut live_xdata_lost,
            &mut other_xdata,
        );
    }
    let mut objects_missing = 0usize;
    for (h, obj) in crate::iter_object_entries_deterministic(expected) {
        if expected.is_unwritten_object(obj) {
            continue;
        }
        if !actual.objects.contains_key(&h) {
            objects_missing += 1;
        }
    }
    for (name, count) in [
        ("blocks", blocks),
        ("xrefs", xrefs),
        ("objects", objects_missing),
        ("entities", changed),
        ("xdata", other_xdata),
        ("dstyle", dstyle),
    ] {
        if count > 0 {
            issues.push(format!("{name}({count})"));
        }
    }
    if !live_xdata_lost.is_empty() {
        let sample = live_xdata_lost
            .iter()
            .take(3)
            .cloned()
            .collect::<Vec<_>>()
            .join("; ");
        issues.push(format!(
            "xdata_live_handle_lost({}: {sample})",
            live_xdata_lost.len()
        ));
    }
    if !dangling_xdata.is_empty() {
        let sample = dangling_xdata
            .iter()
            .take(3)
            .cloned()
            .collect::<Vec<_>>()
            .join("; ");
        issues.push(format!(
            "xdata_dangling_handle_zeroed({}: {sample})",
            dangling_xdata.len()
        ));
    }
    issues
}

/// Verify all three generated entities and the layout where they were written.
fn verify_review_entities(
    expected: &CadDocument,
    reread: &CadDocument,
    handles: &[acadrust::Handle],
    layer: &str,
    layout: &str,
) -> Result<(), String> {
    let layouts = crate::collect_layouts(reread);
    let Some((_, record)) = layouts.iter().find(|(name, _)| name.eq_ignore_ascii_case(layout)) else {
        return Err("Annotated layout missing on readback".into());
    };
    if !reread.layers.contains(layer) {
        return Err("Review layer missing on readback".into());
    }
    let close = |a: f64, b: f64| (a - b).abs() <= 64.0 * f64::EPSILON * a.abs().max(b.abs()).max(1.0);
    let near = |a: Vector3, b: Vector3| close(a.x, b.x) && close(a.y, b.y) && close(a.z, b.z);
    for &handle in handles {
        let Some(entity) = reread.get_entity(handle) else {
            return Err("Review entity missing on readback".into());
        };
        let valid = match (expected.get_entity(handle), entity) {
            (Some(EntityType::Text(a)), EntityType::Text(b)) => {
                a.value == b.value && near(a.insertion_point, b.insertion_point) && close(a.height, b.height)
            }
            (Some(EntityType::Line(a)), EntityType::Line(b)) => near(a.start, b.start) && near(a.end, b.end),
            (Some(EntityType::LwPolyline(a)), EntityType::LwPolyline(b)) => {
                a.is_closed == b.is_closed && a.vertices.len() == b.vertices.len()
                    && a.vertices.iter().zip(&b.vertices).all(|(p, q)| {
                        close(p.location.x, q.location.x) && close(p.location.y, q.location.y) && close(p.bulge, q.bulge)
                    })
            }
            _ => false,
        };
        if !valid || entity.common().layer != layer || entity.common().owner_handle != *record {
            return Err(format!("Review entity readback mismatch at handle {handle}"));
        }
    }
    Ok(())
}

/// Centralized publication gate executed BEFORE atomic target replacement (`persist`).
/// Any fidelity degradation (XREF resolution change, metadata loss, omitted records, proxy
/// format substitutions, version upgrade, or DWG diagnostics) uniformly refuses publication
/// when `strict_lossless` is enabled, keeping any pre-existing target untouched.
fn enforce_writeback_publication_gate(
    out_p: &Path,
    strict_lossless: bool,
    is_dwg_out: bool,
    allow_lossy_dwg: bool,
    degraded_reasons: &[String],
    readback_issues: &[String],
) -> Result<(), String> {
    if strict_lossless && (!degraded_reasons.is_empty() || !readback_issues.is_empty()) {
        let mut all_reasons: Vec<String> = degraded_reasons.to_vec();
        if !readback_issues.is_empty() {
            all_reasons.push(format!("readback_diff({})", readback_issues.join(", ")));
        }
        return Err(format!(
            "LOSSY_WRITE_REFUSED: refusing to publish '{}' under --strict-lossless ({}).",
            out_p.display(),
            all_reasons.join("; ")
        ));
    }
    if is_dwg_out && !allow_lossy_dwg && !readback_issues.is_empty() {
        return Err(format!("Readback would lose {}", readback_issues.join(", ")));
    }
    Ok(())
}

fn publish_annotation(
    source: &Path,
    version: crate::cache_version::FileVersion,
    target: &Path,
    is_dwg: bool,
    write: impl FnOnce(&mut std::io::BufWriter<&mut fs::File>) -> Result<(), String>,
    verify: impl FnOnce(&CadDocument) -> Result<(), String>,
) -> Result<(), String> {
    use crate::cache_version::{check_cancelled, FileVersion};
    use std::io::Write;
    let parent = target.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    fs::create_dir_all(parent).map_err(|e| format!("Annotation directory: {e}"))?;
    check_cancelled()?;
    let mut tmp = tempfile::Builder::new().prefix(".cad-review-")
        .suffix(if is_dwg { ".dwg" } else { ".dxf" }).tempfile_in(parent)
        .map_err(|e| format!("Annotation temporary file: {e}"))?;
    {
        let mut writer = std::io::BufWriter::new(tmp.as_file_mut());
        write(&mut writer)?;
        writer.flush().map_err(|e| format!("Annotation flush: {e}"))?;
    }
    check_cancelled()?;
    tmp.as_file().sync_all().map_err(|e| format!("Annotation sync: {e}"))?;
    let path = tmp.into_temp_path();
    {
        let (reread, probe) = crate::load_cad_doc(&path)
            .map_err(|e| format!("Annotation readback failed: {e}"))?;
        if probe.recovered_errors > 0 || probe.skipped_records > 0 || probe.invalid_entities > 0 {
            return Err(format!(
                "Annotation readback failed (recovered={}, skipped={}, invalid={})",
                probe.recovered_errors, probe.skipped_records, probe.invalid_entities
            ));
        }
        verify(&reread)?;
    }
    check_cancelled()?;
    if !version.same_content(FileVersion::read(source, None)?) || same_target_path(source, target) {
        return Err("InputChanged: original drawing changed during annotation".into());
    }
    check_cancelled()?;
    path.persist(target).map_err(|e| format!("Annotation replace failed: {}", e.error))
}

pub fn annotate_review_dxf_rs(
    input_path: &str,
    out_dxf_path: &str,
    notes: &[ReviewAnnotation],
    include_audit_anomalies: bool,
    layer_name: Option<&str>,
) -> Result<AnnotateReviewOutcome, String> {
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
) -> Result<AnnotateReviewOutcome, String> {
    annotate_review_dxf_with_full_opts(
        input_path,
        out_dxf_path,
        notes,
        include_audit_anomalies,
        layer_name,
        layout,
        auto_rotate,
        false,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn annotate_review_dxf_with_full_opts(
    input_path: &str,
    out_dxf_path: &str,
    notes: &[ReviewAnnotation],
    include_audit_anomalies: bool,
    layer_name: Option<&str>,
    layout: &str,
    auto_rotate: bool,
    allow_lossy_dwg: bool,
) -> Result<AnnotateReviewOutcome, String> {
    annotate_review_dxf_with_strict_opts(
        input_path,
        out_dxf_path,
        notes,
        include_audit_anomalies,
        layer_name,
        layout,
        auto_rotate,
        allow_lossy_dwg,
        false,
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
) -> Result<AnnotateReviewOutcome, String> {
    if strict_lossless && allow_lossy_dwg {
        return Err(
            "LOSSY_WRITE_REFUSED: strict_lossless cannot be combined with allow_lossy_dwg"
                .to_string(),
        );
    }
    if out_dxf_path.trim().is_empty() {
        return Err("Output DXF path must not be empty".to_string());
    }
    let in_p = Path::new(input_path);
    let out_p = Path::new(out_dxf_path);
    if same_target_path(in_p, out_p) {
        return Err(
            "Refusing to overwrite original CAD file; specify a distinct output .dxf path"
                .to_string(),
        );
    }

    let is_dwg_out = out_p
        .extension()
        .and_then(|s| s.to_str())
        .map(|s| s.eq_ignore_ascii_case("dwg"))
        .unwrap_or(false);

    let source_version = crate::cache_version::FileVersion::read(in_p, None)?;
    let (doc_arc, probe, _) = load_cached_doc(in_p)?;
    let clone_est = crate::doc_loader::estimate_doc_bytes_for_doc(probe.file_size_bytes, &doc_arc)
        .saturating_mul(2);
    let _annotate_budget =
        crate::memory_budget::reserve("annotate clone & encode", clone_est)?;
    let xref_status = crate::fidelity_ext::collect_xref_status_rs(&doc_arc, in_p);
    let mut doc = (*doc_arc).clone();
    let orig_version = doc.version;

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
    let do_inv_rot = ucs_deg.abs() > 1.0;
    let inv_rad = ucs_deg.to_radians();
    let (inv_cos, inv_sin) = (inv_rad.cos(), inv_rad.sin());

    let target_layer = layer_name
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .unwrap_or("AI_REVIEW_NOTES")
        .to_string();

    if !doc.layers.contains(&target_layer) {
        let layer = Layer::with_color(target_layer.clone(), Color::RED);
        doc.layers
            .add(layer)
            .map_err(|e| format!("Failed to create layer '{target_layer}': {e}"))?;
    }

    let robust_bbox = compute_robust_bbox_for_doc(&doc, in_p, &raw_layout, false)?;
    let span = (robust_bbox.2 - robust_bbox.0)
        .abs()
        .max((robust_bbox.3 - robust_bbox.1).abs())
        .max(1e-6);
    let fallback_x = robust_bbox.0 + span * 0.04;
    let fallback_y = robust_bbox.3 - span * 0.04;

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
    if include_audit_anomalies {
        if let Ok(audit) = audit_doc(&doc, &raw_layout, false) {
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
                let exact = coord_near_bbox(anom.x, anom.y, robust_bbox, span);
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

    stagger_overlapping_callouts(&mut placements, robust_bbox);
    let text_style = pick_text_style(&doc);
    let mut review_handles = Vec::new();
    for p in &placements {
        crate::cache_version::check_cancelled()?;
        review_handles.extend(add_revcloud_callout(
            &mut doc, &raw_layout, &target_layer, &text_style, robust_bbox, p,
        )?);
    }

    let mut degraded_reasons: Vec<String> = Vec::new();
    crate::append_doc_degraded_reasons(&mut degraded_reasons, &probe, &xref_status);

    let has_non_ascii_note = !target_layer.is_ascii()
        || placements.iter().any(|p| !p.message.is_ascii());
    let needs_version_upgrade = doc.version == DxfVersion::Unknown
        || (doc.version < DxfVersion::AC1021 && has_non_ascii_note);

    let (omitted_arch_records, mut write_warnings) = if is_dwg_out {
        let target_ver = if needs_version_upgrade {
            DxfVersion::AC1027
        } else {
            doc.version
        };
        let (bad_ents, bad_objs) = inspect_dwg_write_losses(&doc, target_ver);
        let would_omit = bad_ents.len() + bad_objs.len();
        let mut loss_reasons: Vec<String> = Vec::new();
        if needs_version_upgrade {
            loss_reasons.push(format!(
                "dwg_version_upgrade({orig_version:?}->{target_ver:?})"
            ));
        }
        if would_omit > 0 {
            loss_reasons.push(format!(
                "dwg_omitted_custom_records({would_omit})"
            ));
        }
        if !loss_reasons.is_empty() && (!allow_lossy_dwg || strict_lossless) {
            let code = if strict_lossless {
                "LOSSY_WRITE_REFUSED"
            } else {
                "LOSSY_DWG_WRITE_REFUSED"
            };
            return Err(format!(
                "{code}: writing '{}' as .dwg would be lossy ({}). Write to a .dxf output path instead (recommended) or pass --allow-lossy-dwg to explicitly opt into degraded DWG output.",
                out_p.display(),
                loss_reasons.join(", ")
            ));
        }
        if needs_version_upgrade {
            doc.version = target_ver;
        }
        let (omitted_cnt, warnings) = if would_omit > 0 {
            sanitize_doc_for_dwg_write(&mut doc)
        } else {
            (0, Vec::new())
        };
        if !loss_reasons.is_empty() {
            degraded_reasons.extend(loss_reasons);
        }
        (omitted_cnt, warnings)
    } else {
        if needs_version_upgrade {
            if strict_lossless {
                return Err(format!(
                    "LOSSY_WRITE_REFUSED: writing '{}' as .dxf would require version upgrade ({orig_version:?}->AC1027) for non-ASCII annotations.",
                    out_p.display()
                ));
            }
            doc.version = DxfVersion::AC1027;
        }
        let writer = DxfWriter::new(&doc);
        let omissions = writer.omitted_architecture_records();
        let proxy_subs = writer.proxy_format_substitutions();
        let omitted_count = omissions.len();
        if strict_lossless && (omitted_count > 0 || !proxy_subs.is_empty()) {
            let mut loss_reasons = Vec::new();
            if omitted_count > 0 {
                loss_reasons.push(format!("dxf_omitted_custom_records({omitted_count})"));
            }
            if !proxy_subs.is_empty() {
                loss_reasons.push(format!("dxf_proxy_format_substitutions({})", proxy_subs.len()));
            }
            return Err(format!(
                "LOSSY_WRITE_REFUSED: writing '{}' as .dxf would be lossy ({}).",
                out_p.display(),
                loss_reasons.join(", ")
            ));
        }
        let mut warnings: Vec<String> = omissions
            .iter()
            .take(20)
            .map(|om| format!("Omitted {} (handle {}): {}", om.name, om.handle, om.reason))
            .collect();
        if omitted_count > 20 {
            warnings.push(format!(
                "... and {} more omitted architecture/custom record(s)",
                omitted_count - 20
            ));
        }
        if !proxy_subs.is_empty() {
            degraded_reasons.push(format!("dxf_proxy_format_substitutions({})", proxy_subs.len()));
            warnings.extend(
                proxy_subs
                    .iter()
                    .take(20)
                    .map(|om| format!("Substituted {} (handle {}): {}", om.name, om.handle, om.reason)),
            );
        }
        (omitted_count, warnings)
    };

    if !is_dwg_out && doc.version != orig_version {
        let reason = format!("dxf_version_upgrade({orig_version:?}->{:?})", doc.version);
        degraded_reasons.push(reason.clone());
        write_warnings.push(reason);
    }
    if !is_dwg_out && omitted_arch_records > 0 {
        degraded_reasons.push(format!("dxf_omitted_custom_records({omitted_arch_records})"));
    }
    if is_dwg_out {
        let diagnostics = DwgWriter::write_diagnostics(&doc);
        if !diagnostics.is_empty() {
            degraded_reasons.push(format!("dwg_write_diagnostics({})", diagnostics.len()));
            write_warnings.extend(
                diagnostics
                    .iter()
                    .take(20)
                    .map(|d| format!("{} ({}, {})", d.code, d.table, d.handle)),
            );
        }
    }
    // Pre-write fast gate: avoid staging/writing when strict_lossless already detected pre-write loss
    if strict_lossless && !degraded_reasons.is_empty() {
        return Err(format!(
            "LOSSY_WRITE_REFUSED: refusing to publish '{}' under --strict-lossless ({}).",
            out_p.display(),
            degraded_reasons.join("; ")
        ));
    }
    let target_layout = crate::decode_ctx::DocDecodeCtx::from_doc(&doc, Some(in_p))
        .decode_text(&raw_layout, "");
    publish_annotation(in_p, source_version, out_p, is_dwg_out, |file| {
        if is_dwg_out {
            DwgWriter::write_to_writer(file, &doc).map_err(|e| format!("DWG writer: {e}"))
        } else {
            DxfWriter::new(&doc).write_to_writer(file).map_err(|e| format!("DXF writer: {e}"))
        }
    }, |reread| {
        verify_review_entities(&doc, reread, &review_handles, &target_layer, &raw_layout)?;
        if !xref_status.is_empty() {
            let saved_refs = crate::fidelity_ext::collect_xref_status_rs(reread, out_p);
            let changed_refs = xref_status.iter().filter(|a| {
                !saved_refs.iter().any(|b| {
                    a.block_name == b.block_name && a.resolved_path == b.resolved_path
                        && a.blocked_by_sandbox == b.blocked_by_sandbox
                })
            }).count();
            if changed_refs > 0 {
                degraded_reasons.push(format!("writeback_xref_resolution_changed({changed_refs})"));
            }
        }
        let issues = writeback_differences(&doc, reread);
        if !issues.is_empty() {
            degraded_reasons.push("writeback_metadata_changed".into());
            write_warnings.extend(issues.iter().cloned());
        }
        // Single centralized publication decision BEFORE `persist(out_p)`:
        // any fidelity degradation (XREF resolution change, metadata diff, omissions, proxy
        // substitutions, version upgrade, or DWG diagnostics) blocks strict_lossless uniformly.
        enforce_writeback_publication_gate(
            out_p,
            strict_lossless,
            is_dwg_out,
            allow_lossy_dwg,
            &degraded_reasons,
            &issues,
        )
    }).map_err(|e| {
        if e.starts_with("LOSSY_WRITE_REFUSED:") {
            e
        } else if strict_lossless
            && (e.starts_with("DWG writer")
                || e.starts_with("DXF writer")
                || e.starts_with("Readback")
                || e.starts_with("Review ")
                || e.starts_with("Annotated layout")
                || e.starts_with("Annotation readback"))
        {
            format!("LOSSY_WRITE_REFUSED: {e}")
        } else if is_dwg_out && !allow_lossy_dwg && (e.starts_with("DWG writer")
            || e.starts_with("Readback") || e.starts_with("Review ")
            || e.starts_with("Annotated layout") || e.starts_with("Annotation readback"))
        {
            format!("LOSSY_DWG_WRITE_REFUSED: {e}")
        } else {
            e
        }
    })?;
    Ok(AnnotateReviewOutcome {
        ok: true,
        input_path: input_path.to_string(),
        out_dxf_path: out_dxf_path.to_string(),
        layer: target_layer,
        annotations_added: placements.len(),
        audit_anomalies_added,
        target_layout,
        omitted_arch_records,
        write_warnings,
        degraded: !degraded_reasons.is_empty(),
        degraded_reasons,
    })
}

// ===========================================================================
// 3. UNIT TESTS
// ===========================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use acadrust::DxfReader;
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
    fn test_health_empty_clean_and_heavy_layer_zero_dxf() {
        let empty_p = temp_dxf_path("empty");
        let clean_p = temp_dxf_path("clean");
        let messy_p = temp_dxf_path("messy");
        let _guard = TempGuard(vec![empty_p.clone(), clean_p.clone(), messy_p.clone()]);

        // 1. Empty drawing => status="empty", UNBOUND_EMPTY_DRAWING
        let empty_doc = CadDocument::new();
        DxfWriter::new(&empty_doc).write_to_file(&empty_p).unwrap();
        let rep_empty = compute_health_rs(empty_p.to_str().unwrap(), "auto", false).unwrap();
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
            messy_doc.add_entity(EntityType::Text(txt)).unwrap();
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
            let result = crate::mcp_stdio::with_request(Some(cancel.clone()), || {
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
            annotate_review_dxf_with_full_opts(
                source.to_str().unwrap(), target.to_str().unwrap(), &notes, false,
                None, "Model", false, lossy,
            )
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
        assert!(err1.contains("Refusing to overwrite original CAD file"));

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
        assert!(err2.contains("Refusing to overwrite original CAD file"));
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
            doc.add_entity(EntityType::RasterImage(img)).unwrap();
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
        let _ins_h = doc.add_entity(EntityType::Insert(ins)).unwrap();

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
            err.starts_with("LOSSY_WRITE_REFUSED:") && err.contains("0x54B->0"),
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
                    let res = crate::mcp_stdio::with_request(Some(cancel), || {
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
                    assert!(res.unwrap_err().starts_with("Cancelled"));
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
                    assert!(res.unwrap_err().starts_with("LOSSY_WRITE_REFUSED"));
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
            assert!(err.contains("Refusing to overwrite original CAD file"), "got: {err}");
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
        let err = crate::mcp_stdio::with_request(Some(cancel), || {
            annotate_review_dxf_rs(
                src.to_str().unwrap(),
                dst.to_str().unwrap(),
                &notes,
                false,
                None,
            )
        })
        .unwrap_err();
        assert!(err.contains("Cancelled"), "expected Cancelled error, got: {err}");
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
}
