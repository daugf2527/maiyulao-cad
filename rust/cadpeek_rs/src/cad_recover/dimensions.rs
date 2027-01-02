//! Exploded dimension grammar reconstruction (`DIMENSION` + `*D{n}` blocks) and
//! dimension-driven scale consensus for flattened third-party vector PDFs.
//!
//! Recognizes CAD dimension grammars (closed filled arrowheads, open V-arrows with spine support,
//! and 45° architectural ticks paired along a single or text-split spine with witness lines and
//! measurement text), refuses single-arrow leaders, elevation marks (`▽ +3.600`), axis bubbles
//! (`①`), and bimodal multi-scale sheets, and materializes native `acadrust::entities::Dimension`
//! records while preserving through-walls.

use std::collections::HashSet;
use std::f64::consts::{FRAC_PI_2, PI, TAU};

use acadrust::entities::hatch::BoundaryEdge;
use acadrust::entities::{
    Dimension, DimensionAligned, DimensionDiameter, DimensionLinear, DimensionRadius, Solid,
};
use acadrust::tables::BlockRecord;
use acadrust::{CadDocument, Color, EntityType, Handle, Vector3};
use rstar::primitives::{GeomWithData, Rectangle};
use rstar::{RTree, AABB};

use super::{angle_diff_pi, median_sorted};

#[derive(Debug, Clone, Default)]
pub(crate) struct DimensionRecoverReport {
    pub dimensions_recovered: usize,
    pub primitives_removed: usize,
}

#[derive(Debug, Clone)]
pub(crate) struct DimensionScaleProbe {
    pub ratio: Option<f64>,
    pub source: &'static str,
    #[allow(dead_code)]
    pub matched_dims: usize,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TermKind {
    Arrow,
    ArchTick,
}

#[derive(Clone)]
struct Terminator {
    handles: Vec<Handle>,
    tip: [f64; 2],
    base: [f64; 2],
    inward_u: [f64; 2],
    size: f64,
    kind: TermKind,
    layer: String,
    color: Color,
}

#[derive(Clone)]
struct RawLine {
    handle: Handle,
    p0: [f64; 2],
    p1: [f64; 2],
    len: f64,
    theta: f64,
    layer: String,
}

#[derive(Clone)]
struct RawCircleArc {
    center: [f64; 2],
    radius: f64,
    is_full_circle: bool,
}

#[derive(Clone)]
enum ParsedDimValue {
    Linear {
        val_mm: f64,
        quant_mm: f64,
        decimals: i16,
    },
    Radial {
        val_mm: f64,
        is_diameter: bool,
        decimals: i16,
    },
}

#[derive(Clone)]
struct DimTextCand {
    handle: Handle,
    raw: String,
    center: [f64; 2],
    height: f64,
    rot: f64,
    parsed: ParsedDimValue,
}

enum CandidateGeom {
    Linear {
        from: [f64; 2],
        to: [f64; 2],
        def_pt: [f64; 2],
        axis_theta: f64,
        span_geom: f64,
        is_tick: bool,
    },
    Radial {
        center: [f64; 2],
        chord_pt: [f64; 2],
        radius_geom: f64,
        is_diameter: bool,
    },
}

struct ReconstructedCand {
    geom: CandidateGeom,
    text: DimTextCand,
    arrow_size: f64,
    layer: String,
    color: Color,
    consumed: Vec<Handle>,
    ratio_vote: f64,
    rel_tol: f64,
}

type IdxTree = RTree<GeomWithData<Rectangle<[f64; 2]>, usize>>;

struct ScenePrims {
    lines: Vec<RawLine>,
    circles: Vec<RawCircleArc>,
    texts: Vec<DimTextCand>,
    terms: Vec<Terminator>,
    line_tree: IdxTree,
    circle_tree: IdxTree,
    term_tree: IdxTree,
    sheet_bbox: [f64; 4],
    ref_size: f64,
    perp_tol: f64,
}

fn dist2d(a: [f64; 2], b: [f64; 2]) -> f64 {
    (b[0] - a[0]).hypot(b[1] - a[1])
}

fn dedup_near_vertices(raw: Vec<[f64; 2]>) -> Vec<[f64; 2]> {
    if raw.len() <= 3 {
        return raw;
    }
    let mut min_x = f64::INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    for p in &raw {
        min_x = min_x.min(p[0]);
        min_y = min_y.min(p[1]);
        max_x = max_x.max(p[0]);
        max_y = max_y.max(p[1]);
    }
    let eps = ((max_x - min_x).hypot(max_y - min_y) * 2e-3).max(1e-6);
    let mut out: Vec<[f64; 2]> = Vec::with_capacity(raw.len());
    for p in raw {
        if out.last().is_none_or(|prev| dist2d(*prev, p) > eps) {
            out.push(p);
        }
    }
    while out.len() > 3 && dist2d(out[0], out[out.len() - 1]) <= eps {
        out.pop();
    }
    out
}

fn extract_triangle_vertices(e: &EntityType) -> Option<([f64; 2], [f64; 2], [f64; 2], Handle)> {
    match e {
        EntityType::Hatch(h) => {
            if !h.is_solid || h.gradient_color.enabled || h.paths.len() != 1 {
                return None;
            }
            let bp = &h.paths[0];
            if bp.edges.len() == 1 {
                if let BoundaryEdge::Polyline(pe) = &bp.edges[0] {
                    if pe.vertices.len() > 12 {
                        return None;
                    }
                    let pts =
                        dedup_near_vertices(pe.vertices.iter().map(|v| [v.x, v.y]).collect());
                    if let [p0, p1, p2] = pts.as_slice() {
                        return Some((*p0, *p1, *p2, h.common.handle));
                    }
                }
            }
            None
        }
        EntityType::LwPolyline(lp)
            if lp.is_closed && lp.constant_width.abs() <= 1e-6 && lp.vertices.len() <= 12 =>
        {
            let pts = dedup_near_vertices(
                lp.vertices
                    .iter()
                    .map(|v| [v.location.x, v.location.y])
                    .collect(),
            );
            let [p0, p1, p2] = pts.as_slice() else {
                return None;
            };
            Some((*p0, *p1, *p2, lp.common.handle))
        }
        EntityType::Solid(s) => {
            let pts = dedup_near_vertices(vec![
                [s.first_corner.x, s.first_corner.y],
                [s.second_corner.x, s.second_corner.y],
                [s.third_corner.x, s.third_corner.y],
                [s.fourth_corner.x, s.fourth_corner.y],
            ]);
            let [p0, p1, p2] = pts.as_slice() else {
                return None;
            };
            Some((*p0, *p1, *p2, s.common.handle))
        }
        _ => None,
    }
}

struct RawTickBar {
    handle: Handle,
    mid: [f64; 2],
    len: f64,
    theta: f64,
    layer: String,
    color: Color,
}

fn extract_filled_tick_bar(e: &EntityType) -> Option<RawTickBar> {
    if let EntityType::LwPolyline(lp) = e {
        if lp.is_closed || lp.constant_width <= 0.0 || lp.vertices.len() != 2 {
            return None;
        }
        let a = [lp.vertices[0].location.x, lp.vertices[0].location.y];
        let b = [lp.vertices[1].location.x, lp.vertices[1].location.y];
        let long_len = dist2d(a, b);
        let short_w = lp.constant_width;
        if !long_len.is_finite()
            || !short_w.is_finite()
            || long_len <= 1e-5
            || !(0.02..=0.45).contains(&(short_w / long_len))
        {
            return None;
        }
        return Some(RawTickBar {
            handle: lp.common.handle,
            mid: [0.5 * (a[0] + b[0]), 0.5 * (a[1] + b[1])],
            len: long_len,
            theta: (b[1] - a[1]).atan2(b[0] - a[0]).rem_euclid(PI),
            layer: lp.common.layer.clone(),
            color: lp.common.color,
        });
    }
    let (pts, handle) = match e {
        EntityType::Hatch(h) => {
            if !h.is_solid || h.gradient_color.enabled || h.paths.len() != 1 {
                return None;
            }
            let bp = &h.paths[0];
            let [BoundaryEdge::Polyline(pe)] = bp.edges.as_slice() else {
                return None;
            };
            if pe.vertices.len() > 16 {
                return None;
            }
            (
                dedup_near_vertices(pe.vertices.iter().map(|v| [v.x, v.y]).collect()),
                h.common.handle,
            )
        }
        EntityType::Solid(s) => (
            dedup_near_vertices(vec![
                [s.first_corner.x, s.first_corner.y],
                [s.second_corner.x, s.second_corner.y],
                [s.third_corner.x, s.third_corner.y],
                [s.fourth_corner.x, s.fourth_corner.y],
            ]),
            s.common.handle,
        ),
        _ => return None,
    };
    let [p0, p1, p2, p3] = pts.as_slice() else {
        return None;
    };
    let e0 = dist2d(*p0, *p1);
    let e1 = dist2d(*p1, *p2);
    let e2 = dist2d(*p2, *p3);
    let e3 = dist2d(*p3, *p0);
    if e0.min(e1).min(e2).min(e3) <= 1e-5 {
        return None;
    }
    if (e0 - e2).abs() / e0.max(e2) > 0.18 || (e1 - e3).abs() / e1.max(e3) > 0.18 {
        return None;
    }
    let (long_len, short_w, a, b) = if e0 >= e1 {
        (0.5 * (e0 + e2), 0.5 * (e1 + e3), *p0, *p1)
    } else {
        (0.5 * (e1 + e3), 0.5 * (e0 + e2), *p1, *p2)
    };
    let ratio = short_w / long_len;
    if !(0.02..=0.45).contains(&ratio) {
        return None;
    }
    let mid = [
        0.25 * (p0[0] + p1[0] + p2[0] + p3[0]),
        0.25 * (p0[1] + p1[1] + p2[1] + p3[1]),
    ];
    let theta = (b[1] - a[1]).atan2(b[0] - a[0]).rem_euclid(PI);
    Some(RawTickBar {
        handle,
        mid,
        len: long_len,
        theta,
        layer: e.common().layer.clone(),
        color: e.common().color,
    })
}

fn resolve_filled_tick_bars(
    bars: &[RawTickBar],
    lines: &[RawLine],
    line_tree: &RTree<GeomWithData<Rectangle<[f64; 2]>, usize>>,
    ref_tol: (f64, f64),
    out: &mut Vec<Terminator>,
) {
    let (ref_size, eps) = ref_tol;
    let min_len = (0.15 * ref_size).max(eps * 3.0);
    let max_len = 4.5 * ref_size;
    for tb in bars {
        if !(min_len..=max_len).contains(&tb.len) {
            continue;
        }
        let pad = (eps * 4.0).max(tb.len * 0.65);
        let env = AABB::from_corners([tb.mid[0] - pad, tb.mid[1] - pad], [tb.mid[0] + pad, tb.mid[1] + pad]);
        let nearby: Vec<&RawLine> = line_tree
            .locate_in_envelope_intersecting(env)
            .map(|it| &lines[it.data])
            .collect();
        let touch_tol = (eps * 3.5).max(tb.len * 0.45);
        let Some(sp) = nearby.iter().copied().find(|l| {
            l.len >= 1.8 * tb.len
                && (26.0_f64.to_radians()..=64.0_f64.to_radians())
                    .contains(&angle_diff_pi(l.theta, tb.theta))
                && point_to_seg_dist(tb.mid, l.p0, l.p1) <= touch_tol
        }) else {
            continue;
        };
        let has_witness = nearby.iter().any(|w| {
            w.handle != sp.handle
                && w.len >= 0.2 * tb.len
                && (angle_diff_pi(w.theta, sp.theta) - FRAC_PI_2).abs() <= 6.0_f64.to_radians()
                && point_to_seg_dist(tb.mid, w.p0, w.p1) <= pad
        });
        if has_witness {
            out.push(Terminator {
                handles: vec![tb.handle],
                tip: tb.mid,
                base: tb.mid,
                inward_u: [sp.theta.cos(), sp.theta.sin()],
                size: tb.len * 0.75,
                kind: TermKind::ArchTick,
                layer: tb.layer.clone(),
                color: tb.color,
            });
        }
    }
}

fn classify_closed_arrow(e: &EntityType) -> Option<Terminator> {
    let (p0, p1, p2, handle) = extract_triangle_vertices(e)?;
    let verts = [p0, p1, p2];
    let lens = [dist2d(p1, p2), dist2d(p0, p2), dist2d(p0, p1)];
    // Apex vertex is opposite the shortest (base) edge for an acute CAD arrowhead.
    let (apex_idx, &base_len) = lens
        .iter()
        .enumerate()
        .min_by(|a, b| a.1.total_cmp(b.1))?;
    let leg1 = lens[(apex_idx + 1) % 3];
    let leg2 = lens[(apex_idx + 2) % 3];
    let max_leg = leg1.max(leg2);
    if base_len <= 1e-5 || max_leg <= 1e-5 || (leg1 - leg2).abs() / max_leg > 0.15 {
        return None;
    }
    let tip = verts[apex_idx];
    let b0 = verts[(apex_idx + 1) % 3];
    let b1 = verts[(apex_idx + 2) % 3];
    let base_mid = [0.5 * (b0[0] + b1[0]), 0.5 * (b0[1] + b1[1])];
    let alt = dist2d(tip, base_mid);
    if alt <= 1e-5 {
        return None;
    }
    let apex_angle_deg = 2.0 * (0.5 * base_len / alt).atan().to_degrees();
    // Standard CAD arrowheads span ~12°..42°; 90° elevation marks `▽` & 60° symbols are excluded.
    if !(6.0..=50.0).contains(&apex_angle_deg) {
        return None;
    }
    let u = [(base_mid[0] - tip[0]) / alt, (base_mid[1] - tip[1]) / alt];
    Some(Terminator {
        handles: vec![handle],
        tip,
        base: base_mid,
        inward_u: u,
        size: alt,
        kind: TermKind::Arrow,
        layer: e.common().layer.clone(),
        color: e.common().color,
    })
}

fn normalize_decimal_comma(s: &str) -> String {
    let no_space: String = s.chars().filter(|&c| c != ' ').collect();
    if !no_space.contains('.') && no_space.matches(',').count() == 1 {
        if let Some((int_p, frac_p)) = no_space.split_once(',') {
            let frac_digits = frac_p
                .trim_end_matches("mm")
                .trim_end_matches("cm")
                .trim_end_matches('m');
            if !int_p.is_empty()
                && !frac_digits.is_empty()
                && (frac_digits.len() != 3 || int_p == "0")
            {
                return format!("{int_p}.{frac_p}");
            }
        }
    }
    no_space.chars().filter(|&c| c != ',').collect()
}

fn parse_metric_number(s: &str) -> Option<(f64, f64, i16)> {
    let clean = normalize_decimal_comma(s);
    if clean.is_empty() || clean.starts_with('+') || clean.starts_with('-') || clean.starts_with('±')
    {
        return None;
    }
    let (num_part, unit_mul) = if let Some(v) = clean.strip_suffix("mm") {
        (v, 1.0)
    } else if let Some(v) = clean.strip_suffix("cm") {
        (v, 10.0)
    } else if let Some(v) = clean.strip_suffix('m') {
        (v, 1000.0)
    } else {
        (clean.as_str(), 1.0)
    };
    if num_part.is_empty() || !num_part.chars().all(|c| c.is_ascii_digit() || c == '.') {
        return None;
    }
    let val: f64 = num_part.parse().ok()?;
    if !val.is_finite() || val <= 0.0 {
        return None;
    }
    let decimals = num_part
        .split_once('.')
        .map_or(0_i16, |(_, frac)| (frac.len().min(6)) as i16);
    let quant = 10.0_f64.powi(-(decimals as i32)) * unit_mul;
    Some((val * unit_mul, quant, decimals))
}

fn parse_imperial_feet_inches(s: &str) -> Option<(f64, f64, i16)> {
    let trimmed = s.trim();
    if !trimmed.contains('\'') && !trimmed.ends_with('"') {
        return None;
    }
    if let Some((ft_raw, rest)) = trimmed.split_once('\'') {
        let ft: f64 = ft_raw.trim().parse().ok()?;
        let in_part = rest.trim().trim_start_matches('-').trim().trim_end_matches('"').trim();
        let inches: f64 = if in_part.is_empty() {
            0.0
        } else if let Some((wh, fr)) = in_part.split_once(' ') {
            let w: f64 = wh.parse().ok()?;
            let (n, d) = fr.split_once('/')?;
            w + n.parse::<f64>().ok()? / d.parse::<f64>().ok()?.max(1.0)
        } else if let Some((n, d)) = in_part.split_once('/') {
            n.parse::<f64>().ok()? / d.parse::<f64>().ok()?.max(1.0)
        } else {
            in_part.parse().ok()?
        };
        if ft >= 0.0 && inches >= 0.0 && (ft > 0.0 || inches > 0.0) {
            let total_mm = (ft * 12.0 + inches) * 25.4;
            return Some((total_mm, 25.4 * 0.25, 2));
        }
    }
    None
}

fn parse_dim_text_value(raw: &str) -> Option<ParsedDimValue> {
    let t = raw.trim();
    if t.is_empty() || t.len() > 24 || t.contains(':') || t.contains('/') && !t.contains('"') && !t.contains('\'') {
        return None;
    }
    if t.starts_with("±") || t.contains("m²") || t.contains("M2") {
        return None;
    }
    for (prefix, is_dia) in [
        ("Ø", true),
        ("ø", true),
        ("⌀", true),
        ("Φ", true),
        ("%%c", true),
        ("%%C", true),
        ("R", false),
        ("r", false),
    ] {
        if let Some(rest) = t.strip_prefix(prefix) {
            let (val_mm, _, decimals) = parse_metric_number(rest.trim())?;
            return Some(ParsedDimValue::Radial {
                val_mm,
                is_diameter: is_dia,
                decimals,
            });
        }
    }
    if let Some((val_mm, quant_mm, decimals)) =
        parse_imperial_feet_inches(t).or_else(|| parse_metric_number(t))
    {
        return Some(ParsedDimValue::Linear {
            val_mm,
            quant_mm,
            decimals,
        });
    }
    None
}

fn text_inside_axis_bubble(
    center: [f64; 2],
    h: f64,
    circles: &[RawCircleArc],
    circle_tree: &IdxTree,
) -> bool {
    let pad = 3.3 * h;
    let env = AABB::from_corners([center[0] - pad, center[1] - pad], [center[0] + pad, center[1] + pad]);
    circle_tree.locate_in_envelope_intersecting(env).any(|it| {
        let c = &circles[it.data];
        c.is_full_circle
            && c.radius >= 0.35 * h
            && c.radius <= 3.2 * h
            && dist2d(center, c.center) <= 0.65 * c.radius
    })
}

fn detect_open_arrows_and_ticks(
    ctx: (&[RawLine], &IdxTree),
    ref_eps: (f64, f64),
    claimed: &HashSet<Handle>,
    out: &mut Vec<Terminator>,
) {
    let (lines, line_tree) = ctx;
    let (ref_size, eps) = ref_eps;
    let min_s = (0.15 * ref_size).max(eps * 4.0);
    let max_s = 4.5 * ref_size;
    let short_idxs: Vec<usize> = lines
        .iter()
        .enumerate()
        .filter(|(_, l)| !claimed.contains(&l.handle) && (min_s..=max_s).contains(&l.len))
        .map(|(i, _)| i)
        .collect();
    let mut is_short = vec![false; lines.len()];
    for &idx in &short_idxs {
        is_short[idx] = true;
    }
    let mut used_short: HashSet<Handle> = HashSet::new();
    let join_r = eps * 2.5;

    // 1) Open V-arrows: 2 equal-length short legs meeting at `tip` + collinear spine support.
    for &a_idx in &short_idxs {
        let la = &lines[a_idx];
        if used_short.contains(&la.handle) {
            continue;
        }
        let mut cand_bs: Vec<usize> = Vec::new();
        for p in [la.p0, la.p1] {
            let env = AABB::from_corners([p[0] - join_r, p[1] - join_r], [p[0] + join_r, p[1] + join_r]);
            for it in line_tree.locate_in_envelope_intersecting(env) {
                let b_idx = it.data;
                if b_idx > a_idx && is_short[b_idx] && !used_short.contains(&lines[b_idx].handle) {
                    cand_bs.push(b_idx);
                }
            }
        }
        cand_bs.sort_unstable();
        cand_bs.dedup();
        for b_idx in cand_bs {
            let lb = &lines[b_idx];
            if used_short.contains(&lb.handle) || (la.len - lb.len).abs() / la.len.max(lb.len) > 0.16
            {
                continue;
            }
            let shared = [
                (la.p0, la.p1, lb.p0, lb.p1),
                (la.p0, la.p1, lb.p1, lb.p0),
                (la.p1, la.p0, lb.p0, lb.p1),
                (la.p1, la.p0, lb.p1, lb.p0),
            ]
            .into_iter()
            .find(|(ta, _, tb, _)| dist2d(*ta, *tb) <= eps * 2.5);
            let Some((ta, oa, tb, ob)) = shared else {
                continue;
            };
            let tip = [0.5 * (ta[0] + tb[0]), 0.5 * (ta[1] + tb[1])];
            let va = [(oa[0] - tip[0]) / la.len, (oa[1] - tip[1]) / la.len];
            let vb = [(ob[0] - tip[0]) / lb.len, (ob[1] - tip[1]) / lb.len];
            let open_deg = (va[0] * vb[0] + va[1] * vb[1]).clamp(-1.0, 1.0).acos().to_degrees();
            if !(16.0..=92.0).contains(&open_deg) {
                continue;
            }
            let bx = va[0] + vb[0];
            let by = va[1] + vb[1];
            let blen = bx.hypot(by);
            if blen <= 1e-6 {
                continue;
            }
            let u = [bx / blen, by / blen];
            let u_theta = u[1].atan2(u[0]).rem_euclid(PI);
            let r_sp = eps * 3.5;
            let sp_env = AABB::from_corners([tip[0] - r_sp, tip[1] - r_sp], [tip[0] + r_sp, tip[1] + r_sp]);
            let has_spine = line_tree.locate_in_envelope_intersecting(sp_env).any(|it| {
                let sp = &lines[it.data];
                sp.handle != la.handle
                    && sp.handle != lb.handle
                    && sp.len >= 1.6 * la.len
                    && angle_diff_pi(sp.theta, u_theta) <= 2.0_f64.to_radians()
                    && (dist2d(sp.p0, tip) <= eps * 3.0 || dist2d(sp.p1, tip) <= eps * 3.0)
            });
            if has_spine {
                used_short.insert(la.handle);
                used_short.insert(lb.handle);
                let base_mid = [0.5 * (oa[0] + ob[0]), 0.5 * (oa[1] + ob[1])];
                out.push(Terminator {
                    handles: vec![la.handle, lb.handle],
                    tip,
                    base: base_mid,
                    inward_u: u,
                    size: dist2d(tip, base_mid).max(0.5 * la.len),
                    kind: TermKind::Arrow,
                    layer: la.layer.clone(),
                    color: Color::ByLayer,
                });
                break;
            }
        }
    }

    // 2) Architectural 45° ticks: short slash whose midpoint sits on `Spine ∩ Witness`.
    for &s_idx in &short_idxs {
        let tk = &lines[s_idx];
        if used_short.contains(&tk.handle) {
            continue;
        }
        let mid = [0.5 * (tk.p0[0] + tk.p1[0]), 0.5 * (tk.p0[1] + tk.p1[1])];
        let r_sp = eps * 3.5;
        let sp_env = AABB::from_corners([mid[0] - r_sp, mid[1] - r_sp], [mid[0] + r_sp, mid[1] + r_sp]);
        let Some(sp) = line_tree.locate_in_envelope_intersecting(sp_env).find_map(|it| {
            let l = &lines[it.data];
            (l.handle != tk.handle
                && l.len >= 2.2 * tk.len
                && (30.0_f64.to_radians()..=60.0_f64.to_radians())
                    .contains(&angle_diff_pi(l.theta, tk.theta))
                && point_to_seg_dist(mid, l.p0, l.p1) <= eps * 3.0)
                .then_some(l)
        }) else {
            continue;
        };
        let r_w = eps * 4.0;
        let w_env = AABB::from_corners([mid[0] - r_w, mid[1] - r_w], [mid[0] + r_w, mid[1] + r_w]);
        let has_witness = line_tree.locate_in_envelope_intersecting(w_env).any(|it| {
            let w = &lines[it.data];
            w.handle != tk.handle
                && w.handle != sp.handle
                && w.len >= 1.5 * tk.len
                && (angle_diff_pi(w.theta, sp.theta) - FRAC_PI_2).abs() <= 6.0_f64.to_radians()
                && point_to_seg_dist(mid, w.p0, w.p1) <= eps * 3.5
        });
        if has_witness {
            let u = [sp.theta.cos(), sp.theta.sin()];
            out.push(Terminator {
                handles: vec![tk.handle],
                tip: mid,
                base: mid,
                inward_u: u,
                size: tk.len * 0.7,
                kind: TermKind::ArchTick,
                layer: tk.layer.clone(),
                color: Color::ByLayer,
            });
        }
    }
}

fn point_to_seg_dist(pt: [f64; 2], a: [f64; 2], b: [f64; 2]) -> f64 {
    let dx = b[0] - a[0];
    let dy = b[1] - a[1];
    let l2 = dx * dx + dy * dy;
    let t = if l2 > 1e-18 {
        (((pt[0] - a[0]) * dx + (pt[1] - a[1]) * dy) / l2).clamp(0.0, 1.0)
    } else {
        0.0
    };
    dist2d(pt, [a[0] + t * dx, a[1] + t * dy])
}

fn build_circle_tree(circles: &[RawCircleArc]) -> IdxTree {
    RTree::bulk_load(
        circles
            .iter()
            .enumerate()
            .map(|(i, c)| {
                GeomWithData::new(
                    Rectangle::from_corners(
                        [c.center[0] - c.radius, c.center[1] - c.radius],
                        [c.center[0] + c.radius, c.center[1] + c.radius],
                    ),
                    i,
                )
            })
            .collect(),
    )
}

fn build_line_tree(lines: &[RawLine]) -> IdxTree {
    RTree::bulk_load(
        lines
            .iter()
            .enumerate()
            .map(|(i, l)| {
                GeomWithData::new(
                    Rectangle::from_corners(
                        [l.p0[0].min(l.p1[0]), l.p0[1].min(l.p1[1])],
                        [l.p0[0].max(l.p1[0]), l.p0[1].max(l.p1[1])],
                    ),
                    i,
                )
            })
            .collect(),
    )
}

fn build_term_tree(terms: &[Terminator]) -> IdxTree {
    RTree::bulk_load(
        terms
            .iter()
            .enumerate()
            .map(|(i, t)| GeomWithData::new(Rectangle::from_corners(t.tip, t.tip), i))
            .collect(),
    )
}

fn grow_bbox(b: &mut [f64; 4], x: f64, y: f64) {
    b[0] = b[0].min(x);
    b[1] = b[1].min(y);
    b[2] = b[2].max(x);
    b[3] = b[3].max(y);
}

/// Entities whose handle is in `shield` are invisible to dimension grammar, so they can never be
/// consumed as a spine, witness line, terminator or label.
fn collect_scene_primitives(doc: &CadDocument, shield: &HashSet<Handle>) -> ScenePrims {
    collect_scene_primitives_from(doc.model_space_entities(), shield)
}

/// [`collect_scene_primitives`] over an arbitrary entity stream, such as one PDF sheet's layout.
fn collect_scene_primitives_from<'a>(
    entities: impl Iterator<Item = &'a EntityType>,
    shield: &HashSet<Handle>,
) -> ScenePrims {
    let mut lines = Vec::new();
    let mut circles = Vec::new();
    let mut raw_texts = Vec::new();
    let mut closed_terms = Vec::new();
    let mut tick_bars = Vec::new();
    let mut b = [f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY];

    for e in entities {
        if shield.contains(&e.common().handle) {
            continue;
        }
        if let Some(term) = classify_closed_arrow(e) {
            grow_bbox(&mut b, term.tip[0], term.tip[1]);
            closed_terms.push(term);
            continue;
        }
        if let Some(tb) = extract_filled_tick_bar(e) {
            tick_bars.push(tb);
            continue;
        }
        match e {
            EntityType::Line(l) if l.start.z.abs() <= 1e-4 && l.end.z.abs() <= 1e-4 => {
                let (p0, p1) = ([l.start.x, l.start.y], [l.end.x, l.end.y]);
                let len = dist2d(p0, p1);
                if len.is_finite() && len > 1e-5 {
                    grow_bbox(&mut b, p0[0], p0[1]);
                    grow_bbox(&mut b, p1[0], p1[1]);
                    let mut theta = (p1[1] - p0[1]).atan2(p1[0] - p0[0]).rem_euclid(PI);
                    if (PI - theta) < 0.25_f64.to_radians() {
                        theta = 0.0;
                    }
                    lines.push(RawLine {
                        handle: l.common.handle,
                        p0,
                        p1,
                        len,
                        theta,
                        layer: l.common.layer.clone(),
                    });
                }
            }
            EntityType::Circle(c) if c.radius.is_finite() && c.radius > 1e-5 => {
                grow_bbox(&mut b, c.center.x - c.radius, c.center.y - c.radius);
                grow_bbox(&mut b, c.center.x + c.radius, c.center.y + c.radius);
                circles.push(RawCircleArc {
                    center: [c.center.x, c.center.y],
                    radius: c.radius,
                    is_full_circle: true,
                });
            }
            EntityType::Arc(a) if a.radius.is_finite() && a.radius > 1e-5 => {
                grow_bbox(&mut b, a.center.x - a.radius, a.center.y - a.radius);
                grow_bbox(&mut b, a.center.x + a.radius, a.center.y + a.radius);
                circles.push(RawCircleArc {
                    center: [a.center.x, a.center.y],
                    radius: a.radius,
                    is_full_circle: false,
                });
            }
            EntityType::Text(t) if t.height.abs().is_finite() && t.height.abs() > 1e-5 => {
                let (h, rot) = (t.height.abs(), t.rotation);
                let est_w = (t.value.chars().count() as f64) * h * 0.58 * t.width_factor.max(0.4);
                let cx = t.insertion_point.x + 0.5 * est_w * rot.cos() - 0.5 * h * rot.sin();
                let cy = t.insertion_point.y + 0.5 * est_w * rot.sin() + 0.5 * h * rot.cos();
                raw_texts.push((t.common.handle, t.value.clone(), [cx, cy], h, rot));
            }
            EntityType::MText(m) if m.height.abs().is_finite() && m.height.abs() > 1e-5 => {
                let clean = crate::text_decode::strip_mtext_formatting(&m.value);
                raw_texts.push((
                    m.common.handle,
                    clean,
                    [m.insertion_point.x, m.insertion_point.y],
                    m.height.abs(),
                    cad_kernel::mtext_rotation(m),
                ));
            }
            _ => {}
        }
    }

    let circle_tree = build_circle_tree(&circles);
    let texts: Vec<DimTextCand> = raw_texts
        .into_iter()
        .filter(|(_, _, center, height, _)| {
            !text_inside_axis_bubble(*center, *height, &circles, &circle_tree)
        })
        .filter_map(|(handle, raw, center, height, rot)| {
            parse_dim_text_value(&raw).map(|parsed| DimTextCand {
                handle,
                raw,
                center,
                height,
                rot,
                parsed,
            })
        })
        .collect();
    let sheet_bbox = if b.iter().all(|v| v.is_finite()) {
        b
    } else {
        [0.0, 0.0, 10.0, 10.0]
    };
    let sheet_diag = (sheet_bbox[2] - sheet_bbox[0])
        .hypot(sheet_bbox[3] - sheet_bbox[1])
        .max(10.0);
    let mut arrow_sizes: Vec<f64> = closed_terms.iter().map(|t| t.size).collect();
    let mut text_hs: Vec<f64> = texts.iter().map(|t| t.height).collect();
    let ref_size = if !text_hs.is_empty() {
        median_sorted(&mut text_hs)
    } else if !arrow_sizes.is_empty() {
        median_sorted(&mut arrow_sizes)
    } else {
        (sheet_diag * 0.01).max(1.0)
    };
    let perp_tol = (0.04 * ref_size).max(1e-5);

    // Every linear or radial dimension candidate requires a parseable DimTextCand.
    if texts.is_empty() {
        return ScenePrims {
            lines: Vec::new(),
            circles,
            texts,
            terms: Vec::new(),
            line_tree: RTree::new(),
            circle_tree,
            term_tree: RTree::new(),
            sheet_bbox,
            ref_size,
            perp_tol,
        };
    }

    closed_terms.retain(|t| (0.12 * ref_size..=4.5 * ref_size).contains(&t.size));
    let line_tree = build_line_tree(&lines);
    let mut terms = closed_terms;
    resolve_filled_tick_bars(&tick_bars, &lines, &line_tree, (ref_size, perp_tol), &mut terms);
    let claimed: HashSet<Handle> = terms.iter().flat_map(|t| t.handles.iter().copied()).collect();
    detect_open_arrows_and_ticks((&lines, &line_tree), (ref_size, perp_tol), &claimed, &mut terms);
    let term_tree = build_term_tree(&terms);
    ScenePrims { lines, circles, texts, terms, line_tree, circle_tree, term_tree, sheet_bbox, ref_size, perp_tol }
}

fn find_witness_at_tip(
    tip: [f64; 2],
    axis_u: [f64; 2],
    axis_n: [f64; 2],
    arrow_size: f64,
    prims: &ScenePrims,
) -> (Vec<Handle>, Option<[f64; 2]>, bool) {
    let tip_u = tip[0] * axis_u[0] + tip[1] * axis_u[1];
    let tip_n = tip[0] * axis_n[0] + tip[1] * axis_n[1];
    let axis_theta = axis_u[1].atan2(axis_u[0]).rem_euclid(PI);
    let max_overshoot = 3.2 * arrow_size.max(prims.ref_size);
    let reach_tol = (prims.perp_tol * 2.5).max(0.55 * arrow_size);
    let r = reach_tol + prims.perp_tol * 3.0;
    let env = AABB::from_corners([tip[0] - r, tip[1] - r], [tip[0] + r, tip[1] + r]);
    let mut owned_handles = Vec::new();
    let mut best_origin: Option<([f64; 2], f64)> = None;
    let mut saw_any = false;

    for it in prims.line_tree.locate_in_envelope_intersecting(env) {
        let l = &prims.lines[it.data];
        if (angle_diff_pi(l.theta, axis_theta) - FRAC_PI_2).abs() > 5.0_f64.to_radians() {
            continue;
        }
        let u0 = l.p0[0] * axis_u[0] + l.p0[1] * axis_u[1];
        let u1 = l.p1[0] * axis_u[0] + l.p1[1] * axis_u[1];
        if (u0 - tip_u).abs() > prims.perp_tol * 2.5 || (u1 - tip_u).abs() > prims.perp_tol * 2.5 {
            continue;
        }
        let n0 = l.p0[0] * axis_n[0] + l.p0[1] * axis_n[1] - tip_n;
        let n1 = l.p1[0] * axis_n[0] + l.p1[1] * axis_n[1] - tip_n;
        let (n_min, n_max, p_min, p_max) = if n0 <= n1 {
            (n0, n1, l.p0, l.p1)
        } else {
            (n1, n0, l.p1, l.p0)
        };
        if n_min > reach_tol || n_max < -reach_tol {
            continue;
        }
        saw_any = true;
        let ext_pos = n_max.max(0.0);
        let ext_neg = (-n_min).max(0.0);
        let (short_over, long_ext, far_pt) = if ext_pos <= ext_neg {
            (ext_pos, ext_neg, p_min)
        } else {
            (ext_neg, ext_pos, p_max)
        };
        if short_over <= max_overshoot && long_ext >= 0.2 * arrow_size {
            owned_handles.push(l.handle);
            if best_origin.is_none_or(|(_, prev)| long_ext > prev) {
                best_origin = Some((far_pt, long_ext));
            }
        }
    }
    (owned_handles, best_origin.map(|(p, _)| p), saw_any)
}

fn for_each_in_segment_tube(
    tree: &IdxTree,
    seg: ([f64; 2], [f64; 2]),
    pad: f64,
    mut stop_on: impl FnMut(usize) -> bool,
) -> bool {
    let (a, b) = seg;
    let span = dist2d(a, b);
    let step = (8.0 * pad).max(1e-3);
    let steps = ((span / step).ceil() as usize).clamp(1, 64);
    if steps == 1 {
        let env = AABB::from_corners(
            [a[0].min(b[0]) - pad, a[1].min(b[1]) - pad],
            [a[0].max(b[0]) + pad, a[1].max(b[1]) + pad],
        );
        return tree
            .locate_in_envelope_intersecting(env)
            .any(|it| stop_on(it.data));
    }
    let mut seen = HashSet::new();
    for s in 0..steps {
        let t0 = (s as f64) / (steps as f64);
        let t1 = ((s + 1) as f64) / (steps as f64);
        let p0 = [a[0] + (b[0] - a[0]) * t0, a[1] + (b[1] - a[1]) * t0];
        let p1 = [a[0] + (b[0] - a[0]) * t1, a[1] + (b[1] - a[1]) * t1];
        let env = AABB::from_corners(
            [p0[0].min(p1[0]) - pad, p0[1].min(p1[1]) - pad],
            [p0[0].max(p1[0]) + pad, p0[1].max(p1[1]) + pad],
        );
        for it in tree.locate_in_envelope_intersecting(env) {
            if seen.insert(it.data) && stop_on(it.data) {
                return true;
            }
        }
    }
    false
}

fn verify_spine_lines(
    t1: &Terminator,
    t2: &Terminator,
    axis_u: [f64; 2],
    axis_n: [f64; 2],
    prims: &ScenePrims,
) -> Option<Vec<Handle>> {
    let u1 = t1.tip[0] * axis_u[0] + t1.tip[1] * axis_u[1];
    let u2 = t2.tip[0] * axis_u[0] + t2.tip[1] * axis_u[1];
    let span = u2 - u1;
    if span <= 1.2 * t1.size.max(t2.size) {
        return None;
    }
    let spine_n = 0.5
        * ((t1.tip[0] * axis_n[0] + t1.tip[1] * axis_n[1])
            + (t2.tip[0] * axis_n[0] + t2.tip[1] * axis_n[1]));
    let axis_theta = axis_u[1].atan2(axis_u[0]).rem_euclid(PI);
    let pad = 3.5 * t1.size.max(t2.size);
    let r = pad + prims.perp_tol * 3.0;
    let mut spine_handles = Vec::new();
    let mut covered = 0.0_f64;
    let mut touches_left = false;
    let mut touches_right = false;
    let b1_u = t1.base[0] * axis_u[0] + t1.base[1] * axis_u[1];
    let b2_u = t2.base[0] * axis_u[0] + t2.base[1] * axis_u[1];

    for_each_in_segment_tube(&prims.line_tree, (t1.tip, t2.tip), r, |line_idx| {
        let l = &prims.lines[line_idx];
        if t1.handles.contains(&l.handle) || t2.handles.contains(&l.handle) {
            return false;
        }
        if angle_diff_pi(l.theta, axis_theta) > 2.0_f64.to_radians() {
            return false;
        }
        let ln0 = l.p0[0] * axis_n[0] + l.p0[1] * axis_n[1];
        let ln1 = l.p1[0] * axis_n[0] + l.p1[1] * axis_n[1];
        if (ln0 - spine_n).abs() > prims.perp_tol * 2.0
            || (ln1 - spine_n).abs() > prims.perp_tol * 2.0
        {
            return false;
        }
        let lu0 = l.p0[0] * axis_u[0] + l.p0[1] * axis_u[1];
        let lu1 = l.p1[0] * axis_u[0] + l.p1[1] * axis_u[1];
        let (s0, s1) = if lu0 <= lu1 { (lu0, lu1) } else { (lu1, lu0) };
        if s0 < u1 - pad || s1 > u2 + pad {
            return false;
        }
        let ov = (s1.min(u2) - s0.max(u1)).max(0.0);
        if ov > prims.perp_tol || (s1 - s0) >= 0.4 * t1.size {
            covered += ov;
            spine_handles.push(l.handle);
            let near_tol = prims.perp_tol * 3.0 + 0.25 * t1.size;
            let overhang_tol = 2.6 * t1.size.max(t2.size);
            if (s0 - u1).abs() <= near_tol
                || (s0 - b1_u).abs() <= near_tol
                || (s1 - u1).abs() <= near_tol
                || (s0 <= u1 + near_tol && u1 - s0 <= overhang_tol && s1 >= u1 - near_tol)
            {
                touches_left = true;
            }
            if (s1 - u2).abs() <= near_tol
                || (s1 - b2_u).abs() <= near_tol
                || (s0 - u2).abs() <= near_tol
                || (s1 >= u2 - near_tol && s1 - u2 <= overhang_tol && s0 <= u2 + near_tol)
            {
                touches_right = true;
            }
        }
        false
    });
    if spine_handles.is_empty() || !(touches_left && touches_right) {
        return None;
    }
    let outward = (t1.inward_u[0] * axis_u[0] + t1.inward_u[1] * axis_u[1]) < 0.0;
    if !outward && covered < 0.45 * (b2_u - b1_u).max(prims.perp_tol) {
        return None;
    }
    Some(spine_handles)
}

struct LinearSpanAxis {
    u1: f64,
    u2: f64,
    spine_n: f64,
    axis_u: [f64; 2],
    axis_n: [f64; 2],
}

fn match_linear_text(
    span_ax: &LinearSpanAxis,
    prims: &ScenePrims,
    used_texts: &HashSet<Handle>,
) -> Option<usize> {
    let mid_u = 0.5 * (span_ax.u1 + span_ax.u2);
    let axis_theta = span_ax.axis_u[1].atan2(span_ax.axis_u[0]).rem_euclid(PI);
    let mut best: Option<(usize, f64)> = None;
    for (idx, tc) in prims.texts.iter().enumerate() {
        if used_texts.contains(&tc.handle) || !matches!(tc.parsed, ParsedDimValue::Linear { .. }) {
            continue;
        }
        let rot_pi = tc.rot.rem_euclid(PI);
        let aligned = angle_diff_pi(rot_pi, axis_theta) <= 14.0_f64.to_radians();
        let horiz = angle_diff_pi(rot_pi, 0.0) <= 14.0_f64.to_radians();
        if !aligned && !horiz {
            continue;
        }
        let tu = tc.center[0] * span_ax.axis_u[0] + tc.center[1] * span_ax.axis_u[1];
        let tn = tc.center[0] * span_ax.axis_n[0] + tc.center[1] * span_ax.axis_n[1];
        let dn = (tn - span_ax.spine_n).abs();
        let pad_u = 2.8 * tc.height;
        if tu < span_ax.u1 - pad_u || tu > span_ax.u2 + pad_u || dn > 3.6 * tc.height {
            continue;
        }
        let score = (tu - mid_u).abs() * 0.6 + dn;
        if best.is_none_or(|(_, prev)| score < prev) {
            best = Some((idx, score));
        }
    }
    best.map(|(i, _)| i)
}

fn collect_left_spine_rays(ti: &Terminator, prims: &ScenePrims) -> Vec<[f64; 2]> {
    let ti_th = ti.inward_u[1].atan2(ti.inward_u[0]).rem_euclid(PI);
    let r_touch = 1.6 * ti.size + prims.perp_tol * 6.0;
    let touch_env = AABB::from_corners(
        [ti.tip[0] - r_touch, ti.tip[1] - r_touch],
        [ti.tip[0] + r_touch, ti.tip[1] + r_touch],
    );
    let mut rays: Vec<[f64; 2]> = Vec::new();
    for it in prims.line_tree.locate_in_envelope_intersecting(touch_env) {
        let l = &prims.lines[it.data];
        if ti.handles.contains(&l.handle) || point_to_seg_dist(ti.tip, l.p0, l.p1) > r_touch {
            continue;
        }
        let d = angle_diff_pi(l.theta, ti_th);
        let ok = if ti.kind == TermKind::Arrow {
            d <= 14.0_f64.to_radians()
        } else {
            d <= 6.0_f64.to_radians() || (d - FRAC_PI_2).abs() <= 6.0_f64.to_radians()
        };
        if !ok {
            continue;
        }
        let (s, c) = l.theta.sin_cos();
        let u = if c > 0.0 || (c.abs() <= 1e-12 && s >= 0.0) {
            [c, s]
        } else {
            [-c, -s]
        };
        if !rays
            .iter()
            .any(|p| (p[0] * u[0] + p[1] * u[1]).clamp(-1.0, 1.0).acos() <= 1.5_f64.to_radians())
        {
            rays.push(u);
        }
    }
    rays
}

fn ray_has_linear_text(
    origin: [f64; 2],
    u_ray: [f64; 2],
    prims: &ScenePrims,
    used_texts: &HashSet<Handle>,
) -> bool {
    let n_ray = [-u_ray[1], u_ray[0]];
    let ray_th = u_ray[1].atan2(u_ray[0]).rem_euclid(PI);
    prims.texts.iter().any(|tc| {
        if used_texts.contains(&tc.handle) || !matches!(tc.parsed, ParsedDimValue::Linear { .. }) {
            return false;
        }
        let rot_pi = tc.rot.rem_euclid(PI);
        if angle_diff_pi(rot_pi, ray_th) > 16.5_f64.to_radians()
            && angle_diff_pi(rot_pi, 0.0) > 14.5_f64.to_radians()
        {
            return false;
        }
        let dx = tc.center[0] - origin[0];
        let dy = tc.center[1] - origin[1];
        let u_tc = dx * u_ray[0] + dy * u_ray[1];
        let n_tc = dx * n_ray[0] + dy * n_ray[1];
        u_tc >= -4.5 * tc.height - 3.0 * prims.perp_tol
            && n_tc.abs() <= 3.8 * tc.height + u_tc.abs() * 0.045 + 4.0 * prims.perp_tol
    })
}

fn ray_sheet_max_t(origin: [f64; 2], u_ray: [f64; 2], bbox: [f64; 4], pad: f64) -> f64 {
    let min_x = bbox[0] - pad;
    let min_y = bbox[1] - pad;
    let max_x = bbox[2] + pad;
    let max_y = bbox[3] + pad;
    let tx = if u_ray[0] > 1e-12 {
        (max_x - origin[0]) / u_ray[0]
    } else if u_ray[0] < -1e-12 {
        (min_x - origin[0]) / u_ray[0]
    } else {
        f64::INFINITY
    };
    let ty = if u_ray[1] > 1e-12 {
        (max_y - origin[1]) / u_ray[1]
    } else if u_ray[1] < -1e-12 {
        (min_y - origin[1]) / u_ray[1]
    } else {
        f64::INFINITY
    };
    tx.min(ty).max(0.0)
}

fn find_best_forward_partner(
    i: usize,
    prims: &ScenePrims,
    used_as_end: &HashSet<usize>,
    used_texts: &HashSet<Handle>,
) -> Option<(usize, f64, Vec<Handle>, usize)> {
    let ti = &prims.terms[i];
    let rays = collect_left_spine_rays(ti, prims);
    if rays.is_empty() {
        return None;
    }
    let active_rays: Vec<[f64; 2]> = rays
        .into_iter()
        .filter(|&u| ray_has_linear_text(ti.tip, u, prims, used_texts))
        .collect();
    if active_rays.is_empty() {
        return None;
    }
    let mut seen_j: HashSet<usize> = HashSet::new();
    let mut cand_js: Vec<usize> = Vec::new();
    let r_out = 8.5 * prims.ref_size + 2.0 * ti.size;
    let out_env = AABB::from_corners(
        [ti.tip[0] - r_out, ti.tip[1] - r_out],
        [ti.tip[0] + r_out, ti.tip[1] + r_out],
    );
    for it in prims.term_tree.locate_in_envelope_intersecting(out_env) {
        if seen_j.insert(it.data) {
            cand_js.push(it.data);
        }
    }
    let tile_len = (8.0 * prims.ref_size).max(1.0);
    for u_ray in &active_rays {
        let max_t = ray_sheet_max_t(ti.tip, *u_ray, prims.sheet_bbox, 4.0 * prims.ref_size);
        let steps = ((max_t / tile_len).ceil() as usize).clamp(1, 64);
        for s in 0..steps {
            let t0 = max_t * (s as f64) / (steps as f64);
            let t1 = max_t * ((s + 1) as f64) / (steps as f64);
            let p0 = [ti.tip[0] + u_ray[0] * t0, ti.tip[1] + u_ray[1] * t0];
            let p1 = [ti.tip[0] + u_ray[0] * t1, ti.tip[1] + u_ray[1] * t1];
            let w = t1 * 0.042 + 2.0 * ti.size + 4.0 * prims.perp_tol;
            let env = AABB::from_corners(
                [p0[0].min(p1[0]) - w, p0[1].min(p1[1]) - w],
                [p0[0].max(p1[0]) + w, p0[1].max(p1[1]) + w],
            );
            for it in prims.term_tree.locate_in_envelope_intersecting(env) {
                if seen_j.insert(it.data) {
                    cand_js.push(it.data);
                }
            }
        }
    }
    cand_js.sort_by(|&a, &b| {
        dist2d(ti.tip, prims.terms[a].tip).total_cmp(&dist2d(ti.tip, prims.terms[b].tip))
    });

    for j in cand_js {
        if i == j || used_as_end.contains(&j) || ti.kind != prims.terms[j].kind {
            continue;
        }
        let tj = &prims.terms[j];
        let dx = tj.tip[0] - ti.tip[0];
        let dy = tj.tip[1] - ti.tip[1];
        let is_forward = dx > prims.perp_tol * 2.0
            || (dx.abs() <= prims.perp_tol * 2.0 && dy > prims.perp_tol * 2.0);
        if !is_forward {
            continue;
        }
        let span = dx.hypot(dy);
        if span <= 1.2 * ti.size.max(tj.size) {
            continue;
        }
        let axis_u = [dx / span, dy / span];
        if ti.kind == TermKind::Arrow {
            let di = ti.inward_u[0] * axis_u[0] + ti.inward_u[1] * axis_u[1];
            let dj = tj.inward_u[0] * axis_u[0] + tj.inward_u[1] * axis_u[1];
            let inward_pair = di >= 0.98 && dj <= -0.98;
            let outward_pair = di <= -0.98 && dj >= 0.98 && span <= 8.0 * prims.ref_size;
            if !inward_pair && !outward_pair {
                continue;
            }
        } else {
            let axis_th = dy.atan2(dx).rem_euclid(PI);
            let ti_th = ti.inward_u[1].atan2(ti.inward_u[0]).rem_euclid(PI);
            let d_ang = angle_diff_pi(axis_th, ti_th);
            if d_ang > 3.5_f64.to_radians() && (d_ang - FRAC_PI_2).abs() > 3.5_f64.to_radians() {
                continue;
            }
        }
        let axis_n = [-axis_u[1], axis_u[0]];
        let ni = ti.tip[0] * axis_n[0] + ti.tip[1] * axis_n[1];
        let ui = ti.tip[0] * axis_u[0] + ti.tip[1] * axis_u[1];
        let uj = ui + span;
        let bpad = prims.perp_tol * 3.0;
        let blocked = for_each_in_segment_tube(&prims.term_tree, (ti.tip, tj.tip), bpad, |k| {
            if k == i || k == j {
                return false;
            }
            let tk = &prims.terms[k];
            let nk = tk.tip[0] * axis_n[0] + tk.tip[1] * axis_n[1];
            let uk = tk.tip[0] * axis_u[0] + tk.tip[1] * axis_u[1];
            (nk - ni).abs() <= prims.perp_tol * 2.5
                && uk > ui + prims.perp_tol * 3.5
                && uk < uj - prims.perp_tol * 3.5
        });
        if blocked {
            continue;
        }
        if let Some(sp_handles) = verify_spine_lines(ti, tj, axis_u, axis_n, prims) {
            // A parallel dimension chain can also put a tick at the end of a
            // witness line. Keep searching if that span has no measurement.
            let axis = LinearSpanAxis { u1: ui, u2: uj, spine_n: ni, axis_u, axis_n };
            if let Some(label) = match_linear_text(&axis, prims, used_texts) {
                return Some((j, span, sp_handles, label));
            }
        }
    }
    None
}

fn assemble_linear_candidates(
    prims: &ScenePrims,
    used_texts: &mut HashSet<Handle>,
    used_terms: &mut HashSet<usize>,
) -> Vec<ReconstructedCand> {
    let mut out = Vec::new();
    let n = prims.terms.len();
    let mut used_as_start: HashSet<usize> = used_terms.clone();
    let mut used_as_end: HashSet<usize> = used_terms.clone();

    for i in 0..n {
        if used_as_start.contains(&i) {
            continue;
        }
        let Some((j, span, spine_handles, txt_idx)) =
            find_best_forward_partner(i, prims, &used_as_end, used_texts)
        else {
            continue;
        };
        let t1 = &prims.terms[i];
        let t2 = &prims.terms[j];
        let axis_u = [(t2.tip[0] - t1.tip[0]) / span, (t2.tip[1] - t1.tip[1]) / span];
        let axis_n = [-axis_u[1], axis_u[0]];
        let (w1_h, orig1, saw1) = find_witness_at_tip(t1.tip, axis_u, axis_n, t1.size, prims);
        let (w2_h, orig2, saw2) = find_witness_at_tip(t2.tip, axis_u, axis_n, t2.size, prims);
        if !saw1 && !saw2 {
            continue;
        }
        let fallback_off = 0.25 * t1.size.max(1e-3);
        let from = orig1.unwrap_or([
            t1.tip[0] - axis_n[0] * fallback_off,
            t1.tip[1] - axis_n[1] * fallback_off,
        ]);
        let to = orig2.unwrap_or([
            t2.tip[0] - axis_n[0] * fallback_off,
            t2.tip[1] - axis_n[1] * fallback_off,
        ]);
        let text = prims.texts[txt_idx].clone();
        let ParsedDimValue::Linear {
            val_mm, quant_mm, ..
        } = text.parsed
        else {
            continue;
        };
        let mut consumed = Vec::new();
        if t1.kind == TermKind::Arrow {
            for &idx in &[i, j] {
                used_as_start.insert(idx);
                used_as_end.insert(idx);
                used_terms.insert(idx);
            }
            consumed.extend_from_slice(&t1.handles);
            consumed.extend_from_slice(&t2.handles);
        } else {
            for k in 0..n {
                if prims.terms[k].kind != TermKind::ArchTick {
                    continue;
                }
                if dist2d(prims.terms[k].tip, t1.tip) <= prims.perp_tol * 2.5 {
                    used_as_start.insert(k);
                    consumed.extend_from_slice(&prims.terms[k].handles);
                }
                if dist2d(prims.terms[k].tip, t2.tip) <= prims.perp_tol * 2.5 {
                    used_as_end.insert(k);
                    consumed.extend_from_slice(&prims.terms[k].handles);
                }
            }
        }
        used_texts.insert(text.handle);
        consumed.extend(spine_handles);
        consumed.extend(w1_h);
        consumed.extend(w2_h);
        consumed.push(text.handle);
        let axis_theta = axis_u[1].atan2(axis_u[0]).rem_euclid(PI);
        let rel_tol = (0.025_f64).max(0.65 * quant_mm / val_mm.max(1e-6));
        out.push(ReconstructedCand {
            geom: CandidateGeom::Linear {
                from,
                to,
                def_pt: t2.tip,
                axis_theta,
                span_geom: span,
                is_tick: t1.kind == TermKind::ArchTick,
            },
            text,
            arrow_size: 0.5 * (t1.size + t2.size),
            layer: t1.layer.clone(),
            color: t1.color,
            consumed,
            ratio_vote: val_mm / span,
            rel_tol,
        });
    }
    out
}

fn assemble_radial_candidates(
    prims: &ScenePrims,
    used_texts: &mut HashSet<Handle>,
    used_terms: &mut HashSet<usize>,
) -> Vec<ReconstructedCand> {
    let mut out = Vec::new();
    for (t_idx, tc) in prims.texts.iter().enumerate() {
        if used_texts.contains(&tc.handle) {
            continue;
        }
        let ParsedDimValue::Radial {
            val_mm,
            is_diameter,
            ..
        } = tc.parsed
        else {
            continue;
        };
        for (a_idx, term) in prims.terms.iter().enumerate() {
            if used_terms.contains(&a_idx) || term.kind != TermKind::Arrow {
                continue;
            }
            if dist2d(tc.center, term.tip) > 18.0 * tc.height.max(term.size) {
                continue;
            }
            let r_rad = prims.perp_tol * 3.5;
            let c_env = AABB::from_corners(
                [term.tip[0] - r_rad, term.tip[1] - r_rad],
                [term.tip[0] + r_rad, term.tip[1] + r_rad],
            );
            let Some(ca) = prims
                .circle_tree
                .locate_in_envelope_intersecting(c_env)
                .find_map(|it| {
                    let c = &prims.circles[it.data];
                    ((dist2d(term.tip, c.center) - c.radius).abs() <= prims.perp_tol * 3.0 && {
                        let rx = term.tip[0] - c.center[0];
                        let ry = term.tip[1] - c.center[1];
                        let rlen = rx.hypot(ry).max(1e-9);
                        (rx / rlen * term.inward_u[0] + ry / rlen * term.inward_u[1]).abs() >= 0.96
                    })
                    .then_some(c)
                })
            else {
                continue;
            };
            let l_env = AABB::from_corners(
                [term.tip[0].min(term.base[0]) - r_rad, term.tip[1].min(term.base[1]) - r_rad],
                [term.tip[0].max(term.base[0]) + r_rad, term.tip[1].max(term.base[1]) + r_rad],
            );
            let spine = prims
                .line_tree
                .locate_in_envelope_intersecting(l_env)
                .find_map(|it| {
                    let l = &prims.lines[it.data];
                    (!term.handles.contains(&l.handle)
                        && (dist2d(l.p0, term.tip) <= prims.perp_tol * 3.0
                            || dist2d(l.p0, term.base) <= prims.perp_tol * 3.0
                            || dist2d(l.p1, term.tip) <= prims.perp_tol * 3.0
                            || dist2d(l.p1, term.base) <= prims.perp_tol * 3.0)
                        && point_to_seg_dist(tc.center, l.p0, l.p1) <= 3.5 * tc.height)
                        .then_some(l)
                });
            let Some(sp) = spine else {
                continue;
            };
            used_terms.insert(a_idx);
            used_texts.insert(tc.handle);
            let mut consumed = term.handles.clone();
            consumed.push(sp.handle);
            consumed.push(tc.handle);
            let denom = if is_diameter {
                2.0 * ca.radius
            } else {
                ca.radius
            };
            out.push(ReconstructedCand {
                geom: CandidateGeom::Radial {
                    center: ca.center,
                    chord_pt: term.tip,
                    radius_geom: ca.radius,
                    is_diameter,
                },
                text: prims.texts[t_idx].clone(),
                arrow_size: term.size,
                layer: term.layer.clone(),
                color: term.color,
                consumed,
                ratio_vote: val_mm / denom.max(1e-6),
                rel_tol: 0.03,
            });
            break;
        }
    }
    out
}

fn is_standard_cad_ratio(r: f64) -> bool {
    const STD: &[f64] = &[
        1.0, 2.0, 2.5, 4.0, 5.0, 8.0, 10.0, 12.0, 15.0, 16.0, 20.0, 24.0, 25.0, 30.0, 32.0, 40.0,
        48.0, 50.0, 60.0, 64.0, 75.0, 80.0, 96.0, 100.0, 120.0, 125.0, 150.0, 192.0, 200.0, 250.0,
        300.0, 400.0, 500.0, 1000.0, 2000.0,
    ];
    STD.iter().any(|&s| (r - s).abs() / s <= 0.015)
}

fn symmetric_rel_diff(a: f64, b: f64) -> f64 {
    (a - b).abs() / a.abs().max(b.abs()).max(1e-9)
}

fn cluster_scale_votes(votes: &[(f64, f64)]) -> (Option<(f64, Vec<usize>)>, &'static str) {
    let mut order: Vec<usize> = (0..votes.len())
        .filter(|&i| {
            let (r, tol) = votes[i];
            r.is_finite() && (1e-3..=1e6).contains(&r) && tol.is_finite() && (0.0..=0.25).contains(&tol)
        })
        .collect();
    if order.is_empty() {
        return (None, "uncalibrated");
    }
    order.sort_by(|&a, &b| votes[a].0.total_cmp(&votes[b].0).then_with(|| a.cmp(&b)));
    let mut best_cluster: Vec<usize> = Vec::new();
    let mut best_ratio = 1.0_f64;
    for &ci in &order {
        let (rc, tc) = votes[ci];
        let members: Vec<usize> = order
            .iter()
            .copied()
            .filter(|&oi| {
                let (ro, to) = votes[oi];
                let tol = tc.max(to).max(0.025);
                symmetric_rel_diff(ro, rc) <= tol
            })
            .collect();
        if members.is_empty() {
            continue;
        }
        let mut r_vals: Vec<f64> = members.iter().map(|&k| votes[k].0).collect();
        let med = median_sorted(&mut r_vals);
        let better = members.len() > best_cluster.len()
            || (members.len() == best_cluster.len() && med.total_cmp(&best_ratio).is_lt());
        if better {
            best_ratio = med;
            best_cluster = members;
        }
    }
    if best_cluster.is_empty() {
        return (None, "uncalibrated");
    }
    // Preserved bimodal multi-scale thresholds: >=2 self-consistent votes (>5% from primary, within 2.5%).
    let rest: Vec<usize> = order
        .iter()
        .copied()
        .filter(|&k| symmetric_rel_diff(votes[k].0, best_ratio) > 0.05)
        .collect();
    for &idx in &rest {
        let r2 = votes[idx].0;
        let second_cnt = rest
            .iter()
            .filter(|&&k| symmetric_rel_diff(votes[k].0, r2) <= 0.025)
            .count();
        if second_cnt >= 2 {
            return (None, "multi_scale_pdf_uncalibrated");
        }
    }
    if best_cluster.len() >= 2 || is_standard_cad_ratio(best_ratio) {
        (Some((best_ratio, best_cluster)), "dimension_consensus")
    } else {
        (None, "uncalibrated")
    }
}

fn evaluate_scale_clusters(cands: &[ReconstructedCand]) -> (Option<(f64, Vec<usize>)>, &'static str) {
    let votes: Vec<(f64, f64)> = cands.iter().map(|c| (c.ratio_vote, c.rel_tol)).collect();
    cluster_scale_votes(&votes)
}

/// Probe a paper-space (`1:1 mm`) PDF `CadDocument` for unanimous dimension-driven scale consensus.
/// Refuses multi-scale sheets (`>= 2` disagreeing self-consistent dimension clusters).
pub(crate) fn probe_dimension_consensus_scale(doc: &CadDocument) -> DimensionScaleProbe {
    probe_scene_primitives(collect_scene_primitives(doc, &HashSet::new()))
}

/// [`probe_dimension_consensus_scale`] over one sheet's own entities, such as a later PDF page
/// materialized into its `Page N` layout rather than `*Model_Space` (issue #1733).
pub(crate) fn probe_dimension_consensus_scale_of<'a>(
    entities: impl Iterator<Item = &'a EntityType>,
) -> DimensionScaleProbe {
    probe_scene_primitives(collect_scene_primitives_from(entities, &HashSet::new()))
}

fn probe_scene_primitives(prims: ScenePrims) -> DimensionScaleProbe {
    let mut used_texts = HashSet::new();
    let mut used_terms = HashSet::new();
    let mut cands = assemble_linear_candidates(&prims, &mut used_texts, &mut used_terms);
    cands.extend(assemble_radial_candidates(
        &prims,
        &mut used_texts,
        &mut used_terms,
    ));
    let (res, source) = evaluate_scale_clusters(&cands);
    match res {
        Some((ratio, members)) => DimensionScaleProbe {
            ratio: Some(ratio),
            source,
            matched_dims: members.len(),
        },
        None => DimensionScaleProbe {
            ratio: None,
            source,
            matched_dims: 0,
        },
    }
}

fn allocate_dim_block(doc: &mut CadDocument, name: &str) -> Option<Handle> {
    let mut record = BlockRecord::new(name);
    record.handle = doc.allocate_handle();
    record.block_entity_handle = doc.allocate_handle();
    record.block_end_handle = doc.allocate_handle();
    record.flags.anonymous = true;
    record.units = doc.header.insertion_units;
    let h = record.handle;
    doc.block_records.add(record).ok().map(|_| h)
}

fn next_dim_block_index(doc: &CadDocument) -> usize {
    let mut idx = 1usize;
    while doc.block_records.contains(&format!("*D{idx}")) {
        idx += 1;
    }
    idx
}

fn configure_dim_styles(doc: &mut CadDocument, cands: &[ReconstructedCand]) -> bool {
    let mut arrows: Vec<f64> = cands.iter().map(|c| c.arrow_size).collect();
    let mut txts: Vec<f64> = cands.iter().map(|c| c.text.height).collect();
    let med_arrow = median_sorted(&mut arrows).max(0.1);
    let med_txt = median_sorted(&mut txts).max(0.1);
    let max_dec = cands
        .iter()
        .map(|c| match c.text.parsed {
            ParsedDimValue::Linear { decimals, .. } | ParsedDimValue::Radial { decimals, .. } => {
                decimals
            }
        })
        .max()
        .unwrap_or(0);
    let any_tick = cands.iter().any(|c| {
        matches!(
            c.geom,
            CandidateGeom::Linear {
                is_tick: true,
                ..
            }
        )
    });
    if let Some(std_style) = doc.dim_styles.get_mut("Standard") {
        std_style.dimtxt = med_txt;
        std_style.dimasz = med_arrow;
        std_style.dimdec = max_dec;
        std_style.dimexo = med_arrow * 0.35;
        std_style.dimexe = med_arrow * 0.5;
    }
    if any_tick && !doc.dim_styles.contains("PDF_TICK") {
        if let Some(mut tick_style) = doc.dim_styles.get("Standard").cloned() {
            tick_style.name = "PDF_TICK".to_string();
            tick_style.handle = doc.allocate_handle();
            tick_style.dimtsz = med_arrow * 0.5;
            tick_style.dimasz = 0.0;
            if let Err(err) = doc.dim_styles.add(tick_style) {
                crate::cad_trace!("cad_recover.add_dimstyle_failed", "error" => format!("{err}"));
            }
        }
    }
    doc.dim_styles.contains("PDF_TICK")
}

fn build_cad_dimension(cand: &ReconstructedCand, has_tick_style: bool) -> Dimension {
    let (mut dim, measured_doc, expected_mm, is_tick) = match cand.geom {
        CandidateGeom::Linear {
            from,
            to,
            def_pt,
            axis_theta,
            span_geom,
            is_tick,
        } => {
            let a = Vector3::new(from[0], from[1], 0.0);
            let b = Vector3::new(to[0], to[1], 0.0);
            let dp = Vector3::new(def_pt[0], def_pt[1], 0.0);
            let is_horiz = angle_diff_pi(axis_theta, 0.0) <= 0.5_f64.to_radians();
            let is_vert = angle_diff_pi(axis_theta, FRAC_PI_2) <= 0.5_f64.to_radians();
            let d = if is_horiz || is_vert {
                let mut lin = DimensionLinear::new(a, b);
                lin.rotation = if is_vert { FRAC_PI_2 } else { 0.0 };
                lin.definition_point = dp;
                lin.refresh_measurement();
                Dimension::Linear(lin)
            } else {
                let mut lin = DimensionLinear::new(a, b);
                lin.rotation = axis_theta.rem_euclid(TAU);
                lin.definition_point = dp;
                lin.refresh_measurement();
                Dimension::Linear(lin)
            };
            let val_mm = match cand.text.parsed {
                ParsedDimValue::Linear { val_mm, .. } => val_mm,
                ParsedDimValue::Radial { val_mm, .. } => val_mm,
            };
            let _ = DimensionAligned::new;
            (d, span_geom, val_mm, is_tick)
        }
        CandidateGeom::Radial {
            center,
            chord_pt,
            radius_geom,
            is_diameter,
        } => {
            let c = Vector3::new(center[0], center[1], 0.0);
            let p = Vector3::new(chord_pt[0], chord_pt[1], 0.0);
            let d = if is_diameter {
                let opp = Vector3::new(2.0 * center[0] - chord_pt[0], 2.0 * center[1] - chord_pt[1], 0.0);
                Dimension::Diameter(DimensionDiameter::new(p, opp))
            } else {
                Dimension::Radius(DimensionRadius::new(c, p))
            };
            let val_mm = match cand.text.parsed {
                ParsedDimValue::Radial { val_mm, .. } => val_mm,
                ParsedDimValue::Linear { val_mm, .. } => val_mm,
            };
            let geom_d = if is_diameter { 2.0 * radius_geom } else { radius_geom };
            (d, geom_d, val_mm, false)
        }
    };

    let base = dim.base_mut();
    base.text_middle_point = Vector3::new(cand.text.center[0], cand.text.center[1], 0.0);
    base.text_user_positioned = true;
    base.style_name = if is_tick && has_tick_style {
        "PDF_TICK".to_string()
    } else {
        "Standard".to_string()
    };
    base.common.layer = cand.layer.clone();
    base.common.color = cand.color;
    // When document coordinates are calibrated (within 1.5% of printed value), leave text_override
    // unset so `Dimension` carries live `<>` geometric measurement (`dimlfac == 1.0`).
    // In uncalibrated paper mode, preserve the printed string via `text_override`.
    let matches_live = (measured_doc - expected_mm).abs() / expected_mm.max(1e-6) <= 0.015
        && !cand.text.raw.contains('\'')
        && !cand.text.raw.contains('"');
    if !matches_live {
        base.set_text_override(Some(cand.text.raw.clone()));
    }
    dim
}

fn populate_dim_graphics(doc: &mut CadDocument, dim_ent: &EntityType, owner: Handle, arrow_size: f64) {
    let mut detached = match dim_ent {
        EntityType::Dimension(d) => (**d).clone(),
        _ => return,
    };
    detached.base_mut().block_name.clear();
    let mut parts = doc.explode_entity(&EntityType::Dimension(Box::new(detached)));
    if let EntityType::Dimension(d) = dim_ent {
        if let Dimension::Radius(r) = d.as_ref() {
            let delta = r.angle_vertex - r.definition_point;
            if delta.length() > 1e-6 {
                let u = delta.normalize() * arrow_size;
                let v = Vector3::new(-u.y, u.x, 0.0) * (1.0 / 6.0);
                let tip = r.definition_point;
                parts.push(EntityType::Solid(Box::new(Solid::triangle(tip, tip + u + v, tip + u - v))));
            }
        }
    }
    for mut part in parts {
        part.common_mut().handle = Handle::NULL;
        part.common_mut().owner_handle = owner;
        if let Err(err) = doc.add_entity(part) {
            crate::cad_trace!("cad_recover.add_dim_part_failed", "error" => format!("{err}"));
        }
    }
}

/// Reconstruct native `EntityType::Dimension` records + `*D{n}` anonymous display blocks from
/// exploded PDF arrowheads/ticks, spines, witness lines, and measurement text, deleting only
/// consumed dimension chaff while preserving through-walls. Entities in `shield` are left alone.
pub(crate) fn recover_exploded_dimensions(
    doc: &mut CadDocument,
    recovery: &mut super::Recovery,
    shield: &HashSet<Handle>,
) -> DimensionRecoverReport {
    let prims = collect_scene_primitives(doc, shield);
    let mut report = DimensionRecoverReport::default();
    if prims.terms.is_empty() || prims.texts.is_empty() {
        return report;
    }
    let mut used_texts = HashSet::new();
    let mut used_terms = HashSet::new();
    let mut cands = assemble_linear_candidates(&prims, &mut used_texts, &mut used_terms);
    cands.extend(assemble_radial_candidates(
        &prims,
        &mut used_texts,
        &mut used_terms,
    ));
    if cands.is_empty() {
        return report;
    }
    // Filter out outlier mis-pairings when a dominant dimension scale consensus exists.
    let (cluster_opt, source) = evaluate_scale_clusters(&cands);
    let accepted: Vec<ReconstructedCand> = if let Some((dom_r, _)) = cluster_opt {
        cands
            .into_iter()
            .filter(|c| {
                let tol = c.rel_tol.max(0.03);
                (c.ratio_vote - dom_r).abs() / dom_r <= tol
            })
            .collect()
    } else if source == "multi_scale_pdf_uncalibrated" {
        cands
    } else {
        Vec::new()
    };
    if accepted.is_empty() {
        return report;
    }

    let has_tick_style = configure_dim_styles(doc, &accepted);
    let mut doomed: HashSet<Handle> = HashSet::new();
    let mut next_idx = next_dim_block_index(doc);

    for cand in &accepted {
        let mut dim = build_cad_dimension(cand, has_tick_style);
        let bname = format!("*D{next_idx}");
        next_idx += 1;
        let Some(owner) = allocate_dim_block(doc, &bname) else {
            continue;
        };
        dim.base_mut().block_name = bname;
        let ent = EntityType::Dimension(Box::new(dim));
        populate_dim_graphics(doc, &ent, owner, cand.arrow_size);
        if let Ok(h) = doc.add_entity(ent) {
            let inputs = recovery.dimension_inputs(doc, cand.text.handle, &cand.consumed);
            recovery.derive(doc, h, inputs.iter().copied());
            report.dimensions_recovered += 1;
            doomed.extend(inputs);
        }
    }

    report.primitives_removed = doc.remove_entities(doomed).len();
    report
}

#[cfg(test)]
mod scale_cluster_tests {
    use super::*;

    #[test]
    fn cluster_scale_votes_is_symmetric_and_order_independent() {
        // Symmetric denominator & deterministic ascending tie-break regardless of input order.
        let a = [(100.0, 0.025), (102.5, 0.025), (50.0, 0.025)];
        let b = [(50.0, 0.025), (102.5, 0.025), (100.0, 0.025)];
        let c = [(102.5, 0.025), (50.0, 0.025), (100.0, 0.025)];
        let (ra, sa) = cluster_scale_votes(&a);
        let (rb, sb) = cluster_scale_votes(&b);
        let (rc, sc) = cluster_scale_votes(&c);
        assert_eq!(sa, "dimension_consensus");
        assert_eq!(sb, sa);
        assert_eq!(sc, sa);
        let va = ra.expect("cluster a").0;
        let vb = rb.expect("cluster b").0;
        let vc = rc.expect("cluster c").0;
        assert_eq!(va, 102.5); // median_sorted picks values[len / 2] (upper median)
        assert_eq!(vb, va);
        assert_eq!(vc, va);

        // Non-finite, zero, out-of-range ratios and invalid `rel_tol` values are rejected.
        let (bad_r, bad_s) = cluster_scale_votes(&[
            (f64::NAN, 0.03),
            (0.0, 0.03),
            (-10.0, 0.03),
            (100.0, f64::NAN),
            (100.0, f64::INFINITY),
            (100.0, -0.1),
            (100.0, 10.0),
        ]);
        assert!(bad_r.is_none());
        assert_eq!(bad_s, "uncalibrated");
    }

    #[test]
    fn cluster_scale_votes_detects_bimodal_sheets_and_breaks_ties_deterministically() {
        let (r, s) = cluster_scale_votes(&[(100.0, 0.025), (100.0, 0.025), (20.0, 0.025), (20.0, 0.025)]);
        assert!(r.is_none());
        assert_eq!(s, "multi_scale_pdf_uncalibrated");
        let (t1, _) = cluster_scale_votes(&[(100.0, 0.025), (50.0, 0.025)]);
        let (t2, _) = cluster_scale_votes(&[(50.0, 0.025), (100.0, 0.025)]);
        assert_eq!(t1.expect("t1").0, 50.0);
        assert_eq!(t2.expect("t2").0, 50.0);
    }
}
