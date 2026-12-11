//! Shared high-fidelity CAD geometry helpers for both `render.rs` (raster) and `pdf_export.rs` (vector PDF):
//! - `MergedTableLayout`: honours `ACAD_TABLE` `merged_ranges` + `merge_width`/`merge_height` (skips interior gridlines, centers text in merged spans)
//! - `generate_hatch_pattern_segments`: renders native DWG `Hatch.pattern.lines` + built-in `acad.pat` fallback (`ANSI31..38`, `AR-CONC`, `AR-SAND`, `AR-HBONE`, `GRAVEL`, `EARTH`, `DOTS`, etc.)
//! - `lwpoly_var_width_quads`: tapered / thick `LwPolyline` segments (`start_width` / `end_width` / `constant_width`)

use acadrust::entities::{Hatch, HatchPatternLine, Table};
use acadrust::types::Vector2;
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

pub(crate) struct MergedTableLayout {
    pub(crate) n_rows: usize,
    pub(crate) n_cols: usize,
    pub(crate) xs: Vec<f64>,
    pub(crate) ys: Vec<f64>,
    ranges: Vec<MergeRect>,
    owner: Vec<Vec<usize>>, // usize::MAX = unmerged
}

impl MergedTableLayout {
    pub(crate) fn from_table(tb: &Table) -> Option<Self> {
        let n_rows = tb.rows.len();
        let max_row_cols = tb.rows.iter().map(|r| r.cells.len()).max().unwrap_or(0);
        let n_cols = tb.columns.len().max(max_row_cols);
        if n_rows == 0 || n_cols == 0 {
            return None;
        }
        let ox = tb.insertion_point.x;
        let oy = tb.insertion_point.y;
        let avg_rh = tb
            .rows
            .iter()
            .filter(|r| r.height.is_finite() && r.height > 1e-6)
            .map(|r| r.height)
            .next()
            .unwrap_or_else(|| {
                tb.columns
                    .iter()
                    .filter(|c| c.width.is_finite() && c.width > 1e-6)
                    .map(|c| c.width * 0.25)
                    .next()
                    .unwrap_or(5.0)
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
            ys.push(ys[ys.len() - 1] - rh);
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
            ranges,
            owner,
        })
    }

    /// Horizontal border segments `(x0, x1, y)` skipping interior borders of merged cells.
    pub(crate) fn horiz_segments(&self) -> Vec<(f64, f64, f64)> {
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
    pub(crate) fn vert_segments(&self) -> Vec<(f64, f64, f64)> {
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
    pub(crate) fn anchor_rect(&self, r: usize, c: usize) -> Option<(f64, f64, f64, f64)> {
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
    pub(crate) fn anchor_span(&self, r: usize, c: usize) -> Option<(usize, usize, usize, usize)> {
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
    pub(crate) fn base_text_height(&self, tb: &Table) -> f64 {
        let mut rhs: Vec<f64> = (0..self.n_rows)
            .map(|ri| (self.ys[ri] - self.ys[ri + 1]).abs())
            .filter(|&v| v > 1e-6)
            .collect();
        rhs.sort_by(|a, b| a.total_cmp(b));
        let min_rh = rhs.first().copied().unwrap_or(6.0);
        let max_rh = rhs.last().copied().unwrap_or(min_rh);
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
            return explicit[explicit.len() / 2].max(0.5);
        }
        let total_w = (self.xs[self.n_cols] - self.xs[0]).abs().max(1.0);
        let avg_cw = total_w / (self.n_cols.max(1) as f64);
        (min_rh * 0.36).min(avg_cw * 0.16).max(0.5)
    }
}

/// Wrap & scale table cell text so every line fits cleanly inside `(cw, rh)`.
pub(crate) fn fit_table_cell_lines(
    txt: &str,
    cw: f64,
    rh: f64,
    base_ch: f64,
    wf: f64,
) -> (f64, Vec<String>) {
    let rh_safe = rh.abs().max(1e-6);
    let base_safe = if base_ch.is_finite() && base_ch > 1e-6 {
        base_ch
    } else {
        rh_safe * 0.35
    };
    let floor_ch = (rh_safe * 0.04).max(1e-6);
    let mut eff_ch = base_safe.min(rh_safe * 0.44).max(floor_ch);
    let min_ch = (base_safe * 0.28).min(eff_ch).max(floor_ch);
    let wrap_at = |ch_h: f64| -> Vec<String> {
        let char_unit = ch_h * wf * 1.10;
        let mut lines: Vec<String> = Vec::new();
        for para in txt.split('\n') {
            let p = para.trim();
            if p.is_empty() {
                continue;
            }
            let mut cur = String::new();
            let mut u_acc = 0.0f64;
            for ch in p.chars() {
                let cu = if ch.is_ascii() { 0.62 } else { 1.05 };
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

    let char_unit = eff_ch * wf * 1.10;
    let max_line_units = wrapped
        .iter()
        .map(|l| l.chars().map(|c| if c.is_ascii() { 0.62 } else { 1.05 }).sum::<f64>())
        .fold(1.0f64, f64::max);
    let fit_w = ((cw * 0.90) / (max_line_units * char_unit).max(1e-6)).min(1.0);
    eff_ch = (eff_ch * fit_w).max(min_ch * 0.8);
    (eff_ch, wrapped)
}

/// Extract leading/dominant inline MTEXT `\C<aci>;` color override if present
/// (e.g. `\C0;` ByBlock or `\C256;` ByLayer overriding an entity-level red color).
pub(crate) fn extract_mtext_inline_aci(raw: &str) -> Option<i16> {
    let bytes = raw.as_bytes();
    let mut i = 0usize;
    let mut found: Option<i16> = None;
    let mut c_count = 0usize;
    while i + 2 < bytes.len() {
        if bytes[i] == b'\\' && bytes[i + 1] == b'C' {
            if let Some(semi) = raw[i + 2..].find(';') {
                let tok = &raw[i + 2..i + 2 + semi];
                if let Ok(aci) = tok.parse::<i16>() {
                    if (0..=256).contains(&aci) {
                        // Prefer ByLayer(256)/ByBlock(0)/ACI 7 body color if present near the start,
                        // or the first leading \C code before substantial plain text.
                        if found.is_none() || aci == 256 || aci == 0 {
                            found = Some(aci);
                        }
                        c_count += 1;
                        if c_count >= 3 {
                            break;
                        }
                    }
                }
                i += 2 + semi + 1;
                continue;
            }
        }
        i += 1;
    }
    found
}

// ============================================================================
// 2. Native Vector HATCH Pattern Generator (DWG pattern.lines + acad.pat fallback)
// ============================================================================

/// Built-in standard `acad.pat` definitions (angle_deg, origin_x, origin_y, local_dx, local_dy, dashes).
/// Note: in `acad.pat` text format, `(local_dx, local_dy)` is in the line's rotated local frame,
/// so we rotate it into OCS when constructing `HatchPatternLine`.
fn builtin_pat_lines(name_upper: &str, scale: f64, extra_angle_rad: f64) -> Vec<HatchPatternLine> {
    let sc = if scale.is_finite() && scale > 1e-5 { scale } else { 1.0 };
    // (angle_deg, bx, by, local_dx, local_dy, dashes)
    let raw: &[(&[f64], &[f64])] = match name_upper {
        "ANSI31" | "STEEL" => &[(&[45.0, 0.0, 0.0, 0.0, 3.175], &[])],
        "ANSI32" => &[
            (&[45.0, 0.0, 0.0, 0.0, 9.525], &[]),
            (&[45.0, 4.49013, 0.0, 0.0, 9.525], &[]),
        ],
        "ANSI33" => &[
            (&[45.0, 0.0, 0.0, 0.0, 6.35], &[]),
            (&[45.0, 4.49013, 0.0, 0.0, 6.35], &[3.175, -1.5875]),
        ],
        "ANSI37" | "CROSS" | "NET" => &[
            (&[45.0, 0.0, 0.0, 0.0, 3.175], &[]),
            (&[135.0, 0.0, 0.0, 0.0, 3.175], &[]),
        ],
        "ANSI38" => &[
            (&[45.0, 0.0, 0.0, 0.0, 3.175], &[]),
            (&[135.0, 0.0, 0.0, 0.0, 3.175], &[3.175, -1.5875]),
        ],
        "DOTS" => &[(&[0.0, 0.0, 0.0, 0.79375, 1.5875], &[0.0, -1.5875])],
        "DASH" => &[(&[0.0, 0.0, 0.0, 3.175, 3.175], &[3.175, -3.175])],
        "AR-SAND" => &[
            (&[29.0, 0.0, 0.0, 3.3, 4.2], &[0.0, -7.8]),
            (&[83.0, 1.7, 2.3, 2.9, 5.1], &[0.0, -6.9]),
            (&[147.0, 4.1, 1.1, 3.7, 4.7], &[0.0, -8.3]),
        ],
        "AR-CONC" => &[
            // Classic concrete aggregate triangles + fine sand dots
            (&[50.0, 0.0, 0.0, 6.2, 8.7], &[2.4, -14.5]),
            (&[170.0, 1.54, 1.84, 6.2, 8.7], &[2.4, -14.5]),
            (&[290.0, -0.82, 2.26, 6.2, 8.7], &[2.4, -14.5]),
            (&[23.0, 3.1, 1.4, 4.3, 5.9], &[0.0, -9.2]),
            (&[113.0, 0.9, 4.8, 3.8, 6.4], &[0.0, -10.5]),
        ],
        "GRAVEL" => &[
            (&[0.0, 0.0, 0.0, 5.0, 6.5], &[2.2, -7.8]),
            (&[60.0, 2.2, 0.0, 5.0, 6.5], &[2.0, -8.0]),
            (&[120.0, 3.2, 1.73, 5.0, 6.5], &[2.0, -8.0]),
            (&[35.0, 1.1, 3.2, 4.4, 5.5], &[0.0, -6.4]),
        ],
        "AR-HBONE" => &[
            (&[45.0, 0.0, 0.0, 4.0, 4.0], &[12.0, -4.0]),
            (&[135.0, 0.0, 0.0, 4.0, 4.0], &[12.0, -4.0]),
        ],
        "AR-BRSTD" | "BRICK" | "AR-B816" => &[
            (&[0.0, 0.0, 0.0, 0.0, 4.0], &[]),
            (&[90.0, 0.0, 0.0, 4.0, 8.0], &[4.0, -4.0]),
        ],
        "EARTH" => &[
            (&[0.0, 0.0, 0.0, 4.5, 4.5], &[4.5, -4.5]),
            (&[0.0, 0.0, 1.5, 4.5, 4.5], &[4.5, -4.5]),
            (&[90.0, 4.5, 0.0, 4.5, 4.5], &[4.5, -4.5]),
            (&[90.0, 6.0, 0.0, 4.5, 4.5], &[4.5, -4.5]),
        ],
        "CLAY" => &[
            (&[0.0, 0.0, 0.0, 0.0, 3.175], &[]),
            (&[0.0, 0.0, 1.5875, 4.7625, 3.175], &[4.7625, -4.7625]),
        ],
        "PLAST" | "PLASTI" => &[
            (&[45.0, 0.0, 0.0, 0.0, 6.35], &[3.175, -1.5875]),
            (&[45.0, 1.8, 0.0, 0.0, 6.35], &[]),
        ],
        _ => &[(&[45.0, 0.0, 0.0, 0.0, 3.175], &[])],
    };

    let mut out = Vec::with_capacity(raw.len());
    for &(hdr, dashes) in raw {
        let ang = hdr[0].to_radians() + extra_angle_rad;
        let ca = ang.cos();
        let sa = ang.sin();
        let cea = extra_angle_rad.cos();
        let sea = extra_angle_rad.sin();
        let bx = (hdr[1] * cea - hdr[2] * sea) * sc;
        let by = (hdr[1] * sea + hdr[2] * cea) * sc;
        // Rotate local (dx, dy) by line angle `ang` into OCS vector
        let ldx = hdr[3] * sc;
        let ldy = hdr[4] * sc;
        let ox = ldx * ca - ldy * sa;
        let oy = ldx * sa + ldy * ca;
        out.push(HatchPatternLine {
            angle: ang,
            base_point: Vector2::new(bx, by),
            offset: Vector2::new(ox, oy),
            dash_lengths: dashes.iter().map(|&d| d * sc).collect(),
        });
    }
    out
}

/// Generate vector line segments in OCS for a non-solid `Hatch` covering `ocs_bbox`.
/// Returns `None` if pattern spacing is sub-pixel dense (callers should fall back to soft wash).
pub(crate) fn generate_hatch_pattern_segments(
    h: &Hatch,
    ocs_bbox: (f64, f64, f64, f64),
    px_per_unit: f64,
    max_segs: usize,
) -> Option<Vec<((f64, f64), (f64, f64))>> {
    let (xmin, ymin, xmax, ymax) = ocs_bbox;
    if !xmin.is_finite() || !ymin.is_finite() || !xmax.is_finite() || !ymax.is_finite() {
        return None;
    }
    let bw = (xmax - xmin).abs();
    let bh = (ymax - ymin).abs();
    if bw < 1e-9 || bh < 1e-9 || px_per_unit <= 1e-12 {
        return None;
    }
    // Skip tiny hatches (< 3 px across) — flat tint looks cleaner
    if bw * px_per_unit < 3.0 && bh * px_per_unit < 3.0 {
        return None;
    }

    let mut lines: Vec<HatchPatternLine> = if !h.pattern.lines.is_empty() {
        h.pattern.lines.clone()
    } else {
        let name = h.pattern.name.trim().to_ascii_uppercase();
        if name == "SOLID" {
            return None;
        }
        builtin_pat_lines(&name, h.pattern_scale, h.pattern_angle)
    };
    if lines.is_empty() {
        return None;
    }
    // User-defined double hatch: add +90° cross-family if only 1 line exists
    if h.is_double && lines.len() == 1 {
        let mut l2 = lines[0].clone();
        l2.angle += PI * 0.5;
        let ox = l2.offset.x;
        let oy = l2.offset.y;
        l2.offset = Vector2::new(-oy, ox);
        lines.push(l2);
    }

    let corners = [(xmin, ymin), (xmax, ymin), (xmax, ymax), (xmin, ymax)];
    let mut segs: Vec<((f64, f64), (f64, f64))> = Vec::new();
    let dot_len_world = (1.15 / px_per_unit).max(1e-6);
    let mut any_resolvable = false;

    for pl in &lines {
        if segs.len() >= max_segs {
            break;
        }
        let dir_x = pl.angle.cos();
        let dir_y = pl.angle.sin();
        let perp_x = -dir_y;
        let perp_y = dir_x;

        let step_perp = pl.offset.x * perp_x + pl.offset.y * perp_y;
        if !step_perp.is_finite() || step_perp.abs() < 1e-9 {
            continue;
        }
        // Check screen-space spacing; if too tight (<1.25 px) step by integer stride or skip
        let spacing_px = step_perp.abs() * px_per_unit;
        if spacing_px < 0.45 {
            continue;
        }
        any_resolvable = true;
        let stride: i64 = if spacing_px < 1.8 {
            (2.2 / spacing_px).ceil().clamp(1.0, 12.0) as i64
        } else {
            1
        };

        let bx = pl.base_point.x;
        let by = pl.base_point.y;
        let mut d_min = f64::INFINITY;
        let mut d_max = f64::NEG_INFINITY;
        for &(cx, cy) in &corners {
            let d = (cx - bx) * perp_x + (cy - by) * perp_y;
            d_min = d_min.min(d);
            d_max = d_max.max(d);
        }
        let (k0, k1) = if step_perp > 0.0 {
            ((d_min / step_perp).floor() as i64, (d_max / step_perp).ceil() as i64)
        } else {
            ((d_max / step_perp).floor() as i64, (d_min / step_perp).ceil() as i64)
        };
        let n_lines = (k1 - k0).max(0) / stride + 1;
        if n_lines > 600 {
            // Very dense hatch relative to bbox: increase stride to cap line count cleanly
            let extra = ((n_lines as f64) / 220.0).ceil() as i64;
            let eff_stride = (stride * extra).max(1);
            emit_hatch_family(
                pl, bx, by, dir_x, dir_y, &corners, k0, k1, eff_stride, dot_len_world, max_segs, &mut segs,
            );
        } else {
            emit_hatch_family(
                pl, bx, by, dir_x, dir_y, &corners, k0, k1, stride, dot_len_world, max_segs, &mut segs,
            );
        }
    }

    if !any_resolvable || segs.is_empty() {
        None
    } else {
        Some(segs)
    }
}

#[allow(clippy::too_many_arguments)]
fn emit_hatch_family(
    pl: &HatchPatternLine,
    bx: f64,
    by: f64,
    dir_x: f64,
    dir_y: f64,
    corners: &[(f64, f64); 4],
    k0: i64,
    k1: i64,
    stride: i64,
    dot_len_world: f64,
    max_segs: usize,
    segs: &mut Vec<((f64, f64), (f64, f64))>,
) {
    let period: f64 = pl.dash_lengths.iter().map(|d| d.abs()).sum();
    let has_dashes = !pl.dash_lengths.is_empty() && period > 1e-9;

    let mut k = k0;
    while k <= k1 && segs.len() < max_segs {
        let kf = k as f64;
        let ox = bx + kf * pl.offset.x;
        let oy = by + kf * pl.offset.y;

        let mut t_min = f64::INFINITY;
        let mut t_max = f64::NEG_INFINITY;
        for &(cx, cy) in corners {
            let t = (cx - ox) * dir_x + (cy - oy) * dir_y;
            t_min = t_min.min(t);
            t_max = t_max.max(t);
        }

        if !has_dashes {
            segs.push((
                (ox + t_min * dir_x, oy + t_min * dir_y),
                (ox + t_max * dir_x, oy + t_max * dir_y),
            ));
        } else {
            let max_cycles = ((t_max - t_min) / period).ceil();
            if !max_cycles.is_finite() || max_cycles > 400.0 {
                // Sub-pixel dash cycle: emit as continuous line rather than blowing budget
                segs.push((
                    (ox + t_min * dir_x, oy + t_min * dir_y),
                    (ox + t_max * dir_x, oy + t_max * dir_y),
                ));
            } else {
                let mut t = (t_min / period).floor() * period;
                let mut guard = 0usize;
                while t < t_max && segs.len() < max_segs && guard < 1200 {
                    guard += 1;
                    for &d in &pl.dash_lengths {
                        if t >= t_max || segs.len() >= max_segs {
                            break;
                        }
                        if d > 0.0 {
                            let s0 = t.max(t_min);
                            let s1 = (t + d).min(t_max);
                            if s1 > s0 {
                                segs.push((
                                    (ox + s0 * dir_x, oy + s0 * dir_y),
                                    (ox + s1 * dir_x, oy + s1 * dir_y),
                                ));
                            }
                            t += d;
                        } else if d == 0.0 {
                            if t >= t_min && t <= t_max {
                                let s0 = t - dot_len_world * 0.5;
                                let s1 = t + dot_len_world * 0.5;
                                segs.push((
                                    (ox + s0 * dir_x, oy + s0 * dir_y),
                                    (ox + s1 * dir_x, oy + s1 * dir_y),
                                ));
                            }
                        } else {
                            t += -d;
                        }
                    }
                }
            }
        }
        k += stride;
    }
}

// ============================================================================
// 3. Variable-width LwPolyline stroke/offset engine powered by `i_overlay 9.3`
// ============================================================================

/// Given world-space polyline vertices `(x, y, start_width, end_width)` where at least one
/// segment has non-zero width (in world units), generate clean, self-intersection-free filled
/// stroke contours using `i_overlay 9.3`'s native `i64` stroke / variable-stroke / simplify engine.
///
/// - Constant-width chains use `StrokeOffset::stroke_as::<i64>` (crisp miter joins, butt caps,
///   no corner gaps or EvenOdd self-overlap holes; immune to #95 half-width > seg_len loss).
/// - Smoothly varying widths (`verts[i].3 == verts[i+1].2`) use `VariableStrokeOffset::variable_stroke_as::<i64>`.
/// - Discontinuous step widths (e.g. CAD tapered arrow heads) union per-segment trapezoids via
///   `SimplifyShape::simplify_shape_as::<i64>(FillRule::NonZero)` so overlapping corners merge cleanly.
pub(crate) fn build_var_width_quads(
    verts: &[(f64, f64, f64, f64)],
    closed: bool,
) -> Vec<Vec<(f64, f64)>> {
    use i_overlay::core::fill_rule::FillRule;
    use i_overlay::float::simplify::SimplifyShape;
    use i_overlay::mesh::float::stroke::offset::StrokeOffset;
    use i_overlay::mesh::float::style::{LineCap, LineJoin, StrokeStyle};
    use i_overlay::mesh::float::variable_stroke::offset::VariableStrokeOffset;
    use i_overlay::mesh::float::variable_stroke::{StrokeVertex, VariableStrokeStyle};

    let n = verts.len();
    if n < 2 {
        return Vec::new();
    }
    let segs = if closed { n } else { n - 1 };

    // Inspect width uniformity & continuity across active segments.
    let mut first_w: Option<f64> = None;
    let mut all_constant = true;
    let mut all_continuous_positive = !closed;
    let mut any_positive = false;
    for i in 0..segs {
        let (_, _, w0, w1) = verts[i];
        if w0 > 1e-9 || w1 > 1e-9 {
            any_positive = true;
        }
        if w0 <= 1e-9 || w1 <= 1e-9 {
            all_constant = false;
            all_continuous_positive = false;
            continue;
        }
        match first_w {
            None => {
                first_w = Some(w0);
                if (w1 - w0).abs() > 1e-6 * w0.max(1.0) {
                    all_constant = false;
                }
            }
            Some(fw) => {
                let tol = 1e-6 * fw.max(1.0);
                if (w0 - fw).abs() > tol || (w1 - fw).abs() > tol {
                    all_constant = false;
                }
            }
        }
        if i + 1 < segs {
            let next_w0 = verts[i + 1].2;
            if (w1 - next_w0).abs() > 1e-6 * w1.max(next_w0).max(1.0) {
                all_continuous_positive = false;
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
    if all_constant {
        if let Some(w) = first_w {
            if w > 1e-9 {
                let path: Vec<[f64; 2]> = verts.iter().map(|v| [v.0 - ox, v.1 - oy]).collect();
                let style = StrokeStyle::new(w)
                    .line_join(LineJoin::Miter(1.0))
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

    // Fast path 2: Open continuously varying width -> native `i_overlay` `VariableStrokeOffset`.
    if all_continuous_positive && !closed {
        let mut sv: Vec<StrokeVertex<[f64; 2]>> = Vec::with_capacity(n);
        for (i, &(x, y, w0, _)) in verts.iter().enumerate() {
            let w = if i + 1 < n { w0 } else { verts[n - 2].3 };
            sv.push(StrokeVertex::new([x - ox, y - oy], w));
        }
        let shapes = sv.variable_stroke_as::<i64>(VariableStrokeStyle::new());
        let out = shapes_to_contours(shapes);
        if !out.is_empty() {
            return out;
        }
    }

    // General path (step-width arrows / mixed zero+wide segments): build per-segment trapezoids
    // in local coordinates and boolean-simplify via `i_overlay::SimplifyShape::simplify_shape_as::<i64>`.
    let mut raw_quads: Vec<Vec<[f64; 2]>> = Vec::new();
    for i in 0..segs {
        let (x0, y0, w0, w1) = verts[i];
        let (x1, y1, _, _) = verts[(i + 1) % n];
        if w0 <= 1e-9 && w1 <= 1e-9 {
            continue;
        }
        let dx = x1 - x0;
        let dy = y1 - y0;
        let len = dx.hypot(dy);
        if len < 1e-9 {
            continue;
        }
        let nx = -dy / len;
        let ny = dx / len;
        let hw0 = w0 * 0.5;
        let hw1 = w1 * 0.5;
        let lx0 = x0 - ox;
        let ly0 = y0 - oy;
        let lx1 = x1 - ox;
        let ly1 = y1 - oy;
        // Orient CCW for NonZero union via `simplify_shape_as::<i64>`.
        raw_quads.push(vec![
            [lx0 - nx * hw0, ly0 - ny * hw0],
            [lx1 - nx * hw1, ly1 - ny * hw1],
            [lx1 + nx * hw1, ly1 + ny * hw1],
            [lx0 + nx * hw0, ly0 + ny * hw0],
        ]);
    }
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
}
