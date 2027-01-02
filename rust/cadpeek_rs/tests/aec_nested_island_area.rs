//! #1065: an island belongs to a child only if none of it occupies the parent room.
use _rust_core::domains::aec_rooms::extract_virtual_rooms_from_doc;
use acadrust::entities::{LwPolyline, Text};
use acadrust::{CadDocument, EntityType, Vector2, Vector3};

fn rooms(column: Option<(f64, f64)>, notch: bool) -> Vec<(f64, usize)> {
    rooms_at(column, notch, (4700., 5300.), 0., 1.)
}

fn rooms_at(
    column: Option<(f64, f64)>,
    notch: bool,
    vertical: (f64, f64),
    offset: f64,
    scale: f64,
) -> Vec<(f64, usize)> {
    let mut doc = CadDocument::new();
    doc.header.insertion_units = if scale == 1. { 4 } else { 6 };
    let coord = |x: f64| offset + scale * x;
    let mut rect = |layer: &str, left, right, bottom, top| {
        let mut points = vec![Vector2::new(left, bottom), Vector2::new(right, bottom)];
        if notch && layer == "WALL" && left > 0. {
            // The outer wall returns to x=6000, the inner wall to x=5800.
            let d = 3000. - left;
            points.extend([
                Vector2::new(right, 4400. + d),
                Vector2::new(5800. + d, 4400. + d),
                Vector2::new(5800. + d, 5600. - d),
                Vector2::new(right, 5600. - d),
            ]);
        }
        points.extend([Vector2::new(right, top), Vector2::new(left, top)]);
        let mut pl = LwPolyline::from_points(
            points
                .into_iter()
                .map(|v| Vector2::new(coord(v.x), coord(v.y)))
                .collect(),
        );
        pl.is_closed = true;
        pl.common.layer = layer.into();
        doc.add_entity(EntityType::LwPolyline(pl)).unwrap();
    };
    for (lo, hi) in [
        (-200., 10200.),
        (0., 10000.),
        (2800., 7200.),
        (3000., 7000.),
    ] {
        rect("WALL", lo, hi, lo, hi);
    }
    if let Some((left, right)) = column {
        rect("S-COL", left, right, vertical.0, vertical.1);
    }
    for (name, x) in [("OFFICE", 1500.), ("STORE", 5000.)] {
        let text = Text::with_value(name, Vector3::new(coord(x), coord(5000.), 0.))
            .with_height(150. * scale);
        doc.add_entity(EntityType::Text(Box::new(text))).unwrap();
    }
    let result = extract_virtual_rooms_from_doc(&doc, "nested.dxf", "Model", false, None).unwrap();
    assert!(!result.degradation.degraded, "{:?}", result.degradation);
    assert_eq!(result.virtual_rooms.len(), 2);
    for room in &result.virtual_rooms {
        let evidence = room.area_evidence.as_ref().unwrap();
        assert_eq!(evidence.replay().polygons, room.net_polygons);
        evidence.verify_island_inputs().unwrap();
    }
    let mut sizes: Vec<_> = result
        .virtual_rooms
        .iter()
        .map(|r| (r.area_m2.unwrap(), r.subtracted_islands))
        .collect();
    sizes.sort_by(|a, b| b.0.total_cmp(&a.0));
    sizes
}

#[test]
fn crossing_column_is_subtracted_on_both_sides_of_the_wall() {
    let clear = rooms(None, false);
    let shared = rooms(Some((2600., 3800.)), false);
    // The center lies in STORE, but the column protrudes 200 mm into OFFICE.
    assert!(
        (clear[0].0 - shared[0].0 - 0.12).abs() < 1e-6,
        "{clear:?} vs {shared:?}"
    );
    assert!(
        (clear[1].0 - shared[1].0 - 0.48).abs() < 1e-6,
        "{clear:?} vs {shared:?}"
    );
}

#[test]
fn flush_or_enclosed_column_is_not_a_second_clip_in_the_parent() {
    let clear = rooms(None, false);
    for left in [2800., 3100.] {
        let enclosed = rooms(Some((left, 3800.)), false);
        assert_eq!(clear[0], enclosed[0], "{enclosed:?}");
        let loss = (3800. - left.max(3000.)) * 600. / 1e6;
        assert!((clear[1].0 - enclosed[1].0 - loss).abs() < 1e-6);
    }
}

#[test]
fn inside_child_bbox_does_not_mean_inside_a_concave_child() {
    let clear = rooms(None, true);
    let shared = rooms(Some((4800., 6600.)), true);
    assert!(
        (clear[0].0 - shared[0].0 - 0.36).abs() < 1e-6,
        "{clear:?} vs {shared:?}"
    );
    assert!(
        (clear[1].0 - shared[1].0 - 0.60).abs() < 1e-6,
        "{clear:?} vs {shared:?}"
    );
}

#[test]
fn clipped_piece_must_also_be_entirely_owned_by_the_child() {
    let clear = rooms(None, false);
    // Keep the default 4 m2 eligibility limit: 4.08 m2 is ignored, 3.9 m2 is clipped.
    assert_eq!(rooms(Some((-200., 6600.)), false), clear);
    let shared = rooms(Some((-100., 6400.)), false);
    assert!(
        (clear[0].0 - shared[0].0 - 1.68).abs() < 1e-6,
        "{clear:?} vs {shared:?}"
    );
    assert!(
        (clear[1].0 - shared[1].0 - 2.04).abs() < 1e-6,
        "{clear:?} vs {shared:?}"
    );
}

#[test]
fn edges_cross_a_recess_even_with_all_column_vertices_inside_the_child() {
    for (offset, scale) in [(0., 1.), (1e8, 1.), (0., 0.001)] {
        let shared = rooms_at(Some((4800., 6600.)), true, (4300., 5700.), offset, scale);
        let clear = rooms_at(None, true, (4300., 5700.), offset, scale);
        // The notch is 800 mm high outside and 1200 mm high inside the wall.
        assert!(
            (clear[0].0 - shared[0].0 - 0.48).abs() < 1e-6,
            "{clear:?} vs {shared:?}"
        );
        assert!(
            (clear[1].0 - shared[1].0 - 1.56).abs() < 1e-6,
            "{clear:?} vs {shared:?}"
        );
    }
}
