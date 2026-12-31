//! #1321: a saved unit is a prior, not an explicit --unit.
#![cfg(feature = "cli")]

use acadrust::{entities::LwPolyline, CadDocument, DxfWriter, EntityType, Vector2};
use serde_json::Value;
use std::path::Path;
use std::process::Command;

const CONFLICT: &str = "unit_context_conflicts_with_calibration";

fn run_measure(path: &Path, args: &[&str]) -> std::process::Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_maiyulao-cad"));
    for (k, _) in std::env::vars_os() {
        if k.to_string_lossy().starts_with("CADPEEK_")
            || k.to_string_lossy().starts_with("MAIYULAO_")
        {
            cmd.env_remove(k);
        }
    }
    let out = cmd
        .current_dir(path.parent().unwrap())
        .arg("measure")
        .arg(path)
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{args:?} {}",
        String::from_utf8_lossy(&out.stderr)
    );
    out
}

fn measure(path: &Path, args: &[&str]) -> Value {
    let out = run_measure(path, &[&["--json"][..], args].concat());
    serde_json::from_slice(&out.stdout).unwrap()
}

/// Text output has no degraded_reasons, so the conflict must reach stderr.
fn text_warning(path: &Path, args: &[&str]) -> bool {
    String::from_utf8_lossy(&run_measure(path, args).stderr).contains(CONFLICT)
}

fn project() -> tempfile::TempDir {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::create_dir(tmp.path().join(".git")).unwrap();
    std::fs::write(
        tmp.path().join(".maiyulao-context.toml"),
        "[context]\nbase_unit = \"inch\"\n",
    )
    .unwrap();
    tmp
}

fn calibrated(dir: &Path) -> std::path::PathBuf {
    let path = dir.join("calibrated.dxf");
    std::fs::copy(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/fixtures/takeoff_bench/01_dimlfac10_unitless.dxf"),
        &path,
    )
    .unwrap();
    path
}

fn has_conflict(out: &Value) -> bool {
    out["degraded_reasons"]
        .as_array()
        .is_some_and(|reasons| reasons.iter().any(|r| r == CONFLICT))
}

#[test]
fn saved_inches_do_not_replace_corroborated_centimeters() {
    let tmp = project();
    let path = calibrated(tmp.path());
    for mode in [
        &[][..],
        &["--loops"],
        &["--layout", "all"],
        &["--layout", "all", "--loops"],
    ] {
        let out = measure(&path, mode);
        assert_ne!(out["units_source"], "context_verified", "{mode:?}");
        let row = if mode.contains(&"all") {
            &out["layouts_data"][0]
        } else {
            &out
        };
        assert_eq!(row["total_net_area_m2"], 24.0, "{mode:?}");
        assert_eq!(row["meters_per_scaled_unit"], 0.01);
        assert_eq!(row["area_m2_confidence"], "conflicted");
        assert_eq!(row["scale_source"], "dimlfac\u{d7}area_label_corroborated");
        assert_eq!(row["degraded"], true);
        assert!(has_conflict(row));
        assert!(row["degraded_hints"]
            .as_array()
            .unwrap()
            .iter()
            .any(|h| h["reason_code"] == CONFLICT));
        if mode.contains(&"--loops") {
            assert_eq!(row["loops"][0]["area_m2"], 24.0);
        }
    }
}

#[test]
fn other_takeoffs_use_the_same_calibration() {
    let tmp = project();
    let path = calibrated(tmp.path());
    let lengths = measure(&path, &["--only", "lengths"]);
    assert_eq!(lengths["meters_per_scaled_unit"], 0.01);
    assert_ne!(lengths["units_source"], "context_verified");
    assert!(has_conflict(&lengths));
    let rooms = measure(&path, &["--rooms"]);
    assert_eq!(rooms["rooms_total_area_m2"], 24.0);
    assert!(has_conflict(&rooms));
    assert!(has_conflict(&measure(&path, &["--symbols"])));
}

#[test]
fn explicit_override_and_matching_context_are_preserved() {
    let tmp = project();
    let path = calibrated(tmp.path());
    let forced = measure(&path, &["--unit", "inch"]);
    assert_eq!(forced["total_net_area_m2"], 154.8384);
    assert_eq!(forced["scale_source"], "explicit_override");
    assert!(!has_conflict(&forced));
    let matched = measure(&path, &["--context", r#"{"base_unit":"cm"}"#]);
    assert_eq!(matched["total_net_area_m2"], 24.0);
    assert_eq!(matched["area_m2_confidence"], "context_verified");
    assert!(!has_conflict(&matched));
}

#[test]
fn saved_prior_does_not_bypass_manual_scale_guard() {
    let tmp = project();
    let path = calibrated(tmp.path());
    let out = measure(&path, &["--scale", "2"]);
    assert!(out["total_net_area_m2"].is_null());
    assert_eq!(out["area_m2_confidence"], "unavailable");
    assert_eq!(
        out["area_m2_unavailable_reason"],
        "manual_scale_requires_explicit_unit"
    );
    assert!(has_conflict(&out));
    let forced = measure(&path, &["--unit", "inch", "--scale", "2"]);
    assert_eq!(forced["total_net_area_m2"], 619.3536);
    assert!(!has_conflict(&forced));
}

#[test]
fn agreement_band_is_inclusive_and_needs_an_independent_vote() {
    use _rust_core::scene_ir::context_unit_conflicts;
    for saved in [0.98, 1.0, 1.02] {
        assert!(!context_unit_conflicts(saved, Some(1.0)));
    }
    for saved in [0.9799, 1.0201] {
        assert!(context_unit_conflicts(saved, Some(1.0)));
        assert!(!context_unit_conflicts(saved, None));
    }
}

#[test]
fn agreement_band_is_relative_to_the_reference_conversion() {
    use _rust_core::scene_ir::{unit_conversion_disagrees, UNIT_AGREEMENT_BAND};
    assert_eq!(UNIT_AGREEMENT_BAND, 0.02);
    // Unit-note checks pass the header as reference; a saved unit passes the calibration.
    assert!(!unit_conversion_disagrees(0.98, 1.0));
    assert!(unit_conversion_disagrees(1.0, 0.98));
    assert!(!unit_conversion_disagrees(0.0101, 0.01));
    assert!(unit_conversion_disagrees(0.0254, 0.01));
    assert!(unit_conversion_disagrees(0.001, 0.01));
}

#[test]
fn conflict_names_come_from_the_shared_registries() {
    use cad_plugin_api::{ReasonCode, CONFIDENCE_CONFLICTED};
    assert_eq!(CONFIDENCE_CONFLICTED, "conflicted");
    assert_eq!(
        _rust_core::scene_ir::UNIT_CONTEXT_CONFLICT,
        ReasonCode::UnitContextConflictsWithCalibration.as_str()
    );
    assert_eq!(
        cad_plugin_api::reason_codes::from_str(CONFLICT),
        Some(ReasonCode::UnitContextConflictsWithCalibration)
    );
}

#[test]
fn text_output_warns_when_the_saved_unit_is_set_aside() {
    let tmp = project();
    let path = calibrated(tmp.path());
    assert!(text_warning(&path, &[]));
    assert!(text_warning(&path, &["--loops"]));
    assert!(!text_warning(&path, &["--unit", "inch"]));
    assert!(!text_warning(&path, &["--context", r#"{"base_unit":"cm"}"#]));
}

#[test]
fn paper_sheets_keep_the_saved_unit_and_never_borrow_the_model_vote() {
    let tmp = project();
    let path = tmp.path().join("sheet.dxf");
    let spec = serde_json::json!({
        "units": "m",
        "entities": [
            {"type":"rect", "from":[0,0], "to":[10,10]},
            {"type":"dimension", "axis":"x", "from":[0,0], "to":[10,0], "offset":-2},
            {"type":"dimension", "axis":"x", "from":[0,0], "to":[8,0], "offset":-4},
            {"type":"dimension", "axis":"x", "from":[0,0], "to":[6,0], "offset":-6},
            {"type":"text", "at":[20,20], "height":1, "value":"ALL DIMENSIONS ARE IN MM"}
        ],
        "layouts": [{
            "name":"Sheet", "paper_mm":[210,148],
            "viewports":[{"center":[105,74], "size":[110,110], "view_center":[5,5], "view_height":16}]
        }]
    });
    _rust_core::drawing::create(&spec, path.to_str().unwrap()).unwrap();
    let out = measure(&path, &["--layout", "all"]);
    let row = |name: &str| {
        out["layouts_data"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["active_layout"] == name)
            .unwrap_or_else(|| panic!("no {name} row in {out}"))
    };
    let model = row("Model");
    assert_eq!(model["scale_source"], "note", "{model}");
    assert_eq!(model["total_net_area_m2"], 0.0001, "{model}");
    assert_eq!(model["area_m2_confidence"], "conflicted");
    assert_ne!(model["units_source"], "context_verified");
    assert!(has_conflict(model));
    let sheet = row("Sheet");
    assert_eq!(sheet["units_source"], "context_verified", "{sheet}");
    assert!(!has_conflict(sheet), "{sheet}");
    // One conflicted layout is enough to withdraw the summary's context verification.
    assert_ne!(out["units_source"], "context_verified");
}

#[test]
fn uncalibrated_model_still_uses_project_units() {
    let tmp = project();
    let path = tmp.path().join("no_dims.dxf");
    let mut doc = CadDocument::new();
    doc.header.insertion_units = 0;
    let mut pl = LwPolyline::new();
    for (x, y) in [(0., 0.), (100., 0.), (100., 100.), (0., 100.)] {
        pl.add_point(Vector2::new(x, y));
    }
    pl.close();
    doc.add_entity(EntityType::LwPolyline(pl)).unwrap();
    DxfWriter::new(&doc).write_to_file(&path).unwrap();
    let out = measure(&path, &[]);
    assert_eq!(out["total_net_area_m2"], 6.4516);
    assert_eq!(out["units_source"], "context_verified");
    assert!(!has_conflict(&out));
}
