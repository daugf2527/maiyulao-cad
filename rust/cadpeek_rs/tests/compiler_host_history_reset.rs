#![cfg(all(feature = "cli", feature = "agent-compiler"))]
//! Resetting an edit journal must not reset the directory that contains it.

use _rust_core::compiler_host::{eval_cad_script, CompilerEvalOpts};
use serde_json::{json, Value};
use std::fs;
use std::path::Path;

fn eval(workspace: &Path, code: &str) -> Value {
    let opts = CompilerEvalOpts {
        workspace: Some(workspace.to_owned()),
        ..CompilerEvalOpts::default()
    };
    eval_cad_script(code, &opts).unwrap_or_else(|e| panic!("{e}\n{code}"))["result"].clone()
}

fn drawing(ext: &str) -> tempfile::TempDir {
    let ws = tempfile::tempdir().unwrap();
    fs::create_dir(ws.path().join(".git")).unwrap();
    eval(
        ws.path(),
        &format!(
            r#"const d = new cad.Drawing({{ units: "mm" }});
d.line(0, 0, 10, 0);
return d.save("base.{ext}").ok;"#
        ),
    );
    ws
}

fn edited(ext: &str) -> tempfile::TempDir {
    let ws = drawing(ext);
    eval(
        ws.path(),
        &format!(
            r#"const h = cad.createHistory("base.{ext}", {{ journalDir: "history" }});
return h.apply(t => t.circle(20, 20, 5)).cursor;"#
        ),
    );
    ws
}

#[test]
fn reset_only_removes_owned_revisions_and_keeps_undo_redo_working() {
    for ext in ["dxf", "dwg"] {
        let ws = edited(ext);
        let root = ws.path();
        let journal = root.join("history");
        let target = root.join(format!("base.{ext}"));
        let before = fs::read(&target).unwrap();
        let reference = journal.join(format!("reference.{ext}"));
        fs::copy(&target, &reference).unwrap();
        fs::create_dir(journal.join("notes")).unwrap();
        let note = journal.join("notes/review.txt");
        fs::write(&note, "keep").unwrap();

        let reset = eval(
            root,
            &format!(
                r#"
const h = cad.createHistory("base.{ext}", {{journalDir: "history", reset: true}});
const st = h.status();
return [st.cursor, st.total_revisions, st.can_undo, st.can_redo];
"#
            ),
        );
        assert_eq!(reset, json!([0, 1, false, false]));
        assert_eq!(fs::read(&target).unwrap(), before);
        assert_eq!(
            fs::read(journal.join(format!("rev_0000.{ext}"))).unwrap(),
            before
        );
        assert!(!journal.join(format!("rev_0001.{ext}")).exists());
        assert_eq!(fs::read(&reference).unwrap(), before);
        assert_eq!(fs::read_to_string(&note).unwrap(), "keep");

        let status = eval(
            root,
            &format!(
                r#"
const h = cad.openHistory("base.{ext}", {{journalDir: "history"}});
const start = h.status();
const first = h.apply(t => t.line(50, 0, 60, 0));
const second = h.apply(t => t.circle(30, 30, 4));
const a = h.undo();
const b = h.redo();
h.undo();
const c = h.undo();
const branch = h.apply(t => t.circle(40, 40, 2));
return [a.current_sha256 === first.current_sha256, b.current_sha256 === second.current_sha256,
        c.current_sha256 === start.current_sha256, branch.total_revisions, branch.can_redo];
"#
            ),
        );
        assert_eq!(status, json!([true, true, true, 2, false]));
        assert!(!journal.join(format!("rev_0002.{ext}")).exists());
        assert_eq!(fs::read(&reference).unwrap(), before);
        assert_eq!(fs::read_to_string(&note).unwrap(), "keep");
    }
}

const TRY_RESET: &str = r#"
try {
    cad.createHistory("base.dxf", {journalDir:"history", reset:true});
    return "reset";
} catch (e) { return e.code; }
"#;

#[test]
fn invalid_manifest_or_unverified_revision_leaves_all_files_intact() {
    let ws = edited("dxf");
    let root = ws.path();
    let dir = root.join("history");
    let manifest = dir.join("manifest.json");
    let old: Value = serde_json::from_slice(&fs::read(&manifest).unwrap()).unwrap();
    let original = fs::read(dir.join("rev_0000.dxf")).unwrap();
    let current = fs::read(root.join("base.dxf")).unwrap();
    // An unrelated drawing can be byte-identical to a checkpoint.
    fs::write(dir.join("reference.dxf"), &current).unwrap();
    let mut redirected = old.clone();
    redirected["entries"][1]["file"] = json!("reference.dxf");
    let mut bad_hash = old.clone();
    bad_hash["entries"][0]["sha256"] = json!("short");

    for invalid in [json!({}), redirected, bad_hash] {
        let bytes = serde_json::to_vec(&invalid).unwrap();
        fs::write(&manifest, &bytes).unwrap();
        assert_eq!(eval(root, TRY_RESET), "COACH_HISTORY_ERROR");
        assert_eq!(fs::read(&manifest).unwrap(), bytes);
        assert_eq!(fs::read(dir.join("rev_0000.dxf")).unwrap(), original);
        assert_eq!(fs::read(dir.join("rev_0001.dxf")).unwrap(), current);
        assert_eq!(fs::read(dir.join("reference.dxf")).unwrap(), current);
    }

    fs::write(&manifest, serde_json::to_vec(&old).unwrap()).unwrap();
    fs::write(dir.join("rev_0001.dxf"), &original).unwrap();
    assert_eq!(eval(root, TRY_RESET), "COACH_HISTORY_DRIFT");
    assert_eq!(fs::read(dir.join("rev_0000.dxf")).unwrap(), original);
    assert_eq!(fs::read(dir.join("rev_0001.dxf")).unwrap(), original);
    assert_eq!(fs::read(root.join("base.dxf")).unwrap(), current);
}

#[test]
fn reserved_names_already_used_by_other_files_are_not_clobbered() {
    for name in ["rev_0000.dxf", "rev_0001.dxf", "stage_0001.dxf"] {
        let ws = drawing("dxf");
        let root = ws.path();
        let dir = root.join("history");
        fs::create_dir(&dir).unwrap();
        let path = dir.join(name);
        fs::write(&path, "unrelated").unwrap();
        let before = fs::read(root.join("base.dxf")).unwrap();
        let code = eval(
            root,
            r#"
try {
    const h = cad.createHistory("base.dxf", {journalDir:"history"});
    h.apply(t => t.circle(5, 5, 1));
    return "applied";
} catch (e) { return e.code; }
"#,
        );
        assert_eq!(code, "COACH_HISTORY_ERROR", "{name}");
        assert_eq!(fs::read_to_string(path).unwrap(), "unrelated");
        assert_eq!(fs::read(root.join("base.dxf")).unwrap(), before);
    }
}

#[test]
fn a_stage_name_claimed_during_the_callback_survives_failed_publication() {
    let ws = drawing("dxf");
    let before = fs::read(ws.path().join("base.dxf")).unwrap();
    let state = eval(
        ws.path(),
        r#"
const h = cad.createHistory("base.dxf",{journalDir:"history"});
let saved=false;
try {
    h.apply(tx => {
        const other = new cad.Drawing({units:"mm"});
        saved = other.circle(0,0,4).save("history/stage_0001.dxf").ok;
        tx.line(0,2,1,2);
    });
} catch(e) {
    let retained=false;
    try {retained=cad.open("history/stage_0001.dxf").rawEntities()[0].type==="CIRCLE";}catch(ignored){}
    return [saved,retained,h.status().cursor];
}
return ["unexpected success"];
"#,
    );
    assert_eq!(state, json!([true, true, 0]));
    assert_eq!(fs::read(ws.path().join("base.dxf")).unwrap(), before);
}
