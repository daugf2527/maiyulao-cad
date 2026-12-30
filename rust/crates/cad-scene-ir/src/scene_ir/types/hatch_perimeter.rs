//! Boundary length of a HATCH, measured on its stored edges instead of the sampled points.
use super::*;
use crate::entity_geom::hatch::HatchBoundaryLoop;
use acadrust::entities::{BoundaryEdge, BoundaryPath, Hatch, HatchStyleType};
use region_area::{ring_length, seg_ends};

/// Length of the loops that bound the filled area, in the units and the plane of `area`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct HatchPerimeter {
    /// Outlines, including those of separate areas and of islands inside holes.
    pub outer: f64,
    pub holes: f64,
    /// Every counted loop in full. An edge that two loops share counts twice.
    pub total: f64,
    /// False for collapsed or very thin loops, spline edges, gaps, reversed edges, overlaps
    /// or crossings. `total` may then differ from the outline of the filled area.
    pub exact: bool,
}

pub(in crate::scene_ir) fn hatch_perimeter(
    h: &Hatch,
    xy: &SceneMat2D,
    loops: &[HatchBoundaryLoop],
    filled: &HatchPaths,
) -> HatchPerimeter {
    let deepest = match h.style {
        HatchStyleType::Normal => usize::MAX,
        HatchStyleType::Outer => 1,
        HatchStyleType::Ignore => 0,
    };
    let (mut outer, mut holes, mut exact) = (0.0, 0.0, true);
    let (mut net, mut gross) = (0.0, 0.0);
    for l in loops.iter().filter(|l| l.points.len() >= 3 && l.depth <= deepest) {
        let Some(path) = h.paths.get(l.index) else { continue };
        // A collapsed ring can add length without changing the area check below.
        // Use its own span so a small hole in a large fill is still measurable.
        let [x0, y0, x1, y1] = l.bbox;
        let diag = (x1 - x0).hypot(y1 - y0);
        let (_, eps_area) = ring_tolerances(l.bbox, local_length_tolerance(diag));
        if l.area <= eps_area.max(AREA_REL_ERROR * diag * diag) {
            exact = false;
            // A bow tie can have zero signed area, and sampled chords can hide a curve.
            let straight = path.edges.iter().all(|edge| match edge {
                BoundaryEdge::Line(_) => true,
                BoundaryEdge::Polyline(line) => !line.has_bulge(),
                _ => false,
            });
            if straight && !has_non_collinear_triple(&l.points, eps_area) {
                continue;
            }
        }
        let (length, closed) = ring_perimeter(path, xy, &l.points);
        if l.depth % 2 == 0 {
            outer += length;
            net += l.area;
        } else {
            holes += length;
            net -= l.area;
        }
        gross += l.area;
        exact &= closed;
    }
    // Loops that nest without crossing add up to the fill computed from the same sampled rings.
    // Curves that run closer together than their chords count as crossing.
    exact &= filled.metric.as_ref()
        .is_some_and(|m| (net - m.sampled).abs() <= AREA_REL_ERROR * gross);
    HatchPerimeter { outer, holes, total: outer + holes, exact }
}

/// Length of one loop and whether its stored curves close it by themselves. The fill joins
/// their ends with straight lines, so the lines over the gaps count too.
fn ring_perimeter(path: &BoundaryPath, xy: &SceneMat2D, points: &[[f64; 2]]) -> (f64, bool) {
    let (segs, mut exact) = ring_segments(path, xy);
    let sampled = || (polyline_perimeter(points, true), false);
    let Some([x0, y0, x1, y1]) = poly_curve_bbox(&segs) else { return sampled() };
    let tolerance = local_length_tolerance((x1 - x0).hypot(y1 - y0));
    let mut length = ring_length(&segs);
    for (seg, next) in segs.iter().zip(segs.iter().cycle().skip(1)) {
        let (end, start) = (seg_ends(seg)[1], seg_ends(next)[0]);
        let gap = (start[0] - end[0]).hypot(start[1] - end[1]);
        length += gap;
        exact &= gap <= tolerance;
    }
    if length.is_finite() { (length, exact) } else { sampled() }
}

/// The projected edges of a path, and whether each of them keeps its own curve.
fn ring_segments(path: &BoundaryPath, xy: &SceneMat2D) -> (Vec<PolyCurveSeg>, bool) {
    let place = |x: f64, y: f64| <[f64; 2]>::from(xy.apply(x, y));
    let chain = |points: &[[f64; 2]]| -> Vec<_> {
        points.windows(2).map(|w| PolyCurveSeg::Line(w[0], w[1])).collect()
    };
    let (mut segs, mut exact) = (Vec::new(), true);
    for edge in &path.edges {
        match edge {
            BoundaryEdge::Polyline(line) => {
                let raw: Vec<_> = line.vertices.iter().map(|v| ((v.x, v.y), v.z)).collect();
                if let Some(curved) = build_poly_curve_segments(&raw, line.is_closed, xy) {
                    segs.extend(*curved);
                } else {
                    let mut points: Vec<_> = raw.iter().map(|&((x, y), _)| place(x, y)).collect();
                    if line.is_closed {
                        points.extend(points.first().copied());
                    }
                    segs.extend(chain(&points));
                }
            }
            BoundaryEdge::Line(l) => segs.push(PolyCurveSeg::Line(
                place(l.start.x, l.start.y),
                place(l.end.x, l.end.y),
            )),
            BoundaryEdge::CircularArc(_) | BoundaryEdge::EllipticArc(_) => {
                let Some(arc) = crate::hatch_arc(edge) else {
                    exact = false;
                    continue;
                };
                let (sin, cos) = arc.x_rotation.sin_cos();
                segs.push(PolyCurveSeg::Arc(crate::transform::ProjectedArc {
                    center: xy.apply(arc.center.x, arc.center.y),
                    u: xy.apply_vec(arc.radii.x * cos, arc.radii.x * sin),
                    v: xy.apply_vec(-arc.radii.y * sin, arc.radii.y * cos),
                    start: arc.start_angle,
                    sweep: arc.sweep_angle,
                }));
            }
            BoundaryEdge::Spline(spline) => {
                let points: Vec<_> = crate::curves::eval_hatch_spline_edge_2d(spline)
                    .into_iter().map(|(x, y)| place(x, y)).collect();
                segs.extend(chain(&points));
                exact = false;
            }
        }
    }
    (segs, exact)
}

#[cfg(test)]
mod tests {
    use super::*;
    use acadrust::entities::hatch::{BoundaryPathFlags, LineEdge, PolylineEdge};
    use acadrust::types::Vector2;

    fn polyline(points: &[[f64; 2]], bulge: f64) -> BoundaryPath {
        let mut edge = PolylineEdge::new(Vec::new(), true);
        for &[x, y] in points {
            edge.add_vertex(Vector2::new(x, y), bulge);
        }
        let mut path = BoundaryPath::with_flags(BoundaryPathFlags::POLYLINE);
        path.add_edge(BoundaryEdge::Polyline(edge));
        path
    }

    fn square(at: f64, size: f64) -> BoundaryPath {
        let end = at + size;
        polyline(&[[at, at], [end, at], [end, end], [at, end]], 0.0)
    }

    fn sides(corners: [[f64; 2]; 8]) -> BoundaryPath {
        let mut path = BoundaryPath::new();
        for side in corners.chunks_exact(2) {
            path.add_edge(BoundaryEdge::Line(LineEdge {
                start: Vector2::new(side[0][0], side[0][1]),
                end: Vector2::new(side[1][0], side[1][1]),
            }));
        }
        path
    }

    fn measure(style: HatchStyleType, paths: Vec<BoundaryPath>, plane: Mat4) -> HatchPerimeter {
        let h = Hatch { style, paths, ..Hatch::solid() };
        let (_, filled, geometry, _) = measure_hatch(&h, &plane, &mut None);
        hatch_perimeter(&h, &SceneMat2D::projected(plane), &geometry.boundary_loops, &filled)
    }

    fn perimeter(outer: f64, holes: f64, exact: bool) -> HatchPerimeter {
        HatchPerimeter { outer, holes, total: outer + holes, exact }
    }

    #[test]
    fn style_selects_the_loops_that_bound_the_fill() {
        let paths = || vec![square(0.0, 10.0), square(2.0, 6.0), square(4.0, 2.0)];
        for (style, want) in [
            (HatchStyleType::Normal, perimeter(48.0, 24.0, true)),
            (HatchStyleType::Outer, perimeter(40.0, 24.0, true)),
            (HatchStyleType::Ignore, perimeter(40.0, 0.0, true)),
        ] {
            assert_eq!(measure(style, paths(), Mat4::IDENTITY), want);
        }
    }

    #[test]
    fn a_reversed_edge_is_walked_as_the_fill_walks_it() {
        let [a, b, c, d] = [[0.0, 0.0], [10.0, 0.0], [10.0, 10.0], [0.0, 10.0]];
        let run = |path| measure(HatchStyleType::Normal, vec![path], Mat4::IDENTITY);
        assert_eq!(run(sides([a, b, b, c, c, d, d, a])), perimeter(40.0, 0.0, true));
        assert_eq!(run(sides([a, b, c, b, c, d, d, a])), perimeter(60.0, 0.0, false));
    }

    #[test]
    fn a_stretched_circle_is_measured_as_an_ellipse() {
        let circle = polyline(&[[-5.0, 0.0], [5.0, 0.0]], 1.0);
        let stretch = Mat4::scale(2.0, 1.0, 1.0);
        let got = measure(HatchStyleType::Normal, vec![circle], stretch);
        // Semi-axes 10 and 5, by Ramanujan's second formula.
        assert!((got.total - 48.4422).abs() < 1e-4 && got.exact, "{got:?}");
    }

    #[test]
    fn a_distant_origin_does_not_open_a_loop() {
        let far = Mat4::translation(1e6, -1e6, 0.0);
        let paths = vec![square(0.0, 10.0), polyline(&[[3.0, 5.0], [7.0, 5.0]], 1.0)];
        let got = measure(HatchStyleType::Normal, paths, far);
        assert!(got.exact, "{got:?}");
        assert!((got.outer - 40.0).abs() < 1e-6 && (got.holes - 2.0 * TAU).abs() < 1e-6, "{got:?}");
    }

    #[test]
    fn collapsed_rings_do_not_add_length_inside_or_outside_the_fill() {
        for (start, end) in [(20., 80.), (200., 300.)] {
            let middle = (start + end) * 0.5;
            for rise in [0., f64::EPSILON * end] {
                let line = polyline(&[[start, 50.], [end, 50.], [middle, 50. + rise]], 0.);
                let paths = vec![square(0., 100.), line];
                for style in [HatchStyleType::Normal, HatchStyleType::Outer, HatchStyleType::Ignore] {
                    let got = measure(style, paths.clone(), Mat4::IDENTITY);
                    // A positive-area interior ring is already excluded by Ignore.
                    let ignored = matches!(style, HatchStyleType::Ignore) && start == 20. && rise > 0.;
                    assert_eq!(got, perimeter(400., 0., ignored), "{style:?} at {start}, rise {rise}");
                }
            }
        }
    }

    #[test]
    fn small_real_holes_and_self_crossings_are_not_collinear() {
        let run = |path| measure(HatchStyleType::Normal, vec![square(0., 100.), path], Mat4::IDENTITY);
        let small = run(square(1., 1. / 1024.));
        assert_eq!(small, perimeter(400., 4. / 1024., true));
        let thin = run(polyline(&[[20., 50.], [80., 50.], [50., 50.000_001]], 0.));
        assert!(thin.total > 400. && !thin.exact, "{thin:?}");
        // The lobes of a bow tie cancel in signed area, but both have edges.
        let crossed = run(polyline(&[[20., 20.], [80., 80.], [20., 80.], [80., 20.]], 0.));
        assert!(crossed.total > 400. && !crossed.exact, "{crossed:?}");
    }

    #[test]
    fn overlapping_loops_are_not_exact() {
        use HatchStyleType::*;
        for (style, second) in [
            (Outer, square(5.0, 10.0)),
            (Normal, square(5.0, 10.0)),
            (Normal, square(0.0, 10.0)),
            (Ignore, square(0.0, 10.0)),
        ] {
            let got = measure(style, vec![square(0.0, 10.0), second], Mat4::IDENTITY);
            assert_eq!(got, perimeter(80.0, 0.0, false), "{style:?}");
        }
    }

    /// Nesting keeps the sum of the loop areas equal to the fill at any size, place and count.
    #[test]
    fn clean_loops_stay_exact() {
        use HatchStyleType::*;
        for size in [1e-4, 1.0, 1e6] {
            for origin in [0.0, 1e6] {
                let plane = Mat4::translation(origin, -origin, 0.0).mul(&Mat4::scale(size, size, 1.0));
                let mut paths = vec![square(0.0, 101.0), square(200.0, 5.0)];
                for i in 0..1600 {
                    let (x, y) = (1.0 + 2.5 * f64::from(i % 40), 1.0 + 2.5 * f64::from(i / 40));
                    paths.push(polyline(&[[x, y + 0.5], [x + 1.0, y + 0.5]], 1.0));
                    paths.push(polyline(&[[x + 0.3, y + 0.5], [x + 0.7, y + 0.5]], 1.0));
                }
                for style in [Normal, Outer, Ignore] {
                    let got = measure(style, paths.clone(), plane);
                    assert!(got.exact, "{style:?} size {size} at {origin}: {got:?}");
                }
            }
        }
    }
}
