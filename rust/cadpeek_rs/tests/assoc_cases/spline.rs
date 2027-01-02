use super::*;
use acadrust::entities::Spline;

fn make() -> Spline {
    let mut s = Spline::from_control_points(
        2,
        vec![
            Vector3::ZERO,
            Vector3::new(3., 9., 0.),
            Vector3::new(6., 0., 0.),
        ],
    );
    s.knots = vec![2., 2., 2., 6., 6., 6.];
    s.flags.planar = true;
    s.normal = Vector3::UNIT_Z;
    s.dwg_scenario = Some(1);
    s
}

fn source(path: &Path, s: Spline) -> String {
    let mut doc = CadDocument::new();
    let h = doc.add_entity(EntityType::Spline(Box::new(s))).unwrap();
    DwgWriter::write_to_file(path, &doc).unwrap();
    format!("{:X}", h.value())
}

#[test]
fn weighted_span_uses_native_curve_and_keeps_original_across_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("s.dwg");
    let out = dir.path().join("line.dwg");
    let mut s = make();
    s.weights = vec![1., 2., 1.];
    s.flags.rational = true;
    let h = source(&src, s);
    let ops = json!([{"op":"add","type":"line",
        "from":{"snap":"midpoint","of":h},
        "to":{"snap":"endpoint","of":h,"end":"end"}}]);
    let r = edit(&src, &out, ops).unwrap();
    assert_eq!(r["entities"][0]["snaps"][0]["point"], json!([3., 6.]));
    let saved = DwgReader::from_file(&out).unwrap().read().unwrap();
    let orig = DwgReader::from_file(&src).unwrap().read().unwrap();
    let key = Handle::new(u64::from_str_radix(&h, 16).unwrap());
    assert_eq!(orig.get_entity(key), saved.get_entity(key));
    let new = Handle::new(
        u64::from_str_radix(r["changes"][0]["handle_hex"].as_str().unwrap(), 16).unwrap(),
    );
    let Some(EntityType::Line(l)) = saved.get_entity(new) else {
        panic!()
    };
    assert_eq!(l.start, Vector3::new(3., 6., 0.));
    assert_eq!(l.end, Vector3::new(6., 0., 0.));
}

#[test]
fn multispan_requires_valid_local_parameter_and_explicit_span() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("s.dwg");
    let out = dir.path().join("line.dwg");
    let mut s = make();
    s.control_points.push(Vector3::new(9., 0., 0.));
    s.knots = vec![2., 2., 2., 3., 5., 5., 5.];
    let h = source(&src, s);
    let before = std::fs::read(&src).unwrap();
    let op = |index: Option<usize>, t: f64| {
        json!([{"op":"add","type":"line",
        "from":{"snap":"parameter","of":h,"index":index,"parameter":t},"to":[10.,10.]}])
    };
    for invalid in [op(None, 0.5), op(Some(2), 0.5), op(Some(1), 2.)] {
        assert!(edit(&src, &out, invalid).is_err());
        assert!(!out.exists());
    }
    let r = edit(&src, &out, op(Some(1), 0.5)).unwrap();
    let trace = &r["entities"][0]["snaps"][0];
    assert_eq!(trace["sources"][0]["segment_index"], 1);
    assert_eq!(trace["point"], json!([6.25, 1.5]));
    assert_eq!(std::fs::read(&src).unwrap(), before);
}

#[test]
fn elevated_control_does_not_silently_project_to_xy() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("s.dwg");
    let out = dir.path().join("line.dwg");
    let mut s = make();
    s.control_points[1].z = 4.;
    s.flags.planar = false;
    let h = source(&src, s);
    let before = std::fs::read(&src).unwrap();
    let op = json!([{"op":"add","type":"line",
        "from":{"snap":"midpoint","of":h},"to":[10.,10.]}]);
    let err = edit(&src, &out, op).unwrap_err();
    assert!(
        err.to_string().contains("open control-point XY SPLINE"),
        "{err}"
    );
    assert!(!out.exists());
    assert_eq!(std::fs::read(&src).unwrap(), before);
}
