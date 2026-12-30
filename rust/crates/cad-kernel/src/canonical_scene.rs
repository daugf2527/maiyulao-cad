//! Canonical `CanonicalScene` projection/contract IR (`cad-kernel`).
//!
//! Defines the domain-agnostic leaf-entity projection contract combining compact 8-byte
//! visual style/clip indices (`style_id: u32, clip_id: u16, flags: u16`), deterministic
//! draw-order sequence, and R*-Tree spatial indexing. Production CLI/MCP verbs run
//! directly on `NormalizedScene` / `RichSceneIR` and project into `CanonicalScene` for
//! cross-crate contract verification and downstream consumers (#5.25).

use rstar::primitives::{GeomWithData, Rectangle};
use rstar::{RTree, AABB};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

mod even_odd;

pub type EntityIndex = Arc<RTree<GeomWithData<Rectangle<[f64; 2]>, usize>>>;

/// Deduplicated visual style entry (ACI/TrueColor RGB, physical lineweight mm, linetype).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CanonicalVisualStyle {
    pub layer_name: String,
    pub aci: Option<u8>,
    pub rgb: [u8; 3],
    pub lineweight_mm: Option<f64>,
    pub linetype_name: String,
    pub world_lt_scale: f64,
}

/// Active viewport or `XCLIP` polygon clipping region.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CanonicalClipRegion {
    pub polygon: Vec<[f64; 2]>,
    pub inverted: bool,
    /// Zero-based parent in clip_regions, as in the display scene.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_clip: Option<u32>,
}

/// One resolved polygon shell and its holes in shared Scene-IR coordinates.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CanonicalPolygon {
    pub exterior: Vec<[f64; 2]>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub holes: Vec<Vec<[f64; 2]>>,
}

/// Geometry carried by a canonical entity so measurement, rendering evidence, and writeback
/// can consume the same resolved rings instead of rebuilding a lossy outline.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum CanonicalGeometry {
    Polyline { points: Vec<[f64; 2]>, closed: bool },
    Segments { segments: Vec<([f64; 2], [f64; 2])> },
    Polygons { polygons: Vec<CanonicalPolygon> },
    Circle { center: [f64; 2], radius: f64 },
}

impl CanonicalGeometry {
    /// Construct canonical polygon geometry while preserving component and hole grouping.
    #[inline]
    pub fn polygons(polygons: Vec<CanonicalPolygon>) -> Option<Self> {
        (!polygons.is_empty()).then_some(Self::Polygons { polygons })
    }

    /// Borrow polygon components when this geometry represents an areal shape.
    #[inline]
    pub fn polygon_components(&self) -> Option<&[CanonicalPolygon]> {
        match self {
            Self::Polygons { polygons } => Some(polygons),
            _ => None,
        }
    }
}

/// Return the resolved rings that a fill consumer should use for canonical polygon geometry.
/// Shells, holes, and disconnected components are kept in deterministic polygon order.
pub fn canonical_fill_rings(geometry: &CanonicalGeometry) -> Vec<Vec<[f64; 2]>> {
    match geometry {
        CanonicalGeometry::Polygons { polygons } => polygons
            .iter()
            .flat_map(|polygon| {
                std::iter::once(polygon.exterior.clone()).chain(polygon.holes.iter().cloned())
            })
            .collect(),
        CanonicalGeometry::Polyline { points, closed } if *closed && points.len() >= 3 => {
            vec![points.clone()]
        }
        _ => Vec::new(),
    }
}

/// Classify resolved rings into shells, holes, and disconnected components using the
/// kernel's existing nesting rules. Invalid rings are omitted without shifting source indices.
///
/// The nesting rules are exact for boundary-disjoint rings. Crossing rings can classify a hole
/// whose probe lies only inside another hole (#1030); such a ring stays a hole of the shell at
/// the root of its parent chain, so no drawable ring is dropped. That grouping no longer
/// describes the painted region, so [`canonical_polygons_area`] measures crossing rings by
/// even-odd parity instead of shell minus holes.
pub fn canonical_polygons_from_rings(rings: &[Vec<[f64; 2]>]) -> Vec<CanonicalPolygon> {
    let loops = crate::entity_geom::hatch::derived_boundary_loops(rings);
    // `loop_nesting` only accepts a parent of strictly larger area, so visiting loops by
    // descending area settles every parent before its children: each ring takes its shell in
    // one lookup, however deep the chain. A ring that is not a hole of a settled shell is a
    // shell itself, which covers outer, disjoint, and island loops alike.
    let mut by_area: Vec<_> = loops.iter().collect();
    by_area.sort_by(|a, b| b.area.total_cmp(&a.area));
    let mut shell_of = vec![None::<usize>; rings.len()];
    for lp in by_area {
        let inherited = match lp.role {
            "hole" => lp.parent_index.and_then(|parent| shell_of[parent]),
            _ => None,
        };
        shell_of[lp.index] = Some(inherited.unwrap_or(lp.index));
    }
    let mut polygon_of = vec![None::<usize>; rings.len()];
    let mut polygons = Vec::new();
    for lp in loops.iter().filter(|lp| shell_of[lp.index] == Some(lp.index)) {
        polygon_of[lp.index] = Some(polygons.len());
        polygons.push(CanonicalPolygon {
            exterior: lp.points.clone(),
            holes: Vec::new(),
        });
    }
    for lp in &loops {
        let owner = shell_of[lp.index]
            .filter(|&shell| shell != lp.index)
            .and_then(|shell| polygon_of[shell]);
        if let Some(polygon) = owner {
            polygons[polygon].holes.push(lp.points.clone());
        }
    }
    polygons
}

/// Net area of canonical polygons.
///
/// Simple rings that are nested or disjoint (including holes that merely touch their shell)
/// use the exact shell-minus-holes formula. Once a ring crosses another ring or crosses or
/// touches itself (a bow tie or figure eight, #1156), that formula no longer describes the
/// painted region, so the area is integrated under the even-odd rule over all rings,
/// matching what the painters draw from the same rings.
pub fn canonical_polygons_area(polygons: &[CanonicalPolygon]) -> f64 {
    let rings: Vec<&[[f64; 2]]> = polygons
        .iter()
        .flat_map(|polygon| {
            std::iter::once(polygon.exterior.as_slice()).chain(polygon.holes.iter().map(Vec::as_slice))
        })
        .filter(|ring| even_odd::drawable(ring))
        .collect();
    if even_odd::rings_cross(&rings) {
        return even_odd::even_odd_area(&rings);
    }
    polygons
        .iter()
        .map(|polygon| {
            let outer = crate::geom2d::contour_signed_area(&polygon.exterior).abs();
            let holes = polygon
                .holes
                .iter()
                .map(|hole| crate::geom2d::contour_signed_area(hole).abs())
                .sum::<f64>();
            (outer - holes).max(0.0)
        })
        .sum()
}

#[inline]
pub fn canonical_polygons_perimeter(polygons: &[CanonicalPolygon]) -> f64 {
    polygons
        .iter()
        .map(|polygon| {
            crate::geom2d::polyline_perimeter(&polygon.exterior, true)
                + polygon
                    .holes
                    .iter()
                    .map(|hole| crate::geom2d::polyline_perimeter(hole, true))
                    .sum::<f64>()
        })
        .sum()
}

/// Return the shared 2D length and net area for canonical geometry.
pub fn canonical_geometry_metrics(geometry: &CanonicalGeometry) -> (f64, f64) {
    match geometry {
        CanonicalGeometry::Polyline { points, closed } => (
            crate::geom2d::polyline_perimeter(points, *closed),
            closed.then(|| crate::geom2d::contour_signed_area(points).abs()).unwrap_or(0.0),
        ),
        CanonicalGeometry::Segments { segments } => (
            segments
                .iter()
                .map(|(a, b)| (b[0] - a[0]).hypot(b[1] - a[1]))
                .sum(),
            0.0,
        ),
        CanonicalGeometry::Polygons { polygons } => (
            canonical_polygons_perimeter(polygons),
            canonical_polygons_area(polygons),
        ),
        CanonicalGeometry::Circle { radius, .. } => {
            let r = radius.abs();
            (std::f64::consts::TAU * r, std::f64::consts::PI * r * r)
        }
    }
}

/// Compact 8-byte visual & visibility flags attached to each [`CanonicalEntity`].
pub const FLAG_CLOSED: u16 = 1 << 0;
pub const FLAG_OCCLUDED: u16 = 1 << 1;
pub const FLAG_NONPLOT: u16 = 1 << 2;
pub const FLAG_IS_TEXT: u16 = 1 << 3;

/// Single canonical world-space leaf entity in [`CanonicalScene`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CanonicalEntity {
    /// Snapshot-local source document identity. Host is 0, resolved XREFs are 1..N.
    #[serde(default)]
    pub source_document_id: usize,
    pub handle: u64,
    pub etype: String,
    pub layer: String,
    pub bbox: [f64; 4],
    pub length: f64,
    pub area: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub geometry: Option<CanonicalGeometry>,
    pub text: Option<String>,
    pub block_path: Arc<[String]>,
    /// INSERT handles including MINSERT cells, distinct from block names.
    #[serde(default, skip_serializing_if = "<[String]>::is_empty")]
    pub insert_handle_path: Arc<[String]>,
    /// Compact 8-byte rendering/clipping index (`style_id` + `clip_id` + `flags`).
    pub style_id: u32,
    pub clip_id: u16,
    pub flags: u16,
}

impl CanonicalEntity {
    /// Recompute the published metrics from the carried geometry evidence.
    #[inline]
    pub fn recompute_metrics(&self) -> Option<(f64, f64)> {
        self.geometry
            .as_ref()
            .map(canonical_geometry_metrics)
    }

    #[inline]
    pub fn is_closed(&self) -> bool {
        (self.flags & FLAG_CLOSED) != 0
    }

    #[inline]
    pub fn is_occluded(&self) -> bool {
        (self.flags & FLAG_OCCLUDED) != 0
    }

    #[inline]
    pub fn is_nonplot(&self) -> bool {
        (self.flags & FLAG_NONPLOT) != 0
    }
}

/// Unified diagnostic & degradation counters recorded during canonical scene expansion.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct CanonicalDiagnostics {
    pub depth_truncated_count: usize,
    pub cycle_refs_count: usize,
    pub invalid_entities_skipped: usize,
    pub occluded_entities_count: usize,
    pub bbox_outliers_excluded: usize,
    pub degraded_reasons: Vec<String>,
}

/// Unified domain-agnostic CAD scene representation (`CanonicalScene`).
pub struct CanonicalScene {
    pub path: String,
    pub active_layout: String,
    pub ucs_deg: f64,
    pub visual_styles: Vec<CanonicalVisualStyle>,
    pub clip_regions: Vec<CanonicalClipRegion>,
    pub entities: Vec<CanonicalEntity>,
    pub entity_rtree: EntityIndex,
    pub extents_bbox: Option<[f64; 4]>,
    pub sheet_bbox: Option<[f64; 4]>,
    pub diagnostics: CanonicalDiagnostics,
}

impl CanonicalScene {
    /// Build a [`CanonicalScene`] with bulk-loaded R*-Tree and unified finite extents bbox.
    pub fn from_entities(
        path: String,
        active_layout: String,
        ucs_deg: f64,
        visual_styles: Vec<CanonicalVisualStyle>,
        clip_regions: Vec<CanonicalClipRegion>,
        entities: Vec<CanonicalEntity>,
        diagnostics: CanonicalDiagnostics,
    ) -> Self {
        Self::from_indexed_entities(
            path,
            active_layout,
            ucs_deg,
            visual_styles,
            clip_regions,
            entities,
            diagnostics,
            None,
        )
    }

    /// Reuse a snapshot index only for a one-to-one projection of its rows.
    #[allow(clippy::too_many_arguments)]
    pub fn from_indexed_entities(
        path: String,
        active_layout: String,
        ucs_deg: f64,
        visual_styles: Vec<CanonicalVisualStyle>,
        clip_regions: Vec<CanonicalClipRegion>,
        entities: Vec<CanonicalEntity>,
        mut diagnostics: CanonicalDiagnostics,
        index: Option<&EntityIndex>,
    ) -> Self {
        let shared = index.filter(|tree| {
            if tree.size() != entities.len() {
                return false;
            }
            let mut seen = vec![false; entities.len()];
            tree.iter().all(|item| {
                let Some(row) = entities.get(item.data) else {
                    return false;
                };
                let [x, y, u, v] = row.bbox;
                !std::mem::replace(&mut seen[item.data], true)
                    && row.bbox.iter().all(|v| v.is_finite())
                    && item.geom() == &Rectangle::from_corners([x, y], [u, v])
            })
        });
        let mut xmin = f64::INFINITY;
        let mut ymin = f64::INFINITY;
        let mut xmax = f64::NEG_INFINITY;
        let mut ymax = f64::NEG_INFINITY;
        let mut items = Vec::with_capacity(if shared.is_none() { entities.len() } else { 0 });

        for (idx, e) in entities.iter().enumerate() {
            if e.bbox.iter().all(|v| v.is_finite()) {
                let x0 = e.bbox[0].min(e.bbox[2]);
                let y0 = e.bbox[1].min(e.bbox[3]);
                let x1 = e.bbox[0].max(e.bbox[2]);
                let y1 = e.bbox[1].max(e.bbox[3]);
                xmin = xmin.min(x0);
                ymin = ymin.min(y0);
                xmax = xmax.max(x1);
                ymax = ymax.max(y1);
                if shared.is_none() {
                    items.push(GeomWithData::new(
                        Rectangle::from_corners([x0, y0], [x1, y1]),
                        idx,
                    ));
                }
            } else {
                diagnostics.bbox_outliers_excluded += 1;
                diagnostics.invalid_entities_skipped += 1;
            }
        }

        let extents_bbox = if xmin.is_finite() && xmax.is_finite() {
            Some([xmin, ymin, xmax, ymax])
        } else {
            None
        };

        Self {
            path,
            active_layout,
            ucs_deg,
            visual_styles,
            clip_regions,
            entities,
            entity_rtree: shared
                .cloned()
                .unwrap_or_else(|| Arc::new(RTree::bulk_load(items))),
            extents_bbox,
            sheet_bbox: extents_bbox,
            diagnostics,
        }
    }

    /// Query entity indices intersecting a world-space bounding box `[xmin, ymin, xmax, ymax]`.
    pub fn query_bbox(&self, bbox: [f64; 4]) -> Vec<usize> {
        let env = AABB::from_corners(
            [bbox[0].min(bbox[2]), bbox[1].min(bbox[3])],
            [bbox[0].max(bbox[2]), bbox[1].max(bbox[3])],
        );
        let mut hits: Vec<usize> = self
            .entity_rtree
            .locate_in_envelope_intersecting(env)
            .map(|h| h.data)
            .collect();
        hits.sort_unstable();
        hits
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn square(x: f64, y: f64, s: f64) -> Vec<[f64; 2]> {
        vec![[x, y], [x + s, y], [x + s, y + s], [x, y + s]]
    }

    /// The rings of #1030: P crosses the notch of A, and C lies in the part of P outside A,
    /// so C nests only in P and both P and C are classified as holes.
    fn crossing_notch_rings() -> [Vec<[f64; 2]>; 3] {
        [
            vec![[0., 0.], [10., 0.], [10., 6.], [4., 6.], [4., 10.], [0., 10.]],
            vec![[5., 1.], [9., 1.], [9., 9.], [5., 9.]],
            vec![[6., 7.], [8., 7.], [8., 8.], [6., 8.]],
        ]
    }

    #[test]
    fn canonical_metrics_pin_crossing_hole_chain() {
        let source = crossing_notch_rings();
        // Every order, including children listed before their parents.
        for order in [[0, 1, 2], [0, 2, 1], [1, 0, 2], [1, 2, 0], [2, 0, 1], [2, 1, 0]] {
            let rings: Vec<_> = order.iter().map(|&i| source[i].clone()).collect();
            let polygons = canonical_polygons_from_rings(&rings);
            assert_eq!(polygons.len(), 1, "{order:?}");
            assert_eq!(polygons[0].exterior, source[0], "{order:?}");
            let mut holes = polygons[0].holes.clone();
            holes.sort_by(|a, b| a[0][0].total_cmp(&b[0][0]));
            assert_eq!(holes, [source[1].clone(), source[2].clone()], "{order:?}");
            let (perimeter, area) = canonical_geometry_metrics(&CanonicalGeometry::Polygons { polygons });
            // The crossings add no shared edge, so every ring length still bounds the region.
            assert_eq!(perimeter, 40. + 24. + 6., "{order:?}");
            // Even-odd parity of the source rings: A 76, less the 20 of P inside A, plus the 12
            // of P beyond A, less C's 2. Shell minus holes gave 44 before and 42 after the hole
            // chain fix; both are pinned out here so the classifier can never move the area.
            assert_eq!(area, 66., "{order:?}");
            let slices: Vec<&[[f64; 2]]> = rings.iter().map(Vec::as_slice).collect();
            assert!(even_odd::rings_cross(&slices), "{order:?}");
            assert_eq!(area, even_odd::even_odd_area(&slices), "{order:?}");
        }
    }

    #[test]
    fn canonical_metrics_of_disjoint_nesting_are_exact_and_order_free() {
        // Outer 100 with a hole 36, an island 4 inside the hole, and a separate piece 9:
        // 100 - 36 + 4 + 9 = 77, which is also the even-odd area.
        let rings = [square(0., 0., 10.), square(2., 2., 6.), square(4., 4., 2.), square(20., 0., 3.)];
        let polygons = canonical_polygons_from_rings(&rings);
        assert_eq!(polygons.len(), 3);
        assert_eq!(polygons[0].exterior, rings[0]);
        assert_eq!(polygons[0].holes, [rings[1].clone()]);
        assert_eq!(polygons[1].exterior, rings[2]);
        assert_eq!(polygons[2].exterior, rings[3]);
        assert!(polygons[1].holes.is_empty() && polygons[2].holes.is_empty());
        let (_, area) = canonical_geometry_metrics(&CanonicalGeometry::Polygons { polygons });
        assert_eq!(area, 77.);
        let mut reversed = rings.to_vec();
        reversed.reverse();
        let polygons = canonical_polygons_from_rings(&reversed);
        assert_eq!(polygons.len(), 3);
        let (_, area) = canonical_geometry_metrics(&CanonicalGeometry::Polygons { polygons });
        assert_eq!(area, 77.);
        // Negative controls: no rings give no polygons, and rings without a finite box are
        // left out without turning into shells or shifting the rings after them.
        assert!(canonical_polygons_from_rings(&[]).is_empty());
        let sparse = canonical_polygons_from_rings(&[vec![[f64::NAN, 0.]], Vec::new(), square(0., 0., 1.)]);
        assert_eq!(sparse, [CanonicalPolygon { exterior: square(0., 0., 1.), holes: Vec::new() }]);
    }

    /// Every ring with a finite point leaves the projection exactly once, as a shell or a hole,
    /// so a fill painted from `canonical_fill_rings` never loses a ring the source would draw.
    #[test]
    fn canonical_fill_rings_keep_every_ring_with_a_finite_point() {
        fn bits(ring: &[[f64; 2]]) -> Vec<[u64; 2]> {
            ring.iter().map(|p| [p[0].to_bits(), p[1].to_bits()]).collect()
        }
        let [a, p, c] = crossing_notch_rings();
        let cases: Vec<Vec<Vec<[f64; 2]>>> = vec![
            vec![a.clone(), p.clone(), c.clone()],
            vec![c, p, a],
            // Coincident duplicates never parent each other.
            vec![square(0., 0., 4.), square(0., 0., 4.)],
            // Zero-area, two-point and partly non-finite rings keep their place beside a real one.
            vec![
                square(0., 0., 4.),
                vec![[0., 0.], [1., 0.], [2., 0.]],
                vec![[1., 1.], [2., 2.]],
                vec![[f64::NAN, 0.], [1., 0.], [1., 1.], [0., 1.]],
            ],
            // A deep chain of nested squares that alternates hole and island.
            (0..8_u8).map(|k| square(f64::from(k), f64::from(k), 20. - 2. * f64::from(k))).collect(),
        ];
        for rings in cases {
            let polygons = canonical_polygons_from_rings(&rings);
            let mut kept: Vec<_> = canonical_fill_rings(&CanonicalGeometry::Polygons { polygons })
                .iter()
                .map(|ring| bits(ring.as_slice()))
                .collect();
            let mut expected: Vec<_> = rings
                .iter()
                .filter(|ring| crate::entity_geom::hatch::loop_bbox(ring).is_some())
                .map(|ring| bits(ring.as_slice()))
                .collect();
            kept.sort();
            expected.sort();
            assert_eq!(kept, expected, "{rings:?}");
        }
        // Rings without a single finite point are the only ones left out.
        let polygons = canonical_polygons_from_rings(&[
            Vec::new(),
            vec![[f64::NAN, f64::INFINITY]],
            square(0., 0., 1.),
        ]);
        assert_eq!(canonical_fill_rings(&CanonicalGeometry::Polygons { polygons }), [square(0., 0., 1.)]);
    }

    #[test]
    fn touching_rings_keep_the_exact_shell_minus_holes_area() {
        // A hole against a corner and a hole hanging from an edge only touch the shell, so the
        // area stays shell minus holes and never takes the even-odd integration.
        let rings = [square(0., 0., 10.), square(0., 0., 3.), vec![[5., 10.], [4., 8.], [6., 8.]]];
        let touching = canonical_polygons_from_rings(&rings);
        assert_eq!(touching.len(), 1);
        assert_eq!(touching[0].holes.len(), 2);
        let slices: Vec<&[[f64; 2]]> = rings.iter().map(Vec::as_slice).collect();
        assert!(!even_odd::rings_cross(&slices));
        assert_eq!(canonical_polygons_area(&touching), 100. - 9. - 2.);
    }

    #[test]
    fn canonical_metrics_measure_rings_crossing_through_shared_points_by_parity() {
        // No proper crossing in any of these, so only the contact classification can tell
        // that shell minus holes no longer describes the fill (160, 28 and 200 before).
        let sliver = [square(0., 0., 10.), vec![[0., 0.], [10., 10.], [12., 0.]]];
        let wedge = [square(0., 0., 4.), vec![[0., 0.], [4., 4.], [5., -1.]]];
        let copies = [square(0., 0., 10.), square(0., 0., 10.)];
        for (rings, parity) in [(&sliver, 60.), (&wedge, 12.), (&copies, 0.)] {
            for order in [[0, 1], [1, 0]] {
                let rings: Vec<_> = order.iter().map(|&i| rings[i].clone()).collect();
                let polygons = canonical_polygons_from_rings(&rings);
                let kept: usize = polygons.iter().map(|p| 1 + p.holes.len()).sum();
                assert_eq!(kept, 2, "{rings:?}");
                let (_, area) = canonical_geometry_metrics(&CanonicalGeometry::Polygons { polygons });
                assert_eq!(area, parity, "{rings:?}");
            }
        }
        // Control: a hole lying along half of its shell's edge only touches it.
        let half = vec![[0., 0.], [10., 0.], [10., 5.], [0., 5.]];
        let touching = canonical_polygons_from_rings(&[square(0., 0., 10.), half]);
        assert_eq!(touching.len(), 1);
        assert_eq!(canonical_polygons_area(&touching), 50.);
    }

    #[test]
    fn canonical_metrics_fill_every_lobe_of_a_self_crossing_ring() {
        // #1156: |signed area| gave 0 for the bow tie and 48 - 16 = 32 for the figure eight,
        // while the painters fill both lobes of each by even-odd parity.
        let bow_tie = vec![[0., 0.], [10., 10.], [10., 0.], [0., 10.]];
        let figure_eight = vec![[0., 0.], [16., 16.], [8., 0.], [0., 8.]];
        for (ring, parity) in [(bow_tie, 50.), (figure_eight, 64.)] {
            let polygons = canonical_polygons_from_rings(std::slice::from_ref(&ring));
            assert_eq!(polygons, [CanonicalPolygon { exterior: ring.clone(), holes: Vec::new() }]);
            let geometry = CanonicalGeometry::Polygons { polygons };
            assert_eq!(canonical_geometry_metrics(&geometry).1, parity, "{ring:?}");
            assert_eq!(canonical_fill_rings(&geometry), [ring]);
        }
        // Controls keep shell minus holes and never take the integration: a convex square, a
        // square with a hole, and two squares meeting only at a corner.
        for (rings, area) in [
            (vec![square(0., 0., 10.)], 100.),
            (vec![square(0., 0., 10.), square(2., 2., 6.)], 64.),
            (vec![square(0., 0., 5.), square(5., 5., 5.)], 50.),
        ] {
            let slices: Vec<&[[f64; 2]]> = rings.iter().map(Vec::as_slice).collect();
            assert!(!even_odd::rings_cross(&slices), "{rings:?}");
            assert_eq!(canonical_polygons_area(&canonical_polygons_from_rings(&rings)), area, "{rings:?}");
        }
    }

    #[test]
    fn nested_rings_crossing_a_notch_keep_every_ring_and_measure_by_parity() {
        // Concentric squares alternate hole and island inside the L shape, and every one of
        // them crosses its notch, so the parity area differs from shell minus holes.
        let l_shape = vec![[0., 0.], [100., 0.], [100., 60.], [40., 60.], [40., 100.], [0., 100.]];
        let mut rings = vec![l_shape];
        for k in 0..4_u8 {
            let d = 2. * f64::from(k);
            rings.push(vec![[50. + d, 10. + d], [90. - d, 10. + d], [90. - d, 90. - d], [50. + d, 90. - d]]);
        }
        let polygons = canonical_polygons_from_rings(&rings);
        let kept: usize = polygons.iter().map(|p| 1 + p.holes.len()).sum();
        assert_eq!(kept, rings.len());
        let geometry = CanonicalGeometry::Polygons { polygons };
        let fill = canonical_fill_rings(&geometry);
        assert!(rings.iter().all(|ring| fill.contains(ring)));
        let slices: Vec<&[[f64; 2]]> = rings.iter().map(Vec::as_slice).collect();
        let area = canonical_geometry_metrics(&geometry).1;
        assert_eq!(area, even_odd::even_odd_area(&slices));
        assert_eq!(area, 7440.);
    }

    #[test]
    fn test_canonical_scene_rtree_query_and_extents_conservation() {
        let entities = vec![
            CanonicalEntity {
                source_document_id: 0,
                handle: 1,
                etype: "LINE".into(),
                layer: "0".into(),
                bbox: [0.0, 0.0, 100.0, 50.0],
                length: 111.8,
                area: 0.0,
                geometry: None,
                text: None,
                block_path: Arc::default(),
                insert_handle_path: Arc::default(),
                style_id: 0,
                clip_id: 0,
                flags: 0,
            },
            CanonicalEntity {
                source_document_id: 0,
                handle: 2,
                etype: "LWPOLYLINE".into(),
                layer: "WALL".into(),
                bbox: [200.0, 200.0, 300.0, 300.0],
                length: 400.0,
                area: 10000.0,
                geometry: None,
                text: None,
                block_path: Arc::from(["ROOM_A".into()]),
                insert_handle_path: Arc::default(),
                style_id: 1,
                clip_id: 0,
                flags: FLAG_CLOSED,
            },
        ];
        let scene = CanonicalScene::from_entities(
            "test.dxf".into(),
            "Model".into(),
            0.0,
            vec![],
            vec![],
            entities,
            CanonicalDiagnostics::default(),
        );
        assert_eq!(scene.extents_bbox, Some([0.0, 0.0, 300.0, 300.0]));
        assert_eq!(scene.query_bbox([180.0, 180.0, 250.0, 250.0]), vec![1]);
        assert!(scene.entities[1].is_closed());
        assert!(!scene.entities[1].is_occluded());
        let project = |rows| {
            CanonicalScene::from_indexed_entities(
                String::new(),
                "Model".into(),
                0.,
                vec![],
                vec![],
                rows,
                CanonicalDiagnostics::default(),
                Some(&scene.entity_rtree),
            )
        };
        let shared = project(scene.entities.clone());
        assert!(Arc::ptr_eq(&scene.entity_rtree, &shared.entity_rtree));
        let mut rows = scene.entities.clone();
        rows.reverse();
        let reversed = project(rows);
        assert!(!Arc::ptr_eq(&scene.entity_rtree, &reversed.entity_rtree));
        assert_eq!(reversed.query_bbox([180., 180., 250., 250.]), [0]);
        let mut rows = scene.entities.clone();
        rows[0].bbox[1] = f64::NAN;
        let invalid = project(rows);
        assert_eq!(invalid.entity_rtree.size(), 1);
        assert_eq!(invalid.extents_bbox, Some(scene.entities[1].bbox));
    }
}
