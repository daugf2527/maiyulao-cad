//! Pure-geometry exploded-symbol takeoff engine (Issue #209 / Knife #3).
//!
//! Operates strictly on L2 [`NormalizedScene`] + extracted tables (`NativeTableItem` /
//! `GridTableItem`) + L3 [`SymbolTakeoffRules`] with **ZERO domain lexicons** and
//! **ZERO production `.unwrap()`**:
//!
//! 1. **Pass 1 (Pure-Structural Legend Extraction)**: Reconstructs exact column/row dividers
//!    for each detected table and identifies rows where a cell contains interior vector graphics
//!    (excluding the cell's own border strokes) paired with a descriptive label in an adjacent
//!    column — language-independent, working identically under `MAIYULAO_DISABLE_DOMAIN_LEXICONS=1`.
//! 2. **Pass 2 (Legend-Guided Invariant Matching & Competitive Assignment)**: Matches each
//!    legend template across arbitrary rotations, mirrors, and bounded scale bands via
//!    [`crate::symbol_match::match_template_from_geoms`], automatically excluding long host
//!    walls/pipes (wall-touching immune), tagging & excluding legend-table occurrences from
//!    field counts, and resolving cross-template overlaps competitively by score + complexity.
//! 3. **Pass 3 (Unsupervised 0-Layer Auto-Clustering)**: Discovers repeated loose exploded
//!    symbols outside `INSERT` blocks, tables, and already-covered legend matches by separating
//!    short primitives (`<= max_symbol_cad`) from structural walls, grouping via R*-Tree +
//!    Union-Find, and matching each cluster across the drawing.

use crate::dimensions_scale::{GridTableItem, NativeTableItem};
use crate::error_classify::CadError;
use crate::scene_ir::NormalizedScene;
use crate::symbol_match::{
    bbox_iou, compute_geom_bbox, match_template_from_geoms_with_budget, Circ2, MatchOptions,
    MatchWorkBudget, SceneGeomIndex, Seg2, SymbolMatchItem,
};
use cad_plugin_api::{RulePack, SymbolTakeoffRules};
use rstar::primitives::{GeomWithData, Rectangle};
use rstar::{RTree, AABB};
use serde::Serialize;
use std::collections::{BTreeSet, HashSet};

const MAX_LOOSE_PRIMITIVES: usize = 8_000;
const MAX_AUTO_CLUSTER_PROBES: usize = 64;

/// One counted exploded-symbol group (either named from a legend table or auto-clustered).
#[derive(Debug, Clone, Serialize)]
pub struct ExplodedSymbolGroup {
    pub label: String,
    /// `"legend_table"` or `"auto_cluster"`.
    pub source: &'static str,
    pub field_count: usize,
    pub legend_excluded_count: usize,
    pub template_bbox: [f64; 4],
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub template_handles: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub instances: Vec<SymbolMatchItem>,
}

/// Complete exploded-symbol takeoff report returned by `measure --symbols` / `cad_measure(symbols=true)`.
#[derive(Debug, Clone, Serialize)]
pub struct SymbolTakeoffReport {
    pub active_layout: String,
    pub unit_to_mm: f64,
    pub unit_inferred: bool,
    /// Scale source from `scale_consensus` (or `"insunits"` / `"inferred"`), kept off the wire
    /// so `measure --symbols` can exclude `explicit_override` from `base_unit` elicitation.
    #[serde(skip)]
    pub scale_source: String,
    pub legend_tables_found: usize,
    pub legend_templates_count: usize,
    pub unlabeled_clusters_count: usize,
    pub total_symbol_groups: usize,
    pub total_field_instances: usize,
    pub total_legend_excluded: usize,
    pub symbols: Vec<ExplodedSymbolGroup>,
    #[serde(flatten)]
    pub degradation: cad_kernel::DegradationMeta,
}

#[inline]
fn r3(v: f64) -> f64 {
    (v * 1000.0).round() / 1000.0
}

fn point_in_bbox_padded(pt: [f64; 2], bb: [f64; 4], frac: f64) -> bool {
    let pad = (bb[2] - bb[0]).abs().max((bb[3] - bb[1]).abs()) * frac;
    pt[0] >= bb[0] - pad && pt[0] <= bb[2] + pad && pt[1] >= bb[1] - pad && pt[1] <= bb[3] + pad
}

fn compute_bbox(segs: &[Seg2], circs: &[Circ2]) -> Option<[f64; 4]> {
    compute_geom_bbox(segs, circs).filter(|bb| bb[0].is_finite() && bb[1].is_finite())
}

fn estimate_scene_diag_and_unit_to_mm(
    scene: &NormalizedScene,
    SymbolTakeoffContext { units, .. }: SymbolTakeoffContext<'_>,
    degradation: &mut cad_kernel::DegradationMeta,
) -> (f64, f64, bool, String) {
    let mut x0 = f64::INFINITY;
    let mut y0 = f64::INFINITY;
    let mut x1 = f64::NEG_INFINITY;
    let mut y1 = f64::NEG_INFINITY;
    let mut text_heights: Vec<f64> = Vec::new();
    for e in &scene.entities {
        if e.occluded_by_wipeout || e.nonplot_in_source {
            continue;
        }
        if e.bbox.iter().all(|v| v.is_finite()) {
            x0 = x0.min(e.bbox[0]);
            y0 = y0.min(e.bbox[1]);
            x1 = x1.max(e.bbox[2]);
            y1 = y1.max(e.bbox[3]);
        }
        if e.text.is_some() && e.height.is_finite() && e.height > 0.0 {
            text_heights.push(e.height);
        }
    }
    let sheet_diag = if x0.is_finite() && x1 >= x0 && y1 >= y0 {
        (x1 - x0).hypot(y1 - y0).max(1.0)
    } else {
        10_000.0
    };

    // Single authoritative L2 scale consensus resolver. The saved unit was parsed like
    // `--unit` when `units` was built, as `measure` and the rooms takeoff read it.
    let context_to_m = units.context_to_m;
    let raw_unit_mismatch = crate::detect_unit_mismatch_from_texts(
        scene.units.insunits_code,
        scene.unit_note_texts(false),
    );
    let declared_unit_vote = crate::detect_declared_unit_vote_from_texts(
        scene.unit_note_texts(false),
        false,
    );
    let local_dim_samples = scene.dim_samples_view(None);
    let scene_evidence =
        scene.host_scale_evidence(None, false);
    let (resolved, applied_scale, context_conflict) = crate::scene_ir::resolve_with_unit_context(
        units.to_m,
        context_to_m,
        units.scale,
        units.scale_from_context,
        scene.is_model_space,
        |unit, scale| crate::scale_consensus::resolve_m_per_cad_with_scene_evidence(
            unit,
            scale,
            scene.units.insunits_code,
            scene.units.to_meters,
            raw_unit_mismatch.as_ref(),
            &declared_unit_vote,
            &local_dim_samples,
            scene.pdf_scale_provenance.as_ref(),
            &scene_evidence,
        ),
    );
    let (resolved_to_m, _, src, reason, emit_conflict) = resolved;
    if context_conflict {
        degradation.push(crate::scene_ir::UNIT_CONTEXT_CONFLICT);
    }
    if let Some(m) = resolved_to_m.filter(|v| v.is_finite() && *v > 0.0) {
        return (sheet_diag, m * 1000.0 * applied_scale.unwrap_or(1.0), false, src);
    }
    let note_to_m = declared_unit_vote
        .verified_len_to_m()
        .or_else(|| raw_unit_mismatch.as_ref().map(|w| w.declared_scale_to_m));
    if reason.as_deref() == Some("no_calibrating_dimensions")
        && !emit_conflict
        && scene.units.insunits_code != 0
    {
        if let Some(hm) = scene.units.to_meters.filter(|v| v.is_finite() && *v > 0.0) {
            let note_conflicts = note_to_m.is_some_and(|nm| (nm - hm).abs() / hm > 0.02);
            if !note_conflicts {
                return (sheet_diag, hm * 1000.0, false, "insunits".to_string());
            }
        }
    }
    let inferred_mm = if let Some(nm) = note_to_m.filter(|v| v.is_finite() && *v > 0.0) {
        nm * 1000.0
    } else {
        let has_texts = !text_heights.is_empty();
        let med_h = if text_heights.is_empty() {
            sheet_diag * 0.015
        } else {
            text_heights.sort_by(f64::total_cmp);
            text_heights[text_heights.len() / 2]
        };
        if sheet_diag <= 400.0 && med_h <= 2.0 {
            1000.0
        } else if has_texts && sheet_diag <= 1500.0 && med_h <= 15.0 {
            if med_h >= 2.0 { 10.0 } else { 1000.0 }
        } else {
            1.0
        }
    };
    (sheet_diag, inferred_mm, true, "inferred".to_string())
}

/// Cluster sorted 1D coordinates within `tol`, returning sorted cluster medians.
fn cluster_1d(mut vals: Vec<f64>, tol: f64) -> Vec<f64> {
    if vals.is_empty() {
        return vals;
    }
    vals.sort_by(f64::total_cmp);
    let mut out = Vec::new();
    let mut sum = vals[0];
    let mut cnt = 1usize;
    let mut anchor = vals[0];
    for &v in vals.iter().skip(1) {
        if (v - anchor).abs() <= tol {
            sum += v;
            cnt += 1;
        } else {
            out.push(sum / (cnt as f64));
            sum = v;
            cnt = 1;
            anchor = v;
        }
    }
    out.push(sum / (cnt as f64));
    out
}

/// Reconstruct exact column X-dividers (ascending) and row Y-dividers (descending, top->bottom)
/// for a table bbox by clustering long vertical/horizontal grid strokes inside the table,
/// falling back to uniform subdivision only if grid strokes do not match `col_count`/`row_count`.
fn reconstruct_table_dividers(
    index: &SceneGeomIndex,
    bbox: [f64; 4],
    row_count: usize,
    col_count: usize,
) -> (Vec<f64>, Vec<f64>) {
    let w = (bbox[2] - bbox[0]).abs();
    let h = (bbox[3] - bbox[1]).abs();
    let pad = w.max(h) * 0.015;
    let env = AABB::from_corners(
        [bbox[0] - pad, bbox[1] - pad],
        [bbox[2] + pad, bbox[3] + pad],
    );
    let mut v_xs = vec![bbox[0], bbox[2]];
    let mut h_ys = vec![bbox[1], bbox[3]];
    let tol_x = (w * 0.015).max(1e-3);
    let tol_y = (h * 0.015).max(1e-3);

    for nb in index.seg_tree.locate_in_envelope_intersecting(env) {
        let s = index.segs[nb.data];
        let dx = (s.b[0] - s.a[0]).abs();
        let dy = (s.b[1] - s.a[1]).abs();
        if dx <= tol_x && dy >= h * 0.45 && s.mid[0] >= bbox[0] - tol_x && s.mid[0] <= bbox[2] + tol_x
        {
            v_xs.push(s.mid[0]);
        }
        if dy <= tol_y && dx >= w * 0.45 && s.mid[1] >= bbox[1] - tol_y && s.mid[1] <= bbox[3] + tol_y
        {
            h_ys.push(s.mid[1]);
        }
    }

    let cx = cluster_1d(v_xs, (w / (col_count.max(1) as f64)) * 0.15);
    let mut cy = cluster_1d(h_ys, (h / (row_count.max(1) as f64)) * 0.15);

    let col_xs = if cx.len() == col_count + 1 {
        cx
    } else {
        (0..=col_count)
            .map(|c| bbox[0] + w * (c as f64 / col_count.max(1) as f64))
            .collect()
    };

    let row_ys = if cy.len() == row_count + 1 {
        cy.reverse(); // descending: row 0 = [row_ys[1]..row_ys[0]]
        cy
    } else {
        (0..=row_count)
            .map(|r| bbox[3] - h * (r as f64 / row_count.max(1) as f64))
            .collect()
    };

    (col_xs, row_ys)
}

/// Pure character-class check (0 lexicons): true for descriptive text labels (rejecting pure
/// numbers, dimensions, or SI area strings like `"48.0"` or `"12,5m²"`).
fn is_descriptive_legend_label(s: &str) -> bool {
    let t = s.trim();
    if t.is_empty() || t.chars().count() > 64 {
        return false;
    }
    if t.chars().all(|c| {
        c.is_ascii_digit() || matches!(c, '.' | ',' | '-' | '+' | ' ' | '×' | 'x' | 'X' | '%' | '/')
    }) {
        return false;
    }
    let lo = t.to_ascii_lowercase();
    if lo.ends_with("m2") || lo.ends_with("m²") || t.ends_with('㎡') || lo.ends_with("mm") {
        let prefix = lo
            .trim_end_matches("m2")
            .trim_end_matches("m²")
            .trim_end_matches('㎡')
            .trim_end_matches("mm")
            .trim();
        if !prefix.is_empty()
            && prefix
                .chars()
                .all(|c| c.is_ascii_digit() || matches!(c, '.' | ',' | ' '))
        {
            return false;
        }
    }
    t.chars().any(|c| c.is_alphabetic() || !c.is_ascii())
}

#[derive(Clone)]
struct LegendTemplate {
    label: String,
    tpl_bbox: [f64; 4],
    tpl_segs: Vec<Seg2>,
    tpl_circs: Vec<Circ2>,
    template_handles: Vec<String>,
    complexity: usize,
}

fn is_plausible_grid_table_for_legend(grid: &[Vec<String>]) -> bool {
    if grid.len() < 2 {
        return false;
    }
    let row_empty = |r: &Vec<String>| r.iter().all(|c| c.trim().is_empty());
    // Double-line building floor plans misdetected as grid tables always produce empty
    // wall-cavity strips at their top and/or bottom rows; real CAD tables populate their
    // first and last rows.
    if grid.first().is_some_and(row_empty) && grid.last().is_some_and(row_empty) {
        return false;
    }
    let non_empty_rows = grid.iter().filter(|r| !row_empty(r)).count();
    non_empty_rows >= 2 && non_empty_rows * 2 >= grid.len()
}

fn extract_legend_templates_from_table(
    index: &SceneGeomIndex,
    grid: &[Vec<String>],
    bbox: [f64; 4],
    row_count: usize,
    col_count: usize,
    min_symbol_cad: f64,
    max_symbol_cad: f64,
) -> Vec<LegendTemplate> {
    if grid.len() < 2 || row_count < 2 || col_count < 2 || !is_plausible_grid_table_for_legend(grid)
    {
        return Vec::new();
    }
    let w = (bbox[2] - bbox[0]).abs();
    let h = (bbox[3] - bbox[1]).abs();
    if !(w.is_finite() && h.is_finite() && w > 1e-4 && h > 1e-4) {
        return Vec::new();
    }

    let (col_xs, row_ys) = reconstruct_table_dividers(index, bbox, row_count, col_count);
    let mut out = Vec::new();

    for (r_idx, row) in grid.iter().enumerate() {
        if r_idx + 1 >= row_ys.len() {
            break;
        }
        let cy0 = row_ys[r_idx + 1];
        let cy1 = row_ys[r_idx];
        let cell_h = (cy1 - cy0).abs();
        if cell_h <= 1e-5 {
            continue;
        }

        for c_sym in 0..row.len().min(col_xs.len().saturating_sub(1)) {
            let sym_text = row[c_sym].trim();
            // Symbol graphic cell must be empty or at most a short 1..=3 char glyph code
            if sym_text.chars().count() > 3 {
                continue;
            }
            let cx0 = col_xs[c_sym];
            let cx1 = col_xs[c_sym + 1];
            let cell_w = (cx1 - cx0).abs();
            if cell_w <= 1e-5 {
                continue;
            }
            // Reject architectural rooms misdetected as grid tables: a legend graphic cell is
            // symbol-scale, never a multi-metre floor-plan room (`> 2.5 * max_symbol_cad`).
            if cell_w > max_symbol_cad * 2.5 || cell_h > max_symbol_cad * 2.5 {
                continue;
            }

            // Strictly inset cell box to exclude the table's own 4 cell border strokes
            let inset_x = (cell_w * 0.03).max(1e-4);
            let inset_y = (cell_h * 0.03).max(1e-4);
            let ix0 = cx0 + inset_x;
            let iy0 = cy0 + inset_y;
            let ix1 = cx1 - inset_x;
            let iy1 = cy1 - inset_y;
            if ix1 <= ix0 || iy1 <= iy0 {
                continue;
            }

            let cell_env = AABB::from_corners([ix0, iy0], [ix1, iy1]);
            let max_cell_stroke = cell_w.max(cell_h) * 0.92;
            let mut cell_segs: Vec<Seg2> = Vec::new();
            for nb in index.seg_tree.locate_in_envelope_intersecting(cell_env) {
                let s = index.segs[nb.data];
                if s.len <= max_cell_stroke
                    && s.a[0] >= ix0
                    && s.a[0] <= ix1
                    && s.a[1] >= iy0
                    && s.a[1] <= iy1
                    && s.b[0] >= ix0
                    && s.b[0] <= ix1
                    && s.b[1] >= iy0
                    && s.b[1] <= iy1
                {
                    cell_segs.push(s);
                }
            }
            let mut cell_circs: Vec<Circ2> = Vec::new();
            for nb in index.circ_tree.locate_in_envelope_intersecting(cell_env) {
                let c = index.circs[nb.data];
                if c.c[0] - c.r >= ix0
                    && c.c[0] + c.r <= ix1
                    && c.c[1] - c.r >= iy0
                    && c.c[1] + c.r <= iy1
                {
                    cell_circs.push(c);
                }
            }
            if cell_segs.is_empty() && cell_circs.is_empty() {
                continue;
            }

            // Pick descriptive label from the same row (prefer immediately adjacent right/left)
            let mut candidate_cols: Vec<usize> = Vec::new();
            if c_sym + 1 < row.len() {
                candidate_cols.push(c_sym + 1);
            }
            if c_sym > 0 {
                candidate_cols.push(c_sym - 1);
            }
            for c_other in 0..row.len() {
                if c_other != c_sym && !candidate_cols.contains(&c_other) {
                    candidate_cols.push(c_other);
                }
            }
            let label_opt = candidate_cols.into_iter().find_map(|c_lbl| {
                let txt = row[c_lbl].trim();
                (is_descriptive_legend_label(txt)
                    && txt.chars().count() > sym_text.chars().count())
                .then(|| txt.to_string())
            });
            let Some(label) = label_opt else {
                continue;
            };

            let Some(tpl_bbox) = compute_bbox(&cell_segs, &cell_circs) else {
                continue;
            };
            let diag = (tpl_bbox[2] - tpl_bbox[0]).hypot(tpl_bbox[3] - tpl_bbox[1]);
            if diag < min_symbol_cad || diag > max_symbol_cad {
                continue;
            }
            // A real legend graphic occupies a substantial share of its cell rather than a tiny
            // fixture floating in a multi-metre room misdetected as a grid cell.
            let cell_diag = cell_w.hypot(cell_h);
            if cell_diag > max_symbol_cad * 1.6 && diag < cell_diag * 0.22 {
                continue;
            }

            let mut hset: BTreeSet<String> = BTreeSet::new();
            for s in &cell_segs {
                if let Some(ei) = s.entity_idx {
                    if let Some(h) = index.handles.get(ei).filter(|h| !h.is_empty()) {
                        hset.insert(h.clone());
                    }
                }
            }
            for c in &cell_circs {
                if let Some(ei) = c.entity_idx {
                    if let Some(h) = index.handles.get(ei).filter(|h| !h.is_empty()) {
                        hset.insert(h.clone());
                    }
                }
            }
            let complexity = cell_segs.len() + cell_circs.len() * 2;
            out.push(LegendTemplate {
                label,
                tpl_bbox,
                tpl_segs: cell_segs,
                tpl_circs: cell_circs,
                template_handles: hset.into_iter().collect(),
                complexity,
            });
            // At most one graphic symbol template per legend row
            break;
        }
    }
    out
}

/// Pure-geometry detector for unbordered sidebar legends (common on architectural/MEP PDFs
/// and CAD sheets): finds a vertically stacked column of `>= 2` aligned descriptive labels
/// (any sheet rotation `0°/90°/180°/270°`) where each label has a small isolated vector symbol
/// directly to its reading-direction left. Zero domain lexicons required.
fn extract_sidebar_legend_templates(
    scene: &NormalizedScene,
    index: &SceneGeomIndex,
    min_symbol_cad: f64,
    max_symbol_cad: f64,
) -> (Vec<LegendTemplate>, Vec<[f64; 4]>) {
    struct SidebarRow {
        label: String,
        p0: [f64; 2],
        u: [f64; 2],
        n: [f64; 2],
        h: f64,
        tpl: LegendTemplate,
        row_bbox: [f64; 4],
    }

    let mut rows: Vec<SidebarRow> = Vec::new();
    for e in &scene.entities {
        let Some(ref raw_txt) = e.text else {
            continue;
        };
        let label = raw_txt.trim();
        if !is_descriptive_legend_label(label) || label.chars().count() < 2 || label.chars().count() > 48 {
            continue;
        }
        let bw = (e.bbox[2] - e.bbox[0]).abs();
        let bh = (e.bbox[3] - e.bbox[1]).abs();
        let h = bw.min(bh);
        if !h.is_finite() || h <= 1e-4 {
            continue;
        }
        let p0 = match e.points.first().copied() {
            Some(p) => p,
            None => [e.bbox[0], e.bbox[1]],
        };
        let rad = e.rotation_deg.to_radians();
        let u = [rad.cos(), rad.sin()];
        let n = [-u[1], u[0]];

        // Search window immediately left of label insertion point in text's own reading frame.
        let win_center = [
            p0[0] - u[0] * (1.8 * h) + n[0] * (0.35 * h),
            p0[1] - u[1] * (1.8 * h) + n[1] * (0.35 * h),
        ];
        let half_r = (2.1 * h).min(max_symbol_cad);
        let env = AABB::from_corners(
            [win_center[0] - half_r, win_center[1] - half_r],
            [win_center[0] + half_r, win_center[1] + half_r],
        );

        let in_slot = |pt: [f64; 2]| -> bool {
            let dx = pt[0] - p0[0];
            let dy = pt[1] - p0[1];
            let along = dx * u[0] + dy * u[1];
            let perp = dx * n[0] + dy * n[1];
            along >= -4.2 * h && along <= -0.10 * h && perp >= -0.95 * h && perp <= 1.65 * h
        };

        let max_stroke = (3.5 * h).min(max_symbol_cad);
        let mut cell_segs: Vec<Seg2> = Vec::new();
        for nb in index.seg_tree.locate_in_envelope_intersecting(env) {
            let s = index.segs[nb.data];
            if s.len <= max_stroke && in_slot(s.a) && in_slot(s.b) {
                cell_segs.push(s);
            }
        }
        let mut cell_circs: Vec<Circ2> = Vec::new();
        for nb in index.circ_tree.locate_in_envelope_intersecting(env) {
            let c = index.circs[nb.data];
            if c.r * 2.0 <= max_stroke && in_slot(c.c) {
                cell_circs.push(c);
            }
        }
        if cell_segs.is_empty() && cell_circs.is_empty() {
            continue;
        }
        let Some(tpl_bbox) = compute_bbox(&cell_segs, &cell_circs) else {
            continue;
        };
        let diag = (tpl_bbox[2] - tpl_bbox[0]).hypot(tpl_bbox[3] - tpl_bbox[1]);
        if diag < min_symbol_cad.min(h * 0.4) || diag > max_symbol_cad || diag > h * 4.5 {
            continue;
        }
        let mut hset: BTreeSet<String> = BTreeSet::new();
        for s in &cell_segs {
            if let Some(ei) = s.entity_idx {
                if let Some(hh) = index.handles.get(ei).filter(|x| !x.is_empty()) {
                    hset.insert(hh.clone());
                }
            }
        }
        for c in &cell_circs {
            if let Some(ei) = c.entity_idx {
                if let Some(hh) = index.handles.get(ei).filter(|x| !x.is_empty()) {
                    hset.insert(hh.clone());
                }
            }
        }
        let complexity = cell_segs.len() + cell_circs.len() * 2;
        let row_bbox = [
            tpl_bbox[0].min(e.bbox[0]),
            tpl_bbox[1].min(e.bbox[1]),
            tpl_bbox[2].max(e.bbox[2]),
            tpl_bbox[3].max(e.bbox[3]),
        ];
        rows.push(SidebarRow {
            label: label.to_string(),
            p0,
            u,
            n,
            h,
            tpl: LegendTemplate {
                label: label.to_string(),
                tpl_bbox,
                tpl_segs: cell_segs,
                tpl_circs: cell_circs,
                template_handles: hset.into_iter().collect(),
                complexity,
            },
            row_bbox,
        });
    }

    if rows.len() < 2 {
        return (Vec::new(), Vec::new());
    }

    // Group rows into aligned vertical stacks (same orientation, same text height, aligned left edge).
    let mut used = vec![false; rows.len()];
    let mut out_tpls: Vec<LegendTemplate> = Vec::new();
    let mut out_bboxes: Vec<[f64; 4]> = Vec::new();

    for i in 0..rows.len() {
        if used[i] {
            continue;
        }
        let ri = &rows[i];
        let mut group: Vec<usize> = vec![i];
        for j in (i + 1)..rows.len() {
            if used[j] {
                continue;
            }
            let rj = &rows[j];
            let dot = ri.u[0] * rj.u[0] + ri.u[1] * rj.u[1];
            let hr = (ri.h / rj.h).max(rj.h / ri.h);
            if dot < 0.98 || hr > 1.25 {
                continue;
            }
            let dx = rj.p0[0] - ri.p0[0];
            let dy = rj.p0[1] - ri.p0[1];
            let along = (dx * ri.u[0] + dy * ri.u[1]).abs();
            if along <= ri.h * 1.25 {
                group.push(j);
            }
        }
        if group.len() < 2 {
            continue;
        }
        // Sort stack top-to-bottom along `-n` and keep contiguous uniformly-spaced runs (`>= 2`).
        group.sort_by(|&a, &b| {
            let pa = -(rows[a].p0[0] * ri.n[0] + rows[a].p0[1] * ri.n[1]);
            let pb = -(rows[b].p0[0] * ri.n[0] + rows[b].p0[1] * ri.n[1]);
            pa.total_cmp(&pb)
        });
        let mut run: Vec<usize> = vec![group[0]];
        let mut best_runs: Vec<Vec<usize>> = Vec::new();
        for &idx in group.iter().skip(1) {
            let Some(&prev) = run.last() else {
                run.push(idx);
                continue;
            };
            let step = (-(rows[idx].p0[0] * ri.n[0] + rows[idx].p0[1] * ri.n[1]))
                - (-(rows[prev].p0[0] * ri.n[0] + rows[prev].p0[1] * ri.n[1]));
            if step >= ri.h * 1.15 && step <= ri.h * 5.0 {
                run.push(idx);
            } else {
                if run.len() >= 2 {
                    best_runs.push(std::mem::take(&mut run));
                } else {
                    run.clear();
                }
                run.push(idx);
            }
        }
        if run.len() >= 2 {
            best_runs.push(run);
        }
        for r in best_runs {
            let mut bb = [f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY];
            let mut seen_lbls: HashSet<String> = HashSet::new();
            let mut stack_tpls: Vec<LegendTemplate> = Vec::new();
            for idx in &r {
                used[*idx] = true;
                let row = &rows[*idx];
                if !seen_lbls.insert(row.label.to_ascii_lowercase()) {
                    continue;
                }
                bb[0] = bb[0].min(row.row_bbox[0]);
                bb[1] = bb[1].min(row.row_bbox[1]);
                bb[2] = bb[2].max(row.row_bbox[2]);
                bb[3] = bb[3].max(row.row_bbox[3]);
                stack_tpls.push(row.tpl.clone());
            }
            if stack_tpls.len() >= 2 {
                out_bboxes.push(bb);
                out_tpls.extend(stack_tpls);
            }
        }
    }

    (out_tpls, out_bboxes)
}

/// Union-Find helper (zero `.unwrap()`).
struct DisjointSet {
    parent: Vec<usize>,
}

impl DisjointSet {
    fn new(n: usize) -> Self {
        Self {
            parent: (0..n).collect(),
        }
    }
    fn find(&mut self, mut x: usize) -> usize {
        while x < self.parent.len() && self.parent[x] != x {
            let p = self.parent[x];
            if p < self.parent.len() {
                self.parent[x] = self.parent[p];
                x = self.parent[x];
            } else {
                break;
            }
        }
        x
    }
    fn union(&mut self, a: usize, b: usize) {
        let ra = self.find(a);
        let rb = self.find(b);
        if ra != rb && ra < self.parent.len() && rb < self.parent.len() {
            if ra < rb {
                self.parent[rb] = ra;
            } else {
                self.parent[ra] = rb;
            }
        }
    }
}

struct LooseCluster {
    bbox: [f64; 4],
    segs: Vec<Seg2>,
    circs: Vec<Circ2>,
    handles: Vec<String>,
    prim_count: usize,
    diag: f64,
}

fn cluster_loose_exploded_primitives(
    index: &SceneGeomIndex,
    excluded_bboxes: &[[f64; 4]],
    covered_bboxes: &[[f64; 4]],
    min_symbol_cad: f64,
    max_symbol_cad: f64,
    degradation: &mut cad_kernel::DegradationMeta,
) -> Vec<LooseCluster> {
    #[derive(Clone, Copy)]
    enum LoosePrim {
        Seg(usize),
        Circ(usize),
    }

    let is_excluded_pt = |pt: [f64; 2]| -> bool {
        excluded_bboxes
            .iter()
            .any(|&bb| point_in_bbox_padded(pt, bb, 0.02))
            || covered_bboxes
                .iter()
                .any(|&bb| point_in_bbox_padded(pt, bb, 0.05))
    };

    // Collect loose (non-block) short primitives strictly smaller than `max_symbol_cad`
    // so structural walls, gridlines, and borders are disconnected automatically.
    let mut prims: Vec<(LoosePrim, [f64; 4])> = Vec::new();
    for (i, s) in index.segs.iter().enumerate() {
        if s.in_block || s.len > max_symbol_cad || is_excluded_pt(s.mid) {
            continue;
        }
        let bb = [
            s.a[0].min(s.b[0]),
            s.a[1].min(s.b[1]),
            s.a[0].max(s.b[0]),
            s.a[1].max(s.b[1]),
        ];
        prims.push((LoosePrim::Seg(i), bb));
    }
    for (i, c) in index.circs.iter().enumerate() {
        let diam = 2.0 * c.r;
        if c.in_block || diam > max_symbol_cad || diam < min_symbol_cad * 0.2 || is_excluded_pt(c.c)
        {
            continue;
        }
        let bb = [c.c[0] - c.r, c.c[1] - c.r, c.c[0] + c.r, c.c[1] + c.r];
        prims.push((LoosePrim::Circ(i), bb));
    }
    if prims.is_empty() {
        return Vec::new();
    }
    if prims.len() > MAX_LOOSE_PRIMITIVES {
        prims.truncate(MAX_LOOSE_PRIMITIVES);
        degradation.push("hypothesis_cap_reached");
    }

    let tree: RTree<GeomWithData<Rectangle<[f64; 2]>, usize>> = RTree::bulk_load(
        prims
            .iter()
            .enumerate()
            .map(|(idx, &(_, bb))| {
                GeomWithData::new(Rectangle::from_corners([bb[0], bb[1]], [bb[2], bb[3]]), idx)
            })
            .collect(),
    );
    let join_tol = clamp_symbol_join_tol(min_symbol_cad, max_symbol_cad);
    let mut ds = DisjointSet::new(prims.len());

    for (idx, &(_, bb)) in prims.iter().enumerate() {
        let env = AABB::from_corners(
            [bb[0] - join_tol, bb[1] - join_tol],
            [bb[2] + join_tol, bb[3] + join_tol],
        );
        for nb in tree.locate_in_envelope_intersecting(env) {
            let j = nb.data;
            if j > idx {
                ds.union(idx, j);
            }
        }
    }

    let mut groups: std::collections::BTreeMap<usize, Vec<LoosePrim>> =
        std::collections::BTreeMap::new();
    for (idx, &(p, _)) in prims.iter().enumerate() {
        let root = ds.find(idx);
        groups.entry(root).or_default().push(p);
    }

    let mut clusters = Vec::new();
    for members in groups.into_values() {
        let mut segs = Vec::new();
        let mut circs = Vec::new();
        let mut hset: BTreeSet<String> = BTreeSet::new();
        for m in members {
            match m {
                LoosePrim::Seg(si) => {
                    let s = index.segs[si];
                    if let Some(ei) = s.entity_idx {
                        if let Some(h) = index.handles.get(ei).filter(|h| !h.is_empty()) {
                            hset.insert(h.clone());
                        }
                    }
                    segs.push(s);
                }
                LoosePrim::Circ(ci) => {
                    let c = index.circs[ci];
                    if let Some(ei) = c.entity_idx {
                        if let Some(h) = index.handles.get(ei).filter(|h| !h.is_empty()) {
                            hset.insert(h.clone());
                        }
                    }
                    circs.push(c);
                }
            }
        }
        // Reject degenerate lone straight segments (must have >= 2 strokes or >= 1 circle)
        if segs.len() <= 1 && circs.is_empty() {
            continue;
        }
        let Some(bbox) = compute_bbox(&segs, &circs) else {
            continue;
        };
        let diag = (bbox[2] - bbox[0]).hypot(bbox[3] - bbox[1]);
        if diag < min_symbol_cad || diag > max_symbol_cad {
            continue;
        }
        let prim_count = segs.len() + circs.len();
        clusters.push(LooseCluster {
            bbox,
            segs,
            circs,
            handles: hset.into_iter().collect(),
            prim_count,
            diag,
        });
    }

    // Deterministic ordering: richer shapes first, then diagonal desc, then spatial coordinates
    clusters.sort_by(|a, b| {
        b.prim_count
            .cmp(&a.prim_count)
            .then_with(|| b.diag.total_cmp(&a.diag))
            .then_with(|| a.bbox[0].total_cmp(&b.bbox[0]))
            .then_with(|| a.bbox[1].total_cmp(&b.bbox[1]))
    });
    clusters
}

/// Rules and units for [`extract_exploded_symbols_from_scene`].
#[derive(Debug, Clone, Copy, Default)]
pub struct SymbolTakeoffContext<'a> {
    pub pack: Option<&'a RulePack>,
    pub units: crate::rule_pack_ctx::MeasureUnits,
}

/// Execute full legend-guided + unsupervised 0-layer exploded-symbol takeoff directly on
/// L2 [`NormalizedScene`] and extracted tables.
pub fn extract_exploded_symbols_from_scene(
    scene: &NormalizedScene,
    native_tables: &[NativeTableItem],
    grid_tables: &[GridTableItem],
    layers: &[String],
    bbox_filter: Option<(f64, f64, f64, f64)>,
    ctx: SymbolTakeoffContext<'_>,
) -> Result<SymbolTakeoffReport, CadError> {
    crate::cache_version::check_cancelled_typed()?;
    let rules: SymbolTakeoffRules = crate::plugin_host::effective_symbol_takeoff_rules(ctx.pack);
    let layer_filter: Option<HashSet<String>> = if layers.is_empty() {
        None
    } else {
        Some(layers.iter().map(|s| s.to_ascii_lowercase()).collect())
    };
    let index = SceneGeomIndex::from_scene(scene, layer_filter.as_ref());
    let mut degradation = cad_kernel::DegradationMeta::default();
    let (sheet_diag, unit_to_mm, unit_inferred, scale_source) =
        estimate_scene_diag_and_unit_to_mm(scene, ctx, &mut degradation);
    let mm_to_unit = 1.0 / unit_to_mm.max(1e-9);
    let min_symbol_cad = (rules.min_symbol_mm * mm_to_unit).max(1e-3);
    let max_symbol_cad = (rules.max_symbol_mm * mm_to_unit)
        .min(sheet_diag * 0.25)
        .max(min_symbol_cad * 2.0);

    // Pass 1: Extract graphic legend templates purely structurally (0 lexicons)
    let mut legend_templates: Vec<LegendTemplate> = Vec::new();
    let mut legend_table_bboxes: Vec<[f64; 4]> = Vec::new();
    let mut all_table_bboxes: Vec<[f64; 4]> = Vec::new();

    for nt in native_tables {
        if nt.bbox[2] > nt.bbox[0] && nt.bbox[3] > nt.bbox[1] {
            all_table_bboxes.push(nt.bbox);
        }
        let tpls = extract_legend_templates_from_table(
            &index,
            &nt.grid,
            nt.bbox,
            nt.row_count,
            nt.col_count,
            min_symbol_cad,
            max_symbol_cad,
        );
        if !tpls.is_empty() {
            legend_table_bboxes.push(nt.bbox);
            legend_templates.extend(tpls);
        }
    }
    for gt in grid_tables {
        let tpls = extract_legend_templates_from_table(
            &index,
            &gt.grid,
            gt.bbox,
            gt.row_count,
            gt.col_count,
            min_symbol_cad,
            max_symbol_cad,
        );
        let dense_table = is_plausible_grid_table_for_legend(&gt.grid);
        let avg_cell_w = (gt.bbox[2] - gt.bbox[0]).abs() / gt.col_count.max(1) as f64;
        let avg_cell_h = (gt.bbox[3] - gt.bbox[1]).abs() / gt.row_count.max(1) as f64;
        if gt.bbox[2] > gt.bbox[0]
            && gt.bbox[3] > gt.bbox[1]
            && (!tpls.is_empty()
                || (dense_table
                    && avg_cell_w <= max_symbol_cad * 1.6
                    && avg_cell_h <= max_symbol_cad * 1.6))
        {
            all_table_bboxes.push(gt.bbox);
        }
        if !tpls.is_empty() {
            legend_table_bboxes.push(gt.bbox);
            legend_templates.extend(tpls);
        }
    }

    if legend_templates.is_empty() {
        let (sb_tpls, sb_bboxes) =
            extract_sidebar_legend_templates(scene, &index, min_symbol_cad, max_symbol_cad);
        if !sb_tpls.is_empty() {
            legend_table_bboxes.extend(sb_bboxes.iter().copied());
            all_table_bboxes.extend(sb_bboxes);
            legend_templates.extend(sb_tpls);
        }
    }

    let legend_tables_found = legend_table_bboxes.len();
    let legend_templates_count = legend_templates.len();
    let excluded_legend_ref: &[[f64; 4]] = if rules.exclude_legend_tables {
        &legend_table_bboxes
    } else {
        &[]
    };

    let match_opts = MatchOptions {
        min_score: rules.min_score.clamp(0.50, 0.999),
        allow_scale: rules.allow_scale,
        scale_band: (rules.size_band_min, rules.size_band_max),
        allow_mirror: rules.allow_mirror,
        strict_local_precision: true,
        legend_bboxes: excluded_legend_ref,
    };

    // Pass 2: Match each legend template across the drawing (parallel via `rayon` when >= 4
    // templates exist, coordinated by lock-free `MatchWorkBudget`) and resolve cross-template
    // overlaps deterministically (higher complexity & higher score wins each spatial instance).
    let work_budget = MatchWorkBudget::default();
    let raw_legend_results = match_legend_templates_parallel(
        &index,
        &legend_templates,
        match_opts,
        bbox_filter,
        &work_budget,
        &mut degradation,
    )?;

    // Competitive ownership: every field instance belongs to at most one legend template, and the
    // winner does not depend on the legend row order (#1767).
    let complexities: Vec<usize> = legend_templates.iter().map(|t| t.complexity).collect();
    let field_match_sets: Vec<&[SymbolMatchItem]> =
        raw_legend_results.iter().map(|r| r.field_matches.as_slice()).collect();
    let mut final_legend_matches = resolve_cross_template_claims(&complexities, &field_match_sets);

    let mut symbols: Vec<ExplodedSymbolGroup> = Vec::new();
    let mut covered_bboxes: Vec<[f64; 4]> = Vec::new();

    for (ti, tpl) in legend_templates.iter().enumerate() {
        let mut insts = std::mem::take(&mut final_legend_matches[ti]);
        for (k, item) in insts.iter_mut().enumerate() {
            item.index = k + 1;
            covered_bboxes.push(item.bbox);
        }
        symbols.push(ExplodedSymbolGroup {
            label: tpl.label.clone(),
            source: "legend_table",
            field_count: insts.len(),
            legend_excluded_count: raw_legend_results[ti].legend_excluded,
            template_bbox: [
                r3(tpl.tpl_bbox[0]),
                r3(tpl.tpl_bbox[1]),
                r3(tpl.tpl_bbox[2]),
                r3(tpl.tpl_bbox[3]),
            ],
            template_handles: tpl.template_handles.clone(),
            instances: insts,
        });
    }

    // Pass 3: Unsupervised 0-layer exploded-symbol discovery outside blocks, tables & legend hits
    let unlabeled_clusters_count = if rules.discover_unlabeled {
        discover_unlabeled_exploded_clusters(
            &UnlabeledClusterOpts {
                index: &index,
                all_table_bboxes: &all_table_bboxes,
                min_symbol_cad,
                max_symbol_cad,
                min_cluster_count: rules.min_cluster_count.max(2),
                match_opts,
                bbox_filter,
            },
            &mut covered_bboxes,
            &work_budget,
            &mut degradation,
            &mut symbols,
        )?
    } else {
        0
    };

    let total_symbol_groups = symbols.len();
    let total_field_instances: usize = symbols.iter().map(|s| s.field_count).sum();
    let total_legend_excluded: usize = symbols.iter().map(|s| s.legend_excluded_count).sum();

    Ok(SymbolTakeoffReport {
        active_layout: scene.active_layout.clone(),
        unit_to_mm,
        unit_inferred,
        scale_source,
        legend_tables_found,
        legend_templates_count,
        unlabeled_clusters_count,
        total_symbol_groups,
        total_field_instances,
        total_legend_excluded,
        symbols,
        degradation,
    })
}

struct RawLegendResult {
    field_matches: Vec<SymbolMatchItem>,
    legend_excluded: usize,
    degraded_reasons: Vec<String>,
}

fn match_one_legend_template(
    index: &SceneGeomIndex,
    tpl: &LegendTemplate,
    match_opts: MatchOptions<'_>,
    bbox_filter: Option<(f64, f64, f64, f64)>,
    work_budget: &MatchWorkBudget,
) -> Result<RawLegendResult, CadError> {
    crate::cache_version::check_cancelled_typed()?;
    if work_budget.is_exhausted() {
        return Ok(RawLegendResult {
            field_matches: Vec::new(),
            legend_excluded: 0,
            degraded_reasons: vec!["hypothesis_cap_reached".to_string()],
        });
    }
    let outcome = match_template_from_geoms_with_budget(
        index,
        tpl.tpl_bbox,
        tpl.tpl_segs.clone(),
        tpl.tpl_circs.clone(),
        match_opts,
        work_budget,
    );
    match outcome {
        Ok(res) => {
            let mut field = Vec::new();
            let mut excl = 0usize;
            for m in res.matches {
                if m.in_legend {
                    excl += 1;
                } else if bbox_filter.is_none_or(|(x0, y0, x1, y1)| {
                    m.center[0] >= x0
                        && m.center[0] <= x1
                        && m.center[1] >= y0
                        && m.center[1] <= y1
                }) {
                    field.push(m);
                }
            }
            Ok(RawLegendResult {
                field_matches: field,
                legend_excluded: excl,
                degraded_reasons: res
                    .degraded_reasons
                    .into_iter()
                    .map(|r| r.to_string())
                    .collect(),
            })
        }
        Err(_) => Ok(RawLegendResult {
            field_matches: Vec::new(),
            legend_excluded: 0,
            degraded_reasons: Vec::new(),
        }),
    }
}

fn match_legend_templates_parallel(
    index: &SceneGeomIndex,
    legend_templates: &[LegendTemplate],
    match_opts: MatchOptions<'_>,
    bbox_filter: Option<(f64, f64, f64, f64)>,
    work_budget: &MatchWorkBudget,
    degradation: &mut cad_kernel::DegradationMeta,
) -> Result<Vec<RawLegendResult>, CadError> {
    use rayon::prelude::*;
    const PARALLEL_LEGEND_THRESHOLD: usize = 4;
    let per_tpl: Vec<Result<RawLegendResult, CadError>> =
        if legend_templates.len() >= PARALLEL_LEGEND_THRESHOLD {
            let request = cad_kernel::request_ctx::RequestContext::capture();
            cad_runtime::compute_pool::run_in_compute_pool(|| {
                legend_templates
                    .par_iter()
                    .map(|tpl| {
                        request.run(|| {
                            match_one_legend_template(index, tpl, match_opts, bbox_filter, work_budget)
                        })
                    })
                    .collect()
            })
        } else {
            legend_templates
                .iter()
                .map(|tpl| {
                    match_one_legend_template(index, tpl, match_opts, bbox_filter, work_budget)
                })
                .collect()
        };
    let mut out = Vec::with_capacity(per_tpl.len());
    for item in per_tpl {
        let res = item?;
        for r in &res.degraded_reasons {
            degradation.push(r.clone());
        }
        out.push(res);
    }
    Ok(out)
}

struct UnlabeledClusterOpts<'a> {
    index: &'a SceneGeomIndex,
    all_table_bboxes: &'a [[f64; 4]],
    min_symbol_cad: f64,
    max_symbol_cad: f64,
    min_cluster_count: usize,
    match_opts: MatchOptions<'a>,
    bbox_filter: Option<(f64, f64, f64, f64)>,
}

fn discover_unlabeled_exploded_clusters(
    opts: &UnlabeledClusterOpts<'_>,
    covered_bboxes: &mut Vec<[f64; 4]>,
    work_budget: &MatchWorkBudget,
    degradation: &mut cad_kernel::DegradationMeta,
    symbols: &mut Vec<ExplodedSymbolGroup>,
) -> Result<usize, CadError> {
    let clusters = cluster_loose_exploded_primitives(
        opts.index,
        opts.all_table_bboxes,
        covered_bboxes,
        opts.min_symbol_cad,
        opts.max_symbol_cad,
        degradation,
    );
    let mut unlabeled_clusters_count = 0usize;
    let mut probes = 0usize;
    for cl in clusters {
        crate::cache_version::check_cancelled_typed()?;
        if probes >= MAX_AUTO_CLUSTER_PROBES || work_budget.is_exhausted() {
            degradation.push("hypothesis_cap_reached");
            break;
        }
        let cl_center = [
            0.5 * (cl.bbox[0] + cl.bbox[2]),
            0.5 * (cl.bbox[1] + cl.bbox[3]),
        ];
        let already_covered = covered_bboxes.iter().any(|&bb| {
            let d = (cl_center[0] - 0.5 * (bb[0] + bb[2]))
                .hypot(cl_center[1] - 0.5 * (bb[1] + bb[3]));
            d < cl.diag * 0.45 || bbox_iou(cl.bbox, bb) > 0.35
        });
        if already_covered {
            continue;
        }
        probes += 1;

        let Ok(res) = match_template_from_geoms_with_budget(
            opts.index,
            cl.bbox,
            cl.segs,
            cl.circs,
            opts.match_opts,
            work_budget,
        ) else {
            continue;
        };
        for r in &res.degraded_reasons {
            degradation.push((*r).to_string());
        }

        let mut field_insts: Vec<SymbolMatchItem> = Vec::new();
        let mut legend_excl = 0usize;
        for m in res.matches {
            if m.in_legend
                || opts
                    .all_table_bboxes
                    .iter()
                    .any(|&tb| point_in_bbox_padded(m.center, tb, 0.02))
            {
                legend_excl += 1;
                continue;
            }
            if opts.bbox_filter.is_some_and(|(x0, y0, x1, y1)| {
                m.center[0] < x0 || m.center[0] > x1 || m.center[1] < y0 || m.center[1] > y1
            }) {
                continue;
            }
            let diag_m = (m.bbox[2] - m.bbox[0]).hypot(m.bbox[3] - m.bbox[1]).max(1e-6);
            let overlaps_cov = covered_bboxes.iter().any(|&bb| {
                let d = (m.center[0] - 0.5 * (bb[0] + bb[2]))
                    .hypot(m.center[1] - 0.5 * (bb[1] + bb[3]));
                d < diag_m * 0.45 || bbox_iou(m.bbox, bb) > 0.35
            });
            if !overlaps_cov {
                field_insts.push(m);
            }
        }

        if field_insts.len() >= opts.min_cluster_count {
            unlabeled_clusters_count += 1;
            for (k, item) in field_insts.iter_mut().enumerate() {
                item.index = k + 1;
                covered_bboxes.push(item.bbox);
            }
            symbols.push(ExplodedSymbolGroup {
                label: format!("exploded_symbol_{unlabeled_clusters_count}"),
                source: "auto_cluster",
                field_count: field_insts.len(),
                legend_excluded_count: legend_excl,
                template_bbox: [
                    r3(cl.bbox[0]),
                    r3(cl.bbox[1]),
                    r3(cl.bbox[2]),
                    r3(cl.bbox[3]),
                ],
                template_handles: cl.handles,
                instances: field_insts,
            });
        }
    }
    Ok(unlabeled_clusters_count)
}

/// Compute a scale-adaptive symbol join tolerance without panicking when
/// `max_symbol_cad < 0.0334` (e.g. meter-scaled drawings) or inputs are non-finite.
fn clamp_symbol_join_tol(min_symbol_cad: f64, max_symbol_cad: f64) -> f64 {
    let hi = if max_symbol_cad.is_finite() {
        (max_symbol_cad * 0.03).max(0.0)
    } else {
        1e-3
    };
    let lo = 1e-3_f64.min(hi);
    if min_symbol_cad.is_finite() {
        (min_symbol_cad * 0.15).clamp(lo, hi)
    } else {
        lo
    }
}

/// Resolve cross-template overlaps so each spatial field instance is owned by exactly one legend
/// template (#1767).
///
/// All candidates of all templates are ranked together by `(complexity desc, score desc,
/// template index asc, match index asc)` and then accepted greedily with spatial NMS. A richer
/// template therefore still beats a simpler sub-shape (a lone circle cannot steal a circle+cross),
/// and between equally complex templates the better-scoring match wins regardless of which legend
/// row came first, instead of both keeping the same instance. Each template's surviving matches
/// keep their original relative order.
fn resolve_cross_template_claims(
    complexities: &[usize],
    field_matches: &[&[SymbolMatchItem]],
) -> Vec<Vec<SymbolMatchItem>> {
    let mut candidates: Vec<(usize, usize)> = field_matches
        .iter()
        .enumerate()
        .flat_map(|(ti, ms)| (0..ms.len()).map(move |mi| (ti, mi)))
        .collect();
    let comp_of = |ti: usize| complexities.get(ti).copied().unwrap_or(0);
    // `f64::max` drops NaN, so a non-finite score can never outrank a real match.
    let score_of = |ti: usize, mi: usize| field_matches[ti][mi].score.max(f64::MIN);
    candidates.sort_by(|&(ta, ma), &(tb, mb)| {
        comp_of(tb)
            .cmp(&comp_of(ta))
            .then_with(|| score_of(tb, mb).total_cmp(&score_of(ta, ma)))
            .then_with(|| ta.cmp(&tb))
            .then_with(|| ma.cmp(&mb))
    });

    let mut claimed: Vec<([f64; 4], [f64; 2])> = Vec::new();
    let mut accepted: Vec<Vec<usize>> = vec![Vec::new(); field_matches.len()];
    for (ti, mi) in candidates {
        let m = &field_matches[ti][mi];
        let diag_m = (m.bbox[2] - m.bbox[0]).hypot(m.bbox[3] - m.bbox[1]).max(1e-6);
        let overlaps_claimed = claimed.iter().any(|&(c_bb, c_ctr)| {
            let d = (m.center[0] - c_ctr[0]).hypot(m.center[1] - c_ctr[1]);
            d < diag_m * 0.45 || bbox_iou(m.bbox, c_bb) > 0.35
        });
        if !overlaps_claimed {
            claimed.push((m.bbox, m.center));
            accepted[ti].push(mi);
        }
    }

    accepted
        .into_iter()
        .enumerate()
        .map(|(ti, mut idxs)| {
            idxs.sort_unstable();
            idxs.into_iter().map(|mi| field_matches[ti][mi].clone()).collect()
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use acadrust::entities::{Circle, Line, LwPolyline, LwVertex, Text};
    use acadrust::{CadDocument, EntityType, Vector2, Vector3};

    fn add_rect(doc: &mut CadDocument, x0: f64, y0: f64, x1: f64, y1: f64) {
        let mut lp = LwPolyline::new();
        lp.common.layer = "0".to_string();
        lp.is_closed = true;
        for (x, y) in [(x0, y0), (x1, y0), (x1, y1), (x0, y1)] {
            lp.vertices.push(LwVertex::new(Vector2::new(x, y)));
        }
        doc.add_entity(EntityType::LwPolyline(lp)).unwrap();
    }

    fn add_smoke_detector(doc: &mut CadDocument, cx: f64, cy: f64, r: f64, rot_deg: f64) {
        let mut c = Circle::default();
        c.common.layer = "0".to_string();
        c.center = Vector3::new(cx, cy, 0.0);
        c.radius = r;
        doc.add_entity(EntityType::Circle(c)).unwrap();
        let rad = rot_deg.to_radians();
        let (cr, sr) = (rad.cos(), rad.sin());
        for (x1, y1, x2, y2) in [(-r, 0.0, r, 0.0), (0.0, -r, 0.0, r)] {
            let mut l = Line::from_coords(
                cx + x1 * cr - y1 * sr,
                cy + x1 * sr + y1 * cr,
                0.0,
                cx + x2 * cr - y2 * sr,
                cy + x2 * sr + y2 * cr,
                0.0,
            );
            l.common.layer = "0".to_string();
            doc.add_entity(EntityType::Line(l)).unwrap();
        }
    }

    fn add_downlight(doc: &mut CadDocument, cx: f64, cy: f64, half: f64, rot_deg: f64) {
        let rad = rot_deg.to_radians();
        let (cr, sr) = (rad.cos(), rad.sin());
        let pts: Vec<(f64, f64)> = [(-half, -half), (half, -half), (half, half), (-half, half)]
            .into_iter()
            .map(|(x, y)| (cx + x * cr - y * sr, cy + x * sr + y * cr))
            .collect();
        let mut lp = LwPolyline::new();
        lp.common.layer = "0".to_string();
        lp.is_closed = true;
        for &(x, y) in &pts {
            lp.vertices.push(LwVertex::new(Vector2::new(x, y)));
        }
        doc.add_entity(EntityType::LwPolyline(lp)).unwrap();
        let mut diag = Line::from_coords(pts[0].0, pts[0].1, 0.0, pts[2].0, pts[2].1, 0.0);
        diag.common.layer = "0".to_string();
        doc.add_entity(EntityType::Line(diag)).unwrap();
    }

    #[test]
    fn test_legend_guided_wall_touching_rotated_scaled_and_legend_exclusion() {
        let mut doc = CadDocument::new();
        doc.header.insertion_units = 4; // mm
        // 10m x 8m hall on layer 0
        add_rect(&mut doc, 0.0, 0.0, 10000.0, 8000.0);
        // 6 exploded smoke detectors (2 wall-touching + 45 deg + 1.2x scale)
        for (cx, cy, r, rot) in [
            (2000.0, 2000.0, 150.0, 0.0),
            (5000.0, 2000.0, 150.0, 90.0),
            (8000.0, 2000.0, 180.0, 0.0),
            (2000.0, 6000.0, 150.0, 45.0),
            (150.0, 4000.0, 150.0, 0.0),   // touching left wall x=0
            (5000.0, 7850.0, 150.0, 90.0), // touching top wall y=8000
        ] {
            add_smoke_detector(&mut doc, cx, cy, r, rot);
        }
        // 4 exploded downlights (0/90/180/270 + 1.2x scale)
        for (cx, cy, h, rot) in [
            (3500.0, 3000.0, 140.0, 0.0),
            (6500.0, 3000.0, 140.0, 90.0),
            (3500.0, 5500.0, 140.0, 180.0),
            (6500.0, 5500.0, 168.0, 270.0),
        ] {
            add_downlight(&mut doc, cx, cy, h, rot);
        }
        // Legend table on right [11500..15500] x [5000..8000]
        add_rect(&mut doc, 11500.0, 5000.0, 15500.0, 8000.0);
        for (x0, y0, x1, y1) in [
            (11500.0, 7000.0, 15500.0, 7000.0),
            (11500.0, 6000.0, 15500.0, 6000.0),
            (13000.0, 5000.0, 13000.0, 8000.0),
        ] {
            let mut l = Line::from_coords(x0, y0, 0.0, x1, y1, 0.0);
            l.common.layer = "0".to_string();
            doc.add_entity(EntityType::Line(l)).unwrap();
        }
        add_smoke_detector(&mut doc, 12250.0, 6500.0, 150.0, 0.0);
        add_downlight(&mut doc, 12250.0, 5500.0, 140.0, 0.0);
        for (txt, x, y) in [
            ("LEGEND", 11900.0, 7350.0),
            ("DESCRIPTION", 13700.0, 7350.0),
            ("Smoke Detector", 13200.0, 6400.0),
            ("Recessed Downlight", 13200.0, 5400.0),
        ] {
            doc.add_entity(EntityType::Text(
                Box::new(Text::with_value(txt.to_string(), Vector3::new(x, y, 0.0)).with_height(200.0)),
            ))
            .unwrap();
        }

        let scene = crate::scene_ir::build_normalized_scene_with_opts(&doc, None, "Model", false, &[])
            .expect("scene");
        let gt = GridTableItem {
            source: "line_grid",
            table_title: None,
            bbox: [11500.0, 5000.0, 15500.0, 8000.0],
            row_count: 3,
            col_count: 2,
            cell_count: 6,
            rows: vec![
                "LEGEND | DESCRIPTION".into(),
                " | Smoke Detector".into(),
                " | Recessed Downlight".into(),
            ],
            grid: vec![
                vec!["LEGEND".into(), "DESCRIPTION".into()],
                vec!["".into(), "Smoke Detector".into()],
                vec!["".into(), "Recessed Downlight".into()],
            ],
            cells: Vec::new(),
            handle: None,
            space: None,
            angle_deg: None,
            table_style: None,
        };

        let rep = extract_exploded_symbols_from_scene(&scene, &[], &[gt], &[], None, Default::default())
            .expect("symbol takeoff");
        assert_eq!(rep.legend_tables_found, 1);
        assert_eq!(rep.legend_templates_count, 2);
        assert_eq!(rep.unlabeled_clusters_count, 0, "symbols={:?}", rep.symbols);
        let smoke = rep.symbols.iter().find(|s| s.label == "Smoke Detector").expect("smoke");
        let light = rep
            .symbols
            .iter()
            .find(|s| s.label == "Recessed Downlight")
            .expect("light");
        assert_eq!(smoke.field_count, 6, "smoke={:?}", smoke);
        assert_eq!(smoke.legend_excluded_count, 1);
        assert_eq!(light.field_count, 4, "light={:?}", light);
        assert_eq!(light.legend_excluded_count, 1);
        assert!(
            smoke.instances.iter().all(|m| !m.source_handles.is_empty()),
            "every matched instance must carry entity handle provenance"
        );
    }

    #[test]
    fn test_unsupervised_layer0_auto_clustering_without_legend_and_sensitivity_sweep() {
        let mut doc = CadDocument::new();
        doc.header.insertion_units = 4; // mm
        // 10m x 8m hall on layer 0 — NO legend table at all!
        add_rect(&mut doc, 0.0, 0.0, 10000.0, 8000.0);
        // 3 smoke detectors (1 touching left wall) + 4 downlights
        for (cx, cy, r, rot) in [
            (2000.0, 2000.0, 150.0, 0.0),
            (5000.0, 2000.0, 180.0, 45.0),
            (150.0, 5000.0, 150.0, 90.0), // touching left wall x=0
        ] {
            add_smoke_detector(&mut doc, cx, cy, r, rot);
        }
        for (cx, cy, h, rot) in [
            (3500.0, 5000.0, 140.0, 0.0),
            (6500.0, 5000.0, 140.0, 90.0),
            (3500.0, 6800.0, 140.0, 180.0),
            (6500.0, 6800.0, 168.0, 270.0),
        ] {
            add_downlight(&mut doc, cx, cy, h, rot);
        }
        // Single distractor triangle (count=1 < min_cluster_count=2) must NOT be emitted
        add_rect(&mut doc, 8500.0, 6500.0, 9100.0, 6900.0);

        let scene = crate::scene_ir::build_normalized_scene_with_opts(&doc, None, "Model", false, &[])
            .expect("scene");

        // Governance ±30% sensitivity sweep across min_symbol_mm / max_symbol_mm / size_band
        let base = SymbolTakeoffRules::default();
        for factor in [0.70_f64, 1.0_f64, 1.30_f64] {
            let mut rules = base.clone();
            rules.min_symbol_mm = base.min_symbol_mm * factor;
            rules.max_symbol_mm = base.max_symbol_mm * factor;
            rules.size_band_min = (base.size_band_min * factor).clamp(0.2, 0.8);
            rules.size_band_max = (base.size_band_max * factor).clamp(1.25, 4.0);
            let mut pack = RulePack::default();
            pack.takeoff.symbol_takeoff = Some(rules);

            let ctx = SymbolTakeoffContext { pack: Some(&pack), ..Default::default() };
            let rep = extract_exploded_symbols_from_scene(&scene, &[], &[], &[], None, ctx)
                .expect("unsupervised sweep");
            assert_eq!(rep.legend_tables_found, 0);
            assert_eq!(
                rep.unlabeled_clusters_count, 2,
                "factor={factor} symbols={:?}",
                rep.symbols
            );
            let mut counts: Vec<usize> = rep.symbols.iter().map(|s| s.field_count).collect();
            counts.sort_unstable();
            assert_eq!(counts, vec![3, 4], "factor={factor} symbols={:?}", rep.symbols);
        }
    }

    #[test]
    fn test_one_positive_three_negative_non_legend_tables_never_emit_templates() {
        let mut doc = CadDocument::new();
        doc.header.insertion_units = 4;
        // Negative 1: Ordinary room area schedule (text only, no graphic symbols inside cells)
        add_rect(&mut doc, 0.0, 0.0, 4000.0, 3000.0);
        // Negative 2: Door schedule (text + numbers, no graphic symbols)
        // Negative 3: Legend cell with only a lone meaningless line & numeric column
        let mut stray = Line::from_coords(100.0, 100.0, 0.0, 400.0, 100.0, 0.0);
        stray.common.layer = "0".to_string();
        doc.add_entity(EntityType::Line(stray)).unwrap();

        let scene = crate::scene_ir::build_normalized_scene_with_opts(&doc, None, "Model", false, &[])
            .expect("scene");
        let room_tbl = GridTableItem {
            source: "line_grid",
            table_title: None,
            bbox: [10000.0, 0.0, 14000.0, 3000.0],
            row_count: 2,
            col_count: 2,
            cell_count: 4,
            rows: vec!["Room | Area".into(), "101 | 48.0m2".into()],
            grid: vec![
                vec!["Room".into(), "Area".into()],
                vec!["101".into(), "48.0m2".into()],
            ],
            cells: Vec::new(),
            handle: None,
            space: None,
            angle_deg: None,
            table_style: None,
        };
        let door_tbl = GridTableItem {
            source: "line_grid",
            table_title: None,
            bbox: [15000.0, 0.0, 19000.0, 3000.0],
            row_count: 2,
            col_count: 2,
            cell_count: 4,
            rows: vec!["Door | Qty".into(), "M0921 | 6".into()],
            grid: vec![
                vec!["Door".into(), "Qty".into()],
                vec!["M0921".into(), "6".into()],
            ],
            cells: Vec::new(),
            handle: None,
            space: None,
            angle_deg: None,
            table_style: None,
        };
        let num_only_tbl = GridTableItem {
            source: "line_grid",
            table_title: None,
            bbox: [0.0, 0.0, 4000.0, 3000.0],
            row_count: 2,
            col_count: 2,
            cell_count: 4,
            rows: vec!["Col1 | Col2".into(), " | 123.45".into()],
            grid: vec![
                vec!["Col1".into(), "Col2".into()],
                vec!["".into(), "123.45".into()],
            ],
            cells: Vec::new(),
            handle: None,
            space: None,
            angle_deg: None,
            table_style: None,
        };
        let rep = extract_exploded_symbols_from_scene(
            &scene,
            &[],
            &[room_tbl, door_tbl, num_only_tbl],
            &[],
            None,
            Default::default(),
        )
        .expect("negatives");
        assert_eq!(rep.legend_tables_found, 0);
        assert_eq!(rep.legend_templates_count, 0);
    }

    #[test]
    fn empty_wall_cavity_grid_table_rejected_and_sidebar_legend_counted() {
        // Floor plan misdetected as grid table (empty top & bottom rows) must be rejected.
        let fake_plan_grid = vec![
            vec!["".into(), "".into()],
            vec!["ROOM A".into(), "ROOM B".into()],
            vec!["".into(), "".into()],
        ];
        assert!(!is_plausible_grid_table_for_legend(&fake_plan_grid));

        // Real 2-row legend table passes.
        let real_legend = vec![
            vec!["".into(), "SMOKE DETECTOR".into()],
            vec!["".into(), "DOWNLIGHT".into()],
        ];
        assert!(is_plausible_grid_table_for_legend(&real_legend));
    }

    fn claim_item(cx: f64, cy: f64, half: f64, score: f64) -> SymbolMatchItem {
        SymbolMatchItem {
            index: 0,
            center: [cx, cy],
            bbox: [cx - half, cy - half, cx + half, cy + half],
            rotation_deg: 0.0,
            scale: 1.0,
            mirrored: false,
            score,
            forward_recall: score,
            local_precision: score,
            is_sample: false,
            in_legend: false,
            source_handles: Vec::new(),
            source_layers: Vec::new(),
        }
    }

    #[test]
    fn equal_complexity_templates_never_double_claim_and_ignore_legend_row_order() {
        // #1767: Type A (0.9836) and Type B (1.0) share complexity and hit the same 3 instances.
        let centers = [(3500.0, 1000.0), (5000.0, 1000.0), (6500.0, 1000.0)];
        let weak: Vec<SymbolMatchItem> =
            centers.iter().map(|&(x, y)| claim_item(x, y, 150.0, 0.9836)).collect();
        let strong: Vec<SymbolMatchItem> =
            centers.iter().map(|&(x, y)| claim_item(x, y, 150.0, 1.0)).collect();

        // Legend order [Type A, Type B].
        let ab = resolve_cross_template_claims(&[5, 5], &[weak.as_slice(), strong.as_slice()]);
        assert_eq!(ab[0].len(), 0, "weak Type A claim must be evicted: {:?}", ab[0]);
        assert_eq!(ab[1].len(), 3);
        assert!(ab[1].iter().all(|m| (m.score - 1.0).abs() < 1e-12));

        // Legend order [Type B, Type A] gives the same ownership.
        let ba = resolve_cross_template_claims(&[5, 5], &[strong.as_slice(), weak.as_slice()]);
        assert_eq!(ba[0].len(), 3);
        assert_eq!(ba[1].len(), 0);
        assert_eq!(ab.iter().map(Vec::len).sum::<usize>(), 3);
        assert_eq!(ba.iter().map(Vec::len).sum::<usize>(), 3);
    }

    #[test]
    fn richer_template_keeps_instance_over_higher_scoring_sub_shape() {
        let rich = vec![claim_item(0.0, 0.0, 150.0, 0.90)];
        let sub = vec![claim_item(0.0, 0.0, 150.0, 1.0), claim_item(2000.0, 0.0, 150.0, 1.0)];
        for rich_first in [true, false] {
            let (complexities, sets, rich_i, sub_i) = if rich_first {
                ([4usize, 2usize], [rich.as_slice(), sub.as_slice()], 0usize, 1usize)
            } else {
                ([2usize, 4usize], [sub.as_slice(), rich.as_slice()], 1usize, 0usize)
            };
            let out = resolve_cross_template_claims(&complexities, &sets);
            assert_eq!(out[rich_i].len(), 1);
            assert_eq!(out[sub_i].len(), 1, "sub-shape keeps only its unshared hit");
            assert_eq!(out[sub_i][0].center, [2000.0, 0.0]);
        }
    }

    #[test]
    fn resolved_claims_keep_each_template_match_order() {
        let ms = vec![
            claim_item(0.0, 0.0, 100.0, 0.80),
            claim_item(1000.0, 0.0, 100.0, 0.99),
            claim_item(2000.0, 0.0, 100.0, 0.90),
        ];
        let out = resolve_cross_template_claims(&[3], &[ms.as_slice()]);
        let xs: Vec<f64> = out[0].iter().map(|m| m.center[0]).collect();
        assert_eq!(xs, vec![0.0, 1000.0, 2000.0]);
    }

    #[test]
    fn clamp_symbol_join_tol_handles_tiny_and_non_finite_bounds() {
        assert!((clamp_symbol_join_tol(100.0, 500.0) - 15.0).abs() < 1e-12);
        assert!((clamp_symbol_join_tol(0.001, 500.0) - 1e-3).abs() < 1e-12);
        // Previously panicked when `max_symbol_cad * 0.03 < 1e-3`.
        assert!((clamp_symbol_join_tol(0.01, 0.02) - 0.0006).abs() < 1e-12);
        assert_eq!(clamp_symbol_join_tol(0.01, 0.0), 0.0);
        assert_eq!(clamp_symbol_join_tol(f64::NAN, 0.02), 0.0006);
        assert_eq!(clamp_symbol_join_tol(10.0, f64::NAN), 1e-3);
    }

    #[test]
    fn exploded_chairs_group_the_same_way_in_any_entity_order() {
        // Issue #1833: 8 chairs (450 square seat + back line), four upright and four turned
        // 180 deg. Listing the upright chairs' back line before their seat used to change the
        // template anchor and let an offset hypothesis claim the flipped chairs' dedup cells,
        // splitting them into a second group of 4.
        let spots = [(4000.0, 3000.0, 1.0), (5000.0, 3000.0, 1.0), (6000.0, 3000.0, 1.0),
            (7000.0, 3000.0, 1.0), (4000.0, 5000.0, -1.0), (5000.0, 5000.0, -1.0),
            (6000.0, 5000.0, -1.0), (7000.0, 5000.0, -1.0)];
        for back_first in [false, true] {
            let mut doc = CadDocument::new();
            doc.header.insertion_units = 4; // mm
            add_rect(&mut doc, 0.0, 0.0, 12000.0, 8000.0);
            for &(cx, cy, s) in &spots {
                let p = |x: f64, y: f64| (cx + s * x, cy + s * y);
                let seat = [
                    (p(-225.0, -225.0), p(225.0, -225.0)),
                    (p(225.0, -225.0), p(225.0, 225.0)),
                    (p(225.0, 225.0), p(-225.0, 225.0)),
                    (p(-225.0, 225.0), p(-225.0, -225.0)),
                ];
                let back = (p(-225.0, 180.0), p(225.0, 180.0));
                let mut lines = seat.to_vec();
                if back_first && s > 0.0 {
                    lines.insert(0, back);
                } else {
                    lines.push(back);
                }
                for ((x0, y0), (x1, y1)) in lines {
                    let mut l = Line::from_coords(x0, y0, 0.0, x1, y1, 0.0);
                    l.common.layer = "0".to_string();
                    doc.add_entity(EntityType::Line(l)).unwrap();
                }
            }
            let scene =
                crate::scene_ir::build_normalized_scene_with_opts(&doc, None, "Model", false, &[])
                    .expect("scene");
            let rep = extract_exploded_symbols_from_scene(&scene, &[], &[], &[], None, Default::default())
                .expect("symbol takeoff");
            let counts: Vec<usize> = rep.symbols.iter().map(|s| s.field_count).collect();
            assert_eq!(counts, vec![8], "back_first={back_first} symbols={:?}", rep.symbols);
        }
    }

    #[test]
    fn cancelled_request_stops_takeoff_with_the_cancelled_error() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../tests/fixtures/takeoff_bench/03_layer0_exploded_symbols.dxf"
        );
        let (doc, _, _) = crate::doc_loader::load_cached_doc(std::path::Path::new(path)).unwrap();
        let scene = crate::scene_ir::build_normalized_scene_with_opts(&doc, None, "Model", false, &[])
            .unwrap();
        let run = || {
            extract_exploded_symbols_from_scene(&scene, &[], &[], &[], None, Default::default())
        };
        assert!(run().is_ok());
        let flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
        let err = cad_kernel::request_ctx::with_request(Some(flag), run).unwrap_err();
        assert_eq!(err, CadError::cancelled("request cancelled"));
        assert_eq!(err.code().as_str(), "RUNTIME_ERROR");
        assert_eq!(err.to_string(), "Cancelled: request cancelled");
    }
}
