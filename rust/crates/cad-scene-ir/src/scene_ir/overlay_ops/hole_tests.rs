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
