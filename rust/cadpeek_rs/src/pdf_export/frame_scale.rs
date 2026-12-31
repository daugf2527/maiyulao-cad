//! A printed 1:N describes the original sheet, before fitting a crop to PDF.
use super::{PdfViewport, PreparedLayout, RichPrimitive, RichSceneIR};
use crate::frame_viewports::FrameView;
use crate::scale_consensus::{resolve_pdf_paper_scale_on_sheet, PdfScaleText};
use acadrust::CadDocument;

#[cfg(test)]
mod tests;

#[derive(Clone, Copy)]
pub(super) struct ViewMeasure {
    pub bounds: [f64; 4],
    pub mm_per_pt: f64,
}

#[derive(Default)]
pub(super) enum FrameScale {
    #[default]
    NoViewport,
    Calibrated(f64),
    Mixed(Vec<ViewMeasure>),
    Ambiguous,
}

pub(super) fn resolve(
    doc: &CadDocument,
    layout: &PreparedLayout<'_>,
    page: PdfViewport,
    frame: [f64; 4],
    ir: &RichSceneIR,
) -> FrameScale {
    let rotation = if page.do_rot {
        (page.cos_a, page.sin_a)
    } else {
        (1., 0.)
    };
    let mut views = Vec::new();
    for &vp in &layout.ps_viewports {
        let view = FrameView::new(doc, vp, rotation);
        let Some(bounds) = view.clipped_bounds(frame) else {
            continue;
        };
        if !view.planar() {
            return FrameScale::Ambiguous;
        }
        views.push((bounds, vp.view_height / vp.height));
    }
    let Some(&(_, ratio)) = views.first() else {
        return FrameScale::NoViewport;
    };
    if views
        .iter()
        .any(|&(_, r)| cad_kernel::round_sig12(r) != cad_kernel::round_sig12(ratio))
    {
        return mixed_measures(doc, page, views);
    }
    let mm_per_unit = crate::scene_ir::resolve_drawing_units(doc)
        .to_mm
        .or_else(|| unitless_witness(doc, layout, page, ir, ratio));
    let Some(mm) = mm_per_unit else {
        return FrameScale::Ambiguous;
    };
    let mm_per_pt = mm * ratio / page.scale;
    if crate::pdf_ingest::valid_import_scale(mm_per_pt / crate::pdf_ingest::PT_TO_MM) {
        FrameScale::Calibrated(mm_per_pt)
    } else {
        FrameScale::Ambiguous
    }
}

/// Preserve independent ISO /Measure dictionaries without assigning a
/// page-wide scale. A title-block label cannot supply units for several views.
fn mixed_measures(doc: &CadDocument, page: PdfViewport, views: Vec<([f64; 4], f64)>) -> FrameScale {
    let Some(mm) = crate::scene_ir::resolve_drawing_units(doc).to_mm else {
        return FrameScale::Ambiguous;
    };
    // PDF /BBox is expressed in default user space, origin at the lower left.
    // FrameView already rotated the paper polygon before intersecting it.
    let x = |v: f64| (page.pad + (v - page.xmin) * page.scale).clamp(0., f64::from(page.width_pt));
    let y = |v: f64| (page.pad + (v - page.ymin) * page.scale).clamp(0., f64::from(page.height_pt));
    let mut details = Vec::with_capacity(views.len());
    for ([l, b, r, t], ratio) in views {
        let mm_per_pt = mm * ratio / page.scale;
        let bounds = [x(l), y(b), x(r), y(t)];
        if !crate::pdf_ingest::valid_import_scale(mm_per_pt / crate::pdf_ingest::PT_TO_MM)
            || !bounds.iter().all(|n| n.is_finite())
            || bounds[0] >= bounds[2]
            || bounds[1] >= bounds[3]
        {
            return FrameScale::Ambiguous;
        }
        details.push(ViewMeasure { bounds, mm_per_pt });
    }
    FrameScale::Mixed(details)
}

/// For unitless files require independent, agreeing paper text and viewport scale.
/// Neither a viewport ratio nor a metric drawing convention establishes millimetres.
fn unitless_witness(
    doc: &CadDocument,
    layout: &PreparedLayout<'_>,
    page: PdfViewport,
    ir: &RichSceneIR,
    ratio: f64,
) -> Option<f64> {
    if doc.header.insertion_units != 0 {
        return None;
    }
    let mm = crate::scene_ir::resolve_space_units(doc, &layout.raw_layout).to_mm?;
    let texts: Vec<_> = ir
        .primitives
        .iter()
        .filter_map(|p| {
            let RichPrimitive::PositionedText(t) = p else {
                return None;
            };
            if !t.is_label || t.clip_id.is_some() {
                return None;
            }
            let [x, y] = t.anchor_world;
            let (px, py) = page.world_to_pt_f64(x, y);
            if !(0.0..=f64::from(page.width_pt)).contains(&px)
                || !(0.0..=f64::from(page.height_pt)).contains(&py)
            {
                return None;
            }
            Some(PdfScaleText {
                text: &t.text,
                cx_mm: x * mm,
                cy_mm: y * mm,
                height_mm: t.height_world * mm,
            })
        })
        .collect();
    // The labels sit on the original sheet, so `1:100 @ A1 / 1:200 @ A3` is chosen by the
    // layout's paper, never by the PDF page this frame was fitted to (always A3 here).
    let sheet = layout_sheet_mm(doc, &layout.raw_layout);
    let witness = resolve_pdf_paper_scale_on_sheet(&texts, sheet);
    crate::cad_trace!("pdf.frame_scale", "paper_mm" => mm, "viewport_ratio" => ratio,
        "sheet_mm" => sheet, "witness" => witness.source, "printed_ratio" => witness.ratio);
    (witness.source == "printed_scale"
        && crate::pdf_ingest::viewport_scales_agree(witness.ratio?, ratio))
    .then_some(mm)
}

/// Paper size of `raw_layout` in millimetres (DXF 44/45 are millimetres whatever the plot paper
/// units), or `None` when the layout records no usable paper.
fn layout_sheet_mm(doc: &CadDocument, raw_layout: &str) -> Option<(f64, f64)> {
    let l = crate::scene_ir::layout_for_plot(doc, raw_layout)?;
    [l.paper_width, l.paper_height]
        .iter()
        .all(|n| n.is_finite() && *n > 0.0)
        .then_some((l.paper_width, l.paper_height))
}
