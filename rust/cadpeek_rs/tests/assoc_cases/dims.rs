use super::{
    move_line, CadDocument, Dimension, DimensionOsnap, DwgReader, DwgWriter, EntityType, Handle,
    Line, Vector3,
};
use acadrust::{entities::DimensionLinear, tables::BlockRecord};
use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::json;
use std::fs;

#[path = "../support/mod.rs"]
mod support;

// Synthetic TTF made with FontBuilder. Two rectangular glyphs: A from
// y=0 to 750, 4 from -50 to 850. No other printable characters.
const FONT: &str = concat!(
    "AAEAAAAKAIAAAwAgT1MvMkUURJkAAAEoAAAAYGNtYXAAYQCDAAABkAAAADxnbHlmFJMG5gAAAdQAAAA0aGVhZC+w",
    "gCAAAACsAAAANmhoZWEFegHEAAAA5AAAACRobXR4AiYAZAAAAYgAAAAIbG9jYQANABoAAAHMAAAACG1heHAABQAG",
    "AAABCAAAACBuYW1lPeYdJAAAAggAAAB4cG9zdAApABcAAAKAAAAAKAABAAAAAQAABqTE518PPPUAAwPoAAAAAOdS",
    "nhAAAAAA51KeEAAy/84BwgNSAAAAAwACAAAAAAAAAAEAAAOE/5wAAAH0ADIAMgHCAAEAAAAAAAAAAAAAAAAAAAAB",
    "AAEAAAADAAQAAQAAAAAAAgAAAAAAAAAAAAAAAAAAAAAAAwH0AZAABQAEAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
    "AAAAAAAAAAAAAAABAAAAAAAAAAAAAAAAPz8/PwAAADQAQQOE/5wAAAOEAGQAAAAAAAAAAAAAAAAAAAAgAAAB9AAy",
    "ADIAMgAAAAIAAAADAAAAFAADAAEAAAAUAAQAKAAAAAYABAABAAIANABB//8AAAA0AEH////O/8AAAQAAAAAAAAAA",
    "AAAADQAaAAEAMgAAAcIC7gADAAAzESERMgGQAu79EgAAAQAy/84BwgNSAAMAABcRIREyAZAyA4T8fAAAAAQANgAB",
    "AAAAAAABAA8AAAABAAAAAAACAAcADwADAAEECQABAB4AFgADAAEECQACAA4ANFRlc3QgRGltZW5zaW9uc1JlZ3Vs",
    "YXIAVABlAHMAdAAgAEQAaQBtAGUAbgBzAGkAbwBuAHMAUgBlAGcAdQBsAGEAcgACAAAAAAAAAAAAAAAAAAAAAAAA",
    "AAAAAAAAAAAAAAAAAAMAAAAkABc=",
);

fn measured_dimension() -> (CadDocument, Handle, Handle) {
    let mut doc = CadDocument::new();
    let mut arrow = BlockRecord::new("_ArchTick");
    arrow.handle = doc.allocate_handle();
    arrow.block_entity_handle = doc.allocate_handle();
    arrow.block_end_handle = doc.allocate_handle();
    let style = doc.dim_styles.get_mut("Standard").unwrap();
    style.dimblk = arrow.handle;
    style.dimblk_name = arrow.name.clone();
    style.dimtad = 1;
    style.dimscale = 1.;
    style.dimtxt = 2.5;
    style.dimgap = 0.5;
    style.dimdec = 0;
    style.dimlunit = 2;
    style.dimtxsty = "Standard".into();
    let face = doc.text_styles.get_mut("Standard").unwrap();
    face.font_file.clear();
    face.true_type_font = "Test Dimensions".into();
    doc.block_records.add(arrow).unwrap();
    let line = doc
        .add_entity(EntityType::Line(Line::from_coords(
            100., 0., 0., 100., 20., 0.,
        )))
        .unwrap();
    let mut dim = DimensionLinear::horizontal(Vector3::ZERO, Vector3::new(100., 0., 0.));
    dim.set_offset(10.);
    dim.base.definition_point = dim.definition_point;
    dim.base.actual_measurement = 100.;
    let h = doc
        .add_entity(EntityType::Dimension(Box::new(Dimension::Linear(dim))))
        .unwrap();
    doc.build_dimension_block(h).unwrap();
    doc.associate_dimension_point(h, 1, line, DimensionOsnap::Start)
        .unwrap();
    (doc, line, h)
}

#[test]
fn ink_requires_exact_family_and_complete_glyph_coverage() {
    let dir = support::hermetic_tempdir();
    let font = dir.path().join("fixture.ttf");
    fs::write(&font, STANDARD.decode(FONT).unwrap()).unwrap();
    let (doc, line, h) = measured_dimension();
    let src = dir.path().join("source.dwg");
    DwgWriter::write_to_file(&src, &doc).unwrap();
    let version = _rust_core::scene_ir::drawing_snapshot_version(&src).unwrap();
    let spec = dir.path().join("edit.json");
    for (n, (family, x, expected_height)) in [
        ("Test Dimensions", 44., 3.),
        ("Test Dimension", 44., 2.5),
        ("Test Dimensions", 45., 2.5),
    ]
    .into_iter()
    .enumerate()
    {
        let dst = dir.path().join(format!("out{n}.dwg"));
        let request =
            json!({"snapshot_version":version,"operations":[move_line(line,[x-100.,0.])]});
        fs::write(&spec, request.to_string()).unwrap();
        let run = support::hermetic_cmd()
            .args([
                "annotate",
                support::path_str(&src),
                "--edit",
                support::path_str(&spec),
                "-o",
                support::path_str(&dst),
                "--json",
            ])
            .env(
                "MAIYULAO_DIMENSION_FONTS",
                json!({(family):font}).to_string(),
            )
            .output()
            .unwrap();
        assert!(
            run.status.success(),
            "{} {}",
            String::from_utf8_lossy(&run.stdout),
            String::from_utf8_lossy(&run.stderr)
        );
        let saved = DwgReader::from_file(&dst).unwrap().read().unwrap();
        let Some(EntityType::Dimension(d)) = saved.get_entity(h) else {
            panic!()
        };
        let base = d.base();
        let block = saved.block_records.get(&base.block_name).unwrap();
        let t = block
            .entity_handles
            .iter()
            .find_map(|&id| match saved.get_entity(id)? {
                EntityType::MText(t) => Some(t),
                _ => None,
            })
            .unwrap();
        assert!(t.value.ends_with(&x.to_string()));
        assert_eq!(t.extents_height, expected_height);
        assert_eq!(base.text_middle_point, t.insertion_point);
        assert_eq!(
            t.insertion_point.y,
            base.definition_point.y + 0.5 + expected_height * 0.5
        );
        if n == 0 {
            assert_eq!(t.extents_width, 3.);
        }
    }
}

fn angular_island() -> (CadDocument, [Handle; 4]) {
    use acadrust::{
        entities::{
            hatch::{BoundaryEdge, BoundaryPath, BoundaryPathFlags, LineEdge, PolylineEdge},
            DimensionAngular2Ln, Hatch, LwPolyline,
        },
        Vector2,
    };
    let mut doc = CadDocument::new();
    let points = [(0., 0.), (0., 80.), (80., 80.), (80., 0.)].map(|(x, y)| Vector2::new(x, y));
    let mut path = BoundaryPath::with_flags(BoundaryPathFlags::POLYLINE);
    path.flags.set_external(true);
    path.add_edge(BoundaryEdge::Polyline(PolylineEdge::new(
        points.to_vec(),
        true,
    )));
    let [support, rest] = [
        points[..2].to_vec(),
        vec![points[1], points[2], points[3], points[0]],
    ]
    .map(|vs| {
        doc.add_entity(EntityType::LwPolyline(LwPolyline::from_points(vs)))
            .unwrap()
    });
    path.boundary_handles = vec![support, rest];
    let mut d = DimensionAngular2Ln::new(
        Vector3::ZERO,
        Vector3::new(80., 0., 0.),
        Vector3::new(0., 80., 0.),
    );
    d.base.definition_point = d.definition_point;
    d.dimension_arc = Vector3::new(20., 20., 0.);
    let dim = doc
        .add_entity(EntityType::Dimension(Box::new(Dimension::Angular2Ln(d))))
        .unwrap();
    doc.build_dimension_block(dim).unwrap();
    let assoc = doc.associate_dimension_vertex(dim, 2, support, 0).unwrap();
    doc.associate_dimension_vertex(dim, 3, support, 1).unwrap();
    let EntityType::Dimension(label) = doc.get_entity_mut(dim).unwrap() else {
        panic!()
    };
    label.base_mut().common.reactors.push(assoc);
    label.base_mut().text_user_positioned = true;
    let p = label.base().text_middle_point;
    label.base_mut().text_middle_point.x += 1.;
    let corners =
        [(-8., -6.), (8., -6.), (8., 6.), (-8., 6.)].map(|(x, y)| Vector2::new(p.x + x, p.y + y));
    let mut island = BoundaryPath::with_flags(BoundaryPathFlags::TEXTBOX);
    for (start, end) in corners.into_iter().zip(corners.into_iter().cycle().skip(1)) {
        island.add_edge(BoundaryEdge::Line(LineEdge { start, end }));
    }
    island.boundary_handles = vec![dim];
    let mut hatch = Hatch::solid();
    hatch.is_associative = true;
    hatch.add_path(path);
    hatch.add_path(island);
    let fill = doc.add_entity(EntityType::Hatch(Box::new(hatch))).unwrap();
    for h in [support, rest, dim] {
        doc.get_entity_mut(h)
            .unwrap()
            .common_mut()
            .reactors
            .push(fill);
    }
    (doc, [support, rest, dim, fill])
}

#[test]
fn angular_island_requires_one_rigid_move_and_preserves_both_links() {
    let dir = support::hermetic_tempdir();
    let (mut doc, [support, rest, dim, fill]) = angular_island();
    let src = dir.path().join("angular.dwg");
    let out = dir.path().join("moved.dwg");
    DwgWriter::write_to_file(&src, &doc).unwrap();
    let op = |h: Handle, dx: f64| json!({"op":"move","handle_hex":format!("{:X}",h.value()),"etype":if h==dim {"DIMENSION_ANGULAR_2LINE"}else{"LWPOLYLINE"},"delta":[dx,0.]});
    let all = |dx| json!([op(dim, dx), op(rest, dx), op(support, dx)]);
    for bad in [
        json!([op(dim, 5.)]),
        json!([op(rest, 5.)]),
        json!([op(dim, 5.), op(support, 5.)]),
        json!([op(support, 5.), op(rest, 5.), op(dim, 6.)]),
    ] {
        assert!(super::edit(&src, &out, bad).is_err());
        assert!(!out.exists());
    }
    let result = super::edit(&src, &out, all(5.)).unwrap();
    assert_eq!(result["associations_updated"], true);
    let read = DwgReader::from_file(&out).unwrap().read().unwrap();
    let EntityType::Hatch(h) = read.get_entity(fill).unwrap() else {
        panic!()
    };
    assert!(h.is_associative);
    assert_eq!(h.paths[0].boundary_handles, [support, rest]);
    assert_eq!(h.paths[1].boundary_handles, [dim]);
    let EntityType::Dimension(d) = read.get_entity(dim).unwrap() else {
        panic!()
    };
    assert!(d.base().text_user_positioned);
    assert_eq!(d.definition_point(), Vector3::new(5., 80., 0.));
    super::edit(&out, &dir.path().join("returned.dwg"), all(-5.)).unwrap();
    let EntityType::Dimension(dim) = doc.get_entity_mut(dim).unwrap() else {
        panic!()
    };
    let Dimension::Angular2Ln(d) = dim.as_mut() else {
        panic!()
    };
    d.angle_vertex.x += 1.;
    let stale = dir.path().join("stale.dwg");
    DwgWriter::write_to_file(&stale, &doc).unwrap();
    let blocked = dir.path().join("blocked.dwg");
    assert!(super::edit(&stale, &blocked, all(5.)).is_err());
    assert!(!blocked.exists());
}

#[test]
fn fixed_extension_flips_only_with_verified_clearance_and_cached_geometry() {
    let dir = tempfile::tempdir().unwrap();
    for (name, dy, stale) in [
        ("flip", 20., false),
        ("short", 9., false),
        ("stale", 20., true),
    ] {
        let mut doc = CadDocument::new();
        let style = doc.dim_styles.get_mut("Standard").unwrap();
        style.dimtad = 1;
        style.dimfxlon = true;
        style.dimfxl = 3.;
        style.dimscale = 1.;
        style.dimexe = 1.;
        style.dimexo = 0.5;
        let line = doc
            .add_entity(EntityType::Line(Line::from_coords(
                100., 0., 0., 100., 5., 0.,
            )))
            .unwrap();
        let mut d = DimensionLinear::horizontal(Vector3::ZERO, Vector3::new(100., 0., 0.));
        d.set_offset(10.);
        d.base.definition_point = d.definition_point;
        d.base.actual_measurement = 100.;
        let id = doc
            .add_entity(EntityType::Dimension(Box::new(Dimension::Linear(d))))
            .unwrap();
        let block = doc.build_dimension_block(id).unwrap();
        let members = doc
            .block_records
            .get(&block)
            .unwrap()
            .entity_handles
            .clone();
        for &h in &members[..2] {
            let Some(EntityType::Line(ext)) = doc.get_entity_mut(h) else {
                panic!()
            };
            ext.start.y = if stale { 6. } else { 7. };
            ext.end.y = 11.;
        }
        doc.associate_dimension_point(id, 1, line, DimensionOsnap::Start)
            .unwrap();
        let src = dir.path().join(format!("{name}.dwg"));
        let out = dir.path().join(format!("{name}-out.dwg"));
        DwgWriter::write_to_file(&src, &doc).unwrap();
        let result = super::edit(&src, &out, json!([move_line(line, [0., dy])]));
        if name != "flip" {
            assert!(result.is_err() && !out.exists());
            continue;
        }
        assert_eq!(result.unwrap()["readback_verified"], true);
        let read = DwgReader::from_file(&out).unwrap().read().unwrap();
        let Some(EntityType::Line(ext)) = read.get_entity(members[1]) else {
            panic!()
        };
        assert_eq!((ext.start.y, ext.end.y), (13., 9.));
        let Some(EntityType::Point(q)) = read.get_entity(members[7]) else {
            panic!()
        };
        assert_eq!(q.location, Vector3::new(100., 20., 0.));
        let old = DwgReader::from_file(&src).unwrap().read().unwrap();
        for i in [0, 2, 3, 4, 5, 6, 8] {
            assert_eq!(old.get_entity(members[i]), read.get_entity(members[i]));
        }
    }
}
