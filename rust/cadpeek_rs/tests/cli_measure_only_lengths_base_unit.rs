#![cfg(feature = "cli")]
//! #1320: `measure --only lengths` must feed the scale it resolved from drawing evidence into
//! the `base_unit` elicitation question.
//!
//! `01_dimlfac10_unitless.dxf` is `$INSUNITS = 0`, but `DIMLFAC = 10` corroborated by its
//! `"24.0m²"` area label calibrates it to 0.01 m per CAD unit, so asking for its base unit
//! claims "no calibrated dimensions" while recommending a unit that inflates the 24 m² room.
//! A truly uncalibrated unitless sheet (`06_nts_uncalibrated_trap.dxf`) must still be asked,
//! and `--only blocks` / `--only layer-areas` resolve no scale and stay as they were.
use serde_json::Value;

pub mod support;
use support::hermetic_cmd;

const BENCH: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../tests/fixtures/takeoff_bench");
const CALIBRATED: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../tests/fixtures/takeoff_bench/01_dimlfac10_unitless.dxf"
);
const UNCALIBRATED: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../tests/fixtures/takeoff_bench/06_nts_uncalibrated_trap.dxf"
);

fn measure(drawing: &str, args: &[&str]) -> Value {
    let out = hermetic_cmd()
        .current_dir(BENCH)
        .args(["measure", drawing, "--json"])
        .args(args)
        .output()
        .expect("spawn maiyulao-cad");
    let stdout = String::from_utf8_lossy(&out.stdout);
    serde_json::from_str(&stdout)
        .unwrap_or_else(|e| panic!("{args:?} did not print JSON: {e}\nstdout: {stdout}"))
}

fn question_ids(out: &Value) -> Vec<String> {
    out["elicitation"]["questions"]
        .as_array()
        .map(|qs| {
            qs.iter()
                .filter_map(|q| q["id"].as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

fn base_unit_question(out: &Value) -> Option<Value> {
    out["elicitation"]["questions"]
        .as_array()?
        .iter()
        .find(|q| q["id"] == "base_unit")
        .cloned()
}

#[test]
fn calibrated_unitless_drawing_is_not_asked_for_base_unit_by_only_lengths() {
    let out = measure(CALIBRATED, &["--only", "lengths"]);
    assert_eq!(out["only"], "lengths", "{out}");
    // The scale that answers `base_unit` is the one the projection actually resolved.
    let m_per_unit = out["meters_per_scaled_unit"].as_f64().expect("calibrated scale");
    assert!((m_per_unit - 0.01).abs() <= 1e-12, "{out}");
    assert_eq!(out["scale_source"], "dimlfac×area_label_corroborated", "{out}");
    assert!(
        !question_ids(&out).iter().any(|id| id == "base_unit"),
        "a calibrated $INSUNITS=0 drawing must not be asked for its base unit: {out}"
    );
    // The calibration is a signal, never a new response field.
    assert!(out.get("calibrated_m_per_unit").is_none(), "{out}");
}

#[test]
fn uncalibrated_unitless_drawing_is_still_asked_for_base_unit_by_only_lengths() {
    let out = measure(UNCALIBRATED, &["--only", "lengths"]);
    assert_eq!(out["only"], "lengths", "{out}");
    assert!(out["meters_per_scaled_unit"].is_null(), "{out}");
    let question = base_unit_question(&out)
        .unwrap_or_else(|| panic!("an uncalibrated $INSUNITS=0 drawing still needs its base unit: {out}"));
    // The recommendation is untouched: identical to the full `measure` question.
    assert_eq!(
        question,
        base_unit_question(&measure(UNCALIBRATED, &[])).expect("full measure asks base_unit"),
    );
}

#[test]
fn a_manual_unit_or_scale_override_is_not_drawing_evidence() {
    // `--unit` is the caller's guess, not the drawing's calibration.
    let unit = measure(CALIBRATED, &["--only", "lengths", "--unit", "mm"]);
    assert_eq!(unit["scale_source"], "explicit_override", "{unit}");
    assert!(
        (unit["meters_per_scaled_unit"].as_f64().expect("scale") - 0.001).abs() <= 1e-15,
        "{unit}"
    );
    assert!(
        question_ids(&unit).iter().any(|id| id == "base_unit"),
        "{unit}"
    );
    // A `--scale` that would stack on the calibration leaves no usable scale at all.
    let scale = measure(CALIBRATED, &["--only", "lengths", "--scale", "2.0"]);
    assert_eq!(scale["scale_source"], "uncalibrated", "{scale}");
    assert!(scale["meters_per_scaled_unit"].is_null(), "{scale}");
    assert!(
        question_ids(&scale).iter().any(|id| id == "base_unit"),
        "{scale}"
    );
}

#[test]
fn blocks_and_layer_areas_only_modes_carry_no_calibration_hint() {
    for mode in ["blocks", "layer-areas"] {
        let out = measure(CALIBRATED, &["--only", mode]);
        assert_eq!(out["only"], mode, "{out}");
        assert!(
            out["meters_per_scaled_unit"].is_null(),
            "{mode} resolves no scale: {out}"
        );
        assert!(
            question_ids(&out).iter().any(|id| id == "base_unit"),
            "{mode} keeps its unchanged elicitation: {out}"
        );
    }
}

#[test]
fn full_measure_scale_and_area_are_unchanged_by_the_elicitation_hint() {
    let out = measure(CALIBRATED, &[]);
    assert_eq!(out["scale_source"], "dimlfac×area_label_corroborated", "{out}");
    assert!(
        (out["meters_per_scaled_unit"].as_f64().expect("scale") - 0.01).abs() <= 1e-12,
        "{out}"
    );
    assert!(
        (out["total_net_area_m2"].as_f64().expect("area") - 24.0).abs() <= 1e-9,
        "{out}"
    );
}
