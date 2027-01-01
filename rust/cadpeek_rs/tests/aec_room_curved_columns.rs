//! Compare native closed column curves with the existing bulge-island path.
use _rust_core::domains::aec_rooms::{extract_virtual_rooms_from_doc, VirtualRoom};
use acadrust::entities::{Circle, Ellipse, LwPolyline, LwVertex, Spline, Text};
use acadrust::{CadDocument, EntityType, Vector2, Vector3};
use std::f64::consts::{PI, TAU};

fn office() -> CadDocument {
    office_at(0., 1., 4)
}

fn office_at(origin: f64, scale: f64, units: i16) -> CadDocument {
    let mut doc = CadDocument::new();
    doc.header.insertion_units = units;
    for (lo, hi) in [(0., 10000.), (-200., 10200.)] {
        let mut wall = LwPolyline::new();
        wall.common.layer = "WALL".into();
        wall.is_closed = true;
        for (x, y) in [(lo, lo), (hi, lo), (hi, hi), (lo, hi)] {
            wall.vertices.push(LwVertex::new(Vector2::new(
                origin + x * scale,
                origin + y * scale,
            )));
        }
        doc.add_entity(EntityType::LwPolyline(wall)).unwrap();
    }
    let mid = origin + 5000. * scale;
    let label = Text::with_value("OFFICE", Vector3::new(mid, mid, 0.)).with_height(250. * scale);
    doc.add_entity(EntityType::Text(label)).unwrap();
    doc
}

fn measure(doc: &CadDocument, count: usize) -> VirtualRoom {
    let mut report =
        extract_virtual_rooms_from_doc(doc, "office.dxf", "Model", false, None).unwrap();
    assert!(!report.degradation.degraded, "{:?}", report.degradation);
    assert_eq!(report.virtual_rooms.len(), 1);
    let room = report.virtual_rooms.pop().unwrap();
    assert_eq!(
        room.subtracted_islands, count,
        "net area {:?}",
        room.area_m2
    );
    assert_eq!(room.holes.len(), count);
    assert!((room.gross_area_cad - 100_000_000.).abs() < 1.);
    room
}

#[test]
fn four_circles_match_their_closed_bulge_equivalents() {
    let mut circles = office();
    let mut bulges = office();
    for (x, y) in [
        (2000., 2000.),
        (8000., 2000.),
        (2000., 8000.),
        (8000., 8000.),
    ] {
        let mut circle = Circle::from_coords(x, y, 0., 300.);
        circle.common.layer = "S-COL".into();
        circles.add_entity(EntityType::Circle(circle)).unwrap();

        let mut poly = LwPolyline::new();
        poly.common.layer = "S-COL".into();
        poly.is_closed = true;
        for dx in [-300., 300.] {
            let mut vertex = LwVertex::new(Vector2::new(x + dx, y));
            vertex.bulge = 1.;
            poly.vertices.push(vertex);
        }
        bulges.add_entity(EntityType::LwPolyline(poly)).unwrap();
    }
    // Ignore a fixture and columns outside the default 0.02–4 m² island range.
    for (x, radius, layer) in [
        (2000., 300., "FURNITURE"),
        (5000., 50., "S-COL"),
        (8000., 1200., "S-COL"),
    ] {
        let mut other = Circle::from_coords(x, 5000., 0., radius);
        other.common.layer = layer.into();
        circles.add_entity(EntityType::Circle(other)).unwrap();
    }
    let reference = measure(&bulges, 4).area_m2.unwrap();
    let area = measure(&circles, 4).area_m2.unwrap();
    // The overlay uses sampled rings and the report rounds to 0.001 m².
    assert!(
        (area - (100. - 4. * PI * 0.3_f64.powi(2))).abs() < 0.004,
        "{area}"
    );
    assert_eq!(area, reference);
}

#[test]
fn only_closed_curves_on_column_layers_are_obstacles() {
    for (layer, closed, count) in [
        ("S-COL", true, 2),
        ("S-COL", false, 0),
        ("FURNITURE", true, 0),
    ] {
        let mut doc = office();
        let mut ellipse = Ellipse::from_center_axes(
            Vector3::new(2000., 3000., 0.),
            Vector3::new(600., 0., 0.),
            0.5,
        );
        ellipse.common.layer = layer.into();
        ellipse.end_parameter = if closed { TAU } else { PI };
        doc.add_entity(EntityType::Ellipse(ellipse)).unwrap();

        let corners = [
            (6000., 6000.),
            (6600., 6000.),
            (6600., 6600.),
            (6000., 6600.),
        ];
        let mut controls = corners.map(|(x, y)| Vector3::new(x, y, 0.)).to_vec();
        if closed {
            controls.push(controls[0]);
        }
        let mut spline = Spline::from_control_points(1, controls);
        spline.common.layer = layer.into();
        spline.flags.closed = closed;
        doc.add_entity(EntityType::Spline(spline)).unwrap();
        let area = measure(&doc, count).area_m2.unwrap();
        let expected = if count == 0 {
            100.
        } else {
            100. - PI * 0.6 * 0.3 - 0.36
        };
        assert!((area - expected).abs() < 0.003, "{layer} {closed}: {area}");
    }
}

#[test]
fn wall_layer_column_rings_in_a_double_line_office_are_deducted_once() {
    // Columns drawn on the wall layer itself: 0.28 m² rings sit inside the island range,
    // so they are deducted once like the bulge polyline rings, never stitched in as
    // curved walls. 60 mm sleeves on the wall layer are ignored.
    for origin in [0., 1.0e7] {
        let mut circles = office_at(origin, 1., 4);
        let mut bulges = office_at(origin, 1., 4);
        for (x, y) in [(2000., 2000.), (8000., 2000.), (2000., 8000.), (8000., 8000.)] {
            let (x, y) = (origin + x, origin + y);
            let mut circle = Circle::from_coords(x, y, 0., 300.);
            circle.common.layer = "WALL".into();
            circles.add_entity(EntityType::Circle(circle)).unwrap();

            let mut poly = LwPolyline::new();
            poly.common.layer = "WALL".into();
            poly.is_closed = true;
            for dx in [-300., 300.] {
                let mut vertex = LwVertex::new(Vector2::new(x + dx, y));
                vertex.bulge = 1.;
                poly.vertices.push(vertex);
            }
            bulges.add_entity(EntityType::LwPolyline(poly)).unwrap();
        }
        for doc in [&mut circles, &mut bulges] {
            let mut sleeve = Circle::from_coords(origin + 5000., origin + 3000., 0., 60.);
            sleeve.common.layer = "WALL".into();
            doc.add_entity(EntityType::Circle(sleeve)).unwrap();
            let mut poly = LwPolyline::new();
            poly.common.layer = "WALL".into();
            poly.is_closed = true;
            for dx in [-60., 60.] {
                let mut vertex = LwVertex::new(Vector2::new(origin + 5000. + dx, origin + 7000.));
                vertex.bulge = 1.;
                poly.vertices.push(vertex);
            }
            doc.add_entity(EntityType::LwPolyline(poly)).unwrap();
        }
        let expected = 100. - 4. * PI * 0.3_f64.powi(2);
        for doc in [&circles, &bulges] {
            let area = measure(doc, 4).area_m2.unwrap();
            // Both rings are sampled at the wall width; the report rounds to 0.001 m².
            assert!((area - expected).abs() < 0.012, "{origin}: {area} vs {expected}");
        }
    }
}

fn add_column(doc: &mut CadDocument, x: f64, y: f64, side: f64) {
    let mut column = LwPolyline::new();
    column.common.layer = "S-COL".into();
    column.is_closed = true;
    for (dx, dy) in [(0., 0.), (side, 0.), (side, side), (0., side)] {
        column
            .vertices
            .push(LwVertex::new(Vector2::new(x + dx, y + dy)));
    }
    doc.add_entity(EntityType::LwPolyline(column))
        .expect("column");
}

#[test]
fn gross_follows_wall_notches_but_does_not_deduct_a_freestanding_column() {
    for (embedded, free) in [(2, true), (2, false), (0, true), (0, false)] {
        let mut doc = office();
        for i in 0..embedded {
            // 225 mm projects into the room. The other 425 mm is outside it.
            add_column(&mut doc, -425., 1700. + f64::from(i) * 4000., 650.);
        }
        if free {
            add_column(&mut doc, 7000., 7000., 600.);
        }
        let report = extract_virtual_rooms_from_doc(&doc, "notches.dxf", "Model", false, None)
            .expect("measure");
        assert!(!report.degradation.degraded, "{:?}", report.degradation);
        assert_eq!(report.virtual_rooms.len(), 1);
        let room = &report.virtual_rooms[0];
        let gross = 100_000_000. - f64::from(embedded) * 225. * 650.;
        let net = gross - if free { 600. * 600. } else { 0. };
        assert_eq!(room.holes.len(), usize::from(free));
        assert!((room.area_cad - net).abs() < 1., "net {}", room.area_cad);
        assert!(
            (room.gross_area_cad - gross).abs() < 1.,
            "gross {}",
            room.gross_area_cad
        );
        let contour = cad_kernel::geom2d::contour_signed_area(&room.vertices).abs();
        assert!((room.gross_area_cad - contour).abs() < 1.);
    }
}

#[test]
fn embedded_column_gross_tracks_translated_metre_and_millimetre_outlines() {
    for (origin, factor, units) in [(5.0e8, 1., 4), (2.0e5, 0.001, 6)] {
        let mut doc = office_at(origin, factor, units);
        add_column(
            &mut doc,
            origin - 300. * factor,
            origin + 1700. * factor,
            600. * factor,
        );
        let report = extract_virtual_rooms_from_doc(&doc, "offset.dxf", "Model", false, None)
            .expect("measure");
        assert_eq!(report.virtual_rooms.len(), 1);
        let room = &report.virtual_rooms[0];
        assert!(room.holes.is_empty());
        assert_eq!(room.gross_area_cad, room.area_cad);
        assert!((room.gross_area_cad - 99_820_000. * factor * factor).abs() < 0.01);
    }
}
