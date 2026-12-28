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
        d.dimStyle("CHILD", { based_on: "Standard", scale: 50 });
        d.line(0, 0, 10, 0);
        return d.save("child_ds.dwg");
        "#,
        dir.path(),
    );
    let saved_ds = ds_err.expect("dimStyle must accept based_on + scale");
    assert_eq!(saved_ds["ok"], true);
    let child_ds_doc = DwgReader::from_file(dir.path().join("child_ds.dwg")).unwrap().read().unwrap();
    assert_eq!(child_ds_doc.dim_styles.get("CHILD").unwrap().dimscale, 50.0);

    // 1. CoachError extends Error and preserves code/message/detail even when detail has Infinity/NaN.
    for (label, snippet, code, num_text) in [
        ("inf", "d.circle(0, 0, Infinity);", "COACH_INVALID_DIMENSION", "Infinity"),
        ("nan", "d.circle(0, 0, NaN);", "COACH_INVALID_DIMENSION", "NaN"),
        (
            "sketch_nan",
            "cad.sketch().point(\"p0\", NaN, 0);",
            "COACH_INVALID_POINT",
            "NaN",
        ),
    ] {
        let raw_err = eval_cad_script(
            &format!("const d = new cad.Drawing({{ units: \"mm\" }}); {snippet}"),
            &CompilerEvalOpts {
                workspace: Some(dir.path().to_path_buf()),
                max_instructions: 5_000_000,
                filename: format!("{label}.js"),
                ..Default::default()
            },
        )
        .expect_err(label);
        assert_eq!(raw_err["error_code"], code, "{label}: {raw_err}");
        assert_eq!(raw_err["name"], "CoachError", "{label}: {raw_err}");
        assert_ne!(raw_err["message"], "[object Object]", "{label}: {raw_err}");
        let detail_str = raw_err["detail"].to_string();
        assert!(detail_str.contains(num_text), "{label}: expected {num_text} in detail: {detail_str}");
    }
    let catch_res = eval_js(
        r#"
        try {
          new cad.Drawing().circle(0, 0, Infinity);
        } catch (e) {
          return {
            isError: e instanceof Error,
            isCoach: e instanceof cad.CoachError,
            code: e.code,
            str: String(e),
            inf: e.detail.actual === Infinity,
          };
        }
        "#,
        dir.path(),
    )
    .expect("CoachError try/catch check");
    assert_eq!(catch_res["result"]["isError"], true);
    assert_eq!(catch_res["result"]["isCoach"], true);
    assert_eq!(catch_res["result"]["code"], "COACH_INVALID_DIMENSION");
    assert_eq!(catch_res["result"]["inf"], true);
    assert!(
        catch_res["result"]["str"].as_str().unwrap_or("").starts_with("CoachError: "),
        "{}",
        catch_res["result"]["str"]
    );

    // 2. toSpec() returns isolated copy that survives d.save() internal buffer draining.
    let tospec_res = eval_js(
        r#"
        const d = new cad.Drawing({ units: "mm" });
        d.layer("L1", { color: 3 });
        d.block("B1", b => b.rect(0, 0, 10, 10));
        d.insert("B1", 0, 0, { layer: "L1" });
        const spec = d.toSpec();
        d.save("tospec_keep.dwg");
        return {
          ents: spec.entities.length,
          blocks: spec.blocks.length,
          layers: spec.layers.length,
        };
        "#,
        dir.path(),
    )
    .expect("toSpec isolation check");
    assert_eq!(tospec_res["result"]["ents"], 1);
    assert_eq!(tospec_res["result"]["blocks"], 1);
    assert_eq!(tospec_res["result"]["layers"], 1);

    // 3. EditTransaction.linearDim + strict option validation on Drawing / save / open / decompile + Sketch side enum.
    let tx_res = eval_js(
        r#"
        const d = new cad.Drawing({ units: "mm" });
        d.line(0, 0, 100, 0);
        d.save("tx_dim_src.dwg");
        const doc = cad.open("tx_dim_src.dwg", { layout: "Model", auto_rotate: false });
        const commit = doc.beginEdit().linearDim([0, 0], [100, 0], { offset: 20 }).commit("tx_dim_out.dwg");
        doc.close();
        return { ok: commit.ok };
        "#,
        dir.path(),
    )
    .expect("EditTransaction.linearDim");
    assert_eq!(tx_res["result"]["ok"], true);

    for (label, snippet) in [
        ("drawing_unknown", r#"new cad.Drawing({ verison_typo: "AC1027" });"#),
        ("drawing_cap", r#"new cad.Drawing({ max_entities: 500001 });"#),
        ("save_unknown", r#"const d = new cad.Drawing(); d.line(0,0,1,0); d.save("x.dwg", { includeEntities_typo: true });"#),
        ("open_unknown", r#"cad.open("tx_dim_src.dwg", { layuot_typo: "Model" });"#),
        ("decompile_unknown", r#"cad.open("tx_dim_src.dwg").decompile({ includeHidden_typo: true });"#),
    ] {
        let err = eval_js(snippet, dir.path()).expect_err(label);
        assert!(
            err.contains("COACH_UNKNOWN_OPTION") || err.contains("COACH_INVALID_OPTIONS"),
            "{label}: unexpected {err}"
        );
    }

    // 4. Sketch .d.ts tangent / circleTangent documented side enums all work without HOST_ERROR.
    let sk_res = eval_js(
        r#"
        const sk = cad.sketch()
          .point("c0", 0, 0, { fixed: true })
          .point("c1", 25, 0)
          .point("l0", -10, 5, { fixed: true })
          .point("l1", 10, 5)
          .line("tan", "l0", "l1")
          .circle("k0", "c0", 5, { fixedRadius: true })
          .circle("k1", "c1", 5, { fixedRadius: true })
          .tangent("tan", "k0", { side: "auto" })
          .circleTangent("k0", "k1", { side: "exterior" })
          .solve();
        return { ok: sk.ok };
        "#,
        dir.path(),
    )
    .expect("Sketch documented side enums must work");
    assert_eq!(sk_res["result"]["ok"], true);
}
