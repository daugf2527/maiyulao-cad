//! Advanced engineering table extraction for `maiyulao-cad`:
//! 1. Diagonal split header detector (`斜线表头`) for corner cell `(r0=0, c0=0)`
//! 2. Multi-column wrapped long-table stitcher (`跨栏长表`)
//! 3. Embedded `OLE2FRAME` Excel (`.xlsx` ZIP OOXML + OLE2 CFB `Package` / BIFF8 `.xls`) extractor

use crate::rich_ir::raster_vpclip::{decode_raster_image_from_bytes, DecodedRasterImage};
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
use std::path::PathBuf;

const ZIP_LOCAL_SIG: [u8; 4] = [0x50, 0x4B, 0x03, 0x04];
const ZIP_CD_SIG: [u8; 4] = [0x50, 0x4B, 0x01, 0x02];
const ZIP_EOCD_SIG: [u8; 4] = [0x50, 0x4B, 0x05, 0x06];
const CFB_MAGIC: [u8; 8] = [0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1];
const CFB_END_OF_CHAIN: u32 = 0xFFFF_FFFE;
const CFB_DIFAT_SECTOR: u32 = 0xFFFF_FFFC;
const MAX_ZIP_UNCOMPRESSED: usize = 64 * 1024 * 1024;
const MAX_CFB_STREAM_BYTES: usize = 16 * 1024 * 1024;
const MAX_XLSX_ROWS: usize = 5000;
const MAX_XLSX_COLS: usize = 200;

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
    let mut stack = Vec::new();
    let id_mat = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
    for &e in ents {
        collect_segments_in_bbox(
            doc,
            e,
            layer_states,
            id_mat,
            do_rot,
            cos_a,
            sin_a,
            0,
            &mut stack,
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
    mat: [f64; 6],
    do_rot: bool,
    cos_a: f64,
    sin_a: f64,
    depth: usize,
    stack: &mut Vec<String>,
    clip: (f64, f64, f64, f64),
    out: &mut Vec<((f64, f64), (f64, f64))>,
) {
    if depth > crate::MAX_BLOCK_DEPTH || out.len() >= 16_384 || !entity_is_visible(e, layer_states) {
        return;
    }
    let xf = |lx: f64, ly: f64| -> (f64, f64) {
        let wx = mat[0] * lx + mat[1] * ly + mat[4];
        let wy = mat[2] * lx + mat[3] * ly + mat[5];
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
                    if v0.bulge.abs() > 0.05 {
                        continue;
                    }
                    let (ox0, oy0) = ocs_xy(p2.normal.z, v0.location.x, v0.location.y);
                    let (ox1, oy1) = ocs_xy(p2.normal.z, v1.location.x, v1.location.y);
                    push_if_inside(xf(ox0, oy0), xf(ox1, oy1));
                }
            }
        }
        EntityType::Insert(ins) => {
            if crate::check_block_expand(depth, &ins.block_name, stack)
                != crate::BlockExpandGuard::Allow
            {
                return;
            }
            if let Some(br) = doc.block_records.get(&ins.block_name) {
                if br.entity_handles.len() <= 4000 {
                    let mir = if ins.normal.z < -0.999 { -1.0 } else { 1.0 };
                    let sx = mir * ins.x_scale();
                    let sy = ins.y_scale();
                    let eff_rot = mir * ins.rotation;
                    let cr = eff_rot.cos();
                    let sr = eff_rot.sin();
                    let (ix, iy) = (mir * ins.insert_point.x, ins.insert_point.y);
                    let bp = br.base_point;
                    let la = cr * sx;
                    let lb = -sr * sy;
                    let lc = sr * sx;
                    let ld = cr * sy;
                    let ltx = ix - (la * bp.x + lb * bp.y);
                    let lty = iy - (lc * bp.x + ld * bp.y);
                    let [pa, pb, pc, pd, ptx, pty] = mat;
                    let cur = [
                        pa * la + pb * lc,
                        pa * lb + pb * ld,
                        pc * la + pd * lc,
                        pc * lb + pd * ld,
                        pa * ltx + pb * lty + ptx,
                        pc * ltx + pd * lty + pty,
                    ];
                    stack.push(ins.block_name.clone());
                    for &bh in &br.entity_handles {
                        if let Some(be) = doc.get_entity(bh) {
                            collect_segments_in_bbox(
                                doc,
                                be,
                                layer_states,
                                cur,
                                do_rot,
                                cos_a,
                                sin_a,
                                depth + 1,
                                stack,
                                clip,
                                out,
                            );
                        }
                    }
                    stack.pop();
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

    out.sort_by(|a, b| {
        b.part_bboxes[0][3]
            .total_cmp(&a.part_bboxes[0][3])
            .then_with(|| a.part_bboxes[0][0].total_cmp(&b.part_bboxes[0][0]))
    });
    out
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

fn are_sibling_table_chunks(a: &TableChunk<'_>, b: &TableChunk<'_>) -> bool {
    let col_diff = (a.col_count as isize - b.col_count as isize).abs();
    if col_diff > 1 {
        return false;
    }
    let idx_a = chunk_header_depth(a) - 1;
    let idx_b = chunk_header_depth(b) - 1;
    let Some(hdr_a) = a.grid.get(idx_a) else {
        return false;
    };
    let Some(hdr_b) = b.grid.get(idx_b) else {
        return false;
    };
    if header_jaccard_similarity(hdr_a, hdr_b) < 0.75 {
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

pub(crate) fn fix_mojibake_cjk_latin1(s: &str) -> String {
    if s.is_empty()
        || !s.chars().all(|c| (c as u32) <= 0xFF)
        || !s.chars().any(|c| (0x80..=0xFF).contains(&(c as u32)))
    {
        return s.to_string();
    }
    let bytes: Vec<u8> = s.chars().map(|c| c as u8).collect();
    let (decoded, _, had_errors) = encoding_rs::GB18030.decode(&bytes);
    if !had_errors
        && decoded
            .chars()
            .any(|c| ('\u{4E00}'..='\u{9FFF}').contains(&c) || ('\u{3000}'..='\u{303F}').contains(&c))
    {
        decoded.into_owned()
    } else {
        s.to_string()
    }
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
    let layer_states = build_layer_states(doc);
    extract_ole_tables_for_layout_rs(doc, "auto", &layer_states)
}

/// Extract embedded Excel tables from every visible `EntityType::Ole2Frame` in `layout`
/// (recursing into `INSERT` block references with cycle protection).
pub fn extract_ole_tables_for_layout_rs(
    doc: &CadDocument,
    layout: &str,
    layer_states: &HashMap<String, LayerState>,
) -> Vec<OleTableItem> {
    let ents: Vec<&EntityType> = match resolve_active_layout(doc, layout, layer_states) {
        Ok((_name, _h, list, _summaries)) => list,
        Err(_) => doc.entities().collect(),
    };

    let mut out = Vec::new();
    let mut stack = Vec::new();
    let id_mat = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
    for e in ents {
        collect_ole_tables_rec(doc, e, layer_states, id_mat, 0, &mut stack, &mut out);
    }
    out
}

fn transform_bbox_mat(bb_min: (f64, f64), bb_max: (f64, f64), mat: [f64; 6]) -> [f64; 4] {
    let corners = [
        (bb_min.0, bb_min.1),
        (bb_max.0, bb_min.1),
        (bb_max.0, bb_max.1),
        (bb_min.0, bb_max.1),
    ];
    let mut xmin = f64::INFINITY;
    let mut ymin = f64::INFINITY;
    let mut xmax = f64::NEG_INFINITY;
    let mut ymax = f64::NEG_INFINITY;
    for (lx, ly) in corners {
        let wx = mat[0] * lx + mat[1] * ly + mat[4];
        let wy = mat[2] * lx + mat[3] * ly + mat[5];
        xmin = xmin.min(wx);
        ymin = ymin.min(wy);
        xmax = xmax.max(wx);
        ymax = ymax.max(wy);
    }
    let r2 = |v: f64| (v * 100.0).round() / 100.0;
    [r2(xmin), r2(ymin), r2(xmax), r2(ymax)]
}

fn collect_ole_tables_rec(
    doc: &CadDocument,
    e: &EntityType,
    layer_states: &HashMap<String, LayerState>,
    mat: [f64; 6],
    depth: usize,
    stack: &mut Vec<String>,
    out: &mut Vec<OleTableItem>,
) {
    if depth > crate::MAX_BLOCK_DEPTH || !entity_is_visible(e, layer_states) {
        return;
    }
    match e {
        EntityType::Ole2Frame(ole) => {
            let bb = ole.bounding_box();
            let bbox = transform_bbox_mat((bb.min.x, bb.min.y), (bb.max.x, bb.max.y), mat);
            let layer = ole.common.layer.clone();
            let src_app = fix_mojibake_cjk_latin1(&ole.source_application);

            if ole.ole_object_type == OleObjectType::Link {
                out.push(unreadable_ole_item(layer, src_app, bbox));
                return;
            }

            let raw_payload = ole.encoded_payload();
            let payload = unwrap_ole_frame_payload(&raw_payload);
            let sheets = extract_spreadsheets_with_merges_from_bytes(payload);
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
        EntityType::Insert(ins) => {
            if crate::check_block_expand(depth, &ins.block_name, stack)
                != crate::BlockExpandGuard::Allow
            {
                return;
            }
            if let Some(br) = doc.block_records.get(&ins.block_name) {
                let mir = if ins.normal.z < -0.999 { -1.0 } else { 1.0 };
                let sx = mir * ins.x_scale();
                let sy = ins.y_scale();
                let eff_rot = mir * ins.rotation;
                let cr = eff_rot.cos();
                let sr = eff_rot.sin();
                let (ix, iy) = (mir * ins.insert_point.x, ins.insert_point.y);
                let bp = br.base_point;
                let la = cr * sx;
                let lb = -sr * sy;
                let lc = sr * sx;
                let ld = cr * sy;
                let ltx = ix - (la * bp.x + lb * bp.y);
                let lty = iy - (lc * bp.x + ld * bp.y);
                let [pa, pb, pc, pd, ptx, pty] = mat;
                let cur = [
                    pa * la + pb * lc,
                    pa * lb + pb * ld,
                    pc * la + pd * lc,
                    pc * lb + pd * ld,
                    pa * ltx + pb * lty + ptx,
                    pc * ltx + pd * lty + pty,
                ];
                stack.push(ins.block_name.clone());
                for &bh in &br.entity_handles {
                    if let Some(be) = doc.get_entity(bh) {
                        collect_ole_tables_rec(doc, be, layer_states, cur, depth + 1, stack, out);
                    }
                }
                stack.pop();
            }
        }
        _ => {}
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

/// Extract compact content summary + 64-bit FNV-1a fingerprint from an `Ole2Frame`
/// so revision `diff` detects internal Excel/bitmap payload changes even when bbox stays unchanged.
pub(crate) fn ole_content_summary_and_hash(ole: &acadrust::entities::Ole2Frame) -> (String, u64) {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let fnv_bytes_fn = |acc: &mut u64, bytes: &[u8]| {
        for &b in bytes {
            *acc ^= b as u64;
            *acc = acc.wrapping_mul(0x0000_0100_0000_01b3);
        }
    };
    let src_app = fix_mojibake_cjk_latin1(&ole.source_application);
    fnv_bytes_fn(&mut h, src_app.as_bytes());
    fnv_bytes_fn(&mut h, &[ole.ole_object_type as u8]);
    let raw_payload = ole.encoded_payload();
    fnv_bytes_fn(&mut h, &raw_payload);
    if let Some((grid, _merges)) = extract_primary_ole_grid_with_merges(ole) {
        let mut cells: Vec<String> = Vec::new();
        for row in &grid {
            for c in row {
                let t = c.trim();
                fnv_bytes_fn(&mut h, t.as_bytes());
                fnv_bytes_fn(&mut h, b"\x1f");
                if !t.is_empty() && cells.len() < 12 {
                    cells.push(t.to_string());
                }
            }
            fnv_bytes_fn(&mut h, b"\n");
        }
        let summary = if cells.is_empty() {
            format!("OLE:{src_app}")
        } else {
            format!("OLE:{src_app}:{}", cells.join("|"))
        };
        (summary, h)
    } else {
        (format!("OLE:{src_app}:{}B", raw_payload.len()), h)
    }
}

/// Extract the primary (active/visible) compacted & number-formatted grid from a single `Ole2Frame`
/// for deterministic visual rendering fallback inside `RichSceneIR`.
pub(crate) fn extract_primary_ole_grid_with_merges(
    ole: &acadrust::entities::Ole2Frame,
) -> Option<(Vec<Vec<String>>, Vec<[usize; 4]>)> {
    if ole.ole_object_type == OleObjectType::Link {
        return None;
    }
    let raw_payload = ole.encoded_payload();
    let payload = unwrap_ole_frame_payload(&raw_payload);
    extract_spreadsheets_with_merges_from_bytes(payload)
        .into_iter()
        .find(|s| !s.grid.is_empty() && s.grid.iter().any(|r| r.iter().any(|c| !c.trim().is_empty())))
        .map(|s| (s.grid, s.merges))
}

#[allow(dead_code)]
pub(crate) fn extract_primary_ole_grid(
    ole: &acadrust::entities::Ole2Frame,
) -> Option<Vec<Vec<String>>> {
    extract_primary_ole_grid_with_merges(ole).map(|(g, _)| g)
}

fn extract_spreadsheets_with_merges_from_bytes(data: &[u8]) -> Vec<ExtractedSheet> {
    if data.starts_with(&ZIP_LOCAL_SIG) {
        let mut sheets: Vec<ExtractedSheet> = parse_xlsx_sheets_with_merges(data)
            .into_iter()
            .map(|(sheet_name, grid, merges, truncated)| ExtractedSheet {
                kind: "xlsx".to_string(),
                sheet_name,
                grid,
                merges,
                truncated,
            })
            .collect();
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
        return parse_cfb_excel_sheets_with_merges(data);
    }
    Vec::new()
}

/// Extract ALL non-empty spreadsheets `(kind, sheet_name, grid, truncated)` from raw `.xlsx` ZIP or OLE2 CFB bytes.
pub fn extract_spreadsheets_from_bytes(
    data: &[u8],
) -> Vec<(String, Option<String>, Vec<Vec<String>>, bool)> {
    extract_spreadsheets_with_merges_from_bytes(data)
        .into_iter()
        .map(|s| (s.kind, s.sheet_name, s.grid, s.truncated))
        .collect()
}

// ---------------------------------------------------------------------------
// Case 1: Pure-Rust minimal ZIP + .xlsx OOXML Reader
// ---------------------------------------------------------------------------

/// Parse the first non-empty worksheet in an in-memory `.xlsx` ZIP payload into `(sheet_name, grid)`.
pub fn parse_xlsx_bytes(zip_bytes: &[u8]) -> Option<(Option<String>, Vec<Vec<String>>)> {
    parse_xlsx_sheets(zip_bytes)
        .into_iter()
        .next()
        .map(|(name, grid, _)| (name, grid))
}

fn parse_xlsx_sheets(zip_bytes: &[u8]) -> Vec<(Option<String>, Vec<Vec<String>>, bool)> {
    parse_xlsx_sheets_with_merges(zip_bytes)
        .into_iter()
        .map(|(n, g, _, t)| (n, g, t))
        .collect()
}

fn parse_xlsx_sheets_with_merges(
    zip_bytes: &[u8],
) -> Vec<(Option<String>, Vec<Vec<String>>, Vec<[usize; 4]>, bool)> {
    let files = read_zip_entries(zip_bytes);
    if files.is_empty() {
        return Vec::new();
    }

    let shared_strings = files
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("xl/sharedstrings.xml"))
        .map(|(_, bytes)| parse_shared_strings_xml(&String::from_utf8_lossy(bytes)))
        .unwrap_or_default();

    let xf_fmts = files
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("xl/styles.xml"))
        .map(|(_, bytes)| parse_xlsx_styles_fmts(&String::from_utf8_lossy(bytes)))
        .unwrap_or_default();

    let (active_tab, wb_sheet_meta) = files
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("xl/workbook.xml"))
        .map(|(_, bytes)| parse_xlsx_workbook_meta(&String::from_utf8_lossy(bytes)))
        .unwrap_or((0usize, Vec::new()));

    let mut sheets: Vec<(&str, &[u8])> = files
        .iter()
        .filter(|(name, _)| {
            let lower = name.to_ascii_lowercase();
            lower.starts_with("xl/worksheets/sheet") && lower.ends_with(".xml")
        })
        .map(|(n, b)| (n.as_str(), b.as_slice()))
        .collect();
    sheets.sort_by(|a, b| a.0.len().cmp(&b.0.len()).then_with(|| a.0.cmp(b.0)));

    let mut parsed: Vec<(usize, bool, bool, Option<String>, Vec<Vec<String>>, Vec<[usize; 4]>, bool)> =
        Vec::new();
    for (idx, (path, xml_bytes)) in sheets.into_iter().enumerate() {
        let (grid, merges, trunc) = parse_worksheet_xml_bounded_styled_with_merges(
            &String::from_utf8_lossy(xml_bytes),
            &shared_strings,
            &xf_fmts,
        );
        if !grid.is_empty() {
            let (wb_name, is_hidden) = wb_sheet_meta
                .get(idx)
                .map(|(n, h)| (Some(n.clone()), *h))
                .unwrap_or((None, false));
            let name = wb_name.or_else(|| {
                path.rsplit('/')
                    .next()
                    .and_then(|s| s.strip_suffix(".xml"))
                    .map(|s| s.to_string())
            });
            let is_active = idx == active_tab && !is_hidden;
            parsed.push((idx, is_active, is_hidden, name, grid, merges, trunc));
        }
    }
    // Place the active visible worksheet first, then other visible sheets, then hidden sheets.
    parsed.sort_by_key(|(idx, is_active, is_hidden, _, _, _, _)| (!*is_active, *is_hidden, *idx));
    parsed
        .into_iter()
        .map(|(_, _, _, name, grid, merges, trunc)| (name, grid, merges, trunc))
        .collect()
}

fn parse_xlsx_workbook_meta(xml: &str) -> (usize, Vec<(String, bool)>) {
    let mut active_tab = 0usize;
    if let Some(wv) = find_xml_open_tag(xml, "workbookView", 0) {
        if let Some(gt) = xml[wv..].find('>') {
            let attrs = &xml[wv + 13..wv + gt];
            if let Some(at) = extract_xml_attr(attrs, "activeTab") {
                if let Ok(v) = at.trim().parse::<usize>() {
                    active_tab = v;
                }
            }
        }
    }
    let mut meta = Vec::new();
    let mut pos = 0usize;
    while let Some(s_pos) = find_xml_open_tag(xml, "sheet", pos) {
        let Some(gt) = xml[s_pos..].find('>') else {
            break;
        };
        let attrs = &xml[s_pos + 6..s_pos + gt];
        if let Some(name) = extract_xml_attr(attrs, "name") {
            let state = extract_xml_attr(attrs, "state").unwrap_or("");
            let hidden = state.eq_ignore_ascii_case("hidden")
                || state.eq_ignore_ascii_case("veryHidden");
            meta.push((unescape_xml(name), hidden));
        }
        pos = s_pos + gt + 1;
    }
    (active_tab, meta)
}

fn parse_xlsx_styles_fmts(xml: &str) -> Vec<ExcelNumFmt> {
    let mut custom_fmts: HashMap<u16, ExcelNumFmt> = HashMap::new();
    let mut pos = 0usize;
    while let Some(nf) = find_xml_open_tag(xml, "numFmt", pos) {
        let Some(gt) = xml[nf..].find('>') else {
            break;
        };
        let attrs = &xml[nf + 7..nf + gt];
        if let (Some(id_s), Some(code)) = (
            extract_xml_attr(attrs, "numFmtId"),
            extract_xml_attr(attrs, "formatCode"),
        ) {
            if let Ok(id) = id_s.trim().parse::<u16>() {
                custom_fmts.insert(id, classify_excel_format_code(&unescape_xml(code)));
            }
        }
        pos = nf + gt + 1;
    }

    let mut xf_fmts = Vec::new();
    if let Some(cx_start) = find_xml_open_tag(xml, "cellXfs", 0) {
        if let Some(cx_gt) = xml[cx_start..].find('>') {
            let body_start = cx_start + cx_gt + 1;
            let body_end = xml[body_start..]
                .find("</cellXfs>")
                .map(|r| body_start + r)
                .unwrap_or(xml.len());
            let body = &xml[body_start..body_end];
            let mut xp = 0usize;
            while let Some(xf) = find_xml_open_tag(body, "xf", xp) {
                let Some(gt) = body[xf..].find('>') else {
                    break;
                };
                let attrs = &body[xf + 3..xf + gt];
                let fmt = extract_xml_attr(attrs, "numFmtId")
                    .and_then(|s| s.trim().parse::<u16>().ok())
                    .map(|id| {
                        custom_fmts
                            .get(&id)
                            .copied()
                            .unwrap_or_else(|| builtin_excel_num_fmt(id))
                    })
                    .unwrap_or(ExcelNumFmt::General);
                xf_fmts.push(fmt);
                xp = xf + gt + 1;
            }
        }
    }
    xf_fmts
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
        let Some(cd_hdr_end) = off.checked_add(46) else {
            break;
        };
        if cd_hdr_end > data.len() || data[off..off + 4] != ZIP_CD_SIG {
            break;
        }
        let method = u16::from_le_bytes([data[off + 10], data[off + 11]]);
        let comp_size = u32::from_le_bytes(data[off + 20..off + 24].try_into().ok()?) as usize;
        let uncomp_size = u32::from_le_bytes(data[off + 24..off + 28].try_into().ok()?) as usize;
        let fname_len = u16::from_le_bytes([data[off + 28], data[off + 29]]) as usize;
        let extra_len = u16::from_le_bytes([data[off + 30], data[off + 31]]) as usize;
        let comment_len = u16::from_le_bytes([data[off + 32], data[off + 33]]) as usize;
        let local_off = u32::from_le_bytes(data[off + 42..off + 46].try_into().ok()?) as usize;

        let Some(fname_end) = cd_hdr_end.checked_add(fname_len) else {
            break;
        };
        if fname_end > data.len() {
            break;
        }
        let fname = String::from_utf8_lossy(&data[cd_hdr_end..fname_end]).to_string();
        let Some(next_off) = fname_end
            .checked_add(extra_len)
            .and_then(|v| v.checked_add(comment_len))
        else {
            break;
        };
        off = next_off;

        let Some(local_hdr_end) = local_off.checked_add(30) else {
            continue;
        };
        if local_hdr_end > data.len() || data[local_off..local_off + 4] != ZIP_LOCAL_SIG {
            continue;
        }
        let l_fname = u16::from_le_bytes([data[local_off + 26], data[local_off + 27]]) as usize;
        let l_extra = u16::from_le_bytes([data[local_off + 28], data[local_off + 29]]) as usize;
        let Some(payload_start) = local_hdr_end
            .checked_add(l_fname)
            .and_then(|v| v.checked_add(l_extra))
        else {
            continue;
        };
        let Some(payload_end) = payload_start.checked_add(comp_size) else {
            continue;
        };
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
    while let Some(name_start) = off.checked_add(30) {
        if name_start > data.len() || data[off..off + 4] != ZIP_LOCAL_SIG {
            break;
        }
        let method = u16::from_le_bytes([data[off + 8], data[off + 9]]);
        let comp_size = u32::from_le_bytes([data[off + 18], data[off + 19], data[off + 20], data[off + 21]]) as usize;
        let uncomp_size = u32::from_le_bytes([data[off + 22], data[off + 23], data[off + 24], data[off + 25]]) as usize;
        let fname_len = u16::from_le_bytes([data[off + 26], data[off + 27]]) as usize;
        let extra_len = u16::from_le_bytes([data[off + 28], data[off + 29]]) as usize;
        let Some(name_end) = name_start.checked_add(fname_len) else {
            break;
        };
        let Some(payload_start) = name_end.checked_add(extra_len) else {
            break;
        };
        let Some(payload_end) = payload_start.checked_add(comp_size) else {
            break;
        };
        if payload_end > data.len() || uncomp_size > MAX_ZIP_UNCOMPRESSED {
            break;
        }
        let fname = String::from_utf8_lossy(&data[name_start..name_end]).to_string();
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
    while let Some(si_start) = find_xml_open_tag(xml, "si", pos) {
        let Some(tag_end) = xml[si_start..].find('>') else {
            break;
        };
        if tag_end > 0 && xml.as_bytes()[si_start + tag_end - 1] == b'/' {
            strings.push(String::new());
            pos = si_start + tag_end + 1;
            continue;
        }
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
    while let Some(t_start) = find_xml_open_tag(fragment, "t", pos) {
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

#[allow(dead_code)]
fn build_bounded_grid(cells: Vec<(usize, usize, String)>) -> (Vec<Vec<String>>, bool) {
    let (g, _, t) = build_bounded_grid_with_merges(cells, &[]);
    (g, t)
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

#[allow(dead_code)]
fn parse_worksheet_xml(xml: &str, shared_strings: &[String]) -> Vec<Vec<String>> {
    parse_worksheet_xml_bounded_styled_with_merges(xml, shared_strings, &[]).0
}

#[allow(dead_code)]
fn parse_worksheet_xml_bounded(
    xml: &str,
    shared_strings: &[String],
) -> (Vec<Vec<String>>, bool) {
    let (g, _, t) = parse_worksheet_xml_bounded_styled_with_merges(xml, shared_strings, &[]);
    (g, t)
}

fn parse_worksheet_xml_bounded_styled_with_merges(
    xml: &str,
    shared_strings: &[String],
    xf_fmts: &[ExcelNumFmt],
) -> (Vec<Vec<String>>, Vec<[usize; 4]>, bool) {
    let mut cells: Vec<(usize, usize, String)> = Vec::new();
    let mut truncated = false;
    let mut seq_row = 0usize;
    let mut pos = 0usize;

    while let Some(row_start) = find_xml_open_tag(xml, "row", pos) {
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
        while let Some(c_start) = find_xml_open_tag(row_body, "c", c_pos) {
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
            let style_idx = extract_xml_attr(c_attrs, "s").and_then(|s| s.trim().parse::<usize>().ok());
            let num_fmt = style_idx
                .and_then(|i| xf_fmts.get(i).copied())
                .unwrap_or(ExcelNumFmt::General);
            let val = match c_type {
                "s" => extract_xml_tag_text(c_body, "v")
                    .and_then(|v| v.trim().parse::<usize>().ok())
                    .and_then(|idx| shared_strings.get(idx))
                    .cloned()
                    .unwrap_or_default(),
                "inlineStr" => extract_xml_t_runs(c_body),
                "str" | "e" => extract_xml_tag_text(c_body, "v").unwrap_or_default(),
                "b" => match extract_xml_tag_text(c_body, "v").as_deref() {
                    Some("1") => "TRUE".to_string(),
                    Some("0") => "FALSE".to_string(),
                    Some(other) => other.to_string(),
                    None => String::new(),
                },
                _ => {
                    let raw_v = extract_xml_tag_text(c_body, "v").unwrap_or_default();
                    let trimmed = raw_v.trim();
                    if let Ok(num) = trimmed.parse::<f64>() {
                        format_excel_num_with_fmt(num, num_fmt)
                    } else {
                        trimmed.to_string()
                    }
                }
            };
            let val = val.trim().to_string();
            if !val.is_empty() {
                if r_idx >= MAX_XLSX_ROWS || c_idx >= MAX_XLSX_COLS {
                    truncated = true;
                } else {
                    cells.push((r_idx, c_idx, val));
                }
            }
        }
    }

    let mut raw_merges: Vec<[usize; 4]> = Vec::new();
    let mut m_pos = 0usize;
    while let Some(ms) = find_xml_open_tag(xml, "mergeCell", m_pos) {
        let Some(gt) = xml[ms..].find('>') else {
            break;
        };
        let attrs = &xml[ms + 10..ms + gt];
        if let Some(ref_str) = extract_xml_attr(attrs, "ref") {
            if let Some((a, b)) = ref_str.split_once(':') {
                if let (Some((r0, c0)), Some((r1, c1))) = (parse_cell_ref(a.trim()), parse_cell_ref(b.trim())) {
                    if raw_merges.len() < 4096 {
                        raw_merges.push([r0, c0, r1, c1]);
                    }
                }
            }
        }
        m_pos = ms + gt + 1;
    }

    let (grid, merges, build_trunc) = build_bounded_grid_with_merges(cells, &raw_merges);
    (grid, merges, truncated || build_trunc)
}

fn parse_cell_ref(r: &str) -> Option<(usize, usize)> {
    let mut col = 0usize;
    let mut split = 0usize;
    for (i, ch) in r.char_indices() {
        if ch.is_ascii_alphabetic() {
            let digit = (ch.to_ascii_uppercase() as u8 - b'A') as usize + 1;
            col = col.checked_mul(26)?.checked_add(digit)?;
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

fn find_xml_open_tag(xml: &str, tag: &str, mut pos: usize) -> Option<usize> {
    let bytes = xml.as_bytes();
    let tag_bytes = tag.as_bytes();
    while let Some(rel) = xml[pos..].find('<') {
        let lt = pos + rel;
        let after_lt = lt + 1;
        if let Some(tag_end) = after_lt.checked_add(tag_bytes.len()) {
            if bytes.get(after_lt..tag_end) == Some(tag_bytes) {
                match bytes.get(tag_end).copied() {
                    Some(b) if b == b'>' || b == b'/' || b.is_ascii_whitespace() => {
                        return Some(lt);
                    }
                    _ => {}
                }
            }
        }
        pos = after_lt;
    }
    None
}

fn extract_xml_attr<'a>(attrs: &'a str, name: &str) -> Option<&'a str> {
    let bytes = attrs.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let name_start = i;
        while i < bytes.len()
            && !bytes[i].is_ascii_whitespace()
            && bytes[i] != b'='
            && bytes[i] != b'/'
            && bytes[i] != b'>'
        {
            i += 1;
        }
        let attr_name = &attrs[name_start..i];
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i < bytes.len() && bytes[i] == b'=' {
            i += 1;
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if let Some(&quote) = bytes.get(i) {
                if quote == b'"' || quote == b'\'' {
                    i += 1;
                    let val_start = i;
                    if let Some(end_rel) = attrs[val_start..].find(quote as char) {
                        let val = &attrs[val_start..val_start + end_rel];
                        i = val_start + end_rel + 1;
                        if attr_name == name {
                            return Some(val);
                        }
                        continue;
                    } else {
                        break;
                    }
                }
            }
        }
        while i < bytes.len() && !bytes[i].is_ascii_whitespace() {
            i += 1;
        }
    }
    None
}

fn extract_xml_tag_text(xml: &str, tag: &str) -> Option<String> {
    let start = find_xml_open_tag(xml, tag, 0)?;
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
        let Some(ch) = s[i..].chars().next() else {
            break;
        };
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

#[allow(dead_code)]
fn parse_cfb_excel_sheets(data: &[u8]) -> Vec<(String, Option<String>, Vec<Vec<String>>, bool)> {
    parse_cfb_excel_sheets_with_merges(data)
        .into_iter()
        .map(|s| (s.kind, s.sheet_name, s.grid, s.truncated))
        .collect()
}

fn parse_cfb_excel_sheets_with_merges(data: &[u8]) -> Vec<ExtractedSheet> {
    let Some(streams) = parse_cfb_streams(data) else {
        return Vec::new();
    };
    // Prefer embedded OOXML `Package` stream when present (XLSX or DOCX)
    if let Some((_, pkg)) = streams
        .iter()
        .find(|(n, _)| n.eq_ignore_ascii_case("package"))
    {
        if pkg.starts_with(&ZIP_LOCAL_SIG) {
            let sheets = parse_xlsx_sheets_with_merges(pkg);
            if !sheets.is_empty() {
                return sheets
                    .into_iter()
                    .map(|(sheet, grid, merges, trunc)| ExtractedSheet {
                        kind: "xlsx".to_string(),
                        sheet_name: sheet,
                        grid,
                        merges,
                        truncated: trunc,
                    })
                    .collect();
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
    // Otherwise check BIFF8 `Workbook` / `Book` stream
    if let Some((_, wb)) = streams
        .iter()
        .find(|(n, _)| n.eq_ignore_ascii_case("workbook") || n.eq_ignore_ascii_case("book"))
    {
        return parse_biff8_worksheets_with_merges(wb)
            .into_iter()
            .map(|(sheet, grid, merges, trunc)| ExtractedSheet {
                kind: "biff8".to_string(),
                sheet_name: sheet,
                grid,
                merges,
                truncated: trunc,
            })
            .collect();
    }
    Vec::new()
}

fn parse_cfb_streams(data: &[u8]) -> Option<Vec<(String, Vec<u8>)>> {
    if data.len() < 512 || data.len() > crate::DEFAULT_MAX_OLE_BYTES || data[..8] != CFB_MAGIC {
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
    for sec in fat_sectors.into_iter().take(num_fat.min(16_384)) {
        let buf = read_sector(sec)?;
        for chunk in buf.chunks_exact(4) {
            if let Ok(arr) = chunk.try_into() {
                fat.push(u32::from_le_bytes(arr));
            }
        }
    }
    if fat.is_empty() {
        return None;
    }

    let read_fat_chain = |start: u32, max_bytes: Option<usize>| -> Vec<u8> {
        let hard_limit = max_bytes
            .unwrap_or(MAX_CFB_STREAM_BYTES)
            .min(MAX_CFB_STREAM_BYTES);
        let cap = hard_limit
            .min(data.len().saturating_mul(4))
            .min(MAX_CFB_STREAM_BYTES);
        let mut out = Vec::with_capacity(cap);
        let mut cur = start;
        let mut steps = 0usize;
        while cur < CFB_DIFAT_SECTOR && steps <= fat.len() && out.len() < hard_limit {
            let Some(sec_bytes) = read_sector(cur) else {
                break;
            };
            let take = sec_bytes.len().min(hard_limit - out.len());
            out.extend_from_slice(&sec_bytes[..take]);
            if out.len() >= hard_limit {
                break;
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
        let Some(start_sector) = raw.get(116..120).and_then(|b| b.try_into().ok()).map(u32::from_le_bytes) else {
            continue;
        };
        let size = if major <= 3 {
            let Some(sz) = raw.get(120..124).and_then(|b| b.try_into().ok()).map(u32::from_le_bytes) else {
                continue;
            };
            sz as u64
        } else {
            let Some(sz) = raw.get(120..128).and_then(|b| b.try_into().ok()).map(u64::from_le_bytes) else {
                continue;
            };
            sz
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
        .map(|root| {
            let root_cap = usize::try_from(root.size)
                .unwrap_or(MAX_CFB_STREAM_BYTES)
                .min(MAX_CFB_STREAM_BYTES);
            read_fat_chain(root.start_sector, Some(root_cap))
        })
        .unwrap_or_default();

    let mut mini_fat = Vec::new();
    if num_minifat > 0 && first_minifat < CFB_DIFAT_SECTOR {
        let mf_limit = num_minifat
            .saturating_mul(sector_size)
            .min(MAX_CFB_STREAM_BYTES);
        let mf_bytes = read_fat_chain(first_minifat, Some(mf_limit));
        for chunk in mf_bytes.chunks_exact(4) {
            if let Ok(arr) = chunk.try_into() {
                mini_fat.push(u32::from_le_bytes(arr));
            }
        }
    }

    let mut streams = Vec::new();
    let mut total_output_bytes = 0usize;
    for e in entries {
        if e.kind != 2 || e.size == 0 || e.size > MAX_CFB_STREAM_BYTES as u64 {
            continue;
        }
        let remaining_budget = MAX_CFB_STREAM_BYTES.saturating_sub(total_output_bytes);
        if remaining_budget == 0 {
            break;
        }
        let target_size = (e.size as usize).min(remaining_budget);
        let bytes = if e.size < mini_cutoff && !mini_stream.is_empty() && !mini_fat.is_empty() {
            let cap = (e.size as usize)
                .min(data.len().saturating_mul(4))
                .min(MAX_CFB_STREAM_BYTES)
                .min(remaining_budget);
            let mut out = Vec::with_capacity(cap);
            let mut cur = e.start_sector;
            let mut steps = 0usize;
            while cur < CFB_DIFAT_SECTOR && steps <= mini_fat.len() && out.len() < target_size {
                let Some(off) = (cur as usize).checked_mul(mini_sector_size) else {
                    break;
                };
                let Some(end) = off.checked_add(mini_sector_size) else {
                    break;
                };
                let Some(slice) = mini_stream.get(off..end) else {
                    break;
                };
                let take = slice.len().min(target_size - out.len());
                out.extend_from_slice(&slice[..take]);
                cur = mini_fat.get(cur as usize).copied().unwrap_or(CFB_END_OF_CHAIN);
                steps += 1;
            }
            out
        } else {
            read_fat_chain(e.start_sector, Some(target_size))
        };
        total_output_bytes = total_output_bytes.saturating_add(bytes.len());
        streams.push((e.name, bytes));
    }
    Some(streams)
}

/// Minimal BIFF8 (`Workbook` / `Book`) parser supporting `SST`, `LABELSST`, `NUMBER`, `RK`, `MULRK`, `LABEL`.
#[allow(dead_code)]
fn parse_biff8_workbook(data: &[u8]) -> Vec<Vec<String>> {
    parse_biff8_worksheets(data)
        .into_iter()
        .next()
        .map(|(_, g, _)| g)
        .unwrap_or_default()
}

/// Extract ALL non-empty worksheets from a BIFF8 (`Workbook` / `Book`) stream.
fn parse_biff8_worksheets(data: &[u8]) -> Vec<(Option<String>, Vec<Vec<String>>, bool)> {
    parse_biff8_worksheets_with_merges(data)
        .into_iter()
        .map(|(n, g, _, t)| (n, g, t))
        .collect()
}

fn parse_biff8_worksheets_with_merges(
    data: &[u8],
) -> Vec<(Option<String>, Vec<Vec<String>>, Vec<[usize; 4]>, bool)> {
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
    let mut sheet_meta: Vec<(String, bool)> = Vec::new(); // (name, is_hidden)
    let mut active_tab: usize = 0;
    let mut custom_fmts: HashMap<u16, ExcelNumFmt> = HashMap::new();
    let mut xf_fmts: Vec<ExcelNumFmt> = Vec::new();
    let mut sheets_out: Vec<(usize, bool, bool, Option<String>, Vec<Vec<String>>, Vec<[usize; 4]>, bool)> =
        Vec::new();
    let mut cells: Vec<(usize, usize, String)> = Vec::new();
    let mut sheet_merges: Vec<[usize; 4]> = Vec::new();
    let mut in_worksheet = false;
    let mut ws_index = 0usize;
    let mut last_formula_rc: Option<(usize, usize)> = None;

    let flush_sheet = |cells: &mut Vec<(usize, usize, String)>,
                       merges: &mut Vec<[usize; 4]>,
                       ws_idx: usize,
                       active_tab: usize,
                       sheet_meta: &[(String, bool)],
                       sheets_out: &mut Vec<(
                           usize,
                           bool,
                           bool,
                           Option<String>,
                           Vec<Vec<String>>,
                           Vec<[usize; 4]>,
                           bool,
                       )>| {
        if cells.is_empty() {
            merges.clear();
            return;
        }
        let taken = std::mem::take(cells);
        let taken_merges = std::mem::take(merges);
        let (grid, out_merges, trunc) = build_bounded_grid_with_merges(taken, &taken_merges);
        if !grid.is_empty() {
            let (name, is_hidden) = sheet_meta
                .get(ws_idx)
                .map(|(n, h)| (Some(n.clone()), *h))
                .unwrap_or((None, false));
            let is_active = ws_idx == active_tab && !is_hidden;
            sheets_out.push((ws_idx, is_active, is_hidden, name, grid, out_merges, trunc));
        }
    };

    for (op, chunks) in records {
        let p = chunks[0];
        match op {
            0x003D if p.len() >= 12 => {
                // WINDOW1: itabCur (selected worksheet index) at bytes 10..12
                active_tab = u16::from_le_bytes([p[10], p[11]]) as usize;
            }
            0x041E if p.len() >= 5 => {
                // FORMAT: ifmt (u16) + cch (u16) + flags (u8) + string
                let ifmt = u16::from_le_bytes([p[0], p[1]]);
                let cch = u16::from_le_bytes([p[2], p[3]]) as usize;
                let flags = p[4];
                let code = decode_biff8_inline_str(&p[5..], cch, (flags & 1) != 0);
                custom_fmts.insert(ifmt, classify_excel_format_code(&code));
            }
            0x00E0 if p.len() >= 4 => {
                // XF: ifmt at bytes 2..4
                let ifmt = u16::from_le_bytes([p[2], p[3]]);
                let fmt = custom_fmts
                    .get(&ifmt)
                    .copied()
                    .unwrap_or_else(|| builtin_excel_num_fmt(ifmt));
                xf_fmts.push(fmt);
            }
            0x0085 if p.len() >= 8 => {
                // BOUNDSHEET: hsState (visibility) at p[4] & 0x03 (0=visible, 1=hidden, 2=veryHidden)
                let is_hidden = (p[4] & 0x03) != 0;
                let cch = p[6] as usize;
                let flags = p[7];
                let name = decode_biff8_inline_str(&p[8..], cch, (flags & 1) != 0);
                sheet_meta.push((name.trim().to_string(), is_hidden));
            }
            0x0809 if p.len() >= 4 => {
                // BOF: substream type 0x0010 = worksheet
                let dt = u16::from_le_bytes([p[2], p[3]]);
                if dt == 0x0010 {
                    if in_worksheet {
                        flush_sheet(
                            &mut cells,
                            &mut sheet_merges,
                            ws_index,
                            active_tab,
                            &sheet_meta,
                            &mut sheets_out,
                        );
                        ws_index += 1;
                    }
                    in_worksheet = true;
                } else {
                    in_worksheet = false;
                }
                last_formula_rc = None;
            }
            0x000A => {
                // EOF
                if in_worksheet {
                    flush_sheet(
                        &mut cells,
                        &mut sheet_merges,
                        ws_index,
                        active_tab,
                        &sheet_meta,
                        &mut sheets_out,
                    );
                    ws_index += 1;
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
                        cells.push((r, c, t));
                    }
                }
                last_formula_rc = None;
            }
            0x0203 if in_worksheet && p.len() >= 14 => {
                // NUMBER (ixfe at 4..6)
                let r = u16::from_le_bytes([p[0], p[1]]) as usize;
                let c = u16::from_le_bytes([p[2], p[3]]) as usize;
                let ixfe = u16::from_le_bytes([p[4], p[5]]) as usize;
                let fmt = xf_fmts.get(ixfe).copied().unwrap_or(ExcelNumFmt::General);
                if let Some(arr) = p.get(6..14).and_then(|s| s.try_into().ok()) {
                    let val = f64::from_le_bytes(arr);
                    if val.is_finite() {
                        cells.push((r, c, format_excel_num_with_fmt(val, fmt)));
                    }
                }
                last_formula_rc = None;
            }
            0x027E if in_worksheet && p.len() >= 10 => {
                // RK (ixfe at 4..6)
                let r = u16::from_le_bytes([p[0], p[1]]) as usize;
                let c = u16::from_le_bytes([p[2], p[3]]) as usize;
                let ixfe = u16::from_le_bytes([p[4], p[5]]) as usize;
                let fmt = xf_fmts.get(ixfe).copied().unwrap_or(ExcelNumFmt::General);
                let rk = u32::from_le_bytes([p[6], p[7], p[8], p[9]]);
                let val = decode_biff8_rk(rk);
                if val.is_finite() {
                    cells.push((r, c, format_excel_num_with_fmt(val, fmt)));
                }
                last_formula_rc = None;
            }
            0x00BD if in_worksheet && p.len() >= 6 => {
                // MULRK (each entry: ixfe u16 + rk u32)
                let r = u16::from_le_bytes([p[0], p[1]]) as usize;
                let c_first = u16::from_le_bytes([p[2], p[3]]) as usize;
                let n_rks = (p.len() - 6) / 6;
                for k in 0..n_rks {
                    let base = 4 + k * 6;
                    let ixfe = p
                        .get(base..base + 2)
                        .and_then(|s| s.try_into().ok())
                        .map(u16::from_le_bytes)
                        .unwrap_or(0) as usize;
                    let fmt = xf_fmts.get(ixfe).copied().unwrap_or(ExcelNumFmt::General);
                    let Some(rk_bytes) = p.get(base + 2..base + 6).and_then(|s| s.try_into().ok()) else {
                        break;
                    };
                    let rk = u32::from_le_bytes(rk_bytes);
                    let val = decode_biff8_rk(rk);
                    if val.is_finite() {
                        let c = c_first + k;
                        cells.push((r, c, format_excel_num_with_fmt(val, fmt)));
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
                    cells.push((r, c, t));
                }
                last_formula_rc = None;
            }
            0x0006 if in_worksheet && p.len() >= 14 => {
                // FORMULA cached value (ixfe at 4..6)
                let r = u16::from_le_bytes([p[0], p[1]]) as usize;
                let c = u16::from_le_bytes([p[2], p[3]]) as usize;
                let ixfe = u16::from_le_bytes([p[4], p[5]]) as usize;
                let fmt = xf_fmts.get(ixfe).copied().unwrap_or(ExcelNumFmt::General);
                let res = &p[6..14];
                if res[6] != 0xFF || res[7] != 0xFF {
                    if let Ok(arr) = res.try_into() {
                        let val = f64::from_le_bytes(arr);
                        if val.is_finite() {
                            cells.push((r, c, format_excel_num_with_fmt(val, fmt)));
                        }
                    }
                    last_formula_rc = None;
                } else if res[0] == 0 {
                    last_formula_rc = Some((r, c));
                }
            }
            0x00E5 if in_worksheet && p.len() >= 2 => {
                // MERGECELLS: cmcs (u16) followed by Ref8U ranges (rwFirst, rwLast, colFirst, colLast)
                let cmcs = u16::from_le_bytes([p[0], p[1]]) as usize;
                let max_entries = ((p.len() - 2) / 8).min(cmcs).min(4096);
                for k in 0..max_entries {
                    let b = &p[2 + k * 8..2 + (k + 1) * 8];
                    let r0 = u16::from_le_bytes([b[0], b[1]]) as usize;
                    let r1 = u16::from_le_bytes([b[2], b[3]]) as usize;
                    let c0 = u16::from_le_bytes([b[4], b[5]]) as usize;
                    let c1 = u16::from_le_bytes([b[6], b[7]]) as usize;
                    if sheet_merges.len() < 4096 {
                        sheet_merges.push([r0, c0, r1, c1]);
                    }
                }
                last_formula_rc = None;
            }
            0x0207 if in_worksheet && p.len() >= 3 => {
                // STRING (follows FORMULA with string result)
                if let Some((r, c)) = last_formula_rc.take() {
                    let cch = u16::from_le_bytes([p[0], p[1]]) as usize;
                    let flags = p[2];
                    let s = decode_biff8_inline_str(&p[3..], cch, (flags & 1) != 0);
                    let t = s.trim().to_string();
                    if !t.is_empty() {
                        cells.push((r, c, t));
                    }
                }
            }
            _ => {
                last_formula_rc = None;
            }
        }
    }

    if in_worksheet {
        flush_sheet(
            &mut cells,
            &mut sheet_merges,
            ws_index,
            active_tab,
            &sheet_meta,
            &mut sheets_out,
        );
    }
    sheets_out.sort_by_key(|(idx, is_active, is_hidden, _, _, _, _)| (!*is_active, *is_hidden, *idx));
    sheets_out
        .into_iter()
        .map(|(_, _, _, name, grid, merges, trunc)| (name, grid, merges, trunc))
        .collect()
}

// ---------------------------------------------------------------------------
// Case 3: Word OOXML (`Package` -> `word/document.xml`), Native Bitmap (`Ole10Native`),
// and Windows Metafile/Enhanced Metafile (`\u{2}OlePres000` EMF/WMF) Fallbacks
// ---------------------------------------------------------------------------

fn collect_word_text_runs(xml: &str) -> String {
    let mut out = String::new();
    let mut pos = 0usize;
    while let Some(st) = find_xml_open_tag(xml, "w:t", pos) {
        let Some(gt) = xml[st..].find('>') else {
            break;
        };
        if gt > 0 && xml.as_bytes()[st + gt - 1] == b'/' {
            pos = st + gt + 1;
            continue;
        }
        let body_start = st + gt + 1;
        let Some(end_rel) = xml[body_start..].find("</w:t>") else {
            break;
        };
        out.push_str(&unescape_xml(&xml[body_start..body_start + end_rel]));
        pos = body_start + end_rel + 6;
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn parse_docx_zip(zip_bytes: &[u8]) -> Vec<(String, Vec<Vec<String>>)> {
    let files = read_zip_entries(zip_bytes);
    let Some((_, doc_xml_bytes)) = files
        .iter()
        .find(|(n, _)| n.eq_ignore_ascii_case("word/document.xml"))
    else {
        return Vec::new();
    };
    let xml = String::from_utf8_lossy(doc_xml_bytes);
    let mut out = Vec::new();

    let mut pos = 0usize;
    let mut tbl_idx = 0usize;
    while let Some(ts) = find_xml_open_tag(&xml, "w:tbl", pos) {
        let Some(gt) = xml[ts..].find('>') else {
            break;
        };
        let bs = ts + gt + 1;
        let Some(te_rel) = xml[bs..].find("</w:tbl>") else {
            break;
        };
        let tbl_body = &xml[bs..bs + te_rel];
        pos = bs + te_rel + 8;

        let mut rows: Vec<Vec<String>> = Vec::new();
        let mut rpos = 0usize;
        while let Some(rs) = find_xml_open_tag(tbl_body, "w:tr", rpos) {
            let Some(rgt) = tbl_body[rs..].find('>') else {
                break;
            };
            let rbs = rs + rgt + 1;
            let Some(re_rel) = tbl_body[rbs..].find("</w:tr>") else {
                break;
            };
            let tr_body = &tbl_body[rbs..rbs + re_rel];
            rpos = rbs + re_rel + 7;

            let mut row = Vec::new();
            let mut cpos = 0usize;
            while let Some(cs) = find_xml_open_tag(tr_body, "w:tc", cpos) {
                let Some(cgt) = tr_body[cs..].find('>') else {
                    break;
                };
                let cbs = cs + cgt + 1;
                let Some(ce_rel) = tr_body[cbs..].find("</w:tc>") else {
                    break;
                };
                row.push(collect_word_text_runs(&tr_body[cbs..cbs + ce_rel]));
                cpos = cbs + ce_rel + 7;
            }
            if row.iter().any(|c| !c.is_empty()) {
                rows.push(row);
            }
            if rows.len() >= MAX_XLSX_ROWS {
                break;
            }
        }
        if !rows.is_empty() {
            let max_c = rows.iter().map(|r| r.len()).max().unwrap_or(1);
            for r in &mut rows {
                r.resize(max_c, String::new());
            }
            tbl_idx += 1;
            out.push((format!("WordTable{tbl_idx}"), rows));
        }
    }

    if out.is_empty() {
        let mut paras: Vec<Vec<String>> = Vec::new();
        let mut ppos = 0usize;
        while let Some(ps) = find_xml_open_tag(&xml, "w:p", ppos) {
            let Some(pgt) = xml[ps..].find('>') else {
                break;
            };
            if pgt > 0 && xml.as_bytes()[ps + pgt - 1] == b'/' {
                ppos = ps + pgt + 1;
                continue;
            }
            let pbs = ps + pgt + 1;
            let Some(pe_rel) = xml[pbs..].find("</w:p>") else {
                break;
            };
            let line = collect_word_text_runs(&xml[pbs..pbs + pe_rel]);
            if !line.is_empty() {
                paras.push(vec![line]);
            }
            ppos = pbs + pe_rel + 6;
            if paras.len() >= MAX_XLSX_ROWS {
                break;
            }
        }
        if !paras.is_empty() {
            out.push(("WordDocument".to_string(), paras));
        }
    }
    out
}

pub(crate) fn extract_ole_visual_fallback(
    ole: &acadrust::entities::Ole2Frame,
) -> Option<OleVisualPayload> {
    if ole.ole_object_type == OleObjectType::Link {
        return None;
    }
    let raw_payload = ole.encoded_payload();
    let payload = unwrap_ole_frame_payload(&raw_payload);
    if !payload.starts_with(&CFB_MAGIC) {
        return None;
    }
    let streams = parse_cfb_streams(payload)?;

    // 1. Check Ole10Native embedded bitmap/raster (e.g. PBrush BMP / PNG / JPEG)
    for (name, bytes) in &streams {
        let lower = name.trim_start_matches(['\u{1}', '\u{2}', '\u{3}']).to_ascii_lowercase();
        if lower.contains("ole10native") {
            let search_lim = bytes.len().min(512);
            for off in 0..search_lim {
                let slice = &bytes[off..];
                let looks_bmp = slice.len() > 26
                    && slice[0] == b'B'
                    && slice[1] == b'M'
                    && u32::from_le_bytes([slice[2], slice[3], slice[4], slice[5]]) as usize
                        <= slice.len() + 16;
                let looks_png = slice.starts_with(&[0x89, b'P', b'N', b'G']);
                let looks_jpg = slice.starts_with(&[0xFF, 0xD8, 0xFF]);
                if looks_bmp || looks_png || looks_jpg {
                    if let Ok(dec) =
                        decode_raster_image_from_bytes(slice, PathBuf::from("ole10native.bmp"), None)
                    {
                        return Some(OleVisualPayload::Raster(dec));
                    }
                }
            }
        }
    }

    // 2. Check `\u{2}OlePres000` (WMF / EMF / CF_DIB presentation stream)
    // Note: Excel/Word embeds EMF chunks as META_ESCAPE (`WMFC`) records *inside* a complete WMF container.
    // Always parse the outer WMF first (falling back to reassembled WMFC EMF if the WMF contains no GDI primitives),
    // before scanning for standalone EMF headers—otherwise scanning `+102` matches only the first 8KB WMFC chunk!
    for (name, pres) in &streams {
        let clean = name.trim_start_matches(['\u{1}', '\u{2}', '\u{3}']).to_ascii_lowercase();
        if !clean.starts_with("olepres") || pres.len() < 44 {
            continue;
        }
        let scan_end = pres.len().min(256);
        // Probe Aldus Placeable WMF header or standard WMF header (`01 00 09 00 00 03`)
        for off in 0..scan_end.saturating_sub(18) {
            if pres[off..off + 4] == [0xD7, 0xCD, 0xC6, 0x9A] && off + 28 <= pres.len() {
                if let Some(vec_cmds) = parse_wmf_bytes(&pres[off + 22..]) {
                    return Some(OleVisualPayload::Vector(vec_cmds));
                }
                if let Some(emf_bytes) = reassemble_wmf_wmfc(&pres[off + 22..]) {
                    if let Some(vec_cmds) = parse_emf_bytes(&emf_bytes) {
                        return Some(OleVisualPayload::Vector(vec_cmds));
                    }
                }
            }
            if pres[off..off + 6] == [0x01, 0x00, 0x09, 0x00, 0x00, 0x03] {
                if let Some(vec_cmds) = parse_wmf_bytes(&pres[off..]) {
                    return Some(OleVisualPayload::Vector(vec_cmds));
                }
                if let Some(emf_bytes) = reassemble_wmf_wmfc(&pres[off..]) {
                    if let Some(vec_cmds) = parse_emf_bytes(&emf_bytes) {
                        return Some(OleVisualPayload::Vector(vec_cmds));
                    }
                }
            }
        }
        // Probe standalone EMF header signature (EMR_HEADER=1, nSize>=88, " EMF" at +40)
        for off in 0..scan_end.saturating_sub(44) {
            if pres[off..off + 4] == [0x01, 0x00, 0x00, 0x00]
                && pres[off + 40..off + 44] == [0x20, 0x45, 0x4D, 0x46]
            {
                if let Some(vec_cmds) = parse_emf_bytes(&pres[off..]) {
                    return Some(OleVisualPayload::Vector(vec_cmds));
                }
            }
        }
        // Probe raw DIB inside OlePres
        for off in 0..scan_end.saturating_sub(40) {
            let hdr_sz = u32::from_le_bytes([pres[off], pres[off + 1], pres[off + 2], pres[off + 3]]);
            if hdr_sz == 40 {
                let w = i32::from_le_bytes([pres[off + 4], pres[off + 5], pres[off + 6], pres[off + 7]]);
                let h = i32::from_le_bytes([pres[off + 8], pres[off + 9], pres[off + 10], pres[off + 11]]);
                if (1..=8192).contains(&w) && (1..=8192).contains(&h.abs()) {
                    if let Ok(dec) = decode_raster_image_from_bytes(
                        &pres[off..],
                        PathBuf::from("olepres.bmp"),
                        None,
                    ) {
                        return Some(OleVisualPayload::Raster(dec));
                    }
                }
            }
        }
    }
    None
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
    for (_, p, h, _) in &texts {
        xmin = xmin.min(p[0]);
        xmax = xmax.max(p[0] + h * 0.6);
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
                // EMR_EXTTEXTOUTA / EMR_EXTTEXTOUTW (`EMRTEXT` starts at +36)
                if let (Some(rx), Some(ry), Some(n_chars), Some(off_str)) = (
                    rd_i32(off + 36),
                    rd_i32(off + 40),
                    rd_u32(off + 44),
                    rd_u32(off + 48),
                ) {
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

/// Reassemble multi-chunk `META_ESCAPE` (`0x0626`, MFCOMMENT `"WMFC"`) embedded EMF records from a WMF container.
fn reassemble_wmf_wmfc(data: &[u8]) -> Option<Vec<u8>> {
    if data.len() < 18 {
        return None;
    }
    let hdr_words = u16::from_le_bytes([data[2], data[3]]) as usize;
    let mut off = hdr_words.saturating_mul(2);
    if off < 18 || off > data.len() {
        return None;
    }
    let mut out = Vec::new();
    for _ in 0..100_000 {
        if off + 6 > data.len() {
            break;
        }
        let words = u32::from_le_bytes([data[off], data[off + 1], data[off + 2], data[off + 3]]) as usize;
        let func = u16::from_le_bytes([data[off + 4], data[off + 5]]);
        let rec_bytes = words.saturating_mul(2);
        if func == 0x0000 || rec_bytes < 6 || off + rec_bytes > data.len() {
            break;
        }
        if func == 0x0626 && rec_bytes >= 44 {
            let esc = u16::from_le_bytes([data[off + 6], data[off + 7]]);
            if esc == 0x000F && data.get(off + 10..off + 14) == Some(b"WMFC") {
                let chunk_sz = u32::from_le_bytes([
                    data[off + 36],
                    data[off + 37],
                    data[off + 38],
                    data[off + 39],
                ]) as usize;
                let ds = off + 44;
                let de = ds.saturating_add(chunk_sz).min(off + rec_bytes);
                if ds < de && out.len().saturating_add(de - ds) <= 32 * 1024 * 1024 {
                    out.extend_from_slice(&data[ds..de]);
                }
            }
        }
        off += rec_bytes;
    }
    if out.len() >= 88 && out.get(40..44) == Some(b" EMF") {
        Some(out)
    } else {
        None
    }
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
        self.skip(c_run.saturating_mul(4).saturating_add(cb_ext));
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ExcelNumFmt {
    General,
    Fixed(u8),
    Percent(u8),
}

fn builtin_excel_num_fmt(id: u16) -> ExcelNumFmt {
    match id {
        1 | 3 | 5 | 6 | 37 | 38 => ExcelNumFmt::Fixed(0),
        2 | 4 | 7 | 8 | 39 | 40 => ExcelNumFmt::Fixed(2),
        9 => ExcelNumFmt::Percent(0),
        10 => ExcelNumFmt::Percent(2),
        _ => ExcelNumFmt::General,
    }
}

fn classify_excel_format_code(code: &str) -> ExcelNumFmt {
    // Only inspect the positive-number section (before the first ';')
    let pos_sec = code.split(';').next().unwrap_or(code);
    // Strip quoted literals and bracketed color/locale tokens
    let mut cleaned = String::with_capacity(pos_sec.len());
    let mut in_quote = false;
    let mut in_bracket = false;
    let mut escaped = false;
    for ch in pos_sec.chars() {
        if escaped {
            escaped = false;
            continue;
        }
        if ch == '\\' {
            escaped = true;
            continue;
        }
        if ch == '"' {
            in_quote = !in_quote;
            continue;
        }
        if in_quote {
            continue;
        }
        if ch == '[' {
            in_bracket = true;
            continue;
        }
        if ch == ']' {
            in_bracket = false;
            continue;
        }
        if !in_bracket {
            cleaned.push(ch);
        }
    }
    if cleaned.eq_ignore_ascii_case("general") || cleaned.trim().is_empty() {
        return ExcelNumFmt::General;
    }
    // Skip date/time formats so we don't misformat serial dates
    if cleaned.chars().any(|c| matches!(c, 'y' | 'Y' | 'd' | 'D' | 'h' | 'H' | 's' | 'S')) {
        return ExcelNumFmt::General;
    }
    let is_pct = cleaned.contains('%');
    if let Some(dot) = cleaned.find('.') {
        let decs = cleaned[dot + 1..]
            .chars()
            .take_while(|c| matches!(c, '0' | '#' | '?'))
            .count()
            .min(6) as u8;
        if is_pct {
            ExcelNumFmt::Percent(decs)
        } else {
            ExcelNumFmt::Fixed(decs)
        }
    } else if is_pct {
        ExcelNumFmt::Percent(0)
    } else if cleaned.contains('0') || cleaned.contains('#') {
        ExcelNumFmt::Fixed(0)
    } else {
        ExcelNumFmt::General
    }
}

fn format_excel_num_with_fmt(v: f64, fmt: ExcelNumFmt) -> String {
    if !v.is_finite() {
        return String::new();
    }
    match fmt {
        ExcelNumFmt::Percent(dp) => {
            let pct = v * 100.0;
            let s = format!("{pct:.*}", dp as usize);
            let trimmed = if dp > 0 {
                s.trim_end_matches('0').trim_end_matches('.')
            } else {
                s.as_str()
            };
            format!("{trimmed}%")
        }
        ExcelNumFmt::Fixed(dp) => {
            let s = format!("{v:.*}", dp as usize);
            if dp > 0 && s.contains('.') {
                let t = s.trim_end_matches('0').trim_end_matches('.');
                if t == "-0" {
                    "0".to_string()
                } else {
                    t.to_string()
                }
            } else if s == "-0" {
                "0".to_string()
            } else {
                s
            }
        }
        ExcelNumFmt::General => format_excel_num(v),
    }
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
            handle: None,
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

    #[test]
    fn test_xlsx_oom_guard_and_multisheet_and_block_ole() {
        // Sheet 1 has normal cells plus an XFD1048576 outlier cell (must NOT OOM!)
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
        doc.add_entity(EntityType::Insert(ins)).unwrap();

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
    fn test_parse_cell_ref_overflow_returns_none() {
        assert_eq!(parse_cell_ref("A1"), Some((0, 0)));
        assert_eq!(parse_cell_ref("XFD1048576"), Some((1_048_575, 16_383)));
        assert_eq!(parse_cell_ref("ZZZZZZZZZZZZZZZZZZZZ1"), None);
        assert_eq!(parse_cell_ref("AAAAAAAAAAAAAAAAAAAAAAAAAAAAAA1"), None);
        assert_eq!(parse_cell_ref("A99999999999999999999999999999"), None);
        assert_eq!(parse_cell_ref("123"), None);
        assert_eq!(parse_cell_ref("A"), None);
    }

    #[test]
    fn test_read_zip_malformed_bounds_no_panic() {
        // Empty / truncated header
        assert!(read_zip_via_local_headers(b"").is_empty());
        assert!(read_zip_via_local_headers(b"PK\x03\x04short").is_empty());

        // Local header claiming huge fname_len / extra_len / comp_size past buffer end
        let mut bad_local = Vec::new();
        bad_local.extend_from_slice(&ZIP_LOCAL_SIG);
        bad_local.resize(30, 0);
        // comp_size = 0xFFFF_FFFF (bytes 18..22)
        bad_local[18..22].copy_from_slice(&u32::MAX.to_le_bytes());
        // fname_len = 0xFFFF (bytes 26..28), extra_len = 0xFFFF (bytes 28..30)
        bad_local[26..28].copy_from_slice(&u16::MAX.to_le_bytes());
        bad_local[28..30].copy_from_slice(&u16::MAX.to_le_bytes());
        assert!(read_zip_via_local_headers(&bad_local).is_empty());
        assert!(read_zip_entries(&bad_local).is_empty());

        // Also test fname_len exceeding remaining buffer when comp_size=0
        let mut bad_fname = Vec::new();
        bad_fname.extend_from_slice(&ZIP_LOCAL_SIG);
        bad_fname.resize(30, 0);
        bad_fname[26..28].copy_from_slice(&500u16.to_le_bytes());
        assert!(read_zip_via_local_headers(&bad_fname).is_empty());
    }

    #[test]
    fn test_xml_attr_and_tag_boundaries_ignore_prefixes() {
        assert_eq!(extract_xml_attr(r#"xr="Z99" r="B2" customt="x" t="s""#, "r"), Some("B2"));
        assert_eq!(extract_xml_attr(r#"xr="Z99" customt="x" t="s""#, "t"), Some("s"));
        assert_eq!(extract_xml_attr(r#"xr="Z99" note="r='A1'" r="C3""#, "r"), Some("C3"));
        assert_eq!(extract_xml_attr(r#"xr="Z99""#, "r"), None);

        assert_eq!(
            extract_xml_tag_text("<val>999</val><vt>ignore</vt><v>42</v>", "v").as_deref(),
            Some("42")
        );
        assert_eq!(extract_xml_tag_text("<val>999</val>", "v"), None);
    }

    #[test]
    fn test_fix_mojibake_cjk_latin1_decodes_gb18030_only_when_valid() {
        let (encoded, _, _) = encoding_rs::GB18030.encode("设计参数表");
        let latin1_mojibake: String = encoded.iter().map(|&b| b as char).collect();
        assert_eq!(fix_mojibake_cjk_latin1(&latin1_mojibake), "设计参数表");
        assert_eq!(fix_mojibake_cjk_latin1("Plain ASCII 123"), "Plain ASCII 123");
        assert_eq!(fix_mojibake_cjk_latin1("正常中文"), "正常中文");
    }

    #[test]
    fn test_xlsx_and_biff8_merges_and_compaction_remap() {
        let ws_xml = r#"<?xml version="1.0"?>
        <worksheet>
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
        let (grid, merges, trunc) = parse_worksheet_xml_bounded_styled_with_merges(ws_xml, &[], &[]);
        assert!(!trunc);
        // Leading empty row/col compacted; interior empty row 4 preserved -> 4 rows, B2:C3 => (0,0..=1,1)
        assert_eq!(grid.len(), 4);
        assert_eq!(grid[0], vec!["Header", "", "Val"]);
        assert_eq!(grid[3], vec!["", "", "99"]);
        assert_eq!(merges, vec![[0, 0, 1, 1]]);

        let mut biff = Vec::new();
        let push_rec = |buf: &mut Vec<u8>, op: u16, payload: &[u8]| {
            buf.extend_from_slice(&op.to_le_bytes());
            buf.extend_from_slice(&(payload.len() as u16).to_le_bytes());
            buf.extend_from_slice(payload);
        };
        let mut bof_wb = vec![0u8; 16];
        bof_wb[2] = 0x05;
        push_rec(&mut biff, 0x0809, &bof_wb);
        let mut bs = vec![0, 0, 0, 0, 0, 0, 4, 0];
        bs.extend_from_slice(b"Main");
        push_rec(&mut biff, 0x0085, &bs);
        // SST (0x00FC): cstTotal=1, cstUnique=1, string0: cch=1(u16), flags=0(u8), 'A'
        let mut sst_rec = Vec::new();
        sst_rec.extend_from_slice(&1u32.to_le_bytes());
        sst_rec.extend_from_slice(&1u32.to_le_bytes());
        sst_rec.extend_from_slice(&1u16.to_le_bytes());
        sst_rec.push(0);
        sst_rec.push(b'A');
        push_rec(&mut biff, 0x00FC, &sst_rec);
        push_rec(&mut biff, 0x000A, &[]);
        let mut bof_ws = vec![0u8; 16];
        bof_ws[2] = 0x10;
        push_rec(&mut biff, 0x0809, &bof_ws);
        // LABELSST (0x00FD) at (0,0), xf=0, sst_idx=0
        let lbl = vec![0u8; 10];
        push_rec(&mut biff, 0x00FD, &lbl);
        let mut num = vec![1, 0, 1, 0, 0, 0];
        num.extend_from_slice(&42.0f64.to_le_bytes());
        push_rec(&mut biff, 0x0203, &num);
        let mut mc = Vec::new();
        mc.extend_from_slice(&1u16.to_le_bytes());
        mc.extend_from_slice(&0u16.to_le_bytes());
        mc.extend_from_slice(&0u16.to_le_bytes());
        mc.extend_from_slice(&0u16.to_le_bytes());
        mc.extend_from_slice(&1u16.to_le_bytes());
        push_rec(&mut biff, 0x00E5, &mc);
        push_rec(&mut biff, 0x000A, &[]);

        let ws_list = parse_biff8_worksheets_with_merges(&biff);
        assert_eq!(ws_list.len(), 1);
        assert_eq!(ws_list[0].0.as_deref(), Some("Main"));
        assert_eq!(ws_list[0].1[0], vec!["A", ""]);
        assert_eq!(ws_list[0].1[1], vec!["", "42"]);
        assert_eq!(ws_list[0].2, vec![[0, 0, 0, 1]]);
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
}
