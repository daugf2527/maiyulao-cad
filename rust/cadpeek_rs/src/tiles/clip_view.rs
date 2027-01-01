//! Visible parts of `RichSceneIR` primitives for the vector `--tiles` outputs (issue #1251).
//!
//! `RichSceneIR` leaves clipping to its consumers: a primitive's `clip_id` names the innermost
//! region of a chain (the VPCLIP of a paper viewport, then any nested XCLIPs) that the raster
//! tiles paint through as masks. The GeoJSON export and the `tiles_index` label index apply the
//! same chain to vector geometry, so they never carry what the tiles do not show.
//!
//! Each region is its polygon filled with the nonzero rule, as the raster mask fills it, and an
//! inverted region keeps what lies outside. The boundary shows through both: a region keeps its
//! closed area, an inverted one hides only its interior, so a point, a line or a line's part lying
//! on the boundary is kept either way, whichever path (the rectangle fast path, the exact DE-9IM
//! relation or the per-piece cut) decides it. Lines are split where each segment meets the
//! region's boundary (`geo`'s `line_intersection`) and each part is kept by that same point test
//! at its midpoint, so a visible piece keeps the drawn vertices bit for bit and only gains the
//! crossing points. Areas are cut with `geo`'s boolean operations (`i_overlay`), whose output is
//! snapped to a grid over the operands' bounds; every vertex of the result is then put back on
//! the exact drawn vertex, region vertex or edge crossing it stands for (see `Exact`), so a fill
//! keeps its drawn vertices bit for bit as lines do. Degenerate regions follow the raster mask
//! builder: one with fewer than three vertices does not clip, and one whose finite vertices
//! enclose no area hides everything (an inverted one hides nothing).
//!
//! What is cut follows what the tiles paint: a closed polyline or a circle is a stroked outline,
//! so it is cut as the closed path it draws, and only a fill (`FilledContours`) is cut as an area.
//! Cutting an outline as an area would export the region's own edges as if they were drawn.

use std::cell::OnceCell;
use std::collections::HashMap;

use geo::algorithm::bool_ops::{FillRule, OpType};
use geo::coordinate_position::CoordPos;
use geo::dimensions::Dimensions;
use geo::line_intersection::{line_intersection, LineIntersection};
use geo::{
    BooleanOps, BoundingRect, Contains, Coord, Intersects, Line, LineString, MultiLineString,
    MultiPolygon, Point, Polygon, Rect, Relate,
};
use geo::relate::IntersectionMatrix;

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
    /// The region's finite vertices as drawn, before the nonzero union snapped them.
    drawn: Vec<Coord<f64>>,
}

impl Area {
    fn new(shape: MultiPolygon<f64>, drawn: Vec<Coord<f64>>) -> Self {
        let bbox = shape.bounding_rect();
        let rect = bbox.filter(|b| is_rect(&shape, b));
        let edges = shape
            .iter()
            .flat_map(|poly| std::iter::once(poly.exterior()).chain(poly.interiors()))
            .flat_map(|ring| ring.lines())
            .collect();
        Self { shape, bbox, rect, edges, drawn }
    }

    /// Whether a point shows through this region. The boundary shows either way: a region keeps
    /// its closed area and an inverted one hides only its interior.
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

/// What kind of geometry a region is relating, which decides what its boundary counts as.
#[derive(Clone, Copy, PartialEq)]
enum Kind {
    /// A stroke: a part lying on the boundary shows, as `Area::shows` and `cut_paths` keep it.
    Line,
    /// A fill: only where interiors overlap is there anything to paint.
    Fill,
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
            let bbox = bounds(current.iter().flatten());
            let relation = relate(area, inverted, Kind::Line, bbox, || area.shape.relate(&multi()));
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
        let mut source: Option<MultiPolygon<f64>> = None;
        let mut cut: Option<MultiPolygon<f64>> = None;
        let mut cut_by: Vec<&Area> = Vec::new();
        for (area, inverted) in self.chain(clip_id) {
            let drawn = source.get_or_insert_with(|| {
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
            let g = cut.as_ref().unwrap_or(&*drawn);
            match relate(area, inverted, Kind::Fill, g.bounding_rect(), || area.shape.relate(g)) {
                Relation::Keeps => {}
                Relation::Drops => return Visible::Pieces(Vec::new()),
                Relation::Crosses => {
                    let next = if inverted {
                        g.difference(&area.shape)
                    } else {
                        g.intersection(&area.shape)
                    };
                    cut = Some(next);
                    cut_by.push(area);
                }
            }
        }
        match (cut, source) {
            (Some(cut), Some(drawn)) => Visible::Pieces(exact_rings(&cut, &drawn, &cut_by)),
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
        return Some(Area::new(MultiPolygon::new(Vec::new()), Vec::new()));
    }
    let drawn = ring.iter().map(|p| Coord { x: p[0], y: p[1] }).collect();
    let raw = MultiPolygon::new(vec![Polygon::new(LineString::from(ring), Vec::new())]);
    let shape = raw.boolean_op_with_fill_rule(
        &MultiPolygon::new(Vec::new()),
        OpType::Union,
        FillRule::NonZero,
    );
    Some(Area::new(shape, drawn))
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
            let t_of = |p: Coord<f64>| {
                if p == a {
                    0.0
                } else if p == b {
                    1.0
                } else {
                    at(p).clamp(0.0, 1.0)
                }
            };
            let mut stops: Vec<(f64, Coord<f64>)> = Vec::new();
            let mut collinear_spans: Vec<(f64, f64)> = Vec::new();
            if len2 > 0.0 {
                let seg_bbox = seg.bounding_rect();
                for edge in area.edges.iter().filter(|e| e.bounding_rect().intersects(&seg_bbox)) {
                    match line_intersection(seg, *edge) {
                        Some(LineIntersection::SinglePoint { intersection, .. }) => {
                            stops.push((t_of(intersection), intersection));
                        }
                        Some(LineIntersection::Collinear { intersection }) => {
                            let (t0, t1) = (t_of(intersection.start), t_of(intersection.end));
                            stops.push((t0, intersection.start));
                            stops.push((t1, intersection.end));
                            collinear_spans.push((t0.min(t1), t0.max(t1)));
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
                let ((t0, p), (t1, q)) = (pair[0], pair[1]);
                // Keep collinear boundary overlaps explicitly rather than testing a rounded
                // midpoint that can drift off a slanted edge by ~1 ULP.
                let on_boundary = collinear_spans.iter().any(|&(s0, s1)| s0 <= t0 && t1 <= s1);
                if !on_boundary
                    && !area.shows(inverted, Coord { x: (p.x + q.x) / 2.0, y: (p.y + q.y) / 2.0 })
                {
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

/// How one region treats a geometry with bounds `geom_bbox`, given the lazily computed DE-9IM
/// matrix of the region against it (`region.relate(geom)`), which is only needed when the
/// bounding boxes overlap and no rectangle decides it first.
///
/// A region keeps a stroke it covers, boundary inclusive, and drops one it does not meet at all.
/// An inverted region shows its boundary as well (`Area::shows`), so it drops a stroke only when
/// all of it lies in the interior and keeps it whole when none of it does: a line drawn along the
/// boundary, as XCLIP edges snapped to existing lines often are, is kept whether it stays on the
/// edge or runs on outside it. A fill has nothing to paint on a boundary, so only the overlap of
/// interiors counts: covered is within, interiors apart is outside.
fn relate(
    area: &Area,
    inverted: bool,
    kind: Kind,
    geom_bbox: Option<Rect<f64>>,
    matrix: impl FnOnce() -> IntersectionMatrix,
) -> Relation {
    let (outside, within) = if inverted {
        (Relation::Keeps, Relation::Drops)
    } else {
        (Relation::Drops, Relation::Keeps)
    };
    // Only a stroke behind an inverted region needs to lie strictly inside to be within.
    let interior = inverted && kind == Kind::Line;
    let Some(geom_bbox) = geom_bbox else {
        return Relation::Drops;
    };
    match area.bbox {
        Some(bbox) if bbox.intersects(&geom_bbox) => {}
        _ => return outside,
    }
    if let Some(rect) = area.rect {
        let (lo, hi, glo, ghi) = (rect.min(), rect.max(), geom_bbox.min(), geom_bbox.max());
        let before = |a: f64, b: f64| if interior { a < b } else { a <= b };
        if before(lo.x, glo.x) && before(lo.y, glo.y) && before(ghi.x, hi.x) && before(ghi.y, hi.y) {
            return within;
        }
    }
    let m = matrix();
    let none = |region: CoordPos, geom: CoordPos| m.get(region, geom) == Dimensions::Empty;
    let (is_within, is_outside) = match kind {
        Kind::Line if interior => (
            [CoordPos::OnBoundary, CoordPos::Outside]
                .iter()
                .all(|&r| none(r, CoordPos::Inside) && none(r, CoordPos::OnBoundary)),
            none(CoordPos::Inside, CoordPos::Inside) && none(CoordPos::Inside, CoordPos::OnBoundary),
        ),
        Kind::Line => (m.is_covers(), !m.is_intersects()),
        Kind::Fill => (m.is_covers(), none(CoordPos::Inside, CoordPos::Inside)),
    };
    if is_within {
        within
    } else if is_outside {
        outside
    } else {
        Relation::Crosses
    }
}

/// The rings of a boolean op's result with exact coordinates, dropping repeated vertices and any
/// ring left too short. `drawn` is the fill as drawn and `cut_by` the regions that cut it.
fn exact_rings(cut: &MultiPolygon<f64>, drawn: &MultiPolygon<f64>, cut_by: &[&Area]) -> Vec<Vec<Vec<[f64; 2]>>> {
    let exact = Exact::new(drawn, cut_by);
    let ring = |ls: &LineString<f64>| {
        let mut out: Vec<[f64; 2]> = Vec::with_capacity(ls.0.len());
        for &c in &ls.0 {
            let c = exact.as_ref().map_or(c, |e| e.restore(c));
            if out.last() != Some(&[c.x, c.y]) {
                out.push([c.x, c.y]);
            }
        }
        out
    };
    cut.iter()
        .filter_map(|poly| {
            let outer = ring(poly.exterior());
            if outer.len() < 4 {
                return None;
            }
            let mut rings = vec![outer];
            rings.extend(poly.interiors().iter().map(|r| ring(r)).filter(|r| r.len() >= 4));
            Some(rings)
        })
        .collect()
}

/// Exact coordinates for the output of `geo`'s boolean ops. `i_overlay` maps its operands onto an
/// integer grid centred on their bounds, with a step of at most 2^-29 of the larger half-extent,
/// and returns every vertex rounded to it: about 1e-9 of the extent, which reaches the 1e-4
/// output precision from extents of about 1e5 (a site plan in mm). Every vertex it returns is a
/// vertex of an operand or a crossing of two operand edges, so each is put back on the nearest
/// such exact point within a tolerance well above that grid: the drawn vertex or region vertex,
/// bit for bit, or the crossing recomputed by `line_intersection`. A vertex with no candidate
/// within reach is left as returned.
struct Exact<'a> {
    tol: f64,
    origin: Coord<f64>,
    /// Drawn and region vertices, bucketed into cells `tol` wide.
    cells: HashMap<(i64, i64), Vec<Coord<f64>>>,
    /// The fill's own edges.
    fill_edges: Vec<Line<f64>>,
    /// The cutting regions' edges, where every crossing lies.
    region_edges: Vec<&'a Line<f64>>,
}

impl<'a> Exact<'a> {
    fn new(drawn: &MultiPolygon<f64>, cut_by: &[&'a Area]) -> Option<Self> {
        let finite = |c: &Coord<f64>| c.x.is_finite() && c.y.is_finite();
        let rings = || drawn.iter().flat_map(|p| std::iter::once(p.exterior()).chain(p.interiors()));
        let vertices: Vec<Coord<f64>> = rings()
            .flat_map(|r| r.0.iter().copied())
            .chain(cut_by.iter().flat_map(|a| a.drawn.iter().copied().chain(a.edges.iter().map(|e| e.start))))
            .filter(finite)
            .collect();
        let bbox = bounds(vertices.iter().map(|c| [c.x, c.y]).collect::<Vec<_>>().iter())?;
        let (lo, hi) = (bbox.min(), bbox.max());
        // Bound restoration strictly by `i_overlay`'s local-extent grid (~2^-29 of extent),
        // never by absolute coordinate magnitude (which explodes beyond ULP spacing at 1e15).
        let tol = (hi.x - lo.x).max(hi.y - lo.y) * 1e-8;
        if !(tol > 0.0 && tol.is_finite()) {
            return None;
        }
        let mut exact = Self {
            tol,
            origin: lo,
            cells: HashMap::new(),
            fill_edges: rings().flat_map(|r| r.lines()).filter(|l| finite(&l.start) && finite(&l.end)).collect(),
            region_edges: cut_by.iter().flat_map(|&a| a.edges.iter()).collect(),
        };
        for v in vertices {
            let key = exact.cell(v);
            exact.cells.entry(key).or_default().push(v);
        }
        Some(exact)
    }

    fn cell(&self, c: Coord<f64>) -> (i64, i64) {
        let at = |v: f64, o: f64| ((v - o) / self.tol).floor() as i64;
        (at(c.x, self.origin.x), at(c.y, self.origin.y))
    }

    /// The exact point `v` was rounded from, or `v` when none is uniquely within reach.
    fn restore(&self, v: Coord<f64>) -> Coord<f64> {
        let mut best: Option<(f64, Coord<f64>)> = None;
        let mut ambiguous = false;
        let mut offer = |p: Coord<f64>| {
            let d = (p.x - v.x).hypot(p.y - v.y);
            if d > self.tol {
                return;
            }
            match best {
                Some((_, bp)) if p == bp => {}
                Some(_) => ambiguous = true,
                None => best = Some((d, p)),
            }
        };
        let (i, j) = self.cell(v);
        for (di, dj) in (-1..=1).flat_map(|di| (-1..=1).map(move |dj| (di, dj))) {
            for &p in self.cells.get(&(i + di, j + dj)).into_iter().flatten() {
                offer(p);
            }
        }
        let tol = self.tol;
        let near = |l: &Line<f64>| {
            let r = l.bounding_rect();
            r.min().x - tol <= v.x && v.x <= r.max().x + tol && r.min().y - tol <= v.y && v.y <= r.max().y + tol
        };
        // A crossing lies on a region edge; only then are the fill's edges worth a look.
        let regions: Vec<Line<f64>> = self.region_edges.iter().filter(|&&l| near(l)).map(|&l| *l).collect();
        if !regions.is_empty() {
            let others: Vec<Line<f64>> =
                self.fill_edges.iter().filter(|&l| near(l)).copied().chain(regions.iter().copied()).collect();
            for r in &regions {
                for o in others.iter().filter(|o| *o != r) {
                    if let Some(LineIntersection::SinglePoint { intersection, .. }) = line_intersection(*r, *o) {
                        offer(intersection);
                    }
                }
            }
        }
        best.filter(|_| !ambiguous).map_or(v, |(_, p)| p)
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
        // A line along the edge is kept by both the region and the inverted one; see
        // `the_boundary_shows_through_inverted_regions_on_every_path`.
        let regions = [
            region(square(0.0, 0.0, 10.0, 10.0), false, None),
            region(square(0.0, 0.0, 10.0, 10.0), true, None),
        ];
        let view = ClipView::new(&regions);
        let edge = [vec![[0.0, 0.0], [10.0, 0.0], [10.0, 10.0]]];
        assert_eq!(view.lines(Some(0), &edge), Visible::Whole);
        assert_eq!(view.lines(Some(1), &edge), Visible::Whole);
    }

    #[test]
    fn the_boundary_shows_through_inverted_regions_on_every_path() {
        // The 0..10 square (rectangle fast path) and a trapezoid sharing its bottom and right
        // edges (exact DE-9IM path), each plain and inverted.
        let trapezoid = vec![[0.0, 0.0], [10.0, 0.0], [10.0, 10.0], [0.0, 12.0]];
        let regions = [
            region(square(0.0, 0.0, 10.0, 10.0), false, None),
            region(square(0.0, 0.0, 10.0, 10.0), true, None),
            region(trapezoid.clone(), false, None),
            region(trapezoid, true, None),
        ];
        let view = ClipView::new(&regions);
        assert!(area_of(&regions[2]).is_some_and(|a| a.rect.is_none()));
        let hidden = Visible::Pieces(Vec::new());
        let edge = vec![[0.0, 0.0], [10.0, 0.0]];
        for (plain, inverted) in [(Some(0), Some(1)), (Some(2), Some(3))] {
            let ctx = format!("{plain:?}/{inverted:?}");
            // An anchor on the edge shows through both.
            for p in [[0.0, 0.0], [5.0, 0.0], [10.0, 7.0]] {
                assert!(view.shows_point(plain, p) && view.shows_point(inverted, p), "{ctx} {p:?}");
            }
            // Wholly on the edge: kept by both, whether one segment or two.
            for path in [vec![[0.0, 0.0], [10.0, 0.0]], vec![[0.0, 0.0], [10.0, 0.0], [10.0, 10.0]]] {
                assert_eq!(view.lines(plain, &[path.clone()]), Visible::Whole, "{ctx} {path:?}");
                assert_eq!(view.lines(inverted, &[path.clone()]), Visible::Whole, "{ctx} {path:?}");
            }
            // On the edge and running on outside: whole behind the inverted region, and the
            // region keeps exactly the part on its edge.
            let on_and_out = [vec![[0.0, 0.0], [10.0, 0.0], [20.0, 0.0]]];
            assert_eq!(view.lines(inverted, &on_and_out), Visible::Whole, "{ctx}");
            assert_eq!(
                view.lines(plain, &on_and_out),
                Visible::Pieces(vec![edge.clone()]),
                "{ctx}"
            );
            // On the edge and turning inside: the inverted region keeps only the edge part.
            let on_and_in = [vec![[0.0, 0.0], [10.0, 0.0], [5.0, 5.0]]];
            assert_eq!(view.lines(plain, &on_and_in), Visible::Whole, "{ctx}");
            assert_eq!(
                view.lines(inverted, &on_and_in),
                Visible::Pieces(vec![edge.clone()]),
                "{ctx}"
            );
            // Strictly inside is hidden by the inverted region, and so is a line inside that
            // only touches the edge at one end (its lone end point is no stroke).
            assert_eq!(view.lines(inverted, &[vec![[1.0, 1.0], [9.0, 9.0]]]), hidden, "{ctx}");
            assert_eq!(view.lines(inverted, &[vec![[0.0, 5.0], [5.0, 5.0]]]), hidden, "{ctx}");
            assert_eq!(view.lines(plain, &[vec![[0.0, 5.0], [5.0, 5.0]]]), Visible::Whole, "{ctx}");
        }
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
    fn fills_touching_the_edge_are_not_cut() {
        let regions = [
            region(square(0.0, 0.0, 10.0, 10.0), false, None),
            region(square(0.0, 0.0, 10.0, 10.0), true, None),
        ];
        let view = ClipView::new(&regions);
        let closed = |mut r: Vec<[f64; 2]>| {
            r.push(r[0]);
            vec![r]
        };
        // Sharing the right edge from outside: no interior overlaps, nothing to cut.
        let outside = [closed(square(10.0, 2.0, 15.0, 8.0))];
        assert_eq!(view.areas(Some(0), &outside), Visible::Pieces(Vec::new()));
        assert_eq!(view.areas(Some(1), &outside), Visible::Whole);
        // Inside and sharing the edge: covered.
        let inside = [closed(square(5.0, 2.0, 10.0, 8.0))];
        assert_eq!(view.areas(Some(0), &inside), Visible::Whole);
        assert_eq!(view.areas(Some(1), &inside), Visible::Pieces(Vec::new()));
    }

    #[test]
    fn cut_fills_keep_their_drawn_vertices_bit_for_bit_at_large_extents() {
        // A fill some 2e7 across through a 10-unit window: `i_overlay` rounds its output to a
        // grid of about 1e-2 there, far beyond the 4-decimal output.
        let regions = [
            region(square(0.0, 0.0, 10.0, 10.0), false, None),
            region(square(0.0, 0.0, 10.0, 10.0), true, None),
        ];
        let view = ClipView::new(&regions);
        let (far_l, near_b, near_d, far_r) =
            ([-9_876_543.21, -9_876_543.21], [3.123456789, 1.987654321], [7.000000123, 2.5], [9_876_543.21, -9_876_543.21]);
        let polys = [vec![vec![far_l, near_b, near_d, far_r, far_l]]];
        // Where the two slanted edges cross the window's bottom edge y = 0.
        let cross = |a: [f64; 2], b: [f64; 2]| {
            let hit = line_intersection(
                Line::new(Coord { x: a[0], y: a[1] }, Coord { x: b[0], y: b[1] }),
                Line::new(Coord { x: 0.0, y: 0.0 }, Coord { x: 10.0, y: 0.0 }),
            );
            match hit {
                Some(LineIntersection::SinglePoint { intersection: c, .. }) => [c.x, c.y],
                other => panic!("{other:?}"),
            }
        };
        let (c1, c2) = (cross(far_l, near_b), cross(near_d, far_r));
        let has = |rings: &[Vec<[f64; 2]>], p: [f64; 2]| rings[0].iter().any(|q| *q == p);
        let near = |rings: &[Vec<[f64; 2]>], p: [f64; 2]| {
            rings[0].iter().any(|q| (q[0] - p[0]).abs() < 1e-9 && (q[1] - p[1]).abs() < 1e-9)
        };
        let Visible::Pieces(inside) = view.areas(Some(0), &polys) else { panic!() };
        assert_eq!(inside.len(), 1, "{inside:?}");
        assert_eq!(inside[0][0].len(), 5, "{inside:?}");
        assert!(has(&inside[0], near_b) && has(&inside[0], near_d), "{inside:?}");
        assert!(near(&inside[0], c1) && near(&inside[0], c2), "{inside:?}");
        let Visible::Pieces(outside) = view.areas(Some(1), &polys) else { panic!() };
        assert_eq!(outside.len(), 1, "{outside:?}");
        assert!(has(&outside[0], far_l) && has(&outside[0], far_r), "{outside:?}");
        assert!(near(&outside[0], c1) && near(&outside[0], c2), "{outside:?}");
        for q in &outside[0][0] {
            assert!(*q == far_l || *q == far_r || q[1].abs() < 1e-9, "{outside:?}");
        }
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

    #[test]
    fn slanted_collinear_boundary_segment_survives_crossing_cut() {
        // Exact Codex counterexample: the midpoint of [p, q] rounds off the slanted edge by
        // ~-1.28e-12 determinant. Keeping Collinear overlaps preserves the boundary segment.
        let p = [9.497_305_032_518_906, 9.972_115_559_863_543];
        let q = [794.363_993_129_677_5, -822.926_530_778_769_1];
        let r = [900.0, 200.0];
        // Build `Area` directly from exact vertices (no `i_overlay` snap) so `area.edges`
        // literally carries `[p, q]`, reproducing Codex's exact -1.28e-12 midpoint failure.
        let tri = MultiPolygon::new(vec![Polygon::new(
            LineString::from(vec![p, q, r, p]),
            Vec::new(),
        )]);
        let area = Area::new(tri, vec![p, q, r].into_iter().map(|c| Coord { x: c[0], y: c[1] }).collect());
        // Plain clip: second leg leaves outside so `relate` returns `Crosses` and runs `cut_paths`.
        let path_plain = [vec![p, q, [q[0], q[1] - 100.0]]];
        let kept_plain = cut_paths(&area, false, &path_plain);
        assert!(
            kept_plain.iter().any(|seg| seg.windows(2).any(|w| w == [p, q] || w == [q, p])),
            "plain clip dropped slanted collinear boundary segment: {kept_plain:?}"
        );
        // Inverted clip: second leg enters the triangle interior so `relate` returns `Crosses`.
        let path_inv = [vec![p, q, [568.0, -204.0]]];
        let kept_inv = cut_paths(&area, true, &path_inv);
        assert!(
            kept_inv.iter().any(|seg| seg.windows(2).any(|w| w == [p, q] || w == [q, p])),
            "inverted clip dropped slanted collinear boundary segment: {kept_inv:?}"
        );
    }

    #[test]
    fn exact_restore_never_widens_tolerance_by_coordinate_magnitude() {
        let base = 1e15_f64;
        let mut outer = square(base, base, base + 1.0, base + 1.0);
        outer.push(outer[0]);
        let drawn = MultiPolygon::new(vec![Polygon::new(LineString::from(outer), Vec::new())]);
        let exact = Exact::new(&drawn, &[]).expect("exact");
        assert!(exact.tol <= 1e-7, "tol must stay local to extent, got {}", exact.tol);
        let distinct = Coord { x: base + 0.5, y: base + 0.5 };
        assert_eq!(exact.restore(distinct), distinct);
    }
}

