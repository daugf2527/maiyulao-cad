#![cfg(all(feature = "cli", feature = "agent-compiler"))]
//! An edit built from an open `DrawingDoc` must not be saved once the file has changed: it would
//! write the old drawing back and drop what was added in between.

use _rust_core::compiler_host::{eval_cad_script, CompilerEvalOpts};
use serde_json::{json, Value};

/// `plan.dxf` is opened, then replaced on disk by a copy that also has a review note.
const OPEN_THEN_REPLACE: &str = r#"
const base = new cad.Drawing({ units: "mm" });
base.line(0, 0, 100, 0);
base.save("base.dxf");
const first = new cad.Drawing({ units: "mm" });
first.line(0, 0, 100, 0);
first.save("plan.dxf");

const opened = cad.open("plan.dxf");
for (let i = 0; i < 8; i++) cad.open("plan.dxf"); // more handles of the old version
const before = opened.snapshotVersion();
cad.annotate("base.dxf", "plan.dxf", [{ x: 50, y: 0, message: "CHECK WIDTH" }]);
const attempt = (tx, out) => {
  try { tx.line(0, 10, 100, 10).commit(out); return "saved"; } catch (e) { return String(e.message || e); }
};
const texts = (file) => cad.open(file).texts().map((t) => t.text).filter((t) => t.includes("CHECK WIDTH")).length;
"#;

fn eval(script: &str) -> (Value, tempfile::TempDir) {
    let ws = tempfile::TempDir::new().expect("tempdir");
    std::fs::create_dir(ws.path().join(".git")).expect("create .git boundary");
    let opts = CompilerEvalOpts {
        workspace: Some(ws.path().to_path_buf()),
        filename: "stale_edit.js".to_owned(),
        ..CompilerEvalOpts::default()
    };
    let out = eval_cad_script(&format!("{OPEN_THEN_REPLACE}{script}"), &opts)
        .unwrap_or_else(|e| panic!("script failed: {e}"));
    (out["result"].clone(), ws)
}

#[test]
fn an_edit_from_a_drawing_that_changed_since_it_was_opened_is_refused() {
    let (got, ws) = eval(
        r#"
return {
  version_kept: opened.snapshotVersion() === before,
  outcome: attempt(opened.beginEdit(), "edited.dxf"),
};
"#,
    );
    assert_ne!(got["outcome"], "saved");
    assert!(
        got["outcome"].as_str().is_some_and(|m| m.contains("before editing")),
        "{got}"
    );
    assert_eq!(got["version_kept"], true);
    assert!(!ws.path().join("edited.dxf").exists());
}

#[test]
fn a_drawing_opened_again_is_edited_in_its_new_version() {
    let (got, _ws) = eval(
        r#"
const again = cad.open("plan.dxf");
return {
  new_version: again.snapshotVersion() !== before,
  outcome: attempt(again.beginEdit(), "edited.dxf"),
  has_note: texts("edited.dxf") > 0,
};
"#,
    );
    assert_eq!(got, json!({ "new_version": true, "outcome": "saved", "has_note": true }));
}

#[test]
fn unchanged_native_dwg_distinguishes_copy_from_requested_reencoding() {
    let (modes, ws) = eval(r#"
const source = new cad.Drawing({units: "mm"});
source.line(0, 0, 100, 0);
source.save("source.dwg");
const doc = cad.open("source.dwg");
return [
  doc.saveAs("copy.dwg", {reencode:false}).write_mode,
  doc.saveAs("encoded.dwg", {reencode:true}).write_mode
];
"#);
    assert_eq!(modes, json!(["byte_copy", "reencode"]));
    let read = |file| std::fs::read(ws.path().join(file)).unwrap();
    assert_eq!(read("source.dwg"), read("copy.dwg"));
    assert!(!read("encoded.dwg").is_empty());
}
