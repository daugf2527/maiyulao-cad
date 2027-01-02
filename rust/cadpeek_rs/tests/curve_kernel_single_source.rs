//! Integration test suite for Wave 1 PR-1A/1B:
//! Single-source curve/bulge/conic kernel (`cad-kernel::curves` & `transform`) and B1/B2/B3 fixes.

use _rust_core::curves::{
    bulge_arc, bulge_poly_bbox_xy, emit_bulge_arc_interior, shallow, visit_placed_bulge_poly_policy,
    ArcStepPolicy,
};
use _rust_core::domains::tarch_binary::{tessellate_outline, TchOutline, TchOutlineVertex};
use _rust_core::rich_ir::explode_bridge::{project_exploded_entity_2d, OrthoCamera3D};
use _rust_core::rich_ir::raster_vpclip::extract_viewport_clip_polygon;
use _rust_core::transform::Mat4;
use acadrust::entities::{Arc, Circle, Ellipse, Spline, Viewport};
use acadrust::{CadDocument, EntityType, Vector3};
use std::f64::consts::{FRAC_PI_2, PI, TAU};

fn poly_abs_area(pts: &[[f64; 2]]) -> f64 {
    if pts.len() < 3 {
        return 0.0;
    }
    let n = pts.len();
    let mut sum = 0.0;
    for i in 0..n {
        let a = pts[i];
        let b = pts[(i + 1) % n];
        sum += a[0] * b[1] - b[0] * a[1];
    }
    0.5 * sum.abs()
}

#[test]
fn arc_step_policy_contracts_and_ceil_stability() {
    // SceneDeterministic stabilizes ceil() roundoff near full turns
    assert_eq!(ArcStepPolicy::SceneDeterministic.steps(TAU, 50.0), 64);
    assert_eq!(
        ArcStepPolicy::SceneDeterministic.steps(TAU + 4.0 * f64::EPSILON * TAU, 50.0),
        64
    );
    assert_eq!(ArcStepPolicy::SceneDeterministic.steps(PI, 50.0), 32);
    assert_eq!(ArcStepPolicy::SceneDeterministic.steps(1e-8, 50.0), 4);

    // PixelAdaptive preserves pixel-density scaling and clamps
    assert_eq!(
        ArcStepPolicy::PixelAdaptive {
            px_scale: 2.0,
            px_per_seg: 3.0,
            min: 4,
            max: 48,
        }
        .steps(PI, 10.0),
        21
    );

    // MaxAngle
    assert_eq!(
        ArcStepPolicy::MaxAngle {
            rad: PI / 12.0,
            min: 4,
            max: 24,
        }
        .steps(FRAC_PI_2, 10.0),
        6
    );

    // FullCircleDivisions
    assert_eq!(
        ArcStepPolicy::FullCircleDivisions {
            per_turn: 32,
            min: 2,
        }
        .steps(PI, 100.0),
        16
    );
    assert_eq!(
        ArcStepPolicy::FullCircleDivisions {
            per_turn: 64,
            min: 2,
        }
        .steps(4e-8, 5e9),
        2
    );

    // AngleAndMinChord caps segment count so chords stay >= min_chord
    assert_eq!(
        ArcStepPolicy::AngleAndMinChord {
            max_rad: 0.02,
            min_chord: 50.0,
            scale: 1.0,
            min: 1,
            max: 320,
        }
        .steps(PI, 100.0),
        6
    );

    // Fixed enforces >= 1
    assert_eq!(ArcStepPolicy::Fixed(0).steps(PI, 10.0), 1);
    assert_eq!(ArcStepPolicy::Fixed(128).steps(PI, 10.0), 128);
}

#[test]
fn single_source_bulge_poly_bbox_xy_matches_exact_extrema_across_mirror_shear_elevation_and_shallow() {
    // Rotated semicircle diameter from (-3, -4) to (3, 4), bulge = 1.0 (radius = 5)
    let pts = [([-3.0, -4.0], 1.0), ([3.0, 4.0], 0.0)];

    // +Z and -Z OCS with elevation
    for (nz, elev, expected) in [
        (1.0, 0.0, [-3.0, -5.0, 5.0, 4.0]),
        (-1.0, 0.0, [-5.0, -5.0, 3.0, 4.0]),
        (1.0, 12.5, [-3.0, -5.0, 5.0, 4.0]),
    ] {
        let plane = Mat4::from_ocs_arbitrary_axis(Vector3::new(0.0, 0.0, nz))
            .mul(&Mat4::translation(0.0, 0.0, elev));
        let bb = bulge_poly_bbox_xy(pts.into_iter(), false, &plane).expect("valid bbox");
        for i in 0..4 {
            assert!(
                (bb[i] - expected[i]).abs() < 1e-12,
                "nz={nz} elev={elev}: got {bb:?}, want {expected:?}"
            );
        }
    }

    // Tilted normal (1, 0, 0) with non-zero elevation shifts WCS X by elevation
    let tilted = Mat4::from_ocs_arbitrary_axis(Vector3::UNIT_X)
        .mul(&Mat4::translation(0.0, 0.0, 7.0));
    let bb_tilted = bulge_poly_bbox_xy(pts.into_iter(), false, &tilted).expect("tilted bbox");
    assert!((bb_tilted[0] - 7.0).abs() < 1e-12 && (bb_tilted[2] - 7.0).abs() < 1e-12);
    assert!((bb_tilted[1] - (-3.0)).abs() < 1e-12 && (bb_tilted[3] - 5.0).abs() < 1e-12);

    // Ultra-shallow bulge (1e-8) at large offset preserves sagitta in bbox via shallow::bounds
    let ox = 1_000_000.0;
    let oy = -500_000.0;
    let shallow_pts = [([ox, oy], 1e-8), ([ox + 200.0, oy], 0.0)];
    let bb_shallow =
        bulge_poly_bbox_xy(shallow_pts.into_iter(), false, &Mat4::IDENTITY).expect("shallow bbox");
    assert!((bb_shallow[1] - (oy - 1e-6)).abs() < 1e-10, "bb={bb_shallow:?}");
}

#[test]
fn b1_projected_circle_sampling_has_no_singularity_near_tau() {
    for &(start_deg, end_deg) in &[(0.0_f64, 359.99_f64), (15.0, 374.9999), (0.0, 360.0), (20.0, 380.0)] {
        let arc = Mat4::IDENTITY
            .project_circle(
                Vector3::new(10.0, 20.0, 0.0),
                50.0,
                Vector3::UNIT_Z,
                start_deg.to_radians(),
                end_deg.to_radians(),
            )
            .expect("valid near-full/full circle");
        let pts = arc.sample(
            ArcStepPolicy::MaxAngle {
                rad: PI / 12.0,
                min: 4,
                max: 64,
            },
            true,
        );
        assert!(pts.len() >= 25);
        for p in &pts {
            let r = (p[0] - 10.0).hypot(p[1] - 20.0);
            assert!((r - 50.0).abs() < 1e-9, "p={p:?}, r={r}");
        }
    }
}

#[test]
fn b2_raster_vpclip_handles_multipart_penup_splines_and_projected_conics() {
    let mut doc = CadDocument::new();

    // Multi-part spline with two disjoint closed loops: small (10x10=100) vs large (50x40=2000).
    // Must select the dominant 2000-area loop rather than returning None via `.single()`.
    let mut sp = Spline::from_control_points(
        1,
        vec![
            // Part 0: 10x10
            Vector3::new(0.0, 0.0, 0.0),
            Vector3::new(10.0, 0.0, 0.0),
            Vector3::new(10.0, 10.0, 0.0),
            Vector3::new(0.0, 10.0, 0.0),
            Vector3::new(0.0, 0.0, 0.0),
            // Part 1: 50x40
            Vector3::new(100.0, 100.0, 0.0),
            Vector3::new(150.0, 100.0, 0.0),
            Vector3::new(150.0, 140.0, 0.0),
            Vector3::new(100.0, 140.0, 0.0),
            Vector3::new(100.0, 100.0, 0.0),
        ],
    );
    sp.knots = vec![0.0, 0.0, 1.0, 2.0, 3.0, 4.0, 4.0, 5.0, 6.0, 7.0, 8.0, 8.0];
    let sp_h = doc.add_entity(EntityType::Spline(Box::new(sp))).expect("add spline");
    let mut vp = Viewport::new();
    vp.clip_boundary_handle = sp_h;
    let clip = extract_viewport_clip_polygon(&doc, &vp).expect("dominant clip loop");
    assert_eq!(clip.len(), 4);
    assert!((poly_abs_area(&clip) - 2000.0).abs() < 1e-6);

    // Flipped-normal Circle and Ellipse viewport clips route through Mat4::project_circle/ellipse
    let mut ci = Circle::from_coords(10.0, 20.0, 0.0, 15.0);
    ci.normal = Vector3::new(0.0, 0.0, -1.0);
    let ci_h = doc.add_entity(EntityType::Circle(ci)).expect("add circle");
    vp.clip_boundary_handle = ci_h;
    let ci_pts = extract_viewport_clip_polygon(&doc, &vp).expect("flipped circle clip");
    assert_eq!(ci_pts.len(), 128);
    // Center (10, 20) under -Z OCS maps to (-10, 20)
    for p in &ci_pts {
        assert!(((p[0] + 10.0).hypot(p[1] - 20.0) - 15.0).abs() < 1e-6);
    }

    let mut el = Ellipse::from_center_axes(Vector3::new(5.0, 6.0, 0.0), Vector3::new(20.0, 0.0, 0.0), 0.5);
    el.normal = Vector3::new(0.0, 0.0, -1.0);
    let el_h = doc.add_entity(EntityType::Ellipse(Box::new(el))).expect("add ellipse");
    vp.clip_boundary_handle = el_h;
    let el_pts = extract_viewport_clip_polygon(&doc, &vp).expect("flipped ellipse clip");
    assert_eq!(el_pts.len(), 128);
    // At quarter turn (index 32 = PI/2), normal.cross(major) = (0, -10, 0) -> (5, 6 - 10) = (5, -4)
    assert!((el_pts[32][0] - 5.0).abs() < 1e-6);
    assert!((el_pts[32][1] - (-4.0)).abs() < 1e-6);
}

#[test]
fn b3_tarch_binary_and_bulge_emitter_preserve_precision_at_1e_8_and_1e_10() {
    for &(bulge, offset) in &[(1e-8_f64, 0.0_f64), (-1e-8, 500_000.0), (1e-10, 1_000_000.0)] {
        let chord = 200.0;
        let outline = TchOutline {
            flags: 0,
            bit_offset: 0,
            vertices: vec![
                TchOutlineVertex { x: offset, y: offset, bulge },
                TchOutlineVertex { x: offset + chord, y: offset, bulge: 0.0 },
            ],
        };
        let pts = tessellate_outline(&outline, 64);
        assert_eq!(pts.len(), 3);
        let expected_sagitta = -bulge * chord * 0.5;
        let dy = pts[1][1] - offset;
        assert!(
            (dy - expected_sagitta).abs() < 1e-10,
            "bulge={bulge}, offset={offset}: dy={dy}, want {expected_sagitta}"
        );
    }

    // Direct `emit_bulge_arc_interior` + `visit_placed_bulge_poly_policy` shallow stability
    let p0 = [1e6, -1e6];
    let p1 = [1e6 + 100.0, -1e6];
    let arc = bulge_arc(p0, p1, 1e-5).expect("shallow arc");
    assert!(shallow::use_chord(arc.sweep_angle));
    let mut interior = Vec::new();
    let steps = emit_bulge_arc_interior(p0, p1, arc, ArcStepPolicy::Fixed(4), true, |p| {
        interior.push(p)
    });
    assert_eq!(steps, 4);
    assert_eq!(interior.len(), 3);
    // At coordinate magnitude 1e6, f64 ULP is ~1.16e-10; error must stay within a few ULPs.
    let err = ((interior[1][1] - (-1e6)) - (-1e-5 * 50.0)).abs();
    assert!(err < 1e-9, "shallow interior sagitta error too large: {err:e}");

    // At origin with bulge=1e-10, sagitta error is sub-femtometer (< 1e-14)
    let arc_origin = bulge_arc([0.0, 0.0], [200.0, 0.0], 1e-10).expect("origin shallow arc");
    let mut origin_pts = Vec::new();
    emit_bulge_arc_interior(
        [0.0, 0.0],
        [200.0, 0.0],
        arc_origin,
        ArcStepPolicy::Fixed(2),
        true,
        |p| origin_pts.push(p),
    );
    assert_eq!(origin_pts.len(), 1);
    assert!(
        (origin_pts[0][1] - (-1e-8)).abs() < 1e-14,
        "origin bulge=1e-10 sagitta drift: {:?}",
        origin_pts[0]
    );

    let mut visited = Vec::new();
    visit_placed_bulge_poly_policy(
        [(p0, 1e-5), (p1, 0.0)].into_iter(),
        false,
        &Mat4::IDENTITY,
        ArcStepPolicy::Fixed(4),
        true,
        |p| visited.push(p),
    );
    assert_eq!(visited.len(), 5);
    assert_eq!(visited[0], p0);
    assert_eq!(visited[4], p1);
    assert_eq!(visited[2], interior[1]);
}

#[test]
fn explode_bridge_conics_honor_flipped_ellipse_normal_and_3d_camera() {
    let top = OrthoCamera3D::top_down();

    // Open Ellipse quarter arc with flipped normal (0, 0, -1):
    // major = (+20, 0, 0), ratio = 0.5 -> minor = normal x major = (0, -10, 0).
    // At t = PI/2, point MUST be at (0, -10), NOT (0, +10)!
    let mut el = Ellipse::from_center_axes(Vector3::ZERO, Vector3::new(20.0, 0.0, 0.0), 0.5);
    el.normal = Vector3::new(0.0, 0.0, -1.0);
    el.start_parameter = 0.0;
    el.end_parameter = FRAC_PI_2;
    let polys = project_exploded_entity_2d(&EntityType::Ellipse(Box::new(el)), &top);
    assert_eq!(polys.len(), 1);
    let (pts, closed) = &polys[0];
    assert!(!closed);
    assert!((pts[0][0] - 20.0).abs() < 1e-9 && pts[0][1].abs() < 1e-9);
    let last = pts.last().copied().expect("non-empty ellipse points");
    assert!(last[0].abs() < 1e-9 && (last[1] - (-10.0)).abs() < 1e-9, "last={last:?}");

    // Circle & Arc under isometric 3D camera
    let mut vp = Viewport::new();
    vp.view_direction = Vector3::new(1.0, 1.0, 1.0);
    let iso = OrthoCamera3D::from_viewport(&vp);

    let ci = Circle::from_coords(0.0, 0.0, 0.0, 10.0);
    let ci_polys = project_exploded_entity_2d(&EntityType::Circle(ci), &iso);
    assert_eq!(ci_polys.len(), 1);
    assert!(ci_polys[0].1);
    assert_eq!(ci_polys[0].0.len(), 48);

    let mut ar = Arc::new();
    ar.center = Vector3::ZERO;
    ar.radius = 10.0;
    ar.start_angle = 0.0;
    ar.end_angle = PI;
    let ar_polys = project_exploded_entity_2d(&EntityType::Arc(ar), &iso);
    assert_eq!(ar_polys.len(), 1);
    assert!(!ar_polys[0].1);
    assert_eq!(ar_polys[0].0.len(), 25); // PI / (PI/24) = 24 steps + 1 endpoint
}
