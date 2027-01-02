use acadrust::EntityType;
use std::collections::HashSet;

use super::context::{DocViewContext, Rotation2D};
use super::norm_coord;
use crate::dimensions_scale::{GridCellItem, NativeTableItem};
use crate::geometry_core::{entity_bbox_rotated_indexed, is_finite_box, TextItem};
use crate::hatch_table;
use crate::scene_ir::SceneMat2D;
use crate::text_decode::{
    resolve_field_object_text_with_ctx, resolve_table_cell_cached_text_with_ctx,
    resolve_table_cell_text_with_ctx,
};

pub(crate) struct TablePlacement<'a> {
    pub layer: &'a str,
    pub aci: u16,
    pub rgb: Option<[u8; 3]>,
    pub mat: SceneMat2D,
    pub rotation: Rotation2D,
    pub space_tag: Option<&'a str>,
    pub clips: &'a [crate::scene_ir::ActiveClip],
}

impl TablePlacement<'_> {
    #[inline]
    pub(crate) fn in_clip(&self, wx: f64, wy: f64) -> bool {
        self.clips.iter().all(|clip| clip.passes(wx, wy))
    }
}

pub(crate) struct TableOutputSink<'a> {
    pub out_texts: &'a mut Vec<TextItem>,
    pub out_tables: &'a mut Vec<NativeTableItem>,
    pub non_finite_table_count: &'a mut usize,
}

/// Shared XCLIP gate for ACAD_TABLE_CELL rows and `native_tables[].grid/rows/cells`, so
/// `inspect --full` and its `query` replay count the same cells. When clips are active and
/// no layout is available (e.g. tables above `MAX_TABLE_LAYOUT_CELLS`), fail closed so
/// unverified cells never leak into `grid`/`rows`/`cells` while replay skips them.
fn decode_table_block_text(
    doc: &acadrust::CadDocument,
    ctx: &DocViewContext<'_>,
    decode_ctx: &crate::decode_ctx::DocDecodeCtx,
    be: &EntityType,
) -> Option<(f64, f64, String)> {
    let (xdict, raw_value, style, syntax, pt) = match be {
        EntityType::MText(m) => (
            m.common.xdictionary_handle,
            m.value.as_str(),
            m.style.as_str(),
            crate::decode_ctx::HostTextSyntax::MText,
            m.insertion_point,
        ),
        EntityType::Text(t) => (
            t.common.xdictionary_handle,
            t.value.as_str(),
            t.style.as_str(),
            crate::decode_ctx::HostTextSyntax::SingleLine,
            t.insertion_point,
        ),
        _ => return None,
    };
    let sfont = ctx.primary_decode_font(style);
    let raw = decode_ctx
        .resolve_entity_field_text(doc, xdict, sfont, syntax)
        .unwrap_or_else(|| match syntax {
            crate::decode_ctx::HostTextSyntax::MText => decode_ctx.strip_mtext(raw_value, sfont),
            crate::decode_ctx::HostTextSyntax::SingleLine => decode_ctx.decode_text(raw_value, sfont),
        });
    let s = raw.replace('\n', " ").trim().to_string();
    (!s.is_empty()).then_some((pt.x, pt.y, s))
}

fn table_cell_in_clip(
    layout: Option<&hatch_table::MergedTableLayout>,
    cell_pos: (usize, usize),
    placement: &TablePlacement<'_>,
) -> bool {
    if placement.clips.is_empty() {
        return true;
    }
    let Some(layout) = layout else {
        return false;
    };
    let wbounds = layout.cell_bounds(cell_pos.0, cell_pos.1, |x, y| placement.mat.apply(x, y));
    placement.in_clip((wbounds[0] + wbounds[2]) * 0.5, (wbounds[1] + wbounds[3]) * 0.5)
}

pub(crate) fn extract_table_entity(
    ctx: &DocViewContext<'_>,
    e: &EntityType,
    tb: &acadrust::entities::Table,
    placement: &TablePlacement<'_>,
    sink: &mut TableOutputSink<'_>,
) {
    let doc = ctx.doc;
    let decode_ctx = &ctx.decode_ctx;
    let mat = placement.mat;
    let rot = placement.rotation;
    let ly = placement.layer;
    let aci = placement.aci;
    let rgb = placement.rgb;

    let handle_str = Some(format!("{:X}", tb.common.handle.value()));
    // Same layout `query` (Scene IR) and `rich_ir` use, so the extent follows the table's
    // flow direction and is projected corner by corner through `mat` (#1710).
    let merged_layout = hatch_table::MergedTableLayout::from_table_with_doc(Some(doc), tb);
    let world_corners: [(f64, f64); 4] = match &merged_layout {
        Some(layout) => layout.outer_corners_world().map(|(x, y)| mat.apply(x, y)),
        None => {
            let raw_bb = entity_bbox_rotated_indexed(
                doc,
                e,
                &ctx.blk_bboxes,
                Some(&ctx.xclip_index),
                1.0,
                0.0,
                false,
            )
            .unwrap_or((
                tb.insertion_point.x,
                tb.insertion_point.y,
                tb.insertion_point.x,
                tb.insertion_point.y,
            ));
            [
                mat.apply(raw_bb.0, raw_bb.1),
                mat.apply(raw_bb.2, raw_bb.1),
                mat.apply(raw_bb.2, raw_bb.3),
                mat.apply(raw_bb.0, raw_bb.3),
            ]
        }
    };
    let world_center = (
        0.25 * world_corners.iter().map(|c| c.0).sum::<f64>(),
        0.25 * world_corners.iter().map(|c| c.1).sum::<f64>(),
    );
    let bb = {
        let mut xmin = f64::INFINITY;
        let mut ymin = f64::INFINITY;
        let mut xmax = f64::NEG_INFINITY;
        let mut ymax = f64::NEG_INFINITY;
        for (wx, wy) in world_corners {
            let (rx, ry) = rot.rotate_xy(wx, wy);
            xmin = xmin.min(rx);
            ymin = ymin.min(ry);
            xmax = xmax.max(rx);
            ymax = ymax.max(ry);
        }
        if is_finite_box((xmin, ymin, xmax, ymax)) {
            (xmin, ymin, xmax, ymax)
        } else {
            // Never fabricate `(0, 0, 0, 0)` for a table with non-finite coordinates (#5.16).
            *sink.non_finite_table_count += 1;
            return;
        }
    };

    let mut cell_count = 0usize;
    let mut blk_texts: Vec<(f64, f64, String)> = Vec::new();
    if !tb.block_name.is_empty() {
        if let Some(tbr) = doc.block_records.get(&tb.block_name) {
            for &bh in &tbr.entity_handles {
                if let Some(be) = doc.get_entity(bh) {
                    if let Some((px, py, s)) = decode_table_block_text(doc, ctx, decode_ctx, be) {
                        let (wx, wy) = mat.apply(tb.insertion_point.x + px, tb.insertion_point.y + py);
                        if placement.in_clip(wx, wy) {
                            let (rx, ry) = rot.rotate_xy(wx, wy);
                            blk_texts.push((rx, ry, s));
                        }
                    }
                }
            }
        }
    }

    let mut seen_cell_texts: HashSet<String> = HashSet::new();
    let n_rows_usize = tb.rows.len();
    let n_cols_usize = tb
        .rows
        .iter()
        .map(|r| r.cells.len())
        .max()
        .unwrap_or(0)
        .max(tb.columns.len());
    let mut grid_2d: Vec<Vec<String>> = vec![vec![String::new(); n_cols_usize]; n_rows_usize];
    let mut cells_meta: Vec<GridCellItem> = Vec::new();

    for (r_idx, row) in tb.rows.iter().enumerate() {
        for (c_idx, cell) in row.cells.iter().enumerate() {
            let cached_ctxt = resolve_table_cell_cached_text_with_ctx(doc, decode_ctx, cell);
            if !cached_ctxt.is_empty() {
                seen_cell_texts.insert(cached_ctxt);
            }
            let ctxt = resolve_table_cell_text_with_ctx(doc, decode_ctx, tb.common.handle, cell);
            if !ctxt.is_empty() {
                seen_cell_texts.insert(ctxt.clone()); // still dedupes clipped block copies
                if !table_cell_in_clip(merged_layout.as_ref(), (r_idx, c_idx), placement) {
                    continue;
                }
                cell_count += 1;
                if r_idx < n_rows_usize && c_idx < n_cols_usize {
                    grid_2d[r_idx][c_idx] = ctxt.clone();
                }
                let Some(layout) = &merged_layout else {
                    continue;
                };
                let bounds = layout.cell_bounds(r_idx, c_idx, |x, y| {
                    let (wx, wy) = mat.apply(x, y);
                    rot.rotate_xy(wx, wy)
                });
                let cx = (bounds[0] + bounds[2]) * 0.5;
                let cy = (bounds[1] + bounds[3]) * 0.5;
                sink.out_texts.push(TextItem {
                    x: cx,
                    y: cy,
                    cx,
                    cy,
                    text: ctxt,
                    etype: "ACAD_TABLE_CELL".to_string(),
                    layer: ly.to_string(),
                    aci,
                    rgb,
                    height: 0.0,
                    handle: handle_str.clone(),
                    visual_bbox: None,
                });
            }
        }
    }

    if let Some(ref ml) = merged_layout {
        for r_idx in 0..n_rows_usize {
            for c_idx in 0..n_cols_usize {
                if let Some((r0, c0, rowspan, colspan)) = ml.anchor_span(r_idx, c_idx) {
                    let txt = grid_2d[r0][c0].clone();
                    if !txt.is_empty() {
                        cells_meta.push(GridCellItem {
                            r0,
                            c0,
                            rowspan,
                            colspan,
                            text: txt.clone(),
                            area_ratio: ((rowspan * colspan) as f64)
                                / ((n_rows_usize * n_cols_usize).max(1) as f64),
                        });
                        if rowspan > 1 || colspan > 1 {
                            let r_end = (r0 + rowspan).min(n_rows_usize);
                            let c_end = (c0 + colspan).min(n_cols_usize);
                            for row_cells in grid_2d.iter_mut().take(r_end).skip(r0) {
                                for cell in row_cells.iter_mut().take(c_end).skip(c0) {
                                    if cell.is_empty() {
                                        *cell = txt.clone();
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    } else {
        for r_idx in 0..n_rows_usize {
            for c_idx in 0..n_cols_usize {
                let txt = &grid_2d[r_idx][c_idx];
                if !txt.is_empty() {
                    cells_meta.push(GridCellItem {
                        r0: r_idx,
                        c0: c_idx,
                        rowspan: 1,
                        colspan: 1,
                        text: txt.clone(),
                        area_ratio: 1.0 / ((n_rows_usize * n_cols_usize).max(1) as f64),
                    });
                }
            }
        }
    }

    // Build rows_out AFTER merged-cell inheritance so rows matches grid!
    let mut rows_out: Vec<String> = grid_2d
        .iter()
        .filter_map(|r| {
            let non_empty: Vec<&str> = r
                .iter()
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .collect();
            if non_empty.is_empty() {
                None
            } else {
                Some(
                    r.iter()
                        .map(|s| s.trim())
                        .collect::<Vec<_>>()
                        .join("  |  ")
                        .trim_end_matches(|c| c == ' ' || c == '|')
                        .trim()
                        .to_string(),
                )
            }
        })
        .filter(|s| !s.is_empty())
        .collect();

    let mut extra_formula_vals = Vec::new();
    for (bx, by, btxt) in blk_texts {
        if !seen_cell_texts.contains(&btxt) {
            seen_cell_texts.insert(btxt.clone());
            cell_count += 1;
            sink.out_texts.push(TextItem {
                x: bx,
                y: by,
                cx: bx,
                cy: by,
                text: btxt.clone(),
                etype: "ACAD_TABLE_FIELD".to_string(),
                layer: ly.to_string(),
                aci,
                rgb,
                height: 0.0,
                handle: handle_str.clone(),
                visual_bbox: None,
            });
            extra_formula_vals.push(btxt);
        }
    }
    for &fh in &tb.field_handles {
        let ftxt = decode_ctx
            .resolve_table_field_text(doc, fh, tb.common.handle, || {
                resolve_field_object_text_with_ctx(doc, decode_ctx, fh, 0)
            })
            .replace('\n', " ")
            .trim()
            .to_string();
        if !ftxt.is_empty() && !seen_cell_texts.contains(&ftxt) {
            let (fwx, fwy) = world_center;
            if !placement.in_clip(fwx, fwy) {
                continue;
            }
            seen_cell_texts.insert(ftxt.clone());
            cell_count += 1;
            let fcx = 0.5 * (bb.0 + bb.2);
            let fcy = 0.5 * (bb.1 + bb.3);
            sink.out_texts.push(TextItem {
                x: fcx,
                y: fcy,
                cx: fcx,
                cy: fcy,
                text: ftxt.clone(),
                etype: "ACAD_TABLE_FIELD".to_string(),
                layer: ly.to_string(),
                aci,
                rgb,
                height: 0.0,
                handle: handle_str.clone(),
                visual_bbox: None,
            });
            extra_formula_vals.push(ftxt);
        }
    }
    if !extra_formula_vals.is_empty() {
        rows_out.push(format!("[formula_cells] {}", extra_formula_vals.join("  |  ")));
    }
    if !rows_out.is_empty() {
        let first_row_title = grid_2d.first().and_then(|r| {
            let non_empty: Vec<&str> = r
                .iter()
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .collect();
            if !non_empty.is_empty()
                && non_empty.iter().all(|&s| s == non_empty[0])
                && non_empty[0].chars().count() >= 3
            {
                Some(non_empty[0].to_string())
            } else {
                None
            }
        });
        sink.out_tables.push(NativeTableItem {
            source: "acad_table",
            layer: ly.to_string(),
            table_title: first_row_title,
            bbox: [
                norm_coord(bb.0),
                norm_coord(bb.1),
                norm_coord(bb.2),
                norm_coord(bb.3),
            ],
            row_count: n_rows_usize,
            col_count: n_cols_usize,
            cell_count,
            rows: rows_out,
            grid: grid_2d,
            cells: cells_meta,
            handle: handle_str,
            space: placement.space_tag.map(str::to_string),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_cell_clip_fails_closed_when_layout_is_missing_under_active_clip() {
        let clip = crate::scene_ir::ActiveClip::new(
            vec![[0.0, 0.0], [10.0, 0.0], [10.0, 10.0], [0.0, 10.0]],
            false,
        );
        let unclipped = TablePlacement {
            layer: "0",
            aci: 7,
            rgb: None,
            mat: SceneMat2D::identity(),
            rotation: Rotation2D::identity(),
            space_tag: None,
            clips: &[],
        };
        let clipped = TablePlacement {
            clips: std::slice::from_ref(&clip),
            ..unclipped
        };
        assert!(table_cell_in_clip(None, (0, 0), &unclipped));
        assert!(!table_cell_in_clip(None, (0, 0), &clipped));
    }
}
