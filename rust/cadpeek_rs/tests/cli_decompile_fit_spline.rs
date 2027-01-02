#![cfg(feature = "cli")]
//! `decompile` keeps the end tangents and the knots of fit-point splines, so its code draws the same curve.
use acadrust::entities::Spline;
use acadrust::{CadDocument, DwgReader, DwgWriter, DxfVersion, EntityType, Vector3};
use cad_kernel::curves::spline_controls;
use std::path::Path;

#[path = "support/bounded_cli.rs"]
mod bounded_cli;
use bounded_cli::{hermetic_tempdir, path_str, run_json};

fn splines(path: &Path) -> Vec<Spline> {
    let doc = DwgReader::from_file(path).expect("open DWG").read().expect("read DWG");
    let spline = |e: &EntityType| match e {
        EntityType::Spline(s) => Some((**s).clone()),
        _ => None,
    };
    doc.entities().filter_map(spline).collect()
}

#[test]
fn decompiled_fit_splines_keep_their_end_tangents_and_knots() {
    let dir = hermetic_tempdir();
    let source = dir.path().join("source.dwg");
    let mut doc = CadDocument::new();
    doc.version = DxfVersion::AC1027;
    let points = [(0.0, 0.0), (8.75, 10.0), (20.0, 4.5), (31.0, 9.25)].map(|(x, y)| Vector3::new(x, y, 0.0));
    // 0 = chord, 1 = centripetal, 2 = uniform; the vectors are not unit vectors.
    for knots in [0, 1, 2] {
        for count in [2, 4] {
            for ends in [[true, true], [true, false], [false, true], [false, false]] {
                let mut sp = Spline::from_fit_points(points[..count].to_vec());
                sp.knot_parameterization = knots;
                if ends[0] {
                    sp.begin_tangent = Vector3::new(12.75, 32.5, 0.0);
                }
                if ends[1] {
                    sp.end_tangent = Vector3::new(-0.5, 29.25, 0.0);
                }
                doc.add_entity(EntityType::Spline(Box::new(sp))).expect("add spline");
            }
        }
    }
    DwgWriter::write_to_file(&source, &doc).expect("write DWG");
    let eval = |code: &str| {
        let args = ["eval", "--workspace", path_str(dir.path()), "--code", code, "--json"];
        let mut out = run_json(&args, dir.path(), "eval");
        assert_eq!(out["ok"], true, "{out}");
        out["result"].take()
    };
    let code = eval(r#"return cad.open("source.dwg").decompile().code;"#);
    let lines: Vec<&str> = code.as_str().expect("code").lines().filter(|l| l.starts_with("d.splineFit(")).collect();
    eval(&format!("const d = new cad.Drawing({{ units: \"mm\" }});\n{}\nreturn d.save(\"copy.dwg\");", lines.join("\n")));
    let (before, after) = (splines(&source), splines(&dir.path().join("copy.dwg")));
    assert_eq!((before.len(), after.len()), (24, 24), "{lines:#?}");
    for (i, (a, b)) in before.iter().zip(&after).enumerate() {
        let case = format!("{} from {:?} {:?}", lines[i], a.begin_tangent, a.end_tangent);
        let net = |s: &Spline| spline_controls(s, |p| p).expect("controls").concat();
        let (a, b) = (net(a), net(b));
        // Without tangents, two points give a line with two controls; the copy has the same line as a cubic.
        let ends = |net: &[[f64; 4]]| vec![net[0], net[net.len() - 1]];
        let (a, b) = if a.len() == 2 { (ends(&a), ends(&b)) } else { (a, b) };
        assert_eq!(a.len(), b.len(), "{case}");
        for (p, q) in a.iter().zip(&b) {
            assert!(p.iter().zip(q).all(|(x, y)| (x - y).abs() < 1e-9), "{case}: {p:?}, copy {q:?}");
        }
    }
}
