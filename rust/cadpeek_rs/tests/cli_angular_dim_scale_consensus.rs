#![cfg(feature = "cli")]
//! #1713: an angular dimension measures degrees, not a length, so it must never
//! enter the override/scale evidence that calibrates a `NOT TO SCALE` sheet.
//!
//! A unitless (`$INSUNITS = 0`) drawing that says `NOT TO SCALE` and
//! `ALL DIMENSIONS IN mm` must abstain from area and linear calibration. Adding
//! three plain angular dimensions (`30`, `60`, `90` degrees) used to inject
//! `(30, 30)`, `(60, 60)`, `(90, 90)` ratio-1.0 pairs into `override_pairs`,
//! outvote the NTS abstention and fabricate a verified `1 CAD unit = 1 mm`
//! scale with a 10,000x wrong area.

use acadrust::entities::{Dimension, DimensionAngular3Pt, LwPolyline, LwVertex, Text};
use acadrust::{CadDocument, DxfWriter, EntityType, Vector2, Vector3};
use serde_json::Value;
use std::path::Path;

pub mod support;
use support::{hermetic_cmd, hermetic_tempdir};

/// 100 x 100 CAD-unit schematic square with NTS + unit notes, optionally plus
/// the three angular dimensions from the issue reproduction.
fn sheet(with_angular: bool) -> CadDocument {
    let mut doc = CadDocument::new();
    doc.header.insertion_units = 0;
    let mut square = LwPolyline::new();
    square.is_closed = true;
    for (x, y) in [(0.0, 0.0), (100.0, 0.0), (100.0, 100.0), (0.0, 100.0)] {
        square.vertices.push(LwVertex::new(Vector2::new(x, y)));
    }
    doc.add_entity(EntityType::LwPolyline(square)).unwrap();
    doc.add_entity(EntityType::Text(Box::new(
        Text::with_value("NOT TO SCALE", Vector3::new(0.0, 120.0, 0.0)).with_height(5.0),
    )))
    .unwrap();
    doc.add_entity(EntityType::Text(Box::new(
        Text::with_value("ALL DIMENSIONS IN mm", Vector3::new(0.0, 140.0, 0.0)).with_height(5.0),
    )))
    .unwrap();
    if with_angular {
        for (i, deg) in [30.0f64, 60.0, 90.0].into_iter().enumerate() {
            let ox = i as f64 * 40.0;
            let rad = deg.to_radians();
            let vertex = Vector3::new(ox, 0.0, 0.0);
            let p1 = Vector3::new(ox + 20.0, 0.0, 0.0);
            let p2 = Vector3::new(ox + 20.0 * rad.cos(), 20.0 * rad.sin(), 0.0);
            let mid = Vector3::new(ox + 15.0 * (rad / 2.0).cos(), 15.0 * (rad / 2.0).sin(), 0.0);
            let mut dim = DimensionAngular3Pt::new(vertex, p1, p2);
            dim.definition_point = mid;
            dim.base.text = format!("{}", deg as i32);
            doc.add_entity(EntityType::Dimension(Box::new(Dimension::Angular3Pt(dim))))
                .unwrap();
        }
    }
    doc
}

fn measure(path: &Path, args: &[&str]) -> Value {
    let output = hermetic_cmd()
        .arg("measure")
        .arg(path)
        .arg("--json")
        .args(args)
        .output()
        .expect("spawn maiyulao-cad");
    assert!(
        output.status.success(),
        "measure {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).expect("measure json")
}

fn write_sheet(dir: &Path, name: &str, with_angular: bool) -> std::path::PathBuf {
    let path = dir.join(name);
    DxfWriter::new(&sheet(with_angular))
        .write_to_file(&path)
        .unwrap();
    path
}

#[test]
fn angular_dimensions_do_not_break_nts_abstention() {
    let dir = hermetic_tempdir();
    let control = write_sheet(dir.path(), "control.dxf", false);
    let angular = write_sheet(dir.path(), "angular.dxf", true);

    let c = measure(&control, &[]);
    assert!(c["total_net_area_m2"].is_null(), "control: {c}");
    assert_eq!(c["area_m2_confidence"], "unavailable", "control: {c}");
    assert_eq!(c["scale_source"], "uncalibrated", "control: {c}");
    assert_eq!(
        c["area_m2_unavailable_reason"], "not_to_scale",
        "control: {c}"
    );

    let a = measure(&angular, &[]);
    for key in [
        "total_net_area_m2",
        "area_m2_confidence",
        "scale_source",
        "area_m2_unavailable_reason",
    ] {
        assert_eq!(a[key], c[key], "angular {key}: {a}");
    }
    assert!(a["calibrated_scale"].is_null(), "angular: {a}");
}

#[test]
fn angular_dimensions_do_not_calibrate_only_lengths() {
    let dir = hermetic_tempdir();
    let control = write_sheet(dir.path(), "control.dxf", false);
    let angular = write_sheet(dir.path(), "angular.dxf", true);

    let c = measure(&control, &["--only", "lengths"]);
    let a = measure(&angular, &["--only", "lengths"]);
    assert!(c["meters_per_scaled_unit"].is_null(), "control: {c}");
    assert_eq!(c["scale_source"], "uncalibrated", "control: {c}");
    assert_eq!(
        c["length_unit_unavailable_reason"], "not_to_scale",
        "control: {c}"
    );
    for key in [
        "meters_per_scaled_unit",
        "scale_source",
        "length_unit_unavailable_reason",
    ] {
        assert_eq!(a[key], c[key], "angular {key}: {a}");
    }
}
