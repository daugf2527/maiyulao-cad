#![cfg(feature = "cli")]

use serde_json::Value;
use std::process::Command;

fn run_audit(args: &[&str]) -> Value {
    let out = Command::new(env!("CARGO_BIN_EXE_maiyulao-cad"))
        .args(args)
        .output()
        .expect("run maiyulao-cad audit");
    assert!(
        out.status.success(),
        "audit failed: stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).expect("valid audit json")
}

#[test]
fn audit_spec_flag_is_opt_in_and_reports_dxf_violations() {
    let dir = tempfile::TempDir::new().expect("tempdir");
    let dxf = dir.path().join("bad_spec.dxf");
    let content = concat!(
        "0\nSECTION\n2\nHEADER\n9\n$ACADVER\n1\nAC1032\n0\nENDSEC\n",
        "0\nSECTION\n2\nENTITIES\n",
        "0\nMTEXT\n5\n10\n8\n0\n10\n0.0\n20\n0.0\n30\n0.0\n40\n5.0\n44\n9.0\n1\nBAD\n",
        "0\nELLIPSE\n5\n11\n8\n0\n10\n0.0\n20\n0.0\n30\n0.0\n11\n10.0\n21\n0.0\n31\n0.0\n40\n1.5\n41\n0.0\n42\n6.283185307179586\n",
        "0\nENDSEC\n0\nEOF\n",
    );
    std::fs::write(&dxf, content).expect("write dxf");
    let path = dxf.to_str().expect("utf8 path");

    // Without --spec, existing audit JSON schema stays unchanged.
    let plain = run_audit(&["audit", path, "--json"]);
    assert!(plain.get("spec_audit").is_none(), "{plain}");

    // With --spec, explicit Autodesk DXF Reference violations are reported.
    let with_spec = run_audit(&["audit", path, "--spec", "--json"]);
    let sa = &with_spec["spec_audit"];
    let findings = sa["findings"].as_array().expect("findings array");
    let codes: Vec<&str> = findings
        .iter()
        .filter_map(|f| f["code"].as_str())
        .collect();
    assert!(
        codes.contains(&"mtext_line_spacing_out_of_range"),
        "expected mtext_line_spacing_out_of_range in {codes:?}"
    );
    assert!(
        codes.contains(&"ellipse_invalid_ratio"),
        "expected ellipse_invalid_ratio in {codes:?}"
    );
    assert!(sa["error_count"].as_u64().unwrap_or(0) >= 2, "{sa}");
}
