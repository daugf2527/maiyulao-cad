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

fn lwpoly_verts(path: &Path, h: Handle) -> (bool, Vec<(f64, f64, f64)>) {
    let doc = DwgReader::from_file(path).unwrap().read().unwrap();
    let EntityType::LwPolyline(lp) = doc.get_entity(h).unwrap() else {
        panic!("expected LWPOLYLINE");
    };
    (
        lp.is_closed,
        lp.vertices
            .iter()
            .map(|v| (v.location.x, v.location.y, v.bulge))
            .collect(),
    )
}

fn close(a: f64, b: f64) -> bool {
    (a - b).abs() < 1e-6
}

#[test]
fn sharp_offset_keeps_rect_corners_sharp_and_default_stays_round() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("rect.dwg");
    create_dwg(
        &src,
        json!({
            "units": "mm",
            "entities": [
                {"type":"polyline","layer":"0","closed":true,"points":[[0,0],[100,0],[100,50],[0,50]]}
            ]
        }),
    );
    let doc0 = DwgReader::from_file(&src).unwrap().read().unwrap();
    let rect_h = doc0.entities().next().unwrap().common().handle;
    let h_hex = format!("{:X}", rect_h.value());

    // #489 exact repro: sharp outward offset by 10 -> 4 corners, zero bulges.
    let out_sharp = dir.path().join("sharp.dwg");
    let res = edit_dwg(
        &src,
        &out_sharp,
        json!({"op":"offset","handle_hex":h_hex,"distance":10,"side":"right","corners":"sharp"}),
    )
    .expect("sharp offset");
    let new_h = Handle::new(u64::from_str_radix(res["changes"][0]["new_handle_hex"].as_str().unwrap(), 16).unwrap());
    let (closed, verts) = lwpoly_verts(&out_sharp, new_h);
    assert!(closed);
    assert_eq!(verts.len(), 4, "{verts:?}");
    let expected = [(-10.0, -10.0), (110.0, -10.0), (110.0, 60.0), (-10.0, 60.0)];
    for (got, exp) in verts.iter().zip(expected) {
        assert!(close(got.0, exp.0) && close(got.1, exp.1) && close(got.2, 0.0), "got {got:?}, exp {exp:?}");
    }

    // Default (omitted corners) and explicit "round" remain rounded with corner arcs.
    for (name, op) in [
        ("default", json!({"op":"offset","handle_hex":h_hex,"distance":10,"side":"right"})),
        ("round", json!({"op":"offset","handle_hex":h_hex,"distance":10,"side":"right","corners":"round"})),
    ] {
        let out = dir.path().join(format!("{name}.dwg"));
        let r = edit_dwg(&src, &out, op).expect(name);
        let nh = Handle::new(u64::from_str_radix(r["changes"][0]["new_handle_hex"].as_str().unwrap(), 16).unwrap());
        let (_, vs) = lwpoly_verts(&out, nh);
        assert!(vs.iter().any(|v| v.2.abs() > 1e-3), "{name} should stay rounded: {vs:?}");
    }

    // Inward overshrink and unknown corners mode are refused.
    assert!(edit_dwg(
        &src,
        &dir.path().join("overshrink.dwg"),
        json!({"op":"offset","handle_hex":h_hex,"distance":30,"side":"left","corners":"sharp"}),
    ).is_err());
    assert!(edit_dwg(
        &src,
        &dir.path().join("bad_corners.dwg"),
        json!({"op":"offset","handle_hex":h_hex,"distance":10,"side":"right","corners":"miter"}),
    ).is_err());
}

#[test]
fn sharp_offset_preserves_source_arcs_and_offsets_open_l_shape() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("arc_and_open.dwg");
    create_dwg(
        &src,
        json!({
            "units": "mm",
            "entities": [
                {"type":"polyline","layer":"0","closed":true,"points":[[0,0],[100,0],[100,40],[0,40]],"bulges":[0,1,0,0]},
                {"type":"polyline","layer":"0","closed":false,"points":[[0,0],[50,0],[50,50]]}
            ]
        }),
    );
    let doc0 = DwgReader::from_file(&src).unwrap().read().unwrap();
    let mut ents: Vec<_> = doc0.entities().map(|e| e.common().handle).collect();
    ents.sort_unstable();
    let slot_h = ents[0];
    let l_h = ents[1];

    // Closed polyline with source semicircle (r=20) offset outward by 5:
    // source arc expands to r=25 (bulge stays 1.0), corners at x=0 stay sharp (bulge=0.0).
    let out_slot = dir.path().join("slot.dwg");
    let r1 = edit_dwg(
        &src,
        &out_slot,
        json!({"op":"offset","handle_hex":format!("{:X}", slot_h.value()),"distance":5,"side":"right","corners":"sharp"}),
    )
    .expect("sharp offset on arc polyline");
    let nh1 = Handle::new(u64::from_str_radix(r1["changes"][0]["new_handle_hex"].as_str().unwrap(), 16).unwrap());
    let (closed1, verts1) = lwpoly_verts(&out_slot, nh1);
    assert!(closed1);
    assert_eq!(verts1.len(), 4, "{verts1:?}");
    let arc_count = verts1.iter().filter(|v| v.2.abs() > 1e-3).count();
    assert_eq!(arc_count, 1, "only the source arc should remain: {verts1:?}");
    assert!(close(verts1[1].2, 1.0), "source semicircle bulge preserved: {verts1:?}");
    assert!(close(verts1[0].0, -5.0) && close(verts1[0].1, -5.0), "{verts1:?}");

    // Open L-shape offset left by 10 -> 3 vertices, mitered corner at (40, 10), zero arcs.
    let out_l = dir.path().join("open_l.dwg");
    let r2 = edit_dwg(
        &src,
        &out_l,
        json!({"op":"offset","handle_hex":format!("{:X}", l_h.value()),"distance":10,"side":"left","corners":"sharp"}),
    )
    .expect("sharp offset on open L-shape");
    let nh2 = Handle::new(u64::from_str_radix(r2["changes"][0]["new_handle_hex"].as_str().unwrap(), 16).unwrap());
    let (closed2, verts2) = lwpoly_verts(&out_l, nh2);
    assert!(!closed2);
    assert_eq!(verts2.len(), 3, "{verts2:?}");
    let exp2 = [(0.0, 10.0), (40.0, 10.0), (40.0, 50.0)];
    for (got, exp) in verts2.iter().zip(exp2) {
        assert!(close(got.0, exp.0) && close(got.1, exp.1) && close(got.2, 0.0), "got {got:?}, exp {exp:?}");
    }
}
