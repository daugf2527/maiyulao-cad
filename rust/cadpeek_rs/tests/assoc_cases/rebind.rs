use super::*;
use acadrust::{
    entities::{
        hatch::{BoundaryEdge, BoundaryPath, LineEdge},
        Hatch,
    },
    objects::{AssociativeData, ObjectType},
    Vector2,
};

fn request(a: Handle, b: Handle) -> Value {
    json!({
        "op":"delete","on_association":"rebind","etype":"LINE",
        "handle_hex":format!("{:X}",a.value()),"replacement_handle_hex":format!("{:X}",b.value())
    })
}

fn support(doc: &mut CadDocument, start: f64, end: f64) -> Handle {
    doc.add_entity(EntityType::Line(Line::from_coords(
        start, 0., 0., end, 0., 0.,
    )))
    .unwrap()
}

fn refs(doc: &CadDocument, id: Handle) -> [Handle; 2] {
    let ObjectType::Associative(obj) = doc.objects.get(&id).unwrap() else {
        panic!()
    };
    let AssociativeData::DimensionAssociation(d) = &obj.data else {
        panic!()
    };
    [d.references[0][0].xrefs[0], d.references[1][0].xrefs[0]]
}

fn add_triangle(doc: &mut CadDocument, a: Handle) -> Handle {
    let mut path = BoundaryPath::external();
    let points = [(0., 0.), (100., 0.), (0., 50.)];
    for (&(x, y), &(u, v)) in points.iter().zip(points.iter().cycle().skip(1)) {
        path.add_edge(BoundaryEdge::Line(LineEdge {
            start: Vector2::new(x, y),
            end: Vector2::new(u, v),
        }));
        path.boundary_handles
            .push(if path.boundary_handles.is_empty() {
                a
            } else {
                doc.add_entity(EntityType::Line(Line::from_coords(x, y, 0., u, v, 0.)))
                    .unwrap()
            });
    }
    path.boundary_handles.rotate_left(1);
    let members = path.boundary_handles.clone();
    let mut fill = Hatch::solid();
    fill.is_associative = true;
    fill.seed_points.push(Vector2::new(10., 10.));
    fill.add_path(path);
    let id = doc.add_entity(EntityType::Hatch(Box::new(fill))).unwrap();
    for h in members {
        doc.get_entity_mut(h)
            .unwrap()
            .common_mut()
            .reactors
            .push(id);
    }
    id
}

#[test]
fn delete_rebinds_both_endpoints_and_the_hatch_without_reordering() {
    let dir = tempfile::tempdir().unwrap();
    let (mut doc, old, label) = pair();
    let dim = doc.get_entity(old).unwrap().common().reactors[0];
    let hatch = add_triangle(&mut doc, old);
    let new = support(&mut doc, 0., 100.);
    let src = dir.path().join("both.dwg");
    let out = dir.path().join("out.dwg");
    DwgWriter::write_to_file(&src, &doc).unwrap();
    let mut before = DwgReader::from_file(&src).unwrap().read().unwrap();
    let result = edit(&src, &out, json!([request(old, new)])).unwrap();
    assert_eq!(result["associations_updated"], true);
    let read = DwgReader::from_file(&out).unwrap().read().unwrap();
    assert!(read.get_entity(old).is_none());
    assert_eq!(read.get_entity(label), before.get_entity(label));
    assert_eq!(refs(&read, dim), [new, new]);
    assert_eq!(
        read.get_entity(new).unwrap().common().reactors,
        before.get_entity(old).unwrap().common().reactors
    );
    let Some(EntityType::Hatch(expected)) = before.get_entity_mut(hatch) else {
        panic!()
    };
    assert_eq!(expected.paths[0].boundary_handles[2], old);
    expected.paths[0].boundary_handles[2] = new;
    assert_eq!(before.get_entity(hatch), read.get_entity(hatch));
}

#[test]
fn replacement_can_be_edited_again_without_moving_the_other_witness() {
    let dir = tempfile::tempdir().unwrap();
    let (mut doc, old, label) = pair();
    let new = support(&mut doc, 0., 100.);
    let other = support(&mut doc, 100., 120.);
    let id = doc
        .associate_dimension_point(label, 1, other, DimensionOsnap::Start)
        .unwrap();
    let src = dir.path().join("pair.dwg");
    let mid = dir.path().join("mid.dwg");
    let out = dir.path().join("shifted.dwg");
    DwgWriter::write_to_file(&src, &doc).unwrap();
    edit(&src, &mid, json!([request(old, new)])).unwrap();
    let saved = DwgReader::from_file(&mid).unwrap().read().unwrap();
    assert_eq!(refs(&saved, id), [new, other]);
    assert_eq!(saved.get_entity(other).unwrap().common().reactors, vec![id]);
    edit(&mid, &out, json!([move_line(new, [5., 0.])])).unwrap();
    let moved = DwgReader::from_file(&out).unwrap().read().unwrap();
    let Some(EntityType::Dimension(dim)) = moved.get_entity(label) else {
        panic!()
    };
    assert_eq!(dim.measurement(), 95.);
    assert_eq!(refs(&moved, id), [new, other]);
}

#[test]
fn rejects_guessing_reversed_or_inexact_geometry_and_mixed_edits() {
    let dir = tempfile::tempdir().unwrap();
    let (mut doc, old, label) = pair();
    let new = support(&mut doc, 0., 100.);
    let reversed = support(&mut doc, 100., 0.);
    let near = support(&mut doc, 0., 100_f64.next_up());
    let src = dir.path().join("source.dwg");
    let out = dir.path().join("failed.dwg");
    DwgWriter::write_to_file(&src, &doc).unwrap();
    let bytes = std::fs::read(&src).unwrap();
    let mut missing = request(old, new);
    missing
        .as_object_mut()
        .unwrap()
        .remove("replacement_handle_hex");
    let mut default = request(old, new);
    default.as_object_mut().unwrap().remove("on_association");
    for ops in [
        json!([missing]),
        json!([default]),
        json!([request(old, old)]),
        json!([request(old, reversed)]),
        json!([request(old, near)]),
        json!([request(old, label)]),
        json!([request(new, old)]),
        json!([request(old, new), move_line(new, [0., 5.])]),
    ] {
        assert!(edit(&src, &out, ops).is_err());
        assert!(!out.exists());
        assert_eq!(std::fs::read(&src).unwrap(), bytes);
    }
}

#[test]
fn refuses_already_referenced_replacement_even_without_its_reactor() {
    let dir = tempfile::tempdir().unwrap();
    for orphan in [false, true] {
        let (mut doc, old, _) = pair();
        let new = support(&mut doc, 0., 100.);
        add_triangle(&mut doc, new);
        if orphan {
            doc.get_entity_mut(new)
                .unwrap()
                .common_mut()
                .reactors
                .clear();
        }
        let src = dir.path().join(format!("{orphan}.dwg"));
        let out = dir.path().join("failed.dwg");
        DwgWriter::write_to_file(&src, &doc).unwrap();
        assert!(edit(&src, &out, json!([request(old, new)])).is_err());
        assert!(!out.exists());
    }
}

#[test]
fn refuses_batch_if_one_shared_link_is_stale() {
    let dir = tempfile::tempdir().unwrap();
    for broken_hatch in [true, false] {
        let (mut doc, old, label) = pair();
        let hatch = add_triangle(&mut doc, old);
        let new = support(&mut doc, 0., 100.);
        if broken_hatch {
            let Some(EntityType::Hatch(fill)) = doc.get_entity_mut(hatch) else {
                panic!()
            };
            let BoundaryEdge::Line(edge) = &mut fill.paths[0].edges[0] else {
                panic!()
            };
            edge.end.x += 1.;
        } else {
            let Some(EntityType::Dimension(dim)) = doc.get_entity_mut(label) else {
                panic!()
            };
            let Dimension::Aligned(d) = dim.as_mut() else {
                panic!()
            };
            d.first_point.x += 1.;
        }
        let src = dir.path().join(format!("{broken_hatch}.dwg"));
        let out = dir.path().join("bad.dwg");
        DwgWriter::write_to_file(&src, &doc).unwrap();
        let bytes = std::fs::read(&src).unwrap();
        assert!(edit(&src, &out, json!([request(old, new)])).is_err());
        assert!(!out.exists());
        assert_eq!(std::fs::read(&src).unwrap(), bytes);
    }
}

#[test]
fn rejects_coincident_replacement_on_another_layer_or_with_different_style() {
    let dir = tempfile::tempdir().unwrap();
    let (mut doc, old, _) = pair();
    doc.layers
        .add(acadrust::tables::Layer::new("OTHER"))
        .unwrap();
    let mut line = Line::from_coords(0., 0., 0., 100., 0., 0.);
    line.common.layer = "OTHER".into();
    let different_layer = doc.add_entity(EntityType::Line(line)).unwrap();
    let different_style = support(&mut doc, 0., 100.);
    doc.get_entity_mut(different_style)
        .unwrap()
        .common_mut()
        .linetype_scale = 2.;
    let src = dir.path().join("styles.dwg");
    let out = dir.path().join("bad.dwg");
    DwgWriter::write_to_file(&src, &doc).unwrap();
    for new in [different_layer, different_style] {
        let error = edit(&src, &out, json!([request(old, new)])).unwrap_err();
        assert!(
            error.contains("matching LINE ownership, layer and properties"),
            "{error}"
        );
        assert!(!out.exists());
    }
}

#[test]
fn closed_world_requires_the_replacement_and_every_reference_only_hatch_change() {
    let dir = tempfile::tempdir().unwrap();
    let (mut doc, old, _) = pair();
    let hatch = add_triangle(&mut doc, old);
    let new = support(&mut doc, 0., 100.);
    let src = dir.path().join("linked.dwg");
    let out = dir.path().join("rebound.dwg");
    DwgWriter::write_to_file(&src, &doc).unwrap();
    let key = |h: Handle| format!("{:X}", h.value());
    let mut tx = json!({"snapshot_version":_rust_core::scene_ir::drawing_snapshot_version(&src).unwrap(),
        "operations":[request(old,new)],"expected_changes":{"removed":[key(old)],"modified":[key(new)]}});
    let submit = |spec: &Value| {
        _rust_core::drawing::edit(src.to_str().unwrap(), spec, out.to_str().unwrap())
    };
    assert!(submit(&tx)
        .unwrap_err()
        .starts_with("ExpectedChangesMismatch"));
    assert!(!out.exists());
    tx["expected_changes"]["modified"] = json!([key(new), key(hatch)]);
    tx["dry_run"] = json!(true);
    assert_eq!(submit(&tx).unwrap()["published"], false);
    assert!(!out.exists());
    tx["dry_run"] = json!(false);
    let receipt = submit(&tx).unwrap();
    assert_eq!(receipt["closed_world"]["basis"], "readback+diff+references");
    assert_eq!(receipt["closed_world"]["removed"], json!([key(old)]));
}

#[test]
fn shared_replacement_inherits_both_rooms_and_only_direct_dimensions() {
    let dir = tempfile::tempdir().unwrap();
    let (mut doc, old, rooms, [bottom, top, fixed]) = super::shared::rooms(0.);
    let new = doc
        .add_entity(EntityType::Line(Line::from_coords(0., 80., 0., 0., 0., 0.)))
        .unwrap();
    let upper = doc
        .associate_dimension_point(top, 0, old, DimensionOsnap::Start)
        .unwrap();
    let lower = doc
        .get_entity(old)
        .unwrap()
        .common()
        .reactors
        .iter()
        .copied()
        .find(|h| *h != upper && !rooms.contains(h))
        .unwrap();
    let src = dir.path().join("rooms.dwg");
    let out = dir.path().join("rebound.dwg");
    let moved = dir.path().join("shift.dwg");
    let back = dir.path().join("restored.dwg");
    DwgWriter::write_to_file(&src, &doc).unwrap();
    let before = DwgReader::from_file(&src).unwrap().read().unwrap();
    let op = json!([request(old, new)]);
    edit(&src, &out, op.clone()).unwrap();
    let saved = DwgReader::from_file(&out).unwrap().read().unwrap();
    assert!(saved.get_entity(old).is_none());
    assert_eq!(
        saved.get_entity(new).unwrap().common().reactors,
        before.get_entity(old).unwrap().common().reactors
    );
    for id in [upper, lower] {
        assert_eq!(refs(&saved, id), [new, refs(&before, id)[1]]);
    }
    for h in [bottom, top, fixed] {
        assert_eq!(saved.get_entity(h), before.get_entity(h));
    }
    for h in rooms {
        let Some(EntityType::Hatch(fill)) = saved.get_entity(h) else {
            panic!()
        };
        assert!(fill.paths[0].boundary_handles.contains(&new));
        assert!(!fill.paths[0].boundary_handles.contains(&old));
    }
    edit(&out, &moved, super::shared::shift(new, 25.)).unwrap();
    edit(&moved, &back, super::shared::shift(new, -25.)).unwrap();
    let restored = DwgReader::from_file(&back).unwrap().read().unwrap();
    for e in saved.entities() {
        assert_eq!(restored.get_entity(e.common().handle), Some(e));
    }
    let broken = dir.path().join("broken.dwg");
    let rejected = dir.path().join("rejected.dwg");
    doc.get_entity_mut(old)
        .unwrap()
        .common_mut()
        .reactors
        .retain(|h| *h != upper);
    DwgWriter::write_to_file(&broken, &doc).unwrap();
    let bytes = std::fs::read(&broken).unwrap();
    assert!(edit(&broken, &rejected, op).is_err());
    assert!(!rejected.exists());
    assert_eq!(std::fs::read(&broken).unwrap(), bytes);
}

fn chain_request(old: Handle, first: Handle, tail: &[Handle]) -> Value {
    let mut op = request(old, first);
    op["continuation_handles"] = json!(tail
        .iter()
        .map(|h| format!("{:X}", h.value()))
        .collect::<Vec<_>>());
    op
}

#[test]
fn shared_replacement_chain_tracks_opposite_winding_and_outer_snaps() {
    let dir = tempfile::tempdir().unwrap();
    let (mut doc, old, rooms, [_, top, _]) = super::shared::rooms(0.);
    let upper = doc
        .associate_dimension_point(top, 0, old, DimensionOsnap::Start)
        .unwrap();
    let lower = doc
        .get_entity(old)
        .unwrap()
        .common()
        .reactors
        .iter()
        .copied()
        .find(|h| *h != upper && !rooms.contains(h))
        .unwrap();
    let [a, b, c] = [(80., 60.), (60., 20.), (20., 0.)].map(|(y, z)| {
        doc.add_entity(EntityType::Line(Line::from_coords(0., y, 0., 0., z, 0.)))
            .unwrap()
    });
    let src = dir.path().join("shared.dwg");
    let out = dir.path().join("inherited.dwg");
    DwgWriter::write_to_file(&src, &doc).unwrap();
    let key = |h: Handle| format!("{:X}", h.value());
    let mut tx = json!({"snapshot_version":_rust_core::scene_ir::drawing_snapshot_version(&src).unwrap(),
        "operations":[chain_request(old,a,&[b,c])],
        "expected_changes":{"removed":[key(old)],"modified":[key(a),key(c),key(rooms[0]),key(rooms[1])]}});
    let run =
        |t: &Value| _rust_core::drawing::edit(src.to_str().unwrap(), t, out.to_str().unwrap());
    assert!(run(&tx).unwrap_err().starts_with("ExpectedChangesMismatch"));
    assert!(!out.exists());
    tx["expected_changes"]["modified"]
        .as_array_mut()
        .unwrap()
        .push(json!(key(b)));
    let receipt = run(&tx).unwrap();
    assert_eq!(receipt["readback_verified"], true);
    let saved = DwgReader::from_file(&out).unwrap().read().unwrap();
    assert!(saved.get_entity(old).is_none());
    assert_eq!(refs(&saved, upper)[0], a);
    assert_eq!(refs(&saved, lower)[0], c);
    assert_eq!(saved.get_entity(b).unwrap().common().reactors, rooms);
    for (id, chain) in [(rooms[0], [a, b, c]), (rooms[1], [c, b, a])] {
        let Some(EntityType::Hatch(fill)) = saved.get_entity(id) else {
            panic!()
        };
        let path = &fill.paths[0];
        assert_eq!(path.edges.len(), 6);
        assert!(path.boundary_handles.windows(3).any(|r| r == chain));
        assert!(!path.boundary_handles.contains(&old));
    }
    let joined = dir.path().join("joined.dwg");
    let join = |x, y| json!({"op":"join","on_association":"preserve","handles":[key(x),key(y)]});
    edit(&out, &joined, json!([join(a, b), join(a, c)])).unwrap();
    let read = DwgReader::from_file(&joined).unwrap().read().unwrap();
    assert_eq!(refs(&read, upper)[0], a);
    assert_eq!(refs(&read, lower)[0], a);
    assert!(read.get_entity(b).is_none() && read.get_entity(c).is_none());
}

#[test]
fn rejects_incomplete_overlapping_or_reused_replacement_chains() {
    let dir = tempfile::tempdir().unwrap();
    let (mut doc, old, _) = pair();
    add_triangle(&mut doc, old);
    let a = support(&mut doc, 0., 30.);
    let b = support(&mut doc, 30., 70.);
    let c = support(&mut doc, 70., 100.);
    let reverse = support(&mut doc, 70., 30.);
    let short = support(&mut doc, 30., 99.);
    let overlap = support(&mut doc, 29., 100.);
    let cross = doc
        .add_entity(EntityType::Line(Line::from_coords(
            30., 0., 0., 60., 1., 0.,
        )))
        .unwrap();
    let last = doc
        .add_entity(EntityType::Line(Line::from_coords(
            60., 1., 0., 100., 0., 0.,
        )))
        .unwrap();
    let src = dir.path().join("source.dwg");
    let out = dir.path().join("bad.dwg");
    DwgWriter::write_to_file(&src, &doc).unwrap();
    let bytes = std::fs::read(&src).unwrap();
    for tail in [
        vec![c],
        vec![b, b, c],
        vec![old],
        vec![short],
        vec![overlap],
        vec![b, reverse, short],
        vec![cross, last],
    ] {
        assert!(edit(&src, &out, json!([chain_request(old, a, &tail)])).is_err());
        assert!(!out.exists());
        assert_eq!(std::fs::read(&src).unwrap(), bytes);
    }
}
