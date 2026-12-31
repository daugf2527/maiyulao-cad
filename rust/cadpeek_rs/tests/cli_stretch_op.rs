#![cfg(feature = "cli")]
use acadrust::{DwgReader, EntityType, Handle};
use serde_json::{json, Value};
use std::path::Path;

fn create_dwg(out: &Path, spec: Value) {
    _rust_core::drawing::create(&spec, out.to_str().unwrap()).expect("create dwg");
}

fn edit_dwg(src: &Path, out: &Path, op: Value) -> Result<Value, String> {
    let ver = _rust_core::scene_ir::drawing_snapshot_version(src).unwrap();
    _rust_core::drawing::edit(
        src.to_str().unwrap(),
        &json!({"snapshot_version": ver, "operations": [op]}),
        out.to_str().unwrap(),
    )
}

fn close(a: f64, b: f64) -> bool {
    (a - b).abs() < 1e-6
}

#[test]
fn stretch_moves_line_end_poly_verts_arc_end_and_whole_circle() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("stretch.dwg");
    create_dwg(
        &src,
        json!({
            "units": "mm",
            "entities": [
                {"type":"line","layer":"0","from":[0,0],"to":[100,0]},
                {"type":"polyline","layer":"0","closed":true,"points":[[0,0],[100,0],[100,50],[0,50]],"bulges":[0,0.5,0,0]},
                {"type":"arc","layer":"0","center":[100,25],"radius":25,"start_deg":270,"end_deg":90},
                {"type":"circle","layer":"0","center":[100,25],"radius":5},
                {"type":"circle","layer":"0","center":[10,25],"radius":5}
            ]
        }),
    );
    let doc0 = DwgReader::from_file(&src).unwrap().read().unwrap();
    let mut handles: Vec<Handle> = doc0.entities().map(|e| e.common().handle).collect();
    handles.sort_unstable();
    let [line_h, poly_h, arc_h, c_in_h, c_out_h] = handles[..] else {
        panic!("expected 5 entities, got {}", handles.len());
    };
    let EntityType::Arc(orig_arc) = doc0.get_entity(arc_h).unwrap() else { panic!() };
    let orig_sweep = (orig_arc.end_angle - orig_arc.start_angle).rem_euclid(std::f64::consts::TAU);
    let orig_sagitta = orig_arc.radius * (1.0 - (orig_sweep * 0.5).cos());

    let out = dir.path().join("stretched.dwg");
    let res = edit_dwg(
        &src,
        &out,
        json!({
            "op": "stretch",
            "handles": [
                format!("{:X}", line_h.value()),
                format!("{:X}", poly_h.value()),
                format!("{:X}", arc_h.value()),
                format!("{:X}", c_in_h.value()),
                format!("{:X}", c_out_h.value())
            ],
            "box": [[90, -10], [110, 60]],
            "delta": [25, 0]
        }),
    )
    .expect("stretch must succeed");
    assert_eq!(res["readback_verified"], true, "{res}");

    let saved = DwgReader::from_file(&out).unwrap().read().unwrap();
    // LINE: start fixed at (0,0), end moved to (125,0).
    let EntityType::Line(l) = saved.get_entity(line_h).unwrap() else { panic!() };
    assert!(close(l.start.x, 0.0) && close(l.end.x, 125.0), "{l:?}");
    // LWPOLYLINE: x=100 vertices moved to 125, bulges kept verbatim.
    let EntityType::LwPolyline(p) = saved.get_entity(poly_h).unwrap() else { panic!() };
    assert!(close(p.vertices[0].location.x, 0.0) && close(p.vertices[1].location.x, 125.0));
    assert!(close(p.vertices[2].location.x, 125.0) && close(p.vertices[3].location.x, 0.0));
    assert!(close(p.vertices[1].bulge, 0.5));
    // ARC: both endpoints at x=100 moved together -> center shifted to 125, sagitta preserved.
    let EntityType::Arc(a) = saved.get_entity(arc_h).unwrap() else { panic!() };
    let new_sweep = (a.end_angle - a.start_angle).rem_euclid(std::f64::consts::TAU);
    let new_sagitta = a.radius * (1.0 - (new_sweep * 0.5).cos());
    assert!(close(a.center.x, 125.0) && close(new_sagitta, orig_sagitta));
    // Circles: inside moved whole, outside untouched.
    let EntityType::Circle(c_in) = saved.get_entity(c_in_h).unwrap() else { panic!() };
    let EntityType::Circle(c_out) = saved.get_entity(c_out_h).unwrap() else { panic!() };
    assert!(close(c_in.center.x, 125.0) && close(c_out.center.x, 10.0));
}

#[test]
fn stretch_single_arc_end_preserves_height_and_refuses_empty_or_zero_len() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("arc_single.dwg");
    create_dwg(
        &src,
        json!({
            "units": "mm",
            "entities": [
                {"type":"arc","layer":"0","center":[0,0],"radius":50,"start_deg":0,"end_deg":180},
                {"type":"line","layer":"0","from":[0,100],"to":[50,100]}
            ]
        }),
    );
    let doc0 = DwgReader::from_file(&src).unwrap().read().unwrap();
    let mut handles: Vec<Handle> = doc0.entities().map(|e| e.common().handle).collect();
    handles.sort_unstable();
    let [arc_h, line_h] = handles[..] else { panic!() };

    // Move only the start endpoint (50, 0) -> (70, 0); keep sagitta height = 50.
    let out = dir.path().join("arc_stretched.dwg");
    edit_dwg(
        &src,
        &out,
        json!({
            "op": "stretch",
            "handles": [format!("{:X}", arc_h.value())],
            "box": [[40, -10], [60, 10]],
            "delta": [20, 0]
        }),
    )
    .expect("single-end arc stretch must succeed");
    let saved = DwgReader::from_file(&out).unwrap().read().unwrap();
    let EntityType::Arc(a) = saved.get_entity(arc_h).unwrap() else { panic!() };
    let sweep = (a.end_angle - a.start_angle).rem_euclid(std::f64::consts::TAU);
    let sagitta = a.radius * (1.0 - (sweep * 0.5).cos());
    assert!(close(sagitta, 50.0), "sagitta should stay 50, got {sagitta}");
    let p0 = (a.center.x + a.radius * a.start_angle.cos(), a.center.y + a.radius * a.start_angle.sin());
    let p1 = (a.center.x + a.radius * a.end_angle.cos(), a.center.y + a.radius * a.end_angle.sin());
    assert!(close(p0.0, 70.0) && close(p0.1, 0.0), "{p0:?}");
    assert!(close(p1.0, -50.0) && close(p1.1, 0.0), "{p1:?}");

    // Nothing in box -> refused.
    assert!(edit_dwg(
        &src,
        &dir.path().join("noop.dwg"),
        json!({"op":"stretch","handles":[format!("{:X}", line_h.value())],"box":[[500,500],[600,600]],"delta":[10,0]}),
    ).is_err());

    // Zero-length collapse -> refused.
    assert!(edit_dwg(
        &src,
        &dir.path().join("collapse.dwg"),
        json!({"op":"stretch","handles":[format!("{:X}", line_h.value())],"box":[[40,90],[60,110]],"delta":[-50,0]}),
    ).is_err());
}

#[test]
fn stretch_resolves_previous_ids_and_rejects_unresolved_or_repeated_refs() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("by_id.dwg");
    let mut spec = json!({
        "units": "mm",
        "operations": [
            {"op":"add","id":"wall","type":"line","from":[0,0],"to":[100,0]},
            {"op":"stretch","refs":["wall"],"box":[[90,-1],[110,1]],"delta":[25,0]}
        ]
    });
    for (refs, expected) in [
        (json!(["missing"]), "unknown or forward reference"),
        (json!(["wall", "wall"]), "repeated handle"),
    ] {
        spec["operations"][1]["refs"] = refs;
        let err = _rust_core::drawing::create(&spec, out.to_str().unwrap()).unwrap_err();
        assert!(err.to_string().contains(expected), "{err}");
        assert!(!out.exists());
    }

    spec["operations"][1]["refs"] = json!(["wall"]);
    create_dwg(&out, spec);
    let doc = DwgReader::from_file(&out).unwrap().read().unwrap();
    let mut entities = doc.entities();
    let Some(EntityType::Line(line)) = entities.next() else {
        panic!("missing line");
    };
    assert!(entities.next().is_none());
    assert!(close(line.start.x, 0.0) && close(line.start.y, 0.0));
    assert!(close(line.end.x, 125.0) && close(line.end.y, 0.0));
}
