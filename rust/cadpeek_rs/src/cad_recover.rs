//! Reusable `CadDocument -> CadDocument` geometric recovery passes (PR-3):
//! 1. Collinear fragmented dashed/center-line reconstruction with transverse T-junction guards
//!    and periodic dash-gap rhythm verification (safe for both vector PDFs and exploded DWGs).
//! 2. Spatial clustering (`rstar` + `UnionFind`) of glyph-sized stroked segments into VLM OCR
//!    bounding-box ROIs when `stroked_text_suspected` is true.

use std::collections::{BTreeMap, HashMap};
use std::f64::consts::PI;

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

/// Summary returned by [`merge_collinear_dashed_lines`].
#[derive(Debug, Clone, Default, Serialize)]
pub(crate) struct DashedMergeReport {
    pub groups_merged: usize,
    pub segments_removed: usize,
    pub lines_created: usize,
    pub dashed_count: usize,
    pub center_count: usize,
}

/// Clustered bounding box of suspected outlined/stroked text for VLM crop-and-OCR handoff.
#[derive(Debug, Clone, Serialize)]
pub(crate) struct StrokedTextRoi {
    pub bbox: [f64; 4],
    pub stroke_count: usize,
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
enum ColorKey {
    ByLayer,
    ByBlock,
    None,
    Index(u8),
    Rgb(u8, u8, u8),
}

fn color_key(c: &Color) -> ColorKey {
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
    for e in doc.entities() {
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

fn median_sorted(values: &mut [f64]) -> f64 {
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

fn angle_diff_pi(a: f64, b: f64) -> f64 {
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

/// Reconstruct collinear fragmented `DASHED` and `CENTER` lines inside `*Model_Space`.
/// Guards against merging parallel treads, two-segment doorway walls, or dashes crossing
/// transverse T-junction walls.
pub(crate) fn merge_collinear_dashed_lines(doc: &mut CadDocument) -> DashedMergeReport {
    // Imported dimension graphics share a nonplot layer after separation.
    // They must neither supply dash fragments nor obstruct a real dash gap.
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

    let mut lens: Vec<f64> = all_lines.iter().filter(|s| s.is_mergeable).map(|s| s.len).collect();
    let median_len = median_sorted(&mut lens);
    let perp_tol = (1e-3_f64).max(median_len * 0.01);

    let mut buckets: BTreeMap<(String, ColorKey, i16, i64), Vec<usize>> = BTreeMap::new();
    for (i, s) in all_lines.iter().enumerate() {
        if !s.is_mergeable {
            continue;
        }
        let abin = (s.theta / ANGLE_BIN_RAD).round() as i64;
        buckets
            .entry((s.layer.to_ascii_lowercase(), color_key(&s.color), s.line_weight.value(), abin))
            .or_default()
            .push(i);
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
                let d = -s.p0[0] * st + s.p0[1] * ct;
                (d, i)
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
                        ProjectedSeg { idx, t0, t1, p_start, p_end, len: s.len }
                    })
                    .collect();
                proj.sort_by(|a, b| a.t0.total_cmp(&b.t0));
                for (handles, p0, p1, ltype) in
                    split_and_classify_run(&proj, ref_seg.theta, &all_lines, &tree)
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

    for m in merges {
        ensure_linetype(doc, m.ltype);
        let mut removed = 0usize;
        for h in m.handles {
            if doc.remove_entity(h).is_some() {
                removed += 1;
            }
        }
        let mut line = CadLine::from_points(
            Vector3::new(m.p0[0], m.p0[1], 0.0),
            Vector3::new(m.p1[0], m.p1[1], 0.0),
        );
        line.common.layer = m.layer;
        line.common.color = m.color;
        line.common.line_weight = m.line_weight;
        line.common.linetype = m.ltype.to_owned();
        if doc.add_entity(EntityType::Line(line)).is_ok() {
            report.groups_merged += 1;
            report.segments_removed += removed;
            report.lines_created += 1;
            if m.ltype == "CENTER" {
                report.center_count += 1;
            } else {
                report.dashed_count += 1;
            }
        }
    }
    report
}

fn entity_glyph_stroke_bbox(e: &EntityType, min_len: f64, max_len: f64) -> Option<[f64; 4]> {
    match e {
        EntityType::Line(l) => {
            let len = (l.end.x - l.start.x).hypot(l.end.y - l.start.y);
            (min_len..=max_len).contains(&len).then_some([
                l.start.x.min(l.end.x),
                l.start.y.min(l.end.y),
                l.start.x.max(l.end.x),
                l.start.y.max(l.end.y),
            ])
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
            (span >= min_len && span <= max_len).then_some([min_x, min_y, max_x, max_y])
        }
        _ => None,
    }
}

/// Cluster glyph-sized vector strokes via `rstar::RTree` + `UnionFind` into tight ROI boxes
/// suitable for local multimodal VLM OCR cropping and `EditTransaction` text backfill.
pub(crate) fn cluster_stroked_text_rois(doc: &CadDocument, scale_ratio: f64) -> Vec<StrokedTextRoi> {
    let s = if scale_ratio.is_finite() && scale_ratio > 0.0 {
        scale_ratio
    } else {
        1.0
    };
    let min_len = GLYPH_STROKE_MIN_PAPER_MM * s;
    let max_len = GLYPH_STROKE_MAX_PAPER_MM * s;
    let bboxes: Vec<[f64; 4]> = doc
        .entities()
        .filter_map(|e| entity_glyph_stroke_bbox(e, min_len, max_len))
        .collect();
    if bboxes.len() < MIN_ROI_STROKES {
        return Vec::new();
    }
    let mut spans: Vec<f64> = bboxes
        .iter()
        .map(|b| (b[2] - b[0]).max(b[3] - b[1]))
        .collect();
    let gap = (median_sorted(&mut spans) * 0.8).max(0.5 * s);

    let items: Vec<GeomWithData<Rectangle<[f64; 2]>, usize>> = bboxes
        .iter()
        .enumerate()
        .map(|(i, b)| {
            GeomWithData::new(
                Rectangle::from_corners([b[0] - gap, b[1] - gap], [b[2] + gap, b[3] + gap]),
                i,
            )
        })
        .collect();
    let tree = RTree::bulk_load(items);
    let mut uf = UnionFind::new(bboxes.len());
    for (i, b) in bboxes.iter().enumerate() {
        let env = AABB::from_corners([b[0] - gap, b[1] - gap], [b[2] + gap, b[3] + gap]);
        for other in tree.locate_in_envelope_intersecting(env) {
            if other.data > i {
                uf.union(i, other.data);
            }
        }
    }

    let mut groups: HashMap<usize, ([f64; 4], usize)> = HashMap::new();
    for (i, b) in bboxes.iter().enumerate() {
        let root = uf.find(i);
        let entry = groups.entry(root).or_insert((*b, 0));
        entry.0[0] = entry.0[0].min(b[0]);
        entry.0[1] = entry.0[1].min(b[1]);
        entry.0[2] = entry.0[2].max(b[2]);
        entry.0[3] = entry.0[3].max(b[3]);
        entry.1 += 1;
    }

    let mut rois: Vec<StrokedTextRoi> = groups
        .into_values()
        .filter(|(_, count)| *count >= MIN_ROI_STROKES)
        .map(|(bbox, stroke_count)| StrokedTextRoi { bbox, stroke_count })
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
        // Alternating long-short CENTER line at y = 50
        let mut x = 0.0;
        for i in 0..10 {
            let len = if i % 2 == 0 { 20.0 } else { 4.0 };
            add_line(&mut doc, [x, 50.0], [x + len, 50.0]);
            x += len + 3.0;
        }
        let rep = merge_collinear_dashed_lines(&mut doc);
        assert_eq!(rep.groups_merged, 2, "{rep:?}");
        assert_eq!(rep.dashed_count, 1);
        assert_eq!(rep.center_count, 1);
        assert_eq!(rep.segments_removed, 110);
        assert_eq!(doc.entities().count(), 2);

        let lines: Vec<_> = doc.entities().filter_map(|e| match e {
            EntityType::Line(l) => Some(l),
            _ => None,
        }).collect();
        let dashed = lines.iter().find(|l| l.common.linetype == "DASHED").expect("dashed");
        assert!((dashed.start.x - 0.0).abs() < 1e-9 && (dashed.end.x - 1495.0).abs() < 1e-9);
    }

    #[test]
    fn negative_cases_never_merge_treads_doorway_walls_or_transverse_junctions() {
        let mut doc = CadDocument::new();
        // 1. Parallel staircase treads (different perpendicular offsets)
        for i in 0..8 {
            let y = i as f64 * 300.0;
            add_line(&mut doc, [0.0, y], [1200.0, y]);
        }
        // 2. Two collinear wall segments separated by a doorway
        add_line(&mut doc, [0.0, 5000.0], [2000.0, 5000.0]);
        add_line(&mut doc, [2900.0, 5000.0], [5000.0, 5000.0]);
        // 3. Dashed line split by a transverse wall right in the middle gap
        for i in 0..4 {
            let x0 = i as f64 * 15.0;
            add_line(&mut doc, [x0, 9000.0], [x0 + 10.0, 9000.0]);
        }
        add_line(&mut doc, [57.5, 8950.0], [57.5, 9050.0]); // transverse wall in gap
        for i in 4..8 {
            let x0 = i as f64 * 15.0;
            add_line(&mut doc, [x0, 9000.0], [x0 + 10.0, 9000.0]);
        }
        let rep = merge_collinear_dashed_lines(&mut doc);
        // The two halves of #3 may each merge independently (4+4), but must NOT bridge x=57.5!
        let crosses_wall = doc.entities().any(|e| match e {
            EntityType::Line(l) => {
                (l.start.y - 9000.0).abs() < 1e-6 && l.start.x < 57.5 && l.end.x > 57.5
            }
            _ => false,
        });
        assert!(!crosses_wall, "merged line must NOT cross transverse wall!");
        assert_eq!(rep.dashed_count, 2, "only the two uncrossed halves should merge: {rep:?}");
        // Treads (8) and doorway wall pair (2) must remain untouched.
        assert_eq!(
            doc.entities().filter(|e| matches!(e, EntityType::Line(l) if (l.start.y - 5000.0).abs() < 1e-6)).count(),
            2
        );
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
        assert!(rois[0].bbox[0] <= 100.0 && rois[0].bbox[2] >= 128.0);
    }
}
