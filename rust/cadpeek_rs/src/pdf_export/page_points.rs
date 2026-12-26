//! Page points with three decimals. One step is 0.35 µm on paper. The full `f32` precision makes
//! the page content of a drawing with many lines up to a third larger and shows nothing more.
//! A plot to scale keeps the full precision, because people measure in it.
use super::PdfViewport;
use krilla::geom::PathBuilder;

pub(super) const STEPS_PER_PT: f64 = 1000.0;

/// How to write the points of one shape.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PagePoints {
    Rounded,
    Exact,
}

impl PdfViewport {
    pub(super) fn model_mm_per_paper_mm(&self, layout: &str, insunits: i16) -> Option<f64> {
        // Paper layouts can contain several viewports with unrelated scales.
        if !layout.eq_ignore_ascii_case("Model") {
            return None;
        }
        let mm = crate::text_decode::DrawingScaleContext::insunits_scale_to_mm(insunits)?;
        let ratio = mm / (self.scale * crate::pdf_ingest::PT_TO_MM);
        crate::pdf_ingest::valid_import_scale(ratio).then_some(ratio)
    }

    /// krilla leaves out a stroke that has neither width nor height, so do not round to that.
    pub(super) fn stroke_points(&self, points: &[(f64, f64)]) -> PagePoints {
        let (flat_x, flat_y) = flat(points);
        self.points(flat_x && flat_y)
    }

    /// krilla leaves out a filled area without width or without height, so do not round to that.
    pub(super) fn fill_points(&self, points: &[(f64, f64)]) -> PagePoints {
        let (flat_x, flat_y) = flat(points);
        self.points(flat_x || flat_y)
    }

    fn points(&self, too_small: bool) -> PagePoints {
        if self.to_scale || too_small {
            PagePoints::Exact
        } else {
            PagePoints::Rounded
        }
    }
}

impl PagePoints {
    pub(super) fn at(self, (x, y): (f64, f64)) -> (f32, f32) {
        match self {
            Self::Rounded => (round(x), round(y)),
            Self::Exact => (x as f32, y as f32),
        }
    }

    /// Add the points as one open subpath.
    pub(super) fn add(self, path: &mut PathBuilder, points: &[(f64, f64)]) {
        let Some((&first, rest)) = points.split_first() else {
            return;
        };
        let (x, y) = self.at(first);
        path.move_to(x, y);
        for &point in rest {
            let (x, y) = self.at(point);
            path.line_to(x, y);
        }
    }
}

fn round(v: f64) -> f32 {
    ((v * STEPS_PER_PT).round() / STEPS_PER_PT) as f32
}

/// Is the shape narrower, or lower, than one step?
fn flat(points: &[(f64, f64)]) -> (bool, bool) {
    let (mut x0, mut y0) = (f64::INFINITY, f64::INFINITY);
    let (mut x1, mut y1) = (f64::NEG_INFINITY, f64::NEG_INFINITY);
    for &(x, y) in points {
        x0 = x0.min(x);
        y0 = y0.min(y);
        x1 = x1.max(x);
        y1 = y1.max(y);
    }
    let step = 1.0 / STEPS_PER_PT;
    (x1 - x0 < step, y1 - y0 < step)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page() -> PdfViewport {
        PdfViewport::from_bbox((0.0, 0.0, 420.0, 297.0), 0.0)
    }

    #[test]
    fn model_scale_requires_known_units_and_an_importable_ratio() {
        let vp = PdfViewport { scale: 72.0, ..page() };
        assert_eq!(vp.model_mm_per_paper_mm("Model", 1), Some(1.0));
        assert_eq!(vp.model_mm_per_paper_mm("Model", 0), None);
        assert_eq!(vp.model_mm_per_paper_mm("Layout1", 4), None);
        assert_eq!(vp.model_mm_per_paper_mm("Model", 17), None);
    }

    #[test]
    fn points_have_three_decimals() {
        let line = [(239.093_717, 323.258_44), (1141.407_2, -0.000_2)];
        let points = page().stroke_points(&line);
        assert_eq!(points.at(line[0]), (239.094, 323.258));
        assert_eq!(points.at(line[1]), (1141.407, 0.0));
    }

    #[test]
    fn a_shape_smaller_than_a_step_keeps_its_points() {
        let dot = [(600.000_1, 400.000_1), (600.000_4, 400.000_3)];
        assert_eq!(page().stroke_points(&dot), PagePoints::Exact);
        assert_eq!(page().fill_points(&dot), PagePoints::Exact);

        // A line may be flat, a filled strip may not.
        let strip = [(10.0, 5.0), (90.0, 5.0), (90.0, 5.000_4), (10.0, 5.000_4)];
        assert_eq!(page().stroke_points(&strip), PagePoints::Rounded);
        assert_eq!(page().fill_points(&strip), PagePoints::Exact);
        let triangle = [(0.0, 0.0), (1.0, 0.0), (1.0, 1.0)];
        assert_eq!(page().fill_points(&triangle), PagePoints::Rounded);
    }

    #[test]
    fn a_plot_to_scale_keeps_its_points() {
        let plot = PdfViewport { to_scale: true, ..page() };
        let line = [(0.0, 0.0), (239.093_717, 323.258_44)];
        assert_eq!(plot.stroke_points(&line), PagePoints::Exact);
        assert_eq!(plot.fill_points(&line), PagePoints::Exact);
    }
}
