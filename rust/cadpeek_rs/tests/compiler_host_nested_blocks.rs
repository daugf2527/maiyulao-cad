#![cfg(all(feature = "cli", feature = "agent-compiler"))]
//! Definitions collected by a block builder must reach the writer before the
//! parent INSERTs that refer to them, in both drawings and edit transactions.

use _rust_core::compiler_host::{eval_cad_script, CompilerEvalOpts};
use serde_json::{json, Value};
use std::path::Path;

fn eval(dir: &Path, source: &str) -> Value {
    std::fs::create_dir(dir.join(".git")).unwrap();
    let opts = CompilerEvalOpts {
        workspace: Some(dir.to_path_buf()),
        ..Default::default()
    };
    eval_cad_script(source, &opts).unwrap()["result"].clone()
}

#[test]
fn nested_definitions_roundtrip_with_local_base_and_scale() {
    let dir = tempfile::tempdir().unwrap();
    let result = eval(
        dir.path(),
        r#"
const define = target => target.block("OUTER", outer => {
    outer.block("MID", mid => {
        mid.block("LEAF", [{type:"line", from:[2,3], to:[102,3]}], {base_point:[2,3]});
        mid.insert("LEAF", 5, 0, {scale:2});
    });
    outer.insert("MID", 10, 5);
});
const d = new cad.Drawing({units:"mm"});
define(d).insert("OUTER", 50, 20);
const names = d.toSpec().blocks.map(b => b.name);
d.save("fresh.dxf");

const base = new cad.Drawing({units:"mm"});
base.circle(0, 0, 1).save("base.dwg");
const tx = cad.open("base.dwg").beginEdit();
define(tx);
const steps = tx.historyDepth().undo;
tx.undo();
const undone = !tx.canUndo();
tx.redo().insert("OUTER", 50, 20).commit("edited.dwg", {strict:true});

const read = file => {
    const doc = cad.open(file);
    return {
        blocks: doc.rawEntities({type:"INSERT"}).map(row => row.block_name),
        lines: doc.entities({type:"LINE"}).map(row => row.bbox)
    };
};
return {names, steps, undone, fresh:read("fresh.dxf"), edited:read("edited.dwg")};
"#,
    );
    assert_eq!(result["names"], json!(["LEAF", "MID", "OUTER"]));
    assert_eq!(result["steps"], 1);
    assert_eq!(result["undone"], true);
    let expected = json!({"blocks":["OUTER"], "lines":[[65,25,265,25]]});
    assert_eq!(result["fresh"], expected);
    assert_eq!(result["edited"], expected);
}

#[test]
fn a_duplicate_nested_name_cannot_silently_substitute_a_different_block() {
    let dir = tempfile::tempdir().unwrap();
    let result = eval(
        dir.path(),
        r#"
const define = target => {
    target.block("LEAF", b => b.line(0,0,10,0));
    target.block("OUTER", b => {
        b.block("LEAF", c => c.line(0,0,100,0));
        b.insert("LEAF", 5, 0);
    });
    target.insert("OUTER", 50, 20);
};
const base = new cad.Drawing({units:"mm"});
base.circle(0, 0, 1).save("base.dxf");
const d = new cad.Drawing({units:"mm"});
const tx = cad.open("base.dxf").beginEdit();
define(d);
define(tx);
const attempt = fn => {
    try { fn(); return "saved"; }
    catch (e) { return e.message; }
};
return [attempt(() => d.save("wrong.dxf")), attempt(() => tx.commit("edited.dxf"))];
"#,
    );
    for (i, name) in ["wrong.dxf", "edited.dxf"].iter().enumerate() {
        let message = result[i].as_str().unwrap();
        assert!(message.contains("duplicate block LEAF"), "{message}");
        assert!(!dir.path().join(name).exists());
    }
}
