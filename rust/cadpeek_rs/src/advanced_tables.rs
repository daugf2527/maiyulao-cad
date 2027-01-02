//! Advanced engineering table extraction for `maiyulao-cad`:
//! 1. Diagonal split header detector (`斜线表头`) for corner cell `(r0=0, c0=0)`
//! 2. Multi-column wrapped long-table stitcher (`跨栏长表`)
//! 3. Embedded `OLE2FRAME` Excel (`.xlsx` ZIP OOXML + OLE2 CFB `Package` / BIFF8 `.xls`) extractor

use crate::rich_ir::raster_vpclip::{decode_raster_image_from_bytes, DecodedRasterImage};
use crate::{rot_xy, GridTableItem, LayerState, NativeTableItem, TextItem};
use acadrust::entities::{OleObjectType, OlePresentation};
use acadrust::{CadDocument, EntityType, Handle};
use calamine::{Data, DataRef, Dimensions, Reader, SheetVisible, Xls, XlsOptions, Xlsb, Xlsx};
use quick_xml::events::Event as XmlEvent;
use quick_xml::Reader as XmlReader;
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::io::{Cursor, Read, Write};
use std::path::PathBuf;
use zip::write::SimpleFileOptions;
use zip::{ZipArchive, ZipWriter};

const ZIP_LOCAL_SIG: [u8; 4] = [0x50, 0x4B, 0x03, 0x04];
const CFB_MAGIC: [u8; 8] = [0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1];
const MAX_ZIP_UNCOMPRESSED: usize = 64 * 1024 * 1024;
const MAX_CFB_STREAM_BYTES: usize = 16 * 1024 * 1024;
const MAX_XLSX_ROWS: usize = 5000;
const MAX_XLSX_COLS: usize = 200;
/// Hard ceiling on total cells scanned from any single worksheet stream so a sheet
/// formatted to row 1,048,576 cannot OOM or stall parsing.
const MAX_CALAMINE_CELLS_SCANNED: usize = 500_000;

// ---------------------------------------------------------------------------
// 1. Diagonal Split Header Detector (斜线表头)
// ---------------------------------------------------------------------------

/// Parsed diagonal split header in a table's top-left corner cell `(r0=0, c0=0)`.
#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
pub struct DiagonalHeaderInfo {
    pub r0: usize,
    pub c0: usize,
    pub row_axis: String,
    pub col_axis: String,
    pub mid_axis: Option<String>,
    pub formatted: String,
}

#[inline]
fn table_eligible_for_diagonal_header(table: &GridTableItem) -> bool {
    if table.row_count < 2 || table.col_count < 2 {
        return false;
    }
    let [tx0, ty0, tx1, ty1] = table.bbox;
    let tw = (tx1 - tx0).abs();
    let th = (ty1 - ty0).abs();
    tw >= 1e-12 && th >= 1e-12
}

fn infer_layout_name_from_ents(doc: &CadDocument, ents: &[&EntityType]) -> String {
    let layouts = crate::collect_layouts(doc);
    for ent in ents.iter().take(16) {
        let owner = ent.common().owner_handle;
        if let Some((name, _)) = layouts.iter().find(|(_, br_h)| *br_h == owner) {
            return name.clone();
        }
        let h = ent.common().handle;
        for (name, br_h) in &layouts {
            if let Some(br) = doc.block_records.iter().find(|b| b.handle == *br_h) {
                if br.entity_handles.contains(&h) {
                    return name.clone();
                }
            }
        }
    }
    "auto".to_string()
}

/// Detect diagonal split headers (`斜线表头`) inside a `GridTableItem`'s `(0, 0)` corner cell
/// directly from a [`crate::scene_ir::NormalizedScene`] via `scene.entity_rtree` in `O(log N)`.
///
/// `(do_rot, cos_a, sin_a)` describes the rotation applied to `table.bbox` and `texts`
/// relative to WCS; when `scene.ucs_deg` differs from the caller's rotation, the query box
/// is inverse-rotated into `scene` space and matched segments are rotated back into the
/// caller's table coordinate frame with zero coordinate drift.
pub fn detect_diagonal_headers_from_scene(
    scene: &crate::scene_ir::NormalizedScene,
    table: &GridTableItem,
    texts: &[TextItem],
    do_rot: bool,
    cos_a: f64,
    sin_a: f64,
) -> Option<DiagonalHeaderInfo> {
    if !table_eligible_for_diagonal_header(table) {
        return None;
    }
    let [tx0, ty0, tx1, ty1] = table.bbox;
    let tw = (tx1 - tx0).abs();
    let th = (ty1 - ty0).abs();
    let pad = tw.min(th) * 0.03;
    let clip = (tx0 - pad, ty0 - pad, tx1 + pad, ty1 + pad);

    let (s_cos, s_sin) = if scene.ucs_deg.abs() > 1.0 {
        let rad = -scene.ucs_deg.to_radians();
        (rad.cos(), rad.sin())
    } else {
        (1.0, 0.0)
    };
    let (t_cos, t_sin) = if do_rot { (cos_a, sin_a) } else { (1.0, 0.0) };
    // Relative rotation mapping scene coordinates -> caller table frame: p_target = R(delta) * p_scene.
    let d_cos = t_cos * s_cos + t_sin * s_sin;
    let d_sin = t_sin * s_cos - t_cos * s_sin;
    let need_rel_rot = (d_cos - 1.0).abs() > 1e-6 || d_sin.abs() > 1e-6;

    let (qmin_x, qmin_y, qmax_x, qmax_y) = if need_rel_rot {
        let corners = [
            rot_xy(clip.0, clip.1, d_cos, -d_sin),
            rot_xy(clip.2, clip.1, d_cos, -d_sin),
            rot_xy(clip.2, clip.3, d_cos, -d_sin),
            rot_xy(clip.0, clip.3, d_cos, -d_sin),
        ];
        let mut x0 = f64::INFINITY;
        let mut y0 = f64::INFINITY;
        let mut x1 = f64::NEG_INFINITY;
        let mut y1 = f64::NEG_INFINITY;
        for (cx, cy) in corners {
            x0 = x0.min(cx);
            y0 = y0.min(cy);
            x1 = x1.max(cx);
            y1 = y1.max(cy);
        }
        (x0, y0, x1, y1)
    } else {
        clip
    };

    if !qmin_x.is_finite() || !qmin_y.is_finite() || !qmax_x.is_finite() || !qmax_y.is_finite() {
        return None;
    }

    let query_env = rstar::AABB::from_corners([qmin_x, qmin_y], [qmax_x, qmax_y]);
    let mut hit_indices: Vec<usize> = scene
        .entity_rtree
        .locate_in_envelope_intersecting(query_env)
        .map(|h| h.data)
        .collect();
    if hit_indices.is_empty() {
        return None;
    }
    hit_indices.sort_unstable();

    let xf = |pt: [f64; 2]| -> (f64, f64) {
        if need_rel_rot {
            rot_xy(pt[0], pt[1], d_cos, d_sin)
        } else {
            (pt[0], pt[1])
        }
    };

    let mut segs: Vec<((f64, f64), (f64, f64))> = Vec::new();
    let push_if_inside = |segs: &mut Vec<((f64, f64), (f64, f64))>, p0: (f64, f64), p1: (f64, f64)| {
        if segs.len() >= 16_384 {
            return;
        }
        let smin_x = p0.0.min(p1.0);
        let smin_y = p0.1.min(p1.1);
        let smax_x = p0.0.max(p1.0);
        let smax_y = p0.1.max(p1.1);
        if smax_x < clip.0 || smin_x > clip.2 || smax_y < clip.1 || smin_y > clip.3 {
            return;
        }
        segs.push((p0, p1));
    };

    for idx in hit_indices {
        if segs.len() >= 16_384 {
            break;
        }
        let Some(ent) = scene.entities.get(idx) else {
            continue;
        };
        if ent.occluded_by_wipeout {
            continue;
        }
        match ent.etype.as_str() {
            "LINE" => {
                if ent.points.len() >= 2 {
                    push_if_inside(&mut segs, xf(ent.points[0]), xf(ent.points[1]));
                }
            }
            "LWPOLYLINE" | "POLYLINE2D" => {
                if let Some(curve_segs) = ent.curve_segments.as_deref() {
                    for seg in curve_segs {
                        match seg {
                            crate::scene_ir::PolyCurveSeg::Line(p0, p1) => {
                                push_if_inside(&mut segs, xf(*p0), xf(*p1));
                            }
                            crate::scene_ir::PolyCurveSeg::Shallow(arc, [p0, p1])
                                if arc.sweep.abs() <= 0.2 =>
                            {
                                push_if_inside(&mut segs, xf(*p0), xf(*p1));
                            }
                            crate::scene_ir::PolyCurveSeg::Arc(_)
                            | crate::scene_ir::PolyCurveSeg::Shallow(_, _) => {}
                        }
                    }
                } else if ent.points.len() >= 2 {
                    for win in ent.points.windows(2) {
                        push_if_inside(&mut segs, xf(win[0]), xf(win[1]));
                    }
                    if ent.closed && ent.points.len() >= 3 {
                        if let (Some(&first), Some(&last)) = (ent.points.first(), ent.points.last())
                        {
                            push_if_inside(&mut segs, xf(last), xf(first));
                        }
                    }
                }
            }
            _ => {}
        }
    }

    if segs.is_empty() {
        return None;
    }

    let cell_bbox = infer_corner_cell_bbox(table, &segs);
    detect_diagonal_header_from_segments(table, cell_bbox, &segs, texts)
}

/// Batch variant of [`detect_diagonal_headers_from_scene`] scanning all `GridTableItem`s
/// against `scene.entity_rtree` in `O(T log N)`.
pub fn detect_all_diagonal_headers_from_scene(
    scene: &crate::scene_ir::NormalizedScene,
    tables: &[GridTableItem],
    texts: &[TextItem],
    do_rot: bool,
    cos_a: f64,
    sin_a: f64,
) -> Vec<(usize, DiagonalHeaderInfo)> {
    if tables.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    for (idx, tbl) in tables.iter().enumerate() {
        if let Some(info) =
            detect_diagonal_headers_from_scene(scene, tbl, texts, do_rot, cos_a, sin_a)
        {
            out.push((idx, info));
        }
    }
    out
}

/// Detect diagonal split headers (`斜线表头`) inside a `GridTableItem`'s `(0, 0)` corner cell.
///
/// Builds a single [`crate::scene_ir::NormalizedScene`] and queries `scene.entity_rtree` in
/// `O(log N)` (honoring `XCLIP`, `WIPEOUT`, unbounded `MINSERT`, and full 3D `Mat4` projection).
pub fn detect_diagonal_headers_rs(
    doc: &CadDocument,
    ents: &[&EntityType],
    table: &GridTableItem,
    texts: &[TextItem],
    do_rot: bool,
    cos_a: f64,
    sin_a: f64,
) -> Option<DiagonalHeaderInfo> {
    if ents.is_empty() || !table_eligible_for_diagonal_header(table) {
        return None;
    }
    let layout_name = infer_layout_name_from_ents(doc, ents);
    let scene = crate::doc_loader::request_or_build_unrotated_scene(doc, &layout_name).ok()?;
    detect_diagonal_headers_from_scene(&scene, table, texts, do_rot, cos_a, sin_a)
}

/// Batch variant of [`detect_diagonal_headers_rs`] scanning all `GridTableItem`s on a sheet.
///
/// Builds the [`crate::scene_ir::NormalizedScene`] once for all tables instead of re-walking
/// the full entity DAG per table (`O(N + T log N)` instead of `O(T * N)`).
pub fn detect_all_diagonal_headers_rs(
    doc: &CadDocument,
    ents: &[&EntityType],
    tables: &[GridTableItem],
    texts: &[TextItem],
    do_rot: bool,
    cos_a: f64,
    sin_a: f64,
) -> Vec<(usize, DiagonalHeaderInfo)> {
    if tables.is_empty() || ents.is_empty() || !tables.iter().any(table_eligible_for_diagonal_header)
    {
        return Vec::new();
    }
    let layout_name = infer_layout_name_from_ents(doc, ents);
    let Ok(scene) = crate::doc_loader::request_or_build_unrotated_scene(doc, &layout_name) else {
        return Vec::new();
    };
    detect_all_diagonal_headers_from_scene(&scene, tables, texts, do_rot, cos_a, sin_a)
}

/// Core segment-based diagonal header detector (testable without a full `CadDocument`).
pub fn detect_diagonal_header_from_segments(
    table: &GridTableItem,
    cell_bbox: (f64, f64, f64, f64),
    segments: &[((f64, f64), (f64, f64))],
    texts: &[TextItem],
) -> Option<DiagonalHeaderInfo> {
    let (cx0, cy0, cx1, cy1) = cell_bbox;
    let cw = (cx1 - cx0).abs();
    let ch = (cy1 - cy0).abs();
    if cw < 1e-12 || ch < 1e-12 || table.row_count == 0 || table.col_count == 0 {
        return None;
    }

    let pad_x = cw * 0.12;
    let pad_y = ch * 0.12;
    let min_diag_len = 0.30 * cw.min(ch);

    // Collect diagonal segments inside corner cell (0, 0) sloping top-left -> bottom-right.
    let mut diagonals: Vec<((f64, f64), (f64, f64), f64)> = Vec::new();
    for &(p0, p1) in segments {
        if p0.0 < cx0 - pad_x
            || p0.0 > cx1 + pad_x
            || p1.0 < cx0 - pad_x
            || p1.0 > cx1 + pad_x
            || p0.1 < cy0 - pad_y
            || p0.1 > cy1 + pad_y
            || p1.1 < cy0 - pad_y
            || p1.1 > cy1 + pad_y
        {
            continue;
        }
        let (a, b) = if p0.0 <= p1.0 { (p0, p1) } else { (p1, p0) };
        let dx = b.0 - a.0;
        let dy = b.1 - a.1;
        let len = dx.hypot(dy);
        if len < min_diag_len {
            continue;
        }
        // Reject near-horizontal / near-vertical lines and positive-slope strokes.
        if dx <= len * 0.12 || dy.abs() <= len * 0.12 || dy >= 0.0 {
            continue;
        }
        // Must originate near top-left region (within 40% of cell box from (cx0, cy1)).
        if a.0 > cx0 + cw * 0.45 || a.1 < cy1 - ch * 0.45 {
            continue;
        }
        let angle = dy.atan2(dx); // in (-PI/2, 0)
        // Deduplicate nearly identical segments
        let dup = diagonals.iter().any(|&(ea, eb, _)| {
            (ea.0 - a.0).hypot(ea.1 - a.1) < cw * 0.08
                && (eb.0 - b.0).hypot(eb.1 - b.1) < cw * 0.08
        });
        if !dup {
            diagonals.push((a, b, angle));
        }
    }

    if diagonals.is_empty() {
        return None;
    }

    // Sort descending by angle: index 0 = shallower (upper), last = steeper (lower).
    diagonals.sort_by(|x, y| y.2.total_cmp(&x.2));
    if diagonals.len() > 2 {
        if let (Some(&first), Some(&last)) = (diagonals.first(), diagonals.last()) {
            diagonals = vec![first, last];
        }
    }

    let cell_texts: Vec<&TextItem> = texts
        .iter()
        .filter(|t| {
            !t.text.trim().is_empty()
                && t.cx >= cx0 - pad_x * 0.5
                && t.cx <= cx1 + pad_x * 0.5
                && t.cy >= cy0 - pad_y * 0.5
                && t.cy <= cy1 + pad_y * 0.5
        })
        .collect();
    if cell_texts.len() < 2 {
        return None;
    }

    let cross = |seg: ((f64, f64), (f64, f64), f64), px: f64, py: f64| -> f64 {
        let ((ax, ay), (bx, by), _) = seg;
        (bx - ax) * (py - ay) - (by - ay) * (px - ax)
    };

    let join_bucket = |mut bucket: Vec<&TextItem>| -> String {
        bucket.sort_by(|a, b| b.cy.total_cmp(&a.cy).then_with(|| a.cx.total_cmp(&b.cx)));
        bucket
            .into_iter()
            .map(|t| t.text.trim())
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" ")
    };

    if diagonals.len() == 1 {
        let d0 = diagonals[0];
        let mut upper_right = Vec::new();
        let mut lower_left = Vec::new();
        for t in cell_texts {
            if cross(d0, t.cx, t.cy) >= 0.0 {
                upper_right.push(t);
            } else {
                lower_left.push(t);
            }
        }
        let col_axis = join_bucket(upper_right);
        let row_axis = join_bucket(lower_left);
        if col_axis.is_empty() || row_axis.is_empty() {
            return None;
        }
        let formatted = format!("{row_axis}/{col_axis}");
        return Some(DiagonalHeaderInfo {
            r0: 0,
            c0: 0,
            row_axis,
            col_axis,
            mid_axis: None,
            formatted,
        });
    }

    // Two diagonals: 3 regions (col_axis, mid_axis, row_axis)
    let d_upper = diagonals[0];
    let d_lower = diagonals[1];
    let mut upper_right = Vec::new();
    let mut middle = Vec::new();
    let mut lower_left = Vec::new();
    for t in cell_texts {
        if cross(d_upper, t.cx, t.cy) > 0.0 {
            upper_right.push(t);
        } else if cross(d_lower, t.cx, t.cy) >= 0.0 {
            middle.push(t);
        } else {
            lower_left.push(t);
        }
    }
    let col_axis = join_bucket(upper_right);
    let mid_str = join_bucket(middle);
    let row_axis = join_bucket(lower_left);
    if col_axis.is_empty() || row_axis.is_empty() {
        return None;
    }
    let mid_axis = (!mid_str.is_empty()).then_some(mid_str);
    let formatted = match &mid_axis {
        Some(m) => format!("{row_axis}/{m}/{col_axis}"),
        None => format!("{row_axis}/{col_axis}"),
    };
    Some(DiagonalHeaderInfo {
        r0: 0,
        c0: 0,
        row_axis,
        col_axis,
        mid_axis,
        formatted,
    })
}

fn infer_corner_cell_bbox(
    table: &GridTableItem,
    segs: &[((f64, f64), (f64, f64))],
) -> (f64, f64, f64, f64) {
    let [tx0, ty0, tx1, ty1] = table.bbox;
    let tw = (tx1 - tx0).max(1e-12);
    let th = (ty1 - ty0).max(1e-12);
    let min_cw = tw / (table.col_count.max(1) as f64) * 0.25;
    let min_ch = th / (table.row_count.max(1) as f64) * 0.25;
    let edge_tol = tw.min(th) * 0.02;

    // Nearest vertical grid line to the right of tx0 touching the top row
    let mut cx1_cand: Option<f64> = None;
    // Nearest horizontal grid line below ty1 touching the left column
    let mut cy0_cand: Option<f64> = None;

    let seg_eps = cad_kernel::ScaleContext::relative_span_eps(tw.max(th), 1e-12);
    for &(p0, p1) in segs {
        let dx = (p1.0 - p0.0).abs();
        let dy = (p1.1 - p0.1).abs();
        let len = dx.hypot(dy);
        if len < seg_eps {
            continue;
        }
        if dx <= len * 0.02 {
            // Vertical line
            let vx = 0.5 * (p0.0 + p1.0);
            let vy_max = p0.1.max(p1.1);
            let vy_min = p0.1.min(p1.1);
            if vx > tx0 + min_cw && vy_max >= ty1 - edge_tol && vy_min < ty1 - min_ch {
                cx1_cand = Some(match cx1_cand {
                    Some(prev) => prev.min(vx),
                    None => vx,
                });
            }
        } else if dy <= len * 0.02 {
            // Horizontal line
            let hy = 0.5 * (p0.1 + p1.1);
            let hx_min = p0.0.min(p1.0);
            let hx_max = p0.0.max(p1.0);
            if hy < ty1 - min_ch && hx_min <= tx0 + edge_tol && hx_max > tx0 + min_cw {
                cy0_cand = Some(match cy0_cand {
                    Some(prev) => prev.max(hy),
                    None => hy,
                });
            }
        }
    }

    let (rspan, cspan) = table
        .cells
        .iter()
        .find(|c| c.r0 == 0 && c.c0 == 0)
        .map(|c| (c.rowspan.max(1), c.colspan.max(1)))
        .unwrap_or((1, 1));

    let cx1 = cx1_cand.unwrap_or_else(|| tx0 + (cspan as f64) * tw / (table.col_count.max(1) as f64));
    let cy0 = cy0_cand.unwrap_or_else(|| ty1 - (rspan as f64) * th / (table.row_count.max(1) as f64));
    (tx0, cy0.max(ty0), cx1.min(tx1), ty1)
}



// ---------------------------------------------------------------------------
// 2. Multi-Column Wrapped Long-Table Stitcher (跨栏长表)
// ---------------------------------------------------------------------------

/// Unified stitched engineering table merged from multiple wrapped column or page chunks.
#[derive(Serialize, Clone, Debug)]
pub struct StitchedTableItem {
    pub table_title: Option<String>,
    pub part_count: usize,
    pub part_bboxes: Vec<[f64; 4]>,
    pub col_count: usize,
    pub row_count: usize,
    pub grid: Vec<Vec<String>>,
}

struct TableChunk<'a> {
    space: Option<&'a str>,
    table_title: Option<&'a str>,
    bbox: [f64; 4],
    col_count: usize,
    grid: &'a [Vec<String>],
}

/// Stitch adjacent continuation tables sharing an `R00` header within one source layout.
/// Distinct layout names can decode to the same display label, so pass each layout separately.
///
/// Only multi-part groups (`part_count >= 2`) are emitted; repeated `R00` headers are deduplicated.
pub fn stitch_split_tables_rs(
    grid_tables: &[GridTableItem],
    native_tables: &[NativeTableItem],
) -> Vec<StitchedTableItem> {
    let mut chunks: Vec<TableChunk<'_>> = Vec::with_capacity(grid_tables.len() + native_tables.len());
    for gt in grid_tables {
        if gt.grid.len() >= 2 && gt.col_count >= 2 {
            chunks.push(TableChunk {
                space: gt.space.as_deref(),
                table_title: gt.table_title.as_deref(),
                bbox: gt.bbox,
                col_count: gt.col_count,
                grid: &gt.grid,
            });
        }
    }
    for nt in native_tables {
        if nt.grid.len() >= 2 && nt.col_count >= 2 {
            chunks.push(TableChunk {
                space: nt.space.as_deref(),
                table_title: nt.table_title.as_deref(),
                bbox: nt.bbox,
                col_count: nt.col_count,
                grid: &nt.grid,
            });
        }
    }
    if chunks.len() < 2 {
        return Vec::new();
    }

    let n = chunks.len();
    let mut sets = crate::components::UnionFind::new(n);

    for i in 0..n {
        for j in (i + 1)..n {
            if are_sibling_table_chunks(&chunks[i], &chunks[j]) {
                sets.union(i, j);
            }
        }
    }

    let mut out = Vec::new();
    for mut idxs in crate::components::groups(sets) {
        if idxs.len() < 2 {
            continue;
        }
        let mut xmin_min = f64::INFINITY;
        let mut xmin_max = f64::NEG_INFINITY;
        let mut ymax_min = f64::INFINITY;
        let mut ymax_max = f64::NEG_INFINITY;
        for &k in &idxs {
            xmin_min = xmin_min.min(chunks[k].bbox[0]);
            xmin_max = xmin_max.max(chunks[k].bbox[0]);
            ymax_min = ymax_min.min(chunks[k].bbox[3]);
            ymax_max = ymax_max.max(chunks[k].bbox[3]);
        }
        let horizontal_wrap = (xmin_max - xmin_min) >= (ymax_max - ymax_min);
        if horizontal_wrap {
            idxs.sort_by(|&a, &b| {
                chunks[a].bbox[0]
                    .total_cmp(&chunks[b].bbox[0])
                    .then_with(|| chunks[b].bbox[3].total_cmp(&chunks[a].bbox[3]))
            });
        } else {
            idxs.sort_by(|&a, &b| {
                chunks[b].bbox[3]
                    .total_cmp(&chunks[a].bbox[3])
                    .then_with(|| chunks[a].bbox[0].total_cmp(&chunks[b].bbox[0]))
            });
        }

        let max_cols = idxs.iter().map(|&k| chunks[k].col_count).max().unwrap_or(0);
        let mut merged_grid: Vec<Vec<String>> = Vec::new();
        let mut part_bboxes = Vec::with_capacity(idxs.len());
        let mut table_title: Option<String> = None;

        for (pos, &k) in idxs.iter().enumerate() {
            let ch = &chunks[k];
            part_bboxes.push(ch.bbox);
            if table_title.is_none() {
                table_title = ch.table_title.map(|s| s.to_string()).or_else(|| {
                    ch.grid.first().and_then(|r| extract_spanning_title(r))
                });
            }
            let start_row = if pos == 0 { 0 } else { chunk_header_depth(ch) };
            for row in ch.grid.iter().skip(start_row) {
                let mut padded = row.clone();
                if padded.len() < max_cols {
                    padded.resize(max_cols, String::new());
                }
                merged_grid.push(padded);
            }
        }

        out.push(StitchedTableItem {
            table_title,
            part_count: idxs.len(),
            part_bboxes,
            col_count: max_cols,
            row_count: merged_grid.len(),
            grid: merged_grid,
        });
    }

    sort_stitched_tables(&mut out);
    out
}

/// Preserve the report's spatial order after collecting each layout independently.
pub(crate) fn sort_stitched_tables(tables: &mut [StitchedTableItem]) {
    tables.sort_by(|a, b| {
        b.part_bboxes[0][3]
            .total_cmp(&a.part_bboxes[0][3])
            .then_with(|| a.part_bboxes[0][0].total_cmp(&b.part_bboxes[0][0]))
    });
}

fn extract_spanning_title(row: &[String]) -> Option<String> {
    let mut non_empty = row.iter().map(|s| s.trim()).filter(|s| !s.is_empty());
    let first = non_empty.next()?;
    if non_empty.next().is_some() {
        return None;
    }
    Some(first.to_string())
}

fn chunk_header_depth(ch: &TableChunk<'_>) -> usize {
    if ch.grid.len() >= 3 && extract_spanning_title(&ch.grid[0]).is_some() {
        2
    } else {
        1
    }
}

fn normalize_stitch_table_title(raw: &str) -> String {
    let mut s = raw.trim().to_ascii_uppercase();
    for suf in [
        "(CONT.)",
        "(CONT)",
        "(CONTINUED)",
        "CONT.",
        "CONTINUED",
        "（续）",
        "(续)",
        "（续表）",
        "(续表)",
        "续表",
        "续",
    ] {
        if let Some(stripped) = s.strip_suffix(suf) {
            s = stripped.trim().to_string();
        }
    }
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn are_sibling_table_chunks(a: &TableChunk<'_>, b: &TableChunk<'_>) -> bool {
    // A paper layout can contain its own tables and several projected viewport copies.
    if a.space != b.space {
        return false;
    }
    let col_diff = (a.col_count as isize - b.col_count as isize).abs();
    if col_diff > 1 {
        return false;
    }
    // Reject distinct non-empty table titles (e.g. "SCHEDULE A" vs "SCHEDULE B", #4.13).
    let ta = a
        .table_title
        .map(normalize_stitch_table_title)
        .filter(|s| !s.is_empty());
    let tb = b
        .table_title
        .map(normalize_stitch_table_title)
        .filter(|s| !s.is_empty());
    if let (Some(ta), Some(tb)) = (ta.as_deref(), tb.as_deref()) {
        if ta != tb {
            return false;
        }
    }
    let idx_a = chunk_header_depth(a) - 1;
    let idx_b = chunk_header_depth(b) - 1;
    let Some(hdr_a) = a.grid.get(idx_a) else {
        return false;
    };
    let Some(hdr_b) = b.grid.get(idx_b) else {
        return false;
    };
    if header_jaccard_similarity(hdr_a, hdr_b) < 0.75 || header_label_changes_column(hdr_a, hdr_b) {
        return false;
    }

    let [ax0, ay0, ax1, ay1] = a.bbox;
    let [bx0, by0, bx1, by1] = b.bbox;
    let raw_aw = (ax1 - ax0).abs();
    let raw_ah = (ay1 - ay0).abs();
    let raw_bw = (bx1 - bx0).abs();
    let raw_bh = (by1 - by0).abs();
    let pair_span = raw_aw.max(raw_ah).max(raw_bw).max(raw_bh);
    let dim_eps = cad_kernel::ScaleContext::relative_span_eps(pair_span, 1e-9);
    let aw = raw_aw.max(dim_eps);
    let ah = raw_ah.max(dim_eps);
    let bw = raw_bw.max(dim_eps);
    let bh = raw_bh.max(dim_eps);
    let max_w = aw.max(bw);
    let max_h = ah.max(bh);

    // Horizontal side-by-side: aligned top ymax within 15% of table height, disjoint X intervals,
    // and bounded horizontal separation (<= 1.5x table width, #4.13).
    let h_aligned = (ay1 - by1).abs() <= 0.15 * max_h;
    let x_disjoint = ax1 <= bx0 + 0.05 * max_w || bx1 <= ax0 + 0.05 * max_w;
    let x_gap = (bx0 - ax1).max(ax0 - bx1).max(0.0);
    if h_aligned && x_disjoint && x_gap <= max_w * 1.5 {
        return true;
    }

    // Vertical stacked: aligned left/right edges within 15% of width, disjoint Y intervals,
    // and bounded vertical separation (<= 1.5x table height, #4.13).
    let v_aligned = (ax0 - bx0).abs() <= 0.15 * max_w && (ax1 - bx1).abs() <= 0.15 * max_w;
    let y_disjoint = ay0 >= by1 - 0.05 * max_h || by0 >= ay1 - 0.05 * max_h;
    let y_gap = (ay0 - by1).max(by0 - ay1).max(0.0);
    v_aligned && y_disjoint && y_gap <= max_h * 1.5
}

fn normalize_header_cell(cell: &str) -> String {
    cell.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase()
}

/// Words of a normalized header label, without punctuation.
fn header_words(label: &str) -> impl Iterator<Item = &str> {
    label
        .split(|c: char| !c.is_alphanumeric() && !is_cjk(c))
        .filter(|word| !word.is_empty())
}

/// Whether a label shared by both header rows sits in different columns, as in
/// `ID | Qty | Length` next to `ID | Length | Qty`. Stitching keeps one header and appends
/// rows by position, so such tables must stay separate.
fn header_label_changes_column(r1: &[String], r2: &[String]) -> bool {
    // Opposite a blank or missing cell, a label has moved only if `to` has it in a column where
    // `from` does not; a merged header may leave its second cell empty.
    let moved = |from: &[String], to: &[String]| {
        from.iter().enumerate().any(|(i, label)| {
            let other = to.get(i).map_or("", String::as_str);
            !label.is_empty()
                && label != other
                && to.iter().enumerate().any(|(j, candidate)| {
                    candidate == label && (!other.is_empty() || from.get(j) != Some(label))
                })
        })
    };
    let differ = |label: fn(&str) -> String| {
        let [c1, c2] = [r1, r2].map(|row| row.iter().map(|c| label(c)).collect::<Vec<_>>());
        moved(&c1, &c2) || moved(&c2, &c1)
    };
    // Whole labels tell `L+` from `L-`; words match `Qty.` with `Qty`.
    differ(normalize_header_cell)
        || differ(|cell: &str| {
            header_words(&normalize_header_cell(cell)).collect::<Vec<_>>().join(" ")
        })
}

fn header_jaccard_similarity(r1: &[String], r2: &[String]) -> f64 {
    let tokenize = |row: &[String]| -> HashSet<String> {
        let mut set = HashSet::new();
        for cell in row {
            let norm = normalize_header_cell(cell);
            if norm.is_empty() {
                continue;
            }
            set.insert(norm.clone());
            set.extend(header_words(&norm).map(str::to_string));
        }
        set
    };
    let s1 = tokenize(r1);
    let s2 = tokenize(r2);
    if s1.len() < 2 || s2.len() < 2 {
        return 0.0;
    }
    let inter = s1.intersection(&s2).count() as f64;
    let union = s1.union(&s2).count() as f64;
    if union <= 0.0 {
        0.0
    } else {
        inter / union
    }
}

fn is_cjk(c: char) -> bool {
    matches!(c as u32, 0x4E00..=0x9FFF | 0x3400..=0x4DBF)
}

// ---------------------------------------------------------------------------
// 3. Embedded OLE2FRAME Excel Table Extractor (OLE 表格解析)
// ---------------------------------------------------------------------------

/// Table extracted from an embedded `OLE2FRAME` CAD entity (or fallback metadata if preview-only).
#[derive(Serialize, Clone, Debug)]
pub struct OleTableItem {
    pub source: &'static str,
    pub layer: String,
    pub source_application: String,
    pub bbox: [f64; 4],
    pub extracted: bool,
    pub kind: String,
    pub sheet_name: Option<String>,
    pub row_count: usize,
    pub col_count: usize,
    pub grid: Vec<Vec<String>>,
    #[serde(default)]
    pub merges: Vec<[usize; 4]>,
    pub rows: Vec<String>,
    #[serde(default)]
    pub truncated: bool,
}

#[derive(Debug, Clone)]
pub(crate) struct OleVectorCmds {
    pub src_bbox: [f64; 4],
    pub polylines: Vec<(Vec<[f64; 2]>, bool, [u8; 3])>,
    pub texts: Vec<(String, [f64; 2], f64, [u8; 3])>,
}

pub(crate) enum OleVisualPayload {
    Raster(DecodedRasterImage),
    Vector(OleVectorCmds),
}

pub(crate) fn fix_mojibake_cjk_latin1_with_ctx(
    s: &str,
    decode_ctx: &crate::decode_ctx::DocDecodeCtx,
) -> String {
    decode_ctx.decode_latin1_mojibake(s)
}

#[cfg(test)]
pub(crate) fn fix_mojibake_cjk_latin1(s: &str) -> String {
    fix_mojibake_cjk_latin1_with_ctx(s, &crate::decode_ctx::DocDecodeCtx::default_western())
}

struct ExtractedSheet {
    kind: String,
    sheet_name: Option<String>,
    grid: Vec<Vec<String>>,
    merges: Vec<[usize; 4]>,
    truncated: bool,
}

/// Extract embedded Excel (`.xlsx` OOXML or OLE2 CFB `Package` / BIFF8 `.xls`) tables from every
/// `EntityType::Ole2Frame` in the `"auto"` active layout.
pub fn extract_ole_tables_rs(doc: &CadDocument) -> Vec<OleTableItem> {
    if !doc.entities().any(|e| matches!(e, EntityType::Ole2Frame(_))) {
        return Vec::new();
    }
    let Ok(scene) =
        crate::scene_ir::build_normalized_scene_with_opts(doc, None, "auto", false, &[])
    else {
        return Vec::new();
    };
    extract_ole_tables_from_scene(doc, &scene)
}

/// Extract embedded Excel tables from every visible `EntityType::Ole2Frame` indexed on
/// [`crate::scene_ir::NormalizedScene::ole_frames`] (honoring layer visibility, viewport clipping,
/// `XCLIP`, unbounded `MINSERT`, and full 3D `Mat4` placement with zero legacy DAG walking).
pub fn extract_ole_tables_from_scene(
    doc: &CadDocument,
    scene: &crate::scene_ir::NormalizedScene,
) -> Vec<OleTableItem> {
    if scene.ole_frames.is_empty() {
        return Vec::new();
    }
    crate::ensure_domain_hooks_registered();
    let decode_ctx = crate::decode_ctx::DocDecodeCtx::from_doc(doc, None);
    let r2 = |v: f64| (v * 100.0).round() / 100.0;
    let mut out = Vec::new();

    for ole_ref in &scene.ole_frames {
        let bbox = [
            r2(ole_ref.bbox[0]),
            r2(ole_ref.bbox[1]),
            r2(ole_ref.bbox[2]),
            r2(ole_ref.bbox[3]),
        ];
        let layer = ole_ref.layer.clone();

        let ole_opt = (ole_ref.source_document_id == 0)
            .then(|| doc.get_entity(Handle::new(ole_ref.handle)))
            .flatten()
            .and_then(|e| match e {
                EntityType::Ole2Frame(ole) => Some(ole.as_ref()),
                _ => None,
            });
        let Some(ole) = ole_opt else {
            let src_app = fix_mojibake_cjk_latin1_with_ctx(
                ole_ref.source_application.as_deref().unwrap_or(""),
                &decode_ctx,
            );
            out.push(unreadable_ole_item(layer, src_app, bbox));
            continue;
        };

        let raw_payload = ole.encoded_payload();
        let app_raw = if ole.source_application.trim().is_empty() {
            acadrust::entities::ole_user_type(&raw_payload).unwrap_or_default()
        } else {
            ole.source_application.clone()
        };
        let src_app = fix_mojibake_cjk_latin1_with_ctx(&app_raw, &decode_ctx);

        if ole.ole_object_type == OleObjectType::Link {
            out.push(unreadable_ole_item(layer, src_app, bbox));
            continue;
        }

        let payload = unwrap_ole_frame_payload(&raw_payload);
        let sheets = extract_spreadsheets_with_merges_from_bytes_with_ctx(payload, &decode_ctx);
        if sheets.is_empty() {
            match extract_ole_visual_fallback(ole) {
                Some(OleVisualPayload::Raster(_)) => {
                    out.push(OleTableItem {
                        source: "ole2frame",
                        layer,
                        source_application: src_app,
                        bbox,
                        extracted: true,
                        kind: "ole_bitmap".to_string(),
                        sheet_name: None,
                        row_count: 0,
                        col_count: 0,
                        grid: Vec::new(),
                        merges: Vec::new(),
                        rows: Vec::new(),
                        truncated: false,
                    });
                }
                Some(OleVisualPayload::Vector(v)) => {
                    let rows: Vec<String> = v.texts.iter().map(|t| t.0.clone()).take(200).collect();
                    out.push(OleTableItem {
                        source: "ole2frame",
                        layer,
                        source_application: src_app,
                        bbox,
                        extracted: true,
                        kind: "ole_metafile".to_string(),
                        sheet_name: None,
                        row_count: 0,
                        col_count: 0,
                        grid: Vec::new(),
                        merges: Vec::new(),
                        rows,
                        truncated: v.texts.len() > 200,
                    });
                }
                None => out.push(unreadable_ole_item(layer, src_app, bbox)),
            }
        } else {
            for sh in sheets {
                let col_count = sh.grid.iter().map(|r| r.len()).max().unwrap_or(0);
                let row_count = sh.grid.len();
                let rows = grid_to_row_strings(&sh.grid);
                out.push(OleTableItem {
                    source: "ole2frame",
                    layer: layer.clone(),
                    source_application: src_app.clone(),
                    bbox,
                    extracted: true,
                    kind: sh.kind,
                    sheet_name: sh.sheet_name,
                    row_count,
                    col_count,
                    grid: sh.grid,
                    merges: sh.merges,
                    rows,
                    truncated: sh.truncated,
                });
            }
        }
    }
    out
}

/// Extract embedded Excel tables from every visible `EntityType::Ole2Frame` in `layout`
/// via [`crate::scene_ir::NormalizedScene::ole_frames`].
pub fn extract_ole_tables_for_layout_rs(
    doc: &CadDocument,
    layout: &str,
    _layer_states: &HashMap<String, LayerState>,
) -> Vec<OleTableItem> {
    if !doc.entities().any(|e| matches!(e, EntityType::Ole2Frame(_))) {
        return Vec::new();
    }
    let scene = crate::scene_ir::build_normalized_scene_with_opts(doc, None, layout, false, &[])
        .or_else(|_| {
            if layout.eq_ignore_ascii_case("auto") {
                Err(String::new())
            } else {
                crate::scene_ir::build_normalized_scene_with_opts(doc, None, "auto", false, &[])
            }
        });
    match scene {
        Ok(scene) => extract_ole_tables_from_scene(doc, &scene),
        Err(_) => Vec::new(),
    }
}

fn unreadable_ole_item(layer: String, source_application: String, bbox: [f64; 4]) -> OleTableItem {
    OleTableItem {
        source: "ole2frame",
        layer,
        source_application,
        bbox,
        extracted: false,
        kind: "metafile_or_linked".to_string(),
        sheet_name: None,
        row_count: 0,
        col_count: 0,
        grid: Vec::new(),
        merges: Vec::new(),
        rows: Vec::new(),
        truncated: false,
    }
}

fn unwrap_ole_frame_payload(raw: &[u8]) -> &[u8] {
    if raw.len() > 128 {
        let kind = u16::from_le_bytes([raw[0], raw[1]]);
        if matches!(kind, 0x5580 | 0x5581) {
            return &raw[128..];
        }
    }
    raw
}

fn grid_to_row_strings(grid: &[Vec<String>]) -> Vec<String> {
    grid.iter()
        .map(|r| {
            r.join("  |  ")
                .trim_end_matches(|c| c == ' ' || c == '|')
                .to_string()
        })
        .filter(|s| !s.trim().is_empty())
        .collect()
}

/// Extract the first non-empty spreadsheet `(kind, sheet_name, grid)` from raw `.xlsx` ZIP or OLE2 CFB bytes.
pub fn extract_spreadsheet_from_bytes(
    data: &[u8],
) -> Option<(String, Option<String>, Vec<Vec<String>>)> {
    extract_spreadsheets_from_bytes(data)
        .into_iter()
        .next()
        .map(|(kind, sheet_name, grid, _)| (kind, sheet_name, grid))
}

/// Extract compact content summary + 64-bit XXH3 fingerprint from an `Ole2Frame`
/// so revision `diff` detects internal Excel/bitmap payload changes even when bbox stays unchanged.
pub(crate) fn ole_content_summary_and_hash_with_ctx(
    ole: &acadrust::entities::Ole2Frame,
    decode_ctx: &crate::decode_ctx::DocDecodeCtx,
) -> (String, u64) {
    let mut hasher = xxhash_rust::xxh3::Xxh3::new();
    let raw_payload = ole.encoded_payload();
    let app_raw = if ole.source_application.trim().is_empty() {
        acadrust::entities::ole_user_type(&raw_payload).unwrap_or_default()
    } else {
        ole.source_application.clone()
    };
    let src_app = fix_mojibake_cjk_latin1_with_ctx(&app_raw, decode_ctx);
    hasher.update(src_app.as_bytes());
    hasher.update(&[ole.ole_object_type as u8]);
    hasher.update(&raw_payload);
    if let Some((grid, _merges)) = extract_primary_ole_grid_with_merges_with_ctx(ole, decode_ctx) {
        let mut cells: Vec<String> = Vec::new();
        for row in &grid {
            for c in row {
                let t = c.trim();
                hasher.update(t.as_bytes());
                hasher.update(b"\x1f");
                if !t.is_empty() && cells.len() < 12 {
                    cells.push(t.to_string());
                }
            }
            hasher.update(b"\n");
        }
        let summary = if cells.is_empty() {
            format!("OLE:{src_app}")
        } else {
            format!("OLE:{src_app}:{}", cells.join("|"))
        };
        (summary, hasher.digest())
    } else {
        (format!("OLE:{src_app}:{}B", raw_payload.len()), hasher.digest())
    }
}

/// Extract the primary (active/visible) compacted & number-formatted grid from a single `Ole2Frame`
/// for deterministic visual rendering fallback inside `RichSceneIR`.
pub(crate) fn extract_primary_ole_grid_with_merges_with_ctx(
    ole: &acadrust::entities::Ole2Frame,
    decode_ctx: &crate::decode_ctx::DocDecodeCtx,
) -> Option<(Vec<Vec<String>>, Vec<[usize; 4]>)> {
    if ole.ole_object_type == OleObjectType::Link {
        return None;
    }
    let raw_payload = ole.encoded_payload();
    let payload = unwrap_ole_frame_payload(&raw_payload);
    extract_spreadsheets_with_merges_from_bytes_with_ctx(payload, decode_ctx)
        .into_iter()
        .find(|s| !s.grid.is_empty() && s.grid.iter().any(|r| r.iter().any(|c| !c.trim().is_empty())))
        .map(|s| (s.grid, s.merges))
}

fn extract_spreadsheets_with_merges_from_bytes_with_ctx(
    data: &[u8],
    decode_ctx: &crate::decode_ctx::DocDecodeCtx,
) -> Vec<ExtractedSheet> {
    if data.starts_with(&ZIP_LOCAL_SIG) {
        let mut sheets = parse_xlsx_sheets_with_merges(data);
        if sheets.is_empty() {
            for (name, grid) in parse_docx_zip(data) {
                sheets.push(ExtractedSheet {
                    kind: "docx".to_string(),
                    sheet_name: Some(name),
                    grid,
                    merges: Vec::new(),
                    truncated: false,
                });
            }
        }
        return sheets;
    }
    if data.starts_with(&CFB_MAGIC) {
        return parse_cfb_excel_sheets_with_merges_with_ctx(data, decode_ctx);
    }
    Vec::new()
}

/// Extract ALL non-empty spreadsheets `(kind, sheet_name, grid, truncated)` from raw `.xlsx` ZIP or OLE2 CFB bytes.
pub fn extract_spreadsheets_from_bytes(
    data: &[u8],
) -> Vec<(String, Option<String>, Vec<Vec<String>>, bool)> {
    let default_ctx = crate::decode_ctx::DocDecodeCtx::from_code_page("ANSI_936");
    extract_spreadsheets_with_merges_from_bytes_with_ctx(data, &default_ctx)
        .into_iter()
        .map(|s| (s.kind, s.sheet_name, s.grid, s.truncated))
        .collect()
}

// ---------------------------------------------------------------------------
// Case 1: Standards-compliant .xlsx / .xlsb OOXML Reader powered by `calamine` + `zip`
// ---------------------------------------------------------------------------

/// Parse the first non-empty worksheet in an in-memory `.xlsx` ZIP payload into `(sheet_name, grid)`.
pub fn parse_xlsx_bytes(zip_bytes: &[u8]) -> Option<(Option<String>, Vec<Vec<String>>)> {
    parse_xlsx_sheets_with_merges(zip_bytes)
        .into_iter()
        .next()
        .map(|s| (s.sheet_name, s.grid))
}

fn format_excel_datetime(dt: &calamine::ExcelDateTime) -> String {
    if dt.as_f64().is_finite() && dt.as_f64() >= 0.0 {
        let (y, m, d, hh, mm, ss, ms) = dt.to_ymd_hms_milli();
        if hh == 0 && mm == 0 && ss == 0 && ms == 0 {
            return format!("{y:04}-{m:02}-{d:02}");
        }
        if ms == 0 {
            return format!("{y:04}-{m:02}-{d:02} {hh:02}:{mm:02}:{ss:02}");
        }
        return format!("{y:04}-{m:02}-{d:02} {hh:02}:{mm:02}:{ss:02}.{ms:03}");
    }
    format!("{dt}")
}

fn format_calamine_dataref(val: &DataRef<'_>) -> String {
    match val {
        DataRef::Empty => String::new(),
        DataRef::Int(i) => i.to_string(),
        DataRef::Float(f) => format_excel_num(*f),
        DataRef::String(s) => s.trim().to_string(),
        DataRef::SharedString(s) => s.trim().to_string(),
        DataRef::Bool(b) => if *b { "TRUE" } else { "FALSE" }.to_string(),
        DataRef::DateTime(dt) => format_excel_datetime(dt),
        DataRef::DateTimeIso(s) | DataRef::DurationIso(s) => s.trim().to_string(),
        DataRef::Error(e) => e.to_string(),
    }
}

fn format_calamine_data(
    val: &Data,
    decode_ctx: &crate::decode_ctx::DocDecodeCtx,
) -> String {
    match val {
        Data::Empty => String::new(),
        Data::Int(i) => i.to_string(),
        Data::Float(f) => format_excel_num(*f),
        Data::String(s) => fix_mojibake_cjk_latin1_with_ctx(s.trim(), decode_ctx),
        Data::Bool(b) => if *b { "TRUE" } else { "FALSE" }.to_string(),
        Data::DateTime(dt) => format_excel_datetime(dt),
        Data::DateTimeIso(s) | Data::DurationIso(s) => s.trim().to_string(),
        Data::Error(e) => e.to_string(),
    }
}

fn dims_to_merges(dims: &[Dimensions]) -> Vec<[usize; 4]> {
    dims.iter()
        .map(|d| [d.start.0 as usize, d.start.1 as usize, d.end.0 as usize, d.end.1 as usize])
        .collect()
}

/// Inspect a ZIP archive for decompression-bomb safety and extract optional `activeTab` from `xl/workbook.xml`.
struct ZipPreflight {
    has_root_rels: bool,
    has_workbook_xml: bool,
    has_workbook_bin: bool,
    has_workbook_rels: bool,
    worksheet_paths: Vec<String>,
    active_tab: usize,
}

fn read_zip_entry_capped<R: Read + std::io::Seek>(
    archive: &mut ZipArchive<R>,
    index: usize,
    cap: usize,
) -> Option<Vec<u8>> {
    let f = archive.by_index(index).ok()?;
    if f.size() as usize > cap {
        return None;
    }
    let mut buf = Vec::new();
    f.take((cap as u64).saturating_add(1)).read_to_end(&mut buf).ok()?;
    if buf.len() > cap {
        return None;
    }
    Some(buf)
}

fn parse_active_tab_from_workbook_xml(xml_bytes: &[u8]) -> usize {
    let mut reader = XmlReader::from_reader(xml_bytes);
    reader.config_mut().trim_text(true);
    let mut buf = Vec::new();
    loop {
        buf.clear();
        match reader.read_event_into(&mut buf) {
            Ok(XmlEvent::Start(ref e)) | Ok(XmlEvent::Empty(ref e))
                if e.local_name().as_ref().eq_ignore_ascii_case("workbookView") =>
            {
                for attr in e.attributes().flatten() {
                    if attr.key.local_name().as_ref().eq_ignore_ascii_case("activeTab") {
                        if let Ok(tab) = attr.value.trim().parse::<usize>() {
                            return tab;
                        }
                    }
                }
            }
            Ok(XmlEvent::Eof) | Err(_) => break,
            _ => {}
        }
    }
    0
}

fn preflight_ooxml_zip(zip_bytes: &[u8]) -> Option<ZipPreflight> {
    if zip_bytes.len() < 22 || zip_bytes.len() > crate::DEFAULT_MAX_OLE_BYTES {
        return None;
    }
    let mut archive = ZipArchive::new(Cursor::new(zip_bytes)).ok()?;
    let mut total_uncomp: u64 = 0;
    let mut has_root_rels = false;
    let mut has_workbook_xml = false;
    let mut has_workbook_bin = false;
    let mut has_workbook_rels = false;
    let mut workbook_idx: Option<usize> = None;
    let mut worksheet_paths: Vec<String> = Vec::new();

    for i in 0..archive.len() {
        let (sz, raw_name) = {
            let f = archive.by_index_raw(i).ok()?;
            let sz = f.size();
            let nm = f.name().ok().map(|s| s.to_string());
            (sz, nm)
        };
        if sz as usize > MAX_ZIP_UNCOMPRESSED {
            return None;
        }
        // Verify actual inflated byte count (do not trust spoofable Central Directory `f.size()`).
        {
            let mut f = archive.by_index(i).ok()?;
            let rem = (MAX_ZIP_UNCOMPRESSED as u64).saturating_sub(total_uncomp);
            let mut limited = (&mut f).take(rem.saturating_add(1));
            let actual = std::io::copy(&mut limited, &mut std::io::sink()).ok()?;
            if actual > rem {
                return None;
            }
            total_uncomp = total_uncomp.saturating_add(actual);
        }
        let Some(raw_name) = raw_name else {
            continue;
        };
        let name = raw_name.replace('\\', "/");
        let lower = name.to_ascii_lowercase();
        if lower == "_rels/.rels" {
            has_root_rels = true;
        } else if lower == "xl/workbook.xml" {
            has_workbook_xml = true;
            workbook_idx = Some(i);
        } else if lower == "xl/workbook.bin" {
            has_workbook_bin = true;
        } else if lower == "xl/_rels/workbook.xml.rels" {
            has_workbook_rels = true;
        } else if lower.starts_with("xl/worksheets/sheet") && lower.ends_with(".xml") {
            worksheet_paths.push(name);
        }
    }

    let active_tab = workbook_idx
        .and_then(|idx| read_zip_entry_capped(&mut archive, idx, 4 * 1024 * 1024))
        .map(|b| parse_active_tab_from_workbook_xml(&b))
        .unwrap_or(0);

    worksheet_paths.sort_by(|a, b| a.len().cmp(&b.len()).then_with(|| a.cmp(b)));

    Some(ZipPreflight {
        has_root_rels,
        has_workbook_xml,
        has_workbook_bin,
        has_workbook_rels,
        worksheet_paths,
        active_tab,
    })
}

/// Normalize minimal/stripped OOXML packages (e.g., OLE payloads omitting `_rels/.rels` or
/// `xl/workbook.xml`) by injecting ONLY the missing standard OPC manifest entries so `calamine`
/// can parse them via its full standards-compliant `workbook.xml.rels` resolver.
/// Never modifies an existing `xl/workbook.xml` or `xl/_rels/workbook.xml.rels`.
fn normalize_minimal_ooxml_zip(zip_bytes: &[u8], pf: &ZipPreflight) -> Option<Vec<u8>> {
    let mut src = ZipArchive::new(Cursor::new(zip_bytes)).ok()?;
    let mut out_buf = Cursor::new(Vec::with_capacity(zip_bytes.len() + 1024));
    let mut dst = ZipWriter::new(&mut out_buf);
    let opts = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);

    for i in 0..src.len() {
        let f = src.by_index(i).ok()?;
        if f.is_dir() {
            continue;
        }
        let name = f.name().ok()?.into_owned();
        drop(f);
        let bytes = read_zip_entry_capped(&mut src, i, MAX_ZIP_UNCOMPRESSED)?;
        dst.start_file(name, opts).ok()?;
        dst.write_all(&bytes).ok()?;
    }

    if !pf.has_root_rels {
        let root_rels = br#"<?xml version="1.0" encoding="UTF-8"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/>
</Relationships>"#;
        dst.start_file("_rels/.rels", opts).ok()?;
        dst.write_all(root_rels).ok()?;
    }

    if !pf.has_workbook_xml && !pf.worksheet_paths.is_empty() {
        let mut wb = String::from(
            r#"<?xml version="1.0" encoding="UTF-8"?><workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets>"#,
        );
        let mut rels = String::from(
            r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">"#,
        );
        for (idx, path) in pf.worksheet_paths.iter().enumerate() {
            let rid = format!("rId{}", idx + 1);
            let stem = path
                .rsplit('/')
                .next()
                .and_then(|s| s.strip_suffix(".xml"))
                .unwrap_or("Sheet");
            let target = path.strip_prefix("xl/").unwrap_or(path.as_str());
            let stem_esc = quick_xml::escape::escape(stem);
            let target_esc = quick_xml::escape::escape(target);
            wb.push_str(&format!(
                r#"<sheet name="{stem_esc}" sheetId="{}" r:id="{rid}"/>"#,
                idx + 1
            ));
            rels.push_str(&format!(
                r#"<Relationship Id="{rid}" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="{target_esc}"/>"#
            ));
        }
        wb.push_str("</sheets></workbook>");
        rels.push_str("</Relationships>");
        dst.start_file("xl/workbook.xml", opts).ok()?;
        dst.write_all(wb.as_bytes()).ok()?;
        if !pf.has_workbook_rels {
            dst.start_file("xl/_rels/workbook.xml.rels", opts).ok()?;
            dst.write_all(rels.as_bytes()).ok()?;
        }
    }

    dst.finish().ok()?;
    Some(out_buf.into_inner())
}

#[derive(Default)]
struct WorksheetCells {
    values: Vec<(usize, usize, String)>,
    truncated: bool,
}

fn scan_worksheet<'a, E>(
    mut next: impl FnMut() -> Result<Option<calamine::Cell<DataRef<'a>>>, E>,
) -> WorksheetCells {
    let mut cells = WorksheetCells::default();
    let mut scanned = 0;
    while let Ok(Some(cell)) = next() {
        scanned += 1;
        let (row, col) = cell.get_position();
        let (row, col) = (row as usize, col as usize);
        if scanned > MAX_CALAMINE_CELLS_SCANNED || row >= MAX_XLSX_ROWS {
            cells.truncated = true;
            break;
        }
        if col >= MAX_XLSX_COLS {
            cells.truncated = true;
            continue;
        }
        let text = format_calamine_dataref(cell.get_value());
        if !text.is_empty() {
            cells.values.push((row, col, text));
        }
    }
    cells
}

fn read_ooxml_sheets(
    sheets: Vec<calamine::Sheet>,
    active_tab: Option<usize>,
    mut read: impl FnMut(&str) -> Option<WorksheetCellsAndMerges>,
) -> Vec<ExtractedSheet> {
    let mut parsed = Vec::new();
    for (idx, sheet) in sheets.into_iter().enumerate() {
        let Some((cells, raw_merges)) = read(&sheet.name) else {
            continue;
        };
        let (grid, merges, grid_trunc) = build_bounded_grid_with_merges(cells.values, &raw_merges);
        if grid.is_empty() {
            continue;
        }
        let hidden = sheet.visible != SheetVisible::Visible;
        let active = active_tab == Some(idx) && !hidden;
        let result = ExtractedSheet {
            kind: "xlsx".to_string(),
            sheet_name: Some(sheet.name),
            grid,
            merges,
            truncated: cells.truncated || grid_trunc,
        };
        parsed.push(((!active, hidden, idx), result));
    }
    parsed.sort_by_key(|(order, _)| *order);
    parsed.into_iter().map(|(_, sheet)| sheet).collect()
}

type WorksheetCellsAndMerges = (WorksheetCells, Vec<[usize; 4]>);

fn parse_xlsx_workbook_with_calamine(
    zip_bytes: &[u8],
    active_tab: usize,
) -> Option<Vec<ExtractedSheet>> {
    let mut wb: Xlsx<_> = Xlsx::new(Cursor::new(zip_bytes)).ok()?;
    let sheets = wb.sheets_metadata().to_vec();
    Some(read_ooxml_sheets(sheets, Some(active_tab), |name| {
        let cells = {
            let mut reader = wb.worksheet_cells_reader(name).ok()?;
            scan_worksheet(|| reader.next_cell())
        };
        if cells.values.is_empty() {
            return None;
        }
        let merges = wb.merge_cells_by_sheet_name(name).map(|d| dims_to_merges(&d));
        Some((cells, merges.unwrap_or_default()))
    }))
}

fn parse_xlsb_workbook_with_calamine(zip_bytes: &[u8]) -> Option<Vec<ExtractedSheet>> {
    let mut wb: Xlsb<_> = Xlsb::new(Cursor::new(zip_bytes)).ok()?;
    let sheets = wb.sheets_metadata().to_vec();
    Some(read_ooxml_sheets(sheets, None, |name| {
        let cells = {
            let mut reader = wb.worksheet_cells_reader(name).ok()?;
            scan_worksheet(|| reader.next_cell())
        };
        if cells.values.is_empty() {
            return None;
        }
        let merges = wb.merge_cells_by_sheet_name(name).map(|d| dims_to_merges(&d));
        Some((cells, merges.unwrap_or_default()))
    }))
}

/// Workaround for `calamine #862/#865`: strip XML namespace prefixes (e.g. `<ns0:Relationship>`)
/// from `xl/_rels/workbook.bin.rels` if `calamine::Xlsb::new` failed to open a valid `.xlsb` package.
fn strip_xlsb_rels_namespace_prefix(zip_bytes: &[u8]) -> Option<Vec<u8>> {
    let mut src = ZipArchive::new(Cursor::new(zip_bytes)).ok()?;
    let mut rels_idx: Option<usize> = None;
    for i in 0..src.len() {
        if let Ok(f) = src.by_index_raw(i) {
            if let Ok(nm) = f.name() {
                if nm.replace('\\', "/").eq_ignore_ascii_case("xl/_rels/workbook.bin.rels") {
                    rels_idx = Some(i);
                    break;
                }
            }
        }
    }
    let idx = rels_idx?;
    let raw_rels = read_zip_entry_capped(&mut src, idx, 4 * 1024 * 1024)?;
    let rels_str = std::str::from_utf8(&raw_rels).ok()?;
    if !rels_str.contains(":Relationship") {
        return None;
    }
    // Re-serialize only `xl/_rels/workbook.bin.rels` with unprefixed `<Relationships><Relationship .../></Relationships>`.
    let mut reader = XmlReader::from_str(rels_str);
    let mut rewritten = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?><Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">",
    );
    let mut buf = Vec::new();
    let mut count = 0usize;
    loop {
        buf.clear();
        match reader.read_event_into(&mut buf) {
            Ok(XmlEvent::Start(ref e)) | Ok(XmlEvent::Empty(ref e))
                if e.local_name().as_ref().eq_ignore_ascii_case("Relationship") =>
            {
                rewritten.push_str("<Relationship");
                for attr in e.attributes().flatten() {
                    let local = attr.key.local_name();
                    let k: &str = local.as_ref();
                    let v: &str = attr.value.as_ref();
                    rewritten.push(' ');
                    rewritten.push_str(k);
                    rewritten.push_str("=\"");
                    rewritten.push_str(v);
                    rewritten.push('"');
                }
                rewritten.push_str("/>");
                count += 1;
            }
            Ok(XmlEvent::Eof) | Err(_) => break,
            _ => {}
        }
    }
    if count == 0 {
        return None;
    }
    rewritten.push_str("</Relationships>");

    let mut out_buf = Cursor::new(Vec::with_capacity(zip_bytes.len() + 256));
    let mut dst = ZipWriter::new(&mut out_buf);
    let opts = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
    for i in 0..src.len() {
        if i == idx {
            let name = src.by_index_raw(i).ok()?.name().ok()?.into_owned();
            dst.start_file(name, opts).ok()?;
            dst.write_all(rewritten.as_bytes()).ok()?;
        } else {
            let f = src.by_index_raw(i).ok()?;
            dst.raw_copy_file(f).ok()?;
        }
    }
    dst.finish().ok()?;
    Some(out_buf.into_inner())
}

fn parse_xlsx_sheets_with_merges(zip_bytes: &[u8]) -> Vec<ExtractedSheet> {
    let Some(pf) = preflight_ooxml_zip(zip_bytes) else {
        return Vec::new();
    };
    // Fast path 1: full `.xlsx` OOXML zip opened directly by calamine
    if pf.has_root_rels && pf.has_workbook_xml {
        if let Some(sheets) = parse_xlsx_workbook_with_calamine(zip_bytes, pf.active_tab) {
            if !sheets.is_empty() {
                return sheets;
            }
        }
    }
    // Fast path 2: full `.xlsb` binary OOXML zip (`xl/workbook.bin`) opened directly by calamine
    if pf.has_root_rels && pf.has_workbook_bin {
        if let Some(sheets) = parse_xlsb_workbook_with_calamine(zip_bytes) {
            if !sheets.is_empty() {
                return sheets;
            }
        }
        // Fallback for `calamine #862`: namespace-prefixed `<ns0:Relationship>` in `workbook.bin.rels`
        if let Some(fixed) = strip_xlsb_rels_namespace_prefix(zip_bytes) {
            if let Some(sheets) = parse_xlsb_workbook_with_calamine(&fixed) {
                if !sheets.is_empty() {
                    return sheets;
                }
            }
        }
    }
    // Minimal OOXML path: synthesize ONLY missing OPC manifest parts, never touching workbook.xml/rels
    if pf.has_workbook_xml || !pf.worksheet_paths.is_empty() {
        if let Some(normalized) = normalize_minimal_ooxml_zip(zip_bytes, &pf) {
            if let Some(sheets) = parse_xlsx_workbook_with_calamine(&normalized, pf.active_tab) {
                return sheets;
            }
        }
    }
    Vec::new()
}

fn build_bounded_grid_with_merges(
    cells: Vec<(usize, usize, String)>,
    raw_merges: &[[usize; 4]],
) -> (Vec<Vec<String>>, Vec<[usize; 4]>, bool) {
    if cells.is_empty() {
        return (Vec::new(), Vec::new(), false);
    }
    let mut truncated = false;
    let mut max_row = 0usize;
    let mut max_col = 0usize;
    let mut kept: Vec<(usize, usize, String)> = Vec::new();
    for (r, c, v) in cells {
        if r >= MAX_XLSX_ROWS || c >= MAX_XLSX_COLS {
            truncated = true;
            continue;
        }
        max_row = max_row.max(r);
        max_col = max_col.max(c);
        kept.push((r, c, v));
    }
    if kept.is_empty() {
        return (Vec::new(), Vec::new(), truncated);
    }
    let mut grid = vec![vec![String::new(); max_col + 1]; max_row + 1];
    for (r, c, v) in kept {
        grid[r][c] = v;
    }
    // Trim leading & trailing completely empty rows
    while grid.last().is_some_and(|r| r.iter().all(|c| c.trim().is_empty())) {
        grid.pop();
    }
    let first_non_empty_row = grid
        .iter()
        .position(|r| r.iter().any(|c| !c.trim().is_empty()))
        .unwrap_or(grid.len());
    if first_non_empty_row > 0 {
        grid.drain(0..first_non_empty_row);
    }
    let row_cnt = grid.len();
    let mut col_remap: Vec<Option<usize>> = (0..=max_col).map(Some).collect();
    // Collapse completely empty columns so wide sparse Excel sheets never emit 100+ ghost empty cols
    if let Some(first_row) = grid.first() {
        let n_cols = first_row.len();
        let active_cols: Vec<usize> = (0..n_cols)
            .filter(|&c| grid.iter().any(|r| r.get(c).is_some_and(|s| !s.trim().is_empty())))
            .collect();
        if active_cols.len() < n_cols {
            for entry in &mut col_remap {
                *entry = None;
            }
            for (new_c, &orig_c) in active_cols.iter().enumerate() {
                if let Some(slot) = col_remap.get_mut(orig_c) {
                    *slot = Some(new_c);
                }
            }
            grid = grid
                .into_iter()
                .map(|r| {
                    active_cols
                        .iter()
                        .map(|&c| r.get(c).cloned().unwrap_or_default())
                        .collect()
                })
                .collect();
        }
    }

    let mut merges_out = Vec::new();
    if row_cnt > 0 {
        for &[mr0, mc0, mr1, mc1] in raw_merges {
            if mr0 > mr1 || mc0 > mc1 || mr1 < first_non_empty_row {
                continue;
            }
            let nr0 = mr0.saturating_sub(first_non_empty_row);
            let nr1 = mr1.saturating_sub(first_non_empty_row);
            if nr0 >= row_cnt {
                continue;
            }
            let nr1 = nr1.min(row_cnt - 1);
            let mut mapped_c: Option<(usize, usize)> = None;
            for orig_c in mc0..=mc1.min(max_col) {
                if let Some(Some(nc)) = col_remap.get(orig_c) {
                    mapped_c = Some(match mapped_c {
                        None => (*nc, *nc),
                        Some((lo, hi)) => (lo.min(*nc), hi.max(*nc)),
                    });
                }
            }
            if let Some((nc0, nc1)) = mapped_c {
                if nr1 > nr0 || nc1 > nc0 {
                    merges_out.push([nr0, nc0, nr1, nc1]);
                }
            }
        }
    }
    (grid, merges_out, truncated)
}


// ---------------------------------------------------------------------------
// Case 2: OLE2 CFB (`acadrust::compound_file`) + BIFF5/BIFF8 `.xls` (`calamine::Xls`)
// ---------------------------------------------------------------------------

fn collect_compound_streams(
    storage: &acadrust::compound_file::CompoundStorage,
    out: &mut Vec<(String, Vec<u8>)>,
) {
    for entry in &storage.entries {
        match entry {
            acadrust::compound_file::CompoundEntry::Storage(sub) => {
                collect_compound_streams(sub, out);
            }
            acadrust::compound_file::CompoundEntry::Stream(st) => {
                let mut buf = st.content.encode();
                if buf.len() > MAX_CFB_STREAM_BYTES {
                    buf.truncate(MAX_CFB_STREAM_BYTES);
                }
                out.push((st.name.clone(), buf));
            }
        }
    }
}

fn parse_cfb_streams(data: &[u8]) -> Option<Vec<(String, Vec<u8>)>> {
    if data.len() < 512 || data.len() > crate::DEFAULT_MAX_OLE_BYTES || !data.starts_with(&CFB_MAGIC)
    {
        return None;
    }
    let payload = acadrust::compound_file::StructuredStoragePayload::decode(data);
    let comp = payload.compound_file?;
    let mut out = Vec::new();
    collect_compound_streams(&comp.root, &mut out);
    Some(out)
}

fn parse_xls_cfb_with_calamine(
    data: &[u8],
    decode_ctx: &crate::decode_ctx::DocDecodeCtx,
) -> Vec<ExtractedSheet> {
    // Enforce hard OOM cell ceiling INSIDE `calamine::Xls::new_with_options` (default is 100M cells!).
    let mut opts = XlsOptions::default();
    opts.max_cells = MAX_CALAMINE_CELLS_SCANNED;
    let Ok(mut wb): Result<Xls<_>, _> = Xls::new_with_options(Cursor::new(data), opts) else {
        return Vec::new();
    };
    let sheets_meta: Vec<(String, bool)> = wb
        .sheets_metadata()
        .iter()
        .map(|s| (s.name.clone(), !matches!(s.visible, SheetVisible::Visible)))
        .collect();
    let mut parsed: Vec<(usize, bool, ExtractedSheet)> = Vec::new();
    for (idx, (sheet_name, is_hidden)) in sheets_meta.into_iter().enumerate() {
        let Ok(range) = wb.worksheet_range(&sheet_name) else {
            continue;
        };
        let (start_r, start_c) = range.start().unwrap_or((0, 0));
        let mut cells: Vec<(usize, usize, String)> = Vec::new();
        let mut truncated = false;
        let mut scanned = 0usize;
        for (rel_r, rel_c, val) in range.used_cells() {
            scanned += 1;
            if scanned > MAX_CALAMINE_CELLS_SCANNED {
                truncated = true;
                break;
            }
            let abs_r = start_r as usize + rel_r;
            let abs_c = start_c as usize + rel_c;
            if abs_r >= MAX_XLSX_ROWS {
                truncated = true;
                break;
            }
            if abs_c >= MAX_XLSX_COLS {
                truncated = true;
                continue;
            }
            let txt = format_calamine_data(val, decode_ctx);
            if !txt.is_empty() {
                cells.push((abs_r, abs_c, txt));
            }
        }
        if cells.is_empty() {
            continue;
        }
        let raw_merges = wb
            .merge_cells_by_sheet_name(&sheet_name)
            .map(|d| dims_to_merges(&d))
            .unwrap_or_default();
        let (grid, merges, grid_trunc) = build_bounded_grid_with_merges(cells, &raw_merges);
        if !grid.is_empty() {
            parsed.push((
                idx,
                is_hidden,
                ExtractedSheet {
                    kind: "biff8".to_string(),
                    sheet_name: Some(fix_mojibake_cjk_latin1_with_ctx(&sheet_name, decode_ctx)),
                    grid,
                    merges,
                    truncated: truncated || grid_trunc,
                },
            ));
        }
    }
    parsed.sort_by_key(|(idx, is_hidden, _)| (*is_hidden, *idx));
    parsed.into_iter().map(|(_, _, s)| s).collect()
}

fn parse_cfb_excel_sheets_with_merges_with_ctx(
    data: &[u8],
    decode_ctx: &crate::decode_ctx::DocDecodeCtx,
) -> Vec<ExtractedSheet> {
    let Some(streams) = parse_cfb_streams(data) else {
        return Vec::new();
    };
    // Prefer embedded OOXML `Package` stream when present (XLSX / XLSB / DOCX)
    if let Some((_, pkg)) = streams
        .iter()
        .find(|(n, _)| n.eq_ignore_ascii_case("package"))
    {
        if pkg.starts_with(&ZIP_LOCAL_SIG) {
            let sheets = parse_xlsx_sheets_with_merges(pkg);
            if !sheets.is_empty() {
                return sheets;
            }
            let docx_tables = parse_docx_zip(pkg);
            if !docx_tables.is_empty() {
                return docx_tables
                    .into_iter()
                    .map(|(name, grid)| ExtractedSheet {
                        kind: "docx".to_string(),
                        sheet_name: Some(name),
                        grid,
                        merges: Vec::new(),
                        truncated: false,
                    })
                    .collect();
            }
        }
    }
    // Otherwise delegate `.xls` CFB (`Workbook` / `Book`) directly to `calamine::Xls`
    if streams
        .iter()
        .any(|(n, _)| n.eq_ignore_ascii_case("workbook") || n.eq_ignore_ascii_case("book"))
    {
        return parse_xls_cfb_with_calamine(data, decode_ctx);
    }
    Vec::new()
}

// ---------------------------------------------------------------------------
// Case 3: Word OOXML (`Package` -> `word/document.xml`) via `zip` + `quick-xml`,
// Native Bitmap (`Ole10Native`), and EMF/WMF (`\u{2}OlePres000`) Fallbacks
// ---------------------------------------------------------------------------

fn parse_docx_zip(zip_bytes: &[u8]) -> Vec<(String, Vec<Vec<String>>)> {
    let Ok(mut archive) = ZipArchive::new(Cursor::new(zip_bytes)) else {
        return Vec::new();
    };
    let mut doc_idx = None;
    for i in 0..archive.len() {
        if let Ok(f) = archive.by_index_raw(i) {
            if let Ok(nm) = f.name() {
                if nm.replace('\\', "/").eq_ignore_ascii_case("word/document.xml") {
                    doc_idx = Some(i);
                    break;
                }
            }
        }
    }
    let Some(idx) = doc_idx else {
        return Vec::new();
    };
    let Some(doc_xml_bytes) = read_zip_entry_capped(&mut archive, idx, MAX_ZIP_UNCOMPRESSED) else {
        return Vec::new();
    };

    let mut reader = XmlReader::from_reader(doc_xml_bytes.as_slice());
    reader.config_mut().trim_text(false);
    let mut buf = Vec::new();

    let mut tables: Vec<(String, Vec<Vec<String>>)> = Vec::new();
    let mut paras: Vec<Vec<String>> = Vec::new();

    let mut tbl_depth = 0usize;
    let mut cur_rows: Vec<Vec<String>> = Vec::new();
    let mut cur_row: Vec<String> = Vec::new();
    let mut in_tc = false;
    let mut cur_cell = String::new();
    let mut in_p = false;
    let mut cur_para = String::new();
    let mut in_t = false;

    loop {
        buf.clear();
        match reader.read_event_into(&mut buf) {
            Ok(XmlEvent::Start(ref e)) => match e.local_name().as_ref() {
                "tbl" => {
                    tbl_depth += 1;
                    if tbl_depth == 1 {
                        cur_rows.clear();
                    }
                }
                "tr" if tbl_depth == 1 => {
                    cur_row.clear();
                }
                "tc" if tbl_depth == 1 => {
                    in_tc = true;
                    cur_cell.clear();
                }
                "p" if tbl_depth == 0 => {
                    in_p = true;
                    cur_para.clear();
                }
                "t" => {
                    in_t = true;
                }
                _ => {}
            },
            Ok(XmlEvent::Text(ref e)) if in_t => {
                let raw = e.xml10_content();
                if in_tc {
                    cur_cell.push_str(&raw);
                } else if in_p {
                    cur_para.push_str(&raw);
                }
            }
            Ok(XmlEvent::GeneralRef(ref e)) if in_t => {
                // quick-xml 0.42 emits `&amp;`, `&lt;`, `&gt;`, `&quot;`, `&apos;`, `&#...;`
                // as separate `Event::GeneralRef` events rather than inside `Event::Text`.
                let resolved = match e.resolve_char_ref() {
                    Ok(Some(ch)) => ch.to_string(),
                    _ => match e.xml10_content().as_ref() {
                        "amp" => "&".to_string(),
                        "lt" => "<".to_string(),
                        "gt" => ">".to_string(),
                        "quot" => "\"".to_string(),
                        "apos" => "'".to_string(),
                        other => format!("&{other};"),
                    },
                };
                if in_tc {
                    cur_cell.push_str(&resolved);
                } else if in_p {
                    cur_para.push_str(&resolved);
                }
            }
            Ok(XmlEvent::End(ref e)) => match e.local_name().as_ref() {
                "t" => {
                    in_t = false;
                }
                "tc" if tbl_depth == 1 && in_tc => {
                    in_tc = false;
                    // Guard against hostile DOCX rows with thousands of <w:tc/> causing OOM on rectangular pad.
                    const MAX_DOCX_COLS: usize = 512;
                    if cur_row.len() < MAX_DOCX_COLS {
                        let norm = cur_cell.split_whitespace().collect::<Vec<_>>().join(" ");
                        cur_row.push(norm);
                    }
                }
                "tr" if tbl_depth == 1 => {
                    if cur_row.iter().any(|c| !c.is_empty()) && cur_rows.len() < MAX_XLSX_ROWS {
                        cur_rows.push(std::mem::take(&mut cur_row));
                    } else {
                        cur_row.clear();
                    }
                }
                "tbl" if tbl_depth > 0 => {
                    if tbl_depth == 1 && !cur_rows.is_empty() {
                        let max_c = cur_rows.iter().map(|r| r.len()).max().unwrap_or(1);
                        for r in &mut cur_rows {
                            r.resize(max_c, String::new());
                        }
                        let idx_n = tables.len() + 1;
                        tables.push((format!("WordTable{idx_n}"), std::mem::take(&mut cur_rows)));
                    }
                    tbl_depth -= 1;
                }
                "p" if tbl_depth == 0 && in_p => {
                    in_p = false;
                    let norm = cur_para.split_whitespace().collect::<Vec<_>>().join(" ");
                    if !norm.is_empty() && paras.len() < MAX_XLSX_ROWS {
                        paras.push(vec![norm]);
                    }
                }
                _ => {}
            },
            Ok(XmlEvent::Eof) | Err(_) => break,
            _ => {}
        }
    }

    if !tables.is_empty() {
        tables
    } else if !paras.is_empty() {
        vec![("WordDocument".to_string(), paras)]
    } else {
        Vec::new()
    }
}

/// Wrap a headerless CF_DIB (`BITMAPINFOHEADER` + pixels) with a canonical 14-byte `BITMAPFILEHEADER`
/// so standard BMP decoders (`image`) can decode it directly.
fn wrap_dib_as_bmp(dib: &[u8]) -> Option<Vec<u8>> {
    if dib.len() < 40 {
        return None;
    }
    let hdr_sz = u32::from_le_bytes([dib[0], dib[1], dib[2], dib[3]]) as usize;
    if hdr_sz < 40 || hdr_sz > dib.len() {
        return None;
    }
    let bit_count = u16::from_le_bytes([dib[14], dib[15]]);
    let compression = u32::from_le_bytes([dib[16], dib[17], dib[18], dib[19]]);
    let clr_used = u32::from_le_bytes([dib[32], dib[33], dib[34], dib[35]]) as usize;
    let palette_entries = if clr_used > 0 {
        clr_used
    } else if bit_count <= 8 {
        1usize << bit_count
    } else if compression == 3 && hdr_sz == 40 {
        3 // BI_BITFIELDS 3 DWORD masks
    } else {
        0
    };
    let pixel_off = 14usize
        .saturating_add(hdr_sz)
        .saturating_add(palette_entries.saturating_mul(4));
    let total_sz = 14usize.saturating_add(dib.len());
    let mut bmp = Vec::with_capacity(total_sz);
    bmp.extend_from_slice(b"BM");
    bmp.extend_from_slice(&(total_sz as u32).to_le_bytes());
    bmp.extend_from_slice(&0u32.to_le_bytes());
    bmp.extend_from_slice(&(pixel_off as u32).to_le_bytes());
    bmp.extend_from_slice(dib);
    Some(bmp)
}

#[path = "ole_dib.rs"]
mod ole_dib;

fn decode_ole_dib(dib: &[u8]) -> Option<OleVisualPayload> {
    let bmp = wrap_dib_as_bmp(dib)?;
    decode_raster_image_from_bytes(&bmp, PathBuf::from("olepres.bmp"), None)
        .ok()
        .map(OleVisualPayload::Raster)
}

pub(crate) fn extract_ole_visual_fallback(
    ole: &acadrust::entities::Ole2Frame,
) -> Option<OleVisualPayload> {
    if ole.ole_object_type == OleObjectType::Link {
        return None;
    }
    // Delegate CFB / frame-header / Ole10Native / OlePres000..2 / WMFC reassembly to upstream
    // `acadrust::entities::Ole2Frame::presentation()`, while keeping our full GDI EMF/WMF text+color
    // interpreter (`parse_emf_bytes` / `parse_wmf_bytes`).
    decode_ole_presentation(ole.presentation()?)
}

// Prefer the existing vector interpretation. A bitmap-only presentation has
// no vector commands, but can still paint the entire OLE frame.
fn decode_ole_presentation(presentation: OlePresentation) -> Option<OleVisualPayload> {
    match presentation {
        OlePresentation::Raster(bytes) => {
            decode_raster_image_from_bytes(&bytes, PathBuf::from("ole_raster.bin"), None)
                .ok()
                .map(OleVisualPayload::Raster)
        }
        OlePresentation::Dib(dib) => decode_ole_dib(&dib),
        OlePresentation::Emf(emf) => parse_emf_bytes(&emf)
            .map(OleVisualPayload::Vector)
            .or_else(|| decode_ole_dib(ole_dib::emf(&emf)?)),
        OlePresentation::Wmf(wmf) => {
            let slice = if wmf.len() > 22 && wmf[0..4] == [0xD7, 0xCD, 0xC6, 0x9A] {
                &wmf[22..]
            } else {
                &wmf[..]
            };
            parse_wmf_bytes(slice)
                .map(OleVisualPayload::Vector)
                .or_else(|| decode_ole_dib(ole_dib::wmf(slice)?))
        }
    }
}

fn colorref_to_rgb(cr: u32) -> [u8; 3] {
    [(cr & 0xFF) as u8, ((cr >> 8) & 0xFF) as u8, ((cr >> 16) & 0xFF) as u8]
}

fn finish_ole_vector_cmds(
    hdr_bounds: Option<[f64; 4]>,
    polylines: Vec<(Vec<[f64; 2]>, bool, [u8; 3])>,
    texts: Vec<(String, [f64; 2], f64, [u8; 3])>,
) -> Option<OleVectorCmds> {
    if polylines.is_empty() && texts.is_empty() {
        return None;
    }
    let mut xmin = f64::INFINITY;
    let mut ymin = f64::INFINITY;
    let mut xmax = f64::NEG_INFINITY;
    let mut ymax = f64::NEG_INFINITY;
    for (pts, _, _) in &polylines {
        for p in pts {
            xmin = xmin.min(p[0]);
            ymin = ymin.min(p[1]);
            xmax = xmax.max(p[0]);
            ymax = ymax.max(p[1]);
        }
    }
    for (txt, p, h, _) in &texts {
        let est_w = crate::estimate_cad_text_width(txt, h.abs(), 0.85).max(h.abs() * 0.6);
        xmin = xmin.min(p[0]);
        xmax = xmax.max(p[0] + est_w);
        ymin = ymin.min(p[1] - h.abs());
        ymax = ymax.max(p[1] + h.abs());
    }
    if let Some([hx0, hy0, hx1, hy1]) = hdr_bounds {
        if hx1 > hx0 && hy1 > hy0 && (hx1 - hx0) > (xmax - xmin) * 0.5 {
            xmin = hx0.min(xmin);
            ymin = hy0.min(ymin);
            xmax = hx1.max(xmax);
            ymax = hy1.max(ymax);
        }
    }
    if !xmin.is_finite() || !xmax.is_finite() || (xmax - xmin) < 1e-6 || (ymax - ymin) < 1e-6 {
        return None;
    }
    Some(OleVectorCmds {
        src_bbox: [xmin, ymin, xmax, ymax],
        polylines,
        texts,
    })
}

fn parse_emf_bytes(data: &[u8]) -> Option<OleVectorCmds> {
    if data.len() < 88 {
        return None;
    }
    let rd_u32 = |off: usize| -> Option<u32> {
        data.get(off..off + 4)
            .and_then(|s| s.try_into().ok())
            .map(u32::from_le_bytes)
    };
    let rd_i32 = |off: usize| -> Option<i32> {
        data.get(off..off + 4)
            .and_then(|s| s.try_into().ok())
            .map(i32::from_le_bytes)
    };
    let rd_i16 = |off: usize| -> Option<i16> {
        data.get(off..off + 2)
            .and_then(|s| s.try_into().ok())
            .map(i16::from_le_bytes)
    };

    if rd_u32(0)? != 1 {
        return None;
    }
    let hdr_sz = rd_u32(4)? as usize;
    if hdr_sz < 88 || data.get(40..44) != Some(&[0x20, 0x45, 0x4D, 0x46]) {
        return None;
    }
    let hdr_l = rd_i32(8)? as f64;
    let hdr_t = rd_i32(12)? as f64;
    let hdr_r = rd_i32(16)? as f64;
    let hdr_b = rd_i32(20)? as f64;
    let hdr_bounds = if hdr_r > hdr_l && hdr_b > hdr_t {
        Some([hdr_l, -hdr_b, hdr_r, -hdr_t])
    } else {
        None
    };

    #[derive(Clone)]
    enum EmfObj {
        Pen([u8; 3], bool),
        Font(f64),
    }

    let mut polylines: Vec<(Vec<[f64; 2]>, bool, [u8; 3])> = Vec::new();
    let mut texts: Vec<(String, [f64; 2], f64, [u8; 3])> = Vec::new();
    let mut objs: HashMap<u32, EmfObj> = HashMap::new();
    let mut cur_pt = (0.0f64, 0.0f64);
    let mut pen_color = [0u8, 0, 0];
    let mut pen_null = false;
    let mut text_color = [0u8, 0, 0];
    let mut font_h = ((hdr_b - hdr_t).abs() * 0.03).max(12.0);
    let mut off = hdr_sz;

    for _ in 0..100_000 {
        let Some(rec_type) = rd_u32(off) else { break };
        let Some(rec_size_u32) = rd_u32(off + 4) else { break };
        let rec_size = rec_size_u32 as usize;
        if rec_size < 8 || off + rec_size > data.len() {
            break;
        }
        match rec_type {
            14 => break, // EMR_EOF
            24 if rec_size >= 12 => {
                // EMR_SETTEXTCOLOR
                if let Some(cr) = rd_u32(off + 8) {
                    text_color = colorref_to_rgb(cr);
                }
            }
            27 if rec_size >= 16 => {
                // EMR_MOVETOEX
                if let (Some(x), Some(y)) = (rd_i32(off + 8), rd_i32(off + 12)) {
                    cur_pt = (x as f64, -(y as f64));
                }
            }
            54 if rec_size >= 16 => {
                // EMR_LINETO
                if let (Some(x), Some(y)) = (rd_i32(off + 8), rd_i32(off + 12)) {
                    let np = (x as f64, -(y as f64));
                    if !pen_null {
                        polylines.push((vec![[cur_pt.0, cur_pt.1], [np.0, np.1]], false, pen_color));
                    }
                    cur_pt = np;
                }
            }
            37 if rec_size >= 12 => {
                // EMR_SELECTOBJECT
                if let Some(ih) = rd_u32(off + 8) {
                    if ih == 0x8000_0007 {
                        pen_color = [0, 0, 0];
                        pen_null = false;
                    } else if ih == 0x8000_0008 {
                        pen_null = true;
                    } else if let Some(obj) = objs.get(&ih) {
                        match obj {
                            EmfObj::Pen(c, n) => {
                                pen_color = *c;
                                pen_null = *n;
                            }
                            EmfObj::Font(fh) => {
                                if *fh > 1.0 {
                                    font_h = *fh;
                                }
                            }
                        }
                    }
                }
            }
            38 if rec_size >= 28 => {
                // EMR_CREATEPEN
                if let (Some(ih), Some(style), Some(cr)) =
                    (rd_u32(off + 8), rd_u32(off + 12), rd_u32(off + 24))
                {
                    objs.insert(ih, EmfObj::Pen(colorref_to_rgb(cr), (style & 0x0F) == 5));
                }
            }
            95 if rec_size >= 48 => {
                // EMR_EXTCREATEPEN
                if let (Some(ih), Some(style), Some(cr)) =
                    (rd_u32(off + 8), rd_u32(off + 28), rd_u32(off + 40))
                {
                    objs.insert(ih, EmfObj::Pen(colorref_to_rgb(cr), (style & 0x0F) == 5));
                }
            }
            82 if rec_size >= 24 => {
                // EMR_CREATEFONTINDIRECTW
                if let (Some(ih), Some(lfh)) = (rd_u32(off + 8), rd_i32(off + 12)) {
                    objs.insert(ih, EmfObj::Font((lfh.abs() as f64).max(1.0)));
                }
            }
            43 if rec_size >= 24 => {
                // EMR_RECTANGLE
                if let (Some(l), Some(t), Some(r), Some(b)) =
                    (rd_i32(off + 8), rd_i32(off + 12), rd_i32(off + 16), rd_i32(off + 20))
                {
                    if !pen_null {
                        polylines.push((
                            vec![
                                [l as f64, -(t as f64)],
                                [r as f64, -(t as f64)],
                                [r as f64, -(b as f64)],
                                [l as f64, -(b as f64)],
                            ],
                            true,
                            pen_color,
                        ));
                    }
                }
            }
            3 | 4 if rec_size >= 28 => {
                // EMR_POLYGON / EMR_POLYLINE
                let closed = rec_type == 3;
                let cnt = rd_u32(off + 24).unwrap_or(0) as usize;
                if !pen_null && cnt >= 2 && off + 28 + cnt * 8 <= off + rec_size {
                    let mut pts = Vec::with_capacity(cnt.min(4096));
                    for k in 0..cnt.min(4096) {
                        if let (Some(x), Some(y)) =
                            (rd_i32(off + 28 + k * 8), rd_i32(off + 32 + k * 8))
                        {
                            pts.push([x as f64, -(y as f64)]);
                        }
                    }
                    if pts.len() >= 2 {
                        polylines.push((pts, closed, pen_color));
                    }
                }
            }
            86 | 87 if rec_size >= 28 => {
                // EMR_POLYGON16 / EMR_POLYLINE16
                let closed = rec_type == 86;
                let cnt = rd_u32(off + 24).unwrap_or(0) as usize;
                if !pen_null && cnt >= 2 && off + 28 + cnt * 4 <= off + rec_size {
                    let mut pts = Vec::with_capacity(cnt.min(4096));
                    for k in 0..cnt.min(4096) {
                        if let (Some(x), Some(y)) =
                            (rd_i16(off + 28 + k * 4), rd_i16(off + 30 + k * 4))
                        {
                            pts.push([x as f64, -(y as f64)]);
                        }
                    }
                    if pts.len() >= 2 {
                        polylines.push((pts, closed, pen_color));
                    }
                }
            }
            7 | 8 | 90 | 91 if rec_size >= 32 => {
                // EMR_POLYPOLY* (32-bit and 16-bit)
                let closed = matches!(rec_type, 8 | 91);
                let is_16 = matches!(rec_type, 90 | 91);
                let npoly = rd_u32(off + 24).unwrap_or(0) as usize;
                let pt_sz = if is_16 { 4usize } else { 8usize };
                let counts_end = 32usize.saturating_add(npoly.saturating_mul(4));
                if !pen_null && npoly > 0 && npoly <= 4096 && counts_end <= rec_size {
                    let mut p_off = off + counts_end;
                    for pi in 0..npoly {
                        let cnt = rd_u32(off + 32 + pi * 4).unwrap_or(0) as usize;
                        let need = cnt.saturating_mul(pt_sz);
                        if p_off + need > off + rec_size {
                            break;
                        }
                        let mut pts = Vec::with_capacity(cnt.min(4096));
                        for k in 0..cnt.min(4096) {
                            let (x, y) = if is_16 {
                                (
                                    rd_i16(p_off + k * 4).unwrap_or(0) as f64,
                                    rd_i16(p_off + k * 4 + 2).unwrap_or(0) as f64,
                                )
                            } else {
                                (
                                    rd_i32(p_off + k * 8).unwrap_or(0) as f64,
                                    rd_i32(p_off + k * 8 + 4).unwrap_or(0) as f64,
                                )
                            };
                            pts.push([x, -y]);
                        }
                        if pts.len() >= 2 {
                            polylines.push((pts, closed, pen_color));
                        }
                        p_off += need;
                    }
                }
            }
            83 | 84 if rec_size >= 76 => {
                // EMR_EXTTEXTOUTA / EMR_EXTTEXTOUTW (`EMRTEXT` starts at +36; fOptions at +52)
                if let (Some(rx), Some(ry), Some(n_chars), Some(off_str), Some(f_options)) = (
                    rd_i32(off + 36),
                    rd_i32(off + 40),
                    rd_u32(off + 44),
                    rd_u32(off + 48),
                    rd_u32(off + 52),
                ) {
                    // ETO_GLYPH_INDEX (0x0010): payload contains font-specific glyph indices, not Unicode/ANSI text.
                    if (f_options & 0x0010) != 0 {
                        off += rec_size;
                        continue;
                    }
                    let nchars = (n_chars as usize).min(2048);
                    let str_off = off.saturating_add(off_str as usize);
                    if nchars > 0 && str_off >= off {
                        let txt = if rec_type == 84 {
                            let end = str_off.saturating_add(nchars * 2);
                            if end <= off + rec_size {
                                let u16s: Vec<u16> = data[str_off..end]
                                    .chunks_exact(2)
                                    .map(|c| u16::from_le_bytes([c[0], c[1]]))
                                    .collect();
                                String::from_utf16_lossy(&u16s).trim().to_string()
                            } else {
                                String::new()
                            }
                        } else {
                            let end = str_off.saturating_add(nchars);
                            if end <= off + rec_size {
                                encoding_rs::GB18030
                                    .decode(&data[str_off..end])
                                    .0
                                    .trim()
                                    .to_string()
                            } else {
                                String::new()
                            }
                        };
                        if !txt.is_empty() {
                            texts.push((txt, [rx as f64, -(ry as f64)], font_h, text_color));
                        }
                    }
                }
            }
            _ => {}
        }
        off += rec_size;
    }

    finish_ole_vector_cmds(hdr_bounds, polylines, texts)
}

#[derive(Clone, Copy)]
enum WmfGdiObj {
    Pen { is_null: bool, color: [u8; 3] },
    Brush { is_null: bool, color: [u8; 3] },
    Font { height: f64 },
    Other,
}

fn insert_wmf_obj(objs: &mut Vec<Option<WmfGdiObj>>, obj: WmfGdiObj) {
    if let Some(slot) = objs.iter_mut().find(|s| s.is_none()) {
        *slot = Some(obj);
    } else {
        objs.push(Some(obj));
    }
}

fn parse_wmf_bytes(data: &[u8]) -> Option<OleVectorCmds> {
    if data.len() < 18 {
        return None;
    }
    let rd_u16 = |off: usize| -> Option<u16> {
        data.get(off..off + 2)
            .and_then(|s| s.try_into().ok())
            .map(u16::from_le_bytes)
    };
    let rd_i16 = |off: usize| -> Option<i16> {
        data.get(off..off + 2)
            .and_then(|s| s.try_into().ok())
            .map(i16::from_le_bytes)
    };
    let rd_u32 = |off: usize| -> Option<u32> {
        data.get(off..off + 4)
            .and_then(|s| s.try_into().ok())
            .map(u32::from_le_bytes)
    };

    let hdr_words = rd_u16(2)? as usize;
    let mut off = hdr_words.saturating_mul(2);
    if off < 18 || off > data.len() {
        return None;
    }

    let mut polylines: Vec<(Vec<[f64; 2]>, bool, [u8; 3])> = Vec::new();
    let mut texts: Vec<(String, [f64; 2], f64, [u8; 3])> = Vec::new();
    let mut cur_pt = (0.0f64, 0.0f64);
    let mut pen_color = [0u8, 0, 0];
    let mut pen_null = false;
    let mut brush_color = [0u8, 0, 0];
    let mut brush_null = false;
    let mut text_color = [0u8, 0, 0];
    let mut font_h = 12.0f64;
    let mut win_ext_y = 0.0f64;
    let mut win_org = (0.0f64, 0.0f64);
    let mut objs: Vec<Option<WmfGdiObj>> = Vec::new();

    for _ in 0..100_000 {
        let Some(words) = rd_u32(off) else { break };
        let Some(func) = rd_u16(off + 4) else { break };
        let rec_bytes = (words as usize).saturating_mul(2);
        if func == 0x0000 || rec_bytes < 6 || off + rec_bytes > data.len() {
            break;
        }
        match func {
            0x020B if rec_bytes >= 10 => {
                // META_SETWINDOWORG (y, x)
                if let (Some(y), Some(x)) = (rd_i16(off + 6), rd_i16(off + 8)) {
                    win_org = (x as f64, y as f64);
                }
            }
            0x020C if rec_bytes >= 10 => {
                // META_SETWINDOWEXT (y, x)
                if let Some(y) = rd_i16(off + 6) {
                    win_ext_y = (y as f64).abs();
                    if font_h <= 12.0 && win_ext_y > 1.0 {
                        font_h = win_ext_y * 0.03;
                    }
                }
            }
            0x0209 if rec_bytes >= 10 => {
                if let Some(cr) = rd_u32(off + 6) {
                    text_color = colorref_to_rgb(cr);
                }
            }
            0x01F0 if rec_bytes >= 8 => {
                // META_DELETEOBJECT
                let idx = rd_u16(off + 6).unwrap_or(0) as usize;
                if let Some(slot) = objs.get_mut(idx) {
                    *slot = None;
                }
            }
            0x02FA if rec_bytes >= 16 => {
                // META_CREATEPENINDIRECT
                let style = rd_u16(off + 6).unwrap_or(0);
                let cr = rd_u32(off + 12).unwrap_or(0);
                insert_wmf_obj(
                    &mut objs,
                    WmfGdiObj::Pen {
                        is_null: (style & 0x0F) == 5,
                        color: colorref_to_rgb(cr),
                    },
                );
            }
            0x02FB if rec_bytes >= 8 => {
                // META_CREATEFONTINDIRECT
                let lfh = rd_i16(off + 6).unwrap_or(12).abs() as f64;
                insert_wmf_obj(
                    &mut objs,
                    WmfGdiObj::Font {
                        height: lfh.max(1.0),
                    },
                );
            }
            0x02FC if rec_bytes >= 12 => {
                // META_CREATEBRUSHINDIRECT (style: u16, color: COLORREF)
                let style = rd_u16(off + 6).unwrap_or(0);
                let cr = rd_u32(off + 8).unwrap_or(0);
                insert_wmf_obj(
                    &mut objs,
                    WmfGdiObj::Brush {
                        is_null: style == 1, // BS_NULL / BS_HOLLOW
                        color: colorref_to_rgb(cr),
                    },
                );
            }
            0x02FD | 0x02F9 | 0x06FF => {
                // Other GDI create handles reserve slot
                insert_wmf_obj(&mut objs, WmfGdiObj::Other);
            }
            0x01F1..=0x06FF => {
                match func {
                    0x0214 if rec_bytes >= 10 => {
                        // META_MOVETO (y, x)
                        if let (Some(y), Some(x)) = (rd_i16(off + 6), rd_i16(off + 8)) {
                            cur_pt = ((x as f64) - win_org.0, -((y as f64) - win_org.1));
                        }
                    }
                    0x0213 if rec_bytes >= 10 => {
                        // META_LINETO (y, x)
                        if let (Some(y), Some(x)) = (rd_i16(off + 6), rd_i16(off + 8)) {
                            let np = ((x as f64) - win_org.0, -((y as f64) - win_org.1));
                            if !pen_null {
                                polylines.push((
                                    vec![[cur_pt.0, cur_pt.1], [np.0, np.1]],
                                    false,
                                    pen_color,
                                ));
                            }
                            cur_pt = np;
                        }
                    }
                    0x041B if rec_bytes >= 14 => {
                        // META_RECTANGLE (b, r, t, l)
                        if !pen_null {
                            let b = (rd_i16(off + 6).unwrap_or(0) as f64) - win_org.1;
                            let r = (rd_i16(off + 8).unwrap_or(0) as f64) - win_org.0;
                            let t = (rd_i16(off + 10).unwrap_or(0) as f64) - win_org.1;
                            let l = (rd_i16(off + 12).unwrap_or(0) as f64) - win_org.0;
                            polylines.push((
                                vec![[l, -t], [r, -t], [r, -b], [l, -b]],
                                true,
                                pen_color,
                            ));
                        }
                    }
                    0x0324 | 0x0325 if rec_bytes >= 10 => {
                        // META_POLYGON / META_POLYLINE
                        let closed = func == 0x0324;
                        let cnt = rd_u16(off + 6).unwrap_or(0) as usize;
                        if !pen_null && cnt >= 2 && 8 + cnt * 4 <= rec_bytes {
                            let mut pts = Vec::with_capacity(cnt.min(4096));
                            for k in 0..cnt.min(4096) {
                                let x = (rd_i16(off + 8 + k * 4).unwrap_or(0) as f64) - win_org.0;
                                let y = (rd_i16(off + 10 + k * 4).unwrap_or(0) as f64) - win_org.1;
                                pts.push([x, -y]);
                            }
                            if pts.len() >= 2 {
                                polylines.push((pts, closed, pen_color));
                            }
                        }
                    }
                    0x0521 if rec_bytes >= 12 => {
                        // META_TEXTOUT: len (u16), string bytes, pad to even, y (i16), x (i16)
                        let n = rd_u16(off + 6).unwrap_or(0) as usize;
                        let str_end = 8 + n;
                        let xy_off = 8 + ((n + 1) & !1);
                        if n > 0 && xy_off + 4 <= rec_bytes {
                            let txt = encoding_rs::GB18030
                                .decode(&data[off + 8..off + str_end])
                                .0
                                .trim()
                                .to_string();
                            let y = (rd_i16(off + xy_off).unwrap_or(0) as f64) - win_org.1;
                            let x = (rd_i16(off + xy_off + 2).unwrap_or(0) as f64) - win_org.0;
                            if !txt.is_empty() {
                                texts.push((txt, [x, -y], font_h, text_color));
                            }
                        }
                    }
                    0x061D if rec_bytes >= 18 => {
                        // META_PATBLT: rop(4), height(2), width(2), y(2), x(2)
                        let rop = rd_u32(off + 6).unwrap_or(0);
                        let cy = rd_i16(off + 10).unwrap_or(0).abs() as f64;
                        let cx = rd_i16(off + 12).unwrap_or(0).abs() as f64;
                        let dy = (rd_i16(off + 14).unwrap_or(0) as f64) - win_org.1;
                        let dx = (rd_i16(off + 16).unwrap_or(0) as f64) - win_org.0;
                        let draw_col = if rop == 0x0000_0042 {
                            Some([0u8, 0, 0])
                        } else if rop == 0x00F0_0021 && !brush_null && brush_color != [255, 255, 255] {
                            Some(brush_color)
                        } else {
                            None
                        };
                        if let Some(col) = draw_col {
                            if cx >= 2.0 && cy <= 3.0 {
                                polylines.push((vec![[dx, -dy], [dx + cx, -dy]], false, col));
                            } else if cy >= 2.0 && cx <= 3.0 {
                                polylines.push((vec![[dx, -dy], [dx, -(dy + cy)]], false, col));
                            }
                        }
                    }
                    _ => {}
                }
            }
            0x012D if rec_bytes >= 8 => {
                // META_SELECTOBJECT
                let idx = rd_u16(off + 6).unwrap_or(0) as usize;
                if let Some(Some(obj)) = objs.get(idx) {
                    match obj {
                        WmfGdiObj::Pen { is_null, color } => {
                            pen_null = *is_null;
                            pen_color = *color;
                        }
                        WmfGdiObj::Brush { is_null, color } => {
                            brush_null = *is_null;
                            brush_color = *color;
                        }
                        WmfGdiObj::Font { height } => font_h = *height,
                        WmfGdiObj::Other => {}
                    }
                }
            }
            0x0142 => {
                // META_DIBCREATEPATTERNBRUSH
                insert_wmf_obj(&mut objs, WmfGdiObj::Other);
            }
            0x0940 | 0x0922 if rec_bytes == 24 => {
                // Form-2 META_DIBBITBLT / META_BITBLT (no DIB): rop(4), srcY, srcX, reserved, cy, cx, dy, dx
                let rop = rd_u32(off + 6).unwrap_or(0);
                let cy = rd_i16(off + 16).unwrap_or(0).abs() as f64;
                let cx = rd_i16(off + 18).unwrap_or(0).abs() as f64;
                let dy = (rd_i16(off + 20).unwrap_or(0) as f64) - win_org.1;
                let dx = (rd_i16(off + 22).unwrap_or(0) as f64) - win_org.0;
                let draw_col = if rop == 0x0000_0042 {
                    Some([0u8, 0, 0])
                } else if rop == 0x00F0_0021 && !brush_null && brush_color != [255, 255, 255] {
                    Some(brush_color)
                } else {
                    None
                };
                if let Some(col) = draw_col {
                    if cx >= 2.0 && cy <= 3.0 {
                        polylines.push((vec![[dx, -dy], [dx + cx, -dy]], false, col));
                    } else if cy >= 2.0 && cx <= 3.0 {
                        polylines.push((vec![[dx, -dy], [dx, -(dy + cy)]], false, col));
                    }
                }
            }
            0x0A32 if rec_bytes >= 14 => {
                // META_EXTTEXTOUT: y (i16), x (i16), n (u16), fwOpts (u16), optional rect, string
                let y = (rd_i16(off + 6).unwrap_or(0) as f64) - win_org.1;
                let x = (rd_i16(off + 8).unwrap_or(0) as f64) - win_org.0;
                let n = rd_u16(off + 10).unwrap_or(0) as usize;
                let opts = rd_u16(off + 12).unwrap_or(0);
                // ETO_GLYPH_INDEX (0x0010): glyph indices rather than character codes.
                if (opts & 0x0010) != 0 {
                    off += rec_bytes;
                    continue;
                }
                let str_start = off + if (opts & 0x0006) != 0 { 22 } else { 14 };
                if n > 0 && str_start + n <= off + rec_bytes {
                    let txt = encoding_rs::GB18030
                        .decode(&data[str_start..str_start + n])
                        .0
                        .trim()
                        .to_string();
                    if !txt.is_empty() {
                        texts.push((txt, [x, -y], font_h, text_color));
                    }
                }
            }
            _ => {}
        }
        off += rec_bytes;
    }
    let _ = win_ext_y;
    finish_ole_vector_cmds(None, polylines, texts)
}

fn format_excel_num(v: f64) -> String {
    if !v.is_finite() {
        return String::new();
    }
    if (v - v.round()).abs() < 1e-9 && v.abs() < 1e15 {
        format!("{}", v.round() as i64)
    } else {
        // Round to 6 decimals first to eliminate IEEE-754 noise like 295.78500000000003
        let s = format!("{v:.6}");
        let t = s.trim_end_matches('0').trim_end_matches('.');
        if t == "-0" {
            "0".to_string()
        } else {
            t.to_string()
        }
    }
}

// ---------------------------------------------------------------------------
// Unit Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{build_layer_states, resolve_active_layout, GridCellItem};
    use acadrust::compound_file::BinaryRecord;
    use acadrust::entities::Ole2Frame;
    use acadrust::Vector3;
    use std::io::Write;

    fn make_text_item(cx: f64, cy: f64, text: &str) -> TextItem {
        TextItem {
            x: cx,
            y: cy,
            cx,
            cy,
            text: text.to_string(),
            etype: "TEXT".to_string(),
            layer: "0".to_string(),
            aci: 7,
            height: 3.0,
            handle: None,
            visual_bbox: None,
            ..Default::default()
        }
    }

    fn make_grid_table(bbox: [f64; 4], grid: Vec<Vec<&str>>, title: Option<&str>) -> GridTableItem {
        let row_count = grid.len();
        let col_count = grid.first().map(|r| r.len()).unwrap_or(0);
        let grid_owned: Vec<Vec<String>> = grid
            .into_iter()
            .map(|r| r.into_iter().map(|s| s.to_string()).collect())
            .collect();
        let rows = grid_to_row_strings(&grid_owned);
        GridTableItem {
            source: "line_grid",
            table_title: title.map(|s| s.to_string()),
            bbox,
            row_count,
            col_count,
            cell_count: row_count * col_count,
            rows,
            grid: grid_owned,
            cells: vec![GridCellItem {
                r0: 0,
                c0: 0,
                rowspan: 1,
                colspan: 1,
                text: String::new(),
                area_ratio: 0.0,
            }],
            handle: None,
            space: None,
            angle_deg: None,
            table_style: None,
        }
    }

    /// Build a valid ZIP archive in memory using `zip::ZipWriter`.
    fn build_zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut cursor = Cursor::new(Vec::new());
        {
            let mut zw = ZipWriter::new(&mut cursor);
            let opts = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
            for &(name, raw) in entries {
                zw.start_file(name, opts).unwrap();
                zw.write_all(raw).unwrap();
            }
            zw.finish().unwrap();
        }
        cursor.into_inner()
    }

    /// Wrap a raw BIFF8 Workbook stream inside a valid OLE2 CFB container via `acadrust::compound_file`.
    fn wrap_biff8_in_cfb(workbook_stream: &[u8]) -> Vec<u8> {
        use acadrust::compound_file::{
            BinaryRecord, CompoundEntry, CompoundFile, CompoundStorage, CompoundStream,
            CompoundStreamContent,
        };
        let mut root = CompoundStorage::root();
        root.entries.push(CompoundEntry::Stream(CompoundStream {
            name: "Workbook".to_string(),
            class_id: [0; 16],
            state_bits: 0,
            creation_time: 0,
            modified_time: 0,
            content: CompoundStreamContent::Binary(BinaryRecord::split(workbook_stream, 4096)),
        }));
        CompoundFile {
            root,
            ..CompoundFile::default()
        }
        .encode()
    }

    #[test]
    fn test_diagonal_header_single_and_double() {
        let tbl = make_grid_table([0.0, 0.0, 100.0, 40.0], vec![vec!["", "A"], vec!["1", "2"]], None);
        let segs_1 = vec![((0.0, 40.0), (20.0, 20.0))];
        let texts_1 = vec![
            make_text_item(15.0, 35.0, "Spec"),
            make_text_item(5.0, 24.0, "Item"),
        ];
        let info1 = detect_diagonal_header_from_segments(&tbl, (0.0, 20.0, 20.0, 40.0), &segs_1, &texts_1)
            .expect("single diagonal");
        assert_eq!(info1.row_axis, "Item");
        assert_eq!(info1.col_axis, "Spec");
        assert_eq!(info1.mid_axis, None);
        assert_eq!(info1.formatted, "Item/Spec");

        let segs_2 = vec![((0.0, 40.0), (20.0, 30.0)), ((0.0, 40.0), (10.0, 20.0))];
        let texts_2 = vec![
            make_text_item(16.0, 36.0, "Model"),
            make_text_item(12.0, 28.0, "Unit"),
            make_text_item(4.0, 24.0, "No"),
        ];
        let info2 = detect_diagonal_header_from_segments(&tbl, (0.0, 20.0, 20.0, 40.0), &segs_2, &texts_2)
            .expect("double diagonal");
        assert_eq!(info2.row_axis, "No");
        assert_eq!(info2.mid_axis.as_deref(), Some("Unit"));
        assert_eq!(info2.col_axis, "Model");
        assert_eq!(info2.formatted, "No/Unit/Model");
    }

    #[test]
    fn test_diagonal_headers_from_scene_rtree_minsert_wipeout_and_rotation() {
        use acadrust::entities::{Insert, Line, Wipeout};
        use acadrust::tables::BlockRecord;
        use acadrust::Vector2;

        let mut doc = CadDocument::new();

        // 1. Block containing a 2x2 table [0..20]x[0..20] with top-left corner diagonal (0,20)-(10,10).
        let mut br = BlockRecord::new("DIAG_TBL_BLK");
        let br_h = doc.allocate_handle();
        br.handle = br_h;
        doc.block_records.add(br).unwrap();
        for (x0, y0, x1, y1) in [
            (0.0, 0.0, 20.0, 0.0),
            (20.0, 0.0, 20.0, 20.0),
            (20.0, 20.0, 0.0, 20.0),
            (0.0, 20.0, 0.0, 0.0),
            (10.0, 0.0, 10.0, 20.0),
            (0.0, 10.0, 20.0, 10.0),
            (0.0, 20.0, 10.0, 10.0),
        ] {
            let mut ln = Line::from_coords(x0, y0, 0.0, x1, y1, 0.0);
            ln.common.owner_handle = br_h;
            doc.add_entity(EntityType::Line(ln)).unwrap();
        }

        // 15 x 20 = 300 MINSERT cells (> old 256 truncation ceiling).
        let mut ins = Insert::new("DIAG_TBL_BLK", Vector3::new(0.0, 0.0, 0.0));
        ins.row_count = 15;
        ins.column_count = 20;
        ins.row_spacing = 30.0;
        ins.column_spacing = 30.0;
        doc.add_entity(EntityType::Insert(Box::new(ins))).unwrap();

        // 2. Standalone table [1000..1040]x[0..40] whose diagonal is hidden behind a WIPEOUT.
        for (x0, y0, x1, y1) in [
            (1000.0, 0.0, 1040.0, 0.0),
            (1040.0, 0.0, 1040.0, 40.0),
            (1040.0, 40.0, 1000.0, 40.0),
            (1000.0, 40.0, 1000.0, 0.0),
            (1020.0, 0.0, 1020.0, 40.0),
            (1000.0, 20.0, 1040.0, 20.0),
            (1000.0, 40.0, 1020.0, 20.0),
        ] {
            doc.add_entity(EntityType::Line(Line::from_coords(x0, y0, 0.0, x1, y1, 0.0)))
                .unwrap();
        }
        let wipe_ring = [
            Vector2::new(995.0, -5.0),
            Vector2::new(1045.0, -5.0),
            Vector2::new(1045.0, 45.0),
            Vector2::new(995.0, 45.0),
            Vector2::new(995.0, -5.0),
        ];
        doc.add_entity(EntityType::Wipeout(Box::new(Wipeout::polygonal(&wipe_ring, 0.0))))
            .unwrap();

        let scene =
            crate::scene_ir::build_normalized_scene_with_opts(&doc, None, "Model", false, &[])
                .unwrap();
        assert_eq!(scene.block_instances.len(), 300);

        let tbl_first = make_grid_table([0.0, 0.0, 20.0, 20.0], vec![vec!["", "A"], vec!["1", "2"]], None);
        // Cell (row=14, col=19) sits at [19*30 .. 19*30+20] x [14*30 .. 14*30+20] = [570..590]x[420..440].
        let tbl_300th = make_grid_table(
            [570.0, 420.0, 590.0, 440.0],
            vec![vec!["", "A"], vec!["1", "2"]],
            None,
        );
        let tbl_masked = make_grid_table(
            [1000.0, 0.0, 1040.0, 40.0],
            vec![vec!["", "A"], vec!["1", "2"]],
            None,
        );
        let tables = [tbl_first, tbl_300th, tbl_masked];
        let texts = vec![
            make_text_item(8.0, 18.0, "Spec"),
            make_text_item(2.0, 12.0, "Item"),
            make_text_item(578.0, 438.0, "Col300"),
            make_text_item(572.0, 432.0, "Row300"),
            make_text_item(1015.0, 35.0, "HiddenCol"),
            make_text_item(1005.0, 24.0, "HiddenRow"),
        ];

        let hits = detect_all_diagonal_headers_from_scene(&scene, &tables, &texts, false, 1.0, 0.0);
        assert_eq!(hits.len(), 2, "expected first + 300th cell, excluding wipeout-masked table");
        assert_eq!(hits[0].0, 0);
        assert_eq!(hits[0].1.formatted, "Item/Spec");
        assert_eq!(hits[1].0, 1);
        assert_eq!(hits[1].1.formatted, "Row300/Col300");

        // Backward-compatible wrapper must share the exact same single-build fastpath result.
        let ls = build_layer_states(&doc);
        let (_, _, ents, _) = resolve_active_layout(&doc, "Model", &ls).unwrap();
        let compat_hits =
            detect_all_diagonal_headers_rs(&doc, &ents, &tables, &texts, false, 1.0, 0.0);
        assert_eq!(compat_hits, hits);

        // 3. Coordinate alignment when caller table frame is rotated +90 deg relative to scene WCS.
        // Inverse of (x, y) -> (-y, x) maps upright [0..20]x[0..20] to WCS [0..20]x[-20..0].
        let mut rot_doc = CadDocument::new();
        for (u0, v0, u1, v1) in [
            (0.0, 0.0, 20.0, 0.0),
            (20.0, 0.0, 20.0, 20.0),
            (20.0, 20.0, 0.0, 20.0),
            (0.0, 20.0, 0.0, 0.0),
            (10.0, 0.0, 10.0, 20.0),
            (0.0, 10.0, 20.0, 10.0),
            (0.0, 20.0, 10.0, 10.0),
        ] {
            rot_doc
                .add_entity(EntityType::Line(Line::from_coords(
                    v0, -u0, 0.0, v1, -u1, 0.0,
                )))
                .unwrap();
        }
        let rot_scene =
            crate::scene_ir::build_normalized_scene_with_opts(&rot_doc, None, "Model", false, &[])
                .unwrap();
        let rot_info = detect_diagonal_headers_from_scene(
            &rot_scene,
            &tables[0],
            &texts[..2],
            true,
            0.0,
            1.0,
        )
        .expect("rotated table frame must align cleanly with unrotated scene.entity_rtree");
        assert_eq!(rot_info.formatted, "Item/Spec");
    }

    #[test]
    fn test_stitch_never_uses_another_viewport_as_a_bridge() {
        let chunk = |x, space: Option<&str>| {
            let mut table = make_grid_table(
                [x, 0.0, x + 100.0, 60.0],
                vec![vec!["ID", "Type", "Qty"], vec!["1", "Beam", "2"]],
                None,
            );
            table.space = space.map(str::to_owned);
            table
        };
        let vp = Some("Sheet:VP2");
        for middle in [None, Some("Sheet:VP3")] {
            let tables = [chunk(0.0, vp), chunk(140.0, middle), chunk(280.0, vp)];
            assert!(stitch_split_tables_rs(&tables, &[]).is_empty());
        }
        let tables = [chunk(0.0, vp), chunk(140.0, vp), chunk(280.0, vp)];
        assert_eq!(stitch_split_tables_rs(&tables, &[])[0].part_count, 3);
    }

    #[test]
    fn test_stitch_two_column_wrapped_tables() {
        let left = make_grid_table(
            [0.0, 0.0, 100.0, 200.0],
            vec![
                vec!["ID", "Member", "Qty"],
                vec!["1", "Column", "12"],
                vec!["2", "Beam", "24"],
            ],
            Some("Rebar Schedule"),
        );
        let right = make_grid_table(
            [120.0, 20.0, 220.0, 205.0],
            vec![
                vec!["ID", "Member", "Qty"],
                vec!["3", "ShearWall", "8"],
            ],
            None,
        );
        let unrelated = make_grid_table(
            [300.0, 0.0, 400.0, 200.0],
            vec![
                vec!["Floor", "Elev", "Note"],
                vec!["3.6", "0.00", "L1"],
            ],
            None,
        );

        let stitched = stitch_split_tables_rs(&[right, left, unrelated], &[]);
        assert_eq!(stitched.len(), 1);
        assert_eq!(stitched[0].table_title.as_deref(), Some("Rebar Schedule"));
        assert_eq!(stitched[0].part_count, 2);
        assert_eq!(stitched[0].row_count, 4);
        assert_eq!(stitched[0].grid[0], vec!["ID", "Member", "Qty"]);
        assert_eq!(stitched[0].grid[3], vec!["3", "ShearWall", "8"]);
    }

    #[test]
    fn worksheet_limits_skip_columns_but_stop_at_row_boundary() {
        let mut input = [(0, MAX_XLSX_COLS), (1, 0), (MAX_XLSX_ROWS, 0), (2, 0)]
            .into_iter()
            .map(|(r, c)| calamine::Cell::new((r as u32, c as u32), DataRef::Int(7)));
        let cells = scan_worksheet(|| Ok::<_, ()>(input.next()));
        assert!(cells.truncated);
        assert_eq!(cells.values, vec![(1, 0, "7".to_string())]);
        assert_eq!(input.count(), 1);
    }

    #[test]
    fn only_a_visible_active_sheet_moves_ahead_of_visible_siblings() {
        let order = |active| {
            let sheets = [SheetVisible::Hidden, SheetVisible::Visible, SheetVisible::Visible]
                .into_iter()
                .enumerate()
                .map(|(i, visible)| calamine::Sheet {
                    name: i.to_string(),
                    typ: calamine::SheetType::WorkSheet,
                    visible,
                })
                .collect();
            read_ooxml_sheets(sheets, active, |name| {
                let cells = WorksheetCells {
                    values: vec![(0, 0, name.to_owned())],
                    truncated: false,
                };
                Some((cells, Vec::new()))
            })
            .into_iter()
            .map(|sheet| sheet.sheet_name.unwrap())
            .collect::<Vec<_>>()
        };
        assert_eq!(order(None), ["1", "2", "0"]);
        assert_eq!(order(Some(0)), ["1", "2", "0"]);
        assert_eq!(order(Some(2)), ["2", "1", "0"]);
    }

    #[test]
    fn test_ole_xlsx_workbook_rels_reordered_sheets_not_swapped() {
        let wb_xml = br#"<?xml version="1.0" encoding="UTF-8"?>
<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">
  <sheets>
    <sheet name="SummaryTab" sheetId="2" r:id="rId2"/>
    <sheet name="DetailTab" sheetId="1" r:id="rId1"/>
  </sheets>
</workbook>"#;
        let rels_xml = br#"<?xml version="1.0" encoding="UTF-8"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/>
  <Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet2.xml"/>
</Relationships>"#;
        let s1_xml = br#"<?xml version="1.0" encoding="UTF-8"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1" t="inlineStr"><is><t>REAL_DETAIL_DATA</t></is></c></row></sheetData></worksheet>"#;
        let s2_xml = br#"<?xml version="1.0" encoding="UTF-8"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1" t="inlineStr"><is><t>REAL_SUMMARY_DATA</t></is></c></row></sheetData></worksheet>"#;

        let xlsx = build_zip(&[
            ("xl/workbook.xml", wb_xml),
            ("xl/_rels/workbook.xml.rels", rels_xml),
            ("xl/worksheets/sheet1.xml", s1_xml),
            ("xl/worksheets/sheet2.xml", s2_xml),
        ]);
        let sheets = extract_spreadsheets_from_bytes(&xlsx);
        assert_eq!(sheets.len(), 2);
        assert_eq!(sheets[0].1.as_deref(), Some("SummaryTab"));
        assert_eq!(sheets[0].2, vec![vec!["REAL_SUMMARY_DATA"]]);
        assert_eq!(sheets[1].1.as_deref(), Some("DetailTab"));
        assert_eq!(sheets[1].2, vec![vec!["REAL_DETAIL_DATA"]]);
    }

    #[test]
    fn test_ole_xlsx_zip_extraction_and_metafile_fallback() {
        let sst_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<sst xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" count="3" uniqueCount="3">
  <si><t>Member</t></si>
  <si><t>Qty</t></si>
  <si><t>C30 Column</t></si>
</sst>"#;
        let sheet1_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
  <sheetData>
    <row r="1">
      <c r="A1" t="s"><v>0</v></c>
      <c r="B1" t="s"><v>1</v></c>
    </row>
    <row r="2">
      <c r="A2" t="s"><v>2</v></c>
      <c r="B2"><v>48</v></c>
    </row>
  </sheetData>
</worksheet>"#;

        let xlsx = build_zip(&[
            ("xl/sharedStrings.xml", sst_xml.as_bytes()),
            ("xl/worksheets/sheet1.xml", sheet1_xml.as_bytes()),
        ]);

        let mut doc = CadDocument::new();

        let mut ole_ok = Ole2Frame::new();
        ole_ok.source_application = "Excel.Sheet.12".to_string();
        ole_ok.upper_left_corner = Vector3::new(0.0, 50.0, 0.0);
        ole_ok.lower_right_corner = Vector3::new(100.0, 0.0, 0.0);
        ole_ok.storage.leading_records = vec![BinaryRecord {
            sequence: 0,
            data: xlsx,
        }];
        doc.add_entity(EntityType::Ole2Frame(Box::new(ole_ok))).unwrap();

        let mut ole_meta = Ole2Frame::new();
        ole_meta.source_application = "StaticMetafile".to_string();
        ole_meta.ole_object_type = OleObjectType::Static;
        ole_meta.upper_left_corner = Vector3::new(200.0, 50.0, 0.0);
        ole_meta.lower_right_corner = Vector3::new(260.0, 10.0, 0.0);
        doc.add_entity(EntityType::Ole2Frame(Box::new(ole_meta))).unwrap();

        let items = extract_ole_tables_rs(&doc);
        assert_eq!(items.len(), 2);

        let ok = &items[0];
        assert!(ok.extracted);
        assert_eq!(ok.kind, "xlsx");
        assert_eq!(ok.sheet_name.as_deref(), Some("sheet1"));
        assert_eq!(ok.row_count, 2);
        assert_eq!(ok.col_count, 2);
        assert_eq!(ok.grid[0], vec!["Member", "Qty"]);
        assert_eq!(ok.grid[1], vec!["C30 Column", "48"]);

        let fallback = &items[1];
        assert!(!fallback.extracted);
        assert_eq!(fallback.kind, "metafile_or_linked");
        assert!(fallback.grid.is_empty());
    }

    #[test]
    fn test_biff8_cfb_workbook_and_merges_via_calamine() {
        let mut wb = Vec::new();
        let push_rec = |buf: &mut Vec<u8>, op: u16, payload: &[u8]| {
            buf.extend_from_slice(&op.to_le_bytes());
            buf.extend_from_slice(&(payload.len() as u16).to_le_bytes());
            buf.extend_from_slice(payload);
        };

        // Globals BOF (BIFF8, 16 bytes)
        let mut bof_wb = vec![0u8; 16];
        bof_wb[0..2].copy_from_slice(&0x0600u16.to_le_bytes());
        bof_wb[2..4].copy_from_slice(&0x0005u16.to_le_bytes());
        push_rec(&mut wb, 0x0809, &bof_wb);
        // CODEPAGE (0x0042) = 1200 (UTF-16)
        push_rec(&mut wb, 0x0042, &1200u16.to_le_bytes());
        // BoundSheet (0x0085): placeholder offset patched after globals EOF
        let bs_offset_pos = wb.len() + 4;
        let mut bs = vec![0u8; 8];
        bs[6] = 4; // len("Main")
        bs[7] = 0; // compressed
        bs.extend_from_slice(b"Main");
        push_rec(&mut wb, 0x0085, &bs);
        // SST with 2 strings: "Item", "Cost"
        let mut sst = Vec::new();
        sst.extend_from_slice(&2u32.to_le_bytes());
        sst.extend_from_slice(&2u32.to_le_bytes());
        for s in ["Item", "Cost"] {
            sst.extend_from_slice(&(s.len() as u16).to_le_bytes());
            sst.push(0x00);
            sst.extend_from_slice(s.as_bytes());
        }
        push_rec(&mut wb, 0x00FC, &sst);
        push_rec(&mut wb, 0x000A, &[]);

        // Patch BoundSheet lbPlyPos to exact Worksheet BOF offset
        let ws_bof_off = wb.len() as u32;
        wb[bs_offset_pos..bs_offset_pos + 4].copy_from_slice(&ws_bof_off.to_le_bytes());

        // Worksheet BOF (BIFF8, 16 bytes)
        let mut bof_ws = vec![0u8; 16];
        bof_ws[0..2].copy_from_slice(&0x0600u16.to_le_bytes());
        bof_ws[2..4].copy_from_slice(&0x0010u16.to_le_bytes());
        push_rec(&mut wb, 0x0809, &bof_ws);
        // LABELSST (0, 0) -> "Item"
        push_rec(&mut wb, 0x00FD, &[0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        // LABELSST (0, 1) -> "Cost"
        push_rec(&mut wb, 0x00FD, &[0, 0, 1, 0, 0, 0, 1, 0, 0, 0]);
        // RK (1, 1) -> 12.34 ((1234 << 2) | 3)
        let mut rk_rec = vec![1, 0, 1, 0, 0, 0];
        let rk_val = ((1234i32 << 2) | 3) as u32;
        rk_rec.extend_from_slice(&rk_val.to_le_bytes());
        push_rec(&mut wb, 0x027E, &rk_rec);
        // MERGECELLS (0x00E5): (0,0)-(0,1)
        let mut mc = Vec::new();
        mc.extend_from_slice(&1u16.to_le_bytes());
        mc.extend_from_slice(&0u16.to_le_bytes());
        mc.extend_from_slice(&0u16.to_le_bytes());
        mc.extend_from_slice(&0u16.to_le_bytes());
        mc.extend_from_slice(&1u16.to_le_bytes());
        push_rec(&mut wb, 0x00E5, &mc);
        push_rec(&mut wb, 0x000A, &[]);

        let cfb_bytes = wrap_biff8_in_cfb(&wb);
        let sheets = extract_spreadsheets_with_merges_from_bytes_with_ctx(
            &cfb_bytes,
            &crate::decode_ctx::DocDecodeCtx::from_code_page("ANSI_936"),
        );
        assert_eq!(sheets.len(), 1);
        assert_eq!(sheets[0].kind, "biff8");
        assert_eq!(sheets[0].sheet_name.as_deref(), Some("Main"));
        assert_eq!(sheets[0].grid[0], vec!["Item", "Cost"]);
        assert_eq!(sheets[0].grid[1], vec!["", "12.34"]);
        assert_eq!(sheets[0].merges, vec![[0, 0, 0, 1]]);
    }

    #[test]
    fn test_xlsx_oom_guard_and_multisheet_and_block_ole() {
        let sheet1_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
  <sheetData>
    <row r="1"><c r="A1" t="inlineStr"><is><t>Part</t></is></c><c r="B1" t="inlineStr"><is><t>Mass</t></is></c></row>
    <row r="2"><c r="A2" t="inlineStr"><is><t>Plate</t></is></c><c r="B2"><v>42</v></c></row>
    <row r="1048576"><c r="XFD1048576"><v>999</v></c></row>
  </sheetData>
</worksheet>"#;
        let sheet2_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
  <sheetData>
    <row r="1"><c r="A1" t="inlineStr"><is><t>Sheet2Col</t></is></c></row>
    <row r="2"><c r="A2"><v>77</v></c></row>
  </sheetData>
</worksheet>"#;
        let xlsx = build_zip(&[
            ("xl/worksheets/sheet1.xml", sheet1_xml.as_bytes()),
            ("xl/worksheets/sheet2.xml", sheet2_xml.as_bytes()),
        ]);

        let mut doc = CadDocument::new();
        let mut blk = acadrust::tables::BlockRecord::new("OLE_BLK");
        let blk_h = doc.allocate_handle();
        blk.handle = blk_h;
        blk.block_entity_handle = doc.allocate_handle();
        blk.block_end_handle = doc.allocate_handle();
        doc.block_records.add(blk).unwrap();

        let mut ole = Ole2Frame::new();
        ole.source_application = "Excel.Sheet.12".to_string();
        ole.upper_left_corner = Vector3::new(0.0, 20.0, 0.0);
        ole.lower_right_corner = Vector3::new(40.0, 0.0, 0.0);
        ole.common.owner_handle = blk_h;
        ole.storage.leading_records = vec![BinaryRecord {
            sequence: 0,
            data: xlsx,
        }];
        doc.add_entity(EntityType::Ole2Frame(Box::new(ole))).unwrap();

        let ins = acadrust::entities::Insert::new("OLE_BLK", Vector3::new(100.0, 50.0, 0.0));
        doc.add_entity(EntityType::Insert(Box::new(ins))).unwrap();

        let items = extract_ole_tables_for_layout_rs(&doc, "auto", &build_layer_states(&doc));
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].sheet_name.as_deref(), Some("sheet1"));
        assert!(items[0].truncated);
        assert_eq!(items[0].grid, vec![vec!["Part", "Mass"], vec!["Plate", "42"]]);
        assert_eq!(items[0].bbox, [100.0, 50.0, 140.0, 70.0]);
        assert_eq!(items[1].sheet_name.as_deref(), Some("sheet2"));
        assert!(!items[1].truncated);
        assert_eq!(items[1].grid, vec![vec!["Sheet2Col"], vec!["77"]]);
    }

    #[test]
    fn test_stitch_tables_with_spanning_title_row() {
        let left = make_grid_table(
            [0.0, 0.0, 100.0, 200.0],
            vec![
                vec!["Material Schedule", "", ""],
                vec!["Item", "Material", "Qty"],
                vec!["1", "Steel", "10"],
            ],
            None,
        );
        let right = make_grid_table(
            [120.0, 0.0, 220.0, 200.0],
            vec![
                vec!["Material Schedule", "", ""],
                vec!["Item", "Material", "Qty"],
                vec!["2", "Bolt", "40"],
            ],
            None,
        );
        let stitched = stitch_split_tables_rs(&[left, right], &[]);
        assert_eq!(stitched.len(), 1);
        assert_eq!(stitched[0].table_title.as_deref(), Some("Material Schedule"));
        assert_eq!(stitched[0].row_count, 4);
        assert_eq!(stitched[0].grid[2], vec!["1", "Steel", "10"]);
        assert_eq!(stitched[0].grid[3], vec!["2", "Bolt", "40"]);
    }

    #[test]
    fn test_stitch_keeps_tables_with_reordered_columns_apart() {
        let chunk = |x0: f64, rows: Vec<Vec<&str>>| {
            make_grid_table([x0, 0.0, x0 + 100.0, 200.0], rows, Some("Bar Schedule"))
        };
        let left = || chunk(0.0, vec![vec!["ID", "Qty", "Length"], vec!["A", "1", "2500"]]);

        // Same labels, other order: B would read as quantity 3000 and length 2.
        let swapped = chunk(120.0, vec![vec!["ID", "Length", "Qty"], vec!["B", "3000", "2"]]);
        assert!(stitch_split_tables_rs(&[left(), swapped], &[]).is_empty());

        // An extra leading column shifts every shared label by one.
        let shifted = chunk(
            120.0,
            vec![vec!["No", "ID", "Qty", "Length"], vec!["7", "B", "2", "3000"]],
        );
        assert!(stitch_split_tables_rs(&[left(), shifted], &[]).is_empty());

        // Case, spacing and an extra trailing column keep the shared labels in place.
        let trailing = chunk(
            120.0,
            vec![vec!["id", "QTY", " Length ", "Note"], vec!["B", "2", "3000", "cut"]],
        );
        let stitched = stitch_split_tables_rs(&[left(), trailing], &[]);
        assert_eq!(stitched.len(), 1);
        assert_eq!(stitched[0].grid[2], vec!["B", "2", "3000", "cut"]);
    }

    #[test]
    fn test_stitch_compares_header_columns_without_punctuation() {
        let stitched = |left: &[&str], right: &[&str]| {
            let chunk = |x0: f64, header: &[&str]| {
                let row = vec!["1"; header.len()];
                make_grid_table([x0, 0.0, x0 + 100.0, 200.0], vec![header.to_vec(), row], None)
            };
            stitch_split_tables_rs(&[chunk(0.0, left), chunk(120.0, right)], &[]).len() == 1
        };
        let plain = ["ID", "Length", "Qty", "Unit", "Mass", "Note"];

        // `Qty.` is the label `Qty`, whether it stays in its column or not.
        assert!(stitched(&["ID", "Length", "Qty.", "Unit", "Mass", "Note"], &plain));
        assert!(!stitched(&["ID", "Qty.", "Length.", "Unit", "Mass", "Note"], &plain));

        // Labels that only differ in punctuation are still different labels.
        assert!(stitched(&["ID", "L+", "L-"], &["ID", "L+", "L-"]));
        assert!(!stitched(&["ID", "L+", "L-"], &["ID", "L-", "L+"]));

        // A repeated label is compared column by column.
        assert!(stitched(&["ID", "Size", "Size", "Qty"], &["ID", "Size", "Size", "Qty"]));
        assert!(!stitched(&["ID", "Size", "Size", "Qty"], &["ID", "Size", "Qty", "Size"]));
        assert!(!stitched(&["ID", "Size", "Size", "Qty"], &["ID", "Size", "Qty", "Qty"]));
        // Only the left cell of a merged header may carry the label.
        assert!(stitched(&["ID", "Size", "Size", "Qty"], &["ID", "Size", "", "Qty"]));
    }

    #[test]
    fn test_malformed_zip_and_cfb_no_panic() {
        assert!(parse_xlsx_sheets_with_merges(b"").is_empty());
        assert!(parse_xlsx_sheets_with_merges(b"PK\x03\x04short").is_empty());
        assert!(parse_cfb_streams(b"").is_none());
        assert!(parse_cfb_streams(b"\xD0\xCF\x11\xE0\xA1\xB1\x1A\xE1short").is_none());
    }

    #[test]
    fn test_fix_mojibake_cjk_latin1_decodes_gb18030_only_when_valid() {
        let (encoded, _, _) = encoding_rs::GB18030.encode("\u{8bbe}\u{8ba1}\u{53c2}\u{6570}\u{8868}");
        let latin1_mojibake: String = encoded.iter().map(|&b| b as char).collect();
        assert_eq!(fix_mojibake_cjk_latin1(&latin1_mojibake), latin1_mojibake);
        assert_eq!(fix_mojibake_cjk_latin1("café©"), "café©");
        let mut ctx = crate::decode_ctx::DocDecodeCtx::default_western();
        std::sync::Arc::get_mut(&mut ctx).unwrap().code_page_name = "ANSI_936".to_owned();
        assert_eq!(ctx.decode_latin1_mojibake(&latin1_mojibake), "\u{8bbe}\u{8ba1}\u{53c2}\u{6570}\u{8868}");
        assert_eq!(fix_mojibake_cjk_latin1("Plain ASCII 123"), "Plain ASCII 123");
    }

    #[test]
    fn test_xlsx_merges_and_compaction_remap() {
        let ws_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
  <sheetData>
    <row r="2">
      <c r="B2" t="inlineStr"><is><t>Header</t></is></c>
      <c r="D2" t="inlineStr"><is><t>Val</t></is></c>
    </row>
    <row r="3">
      <c r="C3"><v>10</v></c>
    </row>
    <row r="5">
      <c r="D5"><v>99</v></c>
    </row>
  </sheetData>
  <mergeCells count="1"><mergeCell ref="B2:C3"/></mergeCells>
</worksheet>"#;
        let xlsx = build_zip(&[("xl/worksheets/sheet1.xml", ws_xml.as_bytes())]);
        let parsed = parse_xlsx_sheets_with_merges(&xlsx);
        assert_eq!(parsed.len(), 1);
        let ExtractedSheet { grid, merges, truncated, .. } = &parsed[0];
        assert!(!truncated);
        assert_eq!(grid.len(), 4);
        assert_eq!(grid[0], vec!["Header", "", "Val"]);
        assert_eq!(grid[3], vec!["", "", "99"]);
        assert_eq!(merges, &vec![[0, 0, 1, 1]]);
    }

    #[test]
    fn ole_dib_metafiles_use_raster_fallback() {
        use super::ole_dib::tests::{make_emf, make_wmf};

        let mut placeable = vec![0; 22];
        placeable[..4].copy_from_slice(&0x9AC6_CDD7u32.to_le_bytes());
        placeable.extend(make_wmf(1));
        for preview in [
            OlePresentation::Emf(make_emf()),
            OlePresentation::Wmf(make_wmf(1)),
            OlePresentation::Wmf(placeable),
        ] {
            let Some(OleVisualPayload::Raster(image)) = decode_ole_presentation(preview) else {
                panic!("expected a decoded full-frame raster");
            };
            assert_eq!((image.width, image.height), (1, 1));
            assert_eq!(image.rgba_premul[3], 255);
            assert!(image.rgba_premul[2] > 0);
        }
        assert!(decode_ole_presentation(OlePresentation::Wmf(make_wmf(2))).is_none());
    }

    #[test]
    fn test_dib_headerless_wrapping_and_emf_vector_fallback() {
        let mut dib = vec![0u8; 40 + 16];
        dib[0..4].copy_from_slice(&40u32.to_le_bytes());
        dib[4..8].copy_from_slice(&2i32.to_le_bytes());
        dib[8..12].copy_from_slice(&2i32.to_le_bytes());
        dib[12..14].copy_from_slice(&1u16.to_le_bytes());
        dib[14..16].copy_from_slice(&24u16.to_le_bytes());
        dib[40] = 0;
        dib[41] = 255;
        dib[42] = 0;
        let dec = crate::rich_ir::raster_vpclip::decode_raster_image_from_bytes(
            &dib,
            PathBuf::from("test_dib"),
            None,
        )
        .expect("headerless DIB should wrap into BMP and decode");
        assert_eq!((dec.width, dec.height), (2, 2));

        let mut emf = vec![0u8; 88];
        emf[0..4].copy_from_slice(&1u32.to_le_bytes());
        emf[4..8].copy_from_slice(&88u32.to_le_bytes());
        emf[8..12].copy_from_slice(&0i32.to_le_bytes());
        emf[12..16].copy_from_slice(&0i32.to_le_bytes());
        emf[16..20].copy_from_slice(&200i32.to_le_bytes());
        emf[20..24].copy_from_slice(&100i32.to_le_bytes());
        emf[40..44].copy_from_slice(b" EMF");
        emf.extend_from_slice(&43u32.to_le_bytes());
        emf.extend_from_slice(&24u32.to_le_bytes());
        emf.extend_from_slice(&10i32.to_le_bytes());
        emf.extend_from_slice(&10i32.to_le_bytes());
        emf.extend_from_slice(&190i32.to_le_bytes());
        emf.extend_from_slice(&90i32.to_le_bytes());
        let txt_rec_start = emf.len();
        emf.resize(txt_rec_start + 80, 0);
        emf[txt_rec_start..txt_rec_start + 4].copy_from_slice(&84u32.to_le_bytes());
        emf[txt_rec_start + 4..txt_rec_start + 8].copy_from_slice(&80u32.to_le_bytes());
        emf[txt_rec_start + 36..txt_rec_start + 40].copy_from_slice(&50i32.to_le_bytes());
        emf[txt_rec_start + 40..txt_rec_start + 44].copy_from_slice(&40i32.to_le_bytes());
        emf[txt_rec_start + 44..txt_rec_start + 48].copy_from_slice(&2u32.to_le_bytes());
        emf[txt_rec_start + 48..txt_rec_start + 52].copy_from_slice(&76u32.to_le_bytes());
        emf[txt_rec_start + 76..txt_rec_start + 78].copy_from_slice(&(b'O' as u16).to_le_bytes());
        emf[txt_rec_start + 78..txt_rec_start + 80].copy_from_slice(&(b'K' as u16).to_le_bytes());
        emf.extend_from_slice(&14u32.to_le_bytes());
        emf.extend_from_slice(&20u32.to_le_bytes());
        emf.extend_from_slice(&[0u8; 12]);

        let parsed = parse_emf_bytes(&emf).expect("EMF should parse into vector fallback");
        assert_eq!(parsed.polylines.len(), 1);
        assert_eq!(parsed.texts.len(), 1);
        assert_eq!(parsed.texts[0].0, "OK");
    }

    #[test]
    fn test_wmf_delete_object_slot_reuse_and_dibbitblt_table_grid_lines() {
        // Minimal Standard WMF: CreateBrush(black), Delete(0), CreatePen(black) -> reuses slot 0,
        // CreateBrush(black) -> slot 1, SelectObject(1), 0x0940 META_DIBBITBLT horiz & vert borders, 0x0A32 text
        let mut wmf = vec![0u8; 18];
        wmf[0..2].copy_from_slice(&1u16.to_le_bytes()); // memory metafile
        wmf[2..4].copy_from_slice(&9u16.to_le_bytes()); // header = 9 words (18B)
        wmf[4..6].copy_from_slice(&0x0300u16.to_le_bytes());
        let push_wmf = |buf: &mut Vec<u8>, func: u16, params: &[u8]| {
            let words = ((6 + params.len()) / 2) as u32;
            buf.extend_from_slice(&words.to_le_bytes());
            buf.extend_from_slice(&func.to_le_bytes());
            buf.extend_from_slice(params);
        };
        // CreateBrush(solid, black) -> slot 0
        push_wmf(&mut wmf, 0x02FC, &[0, 0, 0, 0, 0, 0]);
        // DeleteObject(0) -> frees slot 0
        push_wmf(&mut wmf, 0x01F0, &0u16.to_le_bytes());
        // CreatePen(solid, black) -> MUST reuse slot 0
        push_wmf(&mut wmf, 0x02FA, &[0, 0, 1, 0, 0, 0, 0, 0, 0, 0]);
        // CreateBrush(solid, black) -> slot 1
        push_wmf(&mut wmf, 0x02FC, &[0, 0, 0, 0, 0, 0]);
        // SelectObject(1)
        push_wmf(&mut wmf, 0x012D, &1u16.to_le_bytes());
        // Form-2 META_DIBBITBLT (0x0940, 24B): horiz border y=20, x=0..200
        let mut bitblt_h = Vec::new();
        bitblt_h.extend_from_slice(&0x00F0_0021u32.to_le_bytes()); // PATCOPY
        for v in [0i16, 0, 0, 1, 200, 20, 0] {
            bitblt_h.extend_from_slice(&v.to_le_bytes());
        }
        push_wmf(&mut wmf, 0x0940, &bitblt_h);
        // Vertical border x=0, y=0..100
        let mut bitblt_v = Vec::new();
        bitblt_v.extend_from_slice(&0x00F0_0021u32.to_le_bytes());
        for v in [0i16, 0, 0, 100, 1, 0, 0] {
            bitblt_v.extend_from_slice(&v.to_le_bytes());
        }
        push_wmf(&mut wmf, 0x0940, &bitblt_v);
        // META_EXTTEXTOUT (0x0A32): y=10, x=15, "CELL"
        let mut eto = Vec::new();
        eto.extend_from_slice(&10i16.to_le_bytes());
        eto.extend_from_slice(&15i16.to_le_bytes());
        eto.extend_from_slice(&4u16.to_le_bytes());
        eto.extend_from_slice(&0u16.to_le_bytes());
        eto.extend_from_slice(b"CELL");
        push_wmf(&mut wmf, 0x0A32, &eto);
        // EOF
        push_wmf(&mut wmf, 0x0000, &[]);

        let parsed = parse_wmf_bytes(&wmf).expect("WMF grid + text should parse");
        assert_eq!(parsed.polylines.len(), 2, "expected horiz + vert grid lines");
        assert_eq!(parsed.texts.len(), 1);
        assert_eq!(parsed.texts[0].0, "CELL");

        // Non-zero META_SETWINDOWORG (0x020B) must shift coordinates by -win_org
        let mut wmf_org = vec![0u8; 18];
        wmf_org[0..2].copy_from_slice(&1u16.to_le_bytes());
        wmf_org[2..4].copy_from_slice(&9u16.to_le_bytes());
        wmf_org[4..6].copy_from_slice(&0x0300u16.to_le_bytes());
        // META_SETWINDOWORG(y_org=100, x_org=50)
        let mut org_p = Vec::new();
        org_p.extend_from_slice(&100i16.to_le_bytes());
        org_p.extend_from_slice(&50i16.to_le_bytes());
        push_wmf(&mut wmf_org, 0x020B, &org_p);
        let mut eto2 = Vec::new();
        eto2.extend_from_slice(&120i16.to_le_bytes()); // y=120 -> 20
        eto2.extend_from_slice(&80i16.to_le_bytes());  // x=80 -> 30
        eto2.extend_from_slice(&2u16.to_le_bytes());
        eto2.extend_from_slice(&0u16.to_le_bytes());
        eto2.extend_from_slice(b"OK");
        push_wmf(&mut wmf_org, 0x0A32, &eto2);
        push_wmf(&mut wmf_org, 0x0000, &[]);
        let parsed_org = parse_wmf_bytes(&wmf_org).expect("WMF with META_SETWINDOWORG should parse");
        assert_eq!(parsed_org.texts.len(), 1);
        assert!((parsed_org.texts[0].1[0] - 30.0).abs() < 1e-6);
        assert!((parsed_org.texts[0].1[1] - (-20.0)).abs() < 1e-6);
    }

    #[test]
    fn test_docx_general_ref_entities_and_xlsb_preflight() {
        // 1. quick-xml 0.42 emits `&amp;`, `&lt;`, `&quot;`, `&#x00B0;` as `Event::GeneralRef`.
        let doc_xml = br#"<?xml version="1.0" encoding="UTF-8"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:tbl>
      <w:tr>
        <w:tc><w:p><w:r><w:t>A&amp;B &lt;= 5 &quot;GB/T&quot; 90&#x00B0;</w:t></w:r></w:p></w:tc>
      </w:tr>
    </w:tbl>
  </w:body>
</w:document>"#;
        let docx_zip = build_zip(&[("word/document.xml", doc_xml.as_slice())]);
        let tables = parse_docx_zip(&docx_zip);
        assert_eq!(tables.len(), 1);
        assert_eq!(tables[0].1[0][0], "A&B <= 5 \"GB/T\" 90\u{00B0}");

        // 2. `.xlsb` preflight must detect `xl/workbook.bin` (previously dead code).
        let xlsb_zip = build_zip(&[
            ("_rels/.rels", b"<Relationships/>".as_slice()),
            ("xl/workbook.bin", b"dummy".as_slice()),
        ]);
        let pf = preflight_ooxml_zip(&xlsb_zip).expect("xlsb zip preflight");
        assert!(pf.has_root_rels);
        assert!(!pf.has_workbook_xml);
        assert!(pf.has_workbook_bin);
    }

    #[test]
    fn test_ole_tables_extracted_via_normalized_scene_and_hidden_layer_filtered() {
        use acadrust::entities::Insert;
        use acadrust::tables::{BlockRecord, Layer};

        let sheet_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
  <sheetData>
    <row r="1"><c r="A1" t="inlineStr"><is><t>Beam</t></is></c><c r="B1" t="inlineStr"><is><t>Span</t></is></c></row>
    <row r="2"><c r="A2" t="inlineStr"><is><t>B1</t></is></c><c r="B2"><v>6000</v></c></row>
  </sheetData>
</worksheet>"#;
        let xlsx = build_zip(&[("xl/worksheets/sheet1.xml", sheet_xml.as_bytes())]);

        let mut doc = CadDocument::new();
        let mut hidden_ly = Layer::new("OLE_FROZEN");
        hidden_ly.flags.frozen = true;
        doc.layers.add(hidden_ly).unwrap();

        // 1. Visible OLE inside a translated block INSERT (should be indexed in `scene.ole_frames`).
        let mut blk = BlockRecord::new("OLE_SCENE_BLK");
        let blk_h = doc.allocate_handle();
        blk.handle = blk_h;
        doc.block_records.add(blk).unwrap();

        let mut ole_vis = Ole2Frame::new();
        ole_vis.common.owner_handle = blk_h;
        ole_vis.common.layer = "0".to_string();
        ole_vis.source_application = "Excel.Sheet.12".to_string();
        ole_vis.upper_left_corner = Vector3::new(0.0, 25.0, 0.0);
        ole_vis.lower_right_corner = Vector3::new(50.0, 0.0, 0.0);
        ole_vis.storage.leading_records = vec![BinaryRecord {
            sequence: 0,
            data: xlsx.clone(),
        }];
        doc.add_entity(EntityType::Ole2Frame(Box::new(ole_vis)))
            .unwrap();

        let mut ins = Insert::new("OLE_SCENE_BLK", Vector3::new(200.0, 100.0, 0.0));
        ins.common.layer = "A-SCHED".to_string();
        doc.add_entity(EntityType::Insert(Box::new(ins))).unwrap();

        // 2. OLE on a frozen layer (must be excluded by NormalizedScene).
        let mut ole_hidden = Ole2Frame::new();
        ole_hidden.common.layer = "OLE_FROZEN".to_string();
        ole_hidden.source_application = "Excel.Sheet.12".to_string();
        ole_hidden.upper_left_corner = Vector3::new(0.0, 10.0, 0.0);
        ole_hidden.lower_right_corner = Vector3::new(10.0, 0.0, 0.0);
        ole_hidden.storage.leading_records = vec![BinaryRecord {
            sequence: 0,
            data: xlsx,
        }];
        doc.add_entity(EntityType::Ole2Frame(Box::new(ole_hidden)))
            .unwrap();

        let scene =
            crate::scene_ir::build_normalized_scene_with_opts(&doc, None, "Model", false, &[])
                .unwrap();
        assert_eq!(
            scene.ole_frames.len(),
            1,
            "NormalizedScene.ole_frames must keep visible block OLE and exclude frozen-layer OLE"
        );
        let items = extract_ole_tables_from_scene(&doc, &scene);
        assert_eq!(items.len(), 1);
        assert!(items[0].extracted);
        assert_eq!(items[0].layer, "A-SCHED");
        assert_eq!(items[0].bbox, [200.0, 100.0, 250.0, 125.0]);
        assert_eq!(
            items[0].grid,
            vec![vec!["Beam", "Span"], vec!["B1", "6000"]]
        );
    }
}
