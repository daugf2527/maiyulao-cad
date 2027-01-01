//! #1321: a saved unit is a prior, not an explicit --unit.
#![cfg(feature = "cli")]

use acadrust::{entities::LwPolyline, CadDocument, DxfWriter, EntityType, Vector2};
use serde_json::Value;
use std::path::Path;
use std::process::Command;

const CONFLICT: &str = "unit_context_conflicts_with_calibration";
/// Covers the room, its dimensions and its area label in the calibrated fixture.
const REGION: &str = "--bbox=-50,-50,650,450";
const REGION_REVERSED: &str = "--bbox=100000,100000,-100000,-100000";

fn measure(path: &Path, args: &[&str]) -> Value {
    let mut full = vec!["--json"];
    full.extend_from_slice(args);
    serde_json::from_slice(&cli(path, &full).stdout).unwrap()
}

fn cli(path: &Path, args: &[&str]) -> std::process::Output {
    let out = run(path, args);
    assert!(
        out.status.success(),
        "{args:?} {}",
        String::from_utf8_lossy(&out.stderr)
    );
    out
}

/// Run `measure` without requiring success.
fn run(path: &Path, args: &[&str]) -> std::process::Output {
    run_verb("measure", path, args)
}

/// Run one CLI verb from the project directory, so it reads the same saved context.
fn run_verb(verb: &str, path: &Path, args: &[&str]) -> std::process::Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_maiyulao-cad"));
    for (k, _) in std::env::vars_os() {
        if k.to_string_lossy().starts_with("CADPEEK_")
            || k.to_string_lossy().starts_with("MAIYULAO_")
        {
            cmd.env_remove(k);
        }
    }
    cmd.current_dir(path.parent().unwrap())
        .arg(verb)
        .arg(path)
        .args(args)
        .output()
        .unwrap()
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
        // zip 9 returns the entry name as a Result; a corrupt name must fail the test, not hide a part.
        if part.name().expect("xlsx entry name").ends_with(".xml") {
            part.read_to_string(&mut text).unwrap();
        }
    }
    text
}

fn project() -> tempfile::TempDir {
    project_with("base_unit = \"inch\"")
}

fn project_with(context: &str) -> tempfile::TempDir {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::create_dir(tmp.path().join(".git")).unwrap();
    std::fs::write(
        tmp.path().join(".maiyulao-context.toml"),
        format!("[context]\n{context}\n"),
    )
    .unwrap();
    tmp
}

fn approx(v: &Value, want: f64) -> bool {
    v.as_f64().is_some_and(|x| (x - want).abs() <= want.abs() * 1e-9)
}

/// Single-layout rows are the output itself; `--layout all` rows are its first layout.
fn row<'a>(out: &'a Value, mode: &[&str]) -> &'a Value {
    if mode.contains(&"all") {
        &out["layouts_data"][0]
    } else {
        out
    }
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
fn saved_auto_does_not_claim_the_drawings_own_calibration() {
    let plain = project_with("");
    let auto = project_with("base_unit = \" AuTo \"");
    let reference = calibrated(plain.path());
    let path = calibrated(auto.path());
    for mode in [
        &[][..],
        &["--loops"],
        &["--layout", "all"],
        &["--layout", "all", "--loops"],
        &["--only", "lengths"],
        &[REGION],
    ] {
        let expected = measure(&reference, mode);
        let saved = measure(&path, mode);
        assert_ne!(saved["units_source"], "context_verified", "{mode:?}");
        assert_eq!(saved["units_source"], expected["units_source"], "{mode:?}");
        let (actual, baseline) = (row(&saved, mode), row(&expected, mode));
        for key in ["units_source", "area_m2_confidence", "scale_source", "meters_per_scaled_unit"] {
            assert_eq!(actual[key], baseline[key], "{mode:?} {key}");
        }
        assert!(!has_conflict(actual), "{mode:?}");
        if !mode.contains(&"lengths") {
            let area = &actual["total_net_area_m2"];
            assert!(approx(area, 24.0), "{mode:?}: {area}");
        }
    }
    // The caller's own unit remains authoritative.
    let forced = measure(&path, &["--unit", "inch"]);
    assert!(approx(&forced["total_net_area_m2"], 154.8384));
    assert!(!has_conflict(&forced));
}

fn uncalibrated(dir: &Path) -> std::path::PathBuf {
    let path = dir.join("uncalibrated.dxf");
    std::fs::copy(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/fixtures/takeoff_bench/06_nts_uncalibrated_trap.dxf"),
        &path,
    )
    .unwrap();
    path
}

fn asks_base_unit(out: &Value) -> bool {
    out["elicitation"]["questions"]
        .as_array()
        .is_some_and(|qs| qs.iter().any(|q| q["id"] == "base_unit"))
}

fn effective_fields(out: &Value) -> Vec<&str> {
    out["context_applied"]["effective_fields"]
        .as_array()
        .map(|f| f.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default()
}

/// A saved `auto` hands the unit back to a drawing that has none ($INSUNITS=0, no
/// calibration), so `measure` and `audit` still ask for `base_unit`, and
/// `context_applied` never lists it as an effective prior.
#[test]
fn saved_auto_on_an_uncalibrated_unitless_drawing_still_asks_for_base_unit() {
    for context in ["base_unit = \" AuTo \"", "base_unit = \"auto\"\ndomain = \"aec_arch\""] {
        let tmp = project_with(context);
        let path = uncalibrated(tmp.path());
        let modes: [&[&str]; 3] = [&[], &["--loops"], &["--rooms"]];
        for mode in modes {
            let out = measure(&path, mode);
            assert!(asks_base_unit(&out), "{context:?} {mode:?}: {out}");
            assert_ne!(out["units_source"], "context_verified", "{context:?} {mode:?}");
            assert!(!effective_fields(&out).contains(&"base_unit"), "{context:?} {mode:?}: {out}");
        }
        let audit = run_verb("audit", &path, &["--json"]);
        assert!(audit.status.success(), "audit {}", String::from_utf8_lossy(&audit.stderr));
        let audit: Value = serde_json::from_slice(&audit.stdout).unwrap();
        assert!(asks_base_unit(&audit), "{context:?}: {audit}");
        assert!(!effective_fields(&audit).contains(&"base_unit"), "{context:?}: {audit}");
    }
    // An auto-only context applies nothing; a real saved unit still answers the question.
    let auto_only = project_with("base_unit = \"auto\"");
    assert!(measure(&uncalibrated(auto_only.path()), &[]).get("context_applied").is_none());
    let saved = project_with("base_unit = \"mm\"");
    let out = measure(&uncalibrated(saved.path()), &[]);
    assert!(!asks_base_unit(&out), "{out}");
    assert_eq!(effective_fields(&out), ["base_unit"], "{out}");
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

/// A saved unit applies on top of the saved scale: `mm x 10` is the drawing's own
/// 0.01 m per CAD unit, so it agrees with the calibration instead of conflicting.
#[test]
fn saved_unit_and_scale_agree_as_one_prior() {
    let tmp = project_with("base_unit = \"mm\"\nscale = 10.0");
    let path = calibrated(tmp.path());
    let modes: [&[&str]; 5] = [&[], &["--loops"], &[REGION], &[REGION, "--loops"], &["--layout", "all"]];
    for mode in modes {
        let out = measure(&path, mode);
        let r = row(&out, mode);
        assert!(approx(&r["total_net_area_m2"], 24.0), "{mode:?}: {}", r["total_net_area_m2"]);
        assert!(!has_conflict(r), "{mode:?}");
        assert!(!has_conflict_hint(&out), "{mode:?}");
        assert_eq!(out["units_source"], "context_verified", "{mode:?}");
    }
    let lengths = measure(&path, &["--only", "lengths"]);
    assert!(!has_conflict(&lengths));
    let rooms = measure(&path, &["--rooms"]);
    assert!(approx(&rooms["rooms_total_area_m2"], 24.0), "{}", rooms["rooms_total_area_m2"]);
    assert!(!has_conflict(&rooms));
    assert!(!has_conflict(&measure(&path, &["--symbols"])));
}

/// A scale saved with a conflicting unit is part of the same prior and goes with it,
/// so the drawing's calibration still yields an area instead of the manual-scale guard.
#[test]
fn saved_scale_leaves_with_a_conflicting_saved_unit() {
    let tmp = project_with("base_unit = \"inch\"\nscale = 2.0");
    let path = calibrated(tmp.path());
    let modes: [&[&str]; 6] = [
        &[],
        &["--loops"],
        &[REGION],
        &[REGION, "--loops"],
        &["--layout", "all"],
        &["--layout", "all", "--loops"],
    ];
    for mode in modes {
        let out = measure(&path, mode);
        let r = row(&out, mode);
        assert_eq!(r["total_net_area_m2"], 24.0, "{mode:?}");
        assert_eq!(r["meters_per_scaled_unit"], 0.01, "{mode:?}");
        assert_eq!(r["area_m2_confidence"], "conflicted", "{mode:?}");
        assert_ne!(r["units_source"], "context_verified", "{mode:?}");
        assert!(has_conflict(r), "{mode:?}");
        assert!(has_conflict_hint(&out), "{mode:?}");
    }
    let lengths = measure(&path, &["--only", "lengths"]);
    assert_eq!(lengths["meters_per_scaled_unit"], 0.01);
    assert!(has_conflict(&lengths));
    let rooms = measure(&path, &["--rooms"]);
    assert_eq!(rooms["rooms_total_area_m2"], 24.0);
    assert!(has_conflict(&rooms));
    assert!(has_conflict(&measure(&path, &["--symbols"])));
    // A scale the caller gives stays theirs and still meets the manual-scale guard.
    let given = measure(&path, &["--scale", "2"]);
    assert!(given["total_net_area_m2"].is_null());
    assert_eq!(given["area_m2_unavailable_reason"], "manual_scale_requires_explicit_unit");
    assert!(has_conflict(&given));
    // An explicit unit is authoritative and keeps the saved scale (inch x 2).
    let forced = measure(&path, &["--unit", "inch"]);
    assert_eq!(forced["total_net_area_m2"], 619.3536);
    assert!(!has_conflict(&forced));
}
/// The WALL room's raw area in CAD units squared (400 x 600 at DIMLFAC 10's 0.01 m).
const WALL_CAD_AREA: f64 = 240_000.0;

fn layer_area<'a>(out: &'a Value, layer: &str) -> &'a Value {
    out["by_layer"]
        .as_array()
        .and_then(|rows| rows.iter().find(|r| r["layer"] == layer))
        .map(|r| &r["closed_area"])
        .unwrap_or_else(|| panic!("no {layer} row in {out}"))
}

/// `--only layer-areas` squares the scale into each layer's area and reports the unit,
/// so a saved pair is checked against the calibration like every other area.
#[test]
fn layer_areas_check_the_saved_unit_and_scale() {
    let tmp = project_with("base_unit = \"inch\"\nscale = 2.0");
    let path = calibrated(tmp.path());
    let out = measure(&path, &["--only", "layer-areas"]);
    assert!(has_conflict(&out), "{out}");
    assert!(has_conflict_hint(&out));
    assert_eq!(out["degraded"], true);
    assert_ne!(out["units_source"], "context_verified");
    // The saved scale leaves with its unit: the area is not inflated by 2 squared.
    assert_eq!(out["measure_scale"], 1.0);
    assert!(out["measure_unit"].is_null());
    assert!(approx(layer_area(&out, "WALL"), WALL_CAD_AREA));
    // A scale the caller gives stays theirs; only the saved unit is set aside.
    let given = measure(&path, &["--only", "layer-areas", "--scale", "2"]);
    assert!(has_conflict(&given));
    assert_eq!(given["measure_scale"], 2.0);
    assert!(given["measure_unit"].is_null());
    assert!(approx(layer_area(&given, "WALL"), WALL_CAD_AREA * 4.0));
    // An explicit unit is authoritative and keeps the saved scale.
    let forced = measure(&path, &["--only", "layer-areas", "--unit", "inch"]);
    assert!(!has_conflict(&forced));
    assert_eq!(forced["measure_scale"], 2.0);
    assert_eq!(forced["measure_unit"], "inch");
    // Block counts carry no unit or scale, so nothing is compared for them.
    assert!(!has_conflict(&measure(&path, &["--only", "blocks"])));
}

#[test]
fn layer_areas_keep_an_agreeing_saved_pair() {
    let tmp = project_with("base_unit = \"mm\"\nscale = 10.0");
    let path = calibrated(tmp.path());
    let out = measure(&path, &["--only", "layer-areas"]);
    assert!(!has_conflict(&out), "{out}");
    assert!(!has_conflict_hint(&out));
    assert_eq!(out["units_source"], "context_verified");
    assert_eq!(out["measure_scale"], 10.0);
    assert_eq!(out["measure_unit"], "mm");
    assert!(approx(layer_area(&out, "WALL"), WALL_CAD_AREA * 100.0));
}

/// A saved scale that is zero, negative or not finite is rejected like a given one,
/// never dropped as a unit conflict (its product always falls outside the band).
#[test]
fn invalid_saved_scale_is_rejected_not_dropped_as_a_conflict() {
    for scale in ["0.0", "-0.0", "-2.0", "nan", "inf"] {
        let tmp = project_with(&format!("base_unit = \"inch\"\nscale = {scale}"));
        let path = calibrated(tmp.path());
        let modes: [&[&str]; 7] = [
            &[],
            &["--loops"],
            &[REGION],
            &["--layout", "all"],
            &["--only", "lengths"],
            &["--only", "layer-areas"],
            &["--rooms"],
        ];
        for mode in modes {
            let mut args = vec!["--json"];
            args.extend_from_slice(mode);
            let out = run(&path, &args);
            let text = format!(
                "{}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
            assert!(!out.status.success(), "scale={scale} {mode:?}: {text}");
            assert!(text.contains("InvalidScale"), "scale={scale} {mode:?}: {text}");
            assert!(!text.contains(CONFLICT), "scale={scale} {mode:?}: {text}");
        }
    }
    // The smallest positive saved scale is legal and still compared, not rejected.
    let tmp = project_with("base_unit = \"inch\"\nscale = 1e-300");
    let path = calibrated(tmp.path());
    assert!(has_conflict(&measure(&path, &[])));
}

/// Every takeoff reads a saved unit with the `--unit` parser: a spelling it accepts is
/// compared against the calibration everywhere, and one it rejects fails everywhere,
/// instead of rooms and symbols ignoring it (or, for `dm`, applying it on their own).
#[test]
fn saved_unit_spellings_are_read_alike_by_every_takeoff() {
    let modes: [&[&str]; 6] = [
        &[],
        &["--loops"],
        &["--only", "lengths"],
        &["--only", "layer-areas"],
        &["--rooms"],
        &["--symbols"],
    ];
    for unit in ["\u{82f1}\u{5bf8}", "inches"] {
        let tmp = project_with(&format!("base_unit = \"{unit}\""));
        let path = calibrated(tmp.path());
        for mode in modes {
            let out = measure(&path, mode);
            assert!(has_conflict(&out), "{unit} {mode:?}: {out}");
            assert_ne!(out["units_source"], "context_verified", "{unit} {mode:?}");
        }
    }
    for unit in ["dm", "km"] {
        let tmp = project_with(&format!("base_unit = \"{unit}\""));
        let path = calibrated(tmp.path());
        for mode in modes {
            let mut args = vec!["--json"];
            args.extend_from_slice(mode);
            let out = run(&path, &args);
            let text = format!(
                "{}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
            assert!(!out.status.success(), "{unit} {mode:?}: {text}");
            assert!(text.contains("InvalidUnit"), "{unit} {mode:?}: {text}");
            assert!(!text.contains(CONFLICT), "{unit} {mode:?}: {text}");
        }
        // The caller's own unit goes first, so the saved one is never read.
        let forced = measure(&path, &["--rooms", "--unit", "cm"]);
        assert!(approx(&forced["rooms_total_area_m2"], 24.0), "{unit}: {forced}");
        assert!(!has_conflict(&forced), "{unit}: {forced}");
    }
}

/// `audit --domain aec --json` output, requiring success.
fn audit_aec(path: &Path) -> Value {
    let out = run_verb("audit", path, &["--domain", "aec", "--json"]);
    assert!(out.status.success(), "audit {}", String::from_utf8_lossy(&out.stderr));
    serde_json::from_slice(&out.stdout).unwrap()
}

/// `audit --domain aec` rooms and `measure --rooms` resolve the saved unit and scale
/// as one prior: the same conversion, the same conflict verdict, the same area.
fn assert_audit_rooms_match_measure(path: &Path, conflict: bool) {
    let rooms = measure(path, &["--rooms"]);
    let audit = audit_aec(path);
    let meta = &audit["aec"]["virtual_rooms_meta"];
    assert!(meta.is_object(), "{audit}");
    assert_eq!(has_conflict(meta), conflict, "{meta}");
    assert_eq!(has_conflict(&rooms), conflict, "{rooms}");
    let (audit_mm, rooms_mm) = (&meta["unit_to_mm"], &rooms["rooms_meta"]["unit_to_mm"]);
    assert!(approx(audit_mm, rooms_mm.as_f64().unwrap()), "audit {audit_mm} vs measure {rooms_mm}");
    assert!(approx(audit_mm, 10.0), "{meta}");
    if let Some(area) = rooms["rooms_total_area_m2"].as_f64() {
        assert!(approx(&audit["aec"]["virtual_rooms_total_area_m2"], area), "{audit}");
    }
}

#[test]
fn audit_rooms_keep_an_agreeing_saved_pair() {
    let tmp = project_with("base_unit = \"mm\"\nscale = 10.0");
    let path = calibrated(tmp.path());
    assert_audit_rooms_match_measure(&path, false);
    assert!(approx(&audit_aec(&path)["aec"]["virtual_rooms_total_area_m2"], 24.0));
}

#[test]
fn audit_rooms_drop_a_saved_scale_with_its_conflicting_unit() {
    let tmp = project_with("base_unit = \"inch\"\nscale = 2.0");
    let path = calibrated(tmp.path());
    assert_audit_rooms_match_measure(&path, true);
}

/// Without a calibration of its own the drawing takes the saved unit times the saved
/// scale (10 mm per CAD unit), not the bare unit that is 10x off.
#[test]
fn audit_rooms_apply_the_saved_scale_without_a_calibration() {
    let tmp = project_with("base_unit = \"mm\"\nscale = 10.0");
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
    assert_audit_rooms_match_measure(&path, false);
}

/// An invalid saved scale fails audit's room extraction visibly instead of being
/// ignored or reported as a unit conflict.
#[test]
fn audit_rooms_reject_an_invalid_saved_scale() {
    for scale in ["0.0", "-2.0", "nan"] {
        let tmp = project_with(&format!("base_unit = \"mm\"\nscale = {scale}"));
        let path = calibrated(tmp.path());
        let out = run_verb("audit", &path, &["--domain", "aec", "--json"]);
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(out.status.success(), "scale={scale}: {}", String::from_utf8_lossy(&out.stderr));
        assert!(text.contains("virtual_rooms_extraction_failed"), "scale={scale}: {text}");
        assert!(text.contains("InvalidScale"), "scale={scale}: {text}");
        assert!(!text.contains(CONFLICT), "scale={scale}: {text}");
    }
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
    for mode in [&[][..], &["--loops"], &[REGION], &[REGION, "--loops"], &["--layout", "all"]] {
        let err = stderr(&path, mode);
        assert!(err.contains(&format!("warning: {CONFLICT}")), "{mode:?}: {err}");
    }
    for mode in [&["--unit", "inch"][..], &[REGION, "--unit", "inch"], &["--layout", "all", "--unit", "inch"]] {
        let err = stderr(&path, mode);
        assert!(!err.contains(CONFLICT), "{mode:?}: {err}");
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
        assert!(has_conflict(&out) && has_conflict_hint(&out), "{mode:?}");
        let args = [&["--context", r#"{"base_unit":"cm"}"#][..], mode].concat();
        let matched = measure(&path, &args);
        assert_eq!(matched["units_source"], "context_verified", "{mode:?}");
        assert!(!has_conflict(&matched), "{mode:?}");
    }
    assert!(stderr(&path, &[REGION_REVERSED]).contains(&format!("warning: {CONFLICT}")));
}
