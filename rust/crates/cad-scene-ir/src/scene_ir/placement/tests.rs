use super::*;

const GRID: PlacementOptions = PlacementOptions {
    mode: PlacementMode::Grid,
    min_spacing: 1.0,
    margin: 0.0,
    count: None,
};

fn rect(x: f64, y: f64, r: f64, t: f64) -> OverlayPolygon {
    OverlayPolygon {
        exterior: vec![[x, y], [r, y], [r, t], [x, t]],
        holes: vec![],
    }
}

#[test]
fn max_min_starts_at_first_free_point_and_breaks_ties_in_scan_order() {
    let region = rect(-1.0, 0.0, 2.0, 2.0);
    let blocked = [rect(-2.0, -1.0, -0.5, 3.0)];
    // After the diagonal, two corners tie at distance 2. The center then
    // beats every remaining edge midpoint by sqrt(2) to 1.
    let expected = [[0.0, 0.0], [2.0, 2.0], [2.0, 0.0], [0.0, 2.0], [1.0, 1.0]];
    for n in 1..=expected.len() {
        let opts = PlacementOptions {
            count: Some(n),
            ..GRID
        };
        assert_eq!(
            place_points(&region, &blocked, opts).unwrap(),
            &expected[..n]
        );
    }
}

#[test]
fn fractional_grid_in_a_translated_triangle_is_winding_independent() {
    let (x, y) = (1_000_000_000.25, -1_000_000_000.75);
    let mut region = OverlayPolygon {
        exterior: vec![[x, y], [x + 0.5, y], [x, y + 0.5]],
        holes: vec![],
    };
    let opts = PlacementOptions {
        min_spacing: 0.25,
        ..GRID
    };
    let expected = [
        [x, y],
        [x + 0.25, y],
        [x + 0.5, y],
        [x, y + 0.25],
        [x + 0.25, y + 0.25],
        [x, y + 0.5],
    ];
    assert_eq!(place_points(&region, &[], opts).unwrap(), expected);
    region.exterior.reverse();
    assert_eq!(place_points(&region, &[], opts).unwrap(), expected);
}

#[test]
fn a_hole_in_one_obstacle_does_not_cancel_another_obstacle_or_a_region_hole() {
    let mut region = rect(0.0, 0.0, 10.0, 8.0);
    let mut frame = region.clone();
    frame.holes.push(rect(1.0, 1.0, 9.0, 7.0).exterior);
    region.holes.push(rect(3.0, 3.0, 5.0, 5.0).exterior);
    let mut strip = rect(7.0, -1.0, 11.0, 9.0);
    strip.exterior.reverse();
    let obstacles = [frame, strip];
    // All edges are integral. Excluding the blocked edges at zero margin
    // leaves exactly the same lattice as admitting distance one at margin one.
    for margin in [0.0, 1.0] {
        let opts = PlacementOptions { margin, ..GRID };
        let points = place_points(&region, &obstacles, opts).unwrap();
        assert_eq!(points.len(), 16);
        for y in 2..=6 {
            for x in 2..=6 {
                assert_eq!(
                    points.contains(&[f64::from(x), f64::from(y)]),
                    x == 2 || x == 6 || y == 2 || y == 6
                );
            }
        }
    }
}

#[test]
fn clearance_uses_euclidean_distance_to_edges_and_corners() {
    let region = rect(0.0, 0.0, 10.0, 10.0);
    let obstacles = [rect(3.75, 3.75, 6.25, 6.25)];
    let opts = PlacementOptions {
        margin: 1.0,
        ..GRID
    };
    let points = place_points(&region, &obstacles, opts).unwrap();
    assert!(points.contains(&[3.0, 3.0])); // sqrt(2) * 0.75 > 1
    assert!(!points.contains(&[3.0, 4.0]));
    assert!(!points.contains(&[4.0, 4.0]));
}

#[test]
fn boundary_spacing_applies_across_corners_and_opposite_edges() {
    let region = rect(0.0, 0.0, 7.0, 3.0);
    let opts = PlacementOptions {
        mode: PlacementMode::Boundary,
        min_spacing: 2.0,
        margin: 1.0,
        count: None,
    };
    // Inset is 5 by 1. Independent per-edge sampling would put points
    // less than two units apart on opposite sides.
    let points = place_points(&region, &[], opts).unwrap();
    assert_eq!(points.len(), 3);
    for (i, &[x, y]) in points.iter().enumerate() {
        assert!((1.0..=6.0).contains(&x) && (1.0..=2.0).contains(&y));
        for &[u, v] in &points[..i] {
            assert!((x - u).hypot(y - v) >= opts.min_spacing);
        }
    }
}

#[test]
fn infeasible_margins_and_too_few_candidates_are_valid_results() {
    let region = rect(0.0, 0.0, 1.0, 1.0);
    let opts = PlacementOptions {
        count: Some(65_536),
        ..GRID
    };
    assert_eq!(place_points(&region, &[], opts).unwrap().len(), 4);
    for mode in [PlacementMode::Grid, PlacementMode::Boundary] {
        let inset = PlacementOptions {
            mode,
            margin: 1.0,
            ..opts
        };
        assert!(place_points(&region, &[], inset).unwrap().is_empty());
    }
}

#[test]
fn reject_invalid_geometry_and_limits_even_for_small_output_requests() {
    let region = rect(0.0, 0.0, 2.0, 2.0);
    for opts in [
        PlacementOptions {
            count: Some(0),
            ..GRID
        },
        PlacementOptions {
            count: Some(65_537),
            ..GRID
        },
        PlacementOptions {
            min_spacing: f64::NAN,
            ..GRID
        },
        PlacementOptions {
            margin: f64::INFINITY,
            ..GRID
        },
        PlacementOptions {
            min_spacing: f64::MIN_POSITIVE,
            ..GRID
        },
    ] {
        assert!(place_points(&region, &[], opts).is_err());
    }
    let one = PlacementOptions {
        count: Some(1),
        ..GRID
    };
    let too_many = rect(0.0, 0.0, 256.0, 255.0); // 257 * 256 grid candidates
    assert!(place_points(&too_many, &[], one).is_err());
    let large = rect(0.0, 0.0, 16_385.0, 16_385.0);
    let boundary = PlacementOptions {
        mode: PlacementMode::Boundary,
        ..one
    };
    assert!(place_points(&large, &[], boundary).is_err());
    let far = rect(0.0, 0.0, 1_000_000_000_001.0, 1.0);
    assert!(place_points(&region, &[far], one).is_err());
    let mut crossed = region.clone();
    crossed.exterior.swap(1, 2);
    assert!(place_points(&region, &[crossed], one).is_err());
    let mut malformed = region.clone();
    malformed.holes.push(vec![[0.5, 0.5], [1.0, 0.5]]);
    assert!(place_points(&malformed, &[], one).is_err());
}

#[test]
fn decimal_inset_preserves_all_sides_and_rechecks_clearance() {
    let region = rect(0.0, 0.0, 1.0, 1.0);
    let opts = PlacementOptions {
        mode: PlacementMode::Boundary,
        min_spacing: 0.2,
        margin: 0.1,
        ..GRID
    };
    let points = place_points(&region, &[], opts).unwrap();
    for axis in 0..2 {
        assert!(points.iter().any(|p| p[axis] < 0.2));
        assert!(points.iter().any(|p| p[axis] > 0.8));
    }
    for p in points {
        for v in p {
            assert!(v >= opts.margin && 1.0 - v >= opts.margin);
        }
    }
}

#[test]
fn decimal_grid_does_not_drop_interior_columns() {
    let region = rect(0.0, 0.0, 0.95, 0.05);
    let opts = PlacementOptions {
        min_spacing: 0.1,
        ..GRID
    };
    let points = place_points(&region, &[], opts).unwrap();
    assert_eq!(points.len(), 10);
    assert!(points
        .windows(2)
        .all(|p| distance(p[0], p[1]) >= opts.min_spacing));
}

#[test]
fn total_hole_budget_precedes_pairwise_validation() {
    let mut region = rect(0.0, 0.0, 4.0, 4.0);
    region.holes = vec![rect(1.0, 1.0, 2.0, 2.0).exterior; MAX_HOLES + 1];
    let err = place_points(&region, &[], GRID).unwrap_err();
    assert!(err.to_string().contains("hole limit"));
}
