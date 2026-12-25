use super::*;
use acadrust::{
    entities::hatch::{BoundaryEdge, BoundaryPath, PolylineEdge},
    Vector2,
};

// Two rooms use a single roof and a single crossbar. The roof cuts have
// identical X but differ in Y by one representable step. The crossbar
// is slightly oblique, although both picks lie on its finite span.
fn roof(swap: bool) -> (CadDocument, Handle, Handle) {
    let y = 50_f64;
    let (mut doc, ids, owner) = reconnect::linked(
        &[(0., 0.), (100., 0.), (100., y.next_down()), (0., y)],
        true,
    );
    for (index, a, b) in [
        (0, (0., 0.), (200., 0.)),
        (1, (100_f64.next_up(), -20.), (100., 80.)),
        (2, (0., y), (200., y)),
    ] {
        let Some(EntityType::Line(line)) = doc.get_entity_mut(ids[index]) else {
            panic!()
        };
        line.start = Vector3::new(a.0, a.1, 0.);
        line.end = Vector3::new(b.0, b.1, 0.);
    }
    let mut far = Line::from_coords(200., 0., 0., 200., y, 0.);
    far.common.reactors.push(owner);
    let right = doc.add_entity(EntityType::Line(far)).unwrap();
    let mut second = BoundaryPath::external();
    second.boundary_handles = vec![right, ids[0], ids[2], ids[1]];
    second.add_edge(BoundaryEdge::Polyline(PolylineEdge::new(
        [(100., 0.), (200., 0.), (200., y), (100., y)]
            .map(|(x, y)| Vector2::new(x, y))
            .to_vec(),
        true,
    )));
    let Some(EntityType::Hatch(fill)) = doc.get_entity_mut(owner) else {
        panic!()
    };
    fill.paths.push(second);
    fill.seed_points.push(Vector2::new(150., 20.));
    if swap {
        fill.paths.reverse();
    }
    (doc, ids[2], owner)
}

fn request(h: Handle, dy: f64) -> Value {
    let mut op = move_line(h, [0., dy]);
    op["on_association"] = json!("reconnect");
    json!([op])
}

#[test]
fn adjacent_roof_picks_survive_reopen_in_either_path_order() {
    for swap in [false, true] {
        let (doc, line, owner) = roof(swap);
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("in.dwg");
        let out = dir.path().join("out.dwg");
        let back = dir.path().join("back.dwg");
        DwgWriter::write_to_file(&src, &doc).unwrap();
        let before = DwgReader::from_file(&src).unwrap().read().unwrap();
        edit(&src, &out, request(line, 0.5)).unwrap();
        let saved = DwgReader::from_file(&out).unwrap().read().unwrap();
        let Some(EntityType::Hatch(fill)) = saved.get_entity(owner) else {
            panic!()
        };
        assert_eq!(fill.paths.len(), 2);
        let y = 50.5_f64;
        for (path, top) in fill.paths.iter().zip(if swap {
            [y, y.next_down()]
        } else {
            [y.next_down(), y]
        }) {
            let [BoundaryEdge::Polyline(poly)] = path.edges.as_slice() else {
                panic!()
            };
            assert!(poly.vertices.contains(&Vector3::new(100., top, 0.)));
        }
        edit(&out, &back, request(line, -0.5)).unwrap();
        let restored = DwgReader::from_file(&back).unwrap().read().unwrap();
        for entity in before.entities() {
            assert_eq!(restored.get_entity(entity.common().handle), Some(entity));
        }
    }
}

#[test]
fn rejects_displacement_that_collapses_picks_or_loses_transverse_motion() {
    let (doc, line, _) = roof(false);
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("in.dwg");
    let out = dir.path().join("out.dwg");
    DwgWriter::write_to_file(&src, &doc).unwrap();
    let before = std::fs::read(&src).unwrap();
    assert_eq!(50_f64.next_down() + 20., 70.);
    let lost = (50_f64.next_up() - 50.) / 2.;
    assert_eq!(50. + lost, 50.);
    for (dy, reason) in [
        (20., "conflicting HATCH support positions"),
        (lost, "unrepresentable HATCH displacement"),
    ] {
        let err = edit(&src, &out, request(line, dy)).unwrap_err();
        assert!(err.contains(reason), "{err}");
        assert!(!out.exists());
        assert_eq!(std::fs::read(&src).unwrap(), before);
    }
}
