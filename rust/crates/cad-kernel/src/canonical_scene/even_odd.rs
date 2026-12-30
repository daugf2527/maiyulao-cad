//! Even-odd net area for the rings of one fill once a ring crosses itself or another (#1030,
//! #1156).
//!
//! [`super::CanonicalPolygon`] stores a shell minus its holes, which is exact only while
//! every ring is simple and the rings are nested or disjoint. When a ring crosses another
//! ring of the same fill, or crosses or touches itself (a figure eight or a bow tie), the
//! absolute signed area and the single-probe nesting cannot express the painted region, so
//! the net area is integrated here directly under the even-odd rule that both painters
//! apply to the same rings.
//!
//! The integration is a vertical slab decomposition: every vertex abscissa and every
//! proper edge crossing becomes a slab boundary, so no two edges cross strictly inside a
//! slab. Inside a slab the edges are ordered by their mid height and every second gap is
//! covered, which is exactly the parity of the crossings of a vertical line. Each slab is
//! a sum of trapezoids, so the result is exact up to `f64` rounding of the crossing
//! points; coordinates are taken relative to the fill's own minimum corner first.

use crate::geom2d::orient2d;
use rstar::primitives::{GeomWithData, Rectangle};
use rstar::{RTree, AABB};

type Edge = ([f64; 2], [f64; 2]);
type EdgeIndex = RTree<GeomWithData<Rectangle<[f64; 2]>, (usize, usize)>>;

/// A ring both painters can draw: three or more finite points.
#[inline]
pub(super) fn drawable(ring: &[[f64; 2]]) -> bool {
    ring.len() >= 3 && ring.iter().all(|p| p[0].is_finite() && p[1].is_finite())
}

fn ring_edges(ring: &[[f64; 2]]) -> impl Iterator<Item = Edge> + '_ {
    let n = ring.len();
    (0..n).map(move |i| (ring[i], ring[(i + 1) % n])).filter(|(a, b)| a != b)
}

fn edge_index(rings: &[&[[f64; 2]]]) -> EdgeIndex {
    RTree::bulk_load(
        rings
            .iter()
            .enumerate()
            .flat_map(|(r, ring)| ring_edges(ring).enumerate().map(move |(e, edge)| (r, e, edge)))
            .map(|(r, e, (a, b))| {
                let lo = [a[0].min(b[0]), a[1].min(b[1])];
                let hi = [a[0].max(b[0]), a[1].max(b[1])];
                GeomWithData::new(Rectangle::from_corners(lo, hi), (r, e))
            })
            .collect(),
    )
}

#[inline]
fn opposite(a: f64, b: f64) -> bool {
    (a > 0.0 && b < 0.0) || (a < 0.0 && b > 0.0)
}

/// Point where the two edges cross at a point interior to both, decided by exact orientation.
fn proper_crossing((a, b): Edge, (c, d): Edge) -> Option<[f64; 2]> {
    let (oa, ob) = (orient2d(c, d, a), orient2d(c, d, b));
    if !(opposite(oa, ob) && opposite(orient2d(a, b, c), orient2d(a, b, d))) {
        return None;
    }
    let t = oa / (oa - ob);
    Some([a[0] + t * (b[0] - a[0]), a[1] + t * (b[1] - a[1])])
}

/// Where a point lies against one ring.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Side {
    Inside,
    Outside,
    Boundary,
}

#[inline]
fn edge_envelope((a, b): Edge) -> AABB<[f64; 2]> {
    AABB::from_corners([a[0].min(b[0]), a[1].min(b[1])], [a[0].max(b[0]), a[1].max(b[1])])
}

/// `p` lies on the closed edge `c -> d`, decided by exact orientation.
#[inline]
fn on_edge(p: [f64; 2], (c, d): Edge) -> bool {
    p[0] >= c[0].min(d[0])
        && p[0] <= c[0].max(d[0])
        && p[1] >= c[1].min(d[1])
        && p[1] <= c[1].max(d[1])
        && orient2d(c, d, p) == 0.0
}

/// Exact side of `p` against ring `ring`: on one of its edges, or inside by the crossing
/// number of a ray towards `+x` over that ring's own edges.
fn side_of(p: [f64; 2], ring: usize, edges: &[Vec<Edge>], index: &EdgeIndex) -> Side {
    let mut inside = false;
    for node in index.locate_in_envelope_intersecting(AABB::from_corners(p, [f64::MAX, p[1]])) {
        let (r, e) = node.data;
        if r != ring {
            continue;
        }
        let (a, b) = edges[r][e];
        if on_edge(p, (a, b)) {
            return Side::Boundary;
        }
        // The edge spans the ray's height half-open; it crosses the ray right of `p` when `p`
        // is left of an upward edge or right of a downward one.
        if (a[1] > p[1]) != (b[1] > p[1]) && (b[1] > a[1]) == (orient2d(a, b, p) > 0.0) {
            inside = !inside;
        }
    }
    if inside {
        Side::Inside
    } else {
        Side::Outside
    }
}

/// Midpoints of the pieces into which the contact points `points` cut the edge `a -> b`.
/// Every point lies exactly on the edge, so ordering by one coordinate is exact.
fn piece_midpoints((a, b): Edge, points: &mut Vec<[f64; 2]>) -> impl Iterator<Item = [f64; 2]> + '_ {
    let along_x = a[0] != b[0];
    points.extend([a, b]);
    points.sort_by(|p, q| if along_x { p[0].total_cmp(&q[0]) } else { p[1].total_cmp(&q[1]) });
    points.dedup();
    points.windows(2).map(|w| [0.5 * (w[0][0] + w[1][0]), 0.5 * (w[0][1] + w[1][1])])
}

/// How the edges of one ring meet another ring at non-proper contacts.
#[derive(Default)]
struct Contacts {
    inside: bool,
    outside: bool,
    edges: usize,
}

/// True when shell minus holes cannot describe the even-odd region of the rings:
/// - two edges of one ring that are not neighbours along it meet (#1156): they cross at a
///   point interior to both, as in a bow tie, or the ring touches itself at a vertex or
///   along an edge, as in a figure eight drawn through a shared vertex. The absolute signed
///   area of such a ring nets lobes of opposite orientation against each other, while the
///   painters fill every lobe, so a single ring is checked as well;
/// - an edge crosses an edge of another ring at a point interior to both;
/// - a ring passes from the inside of another ring to its outside through contacts that are
///   not proper crossings: shared vertices, a vertex on an edge, or collinear overlaps (#1030
///   review). Each edge is cut at its contacts with the other ring and the middle of every
///   piece is located exactly, so the side changes only at a contact and none is missed;
/// - every edge of a ring lies on another ring, so both enclose the same region and cancel.
///
/// Distinct rings that only touch (a hole against its shell, cells sharing an edge) keep the
/// exact shell/hole formula. A piece midpoint rounded off a collinear overlap can at worst
/// flag a touching pair, whose even-odd area equals shell minus holes; it never hides a
/// crossing. A ring touching itself (a keyhole bridge) is flagged too: its even-odd area is
/// still exact, it only leaves the shoelace shortcut.
pub(super) fn rings_cross(rings: &[&[[f64; 2]]]) -> bool {
    let edges: Vec<Vec<Edge>> = rings.iter().map(|ring| ring_edges(ring).collect()).collect();
    let index = edge_index(rings);
    let mut touch = std::collections::BTreeMap::<usize, Vec<[f64; 2]>>::new();
    for (r, own) in edges.iter().enumerate() {
        let n = own.len();
        let mut against = std::collections::BTreeMap::<usize, Contacts>::new();
        for (e, &edge) in own.iter().enumerate() {
            let (a, b) = edge;
            touch.clear();
            for node in index.locate_in_envelope_intersecting(edge_envelope(edge)) {
                let (s, f) = node.data;
                let other = edges[s][f];
                if s == r {
                    // Neighbours along the ring always share a vertex; any other contact
                    // between two edges of one ring means it is not a simple ring.
                    if f != e && f != (e + 1) % n && e != (f + 1) % n && edges_meet(edge, other) {
                        return true;
                    }
                    continue;
                }
                if proper_crossing(edge, other).is_some() {
                    return true;
                }
                let points = touch.entry(s).or_default();
                points.extend([a, b].into_iter().filter(|&p| on_edge(p, other)));
                points.extend([other.0, other.1].into_iter().filter(|&p| p != a && p != b && on_edge(p, edge)));
            }
            for (&s, points) in &mut touch {
                if points.is_empty() {
                    continue;
                }
                let contacts = against.entry(s).or_default();
                contacts.edges += 1;
                for mid in piece_midpoints(edge, points) {
                    match side_of(mid, s, &edges, &index) {
                        Side::Inside => contacts.inside = true,
                        Side::Outside => contacts.outside = true,
                        Side::Boundary => {}
                    }
                }
                if contacts.inside && contacts.outside {
                    return true;
                }
            }
        }
        if against.values().any(|c| c.edges == own.len() && !c.inside && !c.outside) {
            return true;
        }
    }
    false
}

/// The closed edges share at least one point: they cross properly, or an end point of one
/// lies on the other (which covers shared vertices and collinear overlaps).
fn edges_meet(edge: Edge, other: Edge) -> bool {
    proper_crossing(edge, other).is_some()
        || [edge.0, edge.1].into_iter().any(|p| on_edge(p, other))
        || [other.0, other.1].into_iter().any(|p| on_edge(p, edge))
}

/// Slab boundaries: every vertex abscissa plus every proper crossing, sorted and unique.
fn slab_bounds(edges: &[Edge]) -> Vec<f64> {
    let index = RTree::bulk_load(
        edges
            .iter()
            .enumerate()
            .map(|(i, (a, b))| GeomWithData::new(Rectangle::from_corners(*a, *b), i))
            .collect::<Vec<_>>(),
    );
    let mut xs: Vec<f64> = edges.iter().flat_map(|(a, b)| [a[0], b[0]]).collect();
    for (i, &edge) in edges.iter().enumerate() {
        let (a, b) = edge;
        let envelope = AABB::from_corners([a[0], a[1].min(b[1])], [b[0], a[1].max(b[1])]);
        for node in index.locate_in_envelope_intersecting(envelope) {
            if node.data > i {
                if let Some(p) = proper_crossing(edge, edges[node.data]) {
                    xs.push(p[0]);
                }
            }
        }
    }
    xs.sort_by(f64::total_cmp);
    xs.dedup();
    xs
}

#[inline]
fn height_at((l, r): Edge, x: f64) -> f64 {
    if x <= l[0] {
        l[1]
    } else if x >= r[0] {
        r[1]
    } else {
        l[1] + (r[1] - l[1]) * ((x - l[0]) / (r[0] - l[0]))
    }
}

/// Net area painted by the even-odd rule over every drawable ring in `rings`.
pub(super) fn even_odd_area(rings: &[&[[f64; 2]]]) -> f64 {
    let rings: Vec<&[[f64; 2]]> = rings.iter().copied().filter(|ring| drawable(ring)).collect();
    let origin = rings.iter().flat_map(|ring| ring.iter()).fold([f64::INFINITY; 2], |o, p| {
        [o[0].min(p[0]), o[1].min(p[1])]
    });
    // Vertical edges add nothing to a slab; every other edge is stored left to right.
    let mut edges: Vec<Edge> = rings
        .iter()
        .flat_map(|ring| ring_edges(ring))
        .map(|(a, b)| ([a[0] - origin[0], a[1] - origin[1]], [b[0] - origin[0], b[1] - origin[1]]))
        .filter(|(a, b)| a[0] != b[0])
        .map(|(a, b)| if a[0] < b[0] { (a, b) } else { (b, a) })
        .collect();
    edges.sort_by(|p, q| p.0[0].total_cmp(&q.0[0]));
    let xs = slab_bounds(&edges);
    let mut active: Vec<Edge> = Vec::new();
    let mut next = 0;
    let mut spans: Vec<(f64, f64)> = Vec::new();
    let mut area = 0.0;
    for slab in xs.windows(2) {
        let (x0, x1) = (slab[0], slab[1]);
        while next < edges.len() && edges[next].0[0] <= x0 {
            active.push(edges[next]);
            next += 1;
        }
        active.retain(|(_, r)| r[0] > x0);
        spans.clear();
        spans.extend(active.iter().map(|&edge| (height_at(edge, x0), height_at(edge, x1))));
        spans.sort_by(|p, q| (p.0 + p.1).total_cmp(&(q.0 + q.1)));
        let covered: f64 = spans
            .iter()
            .step_by(2)
            .zip(spans.iter().skip(1).step_by(2))
            .map(|(lo, hi)| (hi.0 - lo.0) + (hi.1 - lo.1))
            .sum();
        area += 0.5 * covered * (x1 - x0);
    }
    area
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x0: f64, y0: f64, x1: f64, y1: f64) -> Vec<[f64; 2]> {
        vec![[x0, y0], [x1, y0], [x1, y1], [x0, y1]]
    }

    fn area_of(rings: &[Vec<[f64; 2]>]) -> f64 {
        even_odd_area(&rings.iter().map(Vec::as_slice).collect::<Vec<_>>())
    }

    fn cross(rings: &[Vec<[f64; 2]>]) -> bool {
        rings_cross(&rings.iter().map(Vec::as_slice).collect::<Vec<_>>())
    }

    #[test]
    fn integrates_nested_disjoint_and_overlapping_rings_by_parity() {
        assert_eq!(area_of(&[rect(0., 0., 10., 10.), rect(2., 2., 8., 8.)]), 64.);
        assert_eq!(area_of(&[rect(0., 0., 1., 1.), rect(5., 5., 7., 6.)]), 3.);
        // Two overlapping squares: the shared 1 x 1 corner is covered twice and drops out.
        assert_eq!(area_of(&[rect(0., 0., 2., 2.), rect(1., 1., 3., 3.)]), 6.);
        // Identical rings cancel under even-odd.
        assert_eq!(area_of(&[rect(0., 0., 4., 4.), rect(0., 0., 4., 4.)]), 0.);
        // A slanted crossing: the triangle keeps 8 - 7, the square's corner beyond it keeps 2.
        let triangle = vec![[0., 0.], [4., 0.], [0., 4.]];
        assert!(cross(&[rect(0., 0., 3., 3.), triangle.clone()]));
        assert_eq!(area_of(&[rect(0., 0., 3., 3.), triangle]), 3.);
    }

    #[test]
    fn crossing_detection_ignores_touching_and_nested_rings() {
        let shell = rect(0., 0., 10., 10.);
        assert!(!cross(&[shell.clone(), rect(2., 2., 8., 8.)]));
        // A hole sharing a corner or lying against an edge of its shell only touches it.
        assert!(!cross(&[shell.clone(), rect(0., 0., 5., 5.)]));
        assert!(!cross(&[shell.clone(), vec![[5., 0.], [7., 3.], [3., 3.]]]));
        assert!(!cross(std::slice::from_ref(&shell)));
        assert!(cross(&[shell.clone(), rect(5., 5., 15., 15.)]));
        // A vertex that passes through the inside of an edge is a crossing too.
        assert!(cross(&[shell, vec![[5., -2.], [6., 0.], [5., 2.], [4., 0.]]]));
    }

    #[test]
    fn contacts_that_are_not_proper_crossings_still_cross() {
        let square = rect(0., 0., 10., 10.);
        // The triangle shares the square's corner and runs along its bottom edge past the far
        // corner: no edge crosses another at an interior point, yet half of it is outside.
        let sliver = vec![[0., 0.], [10., 10.], [12., 0.]];
        assert!(cross(&[square.clone(), sliver.clone()]));
        assert!(cross(&[sliver.clone(), square.clone()]));
        assert_eq!(area_of(&[square.clone(), sliver]), 60.);
        // A wedge that enters and leaves the square only through two shared vertices.
        let small = rect(0., 0., 4., 4.);
        let wedge = vec![[0., 0.], [4., 4.], [5., -1.]];
        assert!(cross(&[small.clone(), wedge.clone()]));
        assert!(cross(&[wedge.clone(), small.clone()]));
        assert_eq!(area_of(&[small, wedge]), 12.);
        // Coincident rings, in either direction, enclose one region and cancel.
        let reversed: Vec<_> = square.iter().rev().copied().collect();
        assert!(cross(&[square.clone(), square.clone()]));
        assert!(cross(&[square.clone(), reversed.clone()]));
        assert_eq!(area_of(&[square, reversed]), 0.);
    }

    #[test]
    fn rings_sharing_edges_without_crossing_do_not_cross() {
        let shell = rect(0., 0., 10., 10.);
        // Two cells sharing an edge, one of them lying against the shell.
        assert!(!cross(&[shell.clone(), rect(0., 2., 3., 5.), rect(3., 2., 6., 5.)]));
        // A hole along the shell's edge and an island in it touching both.
        assert!(!cross(&[shell.clone(), rect(2., 0., 8., 6.), rect(4., 0., 6., 2.)]));
        // A ring on part of another's boundary but inside it is a touching hole, not a copy.
        assert!(!cross(&[shell, rect(0., 0., 10., 5.)]));
    }

    #[test]
    fn a_single_ring_crossing_itself_crosses_and_fills_every_lobe() {
        // #1156: the bow tie nets its two lobes to a signed area of 0, the asymmetric figure
        // eight to 48 - 16 = 32, while even-odd paints 25 + 25 and 16 + 48.
        let bow_tie = vec![[0., 0.], [10., 10.], [10., 0.], [0., 10.]];
        let figure_eight = vec![[0., 0.], [16., 16.], [8., 0.], [0., 8.]];
        // The same bow tie drawn through an explicit vertex at its waist: no proper crossing,
        // only two passes through one shared vertex.
        let waist = vec![[0., 0.], [5., 5.], [10., 10.], [10., 0.], [5., 5.], [0., 10.]];
        for (ring, parity) in [(bow_tie, 50.), (figure_eight, 64.), (waist, 50.)] {
            assert!(cross(std::slice::from_ref(&ring)), "{ring:?}");
            let reversed: Vec<_> = ring.iter().rev().copied().collect();
            assert!(cross(std::slice::from_ref(&reversed)), "{ring:?}");
            assert_eq!(area_of(std::slice::from_ref(&ring)), parity, "{ring:?}");
            assert_eq!(area_of(&[reversed]), parity, "{ring:?}");
            // A disjoint simple ring beside it does not hide the self crossing.
            let rings = [rect(20., 0., 22., 2.), ring];
            assert!(cross(&rings));
            assert_eq!(area_of(&rings), parity + 4.);
        }
    }

    #[test]
    fn simple_rings_alone_or_touching_at_a_vertex_do_not_cross() {
        let l_shape = vec![[0., 0.], [10., 0.], [10., 6.], [4., 6.], [4., 10.], [0., 10.]];
        let closed = vec![[0., 0.], [10., 0.], [10., 10.], [0., 10.], [0., 0.]];
        let repeated = vec![[0., 0.], [10., 0.], [10., 0.], [10., 10.], [0., 10.]];
        let collinear = vec![[0., 0.], [5., 0.], [10., 0.], [10., 10.], [0., 10.]];
        let triangle = vec![[0., 0.], [4., 0.], [0., 4.]];
        for ring in [rect(0., 0., 10., 10.), l_shape, closed, repeated, collinear, triangle] {
            assert!(!cross(std::slice::from_ref(&ring)), "{ring:?}");
            let reversed: Vec<_> = ring.iter().rev().copied().collect();
            assert!(!cross(&[reversed]), "{ring:?}");
        }
        // A ring touching itself without enclosing a lobe twice leaves the shoelace shortcut,
        // yet its even-odd area is the same: a spike folding back along an edge, and a
        // keyhole whose bridge runs to a hole and back (100 - 36).
        let spike = vec![[0., 0.], [10., 0.], [12., 0.], [10., 0.], [10., 10.], [0., 10.]];
        assert!(cross(std::slice::from_ref(&spike)));
        assert_eq!(area_of(&[spike]), 100.);
        let keyhole = vec![
            [0., 0.], [10., 0.], [10., 10.], [0., 10.], [0., 5.], [2., 5.],
            [2., 8.], [8., 8.], [8., 2.], [2., 2.], [2., 5.], [0., 5.],
        ];
        assert!(cross(std::slice::from_ref(&keyhole)));
        assert_eq!(area_of(&[keyhole]), 64.);
        // A square with a hole and two squares meeting only at a corner keep shell minus holes.
        assert!(!cross(&[rect(0., 0., 10., 10.), rect(2., 2., 8., 8.)]));
        assert!(!cross(&[rect(0., 0., 5., 5.), rect(5., 5., 10., 10.)]));
        assert_eq!(area_of(&[rect(0., 0., 5., 5.), rect(5., 5., 10., 10.)]), 50.);
    }

    #[test]
    fn large_coordinates_are_integrated_in_a_local_frame() {
        let o = 1.0e9;
        let rings = [rect(o, o, o + 2., o + 2.), rect(o + 1., o + 1., o + 3., o + 3.)];
        assert!(cross(&rings));
        assert_eq!(area_of(&rings), 6.);
        assert_eq!(area_of(&[]), 0.);
        assert_eq!(area_of(&[vec![[0., 0.], [f64::NAN, 1.], [1., 1.]]]), 0.);
    }
}
