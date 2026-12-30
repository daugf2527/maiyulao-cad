//! Each hole removes material only from its own exterior (#1082).
use super::{boolean_polygons_i_overlay, OverlayPolygon, PolygonBoolOp::*};

fn rect(x: f64, y: f64, w: f64, h: f64) -> Vec<[f64; 2]> {
    vec![[x, y], [x + w, y], [x + w, y + h], [x, y + h]]
}

fn square(holes: Vec<Vec<[f64; 2]>>) -> OverlayPolygon {
    OverlayPolygon {
        exterior: rect(0., 0., 10., 10.),
        holes,
    }
}

#[test]
fn overlapping_holes_subtract_their_union_on_either_side() {
    let mut reversed = rect(4., 2., 3., 2.);
    reversed.reverse();
    let cut = [square(vec![rect(2., 2., 3., 2.), reversed])];
    let result = boolean_polygons_i_overlay(Union, &cut, &[]).unwrap();
    assert_eq!(result.area, 90.);
    assert_eq!(result.perimeter, 54.);
    assert_eq!(result.polygons.len(), 1);
    assert_eq!(result.polygons[0].holes.len(), 1);
    let full = [square(Vec::new())];
    for (op, area) in [
        (Union, 100.),
        (Intersection, 90.),
        (Difference, 10.),
        (Xor, 10.),
    ] {
        let result = boolean_polygons_i_overlay(op, &full, &cut).unwrap();
        assert_eq!(result.area, area, "{op:?}");
    }
}

#[test]
fn holes_cannot_create_material_outside_or_erase_a_sibling() {
    let covered = square(vec![rect(-2., -2., 14., 14.)]);
    let empty = boolean_polygons_i_overlay(Union, &[covered], &[]).unwrap();
    assert!(empty.polygons.is_empty());
    assert_eq!((empty.area, empty.perimeter), (0., 0.));

    let split = square(vec![rect(4., -1., 2., 12.), rect(20., 20., 1., 1.)]);
    let island = OverlayPolygon {
        exterior: rect(4.5, 3., 1., 2.),
        holes: Vec::new(),
    };
    let result = boolean_polygons_i_overlay(Union, &[split, island], &[]).unwrap();
    assert_eq!(result.polygons.len(), 3);
    assert_eq!(result.area, 82.);
    assert_eq!(result.perimeter, 62.);
}

#[test]
fn repeated_hole_at_large_coordinates_is_subtracted_once() {
    let origin = 1_000_000_000.;
    let hole = rect(origin + 1., origin + 1., 3., 2.);
    let cut = OverlayPolygon {
        exterior: rect(origin, origin, 10., 10.),
        holes: vec![hole.clone(), hole],
    };
    let result = boolean_polygons_i_overlay(Union, &[], &[cut]).unwrap();
    assert_eq!(result.area, 94.);
    assert_eq!(result.perimeter, 50.);
    assert_eq!(result.polygons[0].holes.len(), 1);
}

#[test]
fn narrow_cut_survives_a_large_span() {
    let strip = OverlayPolygon {
        exterior: rect(0., 0., 100_000_000., 100.),
        holes: vec![rect(1., 2., 0.03125, 64.)],
    };
    let result = boolean_polygons_i_overlay(Union, &[strip], &[]).unwrap();
    assert_eq!(result.area, 9_999_999_998.);
    assert_eq!(result.polygons[0].holes.len(), 1);
}

/// Every emitted ring is simple and the polygon is OGC-valid (#1230).
fn assert_ogc_valid(result: &super::BooleanPolygonsResult) {
    use geo::{LineString, Polygon, Validation};
    for (i, p) in result.polygons.iter().enumerate() {
        for ring in std::iter::once(&p.exterior).chain(&p.holes) {
            assert!(!super::ring_self_touches(ring), "polygon {i} ring touches itself: {ring:?}");
        }
        let poly = Polygon::new(
            LineString::from(p.exterior.clone()),
            p.holes.iter().map(|h| LineString::from(h.clone())).collect(),
        );
        assert!(poly.is_valid(), "polygon {i} is not OGC-valid: {p:?}");
    }
}

#[test]
fn hole_touching_the_shell_at_one_vertex_stays_a_tangent_hole_issue_1230() {
    let diamond = vec![[50., 0.], [60., 10.], [50., 20.], [40., 10.]];
    let full = OverlayPolygon { exterior: rect(0., 0., 100., 100.), holes: Vec::new() };
    let cut = OverlayPolygon { exterior: diamond.clone(), holes: Vec::new() };
    let difference = boolean_polygons_i_overlay(Difference, &[full], &[cut]).unwrap();
    // The same region given as an exterior with its hole must come back unchanged.
    let punched = OverlayPolygon { exterior: rect(0., 0., 100., 100.), holes: vec![diamond] };
    let union = boolean_polygons_i_overlay(Union, &[punched], &[]).unwrap();
    for result in [&difference, &union] {
        assert_eq!(result.area, 9800.);
        assert_eq!(result.polygons.len(), 1);
        // The shell may keep (50, 0) as the tangent node, but must never revisit it.
        assert_eq!(result.polygons[0].holes.len(), 1, "{:?}", result.polygons[0]);
        assert_eq!(result.polygons[0].holes[0].len(), 4, "{:?}", result.polygons[0]);
        // Shell 400 plus the four 10√2 hole edges: the tangent hole is still boundary.
        assert!((result.perimeter - (400. + 4. * 200_f64.sqrt())).abs() < 1e-9);
        assert_ogc_valid(result);
    }
}

#[test]
fn touches_that_split_the_interior_still_give_separate_simple_shells() {
    // A cut touching the shell at two vertices disconnects the interior into two shells.
    let full = OverlayPolygon { exterior: rect(0., 0., 100., 100.), holes: Vec::new() };
    let bar = OverlayPolygon {
        exterior: vec![[50., 0.], [60., 50.], [50., 100.], [40., 50.]],
        holes: Vec::new(),
    };
    let split = boolean_polygons_i_overlay(Difference, &[full], &[bar]).unwrap();
    assert_eq!(split.polygons.len(), 2);
    assert_eq!(split.area, 9000.);
    assert!(split.polygons.iter().all(|p| p.holes.is_empty()));
    assert_ogc_valid(&split);

    // Squares meeting at one corner stay two shells; a strict interior hole is untouched.
    let a = OverlayPolygon { exterior: rect(0., 0., 10., 10.), holes: Vec::new() };
    let b = OverlayPolygon { exterior: rect(10., 10., 10., 10.), holes: Vec::new() };
    let corner = boolean_polygons_i_overlay(Union, &[a], &[b]).unwrap();
    assert_eq!((corner.polygons.len(), corner.area), (2, 200.));
    assert_ogc_valid(&corner);
    let inner = square(vec![rect(2., 2., 3., 3.)]);
    let kept = boolean_polygons_i_overlay(Union, &[inner], &[]).unwrap();
    assert_eq!((kept.polygons.len(), kept.polygons[0].holes.len(), kept.area), (1, 1, 91.));
    assert_ogc_valid(&kept);
}

#[test]
fn nested_island_in_hole_and_reverse_winding_holes_stay_ogc_valid() {
    let mut cw_hole = rect(2., 2., 6., 6.);
    cw_hole.reverse();
    let outer = square(vec![cw_hole]);
    let island = OverlayPolygon {
        exterior: rect(3., 3., 4., 4.),
        holes: vec![rect(4., 4., 2., 2.)],
    };
    let result = boolean_polygons_i_overlay(Union, &[outer, island], &[]).unwrap();
    // Outer (100 - 36 = 64) + island-in-hole (16 - 4 = 12) = 76; two separate shells.
    assert_eq!(result.polygons.len(), 2);
    assert_eq!(result.area, 76.);
    assert_ogc_valid(&result);
}