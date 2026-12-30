//! Compare native closed column curves with the existing bulge-island path.
use _rust_core::domains::aec_rooms::{extract_virtual_rooms_from_doc, VirtualRoom};
use acadrust::entities::{Circle, Ellipse, LwPolyline, LwVertex, Spline, Text};
use acadrust::{CadDocument, EntityType, Vector2, Vector3};
use std::f64::consts::{PI, TAU};

fn office() -> CadDocument {
    let mut doc = CadDocument::new();
    doc.header.insertion_units = 4;
    for (lo, hi) in [(0., 10000.), (-200., 10200.)] {
        let mut wall = LwPolyline::new();
        wall.common.layer = "WALL".into();
        wall.is_closed = true;
        for (x, y) in [(lo, lo), (hi, lo), (hi, hi), (lo, hi)] {
            wall.vertices.push(LwVertex::new(Vector2::new(x, y)));
        }
        doc.add_entity(EntityType::LwPolyline(wall)).unwrap();
    }
    let label = Text::with_value("OFFICE", Vector3::new(5000., 5000., 0.)).with_height(250.);
    doc.add_entity(EntityType::Text(Box::new(label))).unwrap();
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
        doc.add_entity(EntityType::Ellipse(Box::new(ellipse))).unwrap();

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
        doc.add_entity(EntityType::Spline(Box::new(spline))).unwrap();
        let area = measure(&doc, count).area_m2.unwrap();
        let expected = if count == 0 {
            100.
        } else {
            100. - PI * 0.6 * 0.3 - 0.36
        };
        assert!((area - expected).abs() < 0.003, "{layer} {closed}: {area}");
    }
}
