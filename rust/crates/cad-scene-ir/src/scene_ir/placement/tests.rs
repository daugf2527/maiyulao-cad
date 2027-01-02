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

#[test]
fn boundary_keeps_clearance_and_spacing_after_translation() {
    let opts = PlacementOptions {
        mode: PlacementMode::Boundary,
        margin: 1.0,
        ..GRID
    };
    // Exercise mixed coordinate precision as well as equal shifts on both axes.
    let shifts = [
        0.0,
        -5.0,
        5.0,
        0.125,
        1e3,
        1e4,
        5e5,
        4.5e6,
        1e6,
        1e7,
        1e8,
        1e9,
        1e10,
        -1e10,
        1e11,
        1e12 - 10.0,
        -1e12,
    ];
    for x in shifts {
        for y in shifts {
            let mut diamond = OverlayPolygon {
                exterior: vec![
                    [x + 5.0, y],
                    [x + 10.0, y + 5.0],
                    [x + 5.0, y + 10.0],
                    [x, y + 5.0],
                ],
                holes: vec![],
            };
            for _ in 0..2 {
                let points = place_points(&diamond, &[], opts).unwrap();
                assert_eq!(points.len(), 20, "{x} {y}: {points:?}");
                for (i, &[a, b]) in points.iter().enumerate() {
                    let radius = (a - x - 5.0).abs() + (b - y - 5.0).abs();
                    assert!(
                        radius <= 5.0 - std::f64::consts::SQRT_2,
                        "{x} {y}: {a} {b} radius {radius}"
                    );
                    assert!(points[..i]
                        .iter()
                        .all(|&p| distance([a, b], p) >= opts.min_spacing));
                }
                diamond.exterior.reverse();
            }
        }
    }
}

#[test]
fn exact_diagonal_steps_keep_every_lattice_point() {
    for (k, margin, expected) in [(25.0, 0.0, 100), (3.0, 5.0, 4)] {
        let region = OverlayPolygon {
            exterior: vec![
                [0.0, 0.0],
                [3.0 * k, 4.0 * k],
                [-k, 7.0 * k],
                [-4.0 * k, 3.0 * k],
            ],
            holes: vec![],
        };
        let opts = PlacementOptions {
            mode: PlacementMode::Boundary,
            margin,
            min_spacing: 5.0,
            count: None,
        };
        let points = place_points(&region, &[], opts).unwrap();
        assert_eq!(points.len(), expected, "margin {margin}");
        for [x, y] in points {
            assert_eq!([x, y], [x.round(), y.round()]);
        }
    }
}

#[test]
fn nearby_diagonal_obstacle_uses_the_actual_world_clearance() {
    let u = 1e12_f64.next_up() - 1e12;
    let c = 1e12 - 10.0 + u;
    let region = rect(c - 1.0, c - 1.0, c + 7.0, c + 7.0);
    // The foot on the hypotenuse rounds away from c in both world coordinates.
    let s = (std::f64::consts::SQRT_2 / u).floor() * u;
    assert!(s < std::f64::consts::SQRT_2);
    let obstacle = OverlayPolygon {
        exterior: vec![[c + s, c], [c + 3.0, c + 3.0], [c, c + s]],
        holes: vec![],
    };
    let opts = PlacementOptions {
        mode: PlacementMode::Boundary,
        min_spacing: 2.0,
        margin: 1.0,
        count: None,
    };
    let points = place_points(&region, &[obstacle], opts).unwrap();
    assert!(!points.is_empty());
    assert!(!points.contains(&[c, c]));
}

#[test]
fn sub_ulp_spacing_cannot_extend_an_edge_into_a_concavity() {
    let x = 1e12_f64 - 1.0;
    let u = x.next_up() - x;
    let region = OverlayPolygon {
        exterior: [[0, 0], [8, 0], [8, -8], [32, -8], [32, 16], [0, 16]]
            .map(|[a, b]| [x + f64::from(a) * u, f64::from(b) * u])
            .to_vec(),
        holes: vec![],
    };
    let opts = PlacementOptions {
        mode: PlacementMode::Boundary,
        min_spacing: u / 2.0,
        ..GRID
    };
    let points = place_points(&region, &[], opts).unwrap();
    assert!(points.contains(&[x, 0.0]));
    assert!(points
        .iter()
        .all(|&[a, b]| b != 0.0 || a <= x + 8.0 * u || a == x + 32.0 * u));
}

#[test]
fn inward_miters_keep_both_arms_of_a_concave_ring() {
    for (s, margin) in [(1., 1e-9), (1e5, 0.001), (1e8, 1.), (1e5, 0.01)] {
        let mut region = OverlayPolygon {
            exterior: [
                [0., 0.],
                [10., 0.],
                [10., 4.],
                [4., 4.],
                [4., 10.],
                [0., 10.],
            ]
            .map(|[x, y]| [s * x, s * y])
            .to_vec(),
            holes: vec![],
        };
        let opts = PlacementOptions {
            mode: PlacementMode::Boundary,
            min_spacing: s,
            margin,
            count: None,
        };
        for _ in 0..2 {
            let points = place_points(&region, &[], opts).unwrap();
            assert!(points.len() >= 34, "{s} {margin}: {points:?}");
            for &[x, y] in &points {
                assert!(x.min(y) >= margin && 10. * s - x.max(y) >= margin);
                assert!((4. * s - x).max(0.).hypot((4. * s - y).max(0.)) >= margin);
            }
            for axis in 0..2 {
                let arm = points
                    .iter()
                    .filter(|p| p[axis] > 4. * s && p[1 - axis] > 3. * s)
                    .count();
                assert!(arm >= 5, "{s} {axis}: {points:?}");
            }
            region.exterior.reverse();
        }
    }
}

#[test]
fn regular_hexagon_keeps_boundary_counts_under_translation() {
    let shifts = [
        (0., 0.),
        (5., 5.),
        (0., 5.),
        (4.5e6, 5.),
        (1e10, 1e10),
        (5., 0.),
        (-5., 0.),
        (5., -5.),
        (5., 0.125),
        (-5., 0.125),
    ];
    for (margin, min_spacing, min_count) in [(0., 0.5, 54), (0.5, 0.3, 84), (1., 0.7, 30)] {
        let opts = PlacementOptions {
            mode: PlacementMode::Boundary,
            min_spacing,
            margin,
            count: None,
        };
        let mut counts = Vec::new();
        for (x, y) in shifts {
            let mut region = OverlayPolygon {
                exterior: (0..6)
                    .map(|i| {
                        let a = f64::from(i) * std::f64::consts::PI / 3.;
                        [x + 5. * a.cos(), y + 5. * a.sin()]
                    })
                    .collect(),
                holes: vec![],
            };
            for _ in 0..2 {
                let points = place_points(&region, &[], opts).unwrap();
                for (i, &p) in points.iter().enumerate() {
                    assert!(points[..i].iter().all(|&q| distance(p, q) >= min_spacing));
                }
                counts.push(points.len());
                region.exterior.reverse();
            }
        }
        assert!(
            counts[0] >= min_count && counts.iter().all(|c| *c == counts[0]),
            "{margin}: {counts:?}"
        );
    }
}
