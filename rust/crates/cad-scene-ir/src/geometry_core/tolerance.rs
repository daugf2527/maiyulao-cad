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

impl Layout {
    pub fn new(tol: &Tolerance, source: TextSource<'_>) -> Self {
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
        cells.push(row.value_cell());
        cells.extend(row.datums.iter().cloned());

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

    // Composite frame: a numeric value with a GDT diameter run and an MMC run, then a
    // continuation row whose compound value carries `%%c` and an LMC run.
    const COMPOSITE: &str = r"{\Fgdt;j}%%v{\Fgdt;n}0.05{\Fgdt;m}%%vA^J%%v%%c0.01/100{\Fgdt;l}%%vA%%vB%%vC";

    fn doc() -> CadDocument {
        let mut doc = CadDocument::new();
        doc.header.dim_text_height = 2.5;
        doc.header.dim_scale = 1.0;
        doc
    }

    fn frame(doc: &CadDocument, decode: &DocDecodeCtx, direction: Vector3, text: &str) -> Layout {
        let mut tol = Tolerance::default();
        tol.direction = direction;
        tol.text = text.to_string();
        Layout::new(&tol, TextSource { doc, decode })
    }

    fn value_cells(layout: &Layout) -> Vec<String> {
        (0..layout.rows.len())
            .map(|i| layout.row(i, &layout.rows[i]).cells[1].clone())
            .collect()
    }

    #[test]
    fn composite_value_cells_render_each_diameter_and_modifier_once() {
        let doc = doc();
        let layout = frame(&doc, &DocDecodeCtx::default_western(), Vector3::UNIT_X, COMPOSITE);
        assert_eq!(layout.rows.len(), 2);
        assert_eq!(layout.rows[1].symbol, layout.rows[0].symbol);
        let values = value_cells(&layout);
        assert_eq!(values, ["⌀0.05Ⓜ", "⌀0.01/100Ⓛ"]);
        for value in &values {
            for glyph in ['⌀', 'Ⓜ', 'Ⓛ'] {
                assert!(value.matches(glyph).count() <= 1, "{value}");
            }
            assert!(!value.contains("%%"), "{value}");
        }
        // The drawn cells and the parsed rows share one canonical value rendering.
        for (i, row) in layout.rows.iter().enumerate() {
            let cells = layout.row(i, row).cells;
            assert_eq!(cells[1], row.value_cell());
            assert_eq!(cells[2..], row.datums[..]);
        }
    }

    #[test]
    fn value_cell_without_diameter_or_modifier_adds_nothing() {
        let doc = doc();
        let layout = frame(
            &doc,
            &DocDecodeCtx::default_western(),
            Vector3::UNIT_X,
            r"{\Fgdt;u}%%v0.0500%%vA^J%%v0.01/100%%vB",
        );
        assert_eq!(value_cells(&layout), ["0.05", "0.01/100"]);
    }

    #[test]
    fn cells_decode_with_the_drawing_code_page() {
        let doc = doc();
        let text = r"{\Fgdt;j}%%v0.05%%v%%192%%v%%214";
        let datums = |code_page: Option<&str>| {
            let decode = match code_page {
                Some(cp) => DocDecodeCtx::from_code_page(cp),
                None => DocDecodeCtx::default_western(),
            };
            let layout = frame(&doc, &decode, Vector3::UNIT_X, text);
            let cells = layout.row(0, &layout.rows[0]).cells;
            (cells[2..].to_vec(), decode.snapshot_telemetry().0)
        };
        // Cyrillic drawing: the bytes are Cyrillic letters, not Western Latin-1.
        assert_eq!(datums(Some("ANSI_1251")), (vec!["А".to_string(), "Ц".to_string()], 0));
        assert_eq!(datums(None), (vec!["À".to_string(), "Ö".to_string()], 0));
        // DBCS drawings: a lone lead byte cannot be decoded, so it stays literal and is
        // counted instead of being guessed as a Latin-1 letter.
        for cp in ["ANSI_936", "ANSI_932"] {
            assert_eq!(
                datums(Some(cp)),
                (vec!["%%192".to_string(), "%%214".to_string()], 2),
                "{cp}"
            );
        }
    }

    #[test]
    fn cjk_cells_keep_their_characters_in_dbcs_drawings() {
        let doc = doc();
        for (cp, raw, expected) in [
            ("ANSI_936", r"\M+5D6D0", "中"),
            ("ANSI_932", r"\M+182A0", "あ"),
        ] {
            let decode = DocDecodeCtx::from_code_page(cp);
            let layout = frame(
                &doc,
                &decode,
                Vector3::UNIT_X,
                &format!(r"{{\Fgdt;j}}%%v{{\Fgdt;n}}0.05%%v{raw}%%v基准A"),
            );
            let cells = layout.row(0, &layout.rows[0]).cells;
            assert_eq!(cells[1], "⌀0.05", "{cp}");
            assert_eq!(cells[2..], [expected.to_string(), "基准A".to_string()], "{cp}");
            assert_eq!(decode.snapshot_telemetry().0, 0, "{cp}");
        }
    }

    #[test]
    fn rotated_continuation_row_fits_its_rotated_cell() {
        let doc = doc();
        let layout = frame(&doc, &DocDecodeCtx::default_western(), Vector3::UNIT_Y, COMPOSITE);
        let half = 2.5 * 1.95 / 2.0;
        let widths: Vec<f64> = (0..2)
            .map(|i| *layout.row(i, &layout.rows[i]).xs.last().unwrap())
            .collect();
        // The continuation row has two more datum compartments, so it is the wider one.
        assert!(widths[1] > widths[0]);
        let id = |x: f64, y: f64| (x, y);
        let (x0, y0, x1, y1) = layout.bounds(id).unwrap();
        // At 90 degrees the rows stack along +X: the first row spans [-half, half] and the
        // continuation row [half, 3 * half]; compartments run along +Y.
        assert!((x0 + half).abs() < 1e-9, "{x0}");
        assert!((x1 - 3.0 * half).abs() < 1e-9, "{x1}");
        assert!(y0.abs() < 1e-9, "{y0}");
        assert!((y1 - widths[1]).abs() < 1e-9, "{y1}");
        let corners: Vec<(f64, f64)> = layout
            .row(1, &layout.rows[1])
            .corners()
            .into_iter()
            .map(|(x, y)| layout.to_owner(x, y))
            .collect();
        let min_x = corners.iter().map(|c| c.0).fold(f64::INFINITY, f64::min);
        let max_y = corners.iter().map(|c| c.1).fold(f64::NEG_INFINITY, f64::max);
        assert!((min_x - half).abs() < 1e-9, "{min_x}");
        assert!((max_y - widths[1]).abs() < 1e-9, "{max_y}");
        // Unrotated, the same frame spans the row width along X instead.
        let flat = frame(&doc, &DocDecodeCtx::default_western(), Vector3::UNIT_X, COMPOSITE);
        let (fx0, fy0, fx1, fy1) = flat.bounds(id).unwrap();
        assert!((fx1 - fx0 - widths[1]).abs() < 1e-9);
        assert!((fy1 - fy0 - 4.0 * half).abs() < 1e-9);
    }
}
