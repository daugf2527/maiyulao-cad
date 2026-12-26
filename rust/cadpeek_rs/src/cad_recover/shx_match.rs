//! Pure-Rust geometric SHX stroked-text recovery powered by `cad-shx` glyph strokes.
//!
//! Runs *before* exploded dimension consensus and blockification so outlined engineering text
//! (`simplex.shx`, `romans.shx`, `txt.shx`, etc. — plus any installed single-stroke `.shx` fonts
//! from `ShxFontRegistry`) becomes native `TEXT` entities with zero OCR hallucination.
//!
//! False-positive safeguards:
//! - Excludes glyph-sized strokes touching long geometry (`max_span > 1.5 * max_len`).
//! - Clusters strokes only when segments physically touch or intersect within `0.04 * span`.
//! - Requires contiguous baseline runs (`>= 2` chars, 100% matched, `>= 1` true 2D glyph, mean
//!   bidirectional Hausdorff `<= 0.075`) so parallel hatch ticks never turn into `"1111"`.

use std::collections::{HashMap, HashSet};
use std::f64::consts::{FRAC_PI_2, TAU};
use std::sync::OnceLock;

use acadrust::entities::Text;
use acadrust::{CadDocument, Color, EntityType, Handle, Vector3};
use petgraph::unionfind::UnionFind;
use rstar::primitives::{GeomWithData, Rectangle};
use rstar::{RTree, AABB};

const MIN_STROKE_PAPER_MM: f64 = 0.005;
const MAX_STROKE_PAPER_MM: f64 = 8.0;
const MAX_CELL_PRIMS: usize = 256;
const MAX_CLUSTER_NEIGHBORS: usize = 32;
const MAX_2D_HAUSDORFF: f64 = 0.085;
const MAX_RUN_MEAN_HAUSDORFF: f64 = 0.075;
const MAX_ANGLE_HIST_L1: f64 = 0.38;
const TEMPLATE_SAMPLE_STEP: f64 = 0.05;
const MAX_TEMPLATE_PTS: usize = 48;

const CHARSET: &str = "0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz+-.:/()%°±ØΦ";
const EXTRA_SHX_FONTS: &[&str] = &[
    "txt", "simplex", "romans", "isocp", "monotxt", "gbenor", "tssdeng",
];

#[derive(Debug, Clone, Default)]
pub(crate) struct ShxRecoverReport {
    pub texts_recovered: usize,
    pub strokes_removed: usize,
}

#[derive(Clone)]
struct GlyphTemplate {
    ch: char,
    raw_aspect: f64,
    is_2d: bool,
    norm_pts: Vec<[f64; 2]>,
    angle_hist: [f64; 4],
}

#[derive(Clone)]
struct StrokePrim {
    handle: Handle,
    layer: String,
    color: Color,
    bbox: [f64; 4],
    span: f64,
    segs: Vec<([f64; 2], [f64; 2])>,
}

struct Cell {
    prim_idxs: Vec<usize>,
    layer: String,
    color: Color,
    x0: f64,
    y0: f64,
    x1: f64,
    y1: f64,
    w: f64,
    h: f64,
    segs: Vec<([f64; 2], [f64; 2])>,
}

#[derive(Clone)]
struct MatchedChar {
    ch: char,
    hausdorff: f64,
    is_2d: bool,
    narrow_ambiguous: bool,
}

fn seg_dist_pt(p: [f64; 2], a: [f64; 2], b: [f64; 2]) -> f64 {
    let dx = b[0] - a[0];
    let dy = b[1] - a[1];
    let l2 = dx * dx + dy * dy;
    if l2 <= 1e-18 {
        return (p[0] - a[0]).hypot(p[1] - a[1]);
    }
    let t = (((p[0] - a[0]) * dx + (p[1] - a[1]) * dy) / l2).clamp(0.0, 1.0);
    (p[0] - (a[0] + t * dx)).hypot(p[1] - (a[1] + t * dy))
}

fn orient2d_fast(a: [f64; 2], b: [f64; 2], c: [f64; 2]) -> f64 {
    (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0])
}

fn segments_min_dist(a: ([f64; 2], [f64; 2]), b: ([f64; 2], [f64; 2])) -> f64 {
    let (a0, a1) = a;
    let (b0, b1) = b;
    let o1 = orient2d_fast(a0, a1, b0);
    let o2 = orient2d_fast(a0, a1, b1);
    let o3 = orient2d_fast(b0, b1, a0);
    let o4 = orient2d_fast(b0, b1, a1);
    if ((o1 > 0.0 && o2 < 0.0) || (o1 < 0.0 && o2 > 0.0))
        && ((o3 > 0.0 && o4 < 0.0) || (o3 < 0.0 && o4 > 0.0))
    {
        return 0.0;
    }
    seg_dist_pt(a0, b0, b1)
        .min(seg_dist_pt(a1, b0, b1))
        .min(seg_dist_pt(b0, a0, a1))
        .min(seg_dist_pt(b1, a0, a1))
}

fn densify_segs(segs: &[([f64; 2], [f64; 2])], step: f64) -> Vec<[f64; 2]> {
    let mut pts = Vec::new();
    for &(a, b) in segs {
        let len = (b[0] - a[0]).hypot(b[1] - a[1]);
        let n = ((len / step).ceil() as usize).clamp(1, 16);
        for k in 0..=n {
            let t = (k as f64) / (n as f64);
            pts.push([a[0] + t * (b[0] - a[0]), a[1] + t * (b[1] - a[1])]);
        }
    }
    if pts.len() > MAX_TEMPLATE_PTS {
        let stride = (pts.len() as f64) / (MAX_TEMPLATE_PTS as f64);
        pts = (0..MAX_TEMPLATE_PTS)
            .map(|i| pts[((i as f64) * stride).floor() as usize])
            .collect();
    }
    pts
}

fn angle_histogram(segs: &[([f64; 2], [f64; 2])]) -> [f64; 4] {
    let mut h = [0.0_f64; 4];
    for &(a, b) in segs {
        let dx = b[0] - a[0];
        let dy = b[1] - a[1];
        let len = dx.hypot(dy);
        if len <= 1e-9 {
            continue;
        }
        let ang = dy.atan2(dx).rem_euclid(std::f64::consts::PI);
        let bin = (((ang + std::f64::consts::PI / 8.0) / (std::f64::consts::PI / 4.0)).floor()
            as usize)
            % 4;
        h[bin] += len;
    }
    let sum: f64 = h.iter().sum();
    if sum > 1e-9 {
        for v in &mut h {
            *v /= sum;
        }
    }
    h
}

fn build_template(ch: char, polylines: Vec<cad_shx::ShxStroke>) -> Option<GlyphTemplate> {
    let mut segs = Vec::new();
    let (mut x0, mut y0, mut x1, mut y1) =
        (f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY);
    for pl in polylines {
        for w in pl.windows(2) {
            let a = [w[0].0, w[0].1];
            let b = [w[1].0, w[1].1];
            if !a[0].is_finite() || !a[1].is_finite() || !b[0].is_finite() || !b[1].is_finite() {
                continue;
            }
            if (b[0] - a[0]).hypot(b[1] - a[1]) <= 1e-6 {
                continue;
            }
            x0 = x0.min(a[0]).min(b[0]);
            y0 = y0.min(a[1]).min(b[1]);
            x1 = x1.max(a[0]).max(b[0]);
            y1 = y1.max(a[1]).max(b[1]);
            segs.push((a, b));
        }
    }
    if segs.is_empty() {
        return None;
    }
    let raw_w = (x1 - x0).max(0.0);
    let raw_h = (y1 - y0).max(0.0);
    let is_2d = raw_w >= 0.22 && raw_h >= 0.45;
    if !is_2d {
        return None;
    }
    let raw_aspect = raw_w / raw_h.max(1e-6);
    let raw_pts = densify_segs(&segs, TEMPLATE_SAMPLE_STEP);
    let norm_pts = raw_pts
        .into_iter()
        .map(|p| [(p[0] - x0) / raw_w, (p[1] - y0) / raw_h])
        .collect();
    Some(GlyphTemplate {
        ch,
        raw_aspect,
        is_2d,
        norm_pts,
        angle_hist: angle_histogram(&segs),
    })
}

fn builtin_templates() -> &'static [GlyphTemplate] {
    static BANK: OnceLock<Vec<GlyphTemplate>> = OnceLock::new();
    BANK.get_or_init(|| {
        let mut out = Vec::new();
        for ch in CHARSET.chars() {
            if let Some(g) = cad_shx::builtin_shx::decode_builtin_char(ch, 1.0, 1.0) {
                if let Some(t) = build_template(ch, g.polylines) {
                    out.push(t);
                }
            }
        }
        out
    })
}

fn load_template_bank() -> Vec<GlyphTemplate> {
    let mut bank = builtin_templates().to_vec();
    let reg = cad_shx::ShxFontRegistry::global_snapshot();
    for &name in EXTRA_SHX_FONTS {
        let Some(font) = reg.get(name) else {
            continue;
        };
        for ch in CHARSET.chars() {
            if let Some(code) = font.encode_char(ch) {
                if let Some(g) = font.decode_glyph(code, 1.0, 1.0) {
                    if let Some(t) = build_template(ch, g.polylines) {
                        let dup = bank.iter().any(|prev| {
                            prev.ch == t.ch
                                && (prev.raw_aspect - t.raw_aspect).abs() < 0.03
                                && l1_diff(&prev.angle_hist, &t.angle_hist) < 0.08
                        });
                        if !dup {
                            bank.push(t);
                        }
                    }
                }
            }
        }
    }
    bank
}

fn l1_diff(a: &[f64; 4], b: &[f64; 4]) -> f64 {
    (a[0] - b[0]).abs() + (a[1] - b[1]).abs() + (a[2] - b[2]).abs() + (a[3] - b[3]).abs()
}

fn sample_entity_segs(e: &EntityType) -> Option<(Vec<([f64; 2], [f64; 2])>, [f64; 4])> {
    let mut segs = Vec::new();
    match e {
        EntityType::Line(l) if l.start.z.abs() <= 1e-4 && l.end.z.abs() <= 1e-4 => {
            segs.push(([l.start.x, l.start.y], [l.end.x, l.end.y]));
        }
        EntityType::LwPolyline(lp) if lp.vertices.len() >= 2 => {
            for w in lp.vertices.windows(2) {
                segs.push(([w[0].location.x, w[0].location.y], [w[1].location.x, w[1].location.y]));
            }
            if lp.is_closed && lp.vertices.len() >= 3 {
                let first = lp.vertices[0].location;
                let last = lp.vertices[lp.vertices.len() - 1].location;
                segs.push(([last.x, last.y], [first.x, first.y]));
            }
        }
        EntityType::Arc(a) if a.radius.is_finite() && a.radius > 1e-5 => {
            let sweep = (a.end_angle - a.start_angle).rem_euclid(TAU);
            let eff = if sweep <= 1e-6 { TAU } else { sweep };
            let steps = ((eff / 0.35).ceil() as usize).clamp(3, 16);
            for k in 0..steps {
                let t0 = a.start_angle + eff * (k as f64) / (steps as f64);
                let t1 = a.start_angle + eff * ((k + 1) as f64) / (steps as f64);
                segs.push((
                    [a.center.x + a.radius * t0.cos(), a.center.y + a.radius * t0.sin()],
                    [a.center.x + a.radius * t1.cos(), a.center.y + a.radius * t1.sin()],
                ));
            }
        }
        EntityType::Circle(c) if c.radius.is_finite() && c.radius > 1e-5 => {
            let steps = 12usize;
            for k in 0..steps {
                let t0 = TAU * (k as f64) / (steps as f64);
                let t1 = TAU * ((k + 1) as f64) / (steps as f64);
                segs.push((
                    [c.center.x + c.radius * t0.cos(), c.center.y + c.radius * t0.sin()],
                    [c.center.x + c.radius * t1.cos(), c.center.y + c.radius * t1.sin()],
                ));
            }
        }
        _ => return None,
    }
    let (mut x0, mut y0, mut x1, mut y1) =
        (f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY);
    for &(a, b) in &segs {
        if !a[0].is_finite() || !a[1].is_finite() || !b[0].is_finite() || !b[1].is_finite() {
            return None;
        }
        x0 = x0.min(a[0]).min(b[0]);
        y0 = y0.min(a[1]).min(b[1]);
        x1 = x1.max(a[0]).max(b[0]);
        y1 = y1.max(a[1]).max(b[1]);
    }
    Some((segs, [x0, y0, x1, y1]))
}

fn collect_strokes(doc: &CadDocument, scale: f64) -> Vec<StrokePrim> {
    let min_len = MIN_STROKE_PAPER_MM * scale;
    let max_len = MAX_STROKE_PAPER_MM * scale;
    let long_thresh = max_len * 1.5;
    let mut cands = Vec::new();
    let mut long_items: Vec<GeomWithData<Rectangle<[f64; 2]>, ([f64; 2], [f64; 2])>> = Vec::new();
    for e in doc.model_space_entities() {
        let Some((segs, b)) = sample_entity_segs(e) else {
            continue;
        };
        let span = (b[2] - b[0]).max(b[3] - b[1]);
        if span > long_thresh {
            for (a, bpt) in segs {
                long_items.push(GeomWithData::new(
                    Rectangle::from_corners(
                        [a[0].min(bpt[0]), a[1].min(bpt[1])],
                        [a[0].max(bpt[0]), a[1].max(bpt[1])],
                    ),
                    (a, bpt),
                ));
            }
        } else if (min_len..=max_len).contains(&span) {
            let c = e.common();
            cands.push(StrokePrim {
                handle: c.handle,
                layer: c.layer.clone(),
                color: c.color,
                bbox: b,
                span,
                segs,
            });
        }
    }
    if long_items.is_empty() || cands.is_empty() {
        return cands;
    }
    let long_tree = RTree::bulk_load(long_items);
    let pad = 2.5 * min_len;
    cands.retain(|s| {
        let b = s.bbox;
        let env = AABB::from_corners([b[0] - pad, b[1] - pad], [b[2] + pad, b[3] + pad]);
        !long_tree.locate_in_envelope_intersecting(env).any(|it| {
            let ls = it.data;
            let lb = [
                ls.0[0].min(ls.1[0]),
                ls.0[1].min(ls.1[1]),
                ls.0[0].max(ls.1[0]),
                ls.0[1].max(ls.1[1]),
            ];
            s.segs.iter().any(|&ss| {
                let sb = [
                    ss.0[0].min(ss.1[0]),
                    ss.0[1].min(ss.1[1]),
                    ss.0[0].max(ss.1[0]),
                    ss.0[1].max(ss.1[1]),
                ];
                bboxes_close(sb, lb, pad) && segments_min_dist(ss, ls) <= pad
            })
        })
    });
    cands
}

fn bboxes_close(a: [f64; 4], b: [f64; 4], tol: f64) -> bool {
    a[0] <= b[2] + tol && a[2] >= b[0] - tol && a[1] <= b[3] + tol && a[3] >= b[1] - tol
}

fn strokes_connect(a: &StrokePrim, b: &StrokePrim, tol: f64) -> bool {
    if !bboxes_close(a.bbox, b.bbox, tol) {
        return false;
    }
    for &sa in &a.segs {
        for &sb in &b.segs {
            if segments_min_dist(sa, sb) <= tol {
                return true;
            }
        }
    }
    false
}

fn build_cells(strokes: &[StrokePrim], rot_rad: f64) -> Vec<Cell> {
    let (sr, cr) = (-rot_rad).sin_cos();
    let items: Vec<GeomWithData<Rectangle<[f64; 2]>, usize>> = strokes
        .iter()
        .enumerate()
        .map(|(i, s)| {
            GeomWithData::new(
                Rectangle::from_corners([s.bbox[0], s.bbox[1]], [s.bbox[2], s.bbox[3]]),
                i,
            )
        })
        .collect();
    let tree = RTree::bulk_load(items);
    let mut uf = UnionFind::new(strokes.len());
    for (i, s) in strokes.iter().enumerate() {
        let tol = (0.04 * s.span).max(1e-4);
        let env = AABB::from_corners(
            [s.bbox[0] - tol, s.bbox[1] - tol],
            [s.bbox[2] + tol, s.bbox[3] + tol],
        );
        for other in tree.locate_in_envelope_intersecting(env).take(MAX_CLUSTER_NEIGHBORS) {
            let j = other.data;
            if j <= i || strokes[j].layer != s.layer {
                continue;
            }
            let pair_tol = (0.04 * s.span.max(strokes[j].span)).max(1e-4);
            if strokes_connect(s, &strokes[j], pair_tol) {
                uf.union(i, j);
            }
        }
    }
    let mut groups: HashMap<usize, Vec<usize>> = HashMap::new();
    for i in 0..strokes.len() {
        groups.entry(uf.find(i)).or_default().push(i);
    }
    let mut cells = Vec::new();
    for idxs in groups.into_values() {
        if idxs.is_empty() || idxs.len() > MAX_CELL_PRIMS {
            continue;
        }
        let mut segs = Vec::new();
        let (mut x0, mut y0, mut x1, mut y1) =
            (f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY);
        for &si in &idxs {
            for &(a, b) in &strokes[si].segs {
                let ra = [a[0] * cr - a[1] * sr, a[0] * sr + a[1] * cr];
                let rb = [b[0] * cr - b[1] * sr, b[0] * sr + b[1] * cr];
                x0 = x0.min(ra[0]).min(rb[0]);
                y0 = y0.min(ra[1]).min(rb[1]);
                x1 = x1.max(ra[0]).max(rb[0]);
                y1 = y1.max(ra[1]).max(rb[1]);
                segs.push((ra, rb));
            }
        }
        let w = (x1 - x0).max(0.0);
        let h = (y1 - y0).max(0.0);
        if w.max(h) <= 1e-4 {
            continue;
        }
        let first = &strokes[idxs[0]];
        cells.push(Cell {
            prim_idxs: idxs,
            layer: first.layer.clone(),
            color: first.color,
            x0,
            y0,
            x1,
            y1,
            w,
            h,
            segs,
        });
    }
    cells
}

fn bidir_hausdorff(a: &[[f64; 2]], b: &[[f64; 2]]) -> f64 {
    let dir = |src: &[[f64; 2]], dst: &[[f64; 2]]| -> f64 {
        src.iter()
            .map(|p| {
                dst.iter()
                    .map(|q| (p[0] - q[0]).hypot(p[1] - q[1]))
                    .fold(f64::INFINITY, f64::min)
            })
            .fold(0.0_f64, f64::max)
    };
    dir(a, b).max(dir(b, a))
}

fn match_cell_2d(cell: &Cell, bank: &[GlyphTemplate]) -> Option<MatchedChar> {
    if cell.h <= 1e-4 || cell.w < 0.20 * cell.h {
        return None;
    }
    let aspect = cell.w / cell.h;
    let hist = angle_histogram(&cell.segs);
    let mut norm_pts: Option<Vec<[f64; 2]>> = None;
    let mut best: Option<MatchedChar> = None;
    for t in bank {
        if !t.is_2d {
            continue;
        }
        let ar = aspect / t.raw_aspect.max(1e-6);
        if !(0.55..=1.40).contains(&ar) {
            continue;
        }
        if l1_diff(&hist, &t.angle_hist) > MAX_ANGLE_HIST_L1 {
            continue;
        }
        let pts = norm_pts.get_or_insert_with(|| {
            densify_segs(&cell.segs, (cell.h * 0.05).max(1e-4))
                .into_iter()
                .map(|p| [(p[0] - cell.x0) / cell.w, (p[1] - cell.y0) / cell.h])
                .collect()
        });
        let d = bidir_hausdorff(pts, &t.norm_pts);
        if d <= MAX_2D_HAUSDORFF && best.as_ref().is_none_or(|b| d < b.hausdorff) {
            best = Some(MatchedChar {
                ch: t.ch,
                hausdorff: d,
                is_2d: true,
                narrow_ambiguous: false,
            });
        }
    }
    best
}

fn classify_narrow_in_word(cell: &Cell, y_base: f64, word_h: f64) -> Option<MatchedChar> {
    let h_rel = cell.h / word_h;
    let w_rel = cell.w / word_h;
    let y_lo = (cell.y0 - y_base) / word_h;
    let y_hi = (cell.y1 - y_base) / word_h;
    let y_mid = 0.5 * (y_lo + y_hi);
    if h_rel <= 0.14 && (0.18..=0.90).contains(&w_rel) && (0.25..=0.72).contains(&y_mid) {
        return Some(MatchedChar {
            ch: '-',
            hausdorff: 0.02,
            is_2d: false,
            narrow_ambiguous: false,
        });
    }
    if h_rel <= 0.16 && w_rel <= 0.22 && y_hi <= 0.24 {
        return Some(MatchedChar {
            ch: '.',
            hausdorff: 0.02,
            is_2d: false,
            narrow_ambiguous: false,
        });
    }
    if (0.78..=1.22).contains(&h_rel) && w_rel <= 0.12 && y_lo >= -0.14 {
        return Some(MatchedChar {
            ch: '1',
            hausdorff: 0.03,
            is_2d: false,
            narrow_ambiguous: true,
        });
    }
    None
}

fn refine_word_context(chars: &mut [MatchedChar]) {
    let numeric_neighbors = chars
        .iter()
        .filter(|m| m.is_2d && (m.ch.is_ascii_digit() || matches!(m.ch, 'Ø' | 'Φ' | 'R')))
        .count();
    let alpha_neighbors = chars
        .iter()
        .filter(|m| m.is_2d && m.ch.is_ascii_alphabetic() && !matches!(m.ch, 'O' | 'I' | 'o' | 'l'))
        .count();
    let prefer_digits = numeric_neighbors > 0 && numeric_neighbors >= alpha_neighbors;
    for m in chars.iter_mut() {
        if m.narrow_ambiguous {
            m.ch = if prefer_digits { '1' } else { 'I' };
        } else if prefer_digits && m.ch == 'O' {
            m.ch = '0';
        }
    }
}

fn cell_fits_run(c: &Cell, prev_x1: f64, y_base: f64, word_h: f64) -> bool {
    let gap = c.x0 - prev_x1;
    if gap < -0.08 * word_h || gap > 0.85 * word_h {
        return false;
    }
    let h_rel = c.h / word_h;
    if h_rel >= 0.45 {
        (c.y0 - y_base).abs() <= 0.16 * word_h && (0.55..=1.25).contains(&h_rel)
    } else {
        c.y0 >= y_base - 0.12 * word_h && c.y1 <= y_base + 1.05 * word_h
    }
}

fn run_orientation_pass(
    strokes: &[StrokePrim],
    bank: &[GlyphTemplate],
    rot_rad: f64,
    used_strokes: &mut HashSet<usize>,
    out_texts: &mut Vec<(Text, Vec<Handle>)>,
) {
    let active: Vec<StrokePrim> = strokes
        .iter()
        .enumerate()
        .filter(|(i, _)| !used_strokes.contains(i))
        .map(|(_, s)| s.clone())
        .collect();
    let orig_idxs: Vec<usize> = (0..strokes.len()).filter(|i| !used_strokes.contains(i)).collect();
    if active.len() < 2 {
        return;
    }
    let cells = build_cells(&active, rot_rad);
    let mut order: Vec<usize> = (0..cells.len()).collect();
    order.sort_by(|&a, &b| {
        cells[a]
            .layer
            .cmp(&cells[b].layer)
            .then_with(|| cells[a].x0.total_cmp(&cells[b].x0))
    });
    let mut matched_cache: HashMap<usize, Option<MatchedChar>> = HashMap::new();
    let mut visited = vec![false; cells.len()];
    let (sr, cr) = rot_rad.sin_cos();

    for (seed_pos, &seed_ci) in order.iter().enumerate() {
        if visited[seed_ci] {
            continue;
        }
        let seed_match = matched_cache
            .entry(seed_ci)
            .or_insert_with(|| match_cell_2d(&cells[seed_ci], bank))
            .clone();
        let Some(first_m) = seed_match else {
            continue;
        };
        let word_h = cells[seed_ci].h;
        let y_base = cells[seed_ci].y0;
        let layer = &cells[seed_ci].layer;
        let mut run: Vec<(usize, MatchedChar)> = vec![(seed_ci, first_m)];
        let mut prev_x1 = cells[seed_ci].x1;
        visited[seed_ci] = true;

        for &ci in &order[(seed_pos + 1)..] {
            if cells[ci].layer != *layer || cells[ci].x0 - prev_x1 > 0.85 * word_h {
                break;
            }
            if visited[ci] || !cell_fits_run(&cells[ci], prev_x1, y_base, word_h) {
                continue;
            }
            let cand_m = matched_cache
                .entry(ci)
                .or_insert_with(|| match_cell_2d(&cells[ci], bank))
                .clone()
                .or_else(|| classify_narrow_in_word(&cells[ci], y_base, word_h));
            if let Some(m) = cand_m {
                prev_x1 = prev_x1.max(cells[ci].x1);
                visited[ci] = true;
                run.push((ci, m));
            } else {
                // Stop immediately so we never skip over an unmatched middle character.
                break;
            }
        }
        if run.len() < 2 {
            visited[seed_ci] = false;
            continue;
        }
        let cnt_2d = run.iter().filter(|(_, m)| m.is_2d).count();
        let mean_d = run.iter().map(|(_, m)| m.hausdorff).sum::<f64>() / (run.len() as f64);
        if cnt_2d == 0 || mean_d > MAX_RUN_MEAN_HAUSDORFF {
            continue;
        }
        let mut chars: Vec<MatchedChar> = run.iter().map(|(_, m)| m.clone()).collect();
        refine_word_context(&mut chars);
        let word: String = chars.iter().map(|m| m.ch).collect();
        let rx0 = cells[run[0].0].x0;
        let wx = rx0 * cr - y_base * sr;
        let wy = rx0 * sr + y_base * cr;
        let mut text = Text::with_value(&word, Vector3::new(wx, wy, 0.0));
        text.height = word_h;
        text.rotation = rot_rad;
        text.width_factor = 1.0;
        text.common.layer = layer.clone();
        text.common.color = cells[seed_ci].color;
        let mut handles = Vec::new();
        for (ci, _) in run {
            for &local_si in &cells[ci].prim_idxs {
                let global_si = orig_idxs[local_si];
                used_strokes.insert(global_si);
                handles.push(strokes[global_si].handle);
            }
        }
        out_texts.push((text, handles));
    }
}

/// Match outlined single-stroke SHX lettering back into native `TEXT` entities.
pub(crate) fn recover_shx_stroked_text(
    doc: &mut CadDocument,
    scale_ratio: f64,
    recovery: &mut super::Recovery,
) -> ShxRecoverReport {
    let mut report = ShxRecoverReport::default();
    let scale = if scale_ratio.is_finite() && scale_ratio > 0.0 {
        scale_ratio
    } else {
        1.0
    };
    let strokes = collect_strokes(doc, scale);
    if strokes.len() < 2 {
        return report;
    }
    let bank = load_template_bank();
    let mut used = HashSet::new();
    let mut found = Vec::new();
    for rot_rad in [0.0_f64, FRAC_PI_2] {
        run_orientation_pass(&strokes, &bank, rot_rad, &mut used, &mut found);
    }
    let mut doomed = Vec::new();
    for (text, handles) in found {
        if let Ok(h) = doc.add_entity(EntityType::Text(text)) {
            recovery.derive(doc, h, handles.iter().copied());
            report.texts_recovered += 1;
            doomed.extend(handles);
        }
    }
    report.strokes_removed = doc.remove_entities(doomed).len();
    report
}

#[cfg(test)]
mod tests {
    use super::*;
    use acadrust::entities::Line;

    fn emit_shx_word(doc: &mut CadDocument, word: &str, ox: f64, oy: f64, h: f64, rot: f64) {
        let mut cursor_x = 0.0;
        let (sr, cr) = rot.sin_cos();
        for ch in word.chars() {
            let g = cad_shx::builtin_shx::decode_builtin_char(ch, h, 1.0).unwrap();
            for pl in g.polylines {
                for w in pl.windows(2) {
                    let p0 = [w[0].0 + cursor_x, w[0].1];
                    let p1 = [w[1].0 + cursor_x, w[1].1];
                    let a = Vector3::new(ox + p0[0] * cr - p0[1] * sr, oy + p0[0] * sr + p0[1] * cr, 0.0);
                    let b = Vector3::new(ox + p1[0] * cr - p1[1] * sr, oy + p1[0] * sr + p1[1] * cr, 0.0);
                    doc.add_entity(EntityType::Line(Line::from_points(a, b))).unwrap();
                }
            }
            cursor_x += g.advance + 0.12 * h;
        }
    }

    #[test]
    fn recovers_horizontal_and_vertical_shx_words_and_rejects_parallel_hatch() {
        let mut doc = CadDocument::new();
        emit_shx_word(&mut doc, "3600", 10.0, 20.0, 3.0, 0.0);
        emit_shx_word(&mut doc, "4800", 60.0, 10.0, 3.0, FRAC_PI_2);
        emit_shx_word(&mut doc, "V-01", 10.0, 50.0, 3.0, 0.0);
        // Negative trap: 12 parallel vertical hatch ticks must NOT become text
        for i in 0..12 {
            let x = 100.0 + (i as f64) * 1.2;
            doc.add_entity(EntityType::Line(Line::from_points(
                Vector3::new(x, 20.0, 0.0),
                Vector3::new(x, 23.0, 0.0),
            )))
            .unwrap();
        }
        let rep = recover_shx_stroked_text(&mut doc, 1.0, &mut crate::cad_recover::Recovery::default());
        let texts: Vec<String> = doc
            .entities()
            .filter_map(|e| match e {
                EntityType::Text(t) => Some(t.value.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(rep.texts_recovered, 3, "got texts={texts:?}, rep={rep:?}");
        assert!(texts.contains(&"3600".to_owned()), "got {texts:?}");
        assert!(texts.contains(&"4800".to_owned()), "got {texts:?}");
        assert!(texts.contains(&"V-01".to_owned()), "got {texts:?}");
    }
}
