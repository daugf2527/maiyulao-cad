#![cfg(all(feature = "cli", feature = "agent-compiler"))]
//! `ir.param` and `ir.params` change a parameter after the nodes that use it were added. What is
//! read or compiled afterwards must be drawn with the new value, not with the one before.

use _rust_core::compiler_host::{eval_cad_script, CompilerEvalOpts};
use serde_json::{json, Value};

/// A plate with a protected bore and a ring of holes that keeps 10 mm to the edge of the plate.
const PLATE: &str = r#"
const ir = new cad.ConstructionIR({ units: "mm" }).params({ od: 200, id: 60, pitch: 70, n: 6 });
ir.primitive("plate", { type: "circle", center: [0, 0], radius: "$od / 2" }, { layer: "PLATE" });
ir.primitive("bore", { type: "circle", center: [0, 0], radius: "$id / 2" }, { layer: "BORE", protected: true });
ir.primitive("hole", { type: "circle", center: [0, 0], radius: 5 }, { layer: "SEED" });
ir.polarPattern("holes", { source_node: "hole", count: "$n", radius: "$pitch" }, { layer: "HOLES" });
ir.assert("edge", { check: "min_clearance", targets: ["plate", "holes"], min: 10 });
const on = (layer) => ir.flatten().entities.filter((e) => e.layer === layer);
const attempt = (f) => { try { f(); return "done"; } catch (e) { return e.code || String(e.message || e); } };
"#;

fn eval(script: &str) -> Value {
    let ws = tempfile::TempDir::new().expect("tempdir");
    std::fs::create_dir(ws.path().join(".git")).expect("create .git boundary");
    let opts = CompilerEvalOpts {
        workspace: Some(ws.path().to_path_buf()),
        filename: "ir_params.js".to_owned(),
        ..CompilerEvalOpts::default()
    };
    let out = eval_cad_script(&format!("{PLATE}{script}"), &opts)
        .unwrap_or_else(|e| panic!("script failed: {e}"));
    out["result"].clone()
}

#[test]
fn a_changed_parameter_reaches_the_drawing() {
    let got = eval(
        r#"
ir.param("od", 300).param("n", 8);
ir.compileTo("plate.dxf");
const doc = cad.open("plate.dxf");
const drawn = (layer) => doc.entities({ type: "CIRCLE", layer });
return { radius: drawn("PLATE")[0].radius, holes: drawn("HOLES").length, bore: drawn("BORE")[0].radius };
"#,
    );
    assert_eq!(got, json!({ "radius": 150, "holes": 8, "bore": 30 }));
}

#[test]
fn every_read_shows_the_changed_parameter() {
    let got = eval(
        r#"
ir.params({ n: 4 });
const counted = ir.inspect().total_entities;
ir.params({ n: 3 });
const saved = ir.toJSON().cached_entities.holes.length;
ir.params({ id: 80 });
return { counted, saved, holes: on("HOLES").length, bore: on("BORE")[0].radius };
"#,
    );
    // The plate, the bore, the hole that is repeated, and its four copies.
    assert_eq!(got, json!({ "counted": 7, "saved": 3, "holes": 3, "bore": 40 }));
}

#[test]
fn a_loaded_ir_and_later_patches_follow_the_parameter() {
    let got = eval(
        r#"
const loaded = cad.loadIR(ir.toJSON()).param("od", 240);
const plate = loaded.flatten().entities.find((e) => e.layer === "PLATE").radius;
ir.param("od", 260);
const patch = ir.patchParams({ n: 5 });
return { plate, patched: on("PLATE")[0].radius, dirty: patch.dirty_nodes.includes("plate") };
"#,
    );
    assert_eq!(got, json!({ "plate": 120, "patched": 130, "dirty": true }));
}

#[test]
fn a_value_that_breaks_an_assertion_is_reported_and_can_be_corrected() {
    let got = eval(
        r#"
ir.param("pitch", 95);
const broken = [attempt(() => ir.compileTo("broken.dxf")), attempt(() => ir.flatten())];
ir.param("od", 260); // the larger plate has room for the wider ring
return { broken, plate: on("PLATE")[0].radius, saved: ir.compileTo("fixed.dxf").ok };
"#,
    );
    assert_eq!(
        got,
        json!({
            "broken": ["COACH_IR_ASSERT_FAILED", "COACH_IR_ASSERT_FAILED"],
            "plate": 130,
            "saved": true,
        })
    );
}
