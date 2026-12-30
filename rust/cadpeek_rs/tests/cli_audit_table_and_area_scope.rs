#![cfg(feature = "cli")]
use serde_json::Value;
use std::path::Path;

pub mod support;
use support::hermetic_cmd;

fn fixture(rel: &str) -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures")
        .join(rel)
}

fn run_json(args: &[&str]) -> Value {
    let out = hermetic_cmd()
        .args(args)
        .output()
        .expect("spawn maiyulao-cad");
    assert!(
        out.status.success(),
        "maiyulao-cad {args:?} failed ({:?}): {}",
        out.status.code(),
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout)
        .unwrap_or_else(|e| panic!("invalid JSON for {args:?}: {e}"))
}

#[test]
fn canteen_audit_skips_schedule_table_cells_and_measure_states_area_scope() {
    let src = fixture("public_dwgs/canteen.dwg");
    assert!(src.is_file(), "expected {}", src.display());
    let src_s = src.to_str().expect("utf-8 fixture path");

    let audit = run_json(&["audit", src_s, "--json"]);
    let checks = audit["area_checks"].as_array().expect("area_checks array");
    let bogus_one_m2 = checks
        .iter()
        .filter(|ac| {
            ac["status"].as_str() == Some("mismatch")
                && ac["matched_loop_area_m2"].as_f64() == Some(1.0)
        })
        .count();
    assert_eq!(
        bogus_one_m2, 0,
        "schedule table cells must not produce false 1.0 m2 mismatches: {checks:?}"
    );
    if checks.is_empty() {
        assert_eq!(
            audit["area_checks_unavailable_reason"].as_str(),
            Some("claimed_areas_inside_table_use_measure_rooms"),
            "unexpected audit reason: {audit}"
        );
    }

    let stats = run_json(&["measure", src_s, "--json"]);
    assert_eq!(
        stats["area_scope"].as_str(),
        Some("all_visible_closed_loops"),
        "unexpected measure stats: {stats}"
    );
    assert!(
        stats["area_scope_note"]
            .as_str()
            .is_some_and(|n| n.contains("--rooms")),
        "area_scope_note must point to --rooms: {stats}"
    );

    let render_help = hermetic_cmd()
        .args(["render", "--help"])
        .output()
        .expect("spawn render --help");
    assert!(render_help.status.success());
    let render_help_text = String::from_utf8_lossy(&render_help.stdout);
    assert!(
        render_help_text.contains("import-pdf"),
        "render --help must redirect PDF -> DWG/DXF callers to import-pdf:\n{render_help_text}"
    );

    let import_help = hermetic_cmd()
        .args(["import-pdf", "--help"])
        .output()
        .expect("spawn import-pdf --help");
    assert!(import_help.status.success());
    let help_text = String::from_utf8_lossy(&import_help.stdout);
    assert!(
        help_text.contains("recover") && help_text.contains("visual"),
        "import-pdf --help must document unified recover default and visual mode:\n{help_text}"
    );
}
