use super::*;
use acadrust::{entities::Arc, LwPolyline, Vector2};
use std::f64::consts::{FRAC_PI_2, PI};

fn add(doc: &mut CadDocument, entity: EntityType) -> String {
    format!("{:X}", doc.add_entity(entity).unwrap().value())
}

fn line(doc: &mut CadDocument, x: f64, y: f64, u: f64, v: f64) -> String {
    add(doc, EntityType::Line(Line::from_coords(x, y, 0., u, v, 0.)))
}

fn read(file: &Path) -> CadDocument {
    DwgReader::from_file(file).unwrap().read().unwrap()
}

fn entity<'a>(doc: &'a CadDocument, key: &str) -> &'a EntityType {
    doc.get_entity(Handle::new(u64::from_str_radix(key, 16).unwrap()))
        .unwrap()
}

#[test]
fn trim_and_extend_respect_the_finite_arc_on_a_large_world_grid() {
    let mut doc = CadDocument::new();
    let base = 1_000_000.;
    let target = line(&mut doc, base, base, base + 16., base);
    let right = add(
        &mut doc,
        EntityType::Arc(Arc::from_coords(base, base, 0., 8., -FRAC_PI_2, FRAC_PI_2)),
    );
    let left = add(
        &mut doc,
        EntityType::Arc(Arc::from_coords(
            base,
            base,
            0.,
            16.,
            FRAC_PI_2,
            PI + FRAC_PI_2,
        )),
    );
    let stop = add(
        &mut doc,
        EntityType::Arc(Arc::from_coords(base, base, 0., 16., 0., FRAC_PI_2)),
    );
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("source.dwg");
    let mid = dir.path().join("trim.dwg");
    let out = dir.path().join("extended.dwg");
    DwgWriter::write_to_file(&src, &doc).unwrap();
    let op = json!({"op":"trim","handle_hex":target,"against":[right],"pick":[base+12.,base]});
    edit(&src, &mid, json!([op])).unwrap();
    let trimmed = read(&mid);
    let EntityType::Line(l) = entity(&trimmed, &target) else {
        panic!()
    };
    assert_eq!(l.end, Vector3::new(base + 8., base, 0.));
    let extend = |bound: &str| json!([{"op":"extend","handle_hex":target,"to":bound,"end":"end"}]);
    assert!(edit(&mid, &out, extend(&left)).is_err());
    assert!(!out.exists());
    edit(&mid, &out, extend(&stop)).unwrap();
    let (original, restored) = (read(&src), read(&out));
    for key in [&target, &left, &right, &stop] {
        assert_eq!(entity(&original, key), entity(&restored, key));
    }
}

#[test]
fn fillet_and_its_offset_remain_concentric_native_arcs() {
    let mut doc = CadDocument::new();
    let a = line(&mut doc, 0., 0., 16., 0.);
    let b = line(&mut doc, 0., 0., 0., 16.);
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("source.dwg");
    let mid = dir.path().join("corner.dwg");
    let out = dir.path().join("offset.dwg");
    DwgWriter::write_to_file(&src, &doc).unwrap();
    let op = json!([{"op":"fillet","handles":[a,b],"radius":4.}]);
    edit(&src, &mid, op).unwrap();
    let before = read(&mid);
    let arc = before
        .entities()
        .find(|e| matches!(e, EntityType::Arc(_)))
        .unwrap();
    let h = format!("{:X}", arc.common().handle.value());
    let offset = |d: f64| json!([{"op":"offset","handle_hex":h,"side":"inside","distance":d}]);
    assert!(edit(&mid, &out, offset(4.)).is_err());
    assert!(!out.exists());
    edit(&mid, &out, offset(1.)).unwrap();
    let after = read(&out);
    let mut radii = Vec::new();
    for e in after.entities() {
        if let EntityType::Arc(curve) = e {
            assert_eq!(curve.center, Vector3::new(4., 4., 0.));
            radii.push(curve.radius);
        }
    }
    radii.sort_by(f64::total_cmp);
    assert_eq!(radii, [3., 4.]);
    assert_eq!(entity(&before, &h), entity(&after, &h));
}

#[test]
fn a_major_polyline_arc_offsets_as_circular_parts_without_chords() {
    let mut doc = CadDocument::new();
    let mut p = LwPolyline::new();
    p.add_point_with_bulge(Vector2::new(0., 0.), 2.);
    p.add_point(Vector2::new(16., 0.));
    let h = add(&mut doc, EntityType::LwPolyline(p));
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("source.dwg");
    let out = dir.path().join("offset.dwg");
    DwgWriter::write_to_file(&src, &doc).unwrap();
    let offset = |d: f64| json!([{"op":"offset","handle_hex":h,"side":"right","distance":d}]);
    assert!(edit(&src, &out, offset(f64::EPSILON)).is_err());
    assert!(!out.exists());
    edit(&src, &out, offset(2.)).unwrap();
    let saved = read(&out);
    let mut seen = 0;
    for e in saved.entities() {
        if let EntityType::LwPolyline(poly) = e {
            if format!("{:X}", poly.common.handle.value()) == h {
                continue;
            }
            seen += 1;
            assert!(!poly.is_closed);
            assert_eq!(poly.vertices.len(), 3);
            assert!(poly.vertices[..2]
                .iter()
                .all(|v| v.bulge > 0. && v.bulge <= 1.));
        }
    }
    assert_eq!(seen, 1);
}

#[test]
fn reversing_major_arc_swaps_offset_side_and_collapse_stays_atomic() {
    let mut doc = CadDocument::new();
    let mut p = LwPolyline::new();
    p.add_point_with_bulge(Vector2::new(16., 0.), -2.);
    p.add_point(Vector2::new(0., 0.));
    let h = add(&mut doc, EntityType::LwPolyline(p));
    let t = tempfile::tempdir().unwrap();
    let src = t.path().join("in.dwg");
    let out = t.path().join("offset.dwg");
    DwgWriter::write_to_file(&src, &doc).unwrap();
    let op = |side: &str, d: f64| json!([{"op":"offset","handle_hex":h,"side":side,"distance":d}]);
    for d in [10., 11.] {
        assert!(edit(&src, &out, op("right", d)).is_err());
        assert!(!out.exists());
    }
    for (side, radius) in [("left", 12.), ("right", 8.)] {
        let file = t.path().join(format!("{side}.dwg"));
        edit(&src, &file, op(side, 2.)).unwrap();
        let d = read(&file);
        let poly = d
            .entities()
            .find_map(|e| match e {
                EntityType::LwPolyline(p) if format!("{:X}", p.common.handle.value()) != h => {
                    Some(p)
                }
                _ => None,
            })
            .unwrap();
        assert_eq!(poly.vertices.len(), 3);
        for pair in poly.vertices.windows(2) {
            let xy = |v: Vector2| [v.x, v.y];
            let arc = cad_kernel::curves::bulge_arc(
                xy(pair[0].location),
                xy(pair[1].location),
                pair[0].bulge,
            )
            .unwrap();
            assert!(arc.sweep_angle < 0.);
            assert!(arc.center.distance((8., -6.).into()) <= f64::EPSILON * radius * 8.);
            assert!((arc.radii.x - radius).abs() <= f64::EPSILON * radius * 8.);
        }
    }
}
