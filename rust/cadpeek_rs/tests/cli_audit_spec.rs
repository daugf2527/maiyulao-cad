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

    let all = run_audit(&["audit", path, "--layout", "all", "--spec", "--json"]);
    assert_eq!(&all["spec_audit"], sa);
    let sheets = all["layouts_data"].as_array().expect("sheets");
    assert!(!sheets.is_empty());
    assert!(sheets.iter().all(|sheet| sheet.get("spec_audit").is_none()));

    let js = run_audit(&[
        "eval", "--workspace", dir.path().to_str().expect("workspace"), "--code",
        r#"const p = "bad_spec.dxf";
           return [cad.audit(p, {spec: true}), cad.open(p).audit({spec: true}),
                   cad.audit(p, {spec: false}), cad.audit(p)];"#,
    ]);
    let calls = js["result"].as_array().expect("JS audit results");
    assert_eq!(calls.len(), 4);
    assert_eq!(&calls[0]["spec_audit"], sa);
    assert_eq!(&calls[1]["spec_audit"], sa);
    assert!(calls[2].get("spec_audit").is_none());
    assert!(calls[3].get("spec_audit").is_none());

    let py = _rust_core::command_dispatch::pyo3_audit_json_with_spec(path, "auto", true, None, true)
        .expect("Python dispatch");
    assert_eq!(&serde_json::from_str::<Value>(&py).expect("JSON")["spec_audit"], sa);
    use cad_web::WebCadBackend;
    let backend = _rust_core::web_host::NativeWebBackend::new_shared();
    for layout in ["auto", "all"] {
        let checked = backend.audit_with_spec(&dxf, layout, true).expect("Web audit");
        assert_eq!(&checked["spec_audit"], sa);
        let plain = backend.audit(&dxf, layout).expect("plain Web audit");
        assert!(plain.get("spec_audit").is_none());
    }
}

/// A misused `spec` must reach every caller as the same INVALID_ARGS the CLI reports,
/// while the project audit that never asked for it keeps working.
#[test]
fn audit_spec_misuse_is_invalid_args_on_cli_and_js() {
    let dir = tempfile::TempDir::new().expect("tempdir");
    let dxf = dir.path().join("one.dxf");
    std::fs::write(
        &dxf,
        "0\nSECTION\n2\nENTITIES\n0\nLINE\n8\n0\n10\n0\n20\n0\n11\n1\n21\n0\n0\nENDSEC\n0\nEOF\n",
    )
    .expect("write dxf");
    let root = dir.path().to_str().expect("utf8 dir");

    let out = Command::new(env!("CARGO_BIN_EXE_maiyulao-cad"))
        .args(["audit", root, "--spec", "--json"])
        .output()
        .expect("run maiyulao-cad audit");
    assert!(!out.status.success(), "directory --spec must fail");
    let err: Value = serde_json::from_slice(&out.stdout).expect("error json");
    assert_eq!(err["error_code"], "INVALID_ARGS", "{err}");

    let js = run_audit(&[
        "eval", "--workspace", root, "--code",
        r#"const msg = (f) => { try { f(); return null; } catch (e) { return String(e.message); } };
           const project = cad.audit(".", {spec: false});
           return [msg(() => cad.audit("one.dxf", {spec: "true"})),
                   msg(() => cad.audit("one.dxf", {spec: 1})),
                   msg(() => cad.open("one.dxf").audit({spec: "yes"})),
                   msg(() => cad.audit(".", {spec: true})),
                   "spec_audit" in project,
                   "spec_audit" in cad.audit("one.dxf", {spec: null})];"#,
    ]);
    let got = js["result"].as_array().expect("JS results");
    assert_eq!(got.len(), 6, "{js}");
    for (i, case) in got[..4].iter().enumerate() {
        let message = case.as_str().unwrap_or_else(|| panic!("case {i} was accepted: {js}"));
        assert!(message.starts_with("InvalidArgs: audit: spec "), "case {i}: {message}");
        let classified = _rust_core::error_classify::classify_error_message(message);
        assert_eq!(classified.code, "INVALID_ARGS", "case {i}: {message}");
    }
    assert_eq!(got[4], Value::Bool(false), "{js}");
    assert_eq!(got[5], Value::Bool(false), "{js}");
}
