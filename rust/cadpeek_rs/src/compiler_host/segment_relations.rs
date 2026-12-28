//! Pure Euclidean 2D segment relation analysis (`doc.segmentRelations(opts)`):
//! - Optional bbox clipping (`Liang-Barsky`),
//! - Short-cap separation (`length <= max_cap_len`),
//! - Same-layer collinear overlap deduplication (`<= collinear_tol`),
//! - Opposite-face parallel pairing across an explicit distance band (`[min_gap, max_gap]`),
//! - Cross-layer proximity matching (`against_layers`, within `against_max_gap`).
//!
//! Completely domain-agnostic: zero hardcoded layer names or physical thickness heuristics.

use super::doc_handle::{parse_bbox_opt, parse_string_list};
use super::geometry_audit::{extract_segments, scene_bbox, FlatSegment};
use crate::scene_ir::NormalizedScene;
use crate::CadError;
use rstar::primitives::{GeomWithData, Rectangle};
use rstar::{RTree, AABB};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, HashSet};

#[derive(Debug, Clone)]
struct SegVec {
    layer: String,
    layer_low: String,
    a: [f64; 2],
    b: [f64; 2],
    ux: f64,
    uy: f64,
    len: f64,
}

#[derive(Debug, Clone)]
struct RelationsCfg {
    target_layers: HashSet<String>,
    against_layers: HashSet<String>,
    bbox: Option<[f64; 4]>,
    parallel_gap: Option<[f64; 2]>,
    max_cap_len: f64,
    collinear_tol: f64,
    cos_tol: f64,
    against_max_gap: f64,
    same_layer_only: bool,
}

#[derive(Debug, Clone, Default)]
struct LayerAccum {
    raw_count: usize,
    raw_len: f64,
    short_cap_count: usize,
    short_cap_len: f64,
    main_count: usize,
    main_len: f64,
    unique_count: usize,
    unique_len: f64,
    paired_face_len: f64,
    against_matched_len: f64,
}

struct UnionFind {
    parent: Vec<usize>,
}

impl UnionFind {
    fn new(n: usize) -> Self {
        Self {
            parent: (0..n).collect(),
        }
    }

    fn find(&mut self, mut x: usize) -> usize {
        while self.parent[x] != x {
            let p = self.parent[x];
            self.parent[x] = self.parent[p];
            x = p;
        }
        x
    }

    fn union(&mut self, a: usize, b: usize) {
        let ra = self.find(a);
        let rb = self.find(b);
        if ra != rb {
            self.parent[rb] = ra;
        }
    }
}

fn parse_nonneg_f64(opts: &Map<String, Value>, key: &str) -> Result<Option<f64>, CadError> {
    let Some(val) = opts.get(key) else {
        return Ok(None);
    };
    if val.is_null() {
        return Ok(None);
    }
    let Some(v) = val.as_f64().filter(|x| x.is_finite() && *x >= 0.0) else {
        return Err(CadError::invalid_args(format!(
            "segmentRelations: '{key}' must be a finite non-negative number"
        )));
    };
    Ok(Some(v))
}

fn parse_parallel_gap(opts: &Map<String, Value>) -> Result<Option<[f64; 2]>, CadError> {
    let Some(val) = opts.get("parallel_gap") else {
        return Ok(None);
    };
    if val.is_null() {
        return Ok(None);
    }
    let Some(arr) = val.as_array().filter(|a| a.len() == 2) else {
        return Err(CadError::invalid_args(
            "segmentRelations: 'parallel_gap' must be [min_gap, max_gap]",
        ));
    };
    let (Some(lo), Some(hi)) = (arr[0].as_f64(), arr[1].as_f64()) else {
        return Err(CadError::invalid_args(
            "segmentRelations: 'parallel_gap' entries must be numeric",
        ));
    };
    if !lo.is_finite() || !hi.is_finite() || lo < 0.0 || hi < lo {
        return Err(CadError::invalid_args(
            "segmentRelations: 'parallel_gap' requires 0 <= min_gap <= max_gap",
        ));
    }
    Ok(Some([lo, hi]))
}

fn parse_cfg(
    opts: Option<&Map<String, Value>>,
    scene: &NormalizedScene,
) -> Result<RelationsCfg, CadError> {
    let empty_map = Map::new();
    let o = opts.unwrap_or(&empty_map);
    let diag = scene_bbox(scene)
        .map(|b| (b[2] - b[0]).hypot(b[3] - b[1]))
        .filter(|d| d.is_finite() && *d > 0.0)
        .unwrap_or(1000.0);
    let default_tol = (diag * 1e-6).clamp(1e-4, 0.25);

    let target_layers: HashSet<String> =
        parse_string_list(o.get("layer").or_else(|| o.get("layers")))
            .into_iter()
            .map(|s| s.to_ascii_lowercase())
            .collect();
    let against_layers: HashSet<String> =
        parse_string_list(o.get("against_layer").or_else(|| o.get("against_layers")))
            .into_iter()
            .map(|s| s.to_ascii_lowercase())
            .collect();
    let bbox = parse_bbox_opt(o.get("bbox")).map_err(CadError::invalid_args)?;
    let parallel_gap = parse_parallel_gap(o)?;
    let max_cap_len = parse_nonneg_f64(o, "max_cap_len")?.unwrap_or(0.0);
    let collinear_tol = parse_nonneg_f64(o, "collinear_tol")?
        .filter(|&v| v > 0.0)
        .unwrap_or(default_tol);
    let angle_deg = parse_nonneg_f64(o, "angle_tol_deg")?.unwrap_or(2.0).clamp(0.01, 45.0);
    let against_max_gap = parse_nonneg_f64(o, "against_max_gap")?
        .unwrap_or_else(|| parallel_gap.map_or(collinear_tol, |g| g[1]));
    let same_layer_only = o
        .get("same_layer_only")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    Ok(RelationsCfg {
        target_layers,
        against_layers,
        bbox,
        parallel_gap,
        max_cap_len,
        collinear_tol,
        cos_tol: angle_deg.to_radians().cos(),
        against_max_gap,
        same_layer_only,
    })
}

fn clip_segment_bbox(
    a: [f64; 2],
    b: [f64; 2],
    bbox: [f64; 4],
) -> Option<([f64; 2], [f64; 2])> {
    let xmin = bbox[0].min(bbox[2]);
    let ymin = bbox[1].min(bbox[3]);
    let xmax = bbox[0].max(bbox[2]);
    let ymax = bbox[1].max(bbox[3]);
    let dx = b[0] - a[0];
    let dy = b[1] - a[1];
    let mut t0 = 0.0_f64;
    let mut t1 = 1.0_f64;
    let checks = [(-dx, a[0] - xmin), (dx, xmax - a[0]), (-dy, a[1] - ymin), (dy, ymax - a[1])];
    for (p, q) in checks {
        if p.abs() <= 1e-12 {
            if q < -1e-9 {
                return None;
            }
        } else {
            let r = q / p;
            if p < 0.0 {
                t0 = t0.max(r);
            } else {
                t1 = t1.min(r);
            }
            if t0 > t1 {
                return None;
            }
        }
    }
    let ca = [a[0] + t0 * dx, a[1] + t0 * dy];
    let cb = [a[0] + t1 * dx, a[1] + t1 * dy];
    ((cb[0] - ca[0]).hypot(cb[1] - ca[1]) > 1e-12).then_some((ca, cb))
}

fn make_seg_vec(s: &FlatSegment, bbox: Option<[f64; 4]>) -> Option<SegVec> {
    let (a, b) = match bbox {
        Some(bb) => clip_segment_bbox([s.x1, s.y1], [s.x2, s.y2], bb)?,
        None => ([s.x1, s.y1], [s.x2, s.y2]),
    };
    let dx = b[0] - a[0];
    let dy = b[1] - a[1];
    let len = dx.hypot(dy);
    if len <= 1e-12 || !len.is_finite() {
        return None;
    }
    let (ux_raw, uy_raw) = (dx / len, dy / len);
    let flip = ux_raw < -1e-12 || (ux_raw.abs() <= 1e-12 && uy_raw < 0.0);
    let (ux, uy) = if flip { (-ux_raw, -uy_raw) } else { (ux_raw, uy_raw) };
    Some(SegVec {
        layer: s.layer.clone(),
        layer_low: s.layer.to_ascii_lowercase(),
        a,
        b,
        ux,
        uy,
        len,
    })
}

fn build_rtree(segs: &[SegVec], pad: f64) -> RTree<GeomWithData<Rectangle<[f64; 2]>, usize>> {
    let items: Vec<_> = segs
        .iter()
        .enumerate()
        .map(|(idx, s)| {
            let x0 = s.a[0].min(s.b[0]) - pad;
            let y0 = s.a[1].min(s.b[1]) - pad;
            let x1 = s.a[0].max(s.b[0]) + pad;
            let y1 = s.a[1].max(s.b[1]) + pad;
            GeomWithData::new(Rectangle::from_corners([x0, y0], [x1, y1]), idx)
        })
        .collect();
    RTree::bulk_load(items)
}

fn merged_intervals(mut ivs: Vec<(f64, f64)>, bridge_gap: f64) -> Vec<(f64, f64)> {
    if ivs.is_empty() {
        return ivs;
    }
    ivs.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.total_cmp(&b.1)));
    let mut out = Vec::with_capacity(ivs.len());
    let mut cur = ivs[0];
    for (s, e) in ivs.into_iter().skip(1) {
        if s <= cur.1 + bridge_gap {
            cur.1 = cur.1.max(e);
        } else {
            out.push(cur);
            cur = (s, e);
        }
    }
    out.push(cur);
    out
}

fn sum_intervals(ivs: Vec<(f64, f64)>) -> f64 {
    merged_intervals(ivs, 0.0)
        .into_iter()
        .map(|(s, e)| (e - s).max(0.0))
        .sum()
}

fn project_to_line(p: [f64; 2], origin: [f64; 2], ux: f64, uy: f64) -> (f64, f64) {
    let dx = p[0] - origin[0];
    let dy = p[1] - origin[1];
    let along = dx * ux + dy * uy;
    let perp = (-dx * uy + dy * ux).abs();
    (along, perp)
}

fn deduplicate_collinear(main: &[SegVec], cfg: &RelationsCfg) -> Vec<SegVec> {
    if main.is_empty() {
        return Vec::new();
    }
    let tree = build_rtree(main, cfg.collinear_tol);
    let mut uf = UnionFind::new(main.len());
    for (i, si) in main.iter().enumerate() {
        let env = AABB::from_corners(
            [si.a[0].min(si.b[0]) - cfg.collinear_tol, si.a[1].min(si.b[1]) - cfg.collinear_tol],
            [si.a[0].max(si.b[0]) + cfg.collinear_tol, si.a[1].max(si.b[1]) + cfg.collinear_tol],
        );
        for entry in tree.locate_in_envelope_intersecting(env) {
            let j = entry.data;
            if j <= i || main[j].layer_low != si.layer_low {
                continue;
            }
            let sj = &main[j];
            if (si.ux * sj.ux + si.uy * sj.uy).abs() < cfg.cos_tol {
                continue;
            }
            let (ta0, pa) = project_to_line(si.a, si.a, si.ux, si.uy);
            let (ta1, _) = project_to_line(si.b, si.a, si.ux, si.uy);
            let (tb0, pb0) = project_to_line(sj.a, si.a, si.ux, si.uy);
            let (tb1, pb1) = project_to_line(sj.b, si.a, si.ux, si.uy);
            let _ = pa;
            if pb0 > cfg.collinear_tol || pb1 > cfg.collinear_tol {
                continue;
            }
            let ia = (ta0.min(ta1), ta0.max(ta1));
            let ib = (tb0.min(tb1), tb0.max(tb1));
            if ia.1 + cfg.collinear_tol >= ib.0 && ib.1 + cfg.collinear_tol >= ia.0 {
                uf.union(i, j);
            }
        }
    }

    let mut groups: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for idx in 0..main.len() {
        groups.entry(uf.find(idx)).or_default().push(idx);
    }
    let mut unique = Vec::with_capacity(groups.len());
    for (_, idxs) in groups {
        let rep_idx = idxs
            .iter()
            .copied()
            .max_by(|&a, &b| main[a].len.total_cmp(&main[b].len))
            .unwrap_or(idxs[0]);
        let rep = &main[rep_idx];
        let ivs: Vec<(f64, f64)> = idxs
            .iter()
            .map(|&idx| {
                let s = &main[idx];
                let (t0, _) = project_to_line(s.a, rep.a, rep.ux, rep.uy);
                let (t1, _) = project_to_line(s.b, rep.a, rep.ux, rep.uy);
                (t0.min(t1), t0.max(t1))
            })
            .collect();
        for (s, e) in merged_intervals(ivs, cfg.collinear_tol) {
            let len = e - s;
            if len <= 1e-12 {
                continue;
            }
            unique.push(SegVec {
                layer: rep.layer.clone(),
                layer_low: rep.layer_low.clone(),
                a: [rep.a[0] + s * rep.ux, rep.a[1] + s * rep.uy],
                b: [rep.a[0] + e * rep.ux, rep.a[1] + e * rep.uy],
                ux: rep.ux,
                uy: rep.uy,
                len,
            });
        }
    }
    unique
}

fn interval_overlap_with_band(
    u: &SegVec,
    v: &SegVec,
    min_gap: f64,
    max_gap: f64,
    cos_tol: f64,
) -> Option<(f64, f64)> {
    if (u.ux * v.ux + u.uy * v.uy).abs() < cos_tol {
        return None;
    }
    let (u0, _) = project_to_line(u.a, u.a, u.ux, u.uy);
    let (u1, _) = project_to_line(u.b, u.a, u.ux, u.uy);
    let (ulo, uhi) = (u0.min(u1), u0.max(u1));
    let (v0, p0) = project_to_line(v.a, u.a, u.ux, u.uy);
    let (v1, p1) = project_to_line(v.b, u.a, u.ux, u.uy);
    let vlo = v0.min(v1);
    let vhi = v0.max(v1);
    let o0 = ulo.max(vlo);
    let o1 = uhi.min(vhi);
    if o1 - o0 <= 1e-9 {
        return None;
    }
    let p_mid = 0.5 * (p0 + p1);
    if p_mid < min_gap || p_mid > max_gap || p0.max(p1) > max_gap + 1e-6 && p0.min(p1) < min_gap - 1e-6 {
        return None;
    }
    if p0 > max_gap + (o1 - o0) * 0.05 && p1 > max_gap + (o1 - o0) * 0.05 {
        return None;
    }
    if p_mid >= min_gap && p_mid <= max_gap {
        Some((o0 - ulo, o1 - ulo))
    } else {
        None
    }
}

fn evaluate_relations(
    unique: &[SegVec],
    against: &[SegVec],
    cfg: &RelationsCfg,
    by_layer: &mut BTreeMap<String, LayerAccum>,
) {
    let par_pad = cfg.parallel_gap.map_or(0.0, |g| g[1]);
    let unique_tree = build_rtree(unique, par_pad);
    let against_tree = build_rtree(against, cfg.against_max_gap);

    for (i, u) in unique.iter().enumerate() {
        let acc = by_layer.entry(u.layer.clone()).or_default();
        acc.unique_count += 1;
        acc.unique_len += u.len;

        if let Some([min_gap, max_gap]) = cfg.parallel_gap {
            let env = AABB::from_corners(
                [u.a[0].min(u.b[0]) - max_gap, u.a[1].min(u.b[1]) - max_gap],
                [u.a[0].max(u.b[0]) + max_gap, u.a[1].max(u.b[1]) + max_gap],
            );
            let mut ivs = Vec::new();
            for entry in unique_tree.locate_in_envelope_intersecting(env) {
                let j = entry.data;
                if j == i || (cfg.same_layer_only && unique[j].layer_low != u.layer_low) {
                    continue;
                }
                if let Some(iv) =
                    interval_overlap_with_band(u, &unique[j], min_gap, max_gap, cfg.cos_tol)
                {
                    ivs.push(iv);
                }
            }
            acc.paired_face_len += sum_intervals(ivs).min(u.len);
        }

        if !against.is_empty() {
            let env = AABB::from_corners(
                [
                    u.a[0].min(u.b[0]) - cfg.against_max_gap,
                    u.a[1].min(u.b[1]) - cfg.against_max_gap,
                ],
                [
                    u.a[0].max(u.b[0]) + cfg.against_max_gap,
                    u.a[1].max(u.b[1]) + cfg.against_max_gap,
                ],
            );
            let mut ivs = Vec::new();
            for entry in against_tree.locate_in_envelope_intersecting(env) {
                let a_seg = &against[entry.data];
                if let Some(iv) =
                    interval_overlap_with_band(u, a_seg, 0.0, cfg.against_max_gap, cfg.cos_tol)
                {
                    ivs.push(iv);
                }
            }
            acc.against_matched_len += sum_intervals(ivs).min(u.len);
        }
    }
}

fn format_layer_json(acc: &LayerAccum) -> Value {
    let dup = (acc.main_len - acc.unique_len).max(0.0);
    let unpaired = (acc.unique_len - acc.paired_face_len).max(0.0);
    let paired_centerline = 0.5 * acc.paired_face_len;
    let unmatched = (acc.unique_len - acc.against_matched_len).max(0.0);
    json!({
        "raw_count": acc.raw_count,
        "raw_len": acc.raw_len,
        "short_cap_count": acc.short_cap_count,
        "short_cap_len": acc.short_cap_len,
        "main_count": acc.main_count,
        "main_len": acc.main_len,
        "unique_count": acc.unique_count,
        "unique_len": acc.unique_len,
        "collinear_dup_len": dup,
        "paired_face_len": acc.paired_face_len,
        "paired_centerline_approx_len": paired_centerline,
        "unpaired_len": unpaired,
        "against_matched_len": acc.against_matched_len,
        "against_unmatched_len": unmatched,
    })
}

fn collect_seg_vecs(
    segs: &[FlatSegment],
    bbox: Option<[f64; 4]>,
    max_cap_len: f64,
    by_layer: Option<&mut BTreeMap<String, LayerAccum>>,
) -> Vec<SegVec> {
    let mut main_segs = Vec::with_capacity(segs.len());
    let mut acc_map = by_layer;
    for fs in segs {
        let Some(sv) = make_seg_vec(fs, bbox) else {
            continue;
        };
        if max_cap_len > 0.0 && sv.len <= max_cap_len {
            if let Some(map) = acc_map.as_deref_mut() {
                let acc = map.entry(sv.layer.clone()).or_default();
                acc.raw_count += 1;
                acc.raw_len += sv.len;
                acc.short_cap_count += 1;
                acc.short_cap_len += sv.len;
            }
        } else {
            if let Some(map) = acc_map.as_deref_mut() {
                let acc = map.entry(sv.layer.clone()).or_default();
                acc.raw_count += 1;
                acc.raw_len += sv.len;
                acc.main_count += 1;
                acc.main_len += sv.len;
            }
            main_segs.push(sv);
        }
    }
    main_segs
}

fn summarize_relations_output(
    main_segs: &[SegVec],
    against_segs: &[SegVec],
    cfg: &RelationsCfg,
    mut by_layer: BTreeMap<String, LayerAccum>,
) -> Value {
    let unique = deduplicate_collinear(main_segs, cfg);
    evaluate_relations(&unique, against_segs, cfg, &mut by_layer);

    let mut total = LayerAccum::default();
    let mut layer_rows = Map::new();
    for (name, acc) in &by_layer {
        total.raw_count += acc.raw_count;
        total.raw_len += acc.raw_len;
        total.short_cap_count += acc.short_cap_count;
        total.short_cap_len += acc.short_cap_len;
        total.main_count += acc.main_count;
        total.main_len += acc.main_len;
        total.unique_count += acc.unique_count;
        total.unique_len += acc.unique_len;
        total.paired_face_len += acc.paired_face_len;
        total.against_matched_len += acc.against_matched_len;
        layer_rows.insert(name.clone(), format_layer_json(acc));
    }

    let mut out = match format_layer_json(&total) {
        Value::Object(m) => m,
        _ => Map::new(),
    };
    out.insert("parallel_gap_applied".into(), json!(cfg.parallel_gap));
    out.insert("max_cap_len".into(), json!(cfg.max_cap_len));
    out.insert("collinear_tol".into(), json!(cfg.collinear_tol));
    out.insert("against_max_gap".into(), json!(cfg.against_max_gap));
    out.insert("by_layer".into(), Value::Object(layer_rows));
    Value::Object(out)
}

/// Entry point for `DrawingDoc.segmentRelations(opts?)`.
pub(super) fn eval_segment_relations(
    scene: &NormalizedScene,
    opts: Option<&Map<String, Value>>,
) -> Result<Value, CadError> {
    let cfg = parse_cfg(opts, scene)?;
    let target_flat = extract_segments(scene, &cfg.target_layers);
    let against_flat = if cfg.against_layers.is_empty() {
        Vec::new()
    } else {
        extract_segments(scene, &cfg.against_layers)
    };

    let mut by_layer: BTreeMap<String, LayerAccum> = BTreeMap::new();
    let main_segs = collect_seg_vecs(&target_flat, cfg.bbox, cfg.max_cap_len, Some(&mut by_layer));
    let against_segs = collect_seg_vecs(&against_flat, cfg.bbox, cfg.max_cap_len, None);
    Ok(summarize_relations_output(
        &main_segs,
        &against_segs,
        &cfg,
        by_layer,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mock_flat(handle: u64, layer: &str, a: [f64; 2], b: [f64; 2]) -> FlatSegment {
        FlatSegment {
            handle: format!("{handle:X}"),
            layer: layer.to_owned(),
            x1: a[0],
            y1: a[1],
            x2: b[0],
            y2: b[1],
            length: (b[0] - a[0]).hypot(b[1] - a[1]),
        }
    }

    #[test]
    fn separates_collinear_dups_caps_parallel_pairs_and_cross_layer_overlap() {
        let target_flat = vec![
            // Double-line band along y=0 and y=200 (len=4000), plus exact duplicate of top face
            mock_flat(1, "BAND", [0.0, 0.0], [4000.0, 0.0]),
            mock_flat(2, "BAND", [0.0, 200.0], [4000.0, 200.0]),
            mock_flat(3, "BAND", [0.0, 200.0], [4000.0, 200.0]),
            // Two short end caps <= 250
            mock_flat(4, "BAND", [0.0, 0.0], [0.0, 200.0]),
            mock_flat(5, "BAND", [4000.0, 0.0], [4000.0, 200.0]),
            // Single unpaired line (len=1500)
            mock_flat(6, "BAND", [0.0, 1000.0], [1500.0, 1000.0]),
        ];
        // Reference layer matching 2500 of the double-line band at y=-10
        let against_flat = vec![mock_flat(7, "REF", [0.0, -10.0], [2500.0, -10.0])];
        let cfg = RelationsCfg {
            target_layers: HashSet::from(["band".to_owned()]),
            against_layers: HashSet::from(["ref".to_owned()]),
            bbox: None,
            parallel_gap: Some([40.0, 350.0]),
            max_cap_len: 250.0,
            collinear_tol: 1e-2,
            cos_tol: 2.0_f64.to_radians().cos(),
            against_max_gap: 250.0,
            same_layer_only: false,
        };
        let mut by_layer = BTreeMap::new();
        let main = collect_seg_vecs(&target_flat, cfg.bbox, cfg.max_cap_len, Some(&mut by_layer));
        let against = collect_seg_vecs(&against_flat, cfg.bbox, cfg.max_cap_len, None);
        let res = summarize_relations_output(&main, &against, &cfg, by_layer);
        assert!((res["raw_len"].as_f64().unwrap() - 13_900.0).abs() < 1e-6);
        assert!((res["short_cap_len"].as_f64().unwrap() - 400.0).abs() < 1e-6);
        assert!((res["collinear_dup_len"].as_f64().unwrap() - 4_000.0).abs() < 1e-6);
        assert!((res["unique_len"].as_f64().unwrap() - 9_500.0).abs() < 1e-6);
        assert!((res["paired_face_len"].as_f64().unwrap() - 8_000.0).abs() < 1e-6);
        assert!((res["paired_centerline_approx_len"].as_f64().unwrap() - 4_000.0).abs() < 1e-6);
        assert!((res["unpaired_len"].as_f64().unwrap() - 1_500.0).abs() < 1e-6);
        // REF covers [0..2500] on both faces (y=0 gap=10, y=200 gap=210) -> 5000 on BAND faces
        assert!((res["against_matched_len"].as_f64().unwrap() - 5_000.0).abs() < 1e-6);
    }
}
