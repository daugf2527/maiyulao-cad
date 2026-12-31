//! #1321: a saved unit is a prior, not an explicit --unit.
#![cfg(feature = "cli")]

use acadrust::{entities::LwPolyline, CadDocument, DxfWriter, EntityType, Vector2};
use serde_json::Value;
use std::path::Path;
use std::process::Command;

const CONFLICT: &str = "unit_context_conflicts_with_calibration";
/// Covers the room, its dimensions and its area label in the calibrated fixture.
const REGION: &str = "--bbox=-50,-50,650,450";

fn measure(path: &Path, args: &[&str]) -> Value {
    let mut full = vec!["--json"];
    full.extend_from_slice(args);
    serde_json::from_slice(&cli(path, &full).stdout).unwrap()
}

fn cli(path: &Path, args: &[&str]) -> std::process::Output {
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

fn stderr(path: &Path, args: &[&str]) -> String {
    String::from_utf8_lossy(&cli(path, args).stderr).into_owned()
}

fn has_conflict_hint(out: &Value) -> bool {
    out["degraded_hints"]
        .as_array()
        .is_some_and(|hints| hints.iter().any(|h| h["reason_code"] == CONFLICT))
}

/// Every XML part of an XLSX workbook, so a cell is found whether it is shared or inline.
fn xlsx_text(path: &Path) -> String {
    use std::io::Read;
    let mut zip = zip::ZipArchive::new(std::fs::File::open(path).unwrap()).unwrap();
    let mut text = String::new();
    for i in 0..zip.len() {
        let mut part = zip.by_index(i).unwrap();
        // zip 9 returns the entry name as a Result; a bad name must fail, not be skipped.
        if part.name().expect("xlsx entry name").ends_with(".xml") {
            part.read_to_string(&mut text).unwrap();
        }
    }
    text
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

#[test]
fn region_measurements_report_the_conflict_before_export() {
    let tmp = project();
    let path = calibrated(tmp.path());
    for mode in [&[REGION][..], &[REGION, "--loops"]] {
        let out = measure(&path, mode);
        assert_ne!(out["units_source"], "context_verified", "{mode:?}");
        assert_eq!(out["total_net_area_m2"], 24.0, "{mode:?}");
        assert_eq!(out["meters_per_scaled_unit"], 0.01, "{mode:?}");
        assert_eq!(out["area_m2_confidence"], "conflicted", "{mode:?}");
        assert_eq!(out["degraded"], true, "{mode:?}");
        assert!(has_conflict(&out), "{mode:?}");
        assert!(has_conflict_hint(&out), "{mode:?}");
    }
    // The workbook is written from the same result, after the conflict is recorded.
    let xlsx = tmp.path().join("region.xlsx");
    let out = measure(&path, &[REGION, "--xlsx", xlsx.to_str().unwrap()]);
    assert!(has_conflict(&out));
    assert!(xlsx_text(&xlsx).contains("Degraded=true"));
    // An explicit unit stays authoritative inside a region, and its workbook stays clean.
    let forced_xlsx = tmp.path().join("forced.xlsx");
    let forced = measure(&path, &[REGION, "--unit", "inch", "--xlsx", forced_xlsx.to_str().unwrap()]);
    assert_eq!(forced["total_net_area_m2"], 154.8384);
    assert_eq!(forced["scale_source"], "explicit_override");
    assert!(!has_conflict(&forced));
    assert!(xlsx_text(&forced_xlsx).contains("Degraded=false"));
}

#[test]
fn multi_layout_summary_names_the_conflict() {
    let tmp = project();
    let path = calibrated(tmp.path());
    for mode in [&["--layout", "all"][..], &["--layout", "all", "--loops"]] {
        let out = measure(&path, mode);
        assert!(out.get("units_source").is_none(), "{mode:?}");
        assert!(has_conflict(&out), "{mode:?}");
        assert!(has_conflict_hint(&out), "{mode:?}");
        assert!(has_conflict(&out["layouts_data"][0]), "{mode:?}");
    }
    let matched = measure(&path, &["--layout", "all", "--context", r#"{"base_unit":"cm"}"#]);
    assert_eq!(matched["units_source"], "context_verified");
    assert!(matched.get("degraded_reasons").is_none());
    assert!(matched.get("degraded_hints").is_none());
    assert!(!has_conflict(&matched["layouts_data"][0]));
}

#[test]
fn text_output_warns_for_regions_and_all_layouts() {
    let tmp = project();
    let path = calibrated(tmp.path());
    for mode in [
        &[][..],
        &["--loops"],
        &[REGION],
        &[REGION, "--loops"],
        &["--layout", "all"],
        &["--rooms"],
        &["--symbols"],
    ] {
        let err = stderr(&path, mode);
        assert!(err.contains(&format!("warning: {CONFLICT}")), "{mode:?}: {err}");
    }
    for mode in [
        &["--unit", "inch"][..],
        &[REGION, "--unit", "inch"],
        &["--layout", "all", "--unit", "inch"],
        &["--rooms", "--unit", "inch"],
        &["--symbols", "--unit", "inch"],
    ] {
        let err = stderr(&path, mode);
        assert!(!err.contains(CONFLICT), "{mode:?}: {err}");
    }
}
