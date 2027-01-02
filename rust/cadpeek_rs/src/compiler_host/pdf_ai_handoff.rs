//! Structured AI handoff task generator for the four physical limits of deterministic
//! `PDF -> DWG` geometry recovery:
//! - L1: Semantic block names for `PDF_BLK_{n}` and 1-off (`k = 1`) singleton symbol islands.
//! - L2: Viewport-clipped open boundary geometry and uncalibrated multi-scale sheets.
//! - L3: Outlined / stroked SHX & CJK glyph clusters lacking `/ToUnicode` or `3 Tr` text.
//! - L4: Pure scanned raster (`RASTER_ONLY`) and hybrid scanned underlay (`HYBRID_RASTER`) sheets.

use std::collections::BTreeMap;

use serde_json::{json, Value};

use crate::cad_recover::{PdfRecoverReport, StrokedTextRoi};

pub(super) struct PdfHandoffCtx<'a> {
    pub out_path: &'a str,
    pub scale_source: &'a str,
    pub is_raster_only: bool,
    pub has_raster_underlay: bool,
    pub raster_images: usize,
    pub raster_coverage_ratio: f64,
    pub image_sidecar_dir: Option<&'a str>,
    pub recover_report: Option<&'a PdfRecoverReport>,
    pub stroked_text_rois: &'a [StrokedTextRoi],
}

/// The `cad.render` call a task suggests for its crop. `max_px` sizes a raster or `.svg` crop
/// only: a `.pdf` render refuses it (#1736), so the template says which outputs it is for.
fn crop_render_call(path: &str, crop_bbox: [f64; 4]) -> Value {
    json!({
        "path": path,
        "opts": { "bbox": crop_bbox, "max_px": 800 },
        "note": "max_px is for a .png, .jpg or .svg crop; drop it to render a .pdf"
    })
}

fn push_block_tasks(
    report: &PdfRecoverReport,
    out_path: &str,
    tasks: &mut Vec<Value>,
) {
    for blk in &report.recovered_blocks {
        tasks.push(json!({
            "id": format!("rename_block:{}", blk.name),
            "limit": "L1_semantic_block_name",
            "kind": "rename_block",
            "block_name": blk.name,
            "insert_count": blk.insert_count,
            "entity_count": blk.entity_count,
            "layer": blk.layer,
            "sample_insert_handle": blk.sample_insert_handle,
            "bbox": blk.sample_bbox,
            "crop_bbox": blk.crop_bbox,
            "render_call": crop_render_call(out_path, blk.crop_bbox),
            "writeback_call": format!("tx.renameBlock({:?}, \"<SemanticBlockName>\")", blk.name),
        }));
    }
    for (idx, sym) in report.singleton_symbols.iter().enumerate() {
        tasks.push(json!({
            "id": format!("blockify_singleton:{}", idx + 1),
            "limit": "L1_singleton_symbol",
            "kind": "blockify_singleton",
            "entity_count": sym.entity_count,
            "layer": sym.layer,
            "handles": sym.handles,
            "centroid": sym.centroid,
            "bbox": sym.bbox,
            "crop_bbox": sym.crop_bbox,
            "render_call": crop_render_call(out_path, sym.crop_bbox),
            "writeback_call": format!(
                "tx.blockify(\"<SymbolName>\", task.handles, {{ base_point: [{:.3}, {:.3}] }})",
                sym.centroid[0], sym.centroid[1]
            ),
        }));
    }
}

fn push_clipped_and_scale_tasks(
    ctx: &PdfHandoffCtx<'_>,
    tasks: &mut Vec<Value>,
) {
    if let Some(report) = ctx.recover_report {
        for roi in &report.clipped_border_rois {
            tasks.push(json!({
                "id": format!("complete_clipped:{}", roi.edge),
                "limit": "L2_clipped_or_parametric",
                "kind": "complete_clipped_geometry",
                "edge": roi.edge,
                "total_handles": roi.total_handles,
                "handles": roi.handles,
                "handles_truncated": roi.handles_truncated,
                "bbox": roi.bbox,
                "crop_bbox": roi.crop_bbox,
                "render_call": crop_render_call(ctx.out_path, roi.crop_bbox),
                "writeback_call": "tx.extend(handle, boundary) / tx.line(x1, y1, x2, y2) / tx.alignedDim(p1, p2, { of: target })",
            }));
        }
    }
    if ctx.scale_source == "multi_scale_pdf_uncalibrated" {
        tasks.push(json!({
            "id": "resolve_multi_scale",
            "limit": "L2_clipped_or_parametric",
            "kind": "resolve_multi_scale",
            "scale_source": ctx.scale_source,
            "writeback_call": "Inspect each viewport/detail scale and call cad.importPdf(pdf, out, { scale: <ratio> }) or rebuild parametric views via new cad.Sketch() / tx.alignedDim(...)",
        }));
    }
}

fn push_stroked_text_tasks(
    rois: &[StrokedTextRoi],
    out_path: &str,
    tasks: &mut Vec<Value>,
) {
    for (idx, roi) in rois.iter().enumerate() {
        let insert_at = [roi.bbox[0], roi.bbox[1]];
        let writeback_call = if roi.handles_truncated {
            "Region exceeds 512 strokes; inspect crop_bbox with VLM and batch-query handles via doc.rawEntities({ bbox: task.bbox })".to_owned()
        } else {
            format!(
                "tx.replaceStrokesWithText(task.handles, {:.3}, {:.3}, \"<OCR_TEXT>\", {{ height: {:.3}, layer: {:?} }})",
                insert_at[0], insert_at[1], roi.estimated_height, roi.layer
            )
        };
        tasks.push(json!({
            "id": format!("ocr_stroked_text:{}", idx + 1),
            "limit": "L3_stroked_text_ocr",
            "kind": "ocr_stroked_text",
            "stroke_count": roi.stroke_count,
            "handles": roi.handles,
            "handles_truncated": roi.handles_truncated,
            "layer": roi.layer,
            "estimated_height": roi.estimated_height,
            "insert_at": insert_at,
            "bbox": roi.bbox,
            "crop_bbox": roi.crop_bbox,
            "render_call": crop_render_call(out_path, roi.crop_bbox),
            "writeback_call": writeback_call,
        }));
    }
}

fn push_raster_task(
    is_raster_only: bool,
    raster_images: usize,
    raster_coverage_ratio: f64,
    image_sidecar_dir: Option<&str>,
    tasks: &mut Vec<Value>,
) {
    tasks.push(json!({
        "id": "trace_raster_underlay",
        "limit": "L4_raster_underlay",
        "kind": "trace_raster_underlay",
        "is_raster_only": is_raster_only,
        "raster_images": raster_images,
        "raster_coverage_ratio": raster_coverage_ratio,
        "image_sidecar_dir": image_sidecar_dir,
        "writeback_call": "Inspect the raster PDF / sidecar image with a VLM, then draw clean vectors via new cad.Drawing({ units: \"mm\" }) or doc.beginEdit()",
    }));
}

fn wrap_envelope(tasks: Vec<Value>) -> Value {
    let mut summary: BTreeMap<String, usize> = BTreeMap::new();
    for t in &tasks {
        if let Some(kind) = t.get("kind").and_then(Value::as_str) {
            *summary.entry(kind.to_owned()).or_insert(0) += 1;
        }
    }
    json!({
        "needs_ai": !tasks.is_empty(),
        "task_count": tasks.len(),
        "summary": summary,
        "tasks": tasks,
    })
}

pub(super) fn build_pdf_ai_handoff(ctx: &PdfHandoffCtx<'_>) -> Value {
    let mut tasks = Vec::new();
    if let Some(report) = ctx.recover_report {
        push_block_tasks(report, ctx.out_path, &mut tasks);
    }
    push_clipped_and_scale_tasks(ctx, &mut tasks);
    push_stroked_text_tasks(ctx.stroked_text_rois, ctx.out_path, &mut tasks);
    if ctx.is_raster_only || ctx.has_raster_underlay {
        push_raster_task(
            ctx.is_raster_only,
            ctx.raster_images,
            ctx.raster_coverage_ratio,
            ctx.image_sidecar_dir,
            &mut tasks,
        );
    }
    wrap_envelope(tasks)
}

pub(super) fn build_raster_only_ai_handoff(
    is_raster_only: bool,
    raster_images: usize,
    raster_coverage_ratio: f64,
) -> Value {
    let mut tasks = Vec::new();
    push_raster_task(
        is_raster_only,
        raster_images,
        raster_coverage_ratio,
        None,
        &mut tasks,
    );
    wrap_envelope(tasks)
}
