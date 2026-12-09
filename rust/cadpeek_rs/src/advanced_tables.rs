//! Advanced engineering table extraction for `maiyulao-cad`:
//! 1. Diagonal split header detector (`斜线表头`) for corner cell `(r0=0, c0=0)`
//! 2. Multi-column wrapped long-table stitcher (`跨栏长表`)
//! 3. Embedded `OLE2FRAME` Excel (`.xlsx` ZIP OOXML + OLE2 CFB `Package` / BIFF8 `.xls`) extractor

use crate::{
    build_layer_states, entity_is_visible, ocs_xy, resolve_active_layout, rot_xy, GridTableItem,
    LayerState, NativeTableItem, TextItem,
};
use acadrust::entities::OleObjectType;
use acadrust::{CadDocument, Entity, EntityType};
use flate2::read::DeflateDecoder;
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::io::Read;

const ZIP_LOCAL_SIG: [u8; 4] = [0x50, 0x4B, 0x03, 0x04];
const ZIP_CD_SIG: [u8; 4] = [0x50, 0x4B, 0x01, 0x02];
const ZIP_EOCD_SIG: [u8; 4] = [0x50, 0x4B, 0x05, 0x06];
const CFB_MAGIC: [u8; 8] = [0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1];
const CFB_END_OF_CHAIN: u32 = 0xFFFF_FFFE;
const CFB_DIFAT_SECTOR: u32 = 0xFFFF_FFFC;
const MAX_ZIP_UNCOMPRESSED: usize = 64 * 1024 * 1024;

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

/// Detect diagonal split headers (`斜线表头`) inside a `GridTableItem`'s `(0, 0)` corner cell.
///
/// Scans non-orthogonal `LINE` / `LWPOLYLINE` / `POLYLINE2D` segments (including nested `INSERT`
/// blocks) inside the table's top-left cell, classifies texts inside `(0, 0)` by signed cross
/// product against 1 or 2 diagonal lines, and returns `Some(DiagonalHeaderInfo)` when split.
pub fn detect_diagonal_headers_rs(
    doc: &CadDocument,
    ents: &[&EntityType],
    table: &GridTableItem,
    texts: &[TextItem],
    do_rot: bool,
    cos_a: f64,
    sin_a: f64,
) -> Option<DiagonalHeaderInfo> {
    let layer_states = build_layer_states(doc);
    detect_diagonal_headers_with_layers(
        doc,
        ents,
        &layer_states,
        table,
        texts,
        do_rot,
        cos_a,
        sin_a,
    )
}

/// Batch variant of [`detect_diagonal_headers_rs`] scanning all `GridTableItem`s on a sheet.
pub fn detect_all_diagonal_headers_rs(
    doc: &CadDocument,
    ents: &[&EntityType],
    tables: &[GridTableItem],
    texts: &[TextItem],
    do_rot: bool,
    cos_a: f64,
    sin_a: f64,
) -> Vec<(usize, DiagonalHeaderInfo)> {
    if tables.is_empty() {
        return Vec::new();
    }
    let layer_states = build_layer_states(doc);
    let mut out = Vec::new();
    for (idx, tbl) in tables.iter().enumerate() {
        if let Some(info) = detect_diagonal_headers_with_layers(
            doc,
            ents,
            &layer_states,
            tbl,
            texts,
            do_rot,
            cos_a,
            sin_a,
        ) {
            out.push((idx, info));
        }
    }
    out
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
    if cw < 1e-3 || ch < 1e-3 || table.row_count == 0 || table.col_count == 0 {
        return None;
    }

    let pad_x = (cw * 0.12).max(1.0);
    let pad_y = (ch * 0.12).max(1.0);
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
        let first = diagonals[0];
        let last = *diagonals.last().unwrap();
        diagonals = vec![first, last];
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

#[allow(clippy::too_many_arguments)]
fn detect_diagonal_headers_with_layers(
    doc: &CadDocument,
    ents: &[&EntityType],
    layer_states: &HashMap<String, LayerState>,
    table: &GridTableItem,
    texts: &[TextItem],
    do_rot: bool,
    cos_a: f64,
    sin_a: f64,
) -> Option<DiagonalHeaderInfo> {
    if table.row_count < 2 || table.col_count < 2 {
        return None;
    }
    let [tx0, ty0, tx1, ty1] = table.bbox;
    let tw = (tx1 - tx0).abs();
    let th = (ty1 - ty0).abs();
    if tw < 1e-3 || th < 1e-3 {
        return None;
    }

    let pad = (tw.min(th) * 0.03).clamp(1.0, 20.0);
    let mut segs = Vec::new();
    for &e in ents {
        collect_segments_in_bbox(
            doc,
            e,
            layer_states,
            0.0,
            0.0,
            1.0,
            1.0,
            1.0,
            0.0,
            do_rot,
            cos_a,
            sin_a,
            0,
            (tx0 - pad, ty0 - pad, tx1 + pad, ty1 + pad),
            &mut segs,
        );
    }
    if segs.is_empty() {
        return None;
    }

    let cell_bbox = infer_corner_cell_bbox(table, &segs);
    detect_diagonal_header_from_segments(table, cell_bbox, &segs, texts)
}

fn infer_corner_cell_bbox(
    table: &GridTableItem,
    segs: &[((f64, f64), (f64, f64))],
) -> (f64, f64, f64, f64) {
    let [tx0, ty0, tx1, ty1] = table.bbox;
    let tw = (tx1 - tx0).max(1e-3);
    let th = (ty1 - ty0).max(1e-3);
    let min_cw = tw / (table.col_count.max(1) as f64) * 0.25;
    let min_ch = th / (table.row_count.max(1) as f64) * 0.25;
    let edge_tol = (tw.min(th) * 0.02).clamp(0.5, 10.0);

    // Nearest vertical grid line to the right of tx0 touching the top row
    let mut cx1_cand: Option<f64> = None;
    // Nearest horizontal grid line below ty1 touching the left column
    let mut cy0_cand: Option<f64> = None;

    for &(p0, p1) in segs {
        let dx = (p1.0 - p0.0).abs();
        let dy = (p1.1 - p0.1).abs();
        let len = dx.hypot(dy);
        if len < 1e-3 {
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

#[allow(clippy::too_many_arguments)]
fn collect_segments_in_bbox(
    doc: &CadDocument,
    e: &EntityType,
    layer_states: &HashMap<String, LayerState>,
    ix: f64,
    iy: f64,
    sx: f64,
    sy: f64,
    cr: f64,
    sr: f64,
    do_rot: bool,
    cos_a: f64,
    sin_a: f64,
    depth: usize,
    clip: (f64, f64, f64, f64),
    out: &mut Vec<((f64, f64), (f64, f64))>,
) {
    if depth > 3 || out.len() >= 16_384 || !entity_is_visible(e, layer_states) {
        return;
    }
    let xf = |lx: f64, ly: f64| -> (f64, f64) {
        let wx = ix + (lx * sx) * cr - (ly * sy) * sr;
        let wy = iy + (lx * sx) * sr + (ly * sy) * cr;
        if do_rot {
            rot_xy(wx, wy, cos_a, sin_a)
        } else {
            (wx, wy)
        }
    };
    let mut push_if_inside = |p0: (f64, f64), p1: (f64, f64)| {
        let smin_x = p0.0.min(p1.0);
        let smin_y = p0.1.min(p1.1);
        let smax_x = p0.0.max(p1.0);
        let smax_y = p0.1.max(p1.1);
        if smax_x < clip.0 || smin_x > clip.2 || smax_y < clip.1 || smin_y > clip.3 {
            return;
        }
        out.push((p0, p1));
    };

    match e {
        EntityType::Line(ln) => {
            push_if_inside(xf(ln.start.x, ln.start.y), xf(ln.end.x, ln.end.y));
        }
        EntityType::LwPolyline(lp) => {
            let n = lp.vertices.len();
            if n >= 2 {
                let count = if lp.is_closed { n } else { n - 1 };
                for i in 0..count {
                    let v0 = &lp.vertices[i];
                    let v1 = &lp.vertices[(i + 1) % n];
                    if v0.bulge.abs() > 0.05 {
                        continue;
                    }
                    let (ox0, oy0) = ocs_xy(lp.normal.z, v0.location.x, v0.location.y);
                    let (ox1, oy1) = ocs_xy(lp.normal.z, v1.location.x, v1.location.y);
                    push_if_inside(xf(ox0, oy0), xf(ox1, oy1));
                }
            }
        }
        EntityType::Polyline2D(p2) => {
            let n = p2.vertices.len();
            if n >= 2 {
                let count = if p2.flags.is_closed() { n } else { n - 1 };
                for i in 0..count {
                    let v0 = &p2.vertices[i];
                    let v1 = &p2.vertices[(i + 1) % n];
                    push_if_inside(xf(v0.location.x, v0.location.y), xf(v1.location.x, v1.location.y));
                }
            }
        }
        EntityType::Insert(ins) => {
            if let Some(br) = doc.block_records.get(&ins.block_name) {
                if br.entity_handles.len() <= 4000 {
                    let (oix, oiy) = ocs_xy(ins.normal.z, ins.insert_point.x, ins.insert_point.y);
                    let wx = ix + (oix * sx) * cr - (oiy * sy) * sr;
                    let wy = iy + (oix * sx) * sr + (oiy * sy) * cr;
                    let n_sx = sx * ins.x_scale();
                    let n_sy = sy * ins.y_scale();
                    let icr = ins.rotation.cos();
                    let isr = ins.rotation.sin();
                    let n_cr = cr * icr - sr * isr;
                    let n_sr = sr * icr + cr * isr;
                    for &bh in &br.entity_handles {
                        if let Some(be) = doc.get_entity(bh) {
                            collect_segments_in_bbox(
                                doc,
                                be,
                                layer_states,
                                wx,
                                wy,
                                n_sx,
                                n_sy,
                                n_cr,
                                n_sr,
                                do_rot,
                                cos_a,
                                sin_a,
                                depth + 1,
                                clip,
                                out,
                            );
                        }
                    }
                }
            }
        }
        _ => {}
    }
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
    table_title: Option<&'a str>,
    bbox: [f64; 4],
    col_count: usize,
    grid: &'a [Vec<String>],
}

/// Stitch horizontally side-by-side or vertically stacked continuation tables sharing an `R00` header.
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
    let mut parent: Vec<usize> = (0..n).collect();
    fn find(parent: &mut [usize], mut x: usize) -> usize {
        while parent[x] != x {
            parent[x] = parent[parent[x]];
            x = parent[x];
        }
        x
    }
    fn unite(parent: &mut [usize], a: usize, b: usize) {
        let ra = find(parent, a);
        let rb = find(parent, b);
        if ra != rb {
            parent[rb] = ra;
        }
    }

    for i in 0..n {
        for j in (i + 1)..n {
            if are_sibling_table_chunks(&chunks[i], &chunks[j]) {
                unite(&mut parent, i, j);
            }
        }
    }

    let mut groups: HashMap<usize, Vec<usize>> = HashMap::new();
    for i in 0..n {
        groups.entry(find(&mut parent, i)).or_default().push(i);
    }

    let mut out = Vec::new();
    for (_, mut idxs) in groups {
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
                table_title = ch.table_title.map(|s| s.to_string());
            }
            let start_row = if pos == 0 { 0 } else { 1 };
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

    out.sort_by(|a, b| {
        b.part_bboxes[0][3]
            .total_cmp(&a.part_bboxes[0][3])
            .then_with(|| a.part_bboxes[0][0].total_cmp(&b.part_bboxes[0][0]))
    });
    out
}

fn are_sibling_table_chunks(a: &TableChunk<'_>, b: &TableChunk<'_>) -> bool {
    let col_diff = (a.col_count as isize - b.col_count as isize).abs();
    if col_diff > 1 {
        return false;
    }
    let Some(r0_a) = a.grid.first() else {
        return false;
    };
    let Some(r0_b) = b.grid.first() else {
        return false;
    };
    if header_jaccard_similarity(r0_a, r0_b) < 0.75 {
        return false;
    }

    let [ax0, ay0, ax1, ay1] = a.bbox;
    let [bx0, by0, bx1, by1] = b.bbox;
    let aw = (ax1 - ax0).abs().max(1.0);
    let ah = (ay1 - ay0).abs().max(1.0);
    let bw = (bx1 - bx0).abs().max(1.0);
    let bh = (by1 - by0).abs().max(1.0);
    let max_w = aw.max(bw);
    let max_h = ah.max(bh);

    // Horizontal side-by-side: aligned top ymax within 15% of table height, disjoint X intervals
    let h_aligned = (ay1 - by1).abs() <= 0.15 * max_h;
    let x_disjoint = ax1 <= bx0 + 0.05 * max_w || bx1 <= ax0 + 0.05 * max_w;
    if h_aligned && x_disjoint {
        return true;
    }

    // Vertical stacked: aligned left/right edges within 15% of width, disjoint Y intervals
    let v_aligned = (ax0 - bx0).abs() <= 0.15 * max_w && (ax1 - bx1).abs() <= 0.15 * max_w;
    let y_disjoint = ay0 >= by1 - 0.05 * max_h || by0 >= ay1 - 0.05 * max_h;
    v_aligned && y_disjoint
}

fn header_jaccard_similarity(r1: &[String], r2: &[String]) -> f64 {
    let tokenize = |row: &[String]| -> HashSet<String> {
        let mut set = HashSet::new();
        for cell in row {
            let norm: String = cell
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .to_ascii_lowercase();
            if norm.is_empty() {
                continue;
            }
            set.insert(norm.clone());
            for tok in norm.split(|c: char| !c.is_alphanumeric() && !is_cjk(c)) {
                if !tok.is_empty() {
                    set.insert(tok.to_string());
                }
            }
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
    pub rows: Vec<String>,
}

/// Extract embedded Excel (`.xlsx` OOXML or OLE2 CFB `Package` / BIFF8 `.xls`) tables from every
/// `EntityType::Ole2Frame` in the active layout.
pub fn extract_ole_tables_rs(doc: &CadDocument) -> Vec<OleTableItem> {
    let layer_states = build_layer_states(doc);
    let ents: Vec<&EntityType> = match resolve_active_layout(doc, "auto", &layer_states) {
        Ok((_name, _h, list, _summaries)) => list,
        Err(_) => doc.entities().collect(),
    };

    let mut out = Vec::new();
    for e in ents {
        let EntityType::Ole2Frame(ole) = e else {
            continue;
        };
        if !entity_is_visible(e, &layer_states) {
            continue;
        }
        let bb = ole.bounding_box();
        let r2 = |v: f64| (v * 100.0).round() / 100.0;
        let bbox = [r2(bb.min.x), r2(bb.min.y), r2(bb.max.x), r2(bb.max.y)];
        let layer = ole.common.layer.clone();
        let src_app = ole.source_application.clone();

        if ole.ole_object_type == OleObjectType::Link {
            out.push(unreadable_ole_item(layer, src_app, bbox));
            continue;
        }

        let raw_payload = ole.encoded_payload();
        let payload = unwrap_ole_frame_payload(&raw_payload);
        if let Some((kind, sheet_name, grid)) = extract_spreadsheet_from_bytes(payload) {
            let col_count = grid.iter().map(|r| r.len()).max().unwrap_or(0);
            let row_count = grid.len();
            let rows = grid_to_row_strings(&grid);
            out.push(OleTableItem {
                source: "ole2frame",
                layer,
                source_application: src_app,
                bbox,
                extracted: true,
                kind,
                sheet_name,
                row_count,
                col_count,
                grid,
                rows,
            });
        } else {
            out.push(unreadable_ole_item(layer, src_app, bbox));
        }
    }
    out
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
        rows: Vec::new(),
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

/// Extract spreadsheet `(kind, sheet_name, grid)` from raw `.xlsx` ZIP or OLE2 CFB bytes.
pub fn extract_spreadsheet_from_bytes(
    data: &[u8],
) -> Option<(String, Option<String>, Vec<Vec<String>>)> {
    if data.starts_with(&ZIP_LOCAL_SIG) {
        let (sheet_name, grid) = parse_xlsx_bytes(data)?;
        return Some(("xlsx".to_string(), sheet_name, grid));
    }
    if data.starts_with(&CFB_MAGIC) {
        return parse_cfb_excel_bytes(data);
    }
    None
}

// ---------------------------------------------------------------------------
// Case 1: Pure-Rust minimal ZIP + .xlsx OOXML Reader
// ---------------------------------------------------------------------------

/// Parse an in-memory `.xlsx` ZIP payload into `(sheet_name, grid)`.
pub fn parse_xlsx_bytes(zip_bytes: &[u8]) -> Option<(Option<String>, Vec<Vec<String>>)> {
    let files = read_zip_entries(zip_bytes);
    if files.is_empty() {
        return None;
    }

    let shared_strings = files
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("xl/sharedstrings.xml"))
        .map(|(_, bytes)| parse_shared_strings_xml(&String::from_utf8_lossy(bytes)))
        .unwrap_or_default();

    let mut sheets: Vec<(&str, &[u8])> = files
        .iter()
        .filter(|(name, _)| {
            let lower = name.to_ascii_lowercase();
            lower.starts_with("xl/worksheets/sheet") && lower.ends_with(".xml")
        })
        .map(|(n, b)| (n.as_str(), b.as_slice()))
        .collect();
    sheets.sort_by(|a, b| a.0.len().cmp(&b.0.len()).then_with(|| a.0.cmp(b.0)));

    for (path, xml_bytes) in sheets {
        let grid = parse_worksheet_xml(&String::from_utf8_lossy(xml_bytes), &shared_strings);
        if !grid.is_empty() {
            let name = path
                .rsplit('/')
                .next()
                .and_then(|s| s.strip_suffix(".xml"))
                .map(|s| s.to_string());
            return Some((name, grid));
        }
    }
    None
}

fn read_zip_entries(data: &[u8]) -> Vec<(String, Vec<u8>)> {
    if let Some(entries) = read_zip_via_central_dir(data) {
        if !entries.is_empty() {
            return entries;
        }
    }
    read_zip_via_local_headers(data)
}

fn read_zip_via_central_dir(data: &[u8]) -> Option<Vec<(String, Vec<u8>)>> {
    if data.len() < 22 {
        return None;
    }
    let min_off = data.len().saturating_sub(65_557);
    let mut eocd_pos = None;
    for pos in (min_off..=data.len() - 22).rev() {
        if data[pos..pos + 4] == ZIP_EOCD_SIG {
            eocd_pos = Some(pos);
            break;
        }
    }
    let eocd = eocd_pos?;
    let total_entries = u16::from_le_bytes([data[eocd + 10], data[eocd + 11]]) as usize;
    let cd_size = u32::from_le_bytes(data[eocd + 12..eocd + 16].try_into().ok()?) as usize;
    let cd_offset = u32::from_le_bytes(data[eocd + 16..eocd + 20].try_into().ok()?) as usize;
    if cd_offset.saturating_add(cd_size) > data.len() {
        return None;
    }

    let mut out = Vec::new();
    let mut off = cd_offset;
    for _ in 0..total_entries {
        if off + 46 > data.len() || data[off..off + 4] != ZIP_CD_SIG {
            break;
        }
        let method = u16::from_le_bytes([data[off + 10], data[off + 11]]);
        let comp_size = u32::from_le_bytes(data[off + 20..off + 24].try_into().ok()?) as usize;
        let uncomp_size = u32::from_le_bytes(data[off + 24..off + 28].try_into().ok()?) as usize;
        let fname_len = u16::from_le_bytes([data[off + 28], data[off + 29]]) as usize;
        let extra_len = u16::from_le_bytes([data[off + 30], data[off + 31]]) as usize;
        let comment_len = u16::from_le_bytes([data[off + 32], data[off + 33]]) as usize;
        let local_off = u32::from_le_bytes(data[off + 42..off + 46].try_into().ok()?) as usize;

        if off + 46 + fname_len > data.len() {
            break;
        }
        let fname = String::from_utf8_lossy(&data[off + 46..off + 46 + fname_len]).to_string();
        off += 46 + fname_len + extra_len + comment_len;

        if local_off + 30 > data.len() || data[local_off..local_off + 4] != ZIP_LOCAL_SIG {
            continue;
        }
        let l_fname = u16::from_le_bytes([data[local_off + 26], data[local_off + 27]]) as usize;
        let l_extra = u16::from_le_bytes([data[local_off + 28], data[local_off + 29]]) as usize;
        let payload_start = local_off + 30 + l_fname + l_extra;
        let payload_end = payload_start.saturating_add(comp_size);
        if payload_end > data.len() || uncomp_size > MAX_ZIP_UNCOMPRESSED {
            continue;
        }
        if let Some(decoded) = decompress_zip_entry(&data[payload_start..payload_end], method) {
            out.push((fname, decoded));
        }
    }
    Some(out)
}

fn read_zip_via_local_headers(data: &[u8]) -> Vec<(String, Vec<u8>)> {
    let mut out = Vec::new();
    let mut off = 0usize;
    while off + 30 <= data.len() {
        if data[off..off + 4] != ZIP_LOCAL_SIG {
            break;
        }
        let method = u16::from_le_bytes([data[off + 8], data[off + 9]]);
        let comp_size = u32::from_le_bytes([data[off + 18], data[off + 19], data[off + 20], data[off + 21]]) as usize;
        let uncomp_size = u32::from_le_bytes([data[off + 22], data[off + 23], data[off + 24], data[off + 25]]) as usize;
        let fname_len = u16::from_le_bytes([data[off + 26], data[off + 27]]) as usize;
        let extra_len = u16::from_le_bytes([data[off + 28], data[off + 29]]) as usize;
        let name_start = off + 30;
        let payload_start = name_start + fname_len + extra_len;
        let payload_end = payload_start.saturating_add(comp_size);
        if payload_end > data.len() || uncomp_size > MAX_ZIP_UNCOMPRESSED {
            break;
        }
        let fname = String::from_utf8_lossy(&data[name_start..name_start + fname_len]).to_string();
        if comp_size > 0 {
            if let Some(decoded) = decompress_zip_entry(&data[payload_start..payload_end], method) {
                out.push((fname, decoded));
            }
        }
        off = payload_end;
    }
    out
}

fn decompress_zip_entry(payload: &[u8], method: u16) -> Option<Vec<u8>> {
    match method {
        0 => Some(payload.to_vec()),
        8 => {
            let mut dec = DeflateDecoder::new(payload);
            let mut buf = Vec::new();
            dec.by_ref()
                .take((MAX_ZIP_UNCOMPRESSED + 1) as u64)
                .read_to_end(&mut buf)
                .ok()?;
            (buf.len() <= MAX_ZIP_UNCOMPRESSED).then_some(buf)
        }
        _ => None,
    }
}

fn parse_shared_strings_xml(xml: &str) -> Vec<String> {
    let mut strings = Vec::new();
    let mut pos = 0usize;
    while let Some(si_rel) = xml[pos..].find("<si") {
        let si_start = pos + si_rel;
        let Some(tag_end) = xml[si_start..].find('>') else {
            break;
        };
        let body_start = si_start + tag_end + 1;
        let Some(si_close_rel) = xml[body_start..].find("</si>") else {
            break;
        };
        let si_body = &xml[body_start..body_start + si_close_rel];
        strings.push(extract_xml_t_runs(si_body));
        pos = body_start + si_close_rel + 5;
    }
    strings
}

fn extract_xml_t_runs(fragment: &str) -> String {
    let mut out = String::new();
    let mut pos = 0usize;
    while let Some(t_rel) = fragment[pos..].find("<t") {
        let t_start = pos + t_rel;
        let Some(after_t) = fragment.as_bytes().get(t_start + 2) else {
            break;
        };
        if *after_t != b'>' && !after_t.is_ascii_whitespace() {
            pos = t_start + 2;
            continue;
        }
        let Some(gt_rel) = fragment[t_start..].find('>') else {
            break;
        };
        if gt_rel > 0 && fragment.as_bytes()[t_start + gt_rel - 1] == b'/' {
            pos = t_start + gt_rel + 1;
            continue;
        }
        let text_start = t_start + gt_rel + 1;
        let Some(end_rel) = fragment[text_start..].find("</t>") else {
            break;
        };
        out.push_str(&unescape_xml(&fragment[text_start..text_start + end_rel]));
        pos = text_start + end_rel + 4;
    }
    out
}

fn parse_worksheet_xml(xml: &str, shared_strings: &[String]) -> Vec<Vec<String>> {
    let mut cells: Vec<(usize, usize, String)> = Vec::new();
    let mut max_row = 0usize;
    let mut max_col = 0usize;
    let mut seq_row = 0usize;
    let mut pos = 0usize;

    while let Some(row_rel) = xml[pos..].find("<row") {
        let row_start = pos + row_rel;
        let Some(after) = xml.as_bytes().get(row_start + 4) else {
            break;
        };
        if *after != b'>' && !after.is_ascii_whitespace() {
            pos = row_start + 4;
            continue;
        }
        let Some(gt_rel) = xml[row_start..].find('>') else {
            break;
        };
        let row_attrs = &xml[row_start + 4..row_start + gt_rel];
        let cur_row = extract_xml_attr(row_attrs, "r")
            .and_then(|s| s.parse::<usize>().ok())
            .map(|r| r.saturating_sub(1))
            .unwrap_or(seq_row);
        seq_row = cur_row + 1;

        if gt_rel > 0 && xml.as_bytes()[row_start + gt_rel - 1] == b'/' {
            pos = row_start + gt_rel + 1;
            continue;
        }
        let body_start = row_start + gt_rel + 1;
        let Some(row_end_rel) = xml[body_start..].find("</row>") else {
            break;
        };
        let row_body = &xml[body_start..body_start + row_end_rel];
        pos = body_start + row_end_rel + 6;

        let mut c_pos = 0usize;
        let mut seq_col = 0usize;
        while let Some(c_rel) = row_body[c_pos..].find("<c") {
            let c_start = c_pos + c_rel;
            let Some(c_after) = row_body.as_bytes().get(c_start + 2) else {
                break;
            };
            if *c_after != b'>' && !c_after.is_ascii_whitespace() {
                c_pos = c_start + 2;
                continue;
            }
            let Some(c_gt_rel) = row_body[c_start..].find('>') else {
                break;
            };
            let c_attrs = &row_body[c_start + 2..c_start + c_gt_rel];
            let (r_idx, c_idx) = extract_xml_attr(c_attrs, "r")
                .and_then(parse_cell_ref)
                .unwrap_or((cur_row, seq_col));
            seq_col = c_idx + 1;

            if c_gt_rel > 0 && row_body.as_bytes()[c_start + c_gt_rel - 1] == b'/' {
                c_pos = c_start + c_gt_rel + 1;
                continue;
            }
            let c_body_start = c_start + c_gt_rel + 1;
            let Some(c_end_rel) = row_body[c_body_start..].find("</c>") else {
                break;
            };
            let c_body = &row_body[c_body_start..c_body_start + c_end_rel];
            c_pos = c_body_start + c_end_rel + 4;

            let c_type = extract_xml_attr(c_attrs, "t").unwrap_or("");
            let val = match c_type {
                "s" => extract_xml_tag_text(c_body, "v")
                    .and_then(|v| v.trim().parse::<usize>().ok())
                    .and_then(|idx| shared_strings.get(idx))
                    .cloned()
                    .unwrap_or_default(),
                "inlineStr" => extract_xml_t_runs(c_body),
                "b" => match extract_xml_tag_text(c_body, "v").as_deref() {
                    Some("1") => "TRUE".to_string(),
                    Some("0") => "FALSE".to_string(),
                    Some(other) => other.to_string(),
                    None => String::new(),
                },
                _ => extract_xml_tag_text(c_body, "v").unwrap_or_default(),
            };
            let val = val.trim().to_string();
            if !val.is_empty() {
                max_row = max_row.max(r_idx);
                max_col = max_col.max(c_idx);
                cells.push((r_idx, c_idx, val));
            }
        }
    }

    if cells.is_empty() {
        return Vec::new();
    }
    let mut grid = vec![vec![String::new(); max_col + 1]; max_row + 1];
    for (r, c, v) in cells {
        grid[r][c] = v;
    }
    while grid.last().is_some_and(|r| r.iter().all(|c| c.is_empty())) {
        grid.pop();
    }
    grid
}

fn parse_cell_ref(r: &str) -> Option<(usize, usize)> {
    let mut col = 0usize;
    let mut split = 0usize;
    for (i, ch) in r.char_indices() {
        if ch.is_ascii_alphabetic() {
            col = col * 26 + ((ch.to_ascii_uppercase() as u8 - b'A') as usize + 1);
            split = i + 1;
        } else {
            break;
        }
    }
    if col == 0 || split == 0 {
        return None;
    }
    let row = r[split..].parse::<usize>().ok()?;
    Some((row.saturating_sub(1), col - 1))
}

fn extract_xml_attr<'a>(attrs: &'a str, name: &str) -> Option<&'a str> {
    let needle = format!("{name}=");
    let pos = attrs.find(&needle)?;
    let rest = &attrs[pos + needle.len()..];
    let quote = rest.as_bytes().first().copied()?;
    if quote != b'"' && quote != b'\'' {
        return None;
    }
    let inner = &rest[1..];
    let end = inner.find(quote as char)?;
    Some(&inner[..end])
}

fn extract_xml_tag_text(xml: &str, tag: &str) -> Option<String> {
    let open = format!("<{tag}");
    let start = xml.find(&open)?;
    let gt = xml[start..].find('>')?;
    if gt > 0 && xml.as_bytes()[start + gt - 1] == b'/' {
        return Some(String::new());
    }
    let body_start = start + gt + 1;
    let close = format!("</{tag}>");
    let body_end = xml[body_start..].find(&close)?;
    Some(unescape_xml(&xml[body_start..body_start + body_end]))
}

fn unescape_xml(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut i = 0usize;
    let bytes = s.as_bytes();
    while i < bytes.len() {
        if bytes[i] == b'&' {
            if let Some(semi) = s[i..].find(';') {
                let ent = &s[i + 1..i + semi];
                let decoded = match ent {
                    "amp" => Some('&'),
                    "lt" => Some('<'),
                    "gt" => Some('>'),
                    "quot" => Some('"'),
                    "apos" => Some('\''),
                    _ if ent.starts_with("#x") || ent.starts_with("#X") => {
                        u32::from_str_radix(&ent[2..], 16).ok().and_then(char::from_u32)
                    }
                    _ if ent.starts_with('#') => {
                        ent[1..].parse::<u32>().ok().and_then(char::from_u32)
                    }
                    _ => None,
                };
                if let Some(ch) = decoded {
                    out.push(ch);
                    i += semi + 1;
                    continue;
                }
            }
        }
        let ch = s[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

// ---------------------------------------------------------------------------
// Case 2: Pure-Rust OLE2 CFB FAT Directory + Package / BIFF8 (.xls) Parser
// ---------------------------------------------------------------------------

struct CfbDirEntry {
    name: String,
    kind: u8,
    start_sector: u32,
    size: u64,
}

fn parse_cfb_excel_bytes(data: &[u8]) -> Option<(String, Option<String>, Vec<Vec<String>>)> {
    let streams = parse_cfb_streams(data)?;
    // Prefer embedded OOXML `Package` stream when present
    if let Some((_, pkg)) = streams
        .iter()
        .find(|(n, _)| n.eq_ignore_ascii_case("package"))
    {
        if pkg.starts_with(&ZIP_LOCAL_SIG) {
            if let Some((sheet, grid)) = parse_xlsx_bytes(pkg) {
                return Some(("xlsx".to_string(), sheet, grid));
            }
        }
    }
    // Otherwise check BIFF8 `Workbook` / `Book` stream
    if let Some((_, wb)) = streams
        .iter()
        .find(|(n, _)| n.eq_ignore_ascii_case("workbook") || n.eq_ignore_ascii_case("book"))
    {
        let grid = parse_biff8_workbook(wb);
        if !grid.is_empty() {
            return Some(("biff8".to_string(), None, grid));
        }
    }
    None
}

fn parse_cfb_streams(data: &[u8]) -> Option<Vec<(String, Vec<u8>)>> {
    if data.len() < 512 || data[..8] != CFB_MAGIC {
        return None;
    }
    let major = u16::from_le_bytes([data[26], data[27]]);
    let sector_shift = u16::from_le_bytes([data[30], data[31]]);
    let mini_shift = u16::from_le_bytes([data[32], data[33]]);
    if !(9..=12).contains(&sector_shift) || !(6..sector_shift).contains(&mini_shift) {
        return None;
    }
    let sector_size = 1usize << sector_shift;
    let mini_sector_size = 1usize << mini_shift;
    if data.len() < sector_size {
        return None;
    }

    let read_sector = |sec: u32| -> Option<&[u8]> {
        let off = (sec as usize + 1).checked_mul(sector_size)?;
        data.get(off..off.checked_add(sector_size)?)
    };

    let num_fat = u32::from_le_bytes(data[44..48].try_into().ok()?) as usize;
    let first_dir = u32::from_le_bytes(data[48..52].try_into().ok()?);
    let mini_cutoff = u32::from_le_bytes(data[56..60].try_into().ok()?) as u64;
    let first_minifat = u32::from_le_bytes(data[60..64].try_into().ok()?);
    let num_minifat = u32::from_le_bytes(data[64..68].try_into().ok()?) as usize;
    let mut difat_sec = u32::from_le_bytes(data[68..72].try_into().ok()?);
    let num_difat = u32::from_le_bytes(data[72..76].try_into().ok()?) as usize;

    let mut fat_sectors = Vec::new();
    for i in 0..109 {
        let off = 76 + i * 4;
        let v = u32::from_le_bytes(data[off..off + 4].try_into().ok()?);
        if v < CFB_DIFAT_SECTOR {
            fat_sectors.push(v);
        }
    }
    for _ in 0..num_difat.min(data.len() / sector_size) {
        if difat_sec >= CFB_DIFAT_SECTOR {
            break;
        }
        let buf = read_sector(difat_sec)?;
        let entries = sector_size / 4;
        for idx in 0..entries - 1 {
            let v = u32::from_le_bytes(buf[idx * 4..idx * 4 + 4].try_into().ok()?);
            if v < CFB_DIFAT_SECTOR {
                fat_sectors.push(v);
            }
        }
        difat_sec = u32::from_le_bytes(buf[(entries - 1) * 4..entries * 4].try_into().ok()?);
    }

    let mut fat = Vec::new();
    for sec in fat_sectors.into_iter().take(num_fat) {
        let buf = read_sector(sec)?;
        for chunk in buf.chunks_exact(4) {
            fat.push(u32::from_le_bytes(chunk.try_into().unwrap()));
        }
    }
    if fat.is_empty() {
        return None;
    }

    let read_fat_chain = |start: u32, max_bytes: Option<usize>| -> Vec<u8> {
        let mut out = Vec::new();
        let mut cur = start;
        let mut steps = 0usize;
        while cur < CFB_DIFAT_SECTOR && steps <= fat.len() {
            let Some(sec_bytes) = read_sector(cur) else {
                break;
            };
            out.extend_from_slice(sec_bytes);
            if let Some(limit) = max_bytes {
                if out.len() >= limit {
                    out.truncate(limit);
                    break;
                }
            }
            cur = fat.get(cur as usize).copied().unwrap_or(CFB_END_OF_CHAIN);
            steps += 1;
        }
        out
    };

    let dir_bytes = read_fat_chain(first_dir, None);
    let mut entries = Vec::new();
    for raw in dir_bytes.chunks_exact(128) {
        let name_bytes = u16::from_le_bytes([raw[64], raw[65]]) as usize;
        let kind = raw[66];
        if kind == 0 || name_bytes < 2 || name_bytes > 64 {
            continue;
        }
        let u16s: Vec<u16> = raw[..name_bytes - 2]
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        let name = String::from_utf16_lossy(&u16s);
        let start_sector = u32::from_le_bytes(raw[116..120].try_into().unwrap());
        let size = if major <= 3 {
            u32::from_le_bytes(raw[120..124].try_into().unwrap()) as u64
        } else {
            u64::from_le_bytes(raw[120..128].try_into().unwrap())
        };
        entries.push(CfbDirEntry {
            name,
            kind,
            start_sector,
            size,
        });
    }

    let mini_stream = entries
        .iter()
        .find(|e| e.kind == 5)
        .map(|root| read_fat_chain(root.start_sector, Some(root.size as usize)))
        .unwrap_or_default();

    let mut mini_fat = Vec::new();
    if num_minifat > 0 && first_minifat < CFB_DIFAT_SECTOR {
        let mf_bytes = read_fat_chain(first_minifat, Some(num_minifat * sector_size));
        for chunk in mf_bytes.chunks_exact(4) {
            mini_fat.push(u32::from_le_bytes(chunk.try_into().unwrap()));
        }
    }

    let mut streams = Vec::new();
    for e in entries {
        if e.kind != 2 || e.size == 0 || e.size as usize > MAX_ZIP_UNCOMPRESSED {
            continue;
        }
        let bytes = if e.size < mini_cutoff && !mini_stream.is_empty() && !mini_fat.is_empty() {
            let mut out = Vec::with_capacity(e.size as usize);
            let mut cur = e.start_sector;
            let mut steps = 0usize;
            while cur < CFB_DIFAT_SECTOR && steps <= mini_fat.len() && out.len() < e.size as usize {
                let off = (cur as usize) * mini_sector_size;
                let Some(slice) = mini_stream.get(off..off + mini_sector_size) else {
                    break;
                };
                out.extend_from_slice(slice);
                cur = mini_fat.get(cur as usize).copied().unwrap_or(CFB_END_OF_CHAIN);
                steps += 1;
            }
            out.truncate(e.size as usize);
            out
        } else {
            read_fat_chain(e.start_sector, Some(e.size as usize))
        };
        streams.push((e.name, bytes));
    }
    Some(streams)
}

/// Minimal BIFF8 (`Workbook` / `Book`) parser supporting `SST`, `LABELSST`, `NUMBER`, `RK`, `MULRK`, `LABEL`.
fn parse_biff8_workbook(data: &[u8]) -> Vec<Vec<String>> {
    // Collect logical records (merging immediately following CONTINUE 0x003C chunks)
    let mut records: Vec<(u16, Vec<&[u8]>)> = Vec::new();
    let mut off = 0usize;
    while off + 4 <= data.len() {
        let op = u16::from_le_bytes([data[off], data[off + 1]]);
        let len = u16::from_le_bytes([data[off + 2], data[off + 3]]) as usize;
        off += 4;
        if off + len > data.len() {
            break;
        }
        let payload = &data[off..off + len];
        off += len;
        if op == 0x003C {
            if let Some(last) = records.last_mut() {
                last.1.push(payload);
            }
        } else {
            records.push((op, vec![payload]));
        }
    }

    let mut sst: Vec<String> = Vec::new();
    let mut cells: Vec<(usize, usize, String)> = Vec::new();
    let mut max_row = 0usize;
    let mut max_col = 0usize;
    let mut in_worksheet = false;
    let mut got_first_worksheet = false;
    let mut last_formula_rc: Option<(usize, usize)> = None;

    for (op, chunks) in records {
        let p = chunks[0];
        match op {
            0x0809 if p.len() >= 4 => {
                // BOF: substream type 0x0010 = worksheet
                let dt = u16::from_le_bytes([p[2], p[3]]);
                if dt == 0x0010 {
                    if got_first_worksheet && !cells.is_empty() {
                        break;
                    }
                    in_worksheet = true;
                    got_first_worksheet = true;
                } else {
                    in_worksheet = false;
                }
                last_formula_rc = None;
            }
            0x000A => {
                // EOF
                if in_worksheet && !cells.is_empty() {
                    break;
                }
                in_worksheet = false;
                last_formula_rc = None;
            }
            0x00FC => {
                // SST (Shared String Table)
                sst = parse_biff8_sst(&chunks);
            }
            0x00FD if in_worksheet && p.len() >= 10 => {
                // LABELSST
                let r = u16::from_le_bytes([p[0], p[1]]) as usize;
                let c = u16::from_le_bytes([p[2], p[3]]) as usize;
                let idx = u32::from_le_bytes([p[6], p[7], p[8], p[9]]) as usize;
                if let Some(s) = sst.get(idx) {
                    let t = s.trim().to_string();
                    if !t.is_empty() {
                        max_row = max_row.max(r);
                        max_col = max_col.max(c);
                        cells.push((r, c, t));
                    }
                }
                last_formula_rc = None;
            }
            0x0203 if in_worksheet && p.len() >= 14 => {
                // NUMBER
                let r = u16::from_le_bytes([p[0], p[1]]) as usize;
                let c = u16::from_le_bytes([p[2], p[3]]) as usize;
                let val = f64::from_le_bytes(p[6..14].try_into().unwrap());
                if val.is_finite() {
                    max_row = max_row.max(r);
                    max_col = max_col.max(c);
                    cells.push((r, c, format_excel_num(val)));
                }
                last_formula_rc = None;
            }
            0x027E if in_worksheet && p.len() >= 10 => {
                // RK
                let r = u16::from_le_bytes([p[0], p[1]]) as usize;
                let c = u16::from_le_bytes([p[2], p[3]]) as usize;
                let rk = u32::from_le_bytes([p[6], p[7], p[8], p[9]]);
                let val = decode_biff8_rk(rk);
                if val.is_finite() {
                    max_row = max_row.max(r);
                    max_col = max_col.max(c);
                    cells.push((r, c, format_excel_num(val)));
                }
                last_formula_rc = None;
            }
            0x00BD if in_worksheet && p.len() >= 6 => {
                // MULRK
                let r = u16::from_le_bytes([p[0], p[1]]) as usize;
                let c_first = u16::from_le_bytes([p[2], p[3]]) as usize;
                let n_rks = (p.len() - 6) / 6;
                for k in 0..n_rks {
                    let base = 4 + k * 6;
                    let rk = u32::from_le_bytes(p[base + 2..base + 6].try_into().unwrap());
                    let val = decode_biff8_rk(rk);
                    if val.is_finite() {
                        let c = c_first + k;
                        max_row = max_row.max(r);
                        max_col = max_col.max(c);
                        cells.push((r, c, format_excel_num(val)));
                    }
                }
                last_formula_rc = None;
            }
            0x0204 if in_worksheet && p.len() >= 9 => {
                // LABEL
                let r = u16::from_le_bytes([p[0], p[1]]) as usize;
                let c = u16::from_le_bytes([p[2], p[3]]) as usize;
                let cch = u16::from_le_bytes([p[6], p[7]]) as usize;
                let flags = p[8];
                let s = decode_biff8_inline_str(&p[9..], cch, (flags & 1) != 0);
                let t = s.trim().to_string();
                if !t.is_empty() {
                    max_row = max_row.max(r);
                    max_col = max_col.max(c);
                    cells.push((r, c, t));
                }
                last_formula_rc = None;
            }
            0x0006 if in_worksheet && p.len() >= 14 => {
                // FORMULA cached value
                let r = u16::from_le_bytes([p[0], p[1]]) as usize;
                let c = u16::from_le_bytes([p[2], p[3]]) as usize;
                let res = &p[6..14];
                if res[6] != 0xFF || res[7] != 0xFF {
                    let val = f64::from_le_bytes(res.try_into().unwrap());
                    if val.is_finite() {
                        max_row = max_row.max(r);
                        max_col = max_col.max(c);
                        cells.push((r, c, format_excel_num(val)));
                    }
                    last_formula_rc = None;
                } else if res[0] == 0 {
                    last_formula_rc = Some((r, c));
                }
            }
            0x0207 if in_worksheet && p.len() >= 3 => {
                // STRING (follows FORMULA with string result)
                if let Some((r, c)) = last_formula_rc.take() {
                    let cch = u16::from_le_bytes([p[0], p[1]]) as usize;
                    let flags = p[2];
                    let s = decode_biff8_inline_str(&p[3..], cch, (flags & 1) != 0);
                    let t = s.trim().to_string();
                    if !t.is_empty() {
                        max_row = max_row.max(r);
                        max_col = max_col.max(c);
                        cells.push((r, c, t));
                    }
                }
            }
            _ => {
                last_formula_rc = None;
            }
        }
    }

    if cells.is_empty() {
        return Vec::new();
    }
    let mut grid = vec![vec![String::new(); max_col + 1]; max_row + 1];
    for (r, c, v) in cells {
        grid[r][c] = v;
    }
    while grid.last().is_some_and(|r| r.iter().all(|c| c.is_empty())) {
        grid.pop();
    }
    grid
}

struct ChunkCursor<'a> {
    chunks: &'a [&'a [u8]],
    ci: usize,
    pos: usize,
}

impl<'a> ChunkCursor<'a> {
    fn new(chunks: &'a [&'a [u8]]) -> Self {
        Self {
            chunks,
            ci: 0,
            pos: 0,
        }
    }

    fn read_u8(&mut self) -> Option<u8> {
        while self.ci < self.chunks.len() {
            if self.pos < self.chunks[self.ci].len() {
                let b = self.chunks[self.ci][self.pos];
                self.pos += 1;
                return Some(b);
            }
            self.ci += 1;
            self.pos = 0;
        }
        None
    }

    fn read_u16_le(&mut self) -> Option<u16> {
        Some(u16::from_le_bytes([self.read_u8()?, self.read_u8()?]))
    }

    fn read_u32_le(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes([
            self.read_u8()?,
            self.read_u8()?,
            self.read_u8()?,
            self.read_u8()?,
        ]))
    }

    fn skip(&mut self, mut n: usize) {
        while n > 0 && self.ci < self.chunks.len() {
            let rem = self.chunks[self.ci].len().saturating_sub(self.pos);
            if n <= rem {
                self.pos += n;
                return;
            }
            n -= rem;
            self.ci += 1;
            self.pos = 0;
        }
    }

    fn read_biff8_string(&mut self) -> Option<String> {
        let cch = self.read_u16_le()? as usize;
        let flags = self.read_u8()?;
        let mut is_utf16 = (flags & 0x01) != 0;
        let has_ext = (flags & 0x04) != 0;
        let has_rich = (flags & 0x08) != 0;
        let c_run = if has_rich { self.read_u16_le()? as usize } else { 0 };
        let cb_ext = if has_ext { self.read_u32_le()? as usize } else { 0 };

        let mut out = String::with_capacity(cch);
        let mut left = cch;
        while left > 0 {
            if self.ci >= self.chunks.len() {
                break;
            }
            if self.pos >= self.chunks[self.ci].len() {
                self.ci += 1;
                self.pos = 0;
                if self.ci >= self.chunks.len() {
                    break;
                }
                // CONTINUE boundary starts with 1-byte option flag for the remainder of the string
                if let Some(&cont_flag) = self.chunks[self.ci].first() {
                    is_utf16 = (cont_flag & 0x01) != 0;
                    self.pos = 1;
                }
            }
            let chunk = self.chunks[self.ci];
            if is_utf16 {
                let avail_chars = chunk.len().saturating_sub(self.pos) / 2;
                let take = left.min(avail_chars);
                if take == 0 {
                    // Single odd trailing byte or empty remainder: advance to next chunk
                    self.pos = chunk.len();
                    continue;
                }
                let u16s: Vec<u16> = chunk[self.pos..self.pos + take * 2]
                    .chunks_exact(2)
                    .map(|c| u16::from_le_bytes([c[0], c[1]]))
                    .collect();
                out.push_str(&String::from_utf16_lossy(&u16s));
                self.pos += take * 2;
                left -= take;
            } else {
                let avail_chars = chunk.len().saturating_sub(self.pos);
                let take = left.min(avail_chars);
                for &b in &chunk[self.pos..self.pos + take] {
                    out.push(b as char);
                }
                self.pos += take;
                left -= take;
            }
        }
        self.skip(c_run * 4 + cb_ext);
        Some(out)
    }
}

fn parse_biff8_sst(chunks: &[&[u8]]) -> Vec<String> {
    let mut cur = ChunkCursor::new(chunks);
    let Some(_total) = cur.read_u32_le() else {
        return Vec::new();
    };
    let Some(unique) = cur.read_u32_le() else {
        return Vec::new();
    };
    let cap = (unique as usize).min(200_000);
    let mut out = Vec::with_capacity(cap);
    for _ in 0..cap {
        let Some(s) = cur.read_biff8_string() else {
            break;
        };
        out.push(s);
    }
    out
}

fn decode_biff8_inline_str(bytes: &[u8], cch: usize, is_utf16: bool) -> String {
    if is_utf16 {
        let take = cch.min(bytes.len() / 2);
        let u16s: Vec<u16> = bytes[..take * 2]
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        String::from_utf16_lossy(&u16s)
    } else {
        bytes.iter().take(cch).map(|&b| b as char).collect()
    }
}

fn decode_biff8_rk(rk: u32) -> f64 {
    let div100 = (rk & 1) != 0;
    let is_int = (rk & 2) != 0;
    let val = if is_int {
        ((rk as i32) >> 2) as f64
    } else {
        f64::from_bits(((rk & 0xFFFF_FFFC) as u64) << 32)
    };
    if div100 {
        val / 100.0
    } else {
        val
    }
}

fn format_excel_num(v: f64) -> String {
    if !v.is_finite() {
        return String::new();
    }
    if (v - v.round()).abs() < 1e-9 && v.abs() < 1e15 {
        format!("{}", v.round() as i64)
    } else {
        let s = format!("{v:.6}");
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    }
}

// ---------------------------------------------------------------------------
// Unit Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::GridCellItem;
    use acadrust::compound_file::BinaryRecord;
    use acadrust::entities::Ole2Frame;
    use acadrust::Vector3;
    use flate2::write::DeflateEncoder;
    use flate2::Compression;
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
            }],
        }
    }

    /// Build a valid ZIP archive in memory using Deflate (method 8) + Central Directory + EOCD.
    fn build_zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut cd_entries: Vec<(String, u32, u32, u32)> = Vec::new();

        for &(name, raw) in entries {
            let mut enc = DeflateEncoder::new(Vec::new(), Compression::default());
            enc.write_all(raw).unwrap();
            let comp = enc.finish().unwrap();

            let local_off = out.len() as u32;
            let name_bytes = name.as_bytes();
            out.extend_from_slice(&ZIP_LOCAL_SIG);
            out.extend_from_slice(&20u16.to_le_bytes()); // version needed
            out.extend_from_slice(&0u16.to_le_bytes()); // flags
            out.extend_from_slice(&8u16.to_le_bytes()); // Deflate
            out.extend_from_slice(&0u16.to_le_bytes()); // mod time
            out.extend_from_slice(&0u16.to_le_bytes()); // mod date
            out.extend_from_slice(&0u32.to_le_bytes()); // crc32 (unused in reader)
            out.extend_from_slice(&(comp.len() as u32).to_le_bytes());
            out.extend_from_slice(&(raw.len() as u32).to_le_bytes());
            out.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes()); // extra len
            out.extend_from_slice(name_bytes);
            out.extend_from_slice(&comp);

            cd_entries.push((
                name.to_string(),
                comp.len() as u32,
                raw.len() as u32,
                local_off,
            ));
        }

        let cd_off = out.len() as u32;
        for (name, comp_sz, uncomp_sz, local_off) in &cd_entries {
            let nb = name.as_bytes();
            out.extend_from_slice(&ZIP_CD_SIG);
            out.extend_from_slice(&20u16.to_le_bytes());
            out.extend_from_slice(&20u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&8u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u32.to_le_bytes());
            out.extend_from_slice(&comp_sz.to_le_bytes());
            out.extend_from_slice(&uncomp_sz.to_le_bytes());
            out.extend_from_slice(&(nb.len() as u16).to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u32.to_le_bytes());
            out.extend_from_slice(&local_off.to_le_bytes());
            out.extend_from_slice(nb);
        }
        let cd_size = (out.len() as u32) - cd_off;

        out.extend_from_slice(&ZIP_EOCD_SIG);
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&(cd_entries.len() as u16).to_le_bytes());
        out.extend_from_slice(&(cd_entries.len() as u16).to_le_bytes());
        out.extend_from_slice(&cd_size.to_le_bytes());
        out.extend_from_slice(&cd_off.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out
    }

    #[test]
    fn test_diagonal_header_single_and_double() {
        let tbl = make_grid_table([0.0, 0.0, 100.0, 40.0], vec![vec!["", "A"], vec!["1", "2"]], None);
        // Single diagonal in corner cell [0, 20] x [20, 40]: (0,40) -> (20,20)
        let segs_1 = vec![((0.0, 40.0), (20.0, 20.0))];
        let texts_1 = vec![
            make_text_item(15.0, 35.0, "规格"),
            make_text_item(5.0, 24.0, "项目"),
        ];
        let info1 = detect_diagonal_header_from_segments(&tbl, (0.0, 20.0, 20.0, 40.0), &segs_1, &texts_1)
            .expect("single diagonal");
        assert_eq!(info1.row_axis, "项目");
        assert_eq!(info1.col_axis, "规格");
        assert_eq!(info1.mid_axis, None);
        assert_eq!(info1.formatted, "项目/规格");

        // Double diagonal in corner cell [0, 20] x [20, 40]: (0,40)->(20,30) & (0,40)->(10,20)
        let segs_2 = vec![((0.0, 40.0), (20.0, 30.0)), ((0.0, 40.0), (10.0, 20.0))];
        let texts_2 = vec![
            make_text_item(16.0, 36.0, "型号"),
            make_text_item(12.0, 28.0, "单位"),
            make_text_item(4.0, 24.0, "序号"),
        ];
        let info2 = detect_diagonal_header_from_segments(&tbl, (0.0, 20.0, 20.0, 40.0), &segs_2, &texts_2)
            .expect("double diagonal");
        assert_eq!(info2.row_axis, "序号");
        assert_eq!(info2.mid_axis.as_deref(), Some("单位"));
        assert_eq!(info2.col_axis, "型号");
        assert_eq!(info2.formatted, "序号/单位/型号");
    }

    #[test]
    fn test_stitch_two_column_wrapped_tables() {
        let left = make_grid_table(
            [0.0, 0.0, 100.0, 200.0],
            vec![
                vec!["编号", "构件名称", "数量"],
                vec!["1", "框架柱", "12"],
                vec!["2", "框架梁", "24"],
            ],
            Some("钢筋明细表"),
        );
        let right = make_grid_table(
            [120.0, 20.0, 220.0, 205.0],
            vec![
                vec!["编号", "构件名称", "数量"],
                vec!["3", "剪力墙", "8"],
            ],
            None,
        );
        let unrelated = make_grid_table(
            [300.0, 0.0, 400.0, 200.0],
            vec![
                vec!["层高", "标高", "备注"],
                vec!["3.6", "0.00", "首层"],
            ],
            None,
        );

        let stitched = stitch_split_tables_rs(&[right, left, unrelated], &[]);
        assert_eq!(stitched.len(), 1);
        assert_eq!(stitched[0].table_title.as_deref(), Some("钢筋明细表"));
        assert_eq!(stitched[0].part_count, 2);
        assert_eq!(stitched[0].row_count, 4);
        assert_eq!(stitched[0].grid[0], vec!["编号", "构件名称", "数量"]);
        assert_eq!(stitched[0].grid[3], vec!["3", "剪力墙", "8"]);
    }

    #[test]
    fn test_ole_xlsx_zip_extraction_and_metafile_fallback() {
        let sst_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<sst xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" count="3" uniqueCount="3">
  <si><t>构件</t></si>
  <si><t>数量</t></si>
  <si><t>C30混凝土柱</t></si>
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
        assert_eq!(ok.grid[0], vec!["构件", "数量"]);
        assert_eq!(ok.grid[1], vec!["C30混凝土柱", "48"]);

        let fallback = &items[1];
        assert!(!fallback.extracted);
        assert_eq!(fallback.kind, "metafile_or_linked");
        assert!(fallback.grid.is_empty());
    }

    #[test]
    fn test_biff8_workbook_and_cfb_package_extraction() {
        // Build minimal BIFF8 Workbook stream:
        // BOF (0x0809, type=0x0005 globals), SST (0x00FC), EOF (0x000A),
        // BOF (0x0809, type=0x0010 worksheet), LABELSST (0x00FD), NUMBER (0x0203),
        // RK (0x027E), MULRK (0x00BD), LABEL (0x0204), EOF (0x000A).
        let mut wb = Vec::new();
        let push_rec = |buf: &mut Vec<u8>, op: u16, payload: &[u8]| {
            buf.extend_from_slice(&op.to_le_bytes());
            buf.extend_from_slice(&(payload.len() as u16).to_le_bytes());
            buf.extend_from_slice(payload);
        };

        // Globals BOF
        push_rec(&mut wb, 0x0809, &[0x00, 0x06, 0x05, 0x00]);
        // SST with 2 strings: "Item", "Cost"
        let mut sst = Vec::new();
        sst.extend_from_slice(&2u32.to_le_bytes());
        sst.extend_from_slice(&2u32.to_le_bytes());
        for s in ["Item", "Cost"] {
            sst.extend_from_slice(&(s.len() as u16).to_le_bytes());
            sst.push(0x00); // compressed 8-bit
            sst.extend_from_slice(s.as_bytes());
        }
        push_rec(&mut wb, 0x00FC, &sst);
        push_rec(&mut wb, 0x000A, &[]);

        // Worksheet BOF
        push_rec(&mut wb, 0x0809, &[0x00, 0x06, 0x10, 0x00]);
        // LABELSST (0, 0) -> "Item"
        let mut lbl0 = Vec::new();
        lbl0.extend_from_slice(&0u16.to_le_bytes());
        lbl0.extend_from_slice(&0u16.to_le_bytes());
        lbl0.extend_from_slice(&0u16.to_le_bytes());
        lbl0.extend_from_slice(&0u32.to_le_bytes());
        push_rec(&mut wb, 0x00FD, &lbl0);
        // LABELSST (0, 1) -> "Cost"
        let mut lbl1 = Vec::new();
        lbl1.extend_from_slice(&0u16.to_le_bytes());
        lbl1.extend_from_slice(&1u16.to_le_bytes());
        lbl1.extend_from_slice(&0u16.to_le_bytes());
        lbl1.extend_from_slice(&1u32.to_le_bytes());
        push_rec(&mut wb, 0x00FD, &lbl1);
        // LABEL (1, 0) -> "Beam"
        let mut lbl_inline = Vec::new();
        lbl_inline.extend_from_slice(&1u16.to_le_bytes());
        lbl_inline.extend_from_slice(&0u16.to_le_bytes());
        lbl_inline.extend_from_slice(&0u16.to_le_bytes());
        lbl_inline.extend_from_slice(&4u16.to_le_bytes());
        lbl_inline.push(0x00);
        lbl_inline.extend_from_slice(b"Beam");
        push_rec(&mut wb, 0x0204, &lbl_inline);
        // RK (1, 1) -> 12.34 ((1234 << 2) | 3)
        let mut rk_rec = Vec::new();
        rk_rec.extend_from_slice(&1u16.to_le_bytes());
        rk_rec.extend_from_slice(&1u16.to_le_bytes());
        rk_rec.extend_from_slice(&0u16.to_le_bytes());
        let rk_val = ((1234i32 << 2) | 3) as u32;
        rk_rec.extend_from_slice(&rk_val.to_le_bytes());
        push_rec(&mut wb, 0x027E, &rk_rec);
        // MULRK (2, col 0..=1) -> 10, 20
        let mut mulrk = Vec::new();
        mulrk.extend_from_slice(&2u16.to_le_bytes());
        mulrk.extend_from_slice(&0u16.to_le_bytes());
        for v in [10i32, 20i32] {
            mulrk.extend_from_slice(&0u16.to_le_bytes());
            mulrk.extend_from_slice(&(((v << 2) | 2) as u32).to_le_bytes());
        }
        mulrk.extend_from_slice(&1u16.to_le_bytes());
        push_rec(&mut wb, 0x00BD, &mulrk);
        push_rec(&mut wb, 0x000A, &[]);

        let grid = parse_biff8_workbook(&wb);
        assert_eq!(grid.len(), 3);
        assert_eq!(grid[0], vec!["Item", "Cost"]);
        assert_eq!(grid[1], vec!["Beam", "12.34"]);
        assert_eq!(grid[2], vec!["10", "20"]);
    }
}
