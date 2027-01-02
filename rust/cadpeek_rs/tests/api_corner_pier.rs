use _rust_core::domains::aec_rooms::{extract_virtual_rooms_from_doc, VirtualRoomsReport};
use acadrust::{
    entities::{Line, Text},
    CadDocument, EntityType, Vector3,
};

fn rooms(pier: f64, capped: bool, width: f64, reverse: bool) -> VirtualRoomsReport {
    let mut doc = CadDocument::new();
    doc.header.insertion_units = 4;
    let mut wall = |x0, y0, x1, y1| {
        let mut seg = if reverse {
            Line::from_coords(x1, y1, 0., x0, y0, 0.)
        } else {
            Line::from_coords(x0, y0, 0., x1, y1, 0.)
        };
        seg.common.layer = "WALL".into();
        doc.add_entity(EntityType::Line(seg)).unwrap();
    };
    for off in [0., 240.] {
        let (l, r, b, t) = (-off, 12000. + off, -off, 6000. + off);
        wall(l, b, r, b);
        wall(r, b, r, t);
        wall(r, t, l, t);
        wall(l, t, l, b);
    }
    let upper = pier + width;
    for x in [6000., 6200.] {
        wall(x, 0., x, pier);
        wall(x, upper, x, 6000.);
    }
    if capped {
        wall(6000., pier, 6200., pier);
    }
    wall(6000., upper, 6200., upper);
    for (name, x) in [("OFFICE", 2500.), ("MEETING", 8500.)] {
        let label = Text::with_value(name, Vector3::new(x, 3000., 0.)).with_height(250.);
        doc.add_entity(EntityType::Text(Box::new(label))).unwrap();
    }
    extract_virtual_rooms_from_doc(&doc, "corner.dxf", "Model", false, None).unwrap()
}

#[test]
fn sealing_a_corner_pier_preserves_the_two_rooms() {
    for (pier, capped, reverse) in [
        (100., true, false),
        (120., true, true),
        (150., true, false),
        (120., false, false),
        (240., true, false),
        (2550., true, false),
    ] {
        let report = rooms(pier, capped, 900., reverse);
        let found = &report.virtual_rooms;
        assert_eq!(found.len(), 2, "pier={pier}, capped={capped}");
        for (name, expected) in [("OFFICE", 36.), ("MEETING", 34.8)] {
            let room = found
                .iter()
                .find(|r| r.name.as_deref() == Some(name))
                .unwrap();
            assert!((room.area_m2.unwrap() - expected).abs() < 0.001);
        }
        assert!(report.virtual_bridges_inserted > 0);
    }
    // A broad break is still an open space, regardless of the end caps.
    let open = rooms(120., true, 3800., false);
    assert_eq!(open.virtual_rooms.len(), 1);
    assert_eq!(open.virtual_bridges_inserted, 0);
}
