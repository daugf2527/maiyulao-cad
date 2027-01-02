//! Reusable `CadDocument -> CadDocument` geometric & structural recovery passes for vector PDFs
//! and exploded CAD drawings:
//! 1. [`dimensions`]: Exploded dimension grammar reconstruction (`DIMENSION` + `*D{n}` blocks)
//!    and dimension-driven scale consensus with bimodal multi-scale abstention.
//! 2. Collinear fragmented dashed/center-line reconstruction with transverse T-junction guards
//!    and periodic dash-gap rhythm verification.
//! 3. [`blockify`]: Repeated 2D symbol & anchor-OBB subgraph clustering ($E(2)$ isometry pose fit
//!    + 5 MDL/falsification gates) into native `BlockRecord` + `Insert` instances.
//! 4. Spatial clustering (`rstar` + `UnionFind`) of glyph-sized stroked segments into VLM OCR
//!    bounding-box ROIs when `stroked_text_suspected` is true. The strokes of every ROI that reads
//!    as text are shielded from stages 1-3, so they reach the VLM exactly as the PDF drew them.

pub(crate) mod block_attrib;
pub(crate) mod blockify;
pub(crate) mod dimensions;
mod placed_blocks;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::f64::consts::PI;

use crate::drawing::lineage::pdf::Recovery;
use acadrust::entities::Line as CadLine;
use acadrust::tables::{LineType, LineTypeElement};
use acadrust::{CadDocument, Color, EntityType, Handle, LineWeight, Vector3};
use petgraph::unionfind::UnionFind;
use rstar::primitives::{GeomWithData, Rectangle};
use rstar::{RTree, AABB};
use serde::Serialize;

const ANGLE_BIN_RAD: f64 = 0.5 * PI / 180.0;
const TRANSVERSE_MIN_ANGLE_RAD: f64 = 15.0 * PI / 180.0;
const MIN_DASHED_RUN_SEGMENTS: usize = 4;
const MIN_CENTER_RUN_SEGMENTS: usize = 5;
const MAX_RHYTHM_CV: f64 = 0.25;
const MIN_GAP_DASH_RATIO: f64 = 0.05;
const MAX_GAP_DASH_RATIO: f64 = 2.5;
const CENTER_SHORT_LONG_MAX_RATIO: f64 = 0.45;

const GLYPH_STROKE_MIN_PAPER_MM: f64 = 0.05;
const GLYPH_STROKE_MAX_PAPER_MM: f64 = 8.0;
const MIN_ROI_STROKES: usize = 12;
const MAX_STROKED_TEXT_ROIS: usize = 64;
const MAX_INLINE_ROI_HANDLES: usize = 512;
/// An end of a glyph stroke that lies on another stroke within this share of the page's median
/// glyph-stroke span joins the two. Glyph outlines share their path vertices, so the tolerance only
/// absorbs the coordinate rounding of the PDF writer, far below inter-glyph spacing.
const GLYPH_JUNCTION_REL_TOL: f64 = 0.01;
/// A stroke cluster reads as text when at least this share of its strokes is joined to another
/// stroke: letters are connected figures, while dash runs and hatch ticks are disjoint pieces.
const MIN_GLYPH_JOINED_SHARE: f64 = 0.5;
/// Two glyph strokes belong to one text ROI when their boxes are at most this share of the page's
/// median glyph-figure span apart. A figure is a set of strokes that touch (a whole letter), so the
/// span is a character size whether the PDF drew each letter as one path or exploded its curves
/// into dozens of chord LINEs; letter and word spacing of engineering fonts stays below it.
const GLYPH_LINK_GAP_REL: f64 = 0.8;
/// Paper-space floor (mm) of that link distance, for pages whose figures are tiny specks.
const GLYPH_LINK_GAP_MIN_PAPER_MM: f64 = 0.5;

/// Summary returned by [`merge_collinear_dashed_lines`].
#[derive(Debug, Clone, Default, Serialize)]
pub(crate) struct DashedMergeReport {
    pub groups_merged: usize,
    pub segments_removed: usize,
    pub lines_created: usize,
    pub dashed_count: usize,
    pub center_count: usize,
}

/// Unified report returned by [`run_full_pdf_recovery`] (`cad.importPdf(..., { mode: "recover" })`).
/// Preserves all top-level [`DashedMergeReport`] fields for backward compatibility while adding
/// dimension and repeated-block reconstruction counts.
#[derive(Debug, Clone, Default, Serialize)]
pub(crate) struct PdfRecoverReport {
    pub groups_merged: usize,
    pub segments_removed: usize,
    pub lines_created: usize,
    pub dashed_count: usize,
    pub center_count: usize,
    pub shx_texts_recovered: usize,
    pub shx_strokes_removed: usize,
    pub dimensions_recovered: usize,
    pub dimension_primitives_removed: usize,
    pub source_blocks_recovered: usize,
    pub source_inserts_recovered: usize,
    pub source_inserts_skipped: usize,
    pub blocks_recovered: usize,
    pub inserts_recovered: usize,
    pub block_attributes_recovered: usize,
    pub block_primitives_replaced: usize,
    pub recovered_blocks: Vec<blockify::RecoveredBlockSummary>,
    pub recovered_blocks_truncated: bool,
    pub singleton_symbols: Vec<blockify::SingletonSymbolRoi>,
    pub clipped_border_rois: Vec<ClippedBorderRoi>,
    /// Strokes of text-like stroked ROIs that no structural stage was allowed to merge, consume or
    /// blockify (see [`StrokedTextPlan::shield`]).
    pub stroked_text_strokes_shielded: usize,
    /// The page's stroked-text ROIs, taken from the glyph clusters frozen before the structural
    /// stages ([`StrokedTextPlan::rois`]). The caller publishes them as `stroked_text_rois`, so they
    /// are never serialized inside this report.
    #[serde(skip)]
    pub stroked_text_rois: Vec<StrokedTextRoi>,
}

/// Regroup verified placements first. Only ungrouped model entities enter these stages.
/// 1. Reconstruct exploded `DIMENSION` entities before dashed-line merging or block clustering.
/// 2. Merge collinear fragmented `DASHED` / `CENTER` lines and cluster repeated 2D symbols into
///    `BLOCK` + `INSERT` (recovering enclosed varying tags as `ATTDEF` / `ATTRIB`).
/// When the page is suspected of outlined/stroked text, the strokes of every text-like ROI are
/// shielded from all three stages, so they stay untouched for ROI clustering and VLM recognition.
pub(crate) fn run_full_pdf_recovery_for_export(
    outcome: &mut crate::pdf_ingest::PdfExportOutcome,
    recovery: &mut Recovery,
) -> PdfRecoverReport {
    // Protect block members before any operation that can merge unrelated strokes.
    let expected = outcome.placement_paths.values().filter_map(|p| p.first())
        .collect::<std::collections::HashSet<_>>().len();
    let (blocks, inserts) =
        placed_blocks::restore(&mut outcome.doc, &outcome.placement_paths, recovery);
    crate::cad_trace!("cad_recover.stage", "stage" => "placements",
        "expected" => expected, "blocks" => blocks, "inserts" => inserts);
    // Clustered after the verified placements moved into their blocks, so it covers exactly the
    // loose strokes the structural stages below are about to see. The same clusters both shield the
    // text strokes and become the reported ROIs once the stages have run.
    let plan = outcome
        .stroked_text_suspected
        .then(|| StrokedTextPlan::new(&outcome.doc, outcome.scale_ratio.unwrap_or(1.0)));
    let shield = plan.as_ref().map(StrokedTextPlan::shield).unwrap_or_default();
    crate::cad_trace!("cad_recover.stage", "stage" => "stroked_text_shield",
        "strokes" => shield.len());
    let mut report = run_structural_recovery(&mut outcome.doc, recovery, expected == 0, &shield);
    report.stroked_text_strokes_shielded = shield.len();
    report.stroked_text_rois = plan.map(|p| p.rois(&outcome.doc)).unwrap_or_default();
    report.source_blocks_recovered = blocks;
    report.source_inserts_recovered = inserts;
    report.source_inserts_skipped = expected.saturating_sub(inserts);
    report.blocks_recovered += blocks;
    report.inserts_recovered += inserts;
    report
}

/// `shield` holds handles no stage may read, merge, consume or replace.
fn run_structural_recovery(
    doc: &mut CadDocument,
    recovery: &mut Recovery,
    infer_blocks: bool,
    shield: &HashSet<Handle>,
) -> PdfRecoverReport {
    let t_dim = std::time::Instant::now();
    let dim_rep = dimensions::recover_exploded_dimensions(doc, recovery, shield);
    crate::cad_trace!(
        "cad_recover.stage",
        "stage" => "dimensions",
        "ms" => t_dim.elapsed().as_millis() as u64,
        "recovered" => dim_rep.dimensions_recovered
    );
    let t_dash = std::time::Instant::now();
    let dash_rep = merge_collinear_dashed_lines(doc, recovery, shield);
    crate::cad_trace!(
        "cad_recover.stage",
        "stage" => "dashed",
        "ms" => t_dash.elapsed().as_millis() as u64,
        "merged" => dash_rep.groups_merged
    );
    let t_blk = std::time::Instant::now();
    let blk_rep = if infer_blocks {
        blockify::recover_repeated_blocks(doc, recovery, shield)
    } else {
        blockify::BlockifyReport::default()
    };
    crate::cad_trace!(
        "cad_recover.stage",
        "stage" => "blockify",
        "ms" => t_blk.elapsed().as_millis() as u64,
        "blocks" => blk_rep.blocks_recovered,
        "inserts" => blk_rep.inserts_recovered
    );
    let t_clip = std::time::Instant::now();
    let clipped_border_rois = detect_clipped_border_rois(doc);
    crate::cad_trace!(
        "cad_recover.stage",
        "stage" => "clipped_border",
        "ms" => t_clip.elapsed().as_millis() as u64,
        "rois" => clipped_border_rois.len()
    );
    PdfRecoverReport {
        groups_merged: dash_rep.groups_merged,
        segments_removed: dash_rep.segments_removed,
        lines_created: dash_rep.lines_created,
        dashed_count: dash_rep.dashed_count,
        center_count: dash_rep.center_count,
        shx_texts_recovered: 0,
        shx_strokes_removed: 0,
        dimensions_recovered: dim_rep.dimensions_recovered,
        dimension_primitives_removed: dim_rep.primitives_removed,
        blocks_recovered: blk_rep.blocks_recovered,
        inserts_recovered: blk_rep.inserts_recovered,
        block_attributes_recovered: blk_rep.attributes_recovered,
        block_primitives_replaced: blk_rep.primitives_replaced,
        recovered_blocks: blk_rep.recovered_blocks,
        recovered_blocks_truncated: blk_rep.recovered_blocks_truncated,
        singleton_symbols: blk_rep.singleton_symbols,
        clipped_border_rois,
        ..Default::default()
    }
}

/// Open geometry terminating flush on an outer sheet/clip boundary.
#[derive(Debug, Clone, Serialize)]
pub(crate) struct ClippedBorderRoi {
    pub edge: String,
    pub total_handles: usize,
    pub handles: Vec<String>,
    pub handles_truncated: bool,
    pub bbox: [f64; 4],
    pub crop_bbox: [f64; 4],
}

/// Clustered bounding box of suspected outlined/stroked text for VLM crop-and-OCR handoff.
#[derive(Debug, Clone, Serialize)]
pub(crate) struct StrokedTextRoi {
    pub bbox: [f64; 4],
    pub crop_bbox: [f64; 4],
    pub stroke_count: usize,
    pub handles: Vec<String>,
    pub handles_truncated: bool,
    pub estimated_height: f64,
    pub layer: String,
}

#[derive(Clone)]
struct LineSeg {
    handle: Handle,
    p0: [f64; 2],
    p1: [f64; 2],
    len: f64,
    theta: f64,
    layer: String,
    color: Color,
    line_weight: LineWeight,
    is_mergeable: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum ColorKey {
    ByLayer,
    ByBlock,
    None,
    Index(u8),
    Rgb(u8, u8, u8),
}

pub(super) fn color_key(c: &Color) -> ColorKey {
    match *c {
        Color::ByLayer => ColorKey::ByLayer,
        Color::ByBlock => ColorKey::ByBlock,
        Color::None => ColorKey::None,
        Color::Index(idx) => ColorKey::Index(idx),
        Color::Rgb { r, g, b } => ColorKey::Rgb(r, g, b),
    }
}

fn is_continuous_linetype(lt: &str) -> bool {
    let trimmed = lt.trim();
    trimmed.is_empty()
        || trimmed.eq_ignore_ascii_case("bylayer")
        || trimmed.eq_ignore_ascii_case("byblock")
        || trimmed.eq_ignore_ascii_case("continuous")
}

fn collect_model_lines(doc: &CadDocument) -> Vec<LineSeg> {
    let mut out = Vec::new();
    for e in doc.model_space_entities() {
        let EntityType::Line(l) = e else {
            continue;
        };
        if l.start.z.abs() > 1e-6 || l.end.z.abs() > 1e-6 {
            continue;
        }
        let dx = l.end.x - l.start.x;
        let dy = l.end.y - l.start.y;
        let len = dx.hypot(dy);
        if !len.is_finite() || len <= 1e-6 {
            continue;
        }
        let mut theta = dy.atan2(dx).rem_euclid(PI);
        if (PI - theta) < ANGLE_BIN_RAD * 0.5 {
            theta = 0.0;
        }
        out.push(LineSeg {
            handle: l.common.handle,
            p0: [l.start.x, l.start.y],
            p1: [l.end.x, l.end.y],
            len,
            theta,
            layer: l.common.layer.clone(),
            color: l.common.color,
            line_weight: l.common.line_weight,
            is_mergeable: is_continuous_linetype(&l.common.linetype),
        });
    }
    out
}

pub(super) fn median_sorted(values: &mut [f64]) -> f64 {
    if values.is_empty() {
        return 1.0;
    }
    values.sort_by(f64::total_cmp);
    values[values.len() / 2]
}

fn mean_cv(values: &[f64]) -> Option<(f64, f64)> {
    if values.is_empty() {
        return None;
    }
    let n = values.len() as f64;
    let mean = values.iter().sum::<f64>() / n;
    if !mean.is_finite() || mean <= 1e-12 {
        return None;
    }
    let var = values.iter().map(|v| (v - mean) * (v - mean)).sum::<f64>() / n;
    Some((mean, var.sqrt() / mean))
}

pub(super) fn angle_diff_pi(a: f64, b: f64) -> f64 {
    let d = (a - b).abs().rem_euclid(PI);
    d.min(PI - d)
}

fn seg_rect(a: [f64; 2], b: [f64; 2], pad: f64) -> Rectangle<[f64; 2]> {
    Rectangle::from_corners(
        [a[0].min(b[0]) - pad, a[1].min(b[1]) - pad],
        [a[0].max(b[0]) + pad, a[1].max(b[1]) + pad],
    )
}

fn seg_bbox(a: [f64; 2], b: [f64; 2], pad: f64) -> AABB<[f64; 2]> {
    AABB::from_corners(
        [a[0].min(b[0]) - pad, a[1].min(b[1]) - pad],
        [a[0].max(b[0]) + pad, a[1].max(b[1]) + pad],
    )
}

fn orient(a: [f64; 2], b: [f64; 2], c: [f64; 2]) -> f64 {
    (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0])
}

fn segments_intersect_extended(
    a0: [f64; 2],
    a1: [f64; 2],
    b0: [f64; 2],
    b1: [f64; 2],
    tol: f64,
) -> bool {
    let cross_ab = (a1[0] - a0[0]) * (b1[1] - b0[1]) - (a1[1] - a0[1]) * (b1[0] - b0[0]);
    let denom = (a1[0] - a0[0]).hypot(a1[1] - a0[1]) * (b1[0] - b0[0]).hypot(b1[1] - b0[1]);
    if denom <= 1e-12 || (cross_ab / denom).abs() < TRANSVERSE_MIN_ANGLE_RAD.sin() {
        return false;
    }
    let da = (a1[0] - a0[0]).hypot(a1[1] - a0[1]);
    let db = (b1[0] - b0[0]).hypot(b1[1] - b0[1]);
    let eps_a = tol * db;
    let eps_b = tol * da;
    let o1 = orient(a0, a1, b0);
    let o2 = orient(a0, a1, b1);
    let o3 = orient(b0, b1, a0);
    let o4 = orient(b0, b1, a1);
    let straddles_b = (o1 >= -eps_b && o2 <= eps_b) || (o1 <= eps_b && o2 >= -eps_b);
    let straddles_a = (o3 >= -eps_a && o4 <= eps_a) || (o3 <= eps_a && o4 >= -eps_a);
    straddles_a && straddles_b
}

fn gap_crossed_by_transverse(
    gap_a: [f64; 2],
    gap_b: [f64; 2],
    theta: f64,
    all_lines: &[LineSeg],
    tree: &RTree<GeomWithData<Rectangle<[f64; 2]>, usize>>,
) -> bool {
    let gap_len = (gap_b[0] - gap_a[0]).hypot(gap_b[1] - gap_a[1]);
    let pad = (gap_len * 0.05).max(1e-3);
    for item in tree.locate_in_envelope_intersecting(seg_bbox(gap_a, gap_b, pad)) {
        let other = &all_lines[item.data];
        if angle_diff_pi(theta, other.theta) < TRANSVERSE_MIN_ANGLE_RAD {
            continue;
        }
        if segments_intersect_extended(gap_a, gap_b, other.p0, other.p1, pad) {
            return true;
        }
    }
    false
}

fn classify_rhythm(dashes: &[f64], gaps: &[f64]) -> Option<&'static str> {
    let (mean_gap, gap_cv) = mean_cv(gaps)?;
    if gap_cv > MAX_RHYTHM_CV {
        return None;
    }
    let (mean_dash, dash_cv) = mean_cv(dashes)?;
    if dash_cv <= MAX_RHYTHM_CV {
        let ratio = mean_gap / mean_dash;
        if (MIN_GAP_DASH_RATIO..=MAX_GAP_DASH_RATIO).contains(&ratio) {
            return Some("DASHED");
        }
        return None;
    }
    if dashes.len() < MIN_CENTER_RUN_SEGMENTS {
        return None;
    }
    let mut evens = Vec::new();
    let mut odds = Vec::new();
    for (i, &d) in dashes.iter().enumerate() {
        if i % 2 == 0 {
            evens.push(d);
        } else {
            odds.push(d);
        }
    }
    let (me, cve) = mean_cv(&evens)?;
    let (mo, cvo) = mean_cv(&odds)?;
    let (short_m, long_m) = if me < mo { (me, mo) } else { (mo, me) };
    if cve <= MAX_RHYTHM_CV
        && cvo <= MAX_RHYTHM_CV
        && (short_m / long_m) <= CENTER_SHORT_LONG_MAX_RATIO
        && mean_gap <= long_m * MAX_GAP_DASH_RATIO
    {
        return Some("CENTER");
    }
    None
}

fn ensure_linetype(doc: &mut CadDocument, name: &str) {
    if doc.line_types.contains(name) {
        return;
    }
    let lt = if name.eq_ignore_ascii_case("CENTER") {
        let mut c = LineType::new("CENTER");
        c.description = "Center ____ _ ____ _ ____".to_owned();
        c.add_element(LineTypeElement::dash(1.25));
        c.add_element(LineTypeElement::space(0.25));
        c.add_element(LineTypeElement::dash(0.25));
        c.add_element(LineTypeElement::space(0.25));
        c.pattern_length = 2.0;
        c
    } else {
        LineType::dashed()
    };
    let _ = doc.line_types.add(lt);
}

#[derive(Clone, Copy)]
struct ProjectedSeg {
    idx: usize,
    t0: f64,
    t1: f64,
    p_start: [f64; 2],
    p_end: [f64; 2],
    len: f64,
}

fn split_and_classify_run(
    proj: &[ProjectedSeg],
    theta: f64,
    all_lines: &[LineSeg],
    tree: &RTree<GeomWithData<Rectangle<[f64; 2]>, usize>>,
) -> Vec<(Vec<Handle>, [f64; 2], [f64; 2], &'static str)> {
    let mut out = Vec::new();
    let mut start = 0usize;
    while start < proj.len() {
        let mut end = start + 1;
        while end < proj.len() {
            let prev = proj[end - 1];
            let cur = proj[end];
            let gap = cur.t0 - prev.t1;
            let local_max = prev.len.max(cur.len);
            if gap <= 1e-6
                || gap > local_max * MAX_GAP_DASH_RATIO
                || gap_crossed_by_transverse(prev.p_end, cur.p_start, theta, all_lines, tree)
            {
                break;
            }
            end += 1;
        }
        let slice = &proj[start..end];
        if slice.len() >= MIN_DASHED_RUN_SEGMENTS {
            let dashes: Vec<f64> = slice.iter().map(|s| s.len).collect();
            let gaps: Vec<f64> = slice.windows(2).map(|w| w[1].t0 - w[0].t1).collect();
            if let Some(ltype) = classify_rhythm(&dashes, &gaps) {
                let handles = slice.iter().map(|s| all_lines[s.idx].handle).collect();
                out.push((handles, slice[0].p_start, slice[slice.len() - 1].p_end, ltype));
            }
        }
        start = end;
    }
    out
}

struct PendingMerge {
    handles: Vec<Handle>,
    p0: [f64; 2],
    p1: [f64; 2],
    layer: String,
    color: Color,
    line_weight: LineWeight,
    ltype: &'static str,
}

fn collect_pending_merges(
    all_lines: &[LineSeg],
    tree: &RTree<GeomWithData<Rectangle<[f64; 2]>, usize>>,
    perp_tol: f64,
) -> Vec<PendingMerge> {
    let mut buckets: BTreeMap<(String, ColorKey, i16, i64), Vec<usize>> = BTreeMap::new();
    for (i, s) in all_lines.iter().enumerate() {
        if !s.is_mergeable {
            continue;
        }
        let abin = (s.theta / ANGLE_BIN_RAD).round() as i64;
        buckets
            .entry((
                s.layer.to_ascii_lowercase(),
                color_key(&s.color),
                s.line_weight.value(),
                abin,
            ))
            .or_default()
            .push(i);
    }

    let mut merges: Vec<PendingMerge> = Vec::new();
    for indices in buckets.into_values() {
        if indices.len() < MIN_DASHED_RUN_SEGMENTS {
            continue;
        }
        let ref_seg = &all_lines[indices[0]];
        let (st, ct) = ref_seg.theta.sin_cos();
        let mut with_perp: Vec<(f64, usize)> = indices
            .into_iter()
            .map(|i| {
                let s = &all_lines[i];
                (-s.p0[0] * st + s.p0[1] * ct, i)
            })
            .collect();
        with_perp.sort_by(|a, b| a.0.total_cmp(&b.0));

        let mut g0 = 0usize;
        while g0 < with_perp.len() {
            let mut g1 = g0 + 1;
            let base_d = with_perp[g0].0;
            while g1 < with_perp.len() && (with_perp[g1].0 - base_d).abs() <= perp_tol {
                g1 += 1;
            }
            if g1 - g0 >= MIN_DASHED_RUN_SEGMENTS {
                let mut proj: Vec<ProjectedSeg> = with_perp[g0..g1]
                    .iter()
                    .map(|&(_, idx)| {
                        let s = &all_lines[idx];
                        let t_a = s.p0[0] * ct + s.p0[1] * st;
                        let t_b = s.p1[0] * ct + s.p1[1] * st;
                        let (t0, t1, p_start, p_end) = if t_a <= t_b {
                            (t_a, t_b, s.p0, s.p1)
                        } else {
                            (t_b, t_a, s.p1, s.p0)
                        };
                        ProjectedSeg {
                            idx,
                            t0,
                            t1,
                            p_start,
                            p_end,
                            len: s.len,
                        }
                    })
                    .collect();
                proj.sort_by(|a, b| a.t0.total_cmp(&b.t0));
                for (handles, p0, p1, ltype) in
                    split_and_classify_run(&proj, ref_seg.theta, all_lines, tree)
                {
                    merges.push(PendingMerge {
                        handles,
                        p0,
                        p1,
                        layer: ref_seg.layer.clone(),
                        color: ref_seg.color,
                        line_weight: ref_seg.line_weight,
                        ltype,
                    });
                }
            }
            g0 = g1;
        }
    }
    merges
}

/// Reconstruct collinear fragmented `DASHED` and `CENTER` lines inside `*Model_Space`.
/// Lines in `shield` are never merged, but still guard gaps as transverse strokes.
pub(crate) fn merge_collinear_dashed_lines(
    doc: &mut CadDocument,
    recovery: &mut Recovery,
    shield: &HashSet<Handle>,
) -> DashedMergeReport {
    let mut all_lines = collect_model_lines(doc);
    all_lines.retain(|s| doc.layers.get(&s.layer).is_none_or(|layer| layer.is_plottable));
    for s in &mut all_lines {
        if shield.contains(&s.handle) {
            s.is_mergeable = false;
        }
    }
    let mut report = DashedMergeReport::default();
    if all_lines.len() < MIN_DASHED_RUN_SEGMENTS {
        return report;
    }
    let tree_items: Vec<GeomWithData<Rectangle<[f64; 2]>, usize>> = all_lines
        .iter()
        .enumerate()
        .map(|(i, s)| GeomWithData::new(seg_rect(s.p0, s.p1, 0.0), i))
        .collect();
    let tree = RTree::bulk_load(tree_items);

    let mut lens: Vec<f64> = all_lines
        .iter()
        .filter(|s| s.is_mergeable)
        .map(|s| s.len)
        .collect();
    let perp_tol = (1e-3_f64).max(median_sorted(&mut lens) * 0.01);
    let merges = collect_pending_merges(&all_lines, &tree, perp_tol);

    let mut doomed: Vec<Handle> = Vec::new();
    for m in merges {
        ensure_linetype(doc, m.ltype);
        let mut line = CadLine::from_points(
            Vector3::new(m.p0[0], m.p0[1], 0.0),
            Vector3::new(m.p1[0], m.p1[1], 0.0),
        );
        line.common.layer = m.layer;
        line.common.color = m.color;
        line.common.line_weight = m.line_weight;
        line.common.linetype = m.ltype.to_owned();
        if let Ok(h) = doc.add_entity(EntityType::Line(line)) {
            recovery.derive(doc, h, m.handles.iter().copied());
            doomed.extend(m.handles);
            report.groups_merged += 1;
            report.lines_created += 1;
            if m.ltype == "CENTER" {
                report.center_count += 1;
            } else {
                report.dashed_count += 1;
            }
        }
    }
    report.segments_removed = doc.remove_entities(doomed).len();
    report
}

struct OpenStrokeEnd {
    handle: Handle,
    p0: [f64; 2],
    p1: [f64; 2],
}

fn collect_open_endpoints(doc: &CadDocument) -> (Vec<OpenStrokeEnd>, Option<[f64; 4]>) {
    let mut ends = Vec::new();
    let mut gx0 = f64::INFINITY;
    let mut gy0 = f64::INFINITY;
    let mut gx1 = f64::NEG_INFINITY;
    let mut gy1 = f64::NEG_INFINITY;
    let mut grow = |x: f64, y: f64| {
        if x.is_finite() && y.is_finite() {
            gx0 = gx0.min(x);
            gy0 = gy0.min(y);
            gx1 = gx1.max(x);
            gy1 = gy1.max(y);
        }
    };
    for e in doc.entities() {
        match e {
            EntityType::Line(l) => {
                let (p0, p1) = ([l.start.x, l.start.y], [l.end.x, l.end.y]);
                grow(p0[0], p0[1]);
                grow(p1[0], p1[1]);
                ends.push(OpenStrokeEnd {
                    handle: l.common.handle,
                    p0,
                    p1,
                });
            }
            EntityType::LwPolyline(p) if !p.is_closed && p.vertices.len() >= 2 => {
                for v in &p.vertices {
                    grow(v.location.x, v.location.y);
                }
                let first = p.vertices[0].location;
                let last = p.vertices[p.vertices.len() - 1].location;
                ends.push(OpenStrokeEnd {
                    handle: p.common.handle,
                    p0: [first.x, first.y],
                    p1: [last.x, last.y],
                });
            }
            EntityType::LwPolyline(p) => {
                for v in &p.vertices {
                    grow(v.location.x, v.location.y);
                }
            }
            _ => {}
        }
    }
    let sheet = (gx0 < gx1 && gy0 < gy1).then_some([gx0, gy0, gx1, gy1]);
    (ends, sheet)
}

fn check_edge_clip(
    edge: &'static str,
    ends: &[OpenStrokeEnd],
    sheet: [f64; 4],
    eps: f64,
    diag: f64,
) -> Option<ClippedBorderRoi> {
    let mut hits: Vec<String> = Vec::new();
    let mut b = [f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY];
    for s in ends {
        let on_edge = match edge {
            "left" => {
                ((s.p0[0] - sheet[0]).abs() <= eps && s.p1[0] - sheet[0] > 4.0 * eps)
                    || ((s.p1[0] - sheet[0]).abs() <= eps && s.p0[0] - sheet[0] > 4.0 * eps)
            }
            "right" => {
                ((s.p0[0] - sheet[2]).abs() <= eps && sheet[2] - s.p1[0] > 4.0 * eps)
                    || ((s.p1[0] - sheet[2]).abs() <= eps && sheet[2] - s.p0[0] > 4.0 * eps)
            }
            "bottom" => {
                ((s.p0[1] - sheet[1]).abs() <= eps && s.p1[1] - sheet[1] > 4.0 * eps)
                    || ((s.p1[1] - sheet[1]).abs() <= eps && s.p0[1] - sheet[1] > 4.0 * eps)
            }
            _ => {
                ((s.p0[1] - sheet[3]).abs() <= eps && sheet[3] - s.p1[1] > 4.0 * eps)
                    || ((s.p1[1] - sheet[3]).abs() <= eps && sheet[3] - s.p0[1] > 4.0 * eps)
            }
        };
        if on_edge {
            hits.push(format!("{:X}", s.handle.value()));
            for p in [s.p0, s.p1] {
                b[0] = b[0].min(p[0]);
                b[1] = b[1].min(p[1]);
                b[2] = b[2].max(p[0]);
                b[3] = b[3].max(p[1]);
            }
        }
    }
    if hits.len() < 3 {
        return None;
    }
    hits.sort();
    hits.dedup();
    if hits.len() < 3 {
        return None;
    }
    let total_handles = hits.len();
    let handles_truncated = total_handles > MAX_INLINE_ROI_HANDLES;
    if handles_truncated {
        hits.clear();
    }
    let pad = 0.04 * diag;
    Some(ClippedBorderRoi {
        edge: edge.to_owned(),
        total_handles,
        handles: hits,
        handles_truncated,
        bbox: b,
        crop_bbox: [b[0] - pad, b[1] - pad, b[2] + pad, b[3] + pad],
    })
}

/// Detect groups of >=3 open lines/polylines terminating flush against an outer sheet border.
pub(crate) fn detect_clipped_border_rois(doc: &CadDocument) -> Vec<ClippedBorderRoi> {
    let (ends, Some(sheet)) = collect_open_endpoints(doc) else {
        return Vec::new();
    };
    let diag = (sheet[2] - sheet[0]).hypot(sheet[3] - sheet[1]);
    if !diag.is_finite() || diag <= 1e-3 {
        return Vec::new();
    }
    let eps = (1.2e-3 * diag).max(1e-3);
    ["left", "right", "bottom", "top"]
        .into_iter()
        .filter_map(|edge| check_edge_clip(edge, &ends, sheet, eps, diag))
        .collect()
}

struct GlyphStroke {
    handle: Handle,
    layer: String,
    bbox: [f64; 4],
    /// Non-degenerate straight pieces of the stroke (a polyline contributes its chords).
    segs: Vec<([f64; 2], [f64; 2])>,
    /// Free ends with the direction of the piece they end, for junction tests.
    ends: Vec<([f64; 2], f64)>,
    /// A polyline that turns (or closes) is a connected figure on its own.
    self_joined: bool,
}

fn seg_theta(a: [f64; 2], b: [f64; 2]) -> f64 {
    (b[1] - a[1]).atan2(b[0] - a[0]).rem_euclid(PI)
}

fn point_seg_dist(p: [f64; 2], a: [f64; 2], b: [f64; 2]) -> f64 {
    let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
    let len2 = dx * dx + dy * dy;
    let t = if len2 > 0.0 {
        (((p[0] - a[0]) * dx + (p[1] - a[1]) * dy) / len2).clamp(0.0, 1.0)
    } else {
        0.0
    };
    (p[0] - (a[0] + t * dx)).hypot(p[1] - (a[1] + t * dy))
}

fn polyline_glyph_stroke(p: &acadrust::entities::LwPolyline, min_len: f64, max_len: f64) -> Option<GlyphStroke> {
    let pts: Vec<[f64; 2]> = p.vertices.iter().map(|v| [v.location.x, v.location.y]).collect();
    let mut bbox = [f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY];
    for q in &pts {
        bbox = [bbox[0].min(q[0]), bbox[1].min(q[1]), bbox[2].max(q[0]), bbox[3].max(q[1])];
    }
    let span = (bbox[2] - bbox[0]).max(bbox[3] - bbox[1]);
    if !(min_len..=max_len).contains(&span) {
        return None;
    }
    let segs: Vec<([f64; 2], [f64; 2])> = pts
        .windows(2)
        .map(|w| (w[0], w[1]))
        .chain(p.is_closed.then(|| (pts[pts.len() - 1], pts[0])))
        .filter(|(a, b)| (b[0] - a[0]).hypot(b[1] - a[1]) > 0.0)
        .collect();
    let turns = |i: usize, j: usize| {
        angle_diff_pi(seg_theta(segs[i].0, segs[i].1), seg_theta(segs[j].0, segs[j].1)) > ANGLE_BIN_RAD
    };
    let n = segs.len();
    let self_joined = (1..n).any(|i| turns(i - 1, i)) || (p.is_closed && n >= 3);
    let ends = match (p.is_closed, segs.first(), segs.last()) {
        (false, Some(f), Some(l)) => vec![(f.0, seg_theta(f.0, f.1)), (l.1, seg_theta(l.0, l.1))],
        _ => Vec::new(),
    };
    Some(GlyphStroke {
        handle: p.common.handle,
        layer: p.common.layer.clone(),
        bbox,
        segs,
        ends,
        self_joined,
    })
}

fn entity_glyph_stroke(e: &EntityType, min_len: f64, max_len: f64) -> Option<GlyphStroke> {
    match e {
        EntityType::Line(l) => {
            let (a, b) = ([l.start.x, l.start.y], [l.end.x, l.end.y]);
            let len = (b[0] - a[0]).hypot(b[1] - a[1]);
            let theta = seg_theta(a, b);
            (min_len..=max_len).contains(&len).then(|| GlyphStroke {
                handle: l.common.handle,
                layer: l.common.layer.clone(),
                bbox: [a[0].min(b[0]), a[1].min(b[1]), a[0].max(b[0]), a[1].max(b[1])],
                segs: vec![(a, b)],
                ends: vec![(a, theta), (b, theta)],
                self_joined: false,
            })
        }
        EntityType::LwPolyline(p) if p.vertices.len() >= 2 => polyline_glyph_stroke(p, min_len, max_len),
        _ => None,
    }
}

/// Glyph-sized strokes of a page and their proximity clusters of at least [`MIN_ROI_STROKES`].
struct GlyphClusters {
    strokes: Vec<GlyphStroke>,
    groups: Vec<Vec<usize>>,
    /// Per stroke: joined to another stroke at a letter junction, or turning on its own.
    joined: Vec<bool>,
}

fn page_scale(scale_ratio: f64) -> f64 {
    if scale_ratio.is_finite() && scale_ratio > 0.0 {
        scale_ratio
    } else {
        1.0
    }
}

fn glyph_stroke_len_range(s: f64) -> (f64, f64) {
    (GLYPH_STROKE_MIN_PAPER_MM * s, GLYPH_STROKE_MAX_PAPER_MM * s)
}

/// Cluster glyph-sized vector strokes via `rstar::RTree` + `UnionFind`.
///
/// Strokes that touch are first united into figures (letters); the link distance is then scaled by
/// the median figure span, so the partition does not depend on how finely the PDF writer exploded
/// curved glyphs. Strokes whose boxes lie within that distance join the same cluster.
fn cluster_glyph_strokes(doc: &CadDocument, s: f64) -> GlyphClusters {
    let (min_len, max_len) = glyph_stroke_len_range(s);
    let strokes: Vec<GlyphStroke> = doc
        .model_space_entities()
        .filter_map(|e| entity_glyph_stroke(e, min_len, max_len))
        .collect();
    if strokes.len() < MIN_ROI_STROKES {
        let joined = strokes.iter().map(|st| st.self_joined).collect();
        return GlyphClusters { strokes, groups: Vec::new(), joined };
    }
    let mut spans: Vec<f64> = strokes.iter().map(|st| bbox_span(st.bbox)).collect();
    let tol = median_sorted(&mut spans) * GLYPH_JUNCTION_REL_TOL;
    let (joined, mut uf) = glyph_contacts(&strokes, tol);
    let gap = (median_figure_span(&strokes, &mut uf) * GLYPH_LINK_GAP_REL)
        .max(GLYPH_LINK_GAP_MIN_PAPER_MM * s);

    // Index every box grown by the link distance and query with the bare box: two strokes link
    // exactly when their boxes are at most `gap` apart (growing both sides would double it).
    let items: Vec<GeomWithData<Rectangle<[f64; 2]>, usize>> = strokes
        .iter()
        .enumerate()
        .map(|(i, st)| {
            let b = st.bbox;
            GeomWithData::new(
                Rectangle::from_corners([b[0] - gap, b[1] - gap], [b[2] + gap, b[3] + gap]),
                i,
            )
        })
        .collect();
    let tree = RTree::bulk_load(items);
    for (i, st) in strokes.iter().enumerate() {
        let b = st.bbox;
        for other in tree.locate_in_envelope_intersecting(AABB::from_corners([b[0], b[1]], [b[2], b[3]])) {
            if other.data > i {
                uf.union(i, other.data);
            }
        }
    }
    let mut by_root: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for i in 0..strokes.len() {
        by_root.entry(uf.find_mut(i)).or_default().push(i);
    }
    let groups = by_root
        .into_values()
        .filter(|g| g.len() >= MIN_ROI_STROKES)
        .collect();
    GlyphClusters { strokes, groups, joined }
}

fn bbox_span(b: [f64; 4]) -> f64 {
    (b[2] - b[0]).max(b[3] - b[1])
}

/// Contacts between glyph strokes: a free end that lies on another stroke (within `tol`) makes the
/// two one figure. When the two also run in different directions (the stem of a `T` on its bar) it
/// is a letter junction, and both strokes are marked joined; a stroke that turns on its own is
/// joined as well. Returns the joined flags and the figure union.
fn glyph_contacts(strokes: &[GlyphStroke], tol: f64) -> (Vec<bool>, UnionFind<usize>) {
    let mut joined: Vec<bool> = strokes.iter().map(|st| st.self_joined).collect();
    let mut figures = UnionFind::new(strokes.len());
    let items: Vec<GeomWithData<Rectangle<[f64; 2]>, (usize, usize)>> = strokes
        .iter()
        .enumerate()
        .flat_map(|(i, st)| {
            st.segs
                .iter()
                .enumerate()
                .map(move |(k, &(a, b))| GeomWithData::new(seg_rect(a, b, tol), (i, k)))
        })
        .collect();
    let tree = RTree::bulk_load(items);
    for (i, st) in strokes.iter().enumerate() {
        for &(end, theta) in &st.ends {
            for hit in tree.locate_in_envelope_intersecting(AABB::from_corners(end, end)) {
                let (j, k) = hit.data;
                if j == i {
                    continue;
                }
                let (a, b) = strokes[j].segs[k];
                if point_seg_dist(end, a, b) > tol {
                    continue;
                }
                figures.union(i, j);
                if angle_diff_pi(theta, seg_theta(a, b)) > ANGLE_BIN_RAD {
                    joined[i] = true;
                    joined[j] = true;
                }
            }
        }
    }
    (joined, figures)
}

/// Median span of the figures in `figures`: the character size of the page's stroked text.
fn median_figure_span(strokes: &[GlyphStroke], figures: &mut UnionFind<usize>) -> f64 {
    let mut boxes: HashMap<usize, [f64; 4]> = HashMap::new();
    for (i, st) in strokes.iter().enumerate() {
        let b = st.bbox;
        boxes
            .entry(figures.find_mut(i))
            .and_modify(|f| *f = [f[0].min(b[0]), f[1].min(b[1]), f[2].max(b[2]), f[3].max(b[3])])
            .or_insert(b);
    }
    let mut spans: Vec<f64> = boxes.into_values().map(bbox_span).collect();
    median_sorted(&mut spans)
}

/// The glyph clusters of a page, taken once before the structural stages.
///
/// The link distance derives from the median glyph-figure span of the whole page, so clustering
/// again after recovery would measure a different figure population (a merged dash run drops out of
/// the median) and could fuse or split text ROIs whose strokes were never touched. Freezing the
/// clusters makes the strokes the stages are kept off and the ROIs reported afterwards one and the
/// same set.
pub(crate) struct StrokedTextPlan {
    clusters: GlyphClusters,
    /// Per group of `clusters`: whether it reads as text and is therefore shielded.
    text_like: Vec<bool>,
    scale: f64,
}

impl StrokedTextPlan {
    /// A cluster reads as text when at least [`MIN_GLYPH_JOINED_SHARE`] of its strokes are joined
    /// into connected figures; dash runs and hatch ticks of glyph size are disjoint pieces.
    pub(crate) fn new(doc: &CadDocument, scale_ratio: f64) -> Self {
        let scale = page_scale(scale_ratio);
        let clusters = cluster_glyph_strokes(doc, scale);
        let text_like = clusters
            .groups
            .iter()
            .map(|g| {
                let n_joined = g.iter().filter(|&&i| clusters.joined[i]).count();
                (n_joined as f64) >= MIN_GLYPH_JOINED_SHARE * (g.len() as f64)
            })
            .collect();
        Self { clusters, text_like, scale }
    }

    /// Handles no structural stage may read, merge, consume or replace: every stroke of every
    /// text-like cluster.
    pub(crate) fn shield(&self) -> HashSet<Handle> {
        let mut shield = HashSet::new();
        for (g, &text_like) in self.clusters.groups.iter().zip(&self.text_like) {
            if text_like {
                shield.extend(g.iter().map(|&i| self.clusters.strokes[i].handle));
            }
        }
        shield
    }

    /// The frozen clusters as ROIs over `doc` after recovery, each cut down to the strokes still in
    /// `doc` with their original geometry. A shielded cluster always comes back whole; an open one
    /// the stages ate below [`MIN_ROI_STROKES`] (a dash run merged into one line) is no ROI any
    /// more, so no ROI ever names a handle that is gone.
    pub(crate) fn rois(&self, doc: &CadDocument) -> Vec<StrokedTextRoi> {
        let (min_len, max_len) = glyph_stroke_len_range(self.scale);
        let live: HashMap<Handle, GlyphStroke> = doc
            .model_space_entities()
            .filter_map(|e| entity_glyph_stroke(e, min_len, max_len))
            .map(|st| (st.handle, st))
            .collect();
        let strokes = &self.clusters.strokes;
        self.rois_of(|i| {
            live.get(&strokes[i].handle)
                .is_some_and(|now| now.segs == strokes[i].segs && now.layer == strokes[i].layer)
        })
    }

    fn rois_of(&self, keep: impl Fn(usize) -> bool) -> Vec<StrokedTextRoi> {
        let mut rois: Vec<StrokedTextRoi> = self
            .clusters
            .groups
            .iter()
            .filter_map(|g| {
                let kept: Vec<usize> = g.iter().copied().filter(|&i| keep(i)).collect();
                (kept.len() >= MIN_ROI_STROKES).then(|| stroked_text_roi(&self.clusters.strokes, &kept, self.scale))
            })
            .collect();
        rois.sort_by(|a, b| {
            b.stroke_count
                .cmp(&a.stroke_count)
                .then_with(|| a.bbox[1].total_cmp(&b.bbox[1]))
                .then_with(|| a.bbox[0].total_cmp(&b.bbox[0]))
        });
        rois.truncate(MAX_STROKED_TEXT_ROIS);
        rois
    }
}

fn stroked_text_roi(strokes: &[GlyphStroke], group: &[usize], s: f64) -> StrokedTextRoi {
    let mut bbox = strokes[group[0]].bbox;
    let mut handles = Vec::with_capacity(group.len());
    let mut layer_counts: BTreeMap<&str, usize> = BTreeMap::new();
    for &i in group {
        let b = strokes[i].bbox;
        bbox = [bbox[0].min(b[0]), bbox[1].min(b[1]), bbox[2].max(b[2]), bbox[3].max(b[3])];
        handles.push(format!("{:X}", strokes[i].handle.value()));
        *layer_counts.entry(strokes[i].layer.as_str()).or_insert(0) += 1;
    }
    handles.sort();
    let layer = layer_counts
        .into_iter()
        .max_by(|a, b| a.1.cmp(&b.1).then_with(|| b.0.cmp(a.0)))
        .map(|(k, _)| k.to_owned())
        .unwrap_or_else(|| "0".to_owned());
    let estimated_height = (bbox[3] - bbox[1]).max(1e-3);
    let pad = (0.6 * estimated_height).max(1.0 * s);
    let stroke_count = handles.len();
    let handles_truncated = stroke_count > MAX_INLINE_ROI_HANDLES;
    if handles_truncated {
        handles.clear();
    }
    StrokedTextRoi {
        bbox,
        crop_bbox: [bbox[0] - pad, bbox[1] - pad, bbox[2] + pad, bbox[3] + pad],
        stroke_count,
        handles,
        handles_truncated,
        estimated_height,
        layer,
    }
}

/// Cluster glyph-sized vector strokes into tight ROI boxes for VLM crop-and-OCR handoff, for a
/// page no structural stage has touched. After recovery use [`PdfRecoverReport::stroked_text_rois`].
pub(crate) fn cluster_stroked_text_rois(
    doc: &CadDocument,
    scale_ratio: f64,
) -> Vec<StrokedTextRoi> {
    StrokedTextPlan::new(doc, scale_ratio).rois_of(|_| true)
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::collections::{BTreeSet, HashMap};

    fn add_line_h(doc: &mut CadDocument, p0: [f64; 2], p1: [f64; 2]) -> Handle {
        doc.add_entity(EntityType::Line(CadLine::from_points(
            Vector3::new(p0[0], p0[1], 0.0),
            Vector3::new(p1[0], p1[1], 0.0),
        )))
        .unwrap()
    }

    fn add_line(doc: &mut CadDocument, p0: [f64; 2], p1: [f64; 2]) {
        add_line_h(doc, p0, p1);
    }

    fn stroked_text_shield(doc: &CadDocument, scale_ratio: f64) -> HashSet<Handle> {
        StrokedTextPlan::new(doc, scale_ratio).shield()
    }

    fn hex(h: Handle) -> String {
        format!("{:X}", h.value())
    }

    fn line_ends(doc: &CadDocument) -> HashMap<String, [f64; 4]> {
        doc.entities()
            .filter_map(|e| match e {
                EntityType::Line(l) => Some((hex(l.common.handle), [l.start.x, l.start.y, l.end.x, l.end.y])),
                _ => None,
            })
            .collect()
    }

    fn roi_handle_sets(rois: &[StrokedTextRoi]) -> Vec<BTreeSet<String>> {
        rois.iter().map(|r| r.handles.iter().cloned().collect()).collect()
    }

    fn hex_set(handles: &[Handle]) -> BTreeSet<String> {
        handles.iter().map(|h| hex(*h)).collect()
    }

    /// Stroked `T` glyphs (3.5 mm high): every stem ends on its bar, and the bars of a row are
    /// collinear and equidistant, the exact rhythm of a fragmented DASHED line.
    fn add_t_row(doc: &mut CadDocument, x0: f64, y: f64, count: usize) -> Vec<Handle> {
        let (h, w, adv) = (3.5, 2.1, 2.8);
        let mut out = Vec::new();
        for i in 0..count {
            let x = x0 + i as f64 * adv;
            out.push(add_line_h(doc, [x, y + h], [x + w, y + h]));
            out.push(add_line_h(doc, [x + 0.5 * w, y + h], [x + 0.5 * w, y]));
        }
        out
    }

    /// A real fragmented DASHED line whose dashes (2.1 mm, 1.05 mm gaps) are as small as glyphs.
    fn add_dash_run(doc: &mut CadDocument, x0: f64, y: f64, count: usize) -> Vec<Handle> {
        (0..count)
            .map(|i| {
                let x = x0 + i as f64 * 3.15;
                add_line_h(doc, [x, y], [x + 2.1, y])
            })
            .collect()
    }

    /// Disjoint vertical ticks (3 mm) spaced like glyph strokes but joined to nothing.
    fn add_ticks(doc: &mut CadDocument, x0: f64, count: usize) -> Vec<Handle> {
        (0..count)
            .map(|i| {
                let x = x0 + i as f64 * 1.5;
                add_line_h(doc, [x, 0.0], [x, 3.0])
            })
            .collect()
    }

    #[test]
    fn merges_100_collinear_dashed_and_center_segments_with_exact_endpoints() {
        let mut doc = CadDocument::new();
        for i in 0..100 {
            let x0 = i as f64 * 15.0;
            add_line(&mut doc, [x0, 0.0], [x0 + 10.0, 0.0]);
        }
        let mut x = 0.0;
        for i in 0..10 {
            let len = if i % 2 == 0 { 20.0 } else { 4.0 };
            add_line(&mut doc, [x, 50.0], [x + len, 50.0]);
            x += len + 3.0;
        }
        let rep = merge_collinear_dashed_lines(&mut doc, &mut Recovery::default(), &HashSet::new());
        assert_eq!(rep.groups_merged, 2, "{rep:?}");
        assert_eq!(rep.dashed_count, 1);
        assert_eq!(rep.center_count, 1);
        assert_eq!(rep.segments_removed, 110);
        assert_eq!(doc.entities().count(), 2);
    }

    #[test]
    fn negative_cases_never_merge_treads_doorway_walls_or_transverse_junctions() {
        let mut doc = CadDocument::new();
        for i in 0..8 {
            let y = i as f64 * 300.0;
            add_line(&mut doc, [0.0, y], [1200.0, y]);
        }
        add_line(&mut doc, [0.0, 5000.0], [2000.0, 5000.0]);
        add_line(&mut doc, [2900.0, 5000.0], [5000.0, 5000.0]);
        for i in 0..4 {
            let x0 = i as f64 * 15.0;
            add_line(&mut doc, [x0, 9000.0], [x0 + 10.0, 9000.0]);
        }
        add_line(&mut doc, [57.5, 8950.0], [57.5, 9050.0]);
        for i in 4..8 {
            let x0 = i as f64 * 15.0;
            add_line(&mut doc, [x0, 9000.0], [x0 + 10.0, 9000.0]);
        }
        let rep = merge_collinear_dashed_lines(&mut doc, &mut Recovery::default(), &HashSet::new());
        let crosses_wall = doc.entities().any(|e| match e {
            EntityType::Line(l) => {
                (l.start.y - 9000.0).abs() < 1e-6 && l.start.x < 57.5 && l.end.x > 57.5
            }
            _ => false,
        });
        assert!(!crosses_wall);
        assert_eq!(rep.dashed_count, 2);
    }

    #[test]
    fn clusters_stroked_text_rois_for_vlm_handoff() {
        let mut doc = CadDocument::new();
        for i in 0..20 {
            let x = 100.0 + (i as f64) * 1.5;
            add_line(&mut doc, [x, 100.0], [x, 104.0]);
        }
        let rois = cluster_stroked_text_rois(&doc, 1.0);
        assert_eq!(rois.len(), 1);
        assert_eq!(rois[0].stroke_count, 20);
        assert_eq!(rois[0].handles.len(), 20);
        assert!((rois[0].estimated_height - 4.0).abs() < 1e-6);
        assert_eq!(rois[0].layer, "0");
        assert!(rois[0].crop_bbox[0] < rois[0].bbox[0]);
        assert!(rois[0].crop_bbox[2] > rois[0].bbox[2]);
    }

    #[test]
    fn stroked_shx_is_preserved_for_vlm_rois_without_guessing_texts() {
        use acadrust::entities::{Circle, LwPolyline, Solid};
        use acadrust::types::Vector2;

        let mut doc = CadDocument::new();
        let s = 1.0_f64 / 20.0_f64; // 1:20 paper mm scale
        let rect_pts = [[0.0, 0.0], [3600.0, 0.0], [3600.0, 4800.0], [0.0, 4800.0]];
        let mut poly = LwPolyline::from_points(
            rect_pts
                .into_iter()
                .map(|p| Vector2::new(p[0] * s, p[1] * s))
                .collect(),
        );
        poly.is_closed = true;
        poly.common.layer = "AREA".to_owned();
        doc.add_entity(EntityType::LwPolyline(poly)).unwrap();

        let add_arrow = |d: &mut CadDocument, pts: [[f64; 2]; 3]| {
            let p0 = Vector3::new(pts[0][0] * s, pts[0][1] * s, 0.0);
            let p1 = Vector3::new(pts[1][0] * s, pts[1][1] * s, 0.0);
            let p2 = Vector3::new(pts[2][0] * s, pts[2][1] * s, 0.0);
            d.add_entity(EntityType::Solid(Box::new(Solid::new(p0, p1, p2, p2))))
                .unwrap();
        };
        let add_word = |d: &mut CadDocument, word: &str, ox: f64, oy: f64, h: f64, rot: f64| {
            let mut handles = Vec::new();
            let mut cx = 0.0;
            let (sr, cr) = rot.sin_cos();
            for ch in word.chars() {
                let g = cad_shx::builtin_shx::decode_builtin_char(ch, h, 1.0).unwrap();
                for pl in g.polylines {
                    for w in pl.windows(2) {
                        let p0 = [w[0].0 + cx, w[0].1];
                        let p1 = [w[1].0 + cx, w[1].1];
                        let a = [ox + p0[0] * cr - p0[1] * sr, oy + p0[0] * sr + p0[1] * cr];
                        let b = [ox + p1[0] * cr - p1[1] * sr, oy + p1[0] * sr + p1[1] * cr];
                        handles.push(add_line_h(d, a, b));
                    }
                }
                cx += g.advance + 0.12 * h;
            }
            handles
        };

        // Exploded horizontal dimension "3600" (0 PDF text objects — pure SHX strokes!)
        add_line(&mut doc, [0.0, -100.0 * s], [0.0, -720.0 * s]);
        add_line(&mut doc, [3600.0 * s, -100.0 * s], [3600.0 * s, -720.0 * s]);
        add_arrow(&mut doc, [[0.0, -600.0], [220.0, -560.0], [220.0, -640.0]]);
        add_arrow(&mut doc, [[3600.0, -600.0], [3380.0, -560.0], [3380.0, -640.0]]);
        add_line(&mut doc, [220.0 * s, -600.0 * s], [3380.0 * s, -600.0 * s]);
        let mut words = vec![(
            "3600",
            add_word(&mut doc, "3600", 1600.0 * s, -540.0 * s, 130.0 * s, 0.0),
        )];

        // Exploded vertical dimension "4800"
        add_line(&mut doc, [-100.0 * s, 0.0], [-720.0 * s, 0.0]);
        add_line(&mut doc, [-100.0 * s, 4800.0 * s], [-720.0 * s, 4800.0 * s]);
        add_arrow(&mut doc, [[-600.0, 0.0], [-560.0, 220.0], [-640.0, 220.0]]);
        add_arrow(&mut doc, [[-600.0, 4800.0], [-560.0, 4580.0], [-640.0, 4580.0]]);
        add_line(&mut doc, [-600.0 * s, 220.0 * s], [-600.0 * s, 4580.0 * s]);
        words.push((
            "4800",
            add_word(&mut doc, "4800", -420.0 * s, 2100.0 * s, 130.0 * s, std::f64::consts::FRAC_PI_2),
        ));

        // 4 repeated valves enclosing pure stroked SHX tags "V-01".."V-04"
        for (vx, vy, rot, tag) in [
            (900.0, 1200.0, 0.0_f64, "V-01"),
            (2700.0, 1200.0, 90.0_f64, "V-02"),
            (900.0, 3600.0, 180.0_f64, "V-03"),
            (2700.0, 3600.0, 0.0_f64, "V-04"),
        ] {
            let r = 420.0;
            let mut c = Circle::new();
            c.center = Vector3::new(vx * s, vy * s, 0.0);
            c.radius = r * s;
            doc.add_entity(EntityType::Circle(c)).unwrap();
            let (sr, cr) = rot.to_radians().sin_cos();
            add_line(
                &mut doc,
                [(vx - r * cr) * s, (vy - r * sr) * s],
                [(vx - 0.65 * r * cr) * s, (vy - 0.65 * r * sr) * s],
            );
            add_line(
                &mut doc,
                [(vx + r * cr) * s, (vy + r * sr) * s],
                [(vx + 0.65 * r * cr) * s, (vy + 0.65 * r * sr) * s],
            );
            words.push((tag, add_word(&mut doc, tag, (vx - 160.0) * s, (vy - 40.0) * s, 80.0 * s, 0.0)));
        }

        // Negative trap: 16 parallel vertical hatch ticks
        for i in 0..16 {
            let x = (1400.0 + (i as f64) * 50.0) * s;
            add_line(&mut doc, [x, 2200.0 * s], [x, 2500.0 * s]);
        }

        let mut outcome = crate::pdf_ingest::PdfExportOutcome {
            area_data: None,
            placement_paths: Default::default(),
            doc,
            page_1based: 1,
            page_count: 1,
            page_size_mm: [0.0, 0.0],
            vector_entities: 0,
            text_entities: 0,
            raster_images: 0,
            raster_coverage_ratio: 0.0,
            has_raster_underlay: false,
            page_content: crate::pdf_ingest::PdfPageContent::Drawing,
            stroked_text_suspected: true,
            unsupported_shadings: 0,
            unsupported_patterns: 0,
            skipped_unmapped_glyphs: 0,
            approximate_clips: 0,
            scale_ratio: None,
            scale_source: "uncalibrated",
            is_nts: false,
            truncated_entities: false,
            coord_scale: 1.0,
            images: Vec::new(),
            skipped_raster_images: 0,
            source_entities: 0,
            dimension_layer: None,
            entity_stream_order: Vec::new(),
        };
        let shield = stroked_text_shield(&outcome.doc, 1.0);
        let shield_hex: BTreeSet<String> = shield.iter().map(|h| hex(*h)).collect();
        let ends_before = line_ends(&outcome.doc);
        let rois_before = roi_handle_sets(&cluster_stroked_text_rois(&outcome.doc, 1.0));
        let units_before = outcome.doc.header.insertion_units;
        let rep = run_full_pdf_recovery_for_export(&mut outcome, &mut Recovery::default());
        // What the PDF import publishes as `stroked_text_rois`.
        let rois_after = roi_handle_sets(&rep.stroked_text_rois);
        let ends_after = line_ends(&outcome.doc);
        for h in rois_after.iter().flatten() {
            assert!(ends_after.contains_key(h), "reported ROI names stroke {h}, which recovery removed");
        }
        // Stroked dimension labels are never read back, so recovery has no text to re-probe
        // the dimension-consensus scale from: an uncalibrated page stays uncalibrated.
        assert_eq!(outcome.scale_ratio, None);
        assert_eq!(outcome.scale_source, "uncalibrated");
        assert_eq!(outcome.coord_scale, 1.0);
        assert_eq!(outcome.doc.header.insertion_units, units_before);
        assert_eq!(outcome.text_entities, 0);
        assert_eq!(rep.shx_texts_recovered, 0, "{rep:?}");
        assert_eq!(rep.shx_strokes_removed, 0, "{rep:?}");
        assert_eq!(
            outcome
                .doc
                .entities()
                .filter(|e| matches!(e, EntityType::Text(_) | EntityType::MText(_)))
                .count(),
            0,
            "stroked text must never be heuristically replaced with guessed TEXT/MTEXT"
        );
        assert_eq!(rep.stroked_text_strokes_shielded, shield.len(), "{rep:?}");
        // Every dimension label and every valve tag is exactly one text-like ROI before recovery:
        // no glyph split off on its own or lost below an ROI, no valve stub pulled in. It comes out
        // of all three stages as the same ROI holding the very same, untouched strokes.
        for (word, handles) in &words {
            let set = hex_set(handles);
            assert!(set.is_subset(&shield_hex), "{word}: strokes must be shielded");
            assert!(rois_before.contains(&set), "{word}: not one ROI before recovery: {rois_before:?}");
            assert!(rois_after.contains(&set), "{word}: ROI lost by recovery");
            for h in &set {
                assert_eq!(ends_after.get(h), ends_before.get(h), "{word}: stroke {h} rewritten");
            }
        }
        for roi in rois_before.iter().filter(|r| r.is_subset(&shield_hex)) {
            assert!(rois_after.contains(roi), "shielded ROI {roi:?} changed by recovery");
        }
        // The labels are strokes, not measurement text: no DIMENSION may be fabricated from them,
        // and none of the witness lines, spines or arrowheads may be consumed.
        assert_eq!(rep.dimensions_recovered, 0, "{rep:?}");
        assert_eq!(rep.dimension_primitives_removed, 0, "{rep:?}");
        assert_eq!(rep.block_attributes_recovered, 0, "{rep:?}");
        // With the tags shielded, the four valves are the same circle + two stubs under rotation:
        // one block, four inserts, and the differing stroked tags stay loose for the VLM.
        assert_eq!(rep.blocks_recovered, 1, "{rep:?}");
        assert_eq!(rep.inserts_recovered, 4, "{rep:?}");
    }

    #[test]
    fn equidistant_repeated_glyph_bars_never_merge_into_dashed() {
        // Trap check: unshielded, the dashed stage fuses the eight collinear `T` bars into a line.
        let mut bare = CadDocument::new();
        let bare_glyphs = add_t_row(&mut bare, 0.0, 0.0, 8);
        let rep = merge_collinear_dashed_lines(&mut bare, &mut Recovery::default(), &HashSet::new());
        assert_eq!((rep.dashed_count, rep.segments_removed), (1, 8), "{rep:?}");
        assert_eq!(line_ends(&bare).len(), bare_glyphs.len() - 8 + 1);

        let mut doc = CadDocument::new();
        let glyphs = add_t_row(&mut doc, 0.0, 0.0, 8);
        let dashes = add_dash_run(&mut doc, 0.0, -40.0, 24);
        let plan = StrokedTextPlan::new(&doc, 1.0);
        let shield = plan.shield();
        let glyph_handles: HashSet<Handle> = glyphs.iter().copied().collect();
        assert_eq!(shield, glyph_handles, "only the joined glyph strokes are shielded, never the dash run");
        let ends_before = line_ends(&doc);
        let rois_before = roi_handle_sets(&cluster_stroked_text_rois(&doc, 1.0));
        let glyph_set = hex_set(&glyphs);
        assert!(rois_before.contains(&glyph_set), "{rois_before:?}");
        assert!(rois_before.contains(&hex_set(&dashes)), "the dash run is an ROI before recovery");

        let rep = run_structural_recovery(&mut doc, &mut Recovery::default(), true, &shield);
        assert_eq!((rep.dashed_count, rep.segments_removed), (1, dashes.len()), "{rep:?}");
        let ends_after = line_ends(&doc);
        for h in &glyph_set {
            assert_eq!(ends_after.get(h), ends_before.get(h), "glyph stroke {h} rewritten");
        }
        assert!(hex_set(&dashes).iter().all(|h| !ends_after.contains_key(h)));
        // The dash run is gone, the glyph row is reported exactly as it was shielded.
        assert_eq!(roi_handle_sets(&plan.rois(&doc)), vec![glyph_set]);
    }

    #[test]
    fn shield_takes_joined_glyph_clusters_only_at_or_above_half_joined() {
        // 3 `T` (6 joined) + 6 disjoint ticks = 12 strokes, exactly half joined: shielded.
        let mut half = CadDocument::new();
        let mut members = add_t_row(&mut half, 0.0, 0.0, 3);
        members.extend(add_ticks(&mut half, 8.7, 6));
        assert_eq!(cluster_stroked_text_rois(&half, 1.0).len(), 1);
        let expected: HashSet<Handle> = members.iter().copied().collect();
        assert_eq!(stroked_text_shield(&half, 1.0), expected);

        // 2 `T` (4 joined) + 8 ticks = 12 strokes, one third joined: still an ROI, not shielded.
        let mut sparse = CadDocument::new();
        add_t_row(&mut sparse, 0.0, 0.0, 2);
        add_ticks(&mut sparse, 5.9, 8);
        assert_eq!(cluster_stroked_text_rois(&sparse, 1.0).len(), 1);
        assert!(stroked_text_shield(&sparse, 1.0).is_empty());

        // 5 `T` + 1 tick = 11 strokes: below an ROI, so nothing to shield.
        let mut small = CadDocument::new();
        add_t_row(&mut small, 0.0, 0.0, 5);
        add_ticks(&mut small, 16.1, 1);
        assert!(cluster_stroked_text_rois(&small, 1.0).is_empty());
        assert!(stroked_text_shield(&small, 1.0).is_empty());

        // 20 disjoint parallel bars: an ROI (see the VLM handoff test) but no letter junction.
        let mut bars = CadDocument::new();
        for i in 0..20 {
            let x = 100.0 + (i as f64) * 1.5;
            add_line(&mut bars, [x, 100.0], [x, 104.0]);
        }
        assert_eq!(cluster_stroked_text_rois(&bars, 1.0).len(), 1);
        assert!(stroked_text_shield(&bars, 1.0).is_empty());

        // 14 closed polyline rings (an `O` each) are connected figures on their own.
        let mut rings = CadDocument::new();
        let mut ring_handles = HashSet::new();
        for i in 0..14 {
            let x = i as f64 * 2.6;
            let mut ring = acadrust::entities::LwPolyline::from_points(vec![
                acadrust::types::Vector2::new(x, 0.0),
                acadrust::types::Vector2::new(x + 2.0, 0.0),
                acadrust::types::Vector2::new(x + 2.0, 3.0),
                acadrust::types::Vector2::new(x, 3.0),
            ]);
            ring.is_closed = true;
            ring_handles.insert(rings.add_entity(EntityType::LwPolyline(ring)).unwrap());
        }
        assert_eq!(stroked_text_shield(&rings, 1.0), ring_handles);
    }

    #[test]
    fn native_text_dimensions_still_recover_beside_shielded_glyph_strokes() {
        use acadrust::entities::{Solid, Text};
        let s = 1.0_f64 / 20.0_f64;
        let build = |with_glyphs: bool| {
            let mut doc = CadDocument::new();
            let arrow = |d: &mut CadDocument, pts: [[f64; 2]; 3]| {
                let v = |p: [f64; 2]| Vector3::new(p[0] * s, p[1] * s, 0.0);
                d.add_entity(EntityType::Solid(Box::new(Solid::new(v(pts[0]), v(pts[1]), v(pts[2]), v(pts[2])))))
                    .unwrap();
            };
            add_line(&mut doc, [0.0, -100.0 * s], [0.0, -720.0 * s]);
            add_line(&mut doc, [3600.0 * s, -100.0 * s], [3600.0 * s, -720.0 * s]);
            arrow(&mut doc, [[0.0, -600.0], [220.0, -560.0], [220.0, -640.0]]);
            arrow(&mut doc, [[3600.0, -600.0], [3380.0, -560.0], [3380.0, -640.0]]);
            add_line(&mut doc, [220.0 * s, -600.0 * s], [3380.0 * s, -600.0 * s]);
            let mut t = Text::with_value("3600", Vector3::new(1600.0 * s, -540.0 * s, 0.0));
            t.height = 130.0 * s;
            doc.add_entity(EntityType::Text(Box::new(t))).unwrap();

            add_line(&mut doc, [-100.0 * s, 0.0], [-720.0 * s, 0.0]);
            add_line(&mut doc, [-100.0 * s, 4800.0 * s], [-720.0 * s, 4800.0 * s]);
            arrow(&mut doc, [[-600.0, 0.0], [-560.0, 220.0], [-640.0, 220.0]]);
            arrow(&mut doc, [[-600.0, 4800.0], [-560.0, 4580.0], [-640.0, 4580.0]]);
            add_line(&mut doc, [-600.0 * s, 220.0 * s], [-600.0 * s, 4580.0 * s]);
            let mut t = Text::with_value("4800", Vector3::new(-420.0 * s, 2100.0 * s, 0.0));
            t.height = 130.0 * s;
            t.rotation = std::f64::consts::FRAC_PI_2;
            doc.add_entity(EntityType::Text(Box::new(t))).unwrap();

            // A stroked note between the witness lines, just above the horizontal dimension.
            let glyphs = if with_glyphs { add_t_row(&mut doc, 80.0, -15.0, 8) } else { Vec::new() };
            (doc, glyphs)
        };

        let (mut base, _) = build(false);
        let base_rep = run_structural_recovery(&mut base, &mut Recovery::default(), false, &HashSet::new());
        assert_eq!(base_rep.dimensions_recovered, 2, "{base_rep:?}");

        let (mut doc, glyphs) = build(true);
        let shield = stroked_text_shield(&doc, 1.0);
        assert_eq!(shield, glyphs.iter().copied().collect::<HashSet<_>>());
        let ends_before = line_ends(&doc);
        let rep = run_structural_recovery(&mut doc, &mut Recovery::default(), false, &shield);
        assert_eq!(rep.dimensions_recovered, base_rep.dimensions_recovered, "{rep:?}");
        assert_eq!(rep.dimension_primitives_removed, base_rep.dimension_primitives_removed, "{rep:?}");
        assert_eq!(rep.dashed_count, 0, "{rep:?}");
        let ends_after = line_ends(&doc);
        for h in &hex_set(&glyphs) {
            assert_eq!(ends_after.get(h), ends_before.get(h), "glyph stroke {h} rewritten");
        }
    }

    /// A horizontal 3600 and a vertical 4800 exploded dimension whose vertical label is an MTEXT
    /// whose baseline is given by `rotation_deg` and the DWG X axis `axis`.
    fn recover_with_vertical_mtext_label(rotation_deg: f64, axis: Option<Vector3>) -> usize {
        use acadrust::entities::{MText, Solid, Text};
        let s = 1.0_f64 / 20.0_f64;
        let mut doc = CadDocument::new();
        let arrow = |d: &mut CadDocument, pts: [[f64; 2]; 3]| {
            let v = |p: [f64; 2]| Vector3::new(p[0] * s, p[1] * s, 0.0);
            d.add_entity(EntityType::Solid(Box::new(Solid::new(v(pts[0]), v(pts[1]), v(pts[2]), v(pts[2])))))
                .unwrap();
        };
        add_line(&mut doc, [0.0, -100.0 * s], [0.0, -720.0 * s]);
        add_line(&mut doc, [3600.0 * s, -100.0 * s], [3600.0 * s, -720.0 * s]);
        arrow(&mut doc, [[0.0, -600.0], [220.0, -560.0], [220.0, -640.0]]);
        arrow(&mut doc, [[3600.0, -600.0], [3380.0, -560.0], [3380.0, -640.0]]);
        add_line(&mut doc, [220.0 * s, -600.0 * s], [3380.0 * s, -600.0 * s]);
        let mut t = Text::with_value("3600", Vector3::new(1600.0 * s, -540.0 * s, 0.0));
        t.height = 130.0 * s;
        doc.add_entity(EntityType::Text(Box::new(t))).unwrap();

        add_line(&mut doc, [-100.0 * s, 0.0], [-720.0 * s, 0.0]);
        add_line(&mut doc, [-100.0 * s, 4800.0 * s], [-720.0 * s, 4800.0 * s]);
        arrow(&mut doc, [[-600.0, 0.0], [-560.0, 220.0], [-640.0, 220.0]]);
        arrow(&mut doc, [[-600.0, 4800.0], [-560.0, 4580.0], [-640.0, 4580.0]]);
        add_line(&mut doc, [-600.0 * s, 220.0 * s], [-600.0 * s, 4580.0 * s]);
        // Same label centre as the vertical TEXT in the test above.
        let mut m = MText::new();
        m.value = "4800".into();
        m.height = 130.0 * s;
        m.insertion_point = Vector3::new(-485.0 * s, 2250.8 * s, 0.0);
        m.rotation = rotation_deg.to_radians();
        m.dwg_x_direction = axis;
        doc.add_entity(EntityType::MText(Box::new(m))).unwrap();
        run_structural_recovery(&mut doc, &mut Recovery::default(), false, &HashSet::new()).dimensions_recovered
    }

    #[test]
    fn exploded_dimensions_read_the_loaded_direction_of_mtext_labels() {
        // DXF angle and DWG X axis describe the same vertical label: both must pair up.
        let by_angle = recover_with_vertical_mtext_label(90.0, None);
        let by_axis = recover_with_vertical_mtext_label(0.0, Some(Vector3::new(0.0, 1.0, 0.0)));
        let by_reversed_axis = recover_with_vertical_mtext_label(0.0, Some(Vector3::new(0.0, -1.0, 0.0)));
        assert_eq!(by_angle, 2);
        assert_eq!(by_axis, by_angle);
        assert_eq!(by_reversed_axis, by_angle);

        // A DWG label turned 45 degrees is neither along the vertical dimension nor horizontal.
        // Reading the zero `rotation` field instead would have paired it as horizontal text.
        let (s, c) = 45_f64.to_radians().sin_cos();
        let skewed = recover_with_vertical_mtext_label(0.0, Some(Vector3::new(c, s, 0.0)));
        assert!(skewed < by_axis, "skewed={skewed} by_axis={by_axis}");
        // The angle is the fallback only when the axis carries no direction.
        assert_eq!(recover_with_vertical_mtext_label(90.0, Some(Vector3::new(0.0, 0.0, 0.0))), by_angle);
    }

    #[test]
    fn reported_text_rois_are_the_clusters_that_were_shielded_even_when_the_median_moves() {
        // Three stroked `T` rows (3.5 mm high, 2.5 mm apart) and a real 72-dash line far below.
        // With the dashes, the page's median glyph-figure span is a 2.1 mm dash, a 1.68 mm link
        // distance, and the rows are three clusters; once the dashes merge into one long line the
        // median becomes a 3.5 mm `T`, a 2.8 mm link distance, and a fresh clustering fuses the rows.
        let mut doc = CadDocument::new();
        let rows: Vec<Vec<Handle>> = (0..3).map(|r| add_t_row(&mut doc, 0.0, -6.0 * r as f64, 8)).collect();
        let dashes = add_dash_run(&mut doc, 0.0, -40.0, 72);
        let row_sets: BTreeSet<BTreeSet<String>> = rows.iter().map(|r| hex_set(r)).collect();
        let before: BTreeSet<BTreeSet<String>> =
            roi_handle_sets(&cluster_stroked_text_rois(&doc, 1.0)).into_iter().collect();
        let mut expected_before = row_sets.clone();
        expected_before.insert(hex_set(&dashes));
        assert_eq!(before, expected_before);

        let plan = StrokedTextPlan::new(&doc, 1.0);
        let shield = plan.shield();
        assert_eq!(shield, rows.iter().flatten().copied().collect::<HashSet<_>>());
        let rep = run_structural_recovery(&mut doc, &mut Recovery::default(), true, &shield);
        assert_eq!((rep.dashed_count, rep.segments_removed), (1, dashes.len()), "{rep:?}");

        // Trap check: clustering the recovered page again merges the rows.
        let refused = cluster_stroked_text_rois(&doc, 1.0);
        assert_eq!(refused.len(), 1, "{refused:?}");
        assert_eq!(refused[0].stroke_count, 48);

        // The frozen clusters come back row by row, and the merged dash run is no ROI any more.
        let after = plan.rois(&doc);
        assert_eq!(roi_handle_sets(&after).into_iter().collect::<BTreeSet<_>>(), row_sets);
        assert!(after.iter().all(|r| r.stroke_count == 16 && !r.handles_truncated), "{after:?}");
        // Same stroke count, so the rows are ordered top to bottom by their lower edge.
        let lows: Vec<f64> = after.iter().map(|r| r.bbox[1]).collect();
        assert_eq!(lows, [-12.0, -6.0, 0.0]);
    }

    #[test]
    fn stroked_text_plan_ignores_strokes_inside_block_definitions() {
        let mut doc = CadDocument::new();
        let bars: Vec<Handle> = (0..20)
            .map(|i| {
                let x = 100.0 + (i as f64) * 1.5;
                add_line_h(&mut doc, [x, 100.0], [x, 104.0])
            })
            .collect();
        let mut rec = acadrust::tables::BlockRecord::new("PDF_PLACED_1");
        rec.handle = doc.allocate_handle();
        doc.block_records.add(rec).expect("add block");
        let inner: Vec<Handle> = (0..20)
            .map(|i| {
                let x = 300.0 + (i as f64) * 1.5;
                add_line_h(&mut doc, [x, 100.0], [x, 104.0])
            })
            .collect();
        if let Some(ms) = doc.block_records.get_mut("*Model_Space") {
            ms.entity_handles.retain(|h| !inner.contains(h));
        }
        doc.block_records
            .get_mut("PDF_PLACED_1")
            .expect("block")
            .entity_handles
            .extend(inner);

        let plan = StrokedTextPlan::new(&doc, 1.0);
        assert_eq!(roi_handle_sets(&plan.rois(&doc)), vec![hex_set(&bars)]);
    }

    #[test]
    fn rois_after_recovery_keep_only_strokes_that_are_still_there_unchanged() {
        // 20 disjoint vertical bars: an open (unshielded) cluster the stages may consume.
        let build = || {
            let mut doc = CadDocument::new();
            let bars: Vec<Handle> = (0..20)
                .map(|i| {
                    let x = 100.0 + (i as f64) * 1.5;
                    add_line_h(&mut doc, [x, 100.0], [x, 104.0])
                })
                .collect();
            (doc, bars)
        };

        let (mut doc, bars) = build();
        let plan = StrokedTextPlan::new(&doc, 1.0);
        assert!(plan.shield().is_empty());
        assert_eq!(roi_handle_sets(&plan.rois(&doc)), vec![hex_set(&bars)]);

        // Eight consumed: the 12 left are still an ROI, boxed around what is left.
        doc.remove_entities(bars[12..].iter().copied());
        let rois = plan.rois(&doc);
        assert_eq!(roi_handle_sets(&rois), vec![hex_set(&bars[..12])]);
        assert_eq!(rois[0].stroke_count, 12);
        assert!((rois[0].bbox[2] - (100.0 + 11.0 * 1.5)).abs() < 1e-9, "{:?}", rois[0].bbox);

        // One more consumed: 11 strokes are below an ROI, so none is reported.
        doc.remove_entities([bars[11]]);
        assert!(plan.rois(&doc).is_empty());

        // A stroke that is still there but was redrawn is no longer the stroke that was clustered.
        let (mut moved, bars) = build();
        let plan = StrokedTextPlan::new(&moved, 1.0);
        let Some(EntityType::Line(l)) = moved.get_entity_mut(bars[0]) else {
            panic!("bar is a LINE");
        };
        l.end.y += 1.0;
        assert_eq!(roi_handle_sets(&plan.rois(&moved)), vec![hex_set(&bars[1..])]);
    }

    /// Curved glyphs as a PDF writer explodes them: rings of 24 chord LINEs (3.5 mm high), 12 per
    /// word, 1.05 mm (0.3 h) between glyphs and 3.5 mm (1 h) between the two words, plus a lone
    /// 3 mm stub 3.15 mm (0.9 h) right of the first word.
    fn add_ring_words(doc: &mut CadDocument, chords: bool) -> (Vec<Vec<Handle>>, Handle) {
        const H: f64 = 3.5;
        const N: usize = 24;
        const PER_WORD: usize = 12;
        let ring = |cx: f64, cy: f64| -> Vec<[f64; 2]> {
            (0..N)
                .map(|k| {
                    let a = std::f64::consts::TAU * k as f64 / N as f64;
                    [cx + 0.5 * H * a.cos(), cy + 0.5 * H * a.sin()]
                })
                .collect()
        };
        let words: Vec<Vec<Handle>> = [0.0, -2.0 * H]
            .into_iter()
            .map(|y| {
                (0..PER_WORD)
                    .flat_map(|g| {
                        let pts = ring(g as f64 * 1.3 * H, y);
                        if chords {
                            (0..N).map(|k| add_line_h(doc, pts[k], pts[(k + 1) % N])).collect::<Vec<_>>()
                        } else {
                            let mut pl = acadrust::entities::LwPolyline::from_points(
                                pts.iter().map(|p| acadrust::types::Vector2::new(p[0], p[1])).collect(),
                            );
                            pl.is_closed = true;
                            vec![doc.add_entity(EntityType::LwPolyline(pl)).unwrap()]
                        }
                    })
                    .collect::<Vec<Handle>>()
            })
            .collect();
        let x = (PER_WORD - 1) as f64 * 1.3 * H + 0.5 * H + 0.9 * H;
        let stub = add_line_h(doc, [x, -0.5 * H], [x, 0.5 * H - 0.5]);
        (words, stub)
    }

    #[test]
    fn text_rois_follow_glyph_figures_however_finely_curves_were_exploded() {
        for chords in [true, false] {
            let mut doc = CadDocument::new();
            let (words, stub) = add_ring_words(&mut doc, chords);
            let plan = StrokedTextPlan::new(&doc, 1.0);
            let rois: BTreeSet<BTreeSet<String>> = roi_handle_sets(&plan.rois(&doc)).into_iter().collect();
            let expected: BTreeSet<BTreeSet<String>> = words.iter().map(|w| hex_set(w)).collect();
            // A chord is a sliver of its glyph: scaled by chords, the link distance would fall to
            // the 0.5 mm floor and split every word into one ROI per ring.
            assert_eq!(rois, expected, "chords={chords}: one ROI per word");
            assert!(rois.iter().all(|r| !r.contains(&hex(stub))), "chords={chords}: lone stub pulled in");
            let shield = plan.shield();
            assert_eq!(shield, words.iter().flatten().copied().collect::<HashSet<_>>(), "chords={chords}");
            assert!(!shield.contains(&stub));
        }
    }

    #[test]
    fn untouched_page_rois_match_the_frozen_plan() {
        // Without recovery, the plan over its own page is exactly the plain clustering.
        let mut doc = CadDocument::new();
        for r in 0..3 {
            add_t_row(&mut doc, 0.0, -7.0 * r as f64, 8);
        }
        add_dash_run(&mut doc, 0.0, -40.0, 24);
        let plan = StrokedTextPlan::new(&doc, 1.0);
        assert_eq!(
            roi_handle_sets(&plan.rois(&doc)),
            roi_handle_sets(&cluster_stroked_text_rois(&doc, 1.0))
        );
        assert_eq!(plan.rois(&doc).len(), 4);
        // An empty page has no clusters and nothing to shield.
        let empty = StrokedTextPlan::new(&CadDocument::new(), 1.0);
        assert!(empty.shield().is_empty() && empty.rois(&CadDocument::new()).is_empty());
    }
}
