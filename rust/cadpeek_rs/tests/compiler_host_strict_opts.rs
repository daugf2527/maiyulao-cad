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
            "new cad.Sketch().point(\"p0\", NaN, 0);",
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
        const sk = new cad.Sketch()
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

#[test]
fn hatch_and_insert_reject_explicit_bad_options_before_staging() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join(".git")).unwrap();
    let out = eval_js(
        r#"
        const d = new cad.Drawing();
        const ring = [[0,0], [10,0], [10,10], [0,10]];
        const invalid = [];
        function check(method, key, value, other) {
            const opts = Object.assign({}, other);
            opts[key] = value;
            try {
                if (method === "hatch") d.hatch(ring, opts);
                else d.insert("B", [0,0], opts);
            } catch (e) {
                if (e instanceof cad.CoachError && e.code === "COACH_INVALID_OPTIONS" &&
                    e.message.includes(method + "." + key) && Object.is(e.detail.actual, value)) return;
            }
            invalid.push(method + "." + key + "=" + String(value));
        }
        for (const v of [NaN, Infinity, -Infinity, "2", null, false]) {
            for (const k of ["scale", "pattern_scale", "angleDeg", "pattern_angle"]) check("hatch", k, v);
            for (const k of ["scale", "scale_x", "scale_y", "rotation", "rotation_deg"]) check("insert", k, v);
        }
        for (const v of [0, -2]) {
            check("hatch", "scale", v);
            check("hatch", "pattern_scale", v);
            check("insert", "scale", v);
        }
        check("insert", "scale_x", 0);
        check("insert", "scale_y", 0);
        for (const v of ["", "  ", 0, 42, null]) check("hatch", "pattern", v);
        for (const v of ["yes", 0, null]) check("hatch", "double", v);
        check("hatch", "scale", NaN, { pattern_scale: 2 });
        check("hatch", "angleDeg", "45", { pattern_angle: 30 });
        check("insert", "rotation", "90", { rotation_deg: 0 });
        check("insert", "rotation_deg", NaN, { rotation: 90 });
        return { invalid, staged: d.toSpec().entities.length };
        "#,
        dir.path(),
    )
    .unwrap();
    assert_eq!(out["result"], serde_json::json!({"invalid": [], "staged": 0}));
}

#[test]
fn hatch_and_insert_keep_defaults_alias_precedence_and_mirrors() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join(".git")).unwrap();
    let out = eval_js(
        r#"
        const d = new cad.Drawing();
        d.block("B", b => b.line(0, 0, 1, 0));
        const ring = [[0,0], [10,0], [10,10], [0,10]];
        d.hatch(ring, { scale: undefined, angleDeg: undefined, pattern: undefined, double: undefined });
        d.hatch(ring, { pattern: "ANSI31", scale: 2, pattern_scale: 3, angleDeg: 45, pattern_angle: 0, double: false });
        d.insert("B", [0,0], { rotation_deg: undefined, scale: undefined });
        d.insert("B", 2, 3, { rotation: 45, rotation_deg: 0, scale_x: -2, scale_y: 3 });
        d.insert("B", [4,5], { rotation: -30, scale: 2 });
        const [plain, h, a, b, c] = d.toSpec().entities;
        d.save("styles.dxf");
        return [plain.pattern_scale === undefined, plain.pattern_angle === undefined,
                h.pattern, h.pattern_scale, h.pattern_angle, h.double, a.rotation_deg, a.scale === undefined,
                b.rotation_deg, b.scale_x, b.scale_y, c.rotation_deg, c.scale];
        "#,
        dir.path(),
    )
    .unwrap();
    assert_eq!(
        out["result"],
        serde_json::json!([true, true, "ANSI31", 3, 0, false, 0, true, 0, -2, 3, -30, 2])
    );
}

#[test]
fn invalid_hatch_cannot_publish_a_drawing_or_an_edit() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join(".git")).unwrap();
    for script in [
        r#"new cad.Drawing().hatch(ring, { scale: NaN }).save("bad.dxf");"#,
        r#"
        new cad.Drawing().line(0,0,1,1).save("base.dxf");
        cad.open("base.dxf").beginEdit().hatch(ring, { pattern_angle: "45" }).commit("bad.dxf");
        "#,
    ] {
        let code = format!("const ring = [[0,0],[10,0],[10,10],[0,10]]; {script}");
        let err = eval_js(&code, dir.path()).expect_err("bad hatch must fail");
        assert!(err.contains("COACH_INVALID_OPTIONS"), "{err}");
        assert!(!dir.path().join("bad.dxf").exists());
    }
}
