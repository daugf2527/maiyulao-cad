#![cfg(feature = "cli")]
//! #1856: a two-point fit and its degree-elevated cubic describe the same segment.

use acadrust::entities::Spline;
use acadrust::{DxfReader, EntityType, Vector3};
use std::fmt::Write;
use std::path::Path;

#[path = "support/bounded_cli.rs"]
mod bounded_cli;
use bounded_cli::{hermetic_tempdir, path_str, run_json};

// Start with literal DXF tags because the writer already materializes fit-only splines.
fn fixture(nested: bool, controls: &[f64], color: u16) -> String {
    let mut dxf = String::from("0\nSECTION\n2\nHEADER\n9\n$ACADVER\n1\nAC1027\n0\nENDSEC\n");
    if nested {
        dxf.push_str("0\nSECTION\n2\nBLOCKS\n0\nBLOCK\n8\n0\n2\nSHAPE\n70\n0\n10\n0\n20\n0\n3\nSHAPE\n");
    } else {
        dxf.push_str("0\nSECTION\n2\nENTITIES\n");
    }
    let knots = if controls.is_empty() { 0 } else { 8 };
    write!(
        dxf,
        "0\nSPLINE\n5\n100\n100\nAcDbEntity\n8\n0\n62\n{color}\n100\nAcDbSpline\n\
         70\n8\n71\n3\n72\n{knots}\n73\n{}\n74\n2\n210\n0\n220\n0\n230\n1\n",
        controls.len()
    )
    .unwrap();
    if !controls.is_empty() {
        dxf.push_str("40\n0\n40\n0\n40\n0\n40\n0\n40\n1\n40\n1\n40\n1\n40\n1\n");
        for x in controls {
            write!(dxf, "10\n{x}\n20\n0\n30\n0\n").unwrap();
        }
    }
    dxf.push_str("11\n0\n21\n0\n31\n0\n11\n9\n21\n0\n31\n0\n");
    if nested {
        dxf.push_str("0\nENDBLK\n8\n0\n0\nENDSEC\n0\nSECTION\n2\nENTITIES\n\
                      0\nINSERT\n8\n0\n2\nSHAPE\n10\n20\n20\n30\n");
    }
    dxf.push_str("0\nENDSEC\n0\nEOF\n");
    dxf
}

fn read_spline(path: &Path) -> Spline {
    let doc = DxfReader::from_file(path).unwrap().read().unwrap();
    let curve = doc.entities().find_map(|entity| match entity {
        EntityType::Spline(s) => Some((**s).clone()),
        _ => None,
    });
    curve.expect("SPLINE")
}

#[test]
fn save_as_dxf_preserves_the_fit_line() {
    let dir = hermetic_tempdir();
    let src = dir.path().join("fit.dxf");
    std::fs::write(&src, fixture(false, &[], 256)).unwrap();
    let point = |x| Vector3::new(x, 0., 0.);
    let fit = Spline::from_fit_points(vec![point(0.), point(9.)]);
    let before = read_spline(&src);
    assert!(before.control_points.is_empty());
    assert_eq!(before.fit_points, fit.fit_points);

    let code = r#"return cad.open("fit.dxf").saveAs("copy.dxf");"#;
    let args = ["eval", "--workspace", path_str(dir.path()), "--code", code, "--json"];
    let result = run_json(&args, dir.path(), "save");
    assert_eq!(result["ok"], true, "{result}");
    let after = read_spline(&dir.path().join("copy.dxf"));
    assert_eq!(after.fit_points, fit.fit_points);
    assert_eq!(after.control_points, [0., 3., 6., 9.].map(point));
}

#[test]
fn diff_accepts_degree_elevation_but_keeps_real_edits() {
    for nested in [false, true] {
        let dir = hermetic_tempdir();
        let src = dir.path().join("fit.dxf");
        std::fs::write(&src, fixture(nested, &[], 256)).unwrap();
        for (name, xs, color, modified) in [
            ("exact", [0., 3., 6., 9.], 256, 0),
            ("backtrack", [0., 12., -3., 9.], 256, 1),
            ("uneven", [0., 1.5, 7.5, 9.], 256, 1),
            ("red", [0., 3., 6., 9.], 1, 1),
        ] {
            let dst = dir.path().join(format!("{name}.dxf"));
            std::fs::write(&dst, fixture(nested, &xs, color)).unwrap();
            let args = ["diff", path_str(&src), path_str(&dst), "--layout", "Model", "--no-rotate", "--json"];
            let diff = run_json(&args, dir.path(), name);
            assert_eq!(diff["modified"], modified, "{name}, nested={nested}: {diff}");
            assert_eq!(diff["unchanged"], 1 - modified, "{name}, nested={nested}: {diff}");
        }
    }
}
