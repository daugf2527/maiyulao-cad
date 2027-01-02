//! Page points with three decimals. One step is 0.35 µm on paper. The full `f32` precision makes
//! the page content of a drawing with many lines up to a third larger and shows nothing more.
//! A plot to scale keeps the full precision, because people measure in it.
//!
//! Rounding may move a point, but it may not take a dimension away from a shape. An open stroke
//! keeps its points when it would round to a dot. A closed shape keeps its area (#894): a very
//! flat closed curve or polyline, or a thin one at an angle, rounds to a line without area. Such a
//! shape is written exactly. Where even the `f32` of a point on the page cannot hold its width,
//! because that width is far below the distance to the page origin, it is written in a frame of
//! its own, centred on the shape and turned along it, which a `cm` puts back on the page.
use super::PdfViewport;
use cad_kernel::KernelMat2D;
use krilla::geom::{PathBuilder, Transform};
use kurbo::{CubicBez, ParamCurveArea, Point};

pub(crate) const STEPS_PER_PT: f64 = 1000.0;

/// How far the area of a closed shape in the PDF may be from the area of the shape.
pub(crate) const AREA_TOLERANCE: f64 = 1e-3;

/// How to write the points of one shape.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum PagePoints {
    Rounded,
    Exact,
    /// Exact in the shape's own frame. Draw the path inside [`PagePoints::transform`].
    Local(LocalFrame),
}

/// The points of a closed shape, and whether the PDF keeps its area.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct ClosedPoints {
    pub points: PagePoints,
    pub keeps_area: bool,
}

/// A `cm` matrix `[a b c d e f]` as the PDF has it: page = (a x + c y + e, b x + d y + f).
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct LocalFrame {
    m: [f32; 6],
}

impl LocalFrame {
    /// Minimise the sum of absolute coordinate offsets. Bent slivers can
    /// have two long arms and no single useful principal axis.
    fn median_origin(points: &[(f64, f64)]) -> Self {
        let median = |mut values: Vec<f64>| {
            let mid = values.len() / 2;
            *values.select_nth_unstable_by(mid, f64::total_cmp).1 as f32
        };
        let x = median(points.iter().map(|p| p.0).collect());
        let y = median(points.iter().map(|p| p.1).collect());
        Self { m: [1., 0., 0., 1., x, y] }
    }

    /// Centred on the points, with x along their longest direction.
    fn along(points: &[(f64, f64)]) -> Self {
        let n = points.len().max(1) as f64;
        let (cx, cy) = points.iter().fold((0., 0.), |(x, y), p| (x + p.0, y + p.1));
        let (cx, cy) = (cx / n, cy / n);
        let (mut sxx, mut syy, mut sxy) = (0., 0., 0.);
        for &(x, y) in points {
            let (dx, dy) = (x - cx, y - cy);
            sxx += dx * dx;
            syy += dy * dy;
            sxy += dx * dy;
        }
        let angle = 0.5 * (2. * sxy).atan2(sxx - syy);
        let (mut cos, mut sin) = (angle.cos() as f32, angle.sin() as f32);
        // Keep the matrix of a shape along an axis free of noise.
        if sin.abs() < 1e-7 {
            (cos, sin) = (1., 0.);
        } else if cos.abs() < 1e-7 {
            (cos, sin) = (0., sin.signum());
        }
        Self { m: [cos, sin, -sin, cos, cx as f32, cy as f32] }
    }

    /// The matrix as the reader applies it, in `f64`.
    fn matrix(&self) -> KernelMat2D {
        let [a, b, c, d, e, f] = self.m.map(f64::from);
        KernelMat2D { a, b: c, c: b, d, tx: e, ty: f }
    }

    /// The point in this frame. It inverts the matrix as written, so the reader gets the point back.
    fn local(&self, (x, y): (f64, f64)) -> (f64, f64) {
        let m = self.matrix();
        let det = m.det();
        let (dx, dy) = (x - m.tx, y - m.ty);
        ((m.d * dx - m.b * dy) / det, (m.a * dy - m.c * dx) / det)
    }

    fn page(&self, (x, y): (f64, f64)) -> (f64, f64) {
        let m = self.matrix();
        (m.a * x + m.b * y + m.tx, m.c * x + m.d * y + m.ty)
    }

    pub(super) fn transform(&self) -> Transform {
        let [a, b, c, d, e, f] = self.m;
        Transform::from_row(a, b, c, d, e, f)
    }
}

impl PdfViewport {
    /// `mm_per_unit` is the Model unit measure resolves, not the bare header (#1358).
    pub(super) fn model_mm_per_paper_mm(&self, layout: &str, mm_per_unit: Option<f64>) -> Option<f64> {
        // Paper layouts can contain several viewports with unrelated scales.
        if !layout.eq_ignore_ascii_case("Model") {
            return None;
        }
        let mm = mm_per_unit?;
        let ratio = mm / (self.scale * crate::pdf_ingest::PT_TO_MM);
        crate::pdf_ingest::valid_import_scale(ratio).then_some(ratio)
    }

    /// krilla leaves out a stroke that has neither width nor height, so do not round to that.
    pub(super) fn stroke_points(&self, points: &[(f64, f64)]) -> PagePoints {
        let (flat_x, flat_y) = flat(points);
        self.points(flat_x && flat_y)
    }

    /// krilla leaves out a filled area without width or without height, so do not round to that.
    /// The rings of one fill share a path and its fill rule, so a ring has no frame of its own:
    /// it is written exactly where rounding would change its area.
    pub(super) fn fill_points(&self, points: &[(f64, f64)]) -> PagePoints {
        let (flat_x, flat_y) = flat(points);
        let first = self.points(flat_x || flat_y);
        if first == PagePoints::Rounded && !keeps_area(points, |at| polygon_area(points, at), first) {
            PagePoints::Exact
        } else {
            first
        }
    }

    /// A PDF fill applies its winding rule to the whole path. If one ring needs
    /// local coordinates, all its siblings must use the same frame.
    pub(super) fn compound_fill(&self, rings: &[Vec<(f64, f64)>]) -> ClosedPoints {
        let preserves = |kind| rings.iter().all(|ring| {
            keeps_area(ring, |at| polygon_area(ring, at), kind)
        });
        let rounded = rings.iter().all(|ring| self.fill_points(ring) == PagePoints::Rounded);
        if rounded {
            return ClosedPoints { points: PagePoints::Rounded, keeps_area: true };
        }
        let Some(ring) = rings.iter().find(|ring| {
            !keeps_area(ring, |at| polygon_area(ring, at), PagePoints::Exact)
        }) else {
            return ClosedPoints { points: PagePoints::Exact, keeps_area: true };
        };
        let points = PagePoints::Local(LocalFrame::along(ring));
        if preserves(points) {
            return ClosedPoints { points, keeps_area: true };
        }
        let translated = PagePoints::Local(LocalFrame::median_origin(ring));
        if preserves(translated) {
            return ClosedPoints { points: translated, keeps_area: true };
        }
        ClosedPoints { points, keeps_area: false }
    }

    /// The points of a stroked closed polyline.
    pub(super) fn closed_polyline_points(&self, points: &[(f64, f64)]) -> ClosedPoints {
        self.closed_points(points, |at| polygon_area(points, at))
    }

    /// The points of a closed chain of cubic curves; `points` are all their points.
    pub(super) fn closed_cubics_points(&self, cubics: &[[(f64, f64); 4]]) -> ClosedPoints {
        self.closed_points(cubics.as_flattened(), |at| cubics_area(cubics, at))
    }

    /// Like a stroke, then exactly, then in a frame of its own, the first that keeps the area.
    fn closed_points(
        &self,
        points: &[(f64, f64)],
        area: impl Fn(&dyn Fn((f64, f64)) -> (f64, f64)) -> f64,
    ) -> ClosedPoints {
        let first = self.stroke_points(points);
        let frame = PagePoints::Local(LocalFrame::along(points));
        let candidates = [first, PagePoints::Exact, frame];
        let start = usize::from(first == PagePoints::Exact);
        for points_kind in &candidates[start..] {
            if keeps_area(points, &area, *points_kind) {
                return ClosedPoints { points: *points_kind, keeps_area: true };
            }
        }
        ClosedPoints { points: frame, keeps_area: false }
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
            Self::Local(frame) => {
                let (x, y) = frame.local((x, y));
                (x as f32, y as f32)
            }
        }
    }

    /// Where a reader of the PDF finds the point on the page.
    pub(super) fn written(self, p: (f64, f64)) -> (f64, f64) {
        let (x, y) = self.at(p);
        let (x, y) = (f64::from(x), f64::from(y));
        match self {
            Self::Local(frame) => frame.page((x, y)),
            Self::Rounded | Self::Exact => (x, y),
        }
    }

    /// The `cm` to draw the path in, if the points are in a frame of their own.
    pub(super) fn transform(self) -> Option<Transform> {
        match self {
            Self::Local(frame) => Some(frame.transform()),
            Self::Rounded | Self::Exact => None,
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

/// Does the shape, written this way, keep its area? A shape whose area is lost in the noise of
/// `f64`, such as a closed polyline along one line, has none to keep.
fn keeps_area(
    points: &[(f64, f64)],
    area: impl Fn(&dyn Fn((f64, f64)) -> (f64, f64)) -> f64,
    kind: PagePoints,
) -> bool {
    let exact = area(&|p| p);
    let (x0, x1, y0, y1) = points.iter().fold(
        (f64::INFINITY, f64::NEG_INFINITY, f64::INFINITY, f64::NEG_INFINITY),
        |(x0, x1, y0, y1), &(x, y)| (x0.min(x), x1.max(x), y0.min(y), y1.max(y)),
    );
    let extent = (x1 - x0).max(y1 - y0);
    let noise = 16. * f64::EPSILON * points.len() as f64 * extent * extent;
    if !exact.is_finite() || exact.abs() <= noise {
        return true;
    }
    let written = area(&|p| kind.written(p));
    (written - exact).abs() <= AREA_TOLERANCE * exact.abs()
}

/// The signed area of the closed polygon through the points, each where `at` puts it.
/// Taken from the first point, so that far page coordinates do not cancel a small area.
pub(super) fn polygon_area(points: &[(f64, f64)], at: &dyn Fn((f64, f64)) -> (f64, f64)) -> f64 {
    let Some((&first, rest)) = points.split_first() else {
        return 0.;
    };
    let origin = at(first);
    let mut previous = (0., 0.);
    let mut twice = 0.;
    for &p in rest {
        let (x, y) = at(p);
        let q = (x - origin.0, y - origin.1);
        twice += previous.0 * q.1 - q.0 * previous.1;
        previous = q;
    }
    twice / 2.
}

/// The signed area of a closed chain of cubic curves, each point where `at` puts it.
pub(super) fn cubics_area(cubics: &[[(f64, f64); 4]], at: &dyn Fn((f64, f64)) -> (f64, f64)) -> f64 {
    let Some(first) = cubics.first() else {
        return 0.;
    };
    let origin = at(first[0]);
    let point = |p: (f64, f64)| {
        let (x, y) = at(p);
        Point::new(x - origin.0, y - origin.1)
    };
    cubics
        .iter()
        .map(|c| CubicBez::new(point(c[0]), point(c[1]), point(c[2]), point(c[3])).signed_area())
        .sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page() -> PdfViewport {
        PdfViewport::from_bbox((0.0, 0.0, 420.0, 297.0), 0.0)
    }

    /// A closed chain of four cubics around an ellipse with half axes `a` and `b`, turned by
    /// `angle`, around `centre` on the page.
    fn ellipse(centre: (f64, f64), a: f64, b: f64, angle: f64) -> Vec<[(f64, f64); 4]> {
        let k = 4. / 3. * (2f64.sqrt() - 1.);
        let ends = [(a, 0.), (0., b), (-a, 0.), (0., -b), (a, 0.)];
        let tangents = [(0., b), (-a, 0.), (0., -b), (a, 0.), (0., b)];
        let (sin, cos) = angle.sin_cos();
        let place = |(x, y): (f64, f64)| (centre.0 + x * cos - y * sin, centre.1 + x * sin + y * cos);
        (0..4)
            .map(|i| {
                let (p0, p3, t0, t3) = (ends[i], ends[i + 1], tangents[i], tangents[i + 1]);
                [p0, (p0.0 + k * t0.0, p0.1 + k * t0.1), (p3.0 - k * t3.0, p3.1 - k * t3.1), p3].map(place)
            })
            .collect()
    }

    fn written_area(cubics: &[[(f64, f64); 4]], points: PagePoints) -> f64 {
        cubics_area(cubics, &|p| points.written(p))
    }

    #[test]
    fn model_scale_requires_known_units_and_an_importable_ratio() {
        let vp = PdfViewport { scale: 72.0, ..page() };
        // Inches, as `$INSUNITS = 1` converts them.
        assert_eq!(vp.model_mm_per_paper_mm("Model", Some(0.0254 * 1000.)), Some(1.0));
        assert_eq!(vp.model_mm_per_paper_mm("Model", None), None);
        assert_eq!(vp.model_mm_per_paper_mm("Layout1", Some(1.0)), None);
        // Gigametres (code 17) give no importable ratio.
        assert_eq!(vp.model_mm_per_paper_mm("Model", Some(1e12)), None);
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

    /// #894: half axes of 286 pt and 0.000 29 pt, as `d.ellipse([0,0],100,0.00005)` on an A3 page.
    #[test]
    fn a_flat_closed_curve_keeps_its_area_in_either_direction() {
        for angle in [0., std::f64::consts::FRAC_PI_2] {
            let cubics = ellipse((595.275, 420.945), 286.6, 0.000_287, angle);
            let exact = cubics_area(&cubics, &|p| p).abs();
            // Rounded, it is a line, and the f32 of the page loses some percent of it too.
            assert_eq!(written_area(&cubics, PagePoints::Rounded), 0.);
            let in_f32 = written_area(&cubics, PagePoints::Exact).abs();
            assert!((in_f32 - exact).abs() > AREA_TOLERANCE * exact, "{in_f32} {exact}");

            let closed = page().closed_cubics_points(&cubics);
            assert!(closed.keeps_area);
            assert!(matches!(closed.points, PagePoints::Local(_)), "{closed:?}");
            let kept = written_area(&cubics, closed.points).abs();
            assert!((kept - exact).abs() <= 1e-6 * exact, "{kept} {exact}");
            // Every point is still where it was on the page, within one step.
            for &p in cubics.as_flattened() {
                let q = closed.points.written(p);
                assert!((q.0 - p.0).abs() < 1e-3 && (q.1 - p.1).abs() < 1e-3, "{p:?} {q:?}");
            }
        }
    }

    #[test]
    fn a_thin_closed_curve_at_an_angle_keeps_its_area() {
        let cubics = ellipse((500., 400.), 200., 0.000_06, 0.5);
        let exact = cubics_area(&cubics, &|p| p).abs();
        let closed = page().closed_cubics_points(&cubics);
        assert!(closed.keeps_area);
        let PagePoints::Local(frame) = closed.points else { panic!("{closed:?}") };
        let [a, b, ..] = frame.m;
        assert!((f64::from(b).atan2(f64::from(a)) - 0.5).abs() < 1e-6);
        let kept = written_area(&cubics, closed.points).abs();
        assert!((kept - exact).abs() <= AREA_TOLERANCE * exact, "{kept} {exact}");
    }

    /// Short half axes of 0.057 pt and 0.0115 pt: rounding changes the area by percents, the
    /// `f32` of the page keeps it.
    #[test]
    fn a_closed_curve_that_rounding_would_distort_is_exact() {
        let cubics = ellipse((595.275, 420.945), 286.6, 0.057, 0.);
        let exact = cubics_area(&cubics, &|p| p).abs();
        let rounded = written_area(&cubics, PagePoints::Rounded).abs();
        assert!((rounded - exact).abs() > AREA_TOLERANCE * exact, "{rounded} {exact}");
        let closed = page().closed_cubics_points(&cubics);
        assert_eq!(closed, ClosedPoints { points: PagePoints::Exact, keeps_area: true });
    }

    #[test]
    fn an_ordinary_closed_curve_keeps_three_decimals() {
        let cubics = ellipse((595.275, 420.945), 286.6, 120.3, 0.3);
        let closed = page().closed_cubics_points(&cubics);
        assert_eq!(closed, ClosedPoints { points: PagePoints::Rounded, keeps_area: true });
    }

    #[test]
    fn a_closed_shape_without_area_stays_a_line() {
        // A horizontal closed polyline, and one along a diagonal: rounding takes nothing away.
        let flat = [(10.0, 5.0), (90.0, 5.0), (50.0, 5.0)];
        let page = page();
        assert_eq!(page.closed_polyline_points(&flat).points, PagePoints::Rounded);
        let diagonal = [(10.1, 10.1), (90.3, 90.3), (50.7, 50.7)];
        assert_eq!(page.closed_polyline_points(&diagonal), ClosedPoints { points: PagePoints::Rounded, keeps_area: true });
    }

    #[test]
    fn a_flat_closed_polyline_keeps_its_area() {
        let strip = [(10.0, 500.0), (900.0, 500.0), (900.0, 500.000_4), (10.0, 500.000_4)];
        let exact = polygon_area(&strip, &|p| p).abs();
        let closed = page().closed_polyline_points(&strip);
        assert!(closed.keeps_area);
        assert_ne!(closed.points, PagePoints::Rounded);
        let kept = polygon_area(&strip, &|p| closed.points.written(p)).abs();
        assert!((kept - exact).abs() <= AREA_TOLERANCE * exact, "{kept} {exact}");
    }

    #[test]
    fn a_plot_to_scale_writes_a_flat_closed_curve_in_its_own_frame() {
        let plot = PdfViewport { to_scale: true, ..page() };
        let cubics = ellipse((595.275, 420.945), 286.6, 0.000_287, 0.);
        let closed = plot.closed_cubics_points(&cubics);
        assert!(closed.keeps_area && matches!(closed.points, PagePoints::Local(_)), "{closed:?}");
        let ordinary = ellipse((595.275, 420.945), 286.6, 120.3, 0.);
        assert_eq!(plot.closed_cubics_points(&ordinary).points, PagePoints::Exact);
    }

    #[test]
    fn a_fill_that_rounding_would_flatten_is_exact() {
        // A sliver along a diagonal: wider than a step in both directions, but rounding moves
        // its long sides onto each other.
        let sliver = [(100.0, 100.0), (700.0, 700.0), (700.000_3, 699.999_7)];
        assert_eq!(page().fill_points(&sliver), PagePoints::Exact);
    }

    #[test]
    fn a_frame_writes_the_points_back_where_they_were() {
        let points = [(812.5, 233.25), (13.0, 640.0), (400.0, 400.0)];
        let frame = LocalFrame::along(&points);
        for p in points {
            let q = PagePoints::Local(frame).written(p);
            assert!((q.0 - p.0).abs() < 1e-3 && (q.1 - p.1).abs() < 1e-3, "{p:?} {q:?}");
        }
        assert_eq!(PagePoints::Rounded.transform(), None);
        assert_eq!(PagePoints::Exact.transform(), None);
        assert!(PagePoints::Local(frame).transform().is_some());
    }
}
