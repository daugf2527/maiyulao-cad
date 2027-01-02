#![cfg(feature = "cli")]
//! #878: `decompile().code` redraws every ELLIPSE with its exact parameter span.
//! A full ellipse stays closed with its area, and a real near-full open arc
//! stays open with the very same end parameter, in DWG and in DXF.
use acadrust::{DwgReader, DxfReader, EntityType};
use serde_json::Value;
use std::f64::consts::{PI, TAU};
use std::path::Path;

#[path = "support/bounded_cli.rs"]
mod bounded_cli;
use bounded_cli::{hermetic_tempdir, path_str, run_json};

fn eval(ws: &Path, code: &str) -> Value {
    let args = ["eval", "--workspace", path_str(ws), "--code", code, "--json"];
    let mut out = run_json(&args, ws, "eval");
    assert_eq!(out["ok"], true, "{out}\n{code}");
    out["result"].take()
}

/// `(start, end, ratio)` of every ELLIPSE the file holds.
fn params(path: &Path) -> Vec<(f64, f64, f64)> {
    let doc = if path.extension().is_some_and(|e| e == "dwg") {
        DwgReader::from_file(path).expect("open DWG").read().expect("read DWG")
    } else {
        DxfReader::from_file(path).expect("open DXF").read().expect("read DXF")
    };
    doc.entities()
        .filter_map(|e| match e {
            EntityType::Ellipse(el) => Some((el.start_parameter, el.end_parameter, el.minor_axis_ratio)),
            _ => None,
        })
        .collect()
}

struct Case {
    call: &'static str,
    closed: bool,
    area: Option<f64>,
    /// Whether the decompiled call writes parameters at all.
    writes_params: bool,
}

const CASES: &[Case] = &[
    // Positive: the issue's full ellipse, which used to come back as `endParamRad: 6.283185`.
    Case { call: "d.ellipse([0, 0], 20, 10);", closed: true, area: Some(PI * 200.0), writes_params: false },
    // Positive: a full turn that does not start at 0 keeps its start and stays closed.
    Case { call: "d.ellipse([5, 5], [20, 0], 0.5, { startParamRad: 1, endParamRad: 1 + 2 * Math.PI });", closed: true, area: Some(PI * 200.0), writes_params: true },
    // Negative: real near-full open arcs must stay open, with the very same span.
    Case { call: "d.ellipse([0, 0], [20, 0], 0.5, { startParamRad: 0, endParamRad: 2 * Math.PI - 1e-7 });", closed: false, area: None, writes_params: true },
    Case { call: "d.ellipse([0, 0], [20, 0], 0.5, { startParamRad: 0.3, endParamRad: 0.3 + 2 * Math.PI - 2e-7 });", closed: false, area: None, writes_params: true },
    // Control: an ordinary elliptic arc from geometric angles.
    Case { call: "d.ellipse([0, 0], 100, 50, { startAngleDeg: 30, endAngleDeg: 135 });", closed: false, area: None, writes_params: true },
];

fn measure(ws: &Path, file: &str) -> Vec<Value> {
    let v = eval(ws, &format!(r#"return cad.open({file:?}).entities({{ type: "ELLIPSE" }}).map(e => [e.length, e.area, e.closed]);"#));
    v.as_array().expect("entities").clone()
}

#[test]
fn redraw_keeps_distinct_radii_endpoints_and_block_parameters() {
    for (i, draw) in [
        "d.circle(1,2,10); d.circle(1,2,9.9999996);",
        "d.line(21.0000004,1,21.0000006,1);",
        "d.block('B', b=>b.line(0,0,100000000,0)); d.insert('B',0,0,{rotation:0.0000004,scale_x:1.0000004});",
        "d.arc(0,0,1000000,0,0.0000004);",
    ].iter().enumerate() {
        let dir = hermetic_tempdir();
        let ws = dir.path();
        let code = eval(ws, &format!(
            "const d=new cad.Drawing({{units:'mm'}}); {draw} d.save('a.dwg'); d.close(); return cad.open('a.dwg').decompile({{include_code:true}}).code;"
        ));
        let js = code.as_str().expect("decompiled drawing");
        eval(ws, &format!("{js}\nd.save('b.dwg'); return true;"));
        let quantities = |file: &str| {
            let r = run_json(&["measure", path_str(&ws.join(file)), "--json"], ws, "measure");
            (r["total_linear_length"].clone(), r["total_net_area"].clone())
        };
        let original = quantities("a.dwg");
        assert!(original.0.as_f64().is_some_and(|x| x > 0.0));
        assert_eq!(original, quantities("b.dwg"), "case {i}: {js}");
    }
}

#[test]
fn decompiled_ellipses_keep_their_closure_area_and_exact_span() {
    for ext in ["dwg", "dxf"] {
        for (i, case) in CASES.iter().enumerate() {
            let dir = hermetic_tempdir();
            let ws = dir.path();
            let orig = format!("orig{i}.{ext}");
            let rebuilt = format!("rebuilt{i}.{ext}");
            let code = eval(
                ws,
                &format!(
                    "const d = new cad.Drawing({{ units: \"mm\" }});\n{}\nd.save({orig:?});\nreturn cad.open({orig:?}).decompile({{ include_code: true }}).code;",
                    case.call
                ),
            );
            let code = code.as_str().expect("code").to_owned();
            let line = code.lines().find(|l| l.contains(".ellipse(")).unwrap_or_else(|| panic!("{ext} #{i}: no ellipse in\n{code}"));
            assert_eq!(line.contains("ParamRad"), case.writes_params, "{ext} #{i}: {line}");
            assert!(!line.contains("6.283185,") && !line.contains("6.283185 "), "{ext} #{i}: six-decimal turn in {line}");
            eval(ws, &format!("{code}\nd.save({rebuilt:?});\nreturn true;"));

            let (a, b) = (params(&ws.join(&orig)), params(&ws.join(&rebuilt)));
            assert_eq!((a.len(), b.len()), (1, 1), "{ext} #{i}: {line}");
            let ((s0, e0, r0), (s1, e1, r1)) = (a[0], b[0]);
            assert_eq!(r0.to_bits(), r1.to_bits(), "{ext} #{i}: ratio {r0} vs {r1}");
            if case.closed {
                assert_eq!(cad_kernel::transform::positive_sweep(s1, e1), Some(TAU), "{ext} #{i}: [{s1}, {e1}] from {line}");
                assert!((s0.rem_euclid(TAU) - s1.rem_euclid(TAU)).abs() <= 4.0 * f64::EPSILON, "{ext} #{i}: start {s0} vs {s1}");
            } else {
                // Exact bits: what the source file held is what the redraw holds.
                assert_eq!((s0.to_bits(), e0.to_bits()), (s1.to_bits(), e1.to_bits()), "{ext} #{i}: [{s0}, {e0}] vs [{s1}, {e1}] from {line}");
                assert_ne!(cad_kernel::transform::positive_sweep(s1, e1), Some(TAU), "{ext} #{i}: near-full arc promoted to a full turn");
            }

            let (m0, m1) = (measure(ws, &orig), measure(ws, &rebuilt));
            assert_eq!((m0.len(), m1.len()), (1, 1));
            let (m0, m1) = (&m0[0], &m1[0]);
            assert_eq!(m0[2], Value::Bool(case.closed), "{ext} #{i}: source {m0}");
            assert_eq!(m1[2], Value::Bool(case.closed), "{ext} #{i}: redraw {m1} from {line}");
            let (l0, l1) = (m0[0].as_f64().expect("length"), m1[0].as_f64().expect("length"));
            assert!((l0 - l1).abs() <= 1e-9 * l0.max(1.0), "{ext} #{i}: length {l0} vs {l1}");
            match case.area {
                Some(want) => {
                    for m in [m0, m1] {
                        let got = m[1].as_f64().unwrap_or_else(|| panic!("{ext} #{i}: no area in {m}"));
                        assert!((got - want).abs() <= 1e-9 * want, "{ext} #{i}: area {got} vs {want} ({line})");
                    }
                }
                None => assert_eq!(m0[1], m1[1], "{ext} #{i}: open arcs share their (lack of) area"),
            }
        }
    }
}

/// A source DXF can carry a wrapped or empty interval that Drawing cannot create.
fn decompile_interval(ws: &Path, start: f64, nz: f64) -> Value {
    use acadrust::{entities::Ellipse, types::Vector3, CadDocument, DxfWriter};

    let mut doc = CadDocument::new();
    let mut el = Ellipse::from_center_axes(Vector3::ZERO, Vector3::new(20.0, 0.0, 0.0), 0.5);
    el.start_parameter = start;
    el.end_parameter = 1.0;
    el.normal = Vector3::new(0.0, 0.0, nz);
    doc.add_entity(EntityType::Ellipse(Box::new(el))).expect("add ellipse");
    DxfWriter::new(&doc).write_to_file(ws.join("source.dxf")).expect("write ellipse");
    eval(ws, "return cad.open('source.dxf', {layout:'Model'}).decompile({include_code:true});")
}

#[test]
fn wrapped_ellipse_replays_the_same_arc_on_both_normals() {
    for nz in [1.0, -1.0] {
        let dir = hermetic_tempdir();
        let ws = dir.path();
        let out = decompile_interval(ws, 4.0, nz);
        assert_eq!(out["loss_report"]["replayable"], true, "{out}");
        assert_eq!(out["loss_report"]["lossy"], false, "{out}");
        let code = out["code"].as_str().expect("decompiled drawing");
        eval(ws, &format!("{code}\nd.save('rebuilt.dxf'); return true;"));
        let arcs = params(&ws.join("rebuilt.dxf"));
        assert_eq!(arcs.len(), 1, "{code}");
        let (start, end, ratio) = arcs[0];
        let sweep = TAU - 3.0;
        assert!((end - start - sweep).abs() < 1e-12, "{code}");
        for k in [0.0, 0.5, 1.0] {
            let t = 4.0 + k * sweep;
            let u = start + (if nz > 0.0 { k } else { 1.0 - k }) * (end - start);
            assert!((t.cos() - u.cos()).abs() < 1e-12, "{code}");
            assert!((nz * 0.5 * t.sin() - ratio * u.sin()).abs() < 1e-12, "{code}");
        }
    }
}

#[test]
fn zero_sweep_ellipse_is_reported_and_skipped() {
    let dir = hermetic_tempdir();
    let out = decompile_interval(dir.path(), 1.0, 1.0);
    let report = &out["loss_report"];
    assert_eq!(report["lossy"], true, "{out}");
    assert_eq!(report["replayable"], false, "{out}");
    assert_eq!(report["emitted_entity_count"], 0, "{out}");
    assert_eq!(report["skipped_by_type"]["Ellipse(invalid)"], 1, "{out}");
    assert!(!out["code"].as_str().unwrap().contains(".ellipse("), "{out}");
}
