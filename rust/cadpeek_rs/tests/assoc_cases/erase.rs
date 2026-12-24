use super::{edit, move_line, pair};
use acadrust::{
    entities::{
        hatch::{BoundaryEdge, BoundaryPath, BoundaryPathFlags, PolylineEdge},
        Hatch, Line,
    },
    objects::DimensionOsnap,
    CadDocument, DwgReader, DwgWriter, EntityType, Handle, Vector2,
};
use serde_json::{json, Value};

fn erase(line: Handle) -> Value {
    json!({"op":"delete","etype":"LINE","handle_hex":format!("{:X}",line.value()),"on_association":"detach"})
}

#[test]
fn explicit_detach_keeps_dimension_and_display_without_dangling_objects() {
    let dir = tempfile::tempdir().unwrap();
    let (doc, line, dim) = pair();
    let source = dir.path().join("source.dwg");
    let out = dir.path().join("out.dwg");
    DwgWriter::write_to_file(&source, &doc).unwrap();
    let original = DwgReader::from_file(&source).unwrap().read().unwrap();
    let dict = original
        .get_entity(dim)
        .unwrap()
        .common()
        .xdictionary_handle
        .unwrap();
    let assoc = original.get_entity(line).unwrap().common().reactors[0];
    let response = edit(&source, &out, json!([erase(line)])).unwrap();
    assert_eq!(response["detached_association"]["etype"], "DIMENSION");
    assert_eq!(response["associations_updated"], true);
    let read = DwgReader::from_file(&out).unwrap().read().unwrap();
    assert!(read.get_entity(line).is_none());
    assert!(!read.objects.contains_key(&assoc));
    assert!(!read.objects.contains_key(&dict));
    let Some(EntityType::Dimension(after)) = read.get_entity(dim) else {
        panic!()
    };
    let Some(EntityType::Dimension(before)) = original.get_entity(dim) else {
        panic!()
    };
    assert!(after.base().common.xdictionary_handle.is_none());
    assert!(after.base().common.reactors.is_empty());
    assert_eq!(before.measurement(), after.measurement());
    assert_eq!(before.base().block_name, after.base().block_name);
    let members = &original
        .block_records
        .get(&before.base().block_name)
        .unwrap()
        .entity_handles;
    assert_eq!(
        &read
            .block_records
            .get(&after.base().block_name)
            .unwrap()
            .entity_handles,
        members
    );
}

#[test]
fn explicit_detach_refuses_secondary_support_and_mixed_batch() {
    let dir = tempfile::tempdir().unwrap();
    let (mut doc, line, dim) = pair();
    let other = doc
        .add_entity(EntityType::Line(Line::from_coords(
            100., 0., 0., 100., 100., 0.,
        )))
        .unwrap();
    doc.associate_dimension_point(dim, 1, other, DimensionOsnap::Start)
        .unwrap();
    let source = dir.path().join("source.dwg");
    let out = dir.path().join("out.dwg");
    DwgWriter::write_to_file(&source, &doc).unwrap();
    for ops in [
        json!([erase(line)]),
        json!([erase(line), move_line(other, [3., 2.])]),
    ] {
        assert!(edit(&source, &out, ops).is_err());
        assert!(!out.exists());
    }
}

#[test]
fn explicit_detach_freezes_loop_and_releases_remaining_supports() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source.dwg");
    let out = dir.path().join("out.dwg");
    let mut doc = CadDocument::new();
    let points = [(0., 0.), (10., 0.), (0., 10.)];
    let mut members = Vec::new();
    for (&(x, y), &(u, v)) in points.iter().zip(points.iter().cycle().skip(1)) {
        members.push(
            doc.add_entity(EntityType::Line(Line::from_coords(x, y, 0., u, v, 0.)))
                .unwrap(),
        );
    }
    let mut hatch = Hatch::solid();
    hatch.is_associative = true;
    let mut path = BoundaryPath::with_flags(BoundaryPathFlags::POLYLINE);
    path.flags.set_external(true);
    path.add_edge(BoundaryEdge::Polyline(PolylineEdge::new(
        points.iter().map(|&(x, y)| Vector2::new(x, y)).collect(),
        true,
    )));
    path.boundary_handles = members.clone();
    hatch.add_path(path);
    let id = doc.add_entity(EntityType::Hatch(Box::new(hatch))).unwrap();
    for &member in &members {
        doc.get_entity_mut(member)
            .unwrap()
            .common_mut()
            .reactors
            .push(id);
    }
    DwgWriter::write_to_file(&source, &doc).unwrap();
    let original = DwgReader::from_file(&source).unwrap().read().unwrap();
    let mut op = erase(members[0]);
    op["on_association"] = json!("reject");
    assert!(edit(&source, &out, json!([op])).is_err());
    assert!(!out.exists());
    let response = edit(&source, &out, json!([erase(members[0])])).unwrap();
    assert_eq!(response["detached_association"]["etype"], "HATCH");
    let read = DwgReader::from_file(&out).unwrap().read().unwrap();
    assert!(read.get_entity(members[0]).is_none());
    let Some(EntityType::Hatch(old)) = original.get_entity(id) else {
        panic!()
    };
    let Some(EntityType::Hatch(saved)) = read.get_entity(id) else {
        panic!()
    };
    assert!(!saved.is_associative);
    assert_eq!(old.paths[0].edges, saved.paths[0].edges);
    assert!(saved.paths[0].boundary_handles.is_empty());
    for &member in &members[1..] {
        assert!(read
            .get_entity(member)
            .unwrap()
            .common()
            .reactors
            .is_empty());
    }
}
