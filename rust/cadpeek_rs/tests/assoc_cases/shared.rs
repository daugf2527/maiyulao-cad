use super::*;
use acadrust::{
    entities::{
        hatch::{BoundaryEdge, BoundaryPath, LineEdge},
        Hatch,
    },
    Vector2,
};

fn rooms(skew: f64) -> (CadDocument, Handle, [Handle; 2], [Handle; 3]) {
    let (mut doc, lines, first, dims) = super::chain::box_with_dimensions();
    let mut path = BoundaryPath::external();
    for (i, (x, y, u, v)) in [
        (0., 0., 0., 80.),
        (0., 80., -100., 80. + skew),
        (-100., 80. + skew, -100., 0.),
        (-100., 0., 0., 0.),
    ]
    .into_iter()
    .enumerate()
    {
        let h = if i == 0 {
            lines[0]
        } else {
            doc.add_entity(EntityType::Line(Line::from_coords(x, y, 0., u, v, 0.)))
                .unwrap()
        };
        path.boundary_handles.push(h);
        path.add_edge(BoundaryEdge::Line(LineEdge {
            start: Vector2::new(x, y),
            end: Vector2::new(u, v),
        }));
    }
    path.boundary_handles.rotate_left(2);
    let refs = path.boundary_handles.clone();
    let mut fill = Hatch::solid();
    fill.is_associative = true;
    fill.paths.push(path);
    fill.seed_points.push(Vector2::new(-50., 40.));
    let second = doc.add_entity(EntityType::Hatch(Box::new(fill))).unwrap();
    for h in refs {
        doc.get_entity_mut(h)
            .unwrap()
            .common_mut()
            .reactors
            .push(second);
    }
    (doc, lines[0], [first, second], dims)
}

fn shift(h: Handle, x: f64) -> Value {
    let mut item = move_line(h, [x, 0.]);
    item["on_association"] = json!("reconnect");
    json!([item])
}

#[test]
fn shared_wall_reconnect_updates_both_rooms_and_dimensions_then_restores() {
    let (d, h, rooms, dims) = rooms(0.);
    let t = tempfile::tempdir().unwrap();
    let src = t.path().join("input.dwg");
    let mid = t.path().join("shift.dwg");
    let back = t.path().join("restore.dwg");
    DwgWriter::write_to_file(&src, &d).unwrap();
    let original = DwgReader::from_file(&src).unwrap().read().unwrap();
    let result = edit(&src, &mid, shift(h, 25.)).unwrap();
    assert_eq!(result["impact"]["modified"].as_array().unwrap().len(), 9);
    let saved = DwgReader::from_file(&mid).unwrap().read().unwrap();
    for id in rooms {
        let Some(EntityType::Hatch(fill)) = saved.get_entity(id) else {
            panic!()
        };
        assert!(fill.is_associative);
        assert!(fill.paths[0].boundary_handles.contains(&h));
        let xs: Vec<_> = fill.paths[0]
            .edges
            .iter()
            .map(|e| {
                let BoundaryEdge::Line(l) = e else { panic!() };
                l.start.x
            })
            .collect();
        assert_eq!(xs.iter().filter(|&&x| x == 25.).count(), 2);
        assert_eq!(
            xs.iter()
                .filter(|&&x| x == if id == rooms[0] { 100. } else { -100. })
                .count(),
            2
        );
    }
    for (i, dim) in dims.into_iter().enumerate() {
        let Some(EntityType::Dimension(d)) = saved.get_entity(dim) else {
            panic!()
        };
        let Dimension::Aligned(d) = d.as_ref() else {
            panic!()
        };
        assert_eq!(
            d.second_point.x - d.first_point.x,
            if i == 2 { 50. } else { 75. }
        );
    }
    edit(&mid, &back, shift(h, -25.)).unwrap();
    let restored = DwgReader::from_file(&back).unwrap().read().unwrap();
    for e in original.entities() {
        assert_eq!(restored.get_entity(e.common().handle), Some(e));
    }
}

#[test]
fn conflicting_shared_corner_or_seed_crossing_aborts_both_rooms() {
    let t = tempfile::tempdir().unwrap();
    for (skew, x) in [(20., 25.), (0., -60.)] {
        let (d, h, _, _) = rooms(skew);
        let src = t.path().join(format!("room{skew}.dwg"));
        let out = t.path().join("rejected.dwg");
        DwgWriter::write_to_file(&src, &d).unwrap();
        let raw = std::fs::read(&src).unwrap();
        let err = edit(&src, &out, shift(h, x)).unwrap_err();
        assert!(
            err.contains(if skew == 0. {
                "seed crossed"
            } else {
                "conflicting HATCH support positions"
            }),
            "{err}"
        );
        assert!(!out.exists());
        assert_eq!(raw, std::fs::read(&src).unwrap());
    }
}
