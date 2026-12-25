use super::*;
use acadrust::{
    entities::{
        hatch::{BoundaryEdge, BoundaryPath, PolylineEdge},
        Circle, Hatch,
    },
    Vector2,
};

fn islands() -> (CadDocument, Handle, Handle) {
    let mut doc = CadDocument::new();
    let mut hatch = Hatch::solid();
    hatch.is_associative = true;
    let circles = [0., 10., 20.].map(|x| {
        let handle = doc
            .add_entity(EntityType::Circle(Circle::from_coords(x, 0., 0., 2.)))
            .unwrap();
        let mut path = BoundaryPath::external();
        path.flags.set_derived(true);
        let mut edge = PolylineEdge::new(vec![], true);
        for v in [x - 2., x + 2.] {
            edge.add_vertex(Vector2::new(v, 0.), 1.);
        }
        path.add_edge(BoundaryEdge::Polyline(edge));
        path.boundary_handles.push(handle);
        hatch.add_path(path);
        handle
    });
    hatch.seed_points = [10., 20., 0.5].map(|x| Vector2::new(x, 0.25)).to_vec();
    let h = doc.add_entity(EntityType::Hatch(Box::new(hatch))).unwrap();
    for b in circles {
        doc.get_entity_mut(b).unwrap().common_mut().reactors.push(h);
    }
    (doc, h, circles[0])
}

fn shift(c: Handle, dx: f64) -> Value {
    json!([{"op":"move","handle_hex":format!("{:X}",c.value()),"etype":"CIRCLE","delta":[dx,0.]}])
}

#[test]
fn derived_islands_keep_valid_picks_and_carry_only_the_displaced_one() {
    let dir = tempfile::tempdir().unwrap();
    let (doc, id, c) = islands();
    let mut src = dir.path().join("in.dwg");
    DwgWriter::write_to_file(&src, &doc).unwrap();
    let original = DwgReader::from_file(&src).unwrap().read().unwrap();
    let EntityType::Hatch(before) = original.get_entity(id).unwrap() else {
        panic!()
    };
    for (i, (dx, pick)) in [(-8., -7.5), (8., 0.5), (1., 0.5)].into_iter().enumerate() {
        let out = dir.path().join(format!("out{i}.dwg"));
        edit(&src, &out, shift(c, dx)).unwrap();
        let saved = DwgReader::from_file(&out).unwrap().read().unwrap();
        let EntityType::Hatch(h) = saved.get_entity(id).unwrap() else {
            panic!()
        };
        let mut expected = before.seed_points.clone();
        expected[2].x = pick;
        assert_eq!(h.seed_points, expected);
        assert_eq!(h.paths[1..], before.paths[1..]);
        assert_eq!(h.paths[0].boundary_handles, vec![c]);
        assert!(h.is_associative);
        assert!(saved.get_entity(c).unwrap().common().reactors.contains(&id));
        if i == 1 {
            assert_eq!(h.paths, before.paths);
        }
        src = out;
    }
}

#[test]
fn displaced_pick_requires_unique_independent_derived_islands() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("in.dwg");
    let out = dir.path().join("out.dwg");
    for case in 0..5 {
        let (mut doc, id, c) = islands();
        let EntityType::Hatch(h) = doc.get_entity_mut(id).unwrap() else {
            panic!()
        };
        match case {
            0 => {
                h.seed_points.remove(0);
            }
            1 => h.seed_points[0] = Vector2::new(0., 1.),
            2 => h.seed_points[0] = Vector2::new(12., 0.),
            3 => h.paths[1].flags.set_derived(false),
            _ => {}
        }
        DwgWriter::write_to_file(&src, &doc).unwrap();
        let dx = if case == 4 { 6. } else { -8. };
        assert!(edit(&src, &out, shift(c, dx)).is_err(), "case {case}");
        assert!(!out.exists());
    }
}

#[test]
fn picked_diameter_accepts_only_adjacent_rounding_and_keeps_untouched_vertices() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("in.dwg");
    let out = dir.path().join("out.dwg");
    for stale in [true, false] {
        let (mut doc, id, c) = islands();
        let EntityType::Hatch(h) = doc.get_entity_mut(id).unwrap() else {
            panic!()
        };
        for path in &mut h.paths {
            let BoundaryEdge::Polyline(edge) = &mut path.edges[0] else {
                panic!()
            };
            let x = &mut edge.vertices[1].x;
            *x = x.next_up();
            if stale {
                *x = x.next_up();
            }
        }
        let untouched = h.paths[1..].to_vec();
        DwgWriter::write_to_file(&src, &doc).unwrap();
        let result = edit(&src, &out, shift(c, -8.));
        if stale {
            assert!(result.is_err());
            assert!(!out.exists());
        } else {
            result.unwrap();
            let saved = DwgReader::from_file(&out).unwrap().read().unwrap();
            let EntityType::Hatch(h) = saved.get_entity(id).unwrap() else {
                panic!()
            };
            assert_eq!(h.paths[1..], untouched);
        }
    }
}
