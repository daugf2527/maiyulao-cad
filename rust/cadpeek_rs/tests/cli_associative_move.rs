#![cfg(feature = "cli")]
use acadrust::{
    entities::{Dimension, DimensionAligned, Line},
    objects::DimensionOsnap,
    CadDocument, DwgReader, DwgWriter, EntityType, Handle, Vector3,
};
use serde_json::{json, Value};
use std::path::Path;

pub mod support;

fn edit(source: &Path, out: &Path, ops: Value) -> Result<Value, String> {
    let version = _rust_core::scene_ir::drawing_snapshot_version(source).unwrap();
    _rust_core::drawing::edit(
        source.to_str().unwrap(),
        &json!({"snapshot_version":version,"operations":ops}),
        out.to_str().unwrap(),
    )
}
fn pair() -> (CadDocument, Handle, Handle) {
    let mut d = CadDocument::new();
    let a = Vector3::ZERO;
    let b = Vector3::new(100., 0., 0.);
    let line = d
        .add_entity(EntityType::Line(Line::from_points(a, b)))
        .unwrap();
    let mut dim = DimensionAligned::new(a, b);
    dim.set_offset(10.);
    dim.base.definition_point = dim.definition_point;
    let id = d
        .add_entity(EntityType::Dimension(Box::new(Dimension::Aligned(dim))))
        .unwrap();
    d.build_dimension_block(id).unwrap();
    d.associate_dimension_point(id, 0, line, DimensionOsnap::Start)
        .unwrap();
    d.associate_dimension_point(id, 1, line, DimensionOsnap::End)
        .unwrap();
    (d, line, id)
}
#[test]
fn repeated_move_preserves_association_and_members() {
    let dir = tempfile::tempdir().unwrap();
    let (doc, line, id) = pair();
    let mut source = dir.path().join("source.dwg");
    DwgWriter::write_to_file(&source, &doc).unwrap();
    let doc = DwgReader::from_file(&source).unwrap().read().unwrap();
    for i in 1..=2 {
        let out = dir.path().join(format!("{i}.dwg"));
        let result = edit(&source, &out, json!([move_line(line, [3., 4.])])).unwrap();
        assert_eq!(result["associations_updated"], true);
        let saved = DwgReader::from_file(&out).unwrap().read().unwrap();
        let EntityType::Dimension(dim) = saved.get_entity(id).unwrap() else {
            panic!()
        };
        let Dimension::Aligned(d) = dim.as_ref() else {
            panic!()
        };
        assert_eq!(
            d.first_point,
            Vector3::new(3. * f64::from(i), 4. * f64::from(i), 0.)
        );
        assert_eq!(d.measurement(), 100.);
        assert_eq!(
            saved
                .block_records
                .get(&d.base.block_name)
                .unwrap()
                .entity_handles,
            doc.block_records
                .get(&d.base.block_name)
                .unwrap()
                .entity_handles
        );
        source = out;
    }
}

fn move_line(line: Handle, delta: [f64; 2]) -> Value {
    json!({"op":"move","handle_hex":format!("{:X}",line.value()),"etype":"LINE","delta":delta})
}

#[test]
fn protected_moves_are_atomic() {
    let dir = tempfile::tempdir().unwrap();
    let (mut doc, line, id) = pair();
    let src = dir.path().join("input.dwg");
    let out = dir.path().join("out.dwg");
    DwgWriter::write_to_file(&src, &doc).unwrap();
    let h = format!("{:X}", line.value());
    for ops in [
        json!([{"op":"delete","handle_hex":h,"etype":"LINE"}]),
        json!([{"op":"copy","handle_hex":h,"etype":"LINE","delta":[1.,2.]}]),
        json!([{"op":"rotate","handle_hex":h,"etype":"LINE","center":[0.,0.],"angle_deg":90.}]),
        json!([move_line(line, [1., 2.]), move_line(line, [3., 4.])]),
    ] {
        assert!(edit(&src, &out, ops).is_err());
        assert!(!out.exists());
    }
    let EntityType::Dimension(dim) = doc.get_entity_mut(id).unwrap() else {
        panic!()
    };
    let Dimension::Aligned(d) = dim.as_mut() else {
        panic!()
    };
    d.first_point.x += 1.;
    let stale = dir.path().join("stale.dwg");
    DwgWriter::write_to_file(&stale, &doc).unwrap();
    let error = edit(&stale, &out, json!([move_line(line, [3., 4.])])).unwrap_err();
    assert!(error.contains("stale DIMASSOC"), "{error}");
    assert!(!out.exists());
}

#[test]
fn shared_line_reclips_both_hatches_or_neither() {
    use acadrust::{
        entities::{
            hatch::{BoundaryEdge, BoundaryPath, BoundaryPathFlags, PolylineEdge},
            Hatch,
        },
        Vector2,
    };
    let dir = tempfile::tempdir().unwrap();
    let mut doc = CadDocument::new();
    let [left, right, bottom, shared, top] = [
        (0., 0., 0., 20.),
        (10., 0., 10., 20.),
        (0., 0., 10., 0.),
        (-5., 10., 15., 10.),
        (0., 20., 10., 20.),
    ]
    .map(|(x, y, u, v)| {
        doc.add_entity(EntityType::Line(Line::from_coords(x, y, 0., u, v, 0.)))
            .unwrap()
    });
    let hatches = [(0., 10., bottom, shared), (10., 20., shared, top)].map(|(a, b, lo, hi)| {
        let mut hatch = Hatch::solid();
        hatch.is_associative = true;
        let mut path = BoundaryPath::with_flags(BoundaryPathFlags::POLYLINE);
        path.flags.set_external(true);
        let vertices = [(0., a), (10., a), (10., b), (0., b)].map(|(x, y)| Vector2::new(x, y));
        path.add_edge(BoundaryEdge::Polyline(PolylineEdge::new(
            vertices.to_vec(),
            true,
        )));
        let handles = [lo, right, hi, left];
        path.boundary_handles = handles.to_vec();
        hatch.add_path(path);
        hatch.seed_points.push(Vector2::new(5., (a + b) / 2.));
        let id = doc.add_entity(EntityType::Hatch(Box::new(hatch))).unwrap();
        for h in handles {
            doc.get_entity_mut(h)
                .unwrap()
                .common_mut()
                .reactors
                .push(id);
        }
        id
    });
    let src = dir.path().join("in.dwg");
    let out = dir.path().join("out.dwg");
    DwgWriter::write_to_file(&src, &doc).unwrap();
    for delta in [[6., 1.], [0., 6.], [0., -10.]] {
        assert!(edit(&src, &out, json!([move_line(shared, delta)])).is_err());
        assert!(!out.exists());
    }
    let result = edit(&src, &out, json!([move_line(shared, [1., 2.])])).unwrap();
    assert_eq!(result["impact"]["modified"].as_array().unwrap().len(), 3);
    let saved = DwgReader::from_file(&out).unwrap().read().unwrap();
    for (id, area) in hatches.into_iter().zip([120., 80.]) {
        let EntityType::Hatch(h) = saved.get_entity(id).unwrap() else {
            panic!()
        };
        assert!(h.is_associative);
        assert_eq!(h.area(), Some(area));
        assert!(h.paths[0].boundary_handles.contains(&shared));
        assert!(saved
            .get_entity(shared)
            .unwrap()
            .common()
            .reactors
            .contains(&id));
    }
}

#[test]
fn crossing_tracks_the_secondary_line_and_rejects_a_lost_intersection() {
    use acadrust::{
        entities::DimensionLinear,
        objects::{AssociativeData, ObjectType},
        tables::BlockRecord,
    };
    let dir = tempfile::tempdir().unwrap();
    let mut doc = CadDocument::new();
    let mut arrow = BlockRecord::new("_ArchTick");
    arrow.handle = doc.allocate_handle();
    arrow.block_entity_handle = doc.allocate_handle();
    arrow.block_end_handle = doc.allocate_handle();
    let style = doc.dim_styles.get_mut("Standard").unwrap();
    style.dimblk = arrow.handle;
    style.dimblk_name = arrow.name.clone();
    style.dimtad = 1;
    style.dimlfac = 0.5;
    style.dimdec = 0;
    style.dimlunit = 2;
    doc.block_records.add(arrow).unwrap();
    let horizontal = doc
        .add_entity(EntityType::Line(Line::from_coords(
            -50., 0., 0., 150., 0., 0.,
        )))
        .unwrap();
    let vertical = doc
        .add_entity(EntityType::Line(Line::from_coords(
            0., -20., 0., 0., 20., 0.,
        )))
        .unwrap();
    let mut dim = DimensionLinear::horizontal(Vector3::ZERO, Vector3::new(100., 0., 0.));
    dim.set_offset(10.);
    dim.base.definition_point = dim.definition_point;
    dim.base.actual_measurement = 50.;
    let h = doc
        .add_entity(EntityType::Dimension(Box::new(Dimension::Linear(dim))))
        .unwrap();
    doc.build_dimension_block(h).unwrap();
    let id = doc
        .associate_dimension_point(h, 0, horizontal, DimensionOsnap::Start)
        .unwrap();
    let Some(ObjectType::Associative(o)) = doc.objects.get_mut(&id) else {
        panic!()
    };
    let AssociativeData::DimensionAssociation(d) = &mut o.data else {
        panic!()
    };
    let snap = &mut d.references[0][0];
    snap.osnap_type = 6;
    snap.osnap_distance = 0.25;
    snap.osnap_point = Vector3::ZERO;
    snap.intersection_objects.push(vertical);
    snap.intersection_subent_type = 2;
    doc.get_entity_mut(vertical)
        .unwrap()
        .common_mut()
        .reactors
        .push(id);
    let src = dir.path().join("cross.dwg");
    let out = dir.path().join("moved.dwg");
    DwgWriter::write_to_file(&src, &doc).unwrap();
    let links = _rust_core::drawing::dependencies(
        src.to_str().unwrap(),
        &format!("{:X}", vertical.value()),
        "Model",
        false,
    )
    .unwrap();
    let link = &links["incoming"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["kind"] == "DIMASSOC")
        .unwrap();
    assert_eq!(link["dimension_handle"], format!("{:X}", h.value()));
    assert_eq!(
        link["point_refs"][0]["intersection"][0],
        format!("{:X}", vertical.value())
    );
    assert_eq!(link["move"], "requires_batch_validation");
    let err = edit(&src, &out, json!([move_line(vertical, [200., 1.])])).unwrap_err();
    assert!(err.contains("lost DIMASSOC intersection"), "{err}");
    assert!(!out.exists());
    edit(&src, &out, json!([move_line(vertical, [12., -7.])])).unwrap();
    let saved = DwgReader::from_file(&out).unwrap().read().unwrap();
    let Some(EntityType::Dimension(dim)) = saved.get_entity(h) else {
        panic!()
    };
    let Dimension::Linear(d) = dim.as_ref() else {
        panic!()
    };
    assert_eq!(d.first_point, Vector3::new(12., 0., 0.));
    assert_eq!(d.base.actual_measurement, 44.);
    let block = saved.block_records.get(&d.base.block_name).unwrap();
    assert!(block.entity_handles.iter().any(
        |&m| matches!(saved.get_entity(m),Some(EntityType::MText(t)) if t.value.ends_with("44"))
    ));
}

#[path = "assoc_cases/loops.rs"]
mod loops;
#[path = "assoc_cases/dims.rs"]
mod dims;
#[path = "assoc_cases/erase.rs"]
mod erase;

#[path = "assoc_cases/islands.rs"]
mod islands;

#[path = "assoc_cases/relink.rs"]
mod relink;

#[path = "assoc_cases/reconnect.rs"]
mod reconnect;

#[path = "assoc_cases/contact_picks.rs"]
mod contact_picks;

#[path = "assoc_cases/notices.rs"]
mod notices;

#[path = "assoc_cases/endcut.rs"]
mod endcut;

#[path = "assoc_cases/rebind.rs"]
mod rebind;

#[path = "assoc_cases/arc_reconnect.rs"]
mod arc_reconnect;

#[path = "assoc_cases/bulge_reconnect.rs"]
mod bulge_reconnect;

#[path = "assoc_cases/repair.rs"]
mod repair;

#[path = "assoc_cases/chain.rs"]
mod chain;

#[path = "assoc_cases/savepoints.rs"]
mod savepoints;

#[path = "assoc_cases/geometry.rs"]
mod geometry;

#[path = "assoc_cases/spline.rs"]
mod spline;

#[path = "assoc_cases/dispatch.rs"]
mod dispatch;

#[path = "assoc_cases/identity.rs"]
mod identity;

#[path = "assoc_cases/shared.rs"]
mod shared;

#[path = "assoc_cases/sequence.rs"]
mod sequence;

#[path = "assoc_cases/merge.rs"]
mod merge;

#[path = "assoc_cases/curve_partition.rs"]
mod curve_partition;

#[path = "assoc_cases/elevated_move.rs"]
mod elevated_move;

#[test]
fn a_dependency_report_stops_after_4096_links() {
    let ws = support::hermetic_tempdir();
    let path = ws.path().join("links.dxf");
    let query = |links: u32| {
        let reactors: String = (0..links).map(|i| format!("330\n{:X}\n", 0x1000 + i)).collect();
        let dxf = format!(
            "0\nSECTION\n2\nENTITIES\n0\nLINE\n5\nA0\n102\n{{ACAD_REACTORS\n{reactors}102\n}}\n\
             8\n0\n10\n0\n20\n0\n11\n5\n21\n5\n0\nENDSEC\n0\nEOF\n"
        );
        std::fs::write(&path, dxf).unwrap();
        let out = support::hermetic_cmd()
            .args(["query", support::path_str(&path), "--dependencies", "A0", "--json"])
            .output()
            .unwrap();
        let body: Value = serde_json::from_slice(&out.stdout).unwrap();
        (out.status.code(), body)
    };
    let (code, body) = query(4096);
    assert_eq!(code, Some(0), "{body}");
    assert_eq!(body["outgoing"].as_array().unwrap().len(), 4096);
    let (code, body) = query(4097);
    assert_eq!(code, Some(2), "{body}");
    assert_eq!(body["error_code"], "INVALID_ARGS");
    assert_eq!(body["message"], "InvalidArgs: dependency report exceeds 4096 links");
}
