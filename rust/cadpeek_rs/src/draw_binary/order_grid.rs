//! Keeps the draw order while strokes are collected into batches.
//!
//! A stroke may only join an older batch when nothing of another colour was drawn over its place since that batch
//! began. The grid remembers, for each cell of the sheet, what was drawn there last. Its cells are wider than what they
//! hold, so it can ask for a new batch without need, but never puts a stroke below something that it has to cover.

/// Cells along each side. More cells give fewer batches and take more time; the order is right with any number.
const CELLS: usize = 128;

/// `0` stands for nothing, so sequence numbers start at 1.
#[derive(Clone, Copy, Default)]
struct Cell {
    top_seq: u32,
    top_rgba: u32,
    /// The last one with another colour than `top_rgba`.
    other_seq: u32,
}

pub(super) struct OrderGrid {
    cells: Vec<Cell>,
    /// Cells under the shape that is being placed. A cell can be in it twice, which changes nothing.
    touched: Vec<u32>,
    cell_w: f32,
    cell_h: f32,
    half_w: f32,
    half_h: f32,
}

impl OrderGrid {
    /// `width` and `height` are the sheet in pixels. Shapes have their origin in its centre.
    pub(super) fn new(width: u32, height: u32) -> Self {
        let (w, h) = (width.max(1) as f32, height.max(1) as f32);
        Self {
            cells: vec![Cell::default(); CELLS * CELLS],
            touched: Vec::new(),
            cell_w: w / CELLS as f32,
            cell_h: h / CELLS as f32,
            half_w: w * 0.5,
            half_h: h * 0.5,
        }
    }

    /// What lies outside the sheet counts for the cells at its edge.
    fn col(&self, x: f32) -> usize {
        (((x + self.half_w) / self.cell_w).max(0.0) as usize).min(CELLS - 1)
    }

    fn row(&self, y: f32) -> usize {
        (((y + self.half_h) / self.cell_h).max(0.0) as usize).min(CELLS - 1)
    }

    fn touch_row(&mut self, row: usize, x0: f32, x1: f32) {
        for col in self.col(x0)..=self.col(x1) {
            self.touched.push((row * CELLS + col) as u32);
        }
    }

    pub(super) fn touch_box(&mut self, bb: [f32; 4], pad: f32) {
        self.touched.clear();
        for row in self.row(bb[1] - pad)..=self.row(bb[3] + pad) {
            self.touch_row(row, bb[0] - pad, bb[2] + pad);
        }
    }

    /// Only the cells along the line, so a long diagonal does not count for everything around it.
    pub(super) fn touch_path(&mut self, coords: &[f32], closed: bool, pad: f32) {
        self.touched.clear();
        let n = coords.len() / 2;
        let at = |i: usize| (coords[i * 2], coords[i * 2 + 1]);
        for i in 1..n {
            self.touch_segment(at(i - 1), at(i), pad);
        }
        if closed && n > 2 {
            self.touch_segment(at(n - 1), at(0), pad);
        }
    }

    fn touch_segment(&mut self, a: (f32, f32), b: (f32, f32), pad: f32) {
        let ((x0, y0), (x1, y1)) = if a.1 <= b.1 { (a, b) } else { (b, a) };
        let (first, last) = (self.row(y0 - pad), self.row(y1 + pad));
        for row in first..=last {
            // The part of the line that is in this row or within `pad` of it.
            let top = if row == first { y0 } else { (row as f32 * self.cell_h - self.half_h - pad).clamp(y0, y1) };
            let end = if row == last { y1 } else { ((row + 1) as f32 * self.cell_h - self.half_h + pad).clamp(y0, y1) };
            let x_at = |y: f32| if y1 > y0 { x0 + (x1 - x0) * ((y - y0) / (y1 - y0)) } else { x0 };
            let (from, to) = if y1 > y0 { (x_at(top), x_at(end)) } else { (x0, x1) };
            self.touch_row(row, from.min(to) - pad, from.max(to) + pad);
        }
    }

    /// The last thing of another colour under the touched cells. Order does not show between equal colours.
    pub(super) fn last_other(&self, rgba: u32) -> u32 {
        self.touched
            .iter()
            .map(|&i| {
                let cell = self.cells[i as usize];
                if cell.top_rgba == rgba { cell.other_seq } else { cell.top_seq }
            })
            .max()
            .unwrap_or(0)
    }

    /// Records that batch `seq` drew in the touched cells.
    pub(super) fn mark(&mut self, seq: u32, rgba: u32) {
        for &i in &self.touched {
            let cell = &mut self.cells[i as usize];
            if cell.top_seq == 0 || cell.top_rgba == rgba {
                cell.top_seq = cell.top_seq.max(seq);
                cell.top_rgba = rgba;
            } else if seq > cell.top_seq {
                *cell = Cell { top_seq: seq, top_rgba: rgba, other_seq: cell.top_seq };
            } else {
                cell.other_seq = cell.other_seq.max(seq);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::export_draw_binary_to_vec;
    use super::*;
    use crate::svg_labels::SvgExportMemOpts;
    use acadrust::entities::Line;
    use acadrust::{CadDocument, Color, DxfWriter, EntityType, Vector3};

    const RED: u32 = 0xff00_00ff;
    const BLUE: u32 = 0xffff_0000;

    #[test]
    fn a_colour_only_waits_for_other_colours_drawn_after_it_in_the_same_place() {
        let mut grid = OrderGrid::new(1280, 1280);
        let line = [-300.0, 0.0, 300.0, 0.0];
        grid.touch_path(&line, false, 0.0);
        assert_eq!(grid.last_other(RED), 0);
        grid.mark(1, RED);
        assert_eq!((grid.last_other(RED), grid.last_other(BLUE)), (0, 1));
        grid.mark(2, BLUE);
        assert_eq!((grid.last_other(RED), grid.last_other(BLUE)), (2, 1));
        // An older batch that gets more does not come to the top.
        grid.mark(1, RED);
        assert_eq!(grid.last_other(RED), 2);
        grid.touch_path(&[-300.0, 200.0, 300.0, 200.0], false, 0.0);
        assert_eq!(grid.last_other(RED), 0);
    }

    #[test]
    fn every_place_on_a_line_is_in_a_touched_cell_and_a_diagonal_is_not_a_box() {
        let mut grid = OrderGrid::new(1000, 700);
        for (a, b) in [((-490.0, -340.0), (480.0, 330.0)), ((200.0, 300.0), (-450.0, 299.0)), ((13.0, -900.0), (14.0, 900.0)), ((5.0, 5.0), (5.0, 5.0))] {
            for pad in [0.0_f32, 6.0] {
                grid.touch_path(&[a.0, a.1, b.0, b.1], false, pad);
                for step in 0..=500 {
                    let t = step as f32 / 500.0;
                    let (x, y) = (a.0 + (b.0 - a.0) * t, a.1 + (b.1 - a.1) * t);
                    for (dx, dy) in [(0.0, 0.0), (pad, pad), (-pad, pad), (pad, -pad), (-pad, -pad)] {
                        let cell = (grid.row(y + dy) * CELLS + grid.col(x + dx)) as u32;
                        assert!(grid.touched.contains(&cell), "({x}, {y}) of {a:?} to {b:?} with {pad}");
                    }
                }
            }
        }
        grid.touch_path(&[-490.0, -340.0, 480.0, 330.0], false, 0.0);
        assert!(grid.touched.len() < CELLS * 4, "{} cells", grid.touched.len());
    }

    /// `(sequence, stroke colour, x of the left end on the sheet)` of every batch, in the order that the page draws them.
    fn drawn(lines: &[(i32, f64, f64, f64)]) -> Vec<(u32, u32, f32)> {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("order.dxf");
        let mut doc = CadDocument::new();
        // The frame gives the sheet its size.
        for &(colour, x0, x1, y) in [(7, 0.0, 1000.0, 0.0), (7, 0.0, 1000.0, 500.0)].iter().chain(lines) {
            let mut line = Line::default();
            line.common.color = Color::from_index(colour as i16);
            (line.start, line.end) = (Vector3::new(x0, y, 0.0), Vector3::new(x1, y, 0.0));
            doc.add_entity(EntityType::Line(line)).unwrap();
        }
        DxfWriter::new(&doc).write_to_file(&path).unwrap();
        let opts = SvgExportMemOpts {
            path: path.to_str().unwrap(),
            layout: "Model",
            auto_rotate: false,
            theme: "color",
            bbox_override: None,
            max_px: 1200,
            ctb_path: None,
            layers: None,
            font_path: None,
            shx_dir: None,
        };
        let (_, bytes) = export_draw_binary_to_vec(&opts).unwrap().unwrap();
        let at = |i: usize| u32::from_le_bytes(bytes[i..i + 4].try_into().unwrap());
        let [layers, clips, styles, batches, texts, dashes, strings] = [40, 44, 48, 52, 56, 60, 64].map(|i| at(i) as usize);
        assert_eq!(clips, 0);
        let styles_at = 68 + strings.next_multiple_of(4) + (layers + texts + dashes) * 4;
        let mut next = styles_at + styles * 24;
        let mut out = Vec::new();
        for _ in 0..batches {
            let style = usize::from(u16::from_le_bytes(bytes[next + 6..next + 8].try_into().unwrap()));
            out.push((at(next), at(styles_at + style * 24), f32::from_bits(at(next + 12))));
            next += 36 + (at(next + 28) as usize + at(next + 32) as usize) * 4;
        }
        assert_eq!(next, bytes.len());
        out.sort_by_key(|&(seq, ..)| seq);
        out
    }

    #[test]
    fn a_long_line_covers_the_short_ones_below_it_and_not_the_one_above() {
        // Short lines are in a later size tier of the file, which must not bring them to the top.
        let mut lines: Vec<_> = (0..8).map(|i| (1, 200.0 + f64::from(i) * 80.0, 204.0 + f64::from(i) * 80.0, 250.0)).collect();
        lines.push((5, 100.0, 900.0, 250.0));
        lines.push((1, 500.0, 504.0, 250.0));
        let order = drawn(&lines);
        let blue = order.iter().find(|&&(_, rgba, _)| rgba == BLUE).unwrap().0;
        let above: Vec<_> = order.iter().filter(|&&(seq, rgba, _)| rgba == RED && seq > blue).collect();
        assert_eq!(above.len(), 1, "{order:?}");
        assert!(above[0].2.abs() < 10.0, "the last short line is in the middle: {order:?}");
        assert!(order.iter().any(|&(seq, rgba, _)| rgba == RED && seq < blue));
    }

    #[test]
    fn lines_that_do_not_meet_still_share_batches() {
        // Two colours in turn, 20 apart. A tile is a 16th of the sheet each way, so 400 x 400 of this one is in at most
        // 7 x 13 tiles, with a batch for each colour in each of them. The frame is two more.
        let lines: Vec<_> = (0..400)
            .map(|i| {
                let (x, y) = (f64::from(i % 20) * 20.0, 50.0 + f64::from(i / 20) * 20.0);
                (if (i / 20 + i) % 2 == 0 { 1 } else { 5 }, x, x + 4.0, y)
            })
            .collect();
        let count = drawn(&lines).len();
        assert!(count <= 2 * 7 * 13 + 2, "{count} batches for 402 lines");
    }
}
