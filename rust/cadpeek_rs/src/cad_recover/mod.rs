//! Reusable `CadDocument -> CadDocument` geometric & structural recovery passes for vector PDFs
//! and exploded CAD drawings:
//! 1. [`dimensions`]: Exploded dimension grammar reconstruction (`DIMENSION` + `*D{n}` blocks)
//!    and dimension-driven scale consensus with bimodal multi-scale abstention.
//! 2. Collinear fragmented dashed/center-line reconstruction with transverse T-junction guards
//!    and periodic dash-gap rhythm verification.
//! 3. [`blockify`]: Repeated 2D symbol & anchor-OBB subgraph clustering ($E(2)$ isometry pose fit
//!    + 5 MDL/falsification gates) into native `BlockRecord` + `Insert` instances.
//! 4. Spatial clustering (`rstar` + `UnionFind`) of glyph-sized stroked segments into VLM OCR
//!    bounding-box ROIs when `stroked_text_suspected` is true.

pub(crate) mod block_attrib;
pub(crate) mod blockify;
pub(crate) mod dimensions;
mod placed_blocks;
pub(crate) mod shx_match;

use std::collections::{BTreeMap, HashMap};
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
}

/// Regroup verified placements first. Only ungrouped model entities enter these stages.
/// 1. Match outlined SHX strokes back to native `TEXT` via `cad-shx`.
/// 2. Re-run dimension consensus auto-scaling if SHX unlocked numeric dimension labels.
/// 3. Reconstruct exploded `DIMENSION` entities before dashed-line merging or block clustering.
/// 4. Merge collinear fragmented `DASHED` / `CENTER` lines and cluster repeated 2D symbols into
///    `BLOCK` + `INSERT` (recovering enclosed varying tags as `ATTDEF` / `ATTRIB`).
pub(crate) fn run_full_pdf_recovery_for_export(
    outcome: &mut crate::pdf_ingest::PdfExportOutcome,
    allow_auto_scale: bool,
    recovery: &mut Recovery,
) -> PdfRecoverReport {
    // Protect block members before any operation that can merge unrelated strokes.
    let expected = outcome.placement_paths.values().filter_map(|p| p.first())
        .collect::<std::collections::HashSet<_>>().len();
    let (blocks, inserts) =
        placed_blocks::restore(&mut outcome.doc, &outcome.placement_paths, recovery);
    crate::cad_trace!("cad_recover.stage", "stage" => "placements",
        "expected" => expected, "blocks" => blocks, "inserts" => inserts);
    let t_shx = std::time::Instant::now();
    let shx_rep =
        shx_match::recover_shx_stroked_text(&mut outcome.doc, outcome.scale_ratio.unwrap_or(1.0), recovery);
    crate::cad_trace!(
        "cad_recover.stage",
        "stage" => "shx_match",
        "ms" => t_shx.elapsed().as_millis() as u64,
        "texts" => shx_rep.texts_recovered,
        "strokes_removed" => shx_rep.strokes_removed
    );
    if shx_rep.texts_recovered > 0 {
        outcome.text_entities = outcome.text_entities.saturating_add(shx_rep.texts_recovered);
        if allow_auto_scale
            && outcome.scale_ratio.is_none()
            && crate::pdf_ingest::allows_dimension_scale(outcome.scale_source)
            && !outcome.is_nts
            && !outcome.is_raster_only()
        {
            let t_scale = std::time::Instant::now();
            let probe = dimensions::probe_dimension_consensus_scale(&outcome.doc);
            crate::cad_trace!(
                "cad_recover.stage",
                "stage" => "scale_reprobe",
                "ms" => t_scale.elapsed().as_millis() as u64,
                "source" => probe.source,
                "matched_dims" => probe.matched_dims
            );
            if let Some(r) = probe.ratio {
                crate::pdf_ingest::rescale_model_entities_in_place(&mut outcome.doc, r);
                outcome.scale_ratio = Some(r);
                outcome.scale_source = probe.source;
                outcome.coord_scale = r;
                outcome.doc.header.insertion_units = 4;
                crate::pdf_ingest::write_pdf_scale_provenance_xrecord(
                    &mut outcome.doc,
                    r,
                    probe.source,
                );
            } else if probe.source == "multi_scale_pdf_uncalibrated" {
                outcome.scale_source = probe.source;
            }
        }
    }
    let mut report = run_post_shx_recovery(&mut outcome.doc, shx_rep, recovery, expected == 0);
    report.source_blocks_recovered = blocks;
    report.source_inserts_recovered = inserts;
    report.source_inserts_skipped = expected.saturating_sub(inserts);
    report.blocks_recovered += blocks;
    report.inserts_recovered += inserts;
    report
}

fn run_post_shx_recovery(
    doc: &mut CadDocument,
    shx_rep: shx_match::ShxRecoverReport,
    recovery: &mut Recovery,
    infer_blocks: bool,
) -> PdfRecoverReport {
    let t_dim = std::time::Instant::now();
    let dim_rep = dimensions::recover_exploded_dimensions(doc, recovery);
    crate::cad_trace!(
        "cad_recover.stage",
        "stage" => "dimensions",
        "ms" => t_dim.elapsed().as_millis() as u64,
        "recovered" => dim_rep.dimensions_recovered
    );
    let t_dash = std::time::Instant::now();
    let dash_rep = merge_collinear_dashed_lines(doc, recovery);
    crate::cad_trace!(
        "cad_recover.stage",
        "stage" => "dashed",
        "ms" => t_dash.elapsed().as_millis() as u64,
        "merged" => dash_rep.groups_merged
    );
    let t_blk = std::time::Instant::now();
    let blk_rep = if infer_blocks {
        blockify::recover_repeated_blocks(doc, recovery)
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
        shx_texts_recovered: shx_rep.texts_recovered,
        shx_strokes_removed: shx_rep.strokes_removed,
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
pub(crate) fn merge_collinear_dashed_lines(doc: &mut CadDocument, recovery: &mut Recovery) -> DashedMergeReport {
    let mut all_lines = collect_model_lines(doc);
    all_lines.retain(|s| doc.layers.get(&s.layer).is_none_or(|layer| layer.is_plottable));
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
}

fn entity_glyph_stroke(e: &EntityType, min_len: f64, max_len: f64) -> Option<GlyphStroke> {
    match e {
        EntityType::Line(l) => {
            let len = (l.end.x - l.start.x).hypot(l.end.y - l.start.y);
            (min_len..=max_len).contains(&len).then(|| GlyphStroke {
                handle: l.common.handle,
                layer: l.common.layer.clone(),
                bbox: [
                    l.start.x.min(l.end.x),
                    l.start.y.min(l.end.y),
                    l.start.x.max(l.end.x),
                    l.start.y.max(l.end.y),
                ],
            })
        }
        EntityType::LwPolyline(p) if p.vertices.len() >= 2 => {
            let mut min_x = f64::INFINITY;
            let mut min_y = f64::INFINITY;
            let mut max_x = f64::NEG_INFINITY;
            let mut max_y = f64::NEG_INFINITY;
            for v in &p.vertices {
                min_x = min_x.min(v.location.x);
                min_y = min_y.min(v.location.y);
                max_x = max_x.max(v.location.x);
                max_y = max_y.max(v.location.y);
            }
            let span = (max_x - min_x).max(max_y - min_y);
            (span >= min_len && span <= max_len).then(|| GlyphStroke {
                handle: p.common.handle,
                layer: p.common.layer.clone(),
                bbox: [min_x, min_y, max_x, max_y],
            })
        }
        _ => None,
    }
}

/// Cluster glyph-sized vector strokes via `rstar::RTree` + `UnionFind` into tight ROI boxes.
pub(crate) fn cluster_stroked_text_rois(
    doc: &CadDocument,
    scale_ratio: f64,
) -> Vec<StrokedTextRoi> {
    let s = if scale_ratio.is_finite() && scale_ratio > 0.0 {
        scale_ratio
    } else {
        1.0
    };
    let min_len = GLYPH_STROKE_MIN_PAPER_MM * s;
    let max_len = GLYPH_STROKE_MAX_PAPER_MM * s;
    let strokes: Vec<GlyphStroke> = doc
        .entities()
        .filter_map(|e| entity_glyph_stroke(e, min_len, max_len))
        .collect();
    if strokes.len() < MIN_ROI_STROKES {
        return Vec::new();
    }
    let mut spans: Vec<f64> = strokes
        .iter()
        .map(|st| (st.bbox[2] - st.bbox[0]).max(st.bbox[3] - st.bbox[1]))
        .collect();
    let gap = (median_sorted(&mut spans) * 0.8).max(0.5 * s);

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
    let mut uf = UnionFind::new(strokes.len());
    for (i, st) in strokes.iter().enumerate() {
        let b = st.bbox;
        let env = AABB::from_corners([b[0] - gap, b[1] - gap], [b[2] + gap, b[3] + gap]);
        for other in tree.locate_in_envelope_intersecting(env) {
            if other.data > i {
                uf.union(i, other.data);
            }
        }
    }

    let mut groups: HashMap<usize, ([f64; 4], Vec<String>, BTreeMap<&str, usize>)> = HashMap::new();
    for (i, st) in strokes.iter().enumerate() {
        let root = uf.find(i);
        let b = st.bbox;
        let entry = groups
            .entry(root)
            .or_insert((b, Vec::new(), BTreeMap::new()));
        entry.0[0] = entry.0[0].min(b[0]);
        entry.0[1] = entry.0[1].min(b[1]);
        entry.0[2] = entry.0[2].max(b[2]);
        entry.0[3] = entry.0[3].max(b[3]);
        entry.1.push(format!("{:X}", st.handle.value()));
        *entry.2.entry(st.layer.as_str()).or_insert(0) += 1;
    }

    let mut rois: Vec<StrokedTextRoi> = groups
        .into_values()
        .filter(|(_, handles, _)| handles.len() >= MIN_ROI_STROKES)
        .map(|(bbox, mut handles, layer_counts)| {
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
        })
        .collect();
    rois.sort_by(|a, b| b.stroke_count.cmp(&a.stroke_count));
    rois.truncate(MAX_STROKED_TEXT_ROIS);
    rois
}

#[cfg(test)]
mod tests {
    use super::*;

    fn add_line(doc: &mut CadDocument, p0: [f64; 2], p1: [f64; 2]) {
        doc.add_entity(EntityType::Line(CadLine::from_points(
            Vector3::new(p0[0], p0[1], 0.0),
            Vector3::new(p1[0], p1[1], 0.0),
        )))
        .unwrap();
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
        let rep = merge_collinear_dashed_lines(&mut doc, &mut Recovery::default());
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
        let rep = merge_collinear_dashed_lines(&mut doc, &mut Recovery::default());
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
    fn end_to_end_stroked_shx_unlocks_scale_dims_and_valve_attribs() {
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
            d.add_entity(EntityType::Solid(Solid::new(p0, p1, p2, p2)))
                .unwrap();
        };
        let add_word = |d: &mut CadDocument, word: &str, ox: f64, oy: f64, h: f64, rot: f64| {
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
                        add_line(d, a, b);
                    }
                }
                cx += g.advance + 0.12 * h;
            }
        };

        // Exploded horizontal dimension "3600" (0 PDF text objects — pure SHX strokes!)
        add_line(&mut doc, [0.0, -100.0 * s], [0.0, -720.0 * s]);
        add_line(&mut doc, [3600.0 * s, -100.0 * s], [3600.0 * s, -720.0 * s]);
        add_arrow(&mut doc, [[0.0, -600.0], [220.0, -560.0], [220.0, -640.0]]);
        add_arrow(&mut doc, [[3600.0, -600.0], [3380.0, -560.0], [3380.0, -640.0]]);
        add_line(&mut doc, [220.0 * s, -600.0 * s], [3380.0 * s, -600.0 * s]);
        add_word(&mut doc, "3600", 1600.0 * s, -540.0 * s, 130.0 * s, 0.0);

        // Exploded vertical dimension "4800"
        add_line(&mut doc, [-100.0 * s, 0.0], [-720.0 * s, 0.0]);
        add_line(&mut doc, [-100.0 * s, 4800.0 * s], [-720.0 * s, 4800.0 * s]);
        add_arrow(&mut doc, [[-600.0, 0.0], [-560.0, 220.0], [-640.0, 220.0]]);
        add_arrow(&mut doc, [[-600.0, 4800.0], [-560.0, 4580.0], [-640.0, 4580.0]]);
        add_line(&mut doc, [-600.0 * s, 220.0 * s], [-600.0 * s, 4580.0 * s]);
        add_word(&mut doc, "4800", -420.0 * s, 2100.0 * s, 130.0 * s, std::f64::consts::FRAC_PI_2);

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
            add_word(&mut doc, tag, (vx - 160.0) * s, (vy - 40.0) * s, 80.0 * s, 0.0);
        }

        // Negative trap: 16 parallel vertical hatch ticks
        for i in 0..16 {
            let x = (1400.0 + (i as f64) * 50.0) * s;
            add_line(&mut doc, [x, 2200.0 * s], [x, 2500.0 * s]);
        }

        let mut outcome = crate::pdf_ingest::PdfExportOutcome {
            placement_paths: Default::default(),
            doc,
            page_1based: 1,
            page_count: 1,
            vector_entities: 0,
            text_entities: 0,
            raster_images: 0,
            raster_coverage_ratio: 0.0,
            has_raster_underlay: false,
            page_content: crate::pdf_ingest::PdfPageContent::Drawing,
            stroked_text_suspected: true,
            unsupported_shadings: 0,
            unsupported_patterns: 0,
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
        let rep = run_full_pdf_recovery_for_export(&mut outcome, true, &mut Recovery::default());
        assert_eq!(rep.shx_texts_recovered, 6, "{rep:?}");
        assert_eq!(outcome.scale_source, "dimension_consensus");
        assert_eq!(outcome.doc.header.insertion_units, 4);
        assert_eq!(rep.dimensions_recovered, 2, "{rep:?}");
        assert_eq!(rep.blocks_recovered, 1, "{rep:?}");
        assert_eq!(rep.inserts_recovered, 4, "{rep:?}");
        assert_eq!(rep.block_attributes_recovered, 4, "{rep:?}");
        let mut tags: Vec<String> = outcome
            .doc
            .entities()
            .filter_map(|e| cad_kernel::as_insert(e))
            .flat_map(|ins| ins.attributes.iter().map(|a| a.value.clone()))
            .collect();
        tags.sort();
        assert_eq!(tags, vec!["V-01", "V-02", "V-03", "V-04"]);
    }
}
