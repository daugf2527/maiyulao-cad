//! Visible parts of `RichSceneIR` primitives for the vector `--tiles` outputs (issue #1251).
//!
//! `RichSceneIR` leaves clipping to its consumers: a primitive's `clip_id` names the innermost
//! region of a chain (the VPCLIP of a paper viewport, then any nested XCLIPs) that the raster
//! tiles paint through as masks. The GeoJSON export and the `tiles_index` label index apply the
//! same chain to vector geometry, so they never carry what the tiles do not show.
//!
//! Each region is its polygon filled with the nonzero rule, as the raster mask fills it, and an
//! inverted region keeps what lies outside. Points are tested boundary-inclusive. Lines are split
//! where each segment meets the region's boundary (`geo`'s `line_intersection`) and each part is
//! kept by that same point test at its midpoint, so a visible piece keeps the drawn vertices bit
//! for bit and only gains the crossing points. Areas are cut with `geo`'s boolean operations
//! (`i_overlay`). Degenerate regions follow the raster mask builder: one with fewer than three
//! vertices does not clip, and one whose finite vertices enclose no area hides everything (an
//! inverted one hides nothing).
//!
//! What is cut follows what the tiles paint: a closed polyline or a circle is a stroked outline,
//! so it is cut as the closed path it draws, and only a fill (`FilledContours`) is cut as an area.
//! Cutting an outline as an area would export the region's own edges as if they were drawn.

use std::cell::OnceCell;

use geo::algorithm::bool_ops::{FillRule, OpType};
use geo::line_intersection::{line_intersection, LineIntersection};
use geo::{
    BooleanOps, BoundingRect, Contains, Coord, Intersects, Line, LineString, MultiLineString,
    MultiPolygon, Point, Polygon, Rect, Relate,
};

use crate::rich_ir::{clip_chain, ClipRegion, RichPrimitive};

/// One region's area: its polygon under the nonzero rule.
struct Area {
    shape: MultiPolygon<f64>,
    /// `None` when the polygon encloses no area.
    bbox: Option<Rect<f64>>,
    /// `Some` when the area is exactly this axis-aligned rectangle, as most viewport windows and
    /// XCLIPs are: whatever lies within its bounds is covered without a DE-9IM relation.
    rect: Option<Rect<f64>>,
    /// Every edge of the area's rings, where a line can enter or leave it.
    edges: Vec<Line<f64>>,
}

impl Area {
    fn new(shape: MultiPolygon<f64>) -> Self {
        let bbox = shape.bounding_rect();
        let rect = bbox.filter(|b| is_rect(&shape, b));
        let edges = shape
            .iter()
            .flat_map(|poly| std::iter::once(poly.exterior()).chain(poly.interiors()))
            .flat_map(|ring| ring.lines())
            .collect();
        Self { shape, bbox, rect, edges }
    }

    /// Whether a point shows through this region, boundary inclusive.
    fn shows(&self, inverted: bool, p: Coord<f64>) -> bool {
        let pt = Point::from(p);
        if inverted {
            !self.shape.contains(&pt)
        } else {
            self.shape.intersects(&pt)
        }
    }
}

/// Whether `shape` is one hole-free polygon whose vertices are exactly the four corners of `b`.
fn is_rect(shape: &MultiPolygon<f64>, b: &Rect<f64>) -> bool {
    let [poly] = shape.0.as_slice() else {
        return false;
    };
    let (lo, hi) = (b.min(), b.max());
    if !poly.interiors().is_empty() || !(lo.x < hi.x && lo.y < hi.y) {
        return false;
    }
    let side = |v: f64, lo: f64, hi: f64| {
        if v == lo {
            Some(0)
        } else if v == hi {
            Some(1)
        } else {
            None
        }
    };
    let mut corners = [false; 4];
    for c in poly.exterior().coords() {
        let (Some(i), Some(j)) = (side(c.x, lo.x, hi.x), side(c.y, lo.y, hi.y)) else {
            return false;
        };
        corners[i + 2 * j] = true;
    }
    corners == [true; 4]
}

#[derive(Clone, Copy)]
enum Relation {
    Keeps,
    Drops,
    Crosses,
}

/// What a primitive's clip chain leaves of it.
#[derive(Debug, PartialEq)]
pub(super) enum Visible<T> {
    /// Nothing is clipped away: export the primitive's own geometry unchanged.
    Whole,
    /// The visible pieces in world coordinates, possibly none.
    Pieces(T),
}

impl<T> Visible<T> {
    fn map<U>(self, f: impl FnOnce(T) -> U) -> Visible<U> {
        match self {
            Self::Whole => Visible::Whole,
            Self::Pieces(t) => Visible::Pieces(f(t)),
        }
    }
}

/// The GeoJSON geometry left of a clipped primitive; empty when nothing of it shows.
#[derive(Debug, PartialEq)]
pub(super) enum Shape {
    /// `[outer, holes…]` rings of each visible area.
    Areas(Vec<Vec<Vec<[f64; 2]>>>),
    /// Visible pieces of a polyline.
    Paths(Vec<Vec<[f64; 2]>>),
    /// Visible pieces of two-point segments.
    Segments(Vec<[[f64; 2]; 2]>),
}

impl Shape {
    /// Map world coordinates to output ones, dropping vertices `to_xy` rejects and any ring or
    /// path left too short.
    pub(super) fn map(self, to_xy: impl Fn(f64, f64) -> Option<[f64; 2]>) -> Self {
        let path = |p: &[[f64; 2]]| -> Vec<[f64; 2]> {
            p.iter().filter_map(|q| to_xy(q[0], q[1])).collect()
        };
        match self {
            Self::Areas(areas) => Self::Areas(
                areas
                    .iter()
                    .filter_map(|rings| {
                        let mut out: Vec<Vec<[f64; 2]>> = rings.iter().map(|r| path(r)).collect();
                        if out.first().is_none_or(|outer| outer.len() < 4) {
                            return None;
                        }
                        out.retain(|ring| ring.len() >= 4);
                        Some(out)
                    })
                    .collect(),
            ),
            Self::Paths(paths) => {
                Self::Paths(paths.iter().map(|p| path(p)).filter(|p| p.len() >= 2).collect())
            }
            Self::Segments(segments) => Self::Segments(
                segments
                    .iter()
                    .filter_map(|&[a, b]| Some([to_xy(a[0], a[1])?, to_xy(b[0], b[1])?]))
                    .collect(),
            ),
        }
    }
}

/// Lazily built clip areas of one scene, shared by every primitive that names them.
pub(super) struct ClipView<'a> {
    regions: &'a [ClipRegion],
    areas: Vec<OnceCell<Option<Area>>>,
}

impl<'a> ClipView<'a> {
    pub(super) fn new(regions: &'a [ClipRegion]) -> Self {
        Self { regions, areas: regions.iter().map(|_| OnceCell::new()).collect() }
    }

    /// The clipping regions of the chain, outermost first, with their `inverted` flag.
    fn chain(&self, clip_id: Option<u32>) -> impl Iterator<Item = (&Area, bool)> + '_ {
        clip_chain(self.regions, clip_id).filter_map(move |id| {
            let region = &self.regions[id as usize];
            self.areas[id as usize]
                .get_or_init(|| area_of(region))
                .as_ref()
                .map(|area| (area, region.inverted))
        })
    }

    /// What the clip chain leaves of one exported primitive, in world coordinates: `Whole` for
    /// every unclipped or fully visible primitive, which keeps its own export path.
    pub(super) fn primitive(&self, prim: &RichPrimitive) -> Visible<Shape> {
        let clip_id = prim.clip_id();
        if clip_id.is_none() {
            return Visible::Whole;
        }
        let point = |shown: bool| {
            if shown {
                Visible::Whole
            } else {
                Visible::Pieces(Shape::Paths(Vec::new()))
            }
        };
        match prim {
            RichPrimitive::StrokePolyline { pts, closed, .. } if *closed && pts.len() >= 3 => {
                self.outline(clip_id, pts)
            }
            RichPrimitive::StrokePolyline { pts, .. } => {
                self.lines(clip_id, std::slice::from_ref(pts)).map(Shape::Paths)
            }
            RichPrimitive::Circle { center, radius, .. } => match super::circle_ring(*center, *radius) {
                Some(ring) => self.outline(clip_id, &ring),
                None => Visible::Whole,
            },
            RichPrimitive::StrokeSegments(data) => {
                let segments: Vec<Vec<[f64; 2]>> = data
                    .segments
                    .iter()
                    .take(super::MAX_GEOJSON_SEGMENTS)
                    .map(|&(a, b)| vec![a, b])
                    .collect();
                self.lines(clip_id, &segments).map(|pieces| {
                    Shape::Segments(
                        pieces.iter().flat_map(|p| p.windows(2).map(|w| [w[0], w[1]])).collect(),
                    )
                })
            }
            RichPrimitive::FilledContours { contours, .. } => {
                let world = super::filled_polygons(contours, |x, y| {
                    (x.is_finite() && y.is_finite()).then_some([x, y])
                });
                self.areas(clip_id, &world).map(Shape::Areas)
            }
            RichPrimitive::PositionedText(text) => {
                point(self.shows_point(clip_id, text.group_anchor_world.unwrap_or(text.anchor_world)))
            }
            RichPrimitive::PointMarker { pos, .. } => point(self.shows_point(clip_id, *pos)),
            _ => Visible::Whole,
        }
    }

    /// Whether a point (a label anchor, a point marker) shows through every region of its chain.
    pub(super) fn shows_point(&self, clip_id: Option<u32>, p: [f64; 2]) -> bool {
        let p = Coord { x: p[0], y: p[1] };
        self.chain(clip_id).all(|(area, inverted)| area.shows(inverted, p))
    }

    /// Visible pieces of a closed outline (a closed polyline, a circle's ring). The tiles stroke
    /// it without filling it, so it is cut as its closed path: an outline that encloses the whole
    /// region shows nothing, and no piece ever runs along the region's edge.
    pub(super) fn outline(&self, clip_id: Option<u32>, ring: &[[f64; 2]]) -> Visible<Shape> {
        let mut path = ring.to_vec();
        if let (Some(&first), Some(&last)) = (path.first(), path.last()) {
            if first != last {
                path.push(first);
            }
        }
        self.lines(clip_id, std::slice::from_ref(&path)).map(Shape::Paths)
    }

    /// Visible pieces of open polylines, each split wherever it leaves the visible area.
    pub(super) fn lines(
        &self,
        clip_id: Option<u32>,
        paths: &[Vec<[f64; 2]>],
    ) -> Visible<Vec<Vec<[f64; 2]>>> {
        let mut cut: Option<Vec<Vec<[f64; 2]>>> = None;
        for (area, inverted) in self.chain(clip_id) {
            let current = cut.as_deref().unwrap_or(paths);
            let multi = || {
                MultiLineString::new(current.iter().map(|p| LineString::from(p.clone())).collect())
            };
            let relation =
                relate(area, inverted, bounds(current.iter().flatten()), || matrix(area, &multi()));
            match relation {
                Relation::Keeps => {}
                Relation::Drops => return Visible::Pieces(Vec::new()),
                Relation::Crosses => cut = Some(cut_paths(area, inverted, current)),
            }
        }
        cut.map_or(Visible::Whole, Visible::Pieces)
    }

    /// Visible parts of areas given as `[outer, holes…]` rings.
    pub(super) fn areas(
        &self,
        clip_id: Option<u32>,
        polygons: &[Vec<Vec<[f64; 2]>>],
    ) -> Visible<Vec<Vec<Vec<[f64; 2]>>>> {
        let mut geom: Option<MultiPolygon<f64>> = None;
        let mut changed = false;
        for (area, inverted) in self.chain(clip_id) {
            let g: &mut MultiPolygon<f64> = geom.get_or_insert_with(|| {
                MultiPolygon::new(
                    polygons
                        .iter()
                        .filter_map(|rings| {
                            let (outer, holes) = rings.split_first()?;
                            Some(Polygon::new(
                                LineString::from(outer.clone()),
                                holes.iter().map(|h| LineString::from(h.clone())).collect(),
                            ))
                        })
                        .collect(),
                )
            });
            let relation = relate(area, inverted, g.bounding_rect(), || matrix(area, &*g));
            match relation {
                Relation::Keeps => {}
                Relation::Drops => return Visible::Pieces(Vec::new()),
                Relation::Crosses => {
                    *g = if inverted {
                        g.difference(&area.shape)
                    } else {
                        g.intersection(&area.shape)
                    };
                    changed = true;
                }
            }
        }
        match geom {
            Some(g) if changed => Visible::Pieces(
                g.0.into_iter()
                    .map(|poly| {
                        std::iter::once(poly.exterior())
                            .chain(poly.interiors())
                            .map(|ring| ring.0.iter().map(|c| [c.x, c.y]).collect::<Vec<_>>())
                            .collect::<Vec<_>>()
                    })
                    .filter(|rings| rings.first().is_some_and(|outer| outer.len() >= 4))
                    .collect(),
            ),
            _ => Visible::Whole,
        }
    }
}

/// The region's area, in the order the raster mask builder (`build_clip_mask_for`) decides:
/// fewer than three vertices skip the region, and only then are non-finite vertices dropped, so
/// a region left with fewer than three finite vertices encloses no area.
fn area_of(region: &ClipRegion) -> Option<Area> {
    if region.polygon_world.len() < 3 {
        return None;
    }
    let ring: Vec<[f64; 2]> = region
        .polygon_world
        .iter()
        .copied()
        .filter(|p| p[0].is_finite() && p[1].is_finite())
        .collect();
    if ring.len() < 3 {
        return Some(Area::new(MultiPolygon::new(Vec::new())));
    }
    let raw = MultiPolygon::new(vec![Polygon::new(LineString::from(ring), Vec::new())]);
    let shape = raw.boolean_op_with_fill_rule(
        &MultiPolygon::new(Vec::new()),
        OpType::Union,
        FillRule::NonZero,
    );
    Some(Area::new(shape))
}

/// The bounds of a set of points, ignoring non-finite coordinates; `None` when none is finite.
fn bounds<'p>(points: impl Iterator<Item = &'p [f64; 2]>) -> Option<Rect<f64>> {
    points
        .filter(|p| p[0].is_finite() && p[1].is_finite())
        .fold(None, |acc: Option<(Coord<f64>, Coord<f64>)>, p| {
            let c = Coord { x: p[0], y: p[1] };
            Some(match acc {
                None => (c, c),
                Some((lo, hi)) => (
                    Coord { x: lo.x.min(c.x), y: lo.y.min(c.y) },
                    Coord { x: hi.x.max(c.x), y: hi.y.max(c.y) },
                ),
            })
        })
        .map(|(lo, hi)| Rect::new(lo, hi))
}

/// The pieces of `paths` one region leaves. Each segment is split at every point where it meets
/// the region's boundary, and each part between two such points lies wholly on one side, so its
/// midpoint decides it with the same boundary-inclusive test as `shows_point`. A piece's
/// vertices are the drawn ones, unchanged, plus the crossing points; segments with a non-finite
/// end are never drawn and show nothing. A closed path keeps its seam joined.
fn cut_paths(area: &Area, inverted: bool, paths: &[Vec<[f64; 2]>]) -> Vec<Vec<[f64; 2]>> {
    let mut pieces: Vec<Vec<[f64; 2]>> = Vec::new();
    for path in paths {
        let first = pieces.len();
        let mut open = false;
        for w in path.windows(2) {
            let (a, b) = (Coord { x: w[0][0], y: w[0][1] }, Coord { x: w[1][0], y: w[1][1] });
            if ![a.x, a.y, b.x, b.y].iter().all(|v| v.is_finite()) {
                open = false;
                continue;
            }
            let seg = Line::new(a, b);
            let d = b - a;
            let len2 = d.x * d.x + d.y * d.y;
            let at = |p: Coord<f64>| ((p - a).x * d.x + (p - a).y * d.y) / len2;
            let mut stops: Vec<(f64, Coord<f64>)> = Vec::new();
            if len2 > 0.0 {
                let seg_bbox = seg.bounding_rect();
                for edge in area.edges.iter().filter(|e| e.bounding_rect().intersects(&seg_bbox)) {
                    match line_intersection(seg, *edge) {
                        Some(LineIntersection::SinglePoint { intersection, .. }) => {
                            stops.push((at(intersection), intersection));
                        }
                        Some(LineIntersection::Collinear { intersection }) => {
                            stops.push((at(intersection.start), intersection.start));
                            stops.push((at(intersection.end), intersection.end));
                        }
                        None => {}
                    }
                }
                // The segment's own ends are the outer stops, exactly as drawn.
                stops.retain(|&(t, p)| t > 0.0 && t < 1.0 && p != a && p != b);
                stops.sort_by(|x, y| x.0.total_cmp(&y.0));
                stops.dedup_by(|x, y| x.1 == y.1);
            }
            stops.insert(0, (0.0, a));
            stops.push((1.0, b));
            for pair in stops.windows(2) {
                let (p, q) = (pair[0].1, pair[1].1);
                if !area.shows(inverted, Coord { x: (p.x + q.x) / 2.0, y: (p.y + q.y) / 2.0 }) {
                    open = false;
                    continue;
                }
                let (p, q) = ([p.x, p.y], [q.x, q.y]);
                if !open {
                    pieces.push(if p == q { vec![p] } else { vec![p, q] });
                    open = true;
                } else if let Some(piece) = pieces.last_mut() {
                    if piece.last() != Some(&q) {
                        piece.push(q);
                    }
                }
            }
        }
        if pieces.len() - first >= 2 && path.first() == path.last() {
            let joins = |p: Option<&[f64; 2]>| p.is_some() && p == path.first();
            if joins(pieces[first].first()) && joins(pieces.last().and_then(|p| p.last())) {
                let tail = pieces.pop().unwrap_or_default();
                let head = std::mem::replace(&mut pieces[first], tail);
                pieces[first].extend_from_slice(&head[1..]);
            }
        }
    }
    pieces.retain(|p| p.len() >= 2);
    pieces
}

/// Whether the area covers a geometry, and whether it meets it at all (DE-9IM, boundary inclusive).
fn matrix<G: Relate<f64>>(area: &Area, geom: &G) -> (bool, bool) {
    let m = area.shape.relate(geom);
    (m.is_covers(), m.is_intersects())
}

/// How one region treats a geometry with bounds `geom_bbox`. A rectangle covers what lies within
/// its bounds; otherwise the exact relation `covers_meets` (see `matrix`) is only computed when
/// the bounding boxes overlap.
fn relate(
    area: &Area,
    inverted: bool,
    geom_bbox: Option<Rect<f64>>,
    covers_meets: impl FnOnce() -> (bool, bool),
) -> Relation {
    let (outside, within) = if inverted {
        (Relation::Keeps, Relation::Drops)
    } else {
        (Relation::Drops, Relation::Keeps)
    };
    let Some(geom_bbox) = geom_bbox else {
        return Relation::Drops;
    };
    match area.bbox {
        Some(bbox) if bbox.intersects(&geom_bbox) => {}
        _ => return outside,
    }
    if let Some(rect) = area.rect {
        let (lo, hi, glo, ghi) = (rect.min(), rect.max(), geom_bbox.min(), geom_bbox.max());
        if lo.x <= glo.x && lo.y <= glo.y && ghi.x <= hi.x && ghi.y <= hi.y {
            return within;
        }
    }
    let (covers, meets) = covers_meets();
    if covers {
        within
    } else if !meets {
        outside
    } else {
        Relation::Crosses
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `i_overlay` snaps boolean-op output to an integer grid spanning the operands' bounds
    /// (about 1e-9 of the extent); these tests use extents of tens of units.
    const TOL: f64 = 1e-6;

    fn square(x0: f64, y0: f64, x1: f64, y1: f64) -> Vec<[f64; 2]> {
        vec![[x0, y0], [x1, y0], [x1, y1], [x0, y1]]
    }

    fn region(polygon_world: Vec<[f64; 2]>, inverted: bool, parent_clip: Option<u32>) -> ClipRegion {
        ClipRegion { polygon_world, inverted, parent_clip }
    }

    fn x_range(path: &[[f64; 2]]) -> (f64, f64) {
        path.iter().fold((f64::INFINITY, f64::NEG_INFINITY), |(a, b), p| (a.min(p[0]), b.max(p[0])))
    }

    fn ring_area(ring: &[[f64; 2]]) -> f64 {
        ring.windows(2).map(|w| w[0][0] * w[1][1] - w[1][0] * w[0][1]).sum::<f64>().abs() / 2.0
    }

    fn total_area(polys: &[Vec<Vec<[f64; 2]>>]) -> f64 {
        polys
            .iter()
            .map(|rings| ring_area(&rings[0]) - rings[1..].iter().map(|h| ring_area(h)).sum::<f64>())
            .sum()
    }

    #[test]
    fn points_are_tested_boundary_inclusive_and_inverted_regions_keep_the_outside() {
        let regions = [
            region(square(0.0, 0.0, 10.0, 10.0), false, None),
            region(square(0.0, 0.0, 10.0, 10.0), true, None),
        ];
        let view = ClipView::new(&regions);
        assert!(view.shows_point(Some(0), [5.0, 5.0]));
        assert!(view.shows_point(Some(0), [10.0, 5.0]));
        assert!(!view.shows_point(Some(0), [10.5, 5.0]));
        assert!(!view.shows_point(Some(1), [5.0, 5.0]));
        assert!(view.shows_point(Some(1), [10.0, 5.0]));
        assert!(view.shows_point(Some(1), [12.0, 5.0]));
        assert!(view.shows_point(None, [1e9, -1e9]));
    }

    #[test]
    fn nested_chain_intersects_the_viewport_with_its_xclip() {
        let regions = [
            region(square(0.0, 0.0, 10.0, 10.0), false, None),
            region(square(5.0, 5.0, 15.0, 15.0), false, Some(0)),
        ];
        let view = ClipView::new(&regions);
        assert!(view.shows_point(Some(1), [7.0, 7.0]));
        assert!(!view.shows_point(Some(1), [12.0, 12.0]));
        assert!(!view.shows_point(Some(1), [2.0, 2.0]));
        let Visible::Pieces(pieces) = view.lines(Some(1), &[vec![[-5.0, 7.0], [20.0, 7.0]]]) else {
            panic!("a line across both windows is cut");
        };
        assert_eq!(pieces.len(), 1);
        let (lo, hi) = x_range(&pieces[0]);
        assert!((lo - 5.0).abs() < TOL && (hi - 10.0).abs() < TOL, "{pieces:?}");
    }

    #[test]
    fn lines_are_cut_at_the_window_and_kept_whole_inside_it() {
        let regions = [
            region(square(0.0, 0.0, 10.0, 10.0), false, None),
            region(square(0.0, 0.0, 10.0, 10.0), true, None),
        ];
        let view = ClipView::new(&regions);
        let inside = vec![vec![[1.0, 1.0], [9.0, 9.0], [1.0, 9.0]]];
        assert_eq!(view.lines(Some(0), &inside), Visible::Whole);
        assert_eq!(view.lines(None, &[vec![[-5.0, 5.0], [15.0, 5.0]]]), Visible::Whole);
        assert_eq!(
            view.lines(Some(0), &[vec![[20.0, 5.0], [30.0, 5.0]]]),
            Visible::Pieces(Vec::new())
        );
        let crossing = [vec![[-5.0, 5.0], [15.0, 5.0]]];
        let Visible::Pieces(pieces) = view.lines(Some(0), &crossing) else { panic!() };
        assert_eq!(pieces.len(), 1);
        let (lo, hi) = x_range(&pieces[0]);
        assert!(lo.abs() < TOL && (hi - 10.0).abs() < TOL, "{pieces:?}");
        let Visible::Pieces(mut outside) = view.lines(Some(1), &crossing) else { panic!() };
        outside.sort_by(|a, b| x_range(a).0.total_cmp(&x_range(b).0));
        assert_eq!(outside.len(), 2, "{outside:?}");
        assert!((x_range(&outside[0]).1).abs() < TOL);
        assert!((x_range(&outside[1]).0 - 10.0).abs() < TOL);
        assert_eq!(view.lines(Some(1), &inside), Visible::Pieces(Vec::new()));
    }

    #[test]
    fn concave_window_splits_a_line_without_bridging_the_notch() {
        // U-shaped viewport: the notch between x = 4 and x = 6 above y = 5 is not visible.
        let u = vec![[0.0, 0.0], [10.0, 0.0], [10.0, 10.0], [6.0, 10.0], [6.0, 5.0], [4.0, 5.0], [4.0, 10.0], [0.0, 10.0]];
        let regions = [region(u, false, None)];
        let view = ClipView::new(&regions);
        let Visible::Pieces(mut pieces) = view.lines(Some(0), &[vec![[-1.0, 8.0], [11.0, 8.0]]]) else {
            panic!()
        };
        pieces.sort_by(|a, b| x_range(a).0.total_cmp(&x_range(b).0));
        assert_eq!(pieces.len(), 2, "{pieces:?}");
        assert!((x_range(&pieces[0]).1 - 4.0).abs() < TOL);
        assert!((x_range(&pieces[1]).0 - 6.0).abs() < TOL);
        assert!(!view.shows_point(Some(0), [5.0, 8.0]));
        assert!(view.shows_point(Some(0), [5.0, 2.0]));
    }

    #[test]
    fn areas_are_intersected_or_subtracted_exactly() {
        let regions = [
            region(square(0.0, 0.0, 10.0, 10.0), false, None),
            region(square(0.0, 0.0, 10.0, 10.0), true, None),
        ];
        let view = ClipView::new(&regions);
        let mut ring = square(-5.0, -5.0, 5.0, 5.0);
        ring.push(ring[0]);
        let polys = [vec![ring]];
        let Visible::Pieces(kept) = view.areas(Some(0), &polys) else { panic!() };
        assert!((total_area(&kept) - 25.0).abs() < TOL, "{kept:?}");
        for p in kept.iter().flatten().flatten() {
            assert!((-TOL..=5.0 + TOL).contains(&p[0]) && (-TOL..=5.0 + TOL).contains(&p[1]), "{kept:?}");
        }
        let Visible::Pieces(outside) = view.areas(Some(1), &polys) else { panic!() };
        assert!((total_area(&outside) - 75.0).abs() < TOL, "{outside:?}");
        let mut small = square(2.0, 2.0, 3.0, 3.0);
        small.push(small[0]);
        assert_eq!(view.areas(Some(0), &[vec![small.clone()]]), Visible::Whole);
        assert_eq!(view.areas(Some(1), &[vec![small]]), Visible::Pieces(Vec::new()));
    }

    #[test]
    fn shapes_map_to_output_coordinates_and_drop_what_degenerates() {
        let keep_right = |x: f64, y: f64| (x >= 0.0).then_some([x * 2.0, y]);
        let mut ring = square(0.0, 0.0, 1.0, 1.0);
        ring.push(ring[0]);
        let mut hole = square(-0.5, 0.2, -0.1, 0.4);
        hole.push(hole[0]);
        assert_eq!(
            Shape::Areas(vec![vec![ring, hole]]).map(keep_right),
            Shape::Areas(vec![vec![vec![[0.0, 0.0], [2.0, 0.0], [2.0, 1.0], [0.0, 1.0], [0.0, 0.0]]]])
        );
        assert_eq!(
            Shape::Paths(vec![vec![[-1.0, 0.0], [1.0, 0.0]], vec![[1.0, 0.0], [2.0, 0.0]]]).map(keep_right),
            Shape::Paths(vec![vec![[2.0, 0.0], [4.0, 0.0]]])
        );
        assert_eq!(
            Shape::Segments(vec![[[-1.0, 0.0], [1.0, 0.0]], [[1.0, 0.0], [2.0, 1.0]]]).map(keep_right),
            Shape::Segments(vec![[[2.0, 0.0], [4.0, 1.0]]])
        );
    }

    /// Segments of the visible pieces of an outline, asserting it came back cut.
    fn cut_segments(visible: Visible<Shape>) -> Vec<[[f64; 2]; 2]> {
        let Visible::Pieces(Shape::Paths(pieces)) = visible else {
            panic!("the outline crosses the region edge and must come back as cut paths");
        };
        pieces.iter().flat_map(|p| p.windows(2).map(|w| [w[0], w[1]])).collect()
    }

    fn seg_len(s: &[[f64; 2]; 2]) -> f64 {
        (s[1][0] - s[0][0]).hypot(s[1][1] - s[0][1])
    }

    /// Whether some non-degenerate piece runs along the vertical line `x`: an edge that is
    /// never drawn, as an outline cut like a filled area would gain.
    fn runs_along_x(segs: &[[[f64; 2]; 2]], x: f64) -> bool {
        segs.iter()
            .any(|s| seg_len(s) > TOL && (s[0][0] - x).abs() < TOL && (s[1][0] - x).abs() < TOL)
    }

    #[test]
    fn closed_outlines_are_cut_as_strokes_never_filled() {
        let regions = [
            region(square(0.0, 0.0, 10.0, 10.0), false, None),
            region(square(0.0, 0.0, 10.0, 10.0), true, None),
        ];
        let view = ClipView::new(&regions);
        let hidden = Visible::Pieces(Shape::Paths(Vec::new()));
        // A frame around the whole window draws nothing inside it, so it shows nothing there;
        // behind an inverted region it lies wholly in the kept outside.
        let frame = square(-5.0, -5.0, 15.0, 15.0);
        assert_eq!(view.outline(Some(0), &frame), hidden);
        assert_eq!(view.outline(Some(1), &frame), Visible::Whole);
        // An outline inside the window is whole (it keeps its own Polygon export), and gone
        // behind the inverted region; an already closed ring behaves like an open one.
        let mut inner = square(2.0, 2.0, 3.0, 3.0);
        assert_eq!(view.outline(Some(0), &inner), Visible::Whole);
        inner.push(inner[0]);
        assert_eq!(view.outline(Some(0), &inner), Visible::Whole);
        assert_eq!(view.outline(Some(1), &inner), hidden);
        // Across the right edge only the three drawn sides survive on each side of x = 10,
        // 5 + 6 + 5 long, and no piece runs along the window edge.
        let across = square(5.0, 2.0, 15.0, 8.0);
        for (clip_id, lo, hi) in [(Some(0), 5.0, 10.0), (Some(1), 10.0, 15.0)] {
            let segs = cut_segments(view.outline(clip_id, &across));
            let length: f64 = segs.iter().map(seg_len).sum();
            assert!((length - 16.0).abs() < TOL, "{clip_id:?}: {segs:?}");
            assert!(!runs_along_x(&segs, 10.0), "{clip_id:?}: {segs:?}");
            for p in segs.iter().flatten() {
                assert!((lo - TOL..=hi + TOL).contains(&p[0]), "{clip_id:?}: {segs:?}");
            }
        }
        // A circle is routed through the same stroke cut: half its ring, never its chord.
        let circle = |radius: f64| RichPrimitive::Circle {
            center: [10.0, 5.0],
            radius,
            style: crate::rich_ir::StyleId(0),
            width_mul: 1.0,
            force_solid: false,
            clip_id: Some(0),
        };
        let segs = cut_segments(view.primitive(&circle(2.0)));
        assert!(!segs.is_empty());
        assert!(!runs_along_x(&segs, 10.0), "{segs:?}");
        for p in segs.iter().flatten() {
            assert!(p[0] <= 10.0 + TOL, "{segs:?}");
        }
        assert_eq!(view.primitive(&circle(50.0)), hidden);
    }

    /// Assert `piece` is `want`, the drawn vertices (`exact`) bit for bit and the crossing
    /// points within `TOL`.
    fn assert_piece(piece: &[[f64; 2]], want: &[[f64; 2]], exact: &[bool]) {
        assert_eq!(piece.len(), want.len(), "{piece:?}");
        for ((got, want), &exact) in piece.iter().zip(want).zip(exact) {
            if exact {
                assert_eq!(got, want, "{piece:?}");
            } else {
                assert!((got[0] - want[0]).abs() < TOL && (got[1] - want[1]).abs() < TOL, "{piece:?}");
            }
        }
    }

    #[test]
    fn crossing_lines_keep_their_drawn_vertices_bit_for_bit() {
        // A line some 2e7 long through a 10-unit window: a boolean op over both would snap every
        // vertex to a grid of about 1e-2, far beyond the 4-decimal output.
        let regions = [
            region(square(0.0, 0.0, 10.0, 10.0), false, None),
            region(square(0.0, 0.0, 10.0, 10.0), true, None),
            region(square(5.0, 0.0, 15.0, 10.0), false, Some(0)),
        ];
        let view = ClipView::new(&regions);
        let (far_l, near_a, near_b, far_r) =
            ([-1e7, 5.0], [3.123456789, 5.987654321], [7.000000123, 2.5], [1e7, 2.5]);
        let path = [vec![far_l, near_a, near_b, far_r]];
        let y_at_0 = 5.0 + 0.987654321 * 1e7 / (1e7 + 3.123456789);
        let Visible::Pieces(inside) = view.lines(Some(0), &path) else { panic!() };
        assert_eq!(inside.len(), 1, "{inside:?}");
        assert_piece(&inside[0], &[[0.0, y_at_0], near_a, near_b, [10.0, 2.5]], &[false, true, true, false]);
        let Visible::Pieces(mut outside) = view.lines(Some(1), &path) else { panic!() };
        outside.sort_by(|a, b| a[0][0].total_cmp(&b[0][0]));
        assert_eq!(outside.len(), 2, "{outside:?}");
        assert_piece(&outside[0], &[far_l, [0.0, y_at_0]], &[true, false]);
        assert_piece(&outside[1], &[[10.0, 2.5], far_r], &[false, true]);
        // Through a nested chain the vertex inside both windows is still the drawn one.
        let Visible::Pieces(nested) = view.lines(Some(2), &path) else { panic!() };
        assert_eq!(nested.len(), 1, "{nested:?}");
        let mid_y = near_a[1] + (5.0 - near_a[0]) * (near_b[1] - near_a[1]) / (near_b[0] - near_a[0]);
        assert_piece(&nested[0], &[[5.0, mid_y], near_b, [10.0, 2.5]], &[false, true, false]);
    }

    #[test]
    fn a_cut_closed_outline_stays_joined_across_its_seam() {
        let regions = [
            region(square(0.0, 0.0, 10.0, 10.0), false, None),
            region(square(0.0, 0.0, 10.0, 10.0), true, None),
        ];
        let view = ClipView::new(&regions);
        // The ring starts at (5, 2), inside the window: its visible part is one run through it.
        let across = square(5.0, 2.0, 15.0, 8.0);
        let Visible::Pieces(Shape::Paths(inside)) = view.outline(Some(0), &across) else { panic!() };
        assert_eq!(inside.len(), 1, "{inside:?}");
        assert_piece(&inside[0], &[[10.0, 8.0], [5.0, 8.0], [5.0, 2.0], [10.0, 2.0]], &[false, true, true, false]);
        let Visible::Pieces(Shape::Paths(outside)) = view.outline(Some(1), &across) else { panic!() };
        assert_eq!(outside.len(), 1, "{outside:?}");
        assert_piece(&outside[0], &[[10.0, 2.0], [15.0, 2.0], [15.0, 8.0], [10.0, 8.0]], &[false, true, true, false]);
        // An open path whose ends do not meet is never joined.
        let open = [vec![[5.0, 2.0], [15.0, 2.0], [15.0, 8.0], [5.0, 8.0]]];
        let Visible::Pieces(parts) = view.lines(Some(0), &open) else { panic!() };
        assert_eq!(parts.len(), 2, "{parts:?}");
    }

    #[test]
    fn rectangular_regions_cover_what_lies_within_their_bounds() {
        let area = |polygon: Vec<[f64; 2]>| area_of(&region(polygon, false, None)).expect("an area");
        assert!(area(square(0.0, 0.0, 10.0, 10.0)).rect.is_some());
        let mut clockwise = square(0.0, 0.0, 10.0, 10.0);
        clockwise.reverse();
        assert!(area(clockwise).rect.is_some());
        assert!(area(vec![[0.0, 0.0], [10.0, 0.0], [10.0, 10.0]]).rect.is_none());
        assert!(area(vec![[5.0, 0.0], [10.0, 5.0], [5.0, 10.0], [0.0, 5.0]]).rect.is_none());
        let u = vec![[0.0, 0.0], [10.0, 0.0], [10.0, 10.0], [6.0, 10.0], [6.0, 5.0], [4.0, 5.0], [4.0, 10.0], [0.0, 10.0]];
        assert!(area(u).rect.is_none());
        // Boundary inclusive, as the exact relation: a line along the edge is kept, and hidden
        // behind the inverted region.
        let regions = [
            region(square(0.0, 0.0, 10.0, 10.0), false, None),
            region(square(0.0, 0.0, 10.0, 10.0), true, None),
        ];
        let view = ClipView::new(&regions);
        let edge = [vec![[0.0, 0.0], [10.0, 0.0], [10.0, 10.0]]];
        assert_eq!(view.lines(Some(0), &edge), Visible::Whole);
        assert_eq!(view.lines(Some(1), &edge), Visible::Pieces(Vec::new()));
    }

    #[test]
    fn non_finite_region_vertices_are_dropped_after_the_vertex_count_check() {
        let line = [vec![[-5.0, 5.0], [15.0, 5.0]]];
        let regions = [
            // Three vertices but two finite: the raster mask hides everything, and an inverted
            // region hides nothing.
            region(vec![[0.0, 0.0], [f64::NAN, 1.0], [2.0, 2.0]], false, None),
            region(vec![[0.0, 0.0], [f64::INFINITY, 1.0], [2.0, 2.0]], true, None),
            // A non-finite vertex among a square's corners: the square clips.
            region(vec![[0.0, 0.0], [10.0, 0.0], [f64::NAN, 5.0], [10.0, 10.0], [0.0, 10.0]], false, None),
        ];
        let view = ClipView::new(&regions);
        assert!(!view.shows_point(Some(0), [0.0, 0.0]));
        assert_eq!(view.lines(Some(0), &line), Visible::Pieces(Vec::new()));
        assert!(view.shows_point(Some(1), [1.0, 1.0]));
        assert_eq!(view.lines(Some(1), &line), Visible::Whole);
        assert!(view.shows_point(Some(2), [5.0, 5.0]));
        assert!(!view.shows_point(Some(2), [12.0, 5.0]));
        let Visible::Pieces(pieces) = view.lines(Some(2), &line) else { panic!() };
        assert_eq!(pieces.len(), 1, "{pieces:?}");
        assert_piece(&pieces[0], &[[0.0, 5.0], [10.0, 5.0]], &[false, false]);
    }

    #[test]
    fn degenerate_regions_follow_the_raster_mask() {
        let regions = [
            // Fewer than three vertices: the raster mask builder skips the region.
            region(vec![[0.0, 0.0], [1.0, 1.0]], false, None),
            // Three collinear vertices enclose nothing: the raster mask hides everything.
            region(vec![[0.0, 0.0], [1.0, 1.0], [2.0, 2.0]], false, None),
            region(vec![[0.0, 0.0], [1.0, 1.0], [2.0, 2.0]], true, None),
        ];
        let view = ClipView::new(&regions);
        let line = [vec![[-5.0, 5.0], [15.0, 5.0]]];
        assert!(view.shows_point(Some(0), [100.0, 100.0]));
        assert_eq!(view.lines(Some(0), &line), Visible::Whole);
        assert!(!view.shows_point(Some(1), [0.5, 0.5]));
        assert_eq!(view.lines(Some(1), &line), Visible::Pieces(Vec::new()));
        assert_eq!(view.lines(Some(2), &line), Visible::Whole);
    }
}

