//! Drawing Health Score & Non-Destructive AI Review Annotator (`health` / `annotate`).
//!
//! Pure-Rust, zero-new-dependency engineering hygiene evaluator and non-destructive
//! DXF revision-cloud annotator powered by `acadrust` (`DxfWriter` / `DxfReader`).

use crate::render::compute_robust_bbox_for_doc;
use crate::topology::{audit_impl, AuditOutcome};
use crate::{inspect_impl, load_cad_doc, InspectOutput};
use acadrust::{
    CadDocument, Color, DxfWriter, EntityType, Layer, Line, LwPolyline, Text, Vector2, Vector3,
};
use serde::{Deserialize, Serialize};
use std::f64::consts::TAU;
use std::fs;
use std::path::Path;

// ===========================================================================
// 1. DRAWING HEALTH SCORE (`compute_health_rs`)
// ===========================================================================

#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
pub struct HealthFinding {
    pub code: String,
    pub severity: String,
    pub deduction: i32,
    pub count: usize,
    pub message: String,
    pub recommendation: String,
}

#[derive(Serialize, Clone, Debug)]
pub struct DrawingHealthReport {
    pub ok: bool,
    pub file: String,
    pub layout: String,
    pub score: i32,
    pub grade: String,
    pub visible_entities: usize,
    pub text_count: usize,
    pub table_count: usize,
    pub needs_oda_fallback: bool,
    pub findings: Vec<HealthFinding>,
    pub summary: String,
}

fn score_to_grade(score: i32) -> &'static str {
    match score {
        90..=100 => "A",
        80..=89 => "B",
        70..=79 => "C",
        60..=69 => "D",
        _ => "F",
    }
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
}

fn evaluate_health_inputs(inputs: &HealthInputs<'_>) -> DrawingHealthReport {
    let mut score: i32 = 100;
    let mut findings: Vec<HealthFinding> = Vec::new();

    if inputs.visible_entities == 0 {
        score = 0;
        findings.push(HealthFinding {
            code: "UNBOUND_EMPTY_DRAWING".to_string(),
            severity: "critical".to_string(),
            deduction: 100,
            count: 0,
            message: "Active layout contains 0 visible entities.".to_string(),
            recommendation: "Inspect another layout (e.g. PaperSpace/Model) or verify the source CAD file is not empty/all-frozen.".to_string(),
        });
    } else {
        if inputs.overridden_dim_count > 0 {
            let ded = ((inputs.overridden_dim_count as i32) * 4).min(20);
            score -= ded;
            findings.push(HealthFinding {
                code: "OVERRIDDEN_DIMENSIONS".to_string(),
                severity: if inputs.overridden_dim_count >= 3 {
                    "critical"
                } else {
                    "warning"
                }
                .to_string(),
                deduction: ded,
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
            let ded = ((cnt as i32) * 10).min(25);
            score -= ded;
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
                deduction: ded,
                count: cnt,
                message: format!("{cnt} external reference(s) could not be resolved ({sample})."),
                recommendation: "Bind missing XREFs or place referenced DWG/DXF files beside the host drawing.".to_string(),
            });
        }

        if inputs.missing_image_count > 0 {
            let ded = ((inputs.missing_image_count as i32) * 5).min(15);
            score -= ded;
            findings.push(HealthFinding {
                code: "MISSING_EXTERNAL_IMAGES".to_string(),
                severity: "warning".to_string(),
                deduction: ded,
                count: inputs.missing_image_count,
                message: format!(
                    "{} raster IMAGE / UNDERLAY reference(s) detected (external asset dependency).",
                    inputs.missing_image_count
                ),
                recommendation: "Embed or bundle referenced raster images / PDF underlays, or verify visually in AutoCAD.".to_string(),
            });
        }

        if inputs.needs_oda_fallback {
            score -= 15;
            let reason = inputs.oda_fallback_reason.unwrap_or("3D/proprietary entities");
            findings.push(HealthFinding {
                code: "PROPRIETARY_OR_3D_FALLBACK".to_string(),
                severity: "warning".to_string(),
                deduction: 15,
                count: 1,
                message: format!("Drawing relies on proprietary/3D geometry ({reason}); ODA/AutoCAD verification recommended."),
                recommendation: "Verify geometry with ODA File Converter or AutoCAD if full 3D ACIS/custom-object fidelity is required.".to_string(),
            });
        }

        if !inputs.has_title_block && inputs.text_count >= 20 {
            score -= 8;
            findings.push(HealthFinding {
                code: "MISSING_TITLE_BLOCK".to_string(),
                severity: "warning".to_string(),
                deduction: 8,
                count: 1,
                message: format!(
                    "No standard title block detected despite {} text annotations.",
                    inputs.text_count
                ),
                recommendation: "Verify sheet border/title block attributes or check if drawing uses a non-standard title block.".to_string(),
            });
        }

        if inputs.design_notes_empty && inputs.text_count >= 20 {
            score -= 3;
            findings.push(HealthFinding {
                code: "MISSING_DESIGN_NOTES".to_string(),
                severity: "info".to_string(),
                deduction: 3,
                count: 1,
                message: format!(
                    "No structured design-notes block identified among {} text annotations.",
                    inputs.text_count
                ),
                recommendation: "Include numbered general/design notes (`设计说明`) for engineering clarity.".to_string(),
            });
        }

        if inputs.visible_entities >= 50
            && inputs.layer_zero_count * 100 > inputs.visible_entities * 75
        {
            score -= 8;
            let pct = (inputs.layer_zero_count as f64) * 100.0 / (inputs.visible_entities as f64);
            findings.push(HealthFinding {
                code: "HEAVY_LAYER_ZERO".to_string(),
                severity: "warning".to_string(),
                deduction: 8,
                count: inputs.layer_zero_count,
                message: format!(
                    "{pct:.1}% of visible entities ({}/{}) are placed on layer \"0\".",
                    inputs.layer_zero_count, inputs.visible_entities
                ),
                recommendation: "Segregate walls, axes, dimensions, and annotations onto discipline-specific CAD layers.".to_string(),
            });
        }

        if !inputs.has_bbox {
            findings.push(HealthFinding {
                code: "UNBOUND_ENTITY_EXTENTS".to_string(),
                severity: "info".to_string(),
                deduction: 0,
                count: inputs.visible_entities,
                message: "Visible entities yielded no finite 2D bounding box.".to_string(),
                recommendation: "Check for degenerate/zero-extent entities or entities placed far from origin.".to_string(),
            });
        }
    }

    score = score.clamp(0, 100);
    let grade = score_to_grade(score).to_string();
    let summary = if findings.is_empty() {
        format!("Score {score}/100 (Grade {grade}): no engineering hygiene issues detected.")
    } else {
        let codes = findings
            .iter()
            .map(|f| f.code.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        format!(
            "Score {score}/100 (Grade {grade}): {} finding(s) [{codes}]",
            findings.len()
        )
    };

    DrawingHealthReport {
        ok: true,
        file: inputs.file.to_string(),
        layout: inputs.layout.to_string(),
        score,
        grade,
        visible_entities: inputs.visible_entities,
        text_count: inputs.text_count,
        table_count: inputs.table_count,
        needs_oda_fallback: inputs.needs_oda_fallback,
        findings,
        summary,
    }
}

fn evaluate_health_from_inspect(
    file: &str,
    inspect: &InspectOutput,
    audit: Option<&AuditOutcome>,
) -> DrawingHealthReport {
    let missing_xref_names: Vec<&str> = inspect
        .xref_status
        .iter()
        .filter(|x| !x.found)
        .map(|x| x.block_name.as_str())
        .collect();
    let missing_image_count = inspect.warning_counts.get("IMAGE").copied().unwrap_or(0)
        + inspect.warning_counts.get("UNDERLAY").copied().unwrap_or(0);
    let layer_zero_count = inspect.layers_counts.get("0").copied().unwrap_or(0);
    let overridden_dim_count = audit.map(|a| a.dim_anomalies.len()).unwrap_or(0);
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
        missing_image_count,
        layer_zero_count,
    };
    evaluate_health_inputs(&inputs)
}

/// Evaluate CAD drawing engineering hygiene and compute a 0..=100 health score & A..F grade.
pub fn compute_health_rs(
    path_str: &str,
    layout_arg: &str,
    auto_rotate: bool,
) -> Result<DrawingHealthReport, String> {
    let inspect = inspect_impl(path_str, layout_arg, auto_rotate)?;
    let audit = if inspect.visible_entities > 0 {
        audit_impl(path_str, layout_arg, auto_rotate).ok()
    } else {
        None
    };
    Ok(evaluate_health_from_inspect(
        path_str,
        &inspect,
        audit.as_ref(),
    ))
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
}

fn same_target_path(input: &Path, output: &Path) -> bool {
    if input == output {
        return true;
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

fn add_revcloud_callout(
    doc: &mut CadDocument,
    layer: &str,
    text_style: &str,
    bbox: (f64, f64, f64, f64),
    note: &ReviewAnnotation,
) -> Result<(), String> {
    if !note.x.is_finite() || !note.y.is_finite() {
        return Err("ReviewAnnotation coordinates must be finite numbers".to_string());
    }
    let (r, text_h, _span) = resolve_callout_scale(bbox, note.radius);
    let color = severity_color(note.severity.as_deref());

    // 8-arc scalloped revision cloud (CCW vertices with positive bulge = 0.45 => outward arcs)
    let mut cloud = LwPolyline::new();
    cloud.common.layer = layer.to_string();
    cloud.common.color = color;
    cloud.close();
    const REVCLOUD_VERTS: usize = 8;
    const REVCLOUD_BULGE: f64 = 0.45;
    for k in 0..REVCLOUD_VERTS {
        let theta = (k as f64) * (TAU / (REVCLOUD_VERTS as f64));
        let vx = note.x + r * theta.cos();
        let vy = note.y + r * theta.sin();
        cloud.add_point_with_bulge(Vector2::new(vx, vy), REVCLOUD_BULGE);
    }
    doc.add_entity(EntityType::LwPolyline(cloud))
        .map_err(|e| format!("Failed to add revision cloud entity: {e}"))?;

    // Leader line from cloud perimeter toward callout text anchor (proportionally scaled)
    let tip_x = note.x + r * 1.3;
    let tip_y = note.y + r * 0.9;
    let dir_len = (1.3_f64).hypot(0.9);
    let edge_x = note.x + r * (1.3 / dir_len);
    let edge_y = note.y + r * (0.9 / dir_len);
    let mut leader = Line::from_coords(edge_x, edge_y, 0.0, tip_x, tip_y, 0.0);
    leader.common.layer = layer.to_string();
    leader.common.color = color;
    doc.add_entity(EntityType::Line(leader))
        .map_err(|e| format!("Failed to add leader line entity: {e}"))?;

    let msg_line = sanitize_dxf_single_line(&note.message);
    let mut label = Text::with_value(msg_line, Vector3::new(tip_x, tip_y, 0.0)).with_height(text_h);
    label.common.layer = layer.to_string();
    label.common.color = color;
    label.style = text_style.to_string();
    doc.add_entity(EntityType::Text(label))
        .map_err(|e| format!("Failed to add review note text entity: {e}"))?;

    Ok(())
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

fn stagger_overlapping_notes(notes: &mut [ReviewAnnotation], bbox: (f64, f64, f64, f64)) {
    let mut placed: Vec<(f64, f64, f64, f64)> = Vec::with_capacity(notes.len());
    for note in notes.iter_mut() {
        if !note.x.is_finite() || !note.y.is_finite() {
            continue;
        }
        let (r, text_h, span) = resolve_callout_scale(bbox, note.radius);
        let step_y = (r * 2.6).max(text_h * 3.0);
        let mut nx = note.x;
        let mut ny = note.y;
        for _ in 0..100 {
            let collides = placed.iter().any(|&(px, py, pr, pth)| {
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
        note.x = nx;
        note.y = ny;
        placed.push((nx, ny, r, text_h));
    }
}

/// Non-destructively clone `input_path`, draw AI revision-cloud callouts on a dedicated layer,
/// and write an ASCII DXF to `out_dxf_path` (strictly refusing to overwrite `input_path`).
pub fn annotate_review_dxf_rs(
    input_path: &str,
    out_dxf_path: &str,
    notes: &[ReviewAnnotation],
    include_audit_anomalies: bool,
    layer_name: Option<&str>,
) -> Result<AnnotateReviewOutcome, String> {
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

    let (mut doc, _probe) = load_cad_doc(in_p)?;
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

    let robust_bbox = compute_robust_bbox_for_doc(&doc, in_p, "auto", false)?;
    let span = (robust_bbox.2 - robust_bbox.0)
        .abs()
        .max((robust_bbox.3 - robust_bbox.1).abs())
        .max(1e-6);
    let fallback_x = robust_bbox.0 + span * 0.04;
    let fallback_y = robust_bbox.3 - span * 0.04;

    let mut all_notes: Vec<ReviewAnnotation> = notes.to_vec();
    let mut audit_anomalies_added = 0usize;
    if include_audit_anomalies {
        if let Ok(audit) = audit_impl(input_path, "auto", false) {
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
                let (ax, ay) = if coord_near_bbox(anom.x, anom.y, robust_bbox, span) {
                    (anom.x, anom.y)
                } else {
                    (fallback_x, fallback_y)
                };
                all_notes.push(ReviewAnnotation {
                    x: ax,
                    y: ay,
                    message: format!(
                        "[AI-AUDIT] Dim override: '{}' (CAD {:.2}, {})",
                        anom.shown, anom.measured_cad, anom.kind
                    ),
                    radius: None,
                    severity: Some(sev.to_string()),
                });
                audit_anomalies_added += 1;
            }
            if total_anom > MAX_AUDIT_CALLOUTS {
                let remaining = total_anom - emit_count;
                all_notes.push(ReviewAnnotation {
                    x: fallback_x,
                    y: fallback_y,
                    message: format!(
                        "[AI-AUDIT] +{remaining} more dim override(s) (see `audit --json`)"
                    ),
                    radius: None,
                    severity: Some("warning".to_string()),
                });
                audit_anomalies_added += 1;
            }
        }
    }

    stagger_overlapping_notes(&mut all_notes, robust_bbox);
    let text_style = pick_text_style(&doc);
    for note in &all_notes {
        add_revcloud_callout(&mut doc, &target_layer, &text_style, robust_bbox, note)?;
    }

    if let Some(parent) = out_p.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("Failed to create output directory: {e}"))?;
        }
    }
    DxfWriter::new(&doc)
        .write_to_file(out_p)
        .map_err(|e| format!("Failed to write annotated DXF '{}': {e}", out_p.display()))?;

    Ok(AnnotateReviewOutcome {
        ok: true,
        input_path: input_path.to_string(),
        out_dxf_path: out_dxf_path.to_string(),
        layer: target_layer,
        annotations_added: all_notes.len(),
        audit_anomalies_added,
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
    fn test_health_grade_boundaries_and_clamping() {
        assert_eq!(score_to_grade(100), "A");
        assert_eq!(score_to_grade(90), "A");
        assert_eq!(score_to_grade(89), "B");
        assert_eq!(score_to_grade(80), "B");
        assert_eq!(score_to_grade(79), "C");
        assert_eq!(score_to_grade(70), "C");
        assert_eq!(score_to_grade(69), "D");
        assert_eq!(score_to_grade(60), "D");
        assert_eq!(score_to_grade(59), "F");
        assert_eq!(score_to_grade(0), "F");

        // Maximum deductions across all rules should clamp cleanly at 0 and grade F.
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
            overridden_dim_count: 10, // cap -20
            missing_xref_names: vec!["X1", "X2", "X3", "X4"], // cap -25
            missing_image_count: 5,   // cap -15
            layer_zero_count: 190,    // -8
        };
        let rep = evaluate_health_inputs(&worst);
        // 100 - 20 - 25 - 15 - 15 - 8 - 3 - 8 = 6
        assert_eq!(rep.score, 6);
        assert_eq!(rep.grade, "F");
        assert_eq!(rep.findings.len(), 7);
    }

    #[test]
    fn test_health_deductions_caps_and_clean() {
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
            overridden_dim_count: 2,          // -8
            missing_xref_names: vec!["BASE"], // -10
            missing_image_count: 1,           // -5
            layer_zero_count: 40,             // ignored because visible_entities < 50
        };
        let rep = evaluate_health_inputs(&partial);
        assert_eq!(rep.score, 77);
        assert_eq!(rep.grade, "C");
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

        // 1. Empty drawing => score 0, Grade F, UNBOUND_EMPTY_DRAWING
        let empty_doc = CadDocument::new();
        DxfWriter::new(&empty_doc).write_to_file(&empty_p).unwrap();
        let rep_empty = compute_health_rs(empty_p.to_str().unwrap(), "auto", false).unwrap();
        assert_eq!(rep_empty.score, 0);
        assert_eq!(rep_empty.grade, "F");
        assert!(rep_empty
            .findings
            .iter()
            .any(|f| f.code == "UNBOUND_EMPTY_DRAWING" && f.severity == "critical"));

        // 2. Clean drawing on named layer => score 100, Grade A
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
        assert_eq!(rep_clean.score, 100);
        assert_eq!(rep_clean.grade, "A");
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
        // 100 - 8 (MISSING_TITLE_BLOCK) - 3 (MISSING_DESIGN_NOTES) - 8 (HEAVY_LAYER_ZERO) = 81 (Grade B)
        assert_eq!(rep_messy.score, 81);
        assert_eq!(rep_messy.grade, "B");
        assert!(rep_messy
            .findings
            .iter()
            .any(|f| f.code == "HEAVY_LAYER_ZERO"));
        assert!(rep_messy
            .findings
            .iter()
            .any(|f| f.code == "MISSING_TITLE_BLOCK"));
        assert!(rep_messy
            .findings
            .iter()
            .any(|f| f.code == "MISSING_DESIGN_NOTES"));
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
        for e in reloaded.entities() {
            if e.common().layer == "AI_REVIEW_NOTES" {
                if let EntityType::Text(t) = e {
                    ys.push(t.insertion_point.y);
                    text_h = t.height;
                }
            }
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
}
