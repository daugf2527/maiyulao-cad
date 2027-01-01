//! #1321: a saved unit is a prior, not an explicit --unit.
#![cfg(feature = "cli")]

use acadrust::{entities::LwPolyline, CadDocument, DxfWriter, EntityType, Vector2};
use serde_json::Value;
use std::path::Path;
use std::process::Command;

const CONFLICT: &str = "unit_context_conflicts_with_calibration";

const REGION: &str = "--bbox=-100000,-100000,100000,100000";
/// The same region with its corners swapped; CLI and MCP pass it through as given.
const REGION_REVERSED: &str = "--bbox=100000,100000,-100000,-100000";

fn run(path: &Path, args: &[&str]) -> std::process::Output {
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
    serde_json::from_slice(&run(path, &[&["--json"][..], args].concat()).stdout).unwrap()
}

/// Text output: (stdout, whether stderr carries the conflict warning).
fn measure_text(path: &Path, args: &[&str]) -> (String, bool) {
    let out = run(path, args);
    let warned = String::from_utf8_lossy(&out.stderr)
        .lines()
        .any(|l| l.starts_with(&format!("warning: {CONFLICT}: ")));
    (String::from_utf8_lossy(&out.stdout).into_owned(), warned)
}

fn hints_conflict(hints: &Value) -> bool {
    hints
        .as_array()
        .is_some_and(|hints| hints.iter().any(|h| h["reason_code"] == CONFLICT))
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
            // The summed summary repeats the row's warning instead of looking verified.
            assert!(hints_conflict(&out["degraded_hints"]), "{mode:?}");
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
        assert!(hints_conflict(&row["degraded_hints"]));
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
fn region_and_multi_layout_report_the_unit_source() {
    let tmp = project();
    let path = calibrated(tmp.path());
    for mode in [&[REGION][..], &[REGION, "--loops"]] {
        let out = measure(&path, mode);
        assert_eq!(out["total_net_area_m2"], 24.0, "{mode:?}");
        assert_eq!(out["area_m2_confidence"], "conflicted", "{mode:?}");
        assert_ne!(out["units_source"], "context_verified", "{mode:?}");
        assert!(has_conflict(&out) && hints_conflict(&out["degraded_hints"]), "{mode:?}");
    }
    // Text output has no JSON hints, so the same reason goes to stderr.
    let (stdout, warned) = measure_text(&path, &[REGION, "--loops"]);
    assert!(stdout.contains("(Some(24.0) m2)"), "{stdout}");
    assert!(warned);
    assert!(measure_text(&path, &[REGION]).1);
    assert!(measure_text(&path, &["--layout", "all"]).1);
    assert!(measure_text(&path, &["--layout", "all", "--loops"]).1);
}

#[test]
fn region_and_multi_layout_stay_quiet_without_a_conflict() {
    let tmp = project();
    let path = calibrated(tmp.path());
    let matched = ["--context", r#"{"base_unit":"cm"}"#];
    for extra in [&[REGION][..], &["--layout", "all"]] {
        let args = [&matched[..], extra].concat();
        let out = measure(&path, &args);
        assert_eq!(out["units_source"], "context_verified", "{extra:?}");
        assert!(!hints_conflict(&out["degraded_hints"]), "{extra:?}");
        assert!(!measure_text(&path, &args).1, "{extra:?}");
        let forced = [&["--unit", "inch"][..], extra].concat();
        assert!(!hints_conflict(&measure(&path, &forced)["degraded_hints"]), "{extra:?}");
        assert!(!measure_text(&path, &forced).1, "{extra:?}");
    }
}

#[test]
fn reversed_region_decides_on_the_measured_region() {
    let tmp = project();
    let path = calibrated(tmp.path());
    for mode in [&[REGION_REVERSED][..], &[REGION_REVERSED, "--loops"]] {
        let out = measure(&path, mode);
        assert_eq!(out["total_net_area_m2"], 24.0, "{mode:?}");
        assert_eq!(out["meters_per_scaled_unit"], 0.01, "{mode:?}");
        assert_eq!(out["area_m2_confidence"], "conflicted", "{mode:?}");
        assert_ne!(out["units_source"], "context_verified", "{mode:?}");
        assert!(has_conflict(&out) && hints_conflict(&out["degraded_hints"]), "{mode:?}");
        // A matching project unit must not be flagged just because the box is reversed.
        let args = [&["--context", r#"{"base_unit":"cm"}"#][..], mode].concat();
        let matched = measure(&path, &args);
        assert_eq!(matched["units_source"], "context_verified", "{mode:?}");
        assert!(!has_conflict(&matched), "{mode:?}");
    }
    assert!(measure_text(&path, &[REGION_REVERSED]).1);
}

/// `Degraded=...` note and units source shown by the XLSX Summary sheet.
fn xlsx_summary(xlsx: &Path) -> (String, String) {
    use calamine::{open_workbook, Data, Reader, Xlsx};
    let mut wb: Xlsx<_> = open_workbook(xlsx).unwrap();
    let sheet = wb.worksheet_range("Summary").unwrap();
    let cells: Vec<String> = sheet
        .rows()
        .flatten()
        .filter_map(|c| match c {
            Data::String(s) => Some(s.clone()),
            _ => None,
        })
        .collect();
    let subtitle = cells.iter().find(|c| c.starts_with("File: ")).unwrap().clone();
    let degraded = cells.iter().find(|c| c.starts_with("Degraded=")).unwrap().clone();
    (subtitle, degraded)
}

#[test]
fn xlsx_export_matches_the_json_unit_decision() {
    let tmp = project();
    let path = calibrated(tmp.path());
    for (name, extra) in [
        ("conflict.xlsx", &[][..]),
        ("matched.xlsx", &["--context", r#"{"base_unit":"cm"}"#][..]),
    ] {
        let xlsx = tmp.path().join(name);
        let xlsx_arg = xlsx.to_str().unwrap();
        let args = [extra, &["--xlsx", xlsx_arg][..]].concat();
        let out = measure(&path, &args);
        let (subtitle, degraded) = xlsx_summary(&xlsx);
        let source = out["units_source"].as_str().unwrap();
        assert!(subtitle.contains(&format!("({source})")), "{name}: {subtitle}");
        assert!(
            degraded.starts_with(&format!("Degraded={},", out["degraded"])),
            "{name}: {degraded}"
        );
        if name == "conflict.xlsx" {
            assert_eq!(out["degraded"], true);
            assert!(!subtitle.contains("context_verified"), "{subtitle}");
        } else {
            assert_eq!(source, "context_verified");
        }
        // The text CLI writes the same workbook before printing.
        std::fs::remove_file(&xlsx).unwrap();
        run(&path, &args);
        assert_eq!(xlsx_summary(&xlsx), (subtitle, degraded), "{name}");
    }
}
