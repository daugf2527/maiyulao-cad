//! A printed 1:N describes the original sheet, before fitting a crop to PDF.
use super::{ModelUnits, PdfViewport, PreparedLayout, RichPrimitive, RichSceneIR};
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

/// Frame bounds for viewport clipping alongside optional original sheet bounds (absent for
/// user `--bbox` crops, even when a crop happens to match an ISO A paper size).
pub(super) struct FrameRegion {
    pub bounds: [f64; 4],
    pub sheet_frame: Option<[f64; 4]>,
}

struct UnitlessWitnessCtx<'a> {
    doc: &'a CadDocument,
    layout: &'a PreparedLayout<'a>,
    page: PdfViewport,
    sheet_frame: Option<[f64; 4]>,
    ir: &'a RichSceneIR,
    ratio: f64,
}

pub(super) fn resolve(
    doc: &CadDocument,
    model_units: &ModelUnits<'_>,
    layout: &PreparedLayout<'_>,
    page: PdfViewport,
    region: FrameRegion,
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
        let Some(bounds) = view.clipped_bounds(region.bounds) else {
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
        return mixed_measures(model_units.mm(), page, views);
    }
    let witness_ctx = UnitlessWitnessCtx {
        doc,
        layout,
        page,
        sheet_frame: region.sheet_frame,
        ir,
        ratio,
    };
    let mm_per_unit = model_units
        .mm()
        .or_else(|| unitless_witness(&witness_ctx));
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

/// The paper area a page shows, in the (rotated) paper frame its viewports are clipped in: a
/// --plot draws the layout's plot window onto the media, so this, not the drawing bbox, bounds
/// which views the page carries (#1719).
///
/// This is the exact inverse of `PdfViewport::world_to_pt_f64` after its rotation: x runs
/// `pad + (rx - xmin) * scale`, y is flipped, `height_pt - pad - (ry - ymin) * scale`, so each
/// axis is inverted on its own and the two page edges are ordered afterwards, whatever the pad.
pub(super) fn page_paper_bounds(page: PdfViewport) -> [f64; 4] {
    let (w, h) = (f64::from(page.width_pt), f64::from(page.height_pt));
    let x = |pt: f64| page.xmin + (pt - page.pad) / page.scale;
    let y = |pt: f64| page.ymin + (h - page.pad - pt) / page.scale;
    let (x0, x1, y0, y1) = (x(0.), x(w), y(0.), y(h));
    [x0.min(x1), y0.min(y1), x0.max(x1), y0.max(y1)]
}

/// Preserve independent ISO /Measure dictionaries without assigning a
/// page-wide scale. A title-block label cannot supply units for several views.
fn mixed_measures(model_mm: Option<f64>, page: PdfViewport, views: Vec<([f64; 4], f64)>) -> FrameScale {
    let Some(mm) = model_mm else {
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
///
/// Sheet-bound alternatives (`SCALE 1:100 @ A1 / 1:200 @ A3`) pick their ratio by the original
/// unrotated sheet frame in paper millimetres, never by the PDF page or the plot media: a fitted
/// page is A3 whatever the sheet, and a --plot page is the plot media at the layout's plot scale
/// (an A1 sheet plotted half-size onto A3), so the frame is the fitted sheet's bbox, or for a
/// layout plot the paper the page shows (`page_paper_bounds`, 840 x 594 paper mm in that case).
/// User `--bbox` crops and window, limits or extents plots pass `sheet_frame: None`, and rotated
/// frames omit `sheet_mm`, so none of them can accidentally masquerade as an ISO sheet.
fn unitless_witness(ctx: &UnitlessWitnessCtx<'_>) -> Option<f64> {
    if ctx.doc.header.insertion_units != 0 {
        return None;
    }
    let mm = crate::scene_ir::resolve_space_units(ctx.doc, &ctx.layout.raw_layout).to_mm?;
    let texts: Vec<_> = ctx
        .ir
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
            let (px, py) = ctx.page.world_to_pt_f64(x, y);
            if !(0.0..=f64::from(ctx.page.width_pt)).contains(&px)
                || !(0.0..=f64::from(ctx.page.height_pt)).contains(&py)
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
    let sheet_mm = if ctx.page.do_rot {
        None
    } else {
        ctx.sheet_frame
            .map(|f| ((f[2] - f[0]).abs() * mm, (f[3] - f[1]).abs() * mm))
    };
    let witness = resolve_pdf_paper_scale_on_sheet(&texts, sheet_mm);
    crate::cad_trace!("pdf.frame_scale", "paper_mm" => mm, "viewport_ratio" => ctx.ratio,
        "sheet_w_mm" => sheet_mm.map(|s| s.0), "sheet_h_mm" => sheet_mm.map(|s| s.1),
        "witness" => witness.source, "printed_ratio" => witness.ratio);
    (witness.source == "printed_scale"
        && crate::pdf_ingest::viewport_scales_agree(witness.ratio?, ctx.ratio))
    .then_some(mm)
}
