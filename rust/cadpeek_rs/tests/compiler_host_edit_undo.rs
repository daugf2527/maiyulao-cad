#![cfg(all(feature = "cli", feature = "agent-compiler"))]
//! Each recovery helper should undo one user action, even when it stages several operations.

use _rust_core::compiler_host::{eval_cad_script, CompilerEvalOpts};
use serde_json::{json, Value};

const SETUP: &str = r#"
const d = new cad.Drawing({ units: "mm" });
d.line(0, 0, 10, 0).line(10, 0, 10, 20);
d.block("PIN", b => b.circle(0, 0, 2)).insert("PIN", 30, 30);
d.save("base." + ext);
const doc = cad.open("base." + ext);
const strokes = doc.rawEntities({ type: "LINE" });
const tx = doc.beginEdit();
const save = name => {
    const path = name + "." + ext;
    const result = tx.commit(path, { strict: true });
    cad.assert(result.published && result.readback_verified, "strict edit failed");
    const copy = cad.open(path);
    const rows = copy.rawEntities().map(e => e.block_name || e.text || e.type).sort();
    copy.close();
    return rows;
};
"#;

fn run(ext: &str, script: &str) -> Value {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join(".git")).unwrap();
    let opts = CompilerEvalOpts {
        workspace: Some(dir.path().to_owned()),
        ..CompilerEvalOpts::default()
    };
    let code = format!("const ext = {ext:?};\n{SETUP}\n{script}");
    eval_cad_script(&code, &opts).unwrap_or_else(|e| panic!("{ext}: {e}"))["result"].clone()
}

#[test]
fn undo_stroke_replacement_restores_every_stroke_and_redo_restores_the_text() {
    for ext in ["dxf", "dwg"] {
        let got = run(
            ext,
            r#"
tx.circle(50, 50, 1).replaceStrokesWithText(strokes, 0, 0, "L", { height: 5 });
const full = tx.historyDepth();
tx.undo();
// A failed replacement must leave the pending redo intact.
let invalid;
try { tx.replaceStrokesWithText(strokes, NaN, 0, "L"); }
catch (e) { invalid = e.code; }
const undone = tx.historyDepth();
const original = save("undone");
tx.redo();
return { full, invalid, undone, original, replaced: save("redone") };
"#,
        );
        assert_eq!(
            got,
            json!({
                "full": {"undo": 2, "redo": 0, "ops": 4},
                "invalid": "COACH_INVALID_POINT",
                "undone": {"undo": 1, "redo": 1, "ops": 1},
                "original": ["CIRCLE", "LINE", "LINE", "PIN"],
                "replaced": ["CIRCLE", "L", "PIN"]
            }),
            "{ext}"
        );
    }
}

#[test]
fn block_operations_can_be_undone_independently_and_discard_stale_redo() {
    for ext in ["dxf", "dwg"] {
        let got = run(
            ext,
            r#"
tx.renameBlock("PIN", "NEW").blockify("MARK", strokes);
const full = tx.historyDepth();
tx.undo();
const renamed = save("renamed");
tx.redo();
const grouped = save("grouped");
tx.undo().undo();
tx.renameBlock("PIN", "BRANCH");
const renameBranch = tx.historyDepth();
tx.undo().blockify("OTHER", strokes);
return { full, renamed, grouped, renameBranch, blockBranch: tx.historyDepth(), branched: save("branch") };
"#,
        );
        assert_eq!(
            got,
            json!({
                "full": {"undo": 2, "redo": 0, "ops": 2},
                "renamed": ["LINE", "LINE", "NEW"],
                "grouped": ["MARK", "NEW"],
                "renameBranch": {"undo": 1, "redo": 0, "ops": 1},
                "blockBranch": {"undo": 1, "redo": 0, "ops": 1},
                "branched": ["OTHER", "PIN"]
            }),
            "{ext}"
        );
    }
}
