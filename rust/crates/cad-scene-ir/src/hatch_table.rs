//! Shared high-fidelity CAD geometry helpers for both `render.rs` (raster) and `pdf_export.rs` (vector PDF):
//! - `MergedTableLayout`: honours `ACAD_TABLE` `merged_ranges` + `merge_width`/`merge_height` (skips interior gridlines, centers text in merged spans)
//! - `generate_hatch_pattern_segments`: renders native DWG `Hatch.pattern.lines` + built-in `acad.pat` fallback (`ANSI31..38`, `AR-CONC`, `AR-SAND`, `AR-HBONE`, `GRAVEL`, `EARTH`, `DOTS`, etc.)
//! - `lwpoly_var_width_quads`: tapered / thick `LwPolyline` segments (`start_width` / `end_width` / `constant_width`)

use acadrust::entities::{Hatch, HatchPatternLine, Table};
use acadrust::objects::{ObjectType, TableFlowDirection};
use acadrust::types::Vector2;
use acadrust::CadDocument;
use std::f64::consts::PI;

// ============================================================================
// 1. ACAD_TABLE merged-cell grid layout
// ============================================================================

#[derive(Clone, Copy, Debug)]
struct MergeRect {
    r0: usize,
    c0: usize,
    r1: usize, // inclusive
    c1: usize, // inclusive
}

pub struct MergedTableLayout {
    pub n_rows: usize,
    pub n_cols: usize,
    pub xs: Vec<f64>,
    pub ys: Vec<f64>,
    origin: (f64, f64),
    ux: f64,
    uy: f64,
    pub rotation_rad: f64,
    ranges: Vec<MergeRect>,
    owner: Vec<Vec<usize>>, // usize::MAX = unmerged
}

pub const MAX_TABLE_LAYOUT_CELLS: usize = 2_000_000;

impl MergedTableLayout {
    /// Use the span for the anchor and preserve any distinct text stored in covered cells.
    pub fn cell_bounds(&self, r: usize, c: usize, project: impl Fn(f64, f64) -> (f64, f64)) -> [f64; 4] {
        let (left, top, right, bottom) = self.anchor_rect(r, c)
            .unwrap_or_else(|| (self.xs[c], self.ys[r], self.xs[c + 1], self.ys[r + 1]));
        let mut b = [f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY];
        for (x, y) in [(left, top), (right, top), (right, bottom), (left, bottom)] {
            let (x, y) = self.to_world(x, y);
            let (x, y) = project(x, y);
            b = [b[0].min(x), b[1].min(y), b[2].max(x), b[3].max(y)];
        }
        b
    }

    #[cfg(test)]
    pub fn from_table(tb: &Table) -> Option<Self> {
        Self::from_table_with_doc(None, tb)
    }

    pub fn from_table_with_doc(doc: Option<&CadDocument>, tb: &Table) -> Option<Self> {
        let n_rows = tb.rows.len();
        let max_row_cols = tb.rows.iter().map(|r| r.cells.len()).max().unwrap_or(0);
        let n_cols = tb.columns.len().max(max_row_cols);
        if n_rows == 0 || n_cols == 0 {
            return None;
        }
        let ox = tb.insertion_point.x;
        let oy = tb.insertion_point.y;
        // Resolve table horizontal direction (rotated tables) & flow direction (the table's own Down/Up, else its TableStyle's).
        let (ux, uy, rotation_rad) = {
            let hx = tb.horizontal_direction.x;
            let hy = tb.horizontal_direction.y;
            let len = hx.hypot(hy);
            if len.is_finite() && len > 1e-9 {
                (hx / len, hy / len, (hy / len).atan2(hx / len))
            } else {
                (1.0, 0.0, 0.0)
            }
        };
        let style_flow_up = doc
            .and_then(|d| tb.table_style_handle.and_then(|h| d.objects.get(&h)))
            .is_some_and(|obj| {
                matches!(
                    obj,
                    ObjectType::TableStyle(st) if st.flow_direction == TableFlowDirection::Up
                )
            });
        // The table's own flow direction goes before its table style's, in
        // either direction: the legacy override record's (DXF / pre-R2010),
        // else the one an R2010+ DWG keeps in the base cell style when that
        // style overrides it. Only a table with none of its own follows the
        // style (acadrust `Table::own_flow_direction`; 1 = up, anything else
        // down, as `Table::rows_flow_up`).
        let flow_up = tb.own_flow_direction().map_or(style_flow_up, |dir| dir == 1);
        let row_sign = if flow_up { 1.0 } else { -1.0 };

        let avg_rh = tb
            .rows
            .iter()
            .filter(|r| r.height.is_finite() && r.height > 1e-12)
            .map(|r| r.height)
            .next()
            .unwrap_or_else(|| {
                tb.columns
                    .iter()
                    .filter(|c| c.width.is_finite() && c.width > 1e-12)
                    .map(|c| c.width * 0.25)
                    .next()
                    .unwrap_or_else(|| {
                        let th = doc
                            .map(|d| d.header.text_height)
                            .filter(|&h| h.is_finite() && h > 1e-12);
                        th.map(|h| h * 2.0).unwrap_or(1.0)
                    })
            });
        let fallback_cw = avg_rh * 4.0;
        let mut xs = Vec::with_capacity(n_cols + 1);
        xs.push(ox);
        for ci in 0..n_cols {
            let cw = tb
                .columns
                .get(ci)
                .map(|c| c.width)
                .filter(|&w| w.is_finite() && w > 1e-6)
                .unwrap_or(fallback_cw);
            xs.push(xs[xs.len() - 1] + cw);
        }
        let mut ys = Vec::with_capacity(n_rows + 1);
        ys.push(oy);
        for row in &tb.rows {
            let rh = if row.height.is_finite() && row.height > 1e-6 {
                row.height
            } else {
                avg_rh
            };
            ys.push(ys[ys.len() - 1] + row_sign * rh);
        }

        // Guard against hostile sparse ACAD_TABLE claiming e.g. 10_000 x 10_000 cells (800 MiB+ OOM).
        if n_rows.saturating_mul(n_cols) > MAX_TABLE_LAYOUT_CELLS {
            return None;
        }
        let mut ranges: Vec<MergeRect> = Vec::new();
        let mut owner = vec![vec![usize::MAX; n_cols]; n_rows];

        let mut add_rect = |r0: usize, c0: usize, r1: usize, c1: usize| {
            if r0 >= n_rows || c0 >= n_cols {
                return;
            }
            let r1 = r1.min(n_rows - 1);
            let c1 = c1.min(n_cols - 1);
            if r1 <= r0 && c1 <= c0 {
                return;
            }
            // Skip if anchor already claimed
            if owner[r0][c0] != usize::MAX {
                return;
            }
            let idx = ranges.len();
            ranges.push(MergeRect { r0, c0, r1, c1 });
            for r in r0..=r1 {
                for c in c0..=c1 {
                    if owner[r][c] == usize::MAX {
                        owner[r][c] = idx;
                    }
                }
            }
        };

        // 1. Canonical merged_ranges from DWG/DXF
        for mr in &tb.merged_ranges {
            add_rect(mr.top_row, mr.left_col, mr.bottom_row, mr.right_col);
        }
        // 2. Per-cell merge_width / merge_height (pre-R2010 or legacy tables)
        for (ri, row) in tb.rows.iter().enumerate() {
            for (ci, cell) in row.cells.iter().enumerate() {
                if ci >= n_cols {
                    break;
                }
                let mw = cell.merge_width.max(1) as usize;
                let mh = cell.merge_height.max(1) as usize;
                if mw > 1 || mh > 1 {
                    add_rect(ri, ci, ri + mh - 1, ci + mw - 1);
                }
            }
        }

        Some(Self {
            n_rows,
            n_cols,
            xs,
            ys,
            origin: (ox, oy),
            ux,
            uy,
            rotation_rad,
            ranges,
            owner,
        })
    }

    /// Transform a table-aligned point `(ax, ay)` (relative to `origin` along `ux`/`uy`) into table WCS.
    #[inline]
    pub fn to_world(&self, ax: f64, ay: f64) -> (f64, f64) {
        let lx = ax - self.origin.0;
        let ly = ay - self.origin.1;
        // Row axis is perpendicular CCW to `horizontal_direction`: `vx = -uy, vy = ux`.
        (
            self.origin.0 + lx * self.ux - ly * self.uy,
            self.origin.1 + lx * self.uy + ly * self.ux,
        )
    }

    /// The table's four outer corners in table WCS, honoring `horizontal_direction` and the
    /// row flow direction (the same grid `cell_bounds` reads), in ring order.
    pub fn outer_corners_world(&self) -> [(f64, f64); 4] {
        let (x0, x1) = (self.xs[0], self.xs[self.n_cols]);
        let (y0, y1) = (self.ys[0], self.ys[self.n_rows]);
        [(x0, y0), (x1, y0), (x1, y1), (x0, y1)].map(|(x, y)| self.to_world(x, y))
    }

    /// Axis-aligned bounds of the whole table after `project`, taken over the projected outer
    /// corners rather than over a pre-projection AABB, so a rotated table under a rotated
    /// placement keeps its exact extent (#1710).
    pub fn world_bounds(&self, project: impl Fn(f64, f64) -> (f64, f64)) -> [f64; 4] {
        let mut b = [f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY];
        for (x, y) in self.outer_corners_world() {
            let (x, y) = project(x, y);
            b = [b[0].min(x), b[1].min(y), b[2].max(x), b[3].max(y)];
        }
        b
    }

    /// Horizontal border segments in table WCS `((x0, y0), (x1, y1))`, honoring `horizontal_direction` & `rows_flow_up`.
    pub fn horiz_segments_world(&self) -> Vec<((f64, f64), (f64, f64))> {
        self.horiz_segments()
            .into_iter()
            .map(|(x0, x1, y)| (self.to_world(x0, y), self.to_world(x1, y)))
            .collect()
    }

    /// Vertical border segments in table WCS `((x0, y0), (x1, y1))`, honoring `horizontal_direction` & `rows_flow_up`.
    pub fn vert_segments_world(&self) -> Vec<((f64, f64), (f64, f64))> {
        self.vert_segments()
            .into_iter()
            .map(|(x, y0, y1)| (self.to_world(x, y0), self.to_world(x, y1)))
            .collect()
    }

    /// Horizontal border segments `(x0, x1, y)` skipping interior borders of merged cells.
    pub fn horiz_segments(&self) -> Vec<(f64, f64, f64)> {
        let mut out = Vec::with_capacity((self.n_rows + 1) * 2);
        for r in 0..=self.n_rows {
            let y = self.ys[r];
            let mut run_start: Option<usize> = None;
            for c in 0..self.n_cols {
                let is_interior = r > 0
                    && r < self.n_rows
                    && self.owner[r - 1][c] != usize::MAX
                    && self.owner[r - 1][c] == self.owner[r][c];
                if !is_interior {
                    if run_start.is_none() {
                        run_start = Some(c);
                    }
                } else if let Some(cs) = run_start.take() {
                    out.push((self.xs[cs], self.xs[c], y));
                }
            }
            if let Some(cs) = run_start {
                out.push((self.xs[cs], self.xs[self.n_cols], y));
            }
        }
        out
    }

    /// Vertical border segments `(x, y_top, y_bot)` skipping interior borders of merged cells
    /// (including both leftmost c=0 and rightmost c=n_cols borders).
    pub fn vert_segments(&self) -> Vec<(f64, f64, f64)> {
        let mut out = Vec::with_capacity((self.n_cols + 1) * 2);
        for c in 0..=self.n_cols {
            let x = self.xs[c];
            let mut run_start: Option<usize> = None;
            for r in 0..self.n_rows {
                let is_interior = c > 0
                    && c < self.n_cols
                    && self.owner[r][c - 1] != usize::MAX
                    && self.owner[r][c - 1] == self.owner[r][c];
                if !is_interior {
                    if run_start.is_none() {
                        run_start = Some(r);
                    }
                } else if let Some(rs) = run_start.take() {
                    out.push((x, self.ys[rs], self.ys[r]));
                }
            }
            if let Some(rs) = run_start {
                out.push((x, self.ys[rs], self.ys[self.n_rows]));
            }
        }
        out
    }

    /// For each anchor cell `(r, c)` (non-merged or top-left of a merged span),
    /// returns `(r, c, x0, y_top, x1, y_bot)` where `y_top > y_bot`.
    pub fn anchor_rect(&self, r: usize, c: usize) -> Option<(f64, f64, f64, f64)> {
        if r >= self.n_rows || c >= self.n_cols {
            return None;
        }
        let o = self.owner[r][c];
        if o == usize::MAX {
            Some((self.xs[c], self.ys[r], self.xs[c + 1], self.ys[r + 1]))
        } else {
            let mr = self.ranges[o];
            if r == mr.r0 && c == mr.c0 {
                Some((
                    self.xs[mr.c0],
                    self.ys[mr.r0],
                    self.xs[mr.c1 + 1],
                    self.ys[mr.r1 + 1],
                ))
            } else {
                None
            }
        }
    }

    /// Returns `(r0, c0, rowspan, colspan)` if `(r, c)` is an anchor cell (non-merged or top-left of merged span).
    pub fn anchor_span(&self, r: usize, c: usize) -> Option<(usize, usize, usize, usize)> {
        if r >= self.n_rows || c >= self.n_cols {
            return None;
        }
        let o = self.owner[r][c];
        if o == usize::MAX {
            Some((r, c, 1, 1))
        } else {
            let mr = self.ranges[o];
            if r == mr.r0 && c == mr.c0 {
                Some((mr.r0, mr.c0, mr.r1 - mr.r0 + 1, mr.c1 - mr.c0 + 1))
            } else {
                None
            }
        }
    }

    /// Estimate realistic base text height for an ACAD_TABLE:
    /// prefers explicit cell text heights from DWG metadata; falls back to
    /// the shortest row (typically 1-line header) * 0.36, never inflated by tall multi-line data rows.
    pub fn base_text_height(&self, tb: &Table) -> f64 {
        let mut rhs: Vec<f64> = (0..self.n_rows)
            .map(|ri| (self.ys[ri] - self.ys[ri + 1]).abs())
            .filter(|&v| v > 1e-12)
            .collect();
        rhs.sort_by(|a, b| a.total_cmp(b));
        let total_w = (self.xs[self.n_cols] - self.xs[0]).abs();
        let avg_cw = if total_w > 1e-12 {
            total_w / (self.n_cols.max(1) as f64)
        } else {
            0.0
        };
        let min_rh = rhs
            .first()
            .copied()
            .unwrap_or_else(|| if avg_cw > 1e-12 { avg_cw * 0.25 } else { 1e-6 });
        let max_rh = rhs.last().copied().unwrap_or(min_rh);
        let floor_h = (min_rh * 0.05).max(1e-12);
        let mut explicit: Vec<f64> = Vec::new();
        for row in &tb.rows {
            for cell in &row.cells {
                for ct in &cell.contents {
                    let h = ct.text_height;
                    if h.is_finite() && h > min_rh * 0.06 && h < max_rh * 0.85 && (h - 0.18).abs() > 1e-4 {
                        explicit.push(h);
                    }
                }
                let sh = cell.style.as_ref().map(|s| s.text_height).unwrap_or(0.0);
                if sh.is_finite() && sh > min_rh * 0.06 && sh < max_rh * 0.85 && (sh - 0.18).abs() > 1e-4 {
                    explicit.push(sh);
                }
            }
        }
        if !explicit.is_empty() {
            explicit.sort_by(|a, b| a.total_cmp(b));
            return explicit[explicit.len() / 2].max(floor_h);
        }
        let by_col = if avg_cw > 1e-12 { avg_cw * 0.16 } else { f64::INFINITY };
        (min_rh * 0.36).min(by_col).max(floor_h)
    }
}

/// Wrap & scale table cell text so every line fits cleanly inside `(cw, rh)`.
pub fn fit_table_cell_lines(
    txt: &str,
    cw: f64,
    rh: f64,
    base_ch: f64,
    wf: f64,
) -> (f64, Vec<String>) {
    let cell_eps = (cw.abs().max(rh.abs()) * 1e-6).max(f64::MIN_POSITIVE * 1e16);
    let rh_safe = rh.abs().max(cell_eps);
    let base_safe = if base_ch.is_finite() && base_ch > cell_eps {
        base_ch
    } else {
        rh_safe * 0.35
    };
    let floor_ch = (rh_safe * 0.04).max(cell_eps);
    let mut eff_ch = base_safe.min(rh_safe * 0.44).max(floor_ch);
    let min_ch = (base_safe * 0.28).min(eff_ch).max(floor_ch);
    let wf_eff = crate::clamp_cad_width_factor(wf);
    let wrap_at = |ch_h: f64| -> Vec<String> {
        let char_unit = ch_h * wf_eff * 1.10;
        let mut lines: Vec<String> = Vec::new();
        for para in txt.split('\n') {
            let p = para.trim();
            if p.is_empty() {
                continue;
            }
            let mut cur = String::new();
            let mut u_acc = 0.0f64;
            for ch in p.chars() {
                let cu = crate::cad_char_em_advance(ch);
                if !cur.is_empty() && (u_acc + cu) * char_unit > cw * 0.90 {
                    lines.push(cur);
                    cur = String::new();
                    u_acc = 0.0;
                }
                cur.push(ch);
                u_acc += cu;
            }
            if !cur.is_empty() {
                lines.push(cur);
            }
        }
        lines
    };

    let mut wrapped = wrap_at(eff_ch);
    for _ in 0..4 {
        let n_l = wrapped.len().max(1) as f64;
        let need_h = n_l * eff_ch * 1.28;
        if need_h <= rh * 0.90 || eff_ch <= min_ch {
            break;
        }
        let scale = ((rh * 0.88) / need_h).sqrt().clamp(0.55, 0.92);
        eff_ch = (eff_ch * scale).max(min_ch);
        wrapped = wrap_at(eff_ch);
    }
    let max_lines = ((rh * 0.92) / (eff_ch * 1.22)).floor().max(1.0) as usize;
    wrapped.truncate(max_lines.min(12));

    let max_line_w = wrapped
        .iter()
        .map(|l| crate::estimate_cad_text_width(l, eff_ch, wf_eff) * 1.10)
        .fold(eff_ch * wf_eff * 1.10, f64::max);
    let fit_w = ((cw * 0.90) / max_line_w.max(cell_eps)).min(1.0);
    eff_ch = (eff_ch * fit_w).max(min_ch * 0.8);
    (eff_ch, wrapped)
}

// ============================================================================
// 2. Native Vector HATCH Pattern Generator (DWG pattern.lines + acad.pat fallback)
// ============================================================================

fn builtin_pat_lines(name_upper: &str, scale: f64, extra_angle_rad: f64) -> Vec<HatchPatternLine> {
    cad_kernel::hatch_patterns::builtin_pat_lines_or_ansi31(name_upper, scale, extra_angle_rad)
}

/// Parameters governing analytical hatch pattern generation vs Nyquist area-coverage folding.
#[derive(Debug, Clone, Copy)]
pub struct HatchRenderParams {
    pub wcs_bbox: (f64, f64, f64, f64),
    pub px_per_unit: f64,
    pub max_segs: usize,
    pub stroke_px: f64,
}

/// Result of resolving a non-solid `Hatch` pattern against output resolution.
#[derive(Debug, Clone)]
pub enum HatchPatternOutput {
    /// Resolvable vector pattern segments (`stride = 1.0`, zero artificial decimation).
    Segments(Vec<([f64; 2], [f64; 2])>),
    /// Analytical Nyquist area coverage in `(0.0, 1.0]` when pattern lines fall below `2 * stroke_px`.
    SolidCoverage(f64),
}

fn hatch_dash_duty_cycle(dash_lengths: &[f64]) -> f64 {
    if dash_lengths.is_empty() {
        return 1.0;
    }
    let mut pos = 0.0f64;
    let mut tot = 0.0f64;
    for &d in dash_lengths {
        if !d.is_finite() {
            continue;
        }
        tot += d.abs();
        if d > 0.0 {
            pos += d;
        }
    }
    if tot <= 1e-12 {
        1.0
    } else {
        (pos / tot).clamp(0.0, 1.0)
    }
}

/// Compute analytical ink coverage in `[0.0, 1.0]` for a list of pattern families at `px_per_unit`
/// and screen stroke width `stroke_px`, combining independent families via `1 - prod(1 - c_k)`.
pub fn analytical_hatch_coverage(
    lines: &[HatchPatternLine],
    px_per_unit: f64,
    stroke_px: f64,
) -> f64 {
    let w_px = stroke_px.max(0.5);
    let mut unfilled = 1.0f64;
    for pl in lines {
        let dir_x = pl.angle.cos();
        let dir_y = pl.angle.sin();
        let step_perp = (pl.offset.x * -dir_y + pl.offset.y * dir_x).abs();
        if !step_perp.is_finite() || step_perp < 1e-9 {
            continue;
        }
        let d_px = step_perp * px_per_unit;
        if d_px <= 1e-12 {
            continue;
        }
        let cov_k = (w_px / d_px).clamp(0.0, 1.0) * hatch_dash_duty_cycle(&pl.dash_lengths);
        unfilled *= 1.0 - cov_k;
    }
    (1.0 - unfilled).clamp(0.0, 1.0)
}

pub fn resolve_hatch_lines(h: &Hatch) -> Vec<HatchPatternLine> {
    let native = crate::presentation::pattern_lines(h);
    let mut lines: Vec<HatchPatternLine> = if !native.is_empty() {
        native.to_vec()
    } else {
        let name = h.pattern.name.trim().to_ascii_uppercase();
        if name == "SOLID" {
            return Vec::new();
        }
        let mut synth = builtin_pat_lines(&name, h.pattern_scale, h.pattern_angle);
        let pat_orig = h.pattern_origin();
        if pat_orig.x.is_finite()
            && pat_orig.y.is_finite()
            && (pat_orig.x.abs() > 1e-12 || pat_orig.y.abs() > 1e-12)
        {
            for pl in &mut synth {
                pl.base_point.x += pat_orig.x;
                pl.base_point.y += pat_orig.y;
            }
        }
        synth
    };
    if h.is_double && lines.len() == 1 {
        let mut l2 = lines[0].clone();
        l2.angle += PI * 0.5;
        l2.offset = Vector2::new(-l2.offset.y, l2.offset.x);
        lines.push(l2);
    }
    lines
}

/// Resolve a non-solid `Hatch` pattern into either full-density vector segments (when spacing
/// meets the Nyquist threshold `d_px >= 2 * stroke_px` within segment budget) or exact analytical
/// area coverage (`1 - prod(1 - min(1, w_px / d_px))`) — zero decimation or fixed-alpha hacks.
pub fn generate_hatch_pattern_or_coverage(
    h: &Hatch,
    params: HatchRenderParams,
    world: &crate::transform::Mat4,
) -> Option<HatchPatternOutput> {
    let (xmin, ymin, xmax, ymax) = params.wcs_bbox;
    if !xmin.is_finite() || !ymin.is_finite() || !xmax.is_finite() || !ymax.is_finite() {
        return None;
    }
    let bw = (xmax - xmin).abs();
    let bh = (ymax - ymin).abs();
    if bw < 1e-9 || bh < 1e-9 || params.px_per_unit <= 1e-12 {
        return None;
    }
    let lines = resolve_hatch_lines(h);
    if lines.is_empty() {
        return None;
    }
    let m = &world.0;
    let raw_scale = 0.5 * (m[0].hypot(m[4]) + m[1].hypot(m[5]));
    let world_scale = if raw_scale.is_finite() && raw_scale > 1e-12 {
        raw_scale
    } else {
        1.0
    };
    let eff_px_per_unit = params.px_per_unit * world_scale;
    let w_px = params.stroke_px.max(0.5);
    if bw * params.px_per_unit < 2.0 * w_px && bh * params.px_per_unit < 2.0 * w_px {
        let cov = analytical_hatch_coverage(&lines, eff_px_per_unit, w_px);
        return (cov > 0.0).then_some(HatchPatternOutput::SolidCoverage(cov));
    }

    // Every family is judged by the same line budget, in definition order: one that is
    // sub-Nyquist or no longer fits folds into `unfilled` instead of being dropped. A kept family
    // always costs at least one line, so the budget also bounds how many families reach
    // `explode()`; no separate family-count cap may silently discard custom .pat families.
    let line_budget = (params.max_segs as f64).max(1000.0);
    let diag = bw.hypot(bh);
    let mut kept_lines = Vec::new();
    let mut unfilled = 1.0f64;
    let mut est_total_lines = 0.0f64;
    for mut pl in lines {
        let dir_x = pl.angle.cos();
        let dir_y = pl.angle.sin();
        let step_perp = (pl.offset.x * -dir_y + pl.offset.y * dir_x).abs();
        let step_perp_w = step_perp * world_scale;
        if !step_perp_w.is_finite() || step_perp < 1e-9 {
            continue;
        }
        let d_px = step_perp_w * params.px_per_unit;
        let cov_k = (w_px / d_px).clamp(0.0, 1.0) * hatch_dash_duty_cycle(&pl.dash_lengths);
        let est_lines = (diag / step_perp_w).ceil().max(1.0);
        if d_px < 2.0 * w_px || est_total_lines + est_lines > line_budget {
            unfilled *= 1.0 - cov_k;
            continue;
        }
        est_total_lines += est_lines;
        let period: f64 = pl.dash_lengths.iter().map(|d| d.abs()).sum();
        if !pl.dash_lengths.is_empty()
            && (period <= 1e-9 || diag / period > 400.0 || pl.dash_lengths.len() > 32)
        {
            pl.dash_lengths.clear();
        }
        kept_lines.push(pl);
    }

    if kept_lines.is_empty() {
        let cov = (1.0 - unfilled).clamp(0.0, 1.0);
        return (cov > 0.0).then_some(HatchPatternOutput::SolidCoverage(cov));
    }

    let mut exploded_hatch = h.clone();
    exploded_hatch.is_solid = false;
    exploded_hatch.gradient_color.enabled = false;
    exploded_hatch.pattern.lines = kept_lines;
    let parts = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        acadrust::EntityType::Hatch(Box::new(exploded_hatch)).explode()
    }))
    .ok()?;

    let dot_half = (0.575 / params.px_per_unit).max(5e-7);
    let mut segs = Vec::with_capacity(parts.len().min(params.max_segs));
    for part in parts {
        if segs.len() >= params.max_segs {
            break;
        }
        let (a, b) = match part {
            acadrust::EntityType::Line(ln) => (
                world.apply_xyz_xy(ln.start.x, ln.start.y, ln.start.z),
                world.apply_xyz_xy(ln.end.x, ln.end.y, ln.end.z),
            ),
            acadrust::EntityType::Point(pt) => {
                let (x, y) = world.apply_xyz_xy(pt.location.x, pt.location.y, pt.location.z);
                ((x - dot_half, y), (x + dot_half, y))
            }
            _ => continue,
        };
        if [a.0, a.1, b.0, b.1].iter().all(|v| v.is_finite()) {
            segs.push((a.into(), b.into()));
        }
    }
    if segs.is_empty() {
        let cov = (1.0 - unfilled).clamp(0.0, 1.0);
        if cov > 0.0 {
            Some(HatchPatternOutput::SolidCoverage(cov))
        } else {
            // Pattern lines were resolvable but missed this polygon (sparse gap): emit nothing
            // rather than signalling missing-pattern fallback to an opaque solid fill.
            Some(HatchPatternOutput::Segments(Vec::new()))
        }
    } else {
        Some(HatchPatternOutput::Segments(segs))
    }
}

/// Backward-compatible wrapper returning vector pattern segments when resolvable.
pub fn generate_hatch_pattern_segments(
    h: &Hatch,
    wcs_bbox: (f64, f64, f64, f64),
    px_per_unit: f64,
    max_segs: usize,
    world: &crate::transform::Mat4,
) -> Option<Vec<([f64; 2], [f64; 2])>> {
    match generate_hatch_pattern_or_coverage(
        h,
        HatchRenderParams {
            wcs_bbox,
            px_per_unit,
            max_segs,
            stroke_px: 0.95,
        },
        world,
    )? {
        HatchPatternOutput::Segments(segs) => Some(segs),
        HatchPatternOutput::SolidCoverage(_) => None,
    }
}

// ============================================================================
// 3. Variable-width LwPolyline stroke/offset engine powered by `i_overlay 9.3`
// ============================================================================

/// Minimum interior angle in radians shared by CAD outlines and PDF strokes.
pub const VERTEX_WIDTH_MITER_ANGLE: f64 = 0.2;

/// Conservative radial bound for the filled vertex-width stroke, including
/// the longest join allowed by the same miter setting as the stroke builder.
pub fn vertex_width_stroke_pad(max_width: f64) -> f64 {
    // Keep the outline engine's safety headroom for its integer join grid.
    max_width * 0.55 / (VERTEX_WIDTH_MITER_ANGLE * 0.5).sin()
}

/// Given world-space polyline vertices `(x, y, start_width, end_width)` where at least one
/// segment has non-zero width (in world units), generate clean, self-intersection-free filled
/// stroke contours using `i_overlay 9.3`'s native `i64` stroke / variable-stroke / simplify engine.
///
/// - Constant-width chains use `StrokeOffset::stroke_as::<i64>` (crisp miter joins, butt caps,
///   no corner gaps or EvenOdd self-overlap holes; immune to #95 half-width > seg_len loss).
/// - Any other width profile unions per-segment butt trapezoids via
///   `SimplifyShape::simplify_shape_as::<i64>(FillRule::NonZero)`, plus an outer-corner join wedge at
///   every shared vertex whose widths are continuous (`verts[i].3 == verts[i+1].2`, e.g. tapered
///   bulge chords), mitered under the same `VERTEX_WIDTH_MITER_ANGLE` limit and beveled beyond it.
///   Discontinuous step widths (e.g. CAD arrow heads) keep the butt step, matching AutoCAD (#1164).
pub fn build_var_width_quads(
    verts: &[(f64, f64, f64, f64)],
    closed: bool,
) -> Vec<Vec<(f64, f64)>> {
    use i_overlay::core::fill_rule::FillRule;
    use i_overlay::float::simplify::SimplifyShape;
    use i_overlay::mesh::float::stroke::offset::StrokeOffset;
    use i_overlay::mesh::float::style::{LineCap, LineJoin, StrokeStyle};

    let n = verts.len();
    if n < 2 {
        return Vec::new();
    }
    let segs = if closed { n } else { n - 1 };

    // Guard against non-finite or astronomical coordinates that would panic inside `i_overlay`'s
    // infallible `StrokeOffset::stroke_as` (`Invalid offset bounds`).
    const MAX_ABS_COORD: f64 = 1e12;
    if !verts.iter().all(|&(x, y, w0, w1)| {
        x.is_finite()
            && y.is_finite()
            && w0.is_finite()
            && w1.is_finite()
            && x.abs() <= MAX_ABS_COORD
            && y.abs() <= MAX_ABS_COORD
            && w0.abs() <= MAX_ABS_COORD
            && w1.abs() <= MAX_ABS_COORD
    }) {
        return Vec::new();
    }

    // Compute scale-adaptive geometric epsilon from the polyline's own spatial & width span (`#43`).
    let mut px_min = f64::INFINITY;
    let mut py_min = f64::INFINITY;
    let mut px_max = f64::NEG_INFINITY;
    let mut py_max = f64::NEG_INFINITY;
    let mut max_w = 0.0_f64;
    for &(x, y, w0, w1) in verts {
        px_min = px_min.min(x);
        py_min = py_min.min(y);
        px_max = px_max.max(x);
        py_max = py_max.max(y);
        max_w = max_w.max(w0).max(w1);
    }
    let poly_diag = (px_max - px_min).hypot(py_max - py_min).max(max_w);
    let poly_eps = (poly_diag * 1e-9).max(f64::MIN_POSITIVE * 1e16);

    // Inspect width uniformity across active segments.
    let mut first_w: Option<f64> = None;
    let mut all_constant = true;
    let mut any_positive = false;
    for i in 0..segs {
        let (_, _, w0, w1) = verts[i];
        if w0 > poly_eps || w1 > poly_eps {
            any_positive = true;
        }
        if w0 <= poly_eps || w1 <= poly_eps {
            all_constant = false;
            continue;
        }
        match first_w {
            None => {
                first_w = Some(w0);
                if (w1 - w0).abs() > 1e-6 * w0.abs() {
                    all_constant = false;
                }
            }
            Some(fw) => {
                let tol = 1e-6 * fw.abs();
                if (w0 - fw).abs() > tol || (w1 - fw).abs() > tol {
                    all_constant = false;
                }
            }
        }
    }
    if !any_positive {
        return Vec::new();
    }

    // Shift to local origin so `i64` grid scaling retains maximum precision even at CGCS2000 coords.
    let ox = verts[0].0;
    let oy = verts[0].1;
    let shapes_to_contours = |shapes: Vec<Vec<Vec<[f64; 2]>>>| -> Vec<Vec<(f64, f64)>> {
        let mut out = Vec::new();
        for shape in shapes {
            for ring in shape {
                if ring.len() >= 3 {
                    out.push(ring.into_iter().map(|p| (p[0] + ox, p[1] + oy)).collect());
                }
            }
        }
        out
    };

    // Fast path 1: Uniform constant width -> native `i_overlay` `StrokeOffset::stroke_as::<i64>`.
    // Note: `i_overlay`'s `LineJoin::Miter(T)` takes minimum interior angle in RADIANS (~0.2 rad ≈ 11.5°
    // corresponds to a standard ~10:1 miter limit; `1.0` rad would erroneously bevel 45° corners!).
    // Variable-width polylines intentionally use the exact butt-cap trapezoid + `simplify_shape_as`
    // path below because `i_overlay`'s `VariableStrokeOffset` is round-cap-only.
    if all_constant {
        if let Some(w) = first_w {
            if w > poly_eps {
                let path: Vec<[f64; 2]> = verts.iter().map(|v| [v.0 - ox, v.1 - oy]).collect();
                let style = StrokeStyle::new(w)
                    .line_join(LineJoin::Miter(VERTEX_WIDTH_MITER_ANGLE))
                    .start_cap(LineCap::Butt)
                    .end_cap(LineCap::Butt);
                let shapes = path.stroke_as::<i64>(style, closed);
                let out = shapes_to_contours(shapes);
                if !out.is_empty() {
                    return out;
                }
            }
        }
    }

    // General path (tapered / step widths / mixed zero+wide segments): per-segment trapezoids plus
    // vertex join wedges in local coordinates, boolean-unioned via `simplify_shape_as::<i64>`.
    let raw_quads = var_width_segment_polys(verts, closed, (ox, oy), poly_eps);
    if raw_quads.is_empty() {
        return Vec::new();
    }
    let shapes = raw_quads.simplify_shape_as::<i64>(FillRule::NonZero);
    let out = shapes_to_contours(shapes);
    if !out.is_empty() {
        return out;
    }
    raw_quads
        .into_iter()
        .map(|q| q.into_iter().map(|p| (p[0] + ox, p[1] + oy)).collect())
        .collect()
}

/// One active wide segment in local coordinates:
/// `(start, end, unit direction, start half-width, end half-width)`.
type WidthSeg = ([f64; 2], [f64; 2], [f64; 2], f64, f64);

/// Per-segment butt trapezoids plus the outer-corner join wedge between every pair of adjacent wide
/// segments, all oriented CCW for a `FillRule::NonZero` union. Zero-length segments are skipped
/// without breaking adjacency; zero-width segments break it (no join across a hairline gap).
fn var_width_segment_polys(
    verts: &[(f64, f64, f64, f64)],
    closed: bool,
    origin: (f64, f64),
    eps: f64,
) -> Vec<Vec<[f64; 2]>> {
    let n = verts.len();
    let segs = if closed { n } else { n - 1 };
    let mut polys: Vec<Vec<[f64; 2]>> = Vec::new();
    let (mut first, mut prev): (Option<WidthSeg>, Option<WidthSeg>) = (None, None);
    let mut broken_before_first = false;
    for i in 0..segs {
        let (x0, y0, w0, w1) = verts[i];
        let (x1, y1, _, _) = verts[(i + 1) % n];
        let (dx, dy) = (x1 - x0, y1 - y0);
        let len = dx.hypot(dy);
        if len < eps {
            continue;
        }
        if w0 <= eps && w1 <= eps {
            broken_before_first |= first.is_none();
            prev = None;
            continue;
        }
        let a = [x0 - origin.0, y0 - origin.1];
        let b = [x1 - origin.0, y1 - origin.1];
        let (nx, ny) = (-dy / len, dx / len);
        let (hw0, hw1) = (w0 * 0.5, w1 * 0.5);
        polys.push(vec![
            [a[0] - nx * hw0, a[1] - ny * hw0],
            [b[0] - nx * hw1, b[1] - ny * hw1],
            [b[0] + nx * hw1, b[1] + ny * hw1],
            [a[0] + nx * hw0, a[1] + ny * hw0],
        ]);
        let seg: WidthSeg = (a, b, [dx / len, dy / len], hw0, hw1);
        if let Some(p) = prev {
            polys.extend(vertex_join_wedge(&p, &seg, eps));
        }
        if first.is_none() {
            first = Some(seg);
        }
        prev = Some(seg);
    }
    if closed && !broken_before_first {
        if let (Some(p), Some(f)) = (prev, first) {
            polys.extend(vertex_join_wedge(&p, &f, eps));
        }
    }
    polys
}

/// Outer-corner wedge filling the gap between segment `a`'s end cap and segment `b`'s start cap at
/// their shared vertex (#1164). Only continuous widths join (AutoCAD keeps a butt step where the end
/// width differs from the next start width); the corner is mitered like `StrokeOffset`'s
/// `LineJoin::Miter(VERTEX_WIDTH_MITER_ANGLE)` and beveled when the interior angle is sharper.
fn vertex_join_wedge(a: &WidthSeg, b: &WidthSeg, eps: f64) -> Option<Vec<[f64; 2]>> {
    let (_, v, da, _, hw_a) = *a;
    let (v_b, _, db, hw_b, _) = *b;
    let hw = 0.5 * (hw_a + hw_b);
    let continuous = (hw_a - hw_b).abs() <= 1e-6 * hw + eps;
    if (v[0] - v_b[0]).hypot(v[1] - v_b[1]) > eps || hw <= eps || !continuous {
        return None;
    }
    let cross = da[0] * db[1] - da[1] * db[0];
    let dot = da[0] * db[0] + da[1] * db[1];
    if cross.abs() <= 1e-12 {
        return None; // Collinear: the butt caps already abut.
    }
    // The outer side is opposite the turn (right of travel for a CCW turn).
    let side = if cross > 0.0 { -1.0 } else { 1.0 };
    let (na, nb) = ([-da[1], da[0]], [-db[1], db[0]]);
    let pa = [v[0] + side * hw_a * na[0], v[1] + side * hw_a * na[1]];
    let pb = [v[0] + side * hw_b * nb[0], v[1] + side * hw_b * nb[1]];
    let mut wedge = vec![v, pa];
    let interior = std::f64::consts::PI - cross.abs().atan2(dot);
    if interior >= VERTEX_WIDTH_MITER_ANGLE {
        // Intersection of both outer offset lines: distance `hw / cos(turn / 2)` along the bisector.
        let k = side * hw / (1.0 + dot);
        wedge.push([v[0] + k * (na[0] + nb[0]), v[1] + k * (na[1] + nb[1])]);
    }
    wedge.push(pb);
    let area2: f64 = (0..wedge.len())
        .map(|i| {
            let (p, q) = (wedge[i], wedge[(i + 1) % wedge.len()]);
            p[0] * q[1] - q[0] * p[1]
        })
        .sum();
    if area2 < 0.0 {
        wedge.reverse();
    }
    Some(wedge)
}

#[cfg(test)]
mod tests {
    use super::*;
    use acadrust::entities::{TableCell, TableRow};

    #[test]
    fn test_merged_table_layout_synthesizes_fallback_columns_when_empty() {
        let mut tb = Table::default();
        let mut r0 = TableRow::default();
        r0.height = 6.0;
        r0.cells = vec![TableCell::default(), TableCell::default(), TableCell::default()];
        let mut r1 = TableRow::default();
        r1.height = 6.0;
        r1.cells = vec![TableCell::default(), TableCell::default()];
        tb.columns.clear();
        tb.rows = vec![r0, r1];
        assert!(tb.columns.is_empty());

        let layout = MergedTableLayout::from_table(&tb).expect("fallback columns must be synthesized");
        assert_eq!(layout.n_rows, 2);
        assert_eq!(layout.n_cols, 3);
        assert_eq!(layout.xs.len(), 4);
        assert!(layout.xs[3] > layout.xs[0]);
    }

    #[test]
    fn test_var_width_quads_handles_non_finite_without_panic_and_miters_45_deg() {
        // Non-finite coords must return empty safely rather than panicking inside `i_overlay`.
        assert!(build_var_width_quads(&[(0.0, 0.0, 1.0, 1.0), (f64::NAN, 10.0, 1.0, 1.0)], false).is_empty());
        assert!(build_var_width_quads(&[(0.0, 0.0, 1e15, 1e15), (10.0, 0.0, 1e15, 1e15)], false).is_empty());

        // 45-degree acute bend: with Miter(0.2 rad ≈ 11.5°), outer corner extends cleanly to a sharp miter point
        // (well beyond the bevel radius of ~1.0 when width=2.0).
        let v = vec![
            (0.0, 0.0, 2.0, 2.0),
            (10.0, 0.0, 2.0, 2.0),
            (10.0 - 7.0710678, 7.0710678, 2.0, 2.0),
        ];
        let contours = build_var_width_quads(&v, false);
        assert!(!contours.is_empty());
        let max_x = contours
            .iter()
            .flat_map(|r| r.iter())
            .map(|p| p.0)
            .fold(f64::NEG_INFINITY, f64::max);
        // True miter apex for 45° corner with half-width 1.0 is at x = 10 + 1 / tan(22.5°) ≈ 12.414
        assert!(
            max_x > 12.0,
            "45-degree corner should miter sharply (x ≈ 12.41), got max_x={max_x}"
        );
    }

    #[test]
    fn test_merged_table_layout_honors_rotation_and_table_style_flow_up() {
        let mut doc = CadDocument::new();
        let mut style = acadrust::objects::TableStyle::new("UP_STYLE");
        style.flow_direction = TableFlowDirection::Up;
        let style_h = acadrust::Handle::new(0x1234);
        doc.objects.insert(style_h, ObjectType::TableStyle(Box::new(style)));

        let mut tb = Table::default();
        tb.insertion_point = acadrust::types::Vector3::new(10.0, 20.0, 0.0);
        // 90-degree CCW table rotation: horizontal_direction = (0, 1)
        tb.horizontal_direction = acadrust::types::Vector3::new(0.0, 1.0, 0.0);
        tb.table_style_handle = Some(style_h);
        let mut c0 = acadrust::entities::TableColumn::default();
        c0.width = 50.0;
        tb.columns = vec![c0];
        let mut r0 = TableRow::default();
        r0.height = 10.0;
        r0.cells = vec![TableCell::default()];
        tb.rows = vec![r0];

        let layout = MergedTableLayout::from_table_with_doc(Some(&doc), &tb).expect("layout");
        // Flow up: local ys[1] > ys[0] (20 -> 30)
        assert!((layout.ys[1] - 30.0).abs() < 1e-6);
        assert!((layout.rotation_rad - std::f64::consts::FRAC_PI_2).abs() < 1e-6);
        // Rotated 90° CCW: local (+50, 0) maps to (10, 70), local (0, +10) maps to (0, 20)
        let p_col = layout.to_world(60.0, 20.0);
        assert!((p_col.0 - 10.0).abs() < 1e-6 && (p_col.1 - 70.0).abs() < 1e-6);
        let p_row = layout.to_world(10.0, 30.0);
        assert!((p_row.0 - 0.0).abs() < 1e-6 && (p_row.1 - 20.0).abs() < 1e-6);
    }

    #[test]
    fn test_world_bounds_projects_outer_corners_1710() {
        let mut tb = Table::default();
        tb.insertion_point = acadrust::types::Vector3::new(0.0, 0.0, 0.0);
        let s = std::f64::consts::FRAC_1_SQRT_2;
        tb.horizontal_direction = acadrust::types::Vector3::new(s, s, 0.0);
        let mut c0 = acadrust::entities::TableColumn::default();
        c0.width = 100.0;
        tb.columns = vec![c0];
        let mut r0 = TableRow::default();
        r0.height = 40.0;
        r0.cells = vec![TableCell::default()];
        tb.rows = vec![r0];
        let layout = MergedTableLayout::from_table(&tb).expect("layout");
        // A further 45 deg placement (net 90 deg): columns run +Y, rows (flowing down) run +X.
        let (c, sn) = (s, s);
        let b = layout.world_bounds(|x, y| (100.0 + c * x - sn * y, 100.0 + sn * x + c * y));
        let want = [100.0, 100.0, 140.0, 200.0];
        for (g, w) in b.iter().zip(want) {
            assert!((g - w).abs() < 1e-9, "got {b:?}, want {want:?}");
        }
    }

    /// Signed height of the first row of a one-row table whose style flows
    /// `style_dir`, after `own` sets the table's own direction: `+10` when the
    /// rows go up, `-10` when they go down.
    fn first_row_rise(style_dir: TableFlowDirection, own: impl FnOnce(&mut Table)) -> f64 {
        let mut doc = CadDocument::new();
        let mut style = acadrust::objects::TableStyle::new("FLOW_STYLE");
        style.flow_direction = style_dir;
        let style_h = acadrust::Handle::new(0x2345);
        doc.objects.insert(style_h, ObjectType::TableStyle(Box::new(style)));

        let mut tb = Table::default();
        tb.table_style_handle = Some(style_h);
        let mut c0 = acadrust::entities::TableColumn::default();
        c0.width = 50.0;
        tb.columns = vec![c0];
        let mut r0 = TableRow::default();
        r0.height = 10.0;
        r0.cells = vec![TableCell::default()];
        tb.rows = vec![r0];
        own(&mut tb);

        let layout = MergedTableLayout::from_table_with_doc(Some(&doc), &tb).expect("layout");
        layout.ys[1] - layout.ys[0]
    }

    /// An R2010+ DWG keeps the table's own flow direction in its base cell
    /// style: the override bit says it is set, the property bit says up.
    fn base_style_flow(override_set: bool, up: bool) -> impl FnOnce(&mut Table) {
        use acadrust::entities::{CellStyle, CellStylePropertyFlags as P};
        move |tb: &mut Table| {
            let mut base = CellStyle::new();
            if override_set {
                base.override_flags |= P::FLOW_DIRECTION_BOTTOM_TO_TOP.bits() as i32;
            }
            if up {
                base.property_flags |= P::FLOW_DIRECTION_BOTTOM_TO_TOP;
            }
            tb.base_style = Some(base);
        }
    }

    fn legacy_flow(direction: i16) -> impl FnOnce(&mut Table) {
        move |tb: &mut Table| {
            use acadrust::entities::LegacyTableStyleOverride as Older;
            tb.legacy_style_override = Some(Older {
                flags: Older::FLOW_DIRECTION,
                flow_direction: Some(direction),
                ..Default::default()
            });
        }
    }

    #[test]
    fn test_table_own_flow_direction_goes_before_table_style_both_ways() {
        let (up, down) = (TableFlowDirection::Up, TableFlowDirection::Down);
        // The base cell style's explicit Down beats the style's Up.
        assert_eq!(first_row_rise(up, base_style_flow(true, false)), -10.0);
        // The base cell style's explicit Up beats the style's Down.
        assert_eq!(first_row_rise(down, base_style_flow(true, true)), 10.0);
        // A legacy override of 0 (Down) beats the style's Up.
        assert_eq!(first_row_rise(up, legacy_flow(0)), -10.0);
        // A legacy override of 1 (Up) beats the style's Down.
        assert_eq!(first_row_rise(down, legacy_flow(1)), 10.0);
        // The legacy override goes before the base cell style.
        assert_eq!(
            first_row_rise(up, |tb| {
                base_style_flow(true, true)(tb);
                legacy_flow(0)(tb);
            }),
            -10.0
        );
    }

    #[test]
    fn test_table_without_own_flow_direction_follows_table_style() {
        let (up, down) = (TableFlowDirection::Up, TableFlowDirection::Down);
        assert_eq!(first_row_rise(up, |_| {}), 10.0);
        assert_eq!(first_row_rise(down, |_| {}), -10.0);
        // A base cell style that does not override the flow direction is not
        // the table's own, whatever its property bit says.
        assert_eq!(first_row_rise(up, base_style_flow(false, false)), 10.0);
        assert_eq!(first_row_rise(down, base_style_flow(false, true)), -10.0);
        // A legacy record that leaves the direction unset is not one either.
        assert_eq!(
            first_row_rise(up, |tb| {
                tb.legacy_style_override = Some(Default::default());
            }),
            10.0
        );
    }

    #[test]
    fn test_stage1_i_overlay_var_width_polyline_miter_variable_and_arrow() {
        // 1. Constant-width L-shape: StrokeOffset merges corner cleanly into 1 polygon (no gap/overlap).
        let l_verts = vec![
            (0.0, 0.0, 4.0, 4.0),
            (10.0, 0.0, 4.0, 4.0),
            (10.0, 10.0, 4.0, 4.0),
        ];
        let l_out = build_var_width_quads(&l_verts, false);
        assert_eq!(l_out.len(), 1, "constant-width L-stroke must merge into 1 clean contour");

        // 2. Continuously varying width: VariableStrokeOffset produces valid filled contour.
        let v_verts = vec![
            (0.0, 0.0, 2.0, 6.0),
            (10.0, 0.0, 6.0, 2.0),
            (20.0, 0.0, 2.0, 2.0),
        ];
        let v_out = build_var_width_quads(&v_verts, false);
        assert_eq!(v_out.len(), 1, "variable-width stroke must produce 1 clean contour");

        // 3. Discontinuous CAD arrow (wide head tapering to 0 + thin shaft): SimplifyShape unions cleanly.
        let arrow = vec![
            (0.0, 0.0, 0.0, 6.0),
            (8.0, 0.0, 2.0, 2.0),
            (20.0, 0.0, 0.0, 0.0),
        ];
        let a_out = build_var_width_quads(&arrow, false);
        assert_eq!(a_out.len(), 1, "tapered arrow + shaft must union via SimplifyShape into 1 contour");
    }

    /// Even-odd point-in-contours probe (holes flip parity), mirroring the `EvenOdd` raster fill.
    fn contours_cover(contours: &[Vec<(f64, f64)>], x: f64, y: f64) -> bool {
        let mut inside = false;
        for ring in contours {
            for i in 0..ring.len() {
                let (a, b) = (ring[i], ring[(i + 1) % ring.len()]);
                if (a.1 > y) != (b.1 > y) && x < a.0 + (y - a.1) * (b.0 - a.0) / (b.1 - a.1) {
                    inside = !inside;
                }
            }
        }
        inside
    }

    #[test]
    fn test_var_width_polyline_continuous_width_vertex_miters_outer_corner() {
        // #1164: seg B tapers 10 -> 20 but its start width equals seg A's end width, so the outer
        // corner at (100, 0) must stay solid up to the miter apex (105, -5), exactly like the
        // constant-width stroke, instead of leaving a 5x5 notch between the two butt caps.
        for end_b in [10.0, 20.0] {
            let out = build_var_width_quads(
                &[(0.0, 0.0, 10.0, 10.0), (100.0, 0.0, 10.0, end_b), (100.0, 100.0, 0.0, 0.0)],
                false,
            );
            assert!(contours_cover(&out, 102.5, -2.5), "end_b={end_b}: outer corner notch");
            assert!(contours_cover(&out, 104.5, -4.5), "end_b={end_b}: miter apex missing");
            assert!(!contours_cover(&out, 105.5, -5.5), "end_b={end_b}: join overshoots miter");
            assert!(contours_cover(&out, 50.0, 0.0) && contours_cover(&out, 100.0, 50.0));
        }
        // Mirrored (clockwise) turn joins on the other side.
        let cw = build_var_width_quads(
            &[(0.0, 0.0, 10.0, 10.0), (100.0, 0.0, 10.0, 20.0), (100.0, -100.0, 0.0, 0.0)],
            false,
        );
        assert!(contours_cover(&cw, 102.5, 2.5) && contours_cover(&cw, 104.5, 4.5));
    }

    #[test]
    fn test_var_width_polyline_step_width_and_hairpin_keep_no_spurious_join() {
        // Negative: a width step at the vertex (end 10 != next start 4) keeps AutoCAD's butt step.
        let step = build_var_width_quads(
            &[(0.0, 0.0, 10.0, 10.0), (100.0, 0.0, 4.0, 4.0), (100.0, 100.0, 0.0, 0.0)],
            false,
        );
        assert!(!step.is_empty());
        assert!(!contours_cover(&step, 101.0, -3.0), "step width must not grow a join wedge");
        // Negative: a zero-width segment between two wide ones breaks adjacency (no join across it).
        let gap = build_var_width_quads(
            &[
                (0.0, 0.0, 4.0, 4.0),
                (10.0, 0.0, 0.0, 0.0),
                (10.0, 10.0, 4.0, 4.0),
                (0.0, 10.0, 0.0, 0.0),
            ],
            false,
        );
        assert!(!contours_cover(&gap, 11.5, -1.5) && !contours_cover(&gap, 11.5, 11.5));
        // Extreme: a ~2.9 deg hairpin (below VERTEX_WIDTH_MITER_ANGLE) bevels instead of spiking
        // out to the ~40-unit miter apex.
        let hairpin = build_var_width_quads(
            &[(0.0, 0.0, 2.0, 2.0), (10.0, 0.0, 2.0, 4.0), (0.0, 0.5, 0.0, 0.0)],
            false,
        );
        let max_x = hairpin.iter().flatten().map(|p| p.0).fold(f64::NEG_INFINITY, f64::max);
        assert!(max_x > 10.0 && max_x < 11.5, "hairpin must bevel, got max_x={max_x}");
    }

    #[test]
    fn test_var_width_tapered_bulge_chords_have_no_wedge_gaps_and_closed_wraps() {
        // Tessellated semicircle R=50 tapering 0 -> 20 (48 chords, interpolated widths): every
        // chord vertex's outer side must be inked (no wedge-shaped white seams along the rim).
        let (r, m) = (50.0_f64, 48_usize);
        let mut verts: Vec<(f64, f64, f64, f64)> = (0..m)
            .map(|k| {
                let a = std::f64::consts::PI * k as f64 / m as f64;
                let (w0, w1) = (20.0 * k as f64 / m as f64, 20.0 * (k + 1) as f64 / m as f64);
                (r * a.cos(), r * a.sin(), w0, w1)
            })
            .collect();
        verts.push((-r, 0.0, 0.0, 0.0));
        let arc = build_var_width_quads(&verts, false);
        for k in 1..m {
            let a = std::f64::consts::PI * k as f64 / m as f64;
            let rr = r + 0.45 * 20.0 * k as f64 / m as f64;
            assert!(contours_cover(&arc, rr * a.cos(), rr * a.sin()), "seam at chord vertex {k}");
        }
        // Closed variable-width square: the wrap-around vertex (0, 0) is joined too.
        let sq = build_var_width_quads(
            &[(0.0, 0.0, 2.0, 2.0), (10.0, 0.0, 2.0, 2.0), (10.0, 10.0, 2.0, 4.0), (0.0, 10.0, 4.0, 2.0)],
            true,
        );
        assert!(contours_cover(&sq, -0.9, -0.9) && contours_cover(&sq, 10.9, -0.9));
        assert!(!contours_cover(&sq, 5.0, 5.0), "closed ring must keep its hole");
    }

    #[test]
    fn analytical_hatch_coverage_and_nyquist_branching() {
        let single_line = vec![HatchPatternLine {
            angle: 0.0,
            base_point: Vector2::new(0.0, 0.0),
            offset: Vector2::new(0.0, 1.0),
            dash_lengths: Vec::new(),
        }];
        assert!((analytical_hatch_coverage(&single_line, 0.30, 0.95) - 1.0).abs() < 1e-9);
        let mid_cov = analytical_hatch_coverage(&single_line, 1.5, 0.95);
        assert!((mid_cov - (0.95 / 1.5)).abs() < 1e-9, "mid_cov={mid_cov}");

        let cross = vec![
            HatchPatternLine {
                angle: 0.0,
                base_point: Vector2::new(0.0, 0.0),
                offset: Vector2::new(0.0, 2.0),
                dash_lengths: Vec::new(),
            },
            HatchPatternLine {
                angle: PI * 0.5,
                base_point: Vector2::new(0.0, 0.0),
                offset: Vector2::new(2.0, 0.0),
                dash_lengths: Vec::new(),
            },
        ];
        let expected = 1.0 - (1.0 - 0.5_f64) * (1.0 - 0.5_f64);
        assert!((analytical_hatch_coverage(&cross, 1.0, 1.0) - expected).abs() < 1e-9);

        // Build a closed square Hatch with dense ANSI31 vs resolvable ANSI31.
        let mut h = Hatch::default();
        h.is_solid = false;
        h.pattern.name = "ANSI31".to_string();
        h.pattern_scale = 1.0;
        let mut lp = acadrust::entities::BoundaryPath::new();
        for (a, b) in [
            ((0.0, 0.0), (100.0, 0.0)),
            ((100.0, 0.0), (100.0, 100.0)),
            ((100.0, 100.0), (0.0, 100.0)),
            ((0.0, 100.0), (0.0, 0.0)),
        ] {
            lp.edges.push(acadrust::entities::BoundaryEdge::Line(
                acadrust::entities::LineEdge {
                    start: Vector2::new(a.0, a.1),
                    end: Vector2::new(b.0, b.1),
                },
            ));
        }
        h.paths.push(lp);

        let sub = generate_hatch_pattern_or_coverage(
            &h,
            HatchRenderParams {
                wcs_bbox: (0.0, 0.0, 100.0, 100.0),
                px_per_unit: 0.1,
                max_segs: 3500,
                stroke_px: 0.95,
            },
            &crate::transform::Mat4::IDENTITY,
        )
        .expect("sub-Nyquist hatch must produce SolidCoverage");
        match sub {
            HatchPatternOutput::SolidCoverage(cov) => {
                assert!((cov - 1.0).abs() < 1e-6, "expected full coverage, got {cov}");
            }
            HatchPatternOutput::Segments(_) => panic!("sub-Nyquist hatch must not emit sparse lines"),
        }

        let wide = generate_hatch_pattern_or_coverage(
            &h,
            HatchRenderParams {
                wcs_bbox: (0.0, 0.0, 100.0, 100.0),
                px_per_unit: 2.0,
                max_segs: 3500,
                stroke_px: 0.95,
            },
            &crate::transform::Mat4::IDENTITY,
        )
        .expect("resolvable hatch must produce Segments");
        assert!(matches!(wide, HatchPatternOutput::Segments(ref s) if s.len() >= 40));

        // 1000x scaled INSERT turns local spacing 3.175 into 3175 world units (resolvable, NOT solid).
        let scaled_1000 = crate::transform::Mat4::from_affine2d([1000.0, 0.0, 0.0, 1000.0, 0.0, 0.0]);
        let scaled_out = generate_hatch_pattern_or_coverage(
            &h,
            HatchRenderParams {
                wcs_bbox: (0.0, 0.0, 100_000.0, 100_000.0),
                px_per_unit: 0.002,
                max_segs: 3500,
                stroke_px: 0.95,
            },
            &scaled_1000,
        )
        .expect("1000x scaled hatch");
        assert!(
            matches!(scaled_out, HatchPatternOutput::Segments(_)),
            "1000x scaled INSERT hatch must use world spacing, not collapse to SolidCoverage: {scaled_out:?}"
        );
    }

    /// An 8x8 square HATCH carrying `lines` as its decoded custom pattern families.
    fn custom_pattern_square(lines: Vec<HatchPatternLine>) -> Hatch {
        let mut h = Hatch::default();
        h.is_solid = false;
        h.pattern.name = "USER_MANY".to_string();
        h.pattern.lines = lines;
        let mut lp = acadrust::entities::BoundaryPath::new();
        for (a, b) in [
            ((0.0, 0.0), (8.0, 0.0)),
            ((8.0, 0.0), (8.0, 8.0)),
            ((8.0, 8.0), (0.0, 8.0)),
            ((0.0, 8.0), (0.0, 0.0)),
        ] {
            lp.edges.push(acadrust::entities::BoundaryEdge::Line(
                acadrust::entities::LineEdge {
                    start: Vector2::new(a.0, a.1),
                    end: Vector2::new(b.0, b.1),
                },
            ));
        }
        h.paths.push(lp);
        h
    }

    /// `n` horizontal families, each contributing exactly one line inside the square.
    fn stacked_families(n: usize, offset_y: f64) -> Vec<HatchPatternLine> {
        (0..n)
            .map(|i| HatchPatternLine {
                angle: 0.0,
                base_point: Vector2::new(0.0, (i as f64 + 0.5) * 8.0 / n as f64),
                offset: Vector2::new(0.0, offset_y),
                dash_lengths: Vec::new(),
            })
            .collect()
    }

    fn square_params(px_per_unit: f64, max_segs: usize) -> HatchRenderParams {
        HatchRenderParams {
            wcs_bbox: (0.0, 0.0, 8.0, 8.0),
            px_per_unit,
            max_segs,
            stroke_px: 0.95,
        }
    }

    #[test]
    fn custom_pattern_families_past_64_are_all_drawn() {
        // Landscape / vegetation .pat files ship 69..232 families; 64 is the old cut-off control.
        for n in [64usize, 65, 80, 232] {
            let h = custom_pattern_square(stacked_families(n, 8.0));
            let out = generate_hatch_pattern_or_coverage(
                &h,
                square_params(200.0, 3500),
                &crate::transform::Mat4::IDENTITY,
            )
            .expect("resolvable custom pattern");
            let segs = match out {
                HatchPatternOutput::Segments(segs) => segs,
                other => panic!("{n} families at 1600 px spacing must stay vector: {other:?}"),
            };
            let mut ys: Vec<i64> = segs.iter().map(|(a, _)| (a[1] * 1e6).round() as i64).collect();
            ys.sort_unstable();
            ys.dedup();
            assert_eq!(ys.len(), n, "{n} families must give {n} distinct lines");
            let top = ((n as f64 - 0.5) * 8.0 / n as f64 * 1e6).round() as i64;
            assert_eq!(ys.last().copied(), Some(top), "the last family ({n}) must be drawn");
        }
    }

    #[test]
    fn sub_nyquist_custom_families_past_64_still_count_toward_coverage() {
        // 80 equally dense families: every one must darken the fill, not only the first 64.
        let n = 80usize;
        // 1 px spacing (< 2 * stroke) with a 10% dash duty cycle: each family covers 9.5%.
        let dotted = |n| {
            let mut lines = stacked_families(n, 0.1);
            lines.iter_mut().for_each(|pl| pl.dash_lengths = vec![0.01, -0.09]);
            lines
        };
        let h = custom_pattern_square(dotted(n));
        let out = generate_hatch_pattern_or_coverage(
            &h,
            square_params(10.0, 3500),
            &crate::transform::Mat4::IDENTITY,
        )
        .expect("sub-Nyquist custom pattern");
        let cov = match out {
            HatchPatternOutput::SolidCoverage(cov) => cov,
            other => panic!("1 px spacing must fold into coverage: {other:?}"),
        };
        let cov_k: f64 = 0.1 * 0.95;
        let expected = 1.0 - (1.0 - cov_k).powi(n as i32);
        let first_64 = 1.0 - (1.0 - cov_k).powi(64);
        assert!(
            (cov - expected).abs() < 1e-9,
            "coverage {cov} must include all {n} families ({expected})"
        );
        assert!(
            cov - first_64 > 1e-4,
            "families 65..{n} must darken the fill: {cov} vs {first_64}"
        );
        assert!((cov - analytical_hatch_coverage(&dotted(n), 10.0, 0.95)).abs() < 1e-9);
    }

    #[test]
    fn family_count_is_bounded_by_the_line_budget_not_by_definition_order() {
        // A hostile pattern: many families whose spacing exceeds the hatch, so each yields one line.
        // The kept families must stop at the line budget, never at a fixed family count.
        let n = 1500usize;
        let h = custom_pattern_square(stacked_families(n, 100.0));
        let out = generate_hatch_pattern_or_coverage(
            &h,
            square_params(200.0, 5000),
            &crate::transform::Mat4::IDENTITY,
        )
        .expect("budgeted custom pattern");
        let segs = match out {
            HatchPatternOutput::Segments(segs) => segs,
            other => panic!("budgeted families must still draw the ones that fit: {other:?}"),
        };
        let mut ys: Vec<i64> = segs.iter().map(|(a, _)| (a[1] * 1e6).round() as i64).collect();
        ys.sort_unstable();
        ys.dedup();
        // max(5000, 1000) lines of budget, one line per family: all 1500 fit, 65th onward included.
        assert_eq!(ys.len(), n, "every family within the line budget must be drawn");

        let h = custom_pattern_square(stacked_families(n, 100.0));
        let out = generate_hatch_pattern_or_coverage(
            &h,
            square_params(200.0, 10),
            &crate::transform::Mat4::IDENTITY,
        )
        .expect("budgeted custom pattern");
        let segs = match out {
            HatchPatternOutput::Segments(segs) => segs,
            other => panic!("budgeted families must still draw the ones that fit: {other:?}"),
        };
        // The floor budget of 1000 lines keeps the first 1000 families; `max_segs` caps the output.
        assert_eq!(segs.len(), 10, "max_segs must cap emitted segments");
    }
}
