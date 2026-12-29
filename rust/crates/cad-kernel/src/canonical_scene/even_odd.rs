//! Even-odd net area for the rings of one fill once two of them cross (#1030).
//!
//! [`super::CanonicalPolygon`] stores a shell minus its holes, which is exact only while
//! the rings are nested or disjoint. When a ring crosses another ring of the same fill the
//! single-probe nesting cannot express the painted region, so the net area is integrated
//! here directly under the even-odd rule that both painters apply to the same rings.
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

/// Vertex `v` (with ring neighbours `prev` and `next`) lies inside edge `c -> d` and the
/// ring passes from one side of that edge to the other there.
fn vertex_crosses_edge(prev: [f64; 2], v: [f64; 2], next: [f64; 2], (c, d): Edge) -> bool {
    let inside_edge = v != c
        && v != d
        && v[0] >= c[0].min(d[0])
        && v[0] <= c[0].max(d[0])
        && v[1] >= c[1].min(d[1])
        && v[1] <= c[1].max(d[1]);
    inside_edge && orient2d(c, d, v) == 0.0 && opposite(orient2d(c, d, prev), orient2d(c, d, next))
}

/// True when an edge of one ring crosses an edge of another ring, either at a point
/// interior to both edges or where a vertex passes through the inside of an edge.
/// Rings that only touch (a hole sharing a vertex with its shell) keep the exact
/// shell/hole formula, so valid polygons never take the integration path.
pub(super) fn rings_cross(rings: &[&[[f64; 2]]]) -> bool {
    if rings.len() < 2 {
        return false;
    }
    let edges: Vec<Vec<Edge>> = rings.iter().map(|ring| ring_edges(ring).collect()).collect();
    let index = edge_index(rings);
    for (r, ring_edges) in edges.iter().enumerate() {
        let count = ring_edges.len();
        for (e, &edge) in ring_edges.iter().enumerate() {
            let (a, b) = edge;
            let envelope = AABB::from_corners([a[0].min(b[0]), a[1].min(b[1])], [a[0].max(b[0]), a[1].max(b[1])]);
            let prev = ring_edges[(e + count - 1) % count].0;
            for node in index.locate_in_envelope_intersecting(envelope) {
                let (other_ring, other_edge) = node.data;
                if other_ring == r {
                    continue;
                }
                let other = edges[other_ring][other_edge];
                if (other_ring > r && proper_crossing(edge, other).is_some())
                    || vertex_crosses_edge(prev, a, b, other)
                {
                    return true;
                }
            }
        }
    }
    false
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
    fn large_coordinates_are_integrated_in_a_local_frame() {
        let o = 1.0e9;
        let rings = [rect(o, o, o + 2., o + 2.), rect(o + 1., o + 1., o + 3., o + 3.)];
        assert!(cross(&rings));
        assert_eq!(area_of(&rings), 6.);
        assert_eq!(area_of(&[]), 0.);
        assert_eq!(area_of(&[vec![[0., 0.], [f64::NAN, 1.], [1., 1.]]]), 0.);
    }
}
