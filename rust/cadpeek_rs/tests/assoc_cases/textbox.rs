use super::*;
use acadrust::entities::{hatch::BoundaryPathFlags as Flags, Text};

fn fixture() -> (CadDocument, Handle, Handle, Handle) {
    let (mut doc, driver, hatch) = super::super::relink::rectangle();
    let mut text = Text::with_value("A", Vector3::new(42., 1., 0.));
    text.common.reactors.push(hatch);
    let source = doc.add_entity(EntityType::Text(Box::new(text))).unwrap();
    let mut path = BoundaryPath::with_flags(Flags::from_bits(
        Flags::EXTERNAL.bits() | Flags::TEXTBOX.bits(),
    ));
    path.boundary_handles.push(source);
    for (x, y, u, v) in [
        (40., -2., 45., -2.),
        (45., -2., 45., 4.),
        (45., 4., 40., 4.),
        (40., 4., 40., -2.),
    ] {
        path.add_edge(BoundaryEdge::Line(LineEdge {
            start: Vector2::new(x, y),
            end: Vector2::new(u, v),
        }));
    }
    let Some(EntityType::Hatch(fill)) = doc.get_entity_mut(hatch) else {
        panic!()
    };
    fill.paths.push(path);
    (doc, driver, hatch, source)
}

fn shift(driver: Handle, dy: f64) -> Value {
    let mut op = move_line(driver, [0., dy]);
    op["on_association"] = json!("reconnect");
    json!([op])
}

#[test]
fn stationary_textbox_keeps_its_crossings_and_source_across_saves() {
    let (doc, driver, hatch, text) = fixture();
    let dir = tempfile::tempdir().unwrap();
    let mut src = dir.path().join("in.dwg");
    DwgWriter::write_to_file(&src, &doc).unwrap();
    let before = DwgReader::from_file(&src).unwrap().read().unwrap();
    let Some(EntityType::Hatch(old)) = before.get_entity(hatch) else {
        panic!()
    };
    for (file, dy) in [("a.dwg", 1.), ("b.dwg", -1.)] {
        let out = dir.path().join(file);
        edit(&src, &out, shift(driver, dy)).unwrap();
        let next = DwgReader::from_file(&out).unwrap().read().unwrap();
        let Some(EntityType::Hatch(fill)) = next.get_entity(hatch) else {
            panic!()
        };
        assert_eq!(fill.paths.len(), 2);
        assert_eq!(fill.paths[1], old.paths[1]);
        assert_eq!(next.get_entity(text), before.get_entity(text));
        assert_eq!(fill.seed_points, old.seed_points);
        src = out;
    }
}

#[test]
fn textbox_rejects_lost_crossings_tangency_bad_flags_and_broken_links() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("reject.dwg");
    for (i, dy) in [5., 4., 1., 1., 1.].into_iter().enumerate() {
        let (mut doc, driver, hatch, text) = fixture();
        let Some(EntityType::Hatch(fill)) = doc.get_entity_mut(hatch) else {
            panic!()
        };
        let wrong = fill.paths[0].boundary_handles[0];
        let path = &mut fill.paths[1];
        match i {
            2 => path.flags = Flags::from_bits(path.flags.bits() | Flags::NOT_CLOSED.bits()),
            3 => doc
                .get_entity_mut(text)
                .unwrap()
                .common_mut()
                .reactors
                .push(hatch),
            4 => path.boundary_handles = vec![wrong],
            _ => (),
        }
        let src = dir.path().join(format!("{i}.dwg"));
        DwgWriter::write_to_file(&src, &doc).unwrap();
        if i == 3 {
            let read = DwgReader::from_file(&src).unwrap().read().unwrap();
            assert_eq!(
                read.get_entity(text).unwrap().common().reactors,
                [hatch, hatch]
            );
        }
        assert!(edit(&src, &out, shift(driver, dy)).is_err(), "case {i}");
        assert!(!out.exists());
    }
}
