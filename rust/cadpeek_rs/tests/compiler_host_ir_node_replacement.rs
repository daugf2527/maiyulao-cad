#![cfg(all(feature = "cli", feature = "agent-compiler"))]
//! Feature output belongs to the node's current kind, even when the ID is reused.

use _rust_core::compiler_host::{eval_cad_script, CompilerEvalOpts};
use serde_json::{json, Value};

fn eval(script: &str) -> Value {
    let ws = tempfile::tempdir().unwrap();
    std::fs::create_dir(ws.path().join(".git")).unwrap();
    let opts = CompilerEvalOpts {
        workspace: Some(ws.path().to_owned()),
        ..CompilerEvalOpts::default()
    };
    eval_cad_script(script, &opts).unwrap()["result"].clone()
}

#[test]
fn replacing_geometry_with_an_assertion_removes_it_from_the_dxf_and_saved_ir() {
    let got = eval(
        r#"
const ir = new cad.ConstructionIR().param("scale", 1);
ir.primitive("axis", {type:"line", from:[0,0], to:[20,0]});
ir.primitive("cut", {type:"circle", center:[0,100], radius:5});
ir.assert("has_geometry", {check:"non_empty"});
const old = ir.toJSON();
const patch = ir.patchNode("cut", {kind:"assert", spec:{check:"param_range", param:"scale", min:1}});
const flat = ir.flatten();
const full = ir.evaluate();
ir.compileTo("after.dxf");
const types = cad.open("after.dxf").rawEntities().map(e => e.type);
// An IR saved by an older build could still carry the old entity under this ID.
const legacy = ir.toJSON();
legacy.cached_entities.cut = old.cached_entities.cut;
const restored = cad.loadIR(legacy);
return {
    changed:patch.changed_roots, checked:patch.dirty_nodes.includes("has_geometry"),
    kept:patch.preserved_nodes, total:patch.total_entities, full:full.total_entities,
    equal:JSON.stringify(flat) === JSON.stringify(ir.flatten()),
    restored:restored.flatten().entities.map(e => e.type), types
};
"#,
    );
    assert_eq!(
        got,
        json!({
            "changed":["cut"], "checked":true, "kept":["axis"], "total":1, "full":1,
            "equal":true, "restored":["line"], "types":["LINE"]
        })
    );
}

#[test]
fn losing_a_required_entity_or_pattern_source_rolls_back_the_entire_patch() {
    let got = eval(
        r#"
const ir = new cad.ConstructionIR().param("scale", 1);
ir.primitive("axis", {type:"line", from:[0,0], to:[20,0]});
ir.primitive("cut", {type:"circle", center:[0,100], radius:5});
ir.assert("two", {check:"non_empty", min:2});
const replace = () => ir.patchNode("cut", {kind:"assert", spec:{check:"param_range", param:"scale", min:1}});
const before = JSON.stringify(ir.toJSON());
let failure;
try { replace(); } catch (e) { failure = e.code; }
const restored = JSON.stringify(ir.toJSON()) === before;
ir.removeNode("two");
ir.linearPattern("group", {source_node:"cut", countX:2, dx:10});
const withPattern = JSON.stringify(ir.toJSON());
let sourceFailure;
try { replace(); } catch (e) { sourceFailure = e.code; }
return {failure, restored, sourceFailure, patternRestored:JSON.stringify(ir.toJSON()) === withPattern};
"#,
    );
    assert_eq!(
        got,
        json!({
            "failure":"COACH_IR_ASSERT_FAILED", "restored":true,
            "sourceFailure":"COACH_IR_MISSING_SOURCE", "patternRestored":true
        })
    );
}

#[test]
fn a_primitive_cannot_satisfy_a_sketch_guard_with_an_old_solve() {
    let got = eval(
        r#"
const ir = new cad.ConstructionIR();
const sketch = new cad.Sketch().point("c", 0, 0, {fixed:true}).circle("ring", "c", 1, {fixedRadius:true});
ir.sketch("part", sketch);
ir.assert("solved", {check:"sketch_converged", target:"part"});
const replace = () => ir.patchNode("part", {kind:"primitive", spec:{type:"line", from:[0,0], to:[10,0]}});
const before = JSON.stringify(ir.toJSON());
let failure;
try { replace(); } catch (e) { failure = e.code; }
const restored = JSON.stringify(ir.toJSON()) === before;
ir.removeNode("solved");
replace();
return {failure, restored, solves:Object.keys(ir.toJSON().cached_sketches), type:ir.flatten().entities[0].type};
"#,
    );
    assert_eq!(
        got,
        json!({"failure":"COACH_IR_ASSERT_FAILED", "restored":true, "solves":[], "type":"line"})
    );
}
