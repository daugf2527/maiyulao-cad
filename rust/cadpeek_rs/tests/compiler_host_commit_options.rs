#![cfg(all(feature = "cli", feature = "agent-compiler"))]

use _rust_core::compiler_host::{eval_cad_script, CompilerEvalOpts};
use serde_json::json;

#[test]
fn invalid_commit_options_cannot_publish_a_drawing() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join(".git")).unwrap();
    let opts = CompilerEvalOpts {
        workspace: Some(dir.path().to_owned()),
        ..CompilerEvalOpts::default()
    };
    let result = eval_cad_script(
        r#"
        const d = new cad.Drawing({ units: "mm" });
        d.line(0, 0, 100, 0).save("base.dxf");
        const doc = cad.open("base.dxf");
        const tx = doc.beginEdit().line(0, 10, 100, 10);
        const bad = [
            { dryRun: true }, { strict_lossles: true }, { dry_run: "true" },
            { strict: 1 }, { strict_lossless: "yes" }, { allow_lossy: 0 },
            { max_operations: "1" }, { max_entities: 1.5 }, { max_geometry_budget: NaN },
            { include_changes: 1 }, { include_entities: "false" }
        ];
        const rejected = bad.map((o, i) => {
            try {
                tx.commit("bad" + i + ".dxf", o);
                return "published";
            } catch (e) {
                return [e.code, e.message.includes(Object.keys(o)[0])];
            }
        });
        const check = tx.commit("dry.dxf", { strict_lossless: true, dry_run: true });
        const saved = tx.commit("copy.dxf", {
            allow_lossy: false, max_operations: 1, include_changes: true, include_entities: false
        });
        return { rejected, dry: check.published, saved: saved.published, changes: saved.changes.length };
        "#,
        &opts,
    ).unwrap();
    let value = &result["result"];
    let errors = value["rejected"].as_array().unwrap();
    assert_eq!(errors.len(), 11);
    for (i, error) in errors.iter().enumerate() {
        let code = if i < 2 {
            "COACH_UNKNOWN_OPTION"
        } else {
            "COACH_INVALID_OPTIONS"
        };
        assert_eq!(error, &json!([code, true]), "case {i}");
        assert!(!dir.path().join(format!("bad{i}.dxf")).exists());
    }
    assert_eq!(value["dry"], false);
    assert!(!dir.path().join("dry.dxf").exists());
    assert_eq!(value["saved"], true);
    assert_eq!(value["changes"], 1);
    assert!(dir.path().join("copy.dxf").is_file());
}
