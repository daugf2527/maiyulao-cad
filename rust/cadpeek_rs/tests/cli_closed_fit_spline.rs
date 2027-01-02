//! A closed spline through fit points ends where it starts, also with end tangents.
#![cfg(feature = "cli")]

use acadrust::{DxfReader, EntityType};
use std::process::Command;

fn add(options: &str) -> acadrust::entities::Spline {
    let dir = tempfile::tempdir().unwrap();
    let script = format!(
        "const d = new cad.Drawing(); \
         d.splineFit([[0,0],[100,0],[100,100],[0,100]], {{ closed: true, {options} }}); \
         return d.save('out.dxf').ok;"
    );
    let run = Command::new(env!("CARGO_BIN_EXE_maiyulao-cad"))
        .current_dir(dir.path())
        .args(["eval", "--code", &script])
        .output()
        .unwrap();
    assert!(
        run.status.success(),
        "{}",
        String::from_utf8_lossy(&run.stdout)
    );
    let doc = DxfReader::from_file(dir.path().join("out.dxf"))
        .unwrap()
        .read()
        .unwrap();
    let spline = doc.entities().find_map(|e| match e {
        EntityType::Spline(s) => Some((**s).clone()),
        _ => None,
    });
    spline.expect("a SPLINE")
}

#[test]
fn a_closed_fit_spline_keeps_its_closing_segment_with_any_tangents() {
    for options in [
        "",
        "startTangent: [1, 0]",
        "endTangent: [0, -1]",
        "startTangent: [1, 0], endTangent: [0, -1]",
    ] {
        let sp = add(options);
        assert!(sp.flags.closed, "{options}");
        // Four segments of a Bezier chain: 3 * 4 + 1 control points.
        assert_eq!(sp.control_points.len(), 13, "{options}");
        assert_eq!(
            sp.control_points.first(),
            sp.control_points.last(),
            "{options}"
        );
    }
}
