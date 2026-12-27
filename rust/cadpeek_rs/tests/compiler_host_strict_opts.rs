#![cfg(all(feature = "cli", feature = "agent-compiler"))]
use _rust_core::compiler_host::{eval_cad_script, CompilerEvalOpts};
use acadrust::{Color, DwgReader, EntityType};
use std::path::Path;

fn eval_js(code: &str, dir: &Path) -> Result<serde_json::Value, String> {
    let opts = CompilerEvalOpts {
        workspace: Some(dir.to_path_buf()),
        max_instructions: 5_000_000,
        filename: "test.js".to_owned(),
        ..Default::default()
    };
    let out = eval_cad_script(code, &opts).map_err(|e| e.to_string())?;
    Ok(out)
}

#[test]
fn drawing_rejects_unknown_options_and_accepts_bylayer_byblock_colors() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join(".git")).unwrap();
    let dwg = dir.path().join("colors.dwg");
    let ok_code = format!(
        r#"
        const d = new cad.Drawing({{ units: "mm" }});
        d.circle(0, 0, 10, {{ color: "ByLayer", lineweight: 50 }});
        d.line(0, 0, 20, 0, {{ color: "ByBlock", lineweight: "0.25mm" }});
        d.ellipse([50, 0], 10, 5, {{ color: 3, lineweight: 35 }});
        return d.save({});
        "#,
        serde_json::to_string(dwg.file_name().unwrap().to_str().unwrap()).unwrap()
    );
    let res = eval_js(&ok_code, dir.path()).expect("valid color aliases and lineweight must pass");
    assert_eq!(res["ok"], true, "{res}");

    let doc = DwgReader::from_file(&dwg).unwrap().read().unwrap();
    let circle = doc.entities().find(|e| matches!(e, EntityType::Circle(_))).unwrap();
    let line = doc.entities().find(|e| matches!(e, EntityType::Line(_))).unwrap();
    assert_eq!(circle.common().color, Color::ByLayer);
    assert_eq!(line.common().color, Color::ByBlock);

    for (label, snippet) in [
        ("unknown_circle_opt", r#"d.circle(0, 0, 10, { foobar_xyz: 1 });"#),
        ("unknown_hatch_opt", r#"d.hatch([[0,0],[10,0],[10,10],[0,10]], { bogus_key: true });"#),
        ("unknown_line_opt", r#"d.line(0, 0, 10, 10, { ltscale: 2 });"#),
        ("invalid_color_str", r#"d.circle(0, 0, 10, { color: "Red" });"#),
        ("invalid_color_num", r#"d.circle(0, 0, 10, { color: 999 });"#),
    ] {
        let bad = format!(
            r#"const d = new cad.Drawing({{ units: "mm" }}); {snippet} return d.save("{label}.dwg");"#
        );
        let err = eval_js(&bad, dir.path()).expect_err(label);
        assert!(
            err.contains("COACH_UNKNOWN_OPTION") || err.contains("COACH_INVALID_COLOR"),
            "{label}: unexpected error {err}"
        );
        assert!(
            err.contains("Remove '") || err.contains("rgb: [255, 0, 0]"),
            "{label}: error must tell AI how to fix it: {err}"
        );
    }

    // `based_on` is accepted by JS strict option checks (merged with #730).
    let ds_err = eval_js(
        r#"
        const d = new cad.Drawing({ units: "mm" });
        d.dimStyle("CHILD", { based_on: "Standard" });
        d.line(0, 0, 10, 0);
        return d.save("child_ds.dwg");
        "#,
        dir.path(),
    );
    if let Err(err) = ds_err {
        assert!(!err.contains("COACH_UNKNOWN_OPTION"), "dimStyle must accept based_on: {err}");
        assert!(!err.contains("dimStyle.text_height"), "based_on must allow omitting text_height: {err}");
    }
}
