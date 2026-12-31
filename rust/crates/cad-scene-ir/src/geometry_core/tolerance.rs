//! Shared feature control frame geometry for scene queries, auto-fit and drawing.
use super::{point_bounds, TextSource};
use crate::protocol::{parse_gdt_tolerance_with_ctx, GdtRow};
use acadrust::entities::Tolerance;
use cad_kernel::estimate_cad_text_width;

pub struct Layout {
    pub rows: Vec<GdtRow>,
    pub fallback: String,
    pub text_h: f64,
    pub rotation: f64,
    origin: (f64, f64),
    sin: f64,
    cos: f64,
}

pub struct Row {
    pub cells: Vec<String>,
    pub xs: Vec<f64>,
    pub y_top: f64,
    pub y_bot: f64,
}

impl Row {
    pub fn corners(&self) -> [(f64, f64); 4] {
        let right = self.xs.last().copied().unwrap_or_default();
        [
            (0.0, self.y_bot),
            (right, self.y_bot),
            (right, self.y_top),
            (0.0, self.y_top),
        ]
    }
}

/// Text of a row's tolerance compartment. A parsed scalar is re-printed with
/// its zone diameter and material modifier exactly once; a compound value
/// (`⌀0.01/100Ⓛ`) already carries both in its decoded raw text.
pub fn value_cell(row: &GdtRow) -> String {
    let Some(v) = row.tolerance_value else {
        return row.raw_tolerance.clone();
    };
    let mut value = String::new();
    if row.diameter_zone {
        value.push('⌀');
    }
    let s = format!("{v:.4}");
    value.push_str(s.trim_end_matches('0').trim_end_matches('.'));
    match row.material_modifier.as_deref() {
        Some("MMC") => value.push('Ⓜ'),
        Some("LMC") => value.push('Ⓛ'),
        Some("RFS") => value.push('Ⓢ'),
        Some("P") => value.push('Ⓟ'),
        _ => {}
    }
    value
}

impl Layout {
    pub fn new(tol: &Tolerance, source: TextSource<'_>) -> Self {
        // Cells decode with the owning drawing's code page, as query/inspect do.
        let rows = parse_gdt_tolerance_with_ctx(source.decode, &tol.text);
        let fallback = if rows.is_empty() {
            source
                .decode
                .strip_tolerance(&tol.text)
                .replace("%%v", " | ")
                .replace("%%V", " | ")
        } else {
            String::new()
        };
        let rotation = tol.direction.y.atan2(tol.direction.x);
        let (sin, cos) = rotation.sin_cos();
        Self {
            rows,
            fallback,
            rotation,
            sin,
            cos,
            text_h: crate::tolerance_text_height_world(source.doc),
            origin: (tol.insertion_point.x, tol.insertion_point.y),
        }
    }

    pub fn to_owner(&self, x: f64, y: f64) -> (f64, f64) {
        (
            self.origin.0 + x * self.cos - y * self.sin,
            self.origin.1 + x * self.sin + y * self.cos,
        )
    }

    pub fn row(&self, index: usize, row: &GdtRow) -> Row {
        let text_h = self.text_h;
        let box_h = text_h * 1.95;
        // The insertion point is the midpoint of the first row's left edge.
        let y_top = -(index as f64) * box_h + 0.5 * box_h;
        let y_bot = y_top - box_h;
        let mut cells: Vec<String> = Vec::with_capacity(2 + row.datums.len());
        cells.push(row.symbol.clone());
        cells.push(value_cell(row));
        for d in &row.datums {
            cells.push(d.clone());
        }

        // Compute cell widths: symbol box is square (~box_h), others sized to content
        let mut xs = Vec::with_capacity(cells.len() + 1);
        xs.push(0.0f64);
        for (ci, cell) in cells.iter().enumerate() {
            let w = if ci == 0 {
                box_h * 1.05
            } else {
                let cw = estimate_cad_text_width(cell, text_h, 0.85).max(text_h * 0.5);
                (cw + text_h * 0.85).max(box_h * 0.95)
            };
            let prev = *xs.last().unwrap_or(&0.0);
            xs.push(prev + w);
        }
        Row {
            cells,
            xs,
            y_top,
            y_bot,
        }
    }

    pub(crate) fn bounds(
        &self,
        project: impl Fn(f64, f64) -> (f64, f64),
    ) -> Option<(f64, f64, f64, f64)> {
        let transform = |(x, y)| {
            let (u, v) = self.to_owner(x, y);
            project(u, v)
        };
        if self.rows.is_empty() {
            let text = self.fallback.trim();
            if text.is_empty() {
                return point_bounds(std::iter::once(project(self.origin.0, self.origin.1)));
            }
            let w = estimate_cad_text_width(text, self.text_h, 0.85);
            let h = self.text_h * 0.5;
            return point_bounds(
                [(0.0, -h), (w, -h), (w, h), (0.0, h)]
                    .into_iter()
                    .map(transform),
            );
        }
        // Rotate each row before taking extrema. A composite frame can have
        // different compartment counts (and therefore widths) in each row.
        point_bounds(
            self.rows
                .iter()
                .enumerate()
                .flat_map(|(i, row)| self.row(i, row).corners())
                .map(transform),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decode_ctx::DocDecodeCtx;
    use acadrust::{types::Vector3, CadDocument};

    fn doc(code_page: &str) -> CadDocument {
        let mut doc = CadDocument::new();
        doc.header.dim_text_height = 2.5;
        doc.header.dim_scale = 1.0;
        doc.header.code_page = code_page.into();
        doc
    }

    fn layout(doc: &CadDocument, direction: Vector3, text: &str) -> Layout {
        let mut tol = Tolerance::default();
        tol.direction = direction;
        tol.text = text.to_string();
        let ctx = DocDecodeCtx::from_doc(doc, None);
        Layout::new(&tol, TextSource { doc, decode: &ctx })
    }

    fn cells(frame: &Layout) -> Vec<Vec<String>> {
        let rows = frame.rows.iter().enumerate();
        rows.map(|(i, row)| frame.row(i, row).cells).collect()
    }

    #[test]
    fn compound_value_cells_keep_one_diameter_and_one_modifier() {
        let doc = doc("ANSI_1252");
        let frame = layout(
            &doc,
            Vector3::UNIT_X,
            r"{\Fgdt;u}%%v%%c0.01/100{\Fgdt;l}%%vA%%pB^J%%v{\Fgdt;n}0.050{\Fgdt;m}%%vA",
        );
        let cells = cells(&frame);
        assert_eq!(cells[0][1], "⌀0.01/100Ⓛ");
        assert_eq!(cells[0][2], "A±B");
        assert_eq!(cells[1][1], "⌀0.05Ⓜ");
        for cell in cells.iter().flatten() {
            assert!(!cell.contains("⌀⌀") && !cell.contains("ⓁⓁ") && !cell.contains("ⓂⓂ"), "{cell}");
        }
        // The compartment is sized from the cell that is drawn.
        let once = frame.row(0, &frame.rows[0]).xs;
        let width = estimate_cad_text_width("⌀0.01/100Ⓛ", frame.text_h, 0.85);
        let expected = (width.max(frame.text_h * 0.5) + frame.text_h * 0.85).max(frame.text_h * 1.95 * 0.95);
        assert!((once[2] - once[1] - expected).abs() < 1e-9);
    }

    #[test]
    fn cells_decode_with_the_drawing_code_page() {
        let text = r"{\Fgdt;j}%%v0.1%%v%%192";
        let cyrillic = cells(&layout(&doc("ANSI_1251"), Vector3::UNIT_X, text));
        assert_eq!(cyrillic[0][2], "А");
        let western = cells(&layout(&doc("ANSI_1252"), Vector3::UNIT_X, text));
        assert_eq!(western[0][2], "À");
    }

    #[test]
    fn rotated_continuation_row_bounds_follow_each_row() {
        let doc = doc("ANSI_1252");
        let frame = layout(&doc, Vector3::UNIT_Y, r"{\Fgdt;j}%%v0.05%%vA^J%%v0.02%%vB%%vC");
        assert_eq!(frame.rows.len(), 2);
        let first = frame.row(0, &frame.rows[0]).xs.last().copied().unwrap();
        let second = frame.row(1, &frame.rows[1]).xs.last().copied().unwrap();
        assert!(second > first);
        let half = frame.text_h * 1.95 / 2.0;
        let (x0, y0, x1, y1) = frame.bounds(|x, y| (x, y)).unwrap();
        // At 90 degrees local +Y maps to owner -X, so row 2 lies on +X.
        assert!((x0 + half).abs() < 1e-9, "{x0}");
        assert!((x1 - 3.0 * half).abs() < 1e-9, "{x1}");
        assert!(y0.abs() < 1e-9, "{y0}");
        assert!((y1 - second).abs() < 1e-9, "{y1}");
    }

    #[test]
    fn unparsed_and_empty_frames_keep_their_anchor() {
        let doc = doc("ANSI_1252");
        let empty = layout(&doc, Vector3::UNIT_X, "");
        assert_eq!(empty.bounds(|x, y| (x, y)), Some((0.0, 0.0, 0.0, 0.0)));
        let plain = layout(&doc, Vector3::UNIT_X, "NOTE");
        assert!(plain.rows.is_empty());
        let (x0, y0, x1, y1) = plain.bounds(|x, y| (x, y)).unwrap();
        assert_eq!((x0, y0), (0.0, -plain.text_h * 0.5));
        assert!(x1 > 0.0 && (y1 - plain.text_h * 0.5).abs() < 1e-12);
    }
}
