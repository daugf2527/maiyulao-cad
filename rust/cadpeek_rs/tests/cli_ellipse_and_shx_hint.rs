#![cfg(all(feature = "cli", feature = "agent-compiler"))]

use _rust_core::compiler_host::{eval_cad_script, CompilerEvalOpts};
use acadrust::{DxfReader, EntityType};
use std::path::Path;

fn eval(ws: &Path, code: &str) -> Result<serde_json::Value, String> {
    let opts = CompilerEvalOpts {
        workspace: Some(ws.to_path_buf()),
        filename: "ellipse_check.js".to_owned(),
        ..CompilerEvalOpts::default()
    };
    eval_cad_script(code, &opts).map_err(|e| e.to_string())
}

#[test]
fn ellipse_overloads_validate_ratio_and_save_refuses_overwrite() {
    let dir = tempfile::TempDir::new().expect("tempdir");
    std::fs::create_dir(dir.path().join(".git")).expect("create .git");

    let ok = eval(
        dir.path(),
        r#"
const d = new cad.Drawing({ units: "mm" });
d.ellipse([0, 0], [260, 0], 0.65);
d.ellipse([0, 500], 260, 169);
return d.save("ell.dxf");
"#,
    )
    .expect("valid ellipses should save");
    assert_eq!(ok["ok"], true);

    let doc = DxfReader::from_file(dir.path().join("ell.dxf"))
        .expect("open ell.dxf")
        .read()
        .expect("read ell.dxf");
    let ratios: Vec<f64> = doc
        .entities()
        .filter_map(|e| match e {
            EntityType::Ellipse(el) => Some(el.minor_axis_ratio),
            _ => None,
        })
        .collect();
    assert_eq!(ratios.len(), 2);
    for r in ratios {
        assert!((r - 0.65).abs() < 1e-6, "expected ratio 0.65, got {r}");
    }

    // Vector ratio > 1.0 rejected with actionable DXF 40 guidance
    let bad_ratio = eval(
        dir.path(),
        r#"
const d = new cad.Drawing({ units: "mm" });
d.ellipse([0, 0], [100, 0], 1.5);
return d.save("bad_ratio.dxf");
"#,
    )
    .expect_err("ratio > 1 must fail");
    assert!(
        bad_ratio.contains("COACH_INVALID_ELLIPSE_RATIO") && bad_ratio.contains("Fix:"),
        "{bad_ratio}"
    );

    // Numeric ry <= 0 explains semi-axis radius vs vector+ratio
    let bad_ry = eval(
        dir.path(),
        r#"
const d = new cad.Drawing({ units: "mm" });
d.ellipse([0, 0], 260, -1);
return d.save("bad_ry.dxf");
"#,
    )
    .expect_err("ry <= 0 must fail");
    assert!(bad_ry.contains("semi-axis radius"), "{bad_ry}");

    // save() refuses overwriting an existing file
    let ow = eval(
        dir.path(),
        r#"
const d = new cad.Drawing({ units: "mm" });
d.line([0, 0], [10, 0]);
return d.save("ell.dxf");
"#,
    )
    .expect_err("overwrite must fail");
    assert!(ow.contains("already exists"), "{ow}");

    // Default Drawing missing_shx_fonts hint explains CJK fallback clearly via real CLI JSON.
    let png = dir.path().join("ell.png");
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_maiyulao-cad"))
        .args([
            "render",
            dir.path().join("ell.dxf").to_str().unwrap(),
            "-o",
            png.to_str().unwrap(),
            "--json",
        ])
        .output()
        .expect("run render");
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let body: serde_json::Value =
        serde_json::from_slice(&out.stdout).expect("valid render json");
    if let Some(hints) = body["degraded_hints"].as_array() {
        if let Some(shx) = hints
            .iter()
            .find(|h| h["reason_code"].as_str() == Some("missing_shx_fonts"))
        {
            let msg = shx["message"].as_str().unwrap_or("");
            assert!(
                msg.contains("Noto Sans CJK") && msg.contains("does not block viewing"),
                "unexpected missing_shx_fonts hint: {msg}"
            );
        }
    }
    // Also verify the canonical hint directly from reason_codes via a DXF with default Standard style + text.
    let txt_dxf = dir.path().join("txt.dxf");
    eval(
        dir.path(),
        r#"
const d = new cad.Drawing({ units: "mm" });
d.text([0, 0], "测试中文", { height: 5 });
return d.save("txt.dxf");
"#,
    )
    .expect("save txt.dxf");
    let out_t = std::process::Command::new(env!("CARGO_BIN_EXE_maiyulao-cad"))
        .args([
            "render",
            txt_dxf.to_str().unwrap(),
            "-o",
            dir.path().join("txt.png").to_str().unwrap(),
            "--json",
        ])
        .output()
        .expect("run render txt.dxf");
    assert!(out_t.status.success(), "{}", String::from_utf8_lossy(&out_t.stderr));
    let body_t: serde_json::Value =
        serde_json::from_slice(&out_t.stdout).expect("valid render json");
    let reasons = body_t["degraded_reasons"].as_array();
    if reasons.is_some_and(|r| r.iter().any(|v| v.as_str().is_some_and(|s| s.starts_with("missing_shx_fonts(")))) {
        let shx_msg = body_t["degraded_hints"]
            .as_array()
            .and_then(|arr| arr.iter().find(|h| h["reason_code"] == "missing_shx_fonts"))
            .and_then(|h| h["message"].as_str())
            .expect("expected missing_shx_fonts entry in degraded_hints");
        assert!(
            shx_msg.contains("Noto Sans CJK") && shx_msg.contains("does not block viewing"),
            "unexpected txt missing_shx_fonts hint: {shx_msg}"
        );
    }
}
