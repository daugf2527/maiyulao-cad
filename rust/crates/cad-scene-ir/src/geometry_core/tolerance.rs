//! Shared feature control frame geometry for scene queries, auto-fit and drawing.
use super::{point_bounds, TextSource};
use crate::protocol::{parse_gdt_tolerance_text, GdtRow};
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
        let rows = parse_gdt_tolerance_text(&tol.text);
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
        let mut tol_str = String::new();
        if row.diameter_zone {
            tol_str.push('⌀');
        }
        if let Some(v) = row.tolerance_value {
            let s = format!("{v:.4}");
            tol_str.push_str(s.trim_end_matches('0').trim_end_matches('.'));
        } else if !row.raw_tolerance.is_empty() {
            tol_str.push_str(&row.raw_tolerance);
        }
        if let Some(ref mmod) = row.material_modifier {
            match mmod.as_str() {
                "MMC" => tol_str.push('Ⓜ'),
                "LMC" => tol_str.push('Ⓛ'),
                "RFS" => tol_str.push('Ⓢ'),
                "P" => tol_str.push('Ⓟ'),
                _ => {}
            }
        }
        cells.push(tol_str);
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
