use crate::{CadVm, CadVmConfig, CadVmHost, HostReturn, NoopHost};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;

struct MockCadHost {
    circles: Vec<Value>,
}

impl MockCadHost {
    fn new() -> Self {
        Self {
            circles: Vec::new(),
        }
    }
}

impl CadVmHost for MockCadHost {
    fn modules(&self) -> BTreeMap<String, Vec<String>> {
        let mut m = BTreeMap::new();
        m.insert(
            "cad".to_owned(),
            vec![
                "open".to_owned(),
                "Drawing".to_owned(),
                "audit".to_owned(),
                "failNow".to_owned(),
            ],
        );
        m
    }

    fn call_module(
        &mut self,
        module: &str,
        method: &str,
        args: Vec<Value>,
    ) -> Result<HostReturn, String> {
        if module != "cad" {
            return Err(format!("ReferenceError: unknown module {module}"));
        }
        match method {
            "open" | "Drawing" => {
                let mut props = Map::new();
                props.insert(
                    "source".to_owned(),
                    args.first().cloned().unwrap_or(Value::Null),
                );
                Ok(HostReturn::Handle {
                    handle_type: "Drawing".to_owned(),
                    handle_id: "doc-1".to_owned(),
                    properties: props,
                })
            }
            "audit" => {
                let mut props = Map::new();
                props.insert("path".to_owned(), json!("audit.jsonl"));
                props.insert(
                    "content".to_owned(),
                    json!("OK line1\nFAKE_DIM handle=37\nOK line3\nFAKE_DIM handle=42"),
                );
                props.insert("complete".to_owned(), json!(true));
                Ok(HostReturn::Handle {
                    handle_type: "AuditReport".to_owned(),
                    handle_id: "aud-1".to_owned(),
                    properties: props,
                })
            }
            "failNow" => Err("RangeError: invalid wall thickness 2.0mm < 5.0mm".to_owned()),
            other => Err(format!("TypeError: unknown cad.{other}")),
        }
    }

    fn call_handle(
        &mut self,
        handle_type: &str,
        handle_id: &str,
        method: &str,
        args: Vec<Value>,
    ) -> Result<HostReturn, String> {
        if handle_type == "Drawing" && handle_id == "doc-1" {
            match method {
                "circle" => {
                    self.circles.push(json!(args));
                    return Ok(HostReturn::Json(json!({"count": self.circles.len()})));
                }
                "count" => {
                    return Ok(HostReturn::Json(json!(self.circles.len())));
                }
                _ => {}
            }
        }
        Err(format!(
            "TypeError: {handle_type} handle '{handle_id}' has no method '{method}'"
        ))
    }
}

#[test]
fn supports_ts_syntax_top_level_class_and_implicit_return() {
    let vm = CadVm::default();
    let mut host = NoopHost;
    let src = r#"
interface Spec {
    outerR: number;
    boreR: number;
    boltCount: number;
}
type Pt = [number, number];

class Shape {
    name: string;
    constructor(name: string) {
        this.name = name;
    }
}

class Flange extends Shape {
    outerR: number;
    boreR: number;
    boltCount: number;
    constructor(spec: Spec) {
        super("flange");
        this.outerR = spec.outerR;
        this.boreR = spec.boreR;
        this.boltCount = spec.boltCount;
    }
    holeCount(): number {
        const coords: Pt[] = [];
        for (let i: number = 0; i < this.boltCount; i++) {
            const a = (2 * Math.PI * i) / this.boltCount;
            coords.push([Math.cos(a), Math.sin(a)] as Pt);
        }
        return coords.length;
    }
}

const f = new Flange({ outerR: 120, boreR: 40, boltCount: 8 });
({ name: f.name, holes: f.holeCount(), maxVal: Math.max(...[3, 9, 5]) })
"#;
    let out = vm.eval(src, &mut host).expect("TS class script should run");
    assert_eq!(out.value["name"], json!("flange"));
    assert_eq!(out.value["holes"], json!(8));
    assert_eq!(out.value["maxVal"], json!(9));
}

#[test]
fn flat_map_reads_each_returned_array_before_the_next_call() {
    let script = r#"
const point = [0, 0];
const reused = [1, 2].flatMap((x) => { point[0] = x; point[1] = x * 10; return point; });
const nested = [1, 2].flatMap((x) => [[x], x]);
const scalars = [1, 2].flatMap((x) => x * 2);
const dropped = [1, 2, 3].flatMap((x) => (x === 2 ? [] : [x]));
const sparse = [1, , 3];
let calls = 0;
const holes = sparse.flatMap((x) => { calls++; return [x, , x]; });
const args = [7].flatMap(function (x, i, all) { return [x, i, all.length, this.k]; }, { k: "k" });
({ reused, nested, scalars, dropped, holes, calls, args })
"#;
    let out = CadVm::default().eval(script, &mut NoopHost).expect("flatMap script");
    assert_eq!(out.value["reused"], json!([1, 10, 2, 20]));
    assert_eq!(out.value["nested"], json!([[1], 1, [2], 2]));
    assert_eq!(out.value["scalars"], json!([2, 4]));
    assert_eq!(out.value["dropped"], json!([1, 3]));
    assert_eq!(out.value["holes"], json!([1, 1, 3, 3]));
    assert_eq!(out.value["calls"], json!(2));
    assert_eq!(out.value["args"], json!([7, 0, 1, "k"]));
}

#[test]
fn supports_for_of_destructuring_hofs_object_json_regex_and_deterministic_builtins() {
    let vm = CadVm::new(CadVmConfig {
        random_seed: 42,
        fixed_now_ms: 1_700_000_000_000,
        ..CadVmConfig::default()
    });
    let mut host = NoopHost;
    let src = r#"
const items = [1, 2, 3, 4];
let total = 0;
for (const x of items) {
    total += x;
}
const doubled = items.map(n => n * 2).filter(n => n > 2);
const reduced = doubled.reduce((acc, n) => acc + n, 0);
const { a, ...rest } = { a: 10, b: 20, c: 30 };
const entries = Object.entries(rest);
const rebuilt = Object.fromEntries(entries);
const parsed = JSON.parse(JSON.stringify({ ok: true, n: reduced }));
const re = /WALL_(\d+)/i;
const m = "layer wall_12".match(re);
const d = new Date(Date.now()).toISOString();
const cmp = "item2".localeCompare("item10", "en", { numeric: true });
const r1 = Math.random();
return { total, reduced, a, rebuilt, parsed, matched: m ? m[1] : null, d, cmp, r1 };
"#;
    let out1 = vm.eval(src, &mut host).expect("stdlib script should run");
    let out2 = vm.eval(src, &mut host).expect("deterministic re-run");
    assert_eq!(out1.value["total"], json!(10));
    assert_eq!(out1.value["reduced"], json!(18));
    assert_eq!(out1.value["a"], json!(10));
    assert_eq!(out1.value["rebuilt"], json!({"b": 20, "c": 30}));
    assert_eq!(out1.value["matched"], json!("12"));
    assert_eq!(out1.value["cmp"], json!(-1));
    assert_eq!(out1.value["r1"], out2.value["r1"]);
    assert_eq!(out1.value["d"], json!("2023-11-14T22:13:20.000Z"));
}

#[test]
fn synchronous_host_module_handle_dispatch_and_resource_handle_grep() {
    let vm = CadVm::default();
    let mut host = MockCadHost::new();
    let src = r#"
import * as cad from "cad";
const doc = new cad.Drawing({ units: "mm" });
doc.circle(0, 0, 100);
doc.circle(50, 0, 12);
const aud = cad.audit({ path: "demo.dwg" });
const fake = aud.grep("FAKE_DIM", 0);
let caught = "";
try {
    cad.failNow();
} catch (e) {
    caught = `${e.name}:${e.message}`;
}
return { count: doc.count(), fake, caught };
"#;
    let out = vm.eval(src, &mut host).expect("host bridge script should run");
    assert_eq!(out.value["count"], json!(2));
    assert!(out.value["fake"].as_str().unwrap_or("").contains("FAKE_DIM handle=37"));
    assert!(out.value["caught"].as_str().unwrap_or("").contains("RangeError:invalid wall thickness"));
}

#[test]
fn enforces_instruction_budget_heap_limit_and_stack_line_col_diagnostics() {
    let mut host = NoopHost;

    // 1. Instruction budget exhaustion is non-catchable and reports hot_lines
    let vm_fuel = CadVm::new(CadVmConfig {
        max_instructions: 5_000,
        ..CadVmConfig::default()
    });
    let err = vm_fuel
        .eval("try { let i = 0; while (true) { i++; } } catch (e) { return 'swallowed'; }", &mut host)
        .expect_err("infinite loop must fail");
    assert_eq!(err.code, "INSTRUCTION_BUDGET_EXCEEDED");
    assert!(!err.hot_lines.is_empty());

    // 2. Heap limit enforcement is non-catchable
    let vm_heap = CadVm::new(CadVmConfig {
        max_heap_bytes: 512 * 1024,
        ..CadVmConfig::default()
    });
    let heap_err = vm_heap
        .eval(
            "try { const arr = []; let s = 'x'.repeat(4096); for (let i = 0; i < 500; i++) { arr.push(s + i); } } catch (e) { return 'swallowed'; }",
            &mut host,
        )
        .expect_err("heap exhaustion must fail");
    assert_eq!(heap_err.code, "HEAP_LIMIT_EXCEEDED");

    // 3. Runtime error carries exact line:col stack frames and source snippet
    let vm_diag = CadVm::default();
    let diag_err = vm_diag
        .eval(
            "function inner() {\n  throw new RangeError('clearance too small');\n}\nfunction outer() {\n  return inner();\n}\nouter();\n",
            &mut host,
        )
        .expect_err("uncaught throw must fail");
    assert_eq!(diag_err.name, "RangeError");
    assert_eq!(diag_err.location.as_ref().map(|l| l.line), Some(2));
    assert!(diag_err.stack.iter().any(|f| f.function == "inner" && f.line == 2));
    assert!(diag_err.stack.iter().any(|f| f.function == "outer" && f.line == 5));
    assert!(diag_err.snippet.as_deref().unwrap_or("").contains("clearance too small"));
}

struct NativeBootstrapHost {
    opened: Vec<String>,
    ops: Vec<Value>,
}

impl NativeBootstrapHost {
    fn new() -> Self {
        Self {
            opened: Vec::new(),
            ops: Vec::new(),
        }
    }
}

impl CadVmHost for NativeBootstrapHost {
    fn modules(&self) -> BTreeMap<String, Vec<String>> {
        let mut m = BTreeMap::new();
        m.insert(
            "__cad_native".to_owned(),
            vec!["open".to_owned(), "addCircle".to_owned()],
        );
        m
    }

    fn call_module(
        &mut self,
        module: &str,
        method: &str,
        args: Vec<Value>,
    ) -> Result<HostReturn, String> {
        if module != "__cad_native" {
            return Err(format!("ReferenceError: unknown native module {module}"));
        }
        match method {
            "open" => {
                let path = args
                    .first()
                    .and_then(Value::as_str)
                    .unwrap_or("untitled.dwg")
                    .to_owned();
                self.opened.push(path.clone());
                Ok(HostReturn::Json(json!({ "id": "doc-boot-1", "path": path })))
            }
            "addCircle" => {
                self.ops.push(json!(args));
                Ok(HostReturn::Json(json!(self.ops.len())))
            }
            other => Err(format!("TypeError: unknown __cad_native.{other}")),
        }
    }
}

const BOOTSTRAP_JS: &str = r#"
const native = require("__cad_native");

class Drawing {
    constructor(meta) {
        this.meta = meta || { id: "new-doc", path: "memory.dwg" };
        this.circles = [];
    }
    circle(x, y, r) {
        const count = native.addCircle(this.meta.id, x, y, r);
        this.circles.push({ x, y, r, count });
        return this;
    }
    polarArray(count, radius, cb) {
        const results = [];
        for (let i = 0; i < count; i++) {
            const angle = (2 * Math.PI * i) / count;
            const x = Math.round(Math.cos(angle) * radius * 1000) / 1000;
            const y = Math.round(Math.sin(angle) * radius * 1000) / 1000;
            results.push(cb(i, x, y));
        }
        return results;
    }
}

function open(path) {
    return new Drawing(native.open(path));
}

return { Drawing, open };
"#;

#[test]
fn eval_with_module_bootstrap_supports_bare_global_require_imports_subclass_and_user_line_numbers() {
    let vm = CadVm::default();

    // 1. Bare global `new cad.Drawing()` / `cad.open(...)` and `globalThis.cad`
    {
        let mut host = NativeBootstrapHost::new();
        let out = vm
            .eval_with_module_bootstrap(
                "cad",
                BOOTSTRAP_JS,
                r#"
const d1 = new cad.Drawing();
d1.circle(0, 0, 50);
const d2 = cad.open("plan.dwg");
d2.circle(10, 20, 5);
const merged = Object.assign({}, { [String(1)]: 2 }, { ok: true });
({ same: globalThis.cad === cad, path: d2.meta.path, c1: d1.circles.length, c2: d2.circles.length, merged })
"#,
                &mut host,
            )
            .expect("bare global bootstrap script should succeed");
        assert_eq!(out.value["same"], json!(true));
        assert_eq!(out.value["path"], json!("plan.dwg"));
        assert_eq!(out.value["c1"], json!(1));
        assert_eq!(out.value["c2"], json!(1));
        assert_eq!(out.value["merged"]["1"], json!(2));
        assert_eq!(out.value["merged"]["ok"], json!(true));
        assert_eq!(host.opened, vec!["plan.dwg".to_owned()]);
    }

    // 2. `const cad = require("cad"); const { Drawing } = cad; new Drawing()` (shadowing global `cad`)
    {
        let mut host = NativeBootstrapHost::new();
        let out = vm
            .eval_with_module_bootstrap(
                "cad",
                BOOTSTRAP_JS,
                r#"
const cad = require("cad");
const { Drawing } = cad;
const doc = new Drawing({ id: "req-1", path: "req.dwg" });
doc.circle(1, 2, 3);
({ id: doc.meta.id, count: doc.circles.length, sameAsGlobal: cad === globalThis.cad })
"#,
                &mut host,
            )
            .expect("require('cad') bootstrap script should succeed");
        assert_eq!(out.value["id"], json!("req-1"));
        assert_eq!(out.value["count"], json!(1));
        assert_eq!(out.value["sameAsGlobal"], json!(true));
    }

    // 3. `import * as cad from "cad"; class Sub extends cad.Drawing {}`
    {
        let mut host = NativeBootstrapHost::new();
        let out = vm
            .eval_with_module_bootstrap(
                "cad",
                BOOTSTRAP_JS,
                r#"
import * as cad from "cad";
class FlangeDrawing extends cad.Drawing {
    constructor(tag: string) {
        super({ id: tag, path: `${tag}.dwg` });
        this.tag = tag;
    }
    boltRing(n: number, r: number): number {
        this.polarArray(n, r, (i, x, y) => this.circle(x, y, 4));
        return this.circles.length;
    }
}
const sub = new FlangeDrawing("flange-a");
({ tag: sub.tag, isDrawing: sub instanceof cad.Drawing, bolts: sub.boltRing(6, 40) })
"#,
                &mut host,
            )
            .expect("import * as cad + subclass should succeed");
        assert_eq!(out.value["tag"], json!("flange-a"));
        assert_eq!(out.value["isDrawing"], json!(true));
        assert_eq!(out.value["bolts"], json!(6));
    }

    // 4. `import { Drawing, open } from "cad"; doc.polarArray(4, 10, (i, x, y) => ...)`
    {
        let mut host = NativeBootstrapHost::new();
        let out = vm
            .eval_with_module_bootstrap(
                "cad",
                BOOTSTRAP_JS,
                r#"
import { Drawing, open } from "cad";
const doc = open("hub.dwg");
const pts = doc.polarArray(4, 10, (i, x, y) => {
    doc.circle(x, y, 2);
    return { i, x, y };
});
({ isDrawing: doc instanceof Drawing, count: pts.length, firstX: pts[0].x })
"#,
                &mut host,
            )
            .expect("named import + polarArray callback should succeed");
        assert_eq!(out.value["isDrawing"], json!(true));
        assert_eq!(out.value["count"], json!(4));
        assert_eq!(out.value["firstX"], json!(10));
    }

    // 5. User script throws on line 2 -> exact line == 2 and snippet of user line 2
    {
        let mut host = NativeBootstrapHost::new();
        let err = vm
            .eval_with_module_bootstrap(
                "cad",
                BOOTSTRAP_JS,
                "const d = cad.open(\"err.dwg\");\nthrow new RangeError(\"user_line_2_boom\");\n",
                &mut host,
            )
            .expect_err("line 2 throw must fail");
        assert_eq!(err.name, "RangeError");
        assert_eq!(err.location.as_ref().map(|l| l.line), Some(2));
        assert!(
            err.snippet
                .as_deref()
                .unwrap_or("")
                .contains("user_line_2_boom"),
            "unexpected snippet: {:?}",
            err.snippet
        );
    }
}

fn known_cad_globals() -> BTreeMap<String, Vec<String>> {
    let mut globals = BTreeMap::new();
    globals.insert(
        "cad".to_owned(),
        vec![
            "open".to_owned(),
            "inspect".to_owned(),
            "query".to_owned(),
            "measure".to_owned(),
            "audit".to_owned(),
            "Drawing".to_owned(),
            "failNow".to_owned(),
        ],
    );
    globals
}

#[test]
fn preflight_catches_unknown_api_member_with_levenshtein_suggestion_and_location() {
    let vm = CadVm::new(CadVmConfig {
        known_globals: known_cad_globals(),
        ..CadVmConfig::default()
    });
    let mut host = MockCadHost::new();
    let src = "const x = 1;\ncad.opne(\"a.dxf\");\n";
    let err = vm
        .eval(src, &mut host)
        .expect_err("typo cad.opne must fail preflight");
    assert_eq!(err.code, "PREFLIGHT_ERROR");
    assert_eq!(err.name, "PreflightError");
    assert!(
        err.message.contains("cad.open"),
        "expected Levenshtein suggestion for cad.open, got: {}",
        err.message
    );
    let loc = err.location.as_ref().expect("location must be present");
    assert_eq!(loc.line, 2);
    assert_eq!(loc.column, 5);
    assert!(
        err.snippet.as_deref().unwrap_or("").contains("cad.opne"),
        "unexpected snippet: {:?}",
        err.snippet
    );
    assert_eq!(
        err.raw["diagnostics"][0]["code"],
        json!("PREFLIGHT_UNKNOWN_API")
    );
    assert_eq!(
        err.raw["diagnostics"][0]["suggestion"],
        json!("Did you mean `cad.open`?")
    );
    let tel = err.telemetry.as_ref().expect("telemetry must be attached");
    assert_eq!(tel.source_bytes, src.len());
    assert!(tel.ast_nodes > 0);
    assert_eq!(tel.compiled_instructions, 0);

    // Shadowed local `cad` binding must NOT trigger PREFLIGHT_UNKNOWN_API
    let shadowed = vm
        .eval(
            "const cad = { opne: (s) => `local:${s}` }; cad.opne(\"ok\")",
            &mut host,
        )
        .expect("shadowed local cad must bypass global API check");
    assert_eq!(shadowed.value, json!("local:ok"));
}

#[test]
fn preflight_blocks_host_require_modules_and_allows_registered() {
    let vm = CadVm::default();
    let mut host = NoopHost;

    for src in [
        "const fs = require(\"fs\"); fs.readFileSync(\"/etc/hosts\");",
        "const fs = require(\"node:fs\"); fs;",
        "const cp = require(\"child_process\"); cp;",
    ] {
        let err = vm
            .eval(src, &mut host)
            .expect_err("blocked host require must fail preflight");
        assert_eq!(err.code, "PREFLIGHT_ERROR");
        assert_eq!(err.name, "PreflightError");
        assert_eq!(
            err.raw["diagnostics"][0]["code"],
            json!("PREFLIGHT_BLOCKED_MODULE")
        );
        assert!(err.raw["diagnostics"][0]["suggestion"].as_str().is_some());
        assert!(err.telemetry.is_some());
    }

    // Explicitly registered module is allowed by preflight
    let report = crate::preflight_source(
        "const p = require(\"path\"); p;",
        "script.ts",
        &BTreeMap::new(),
        &["path".to_owned()],
    )
    .expect("preflight should succeed");
    assert!(report.errors.is_empty());
}

#[test]
fn preflight_warns_on_unnecessary_await_and_empty_script_without_blocking() {
    let vm = CadVm::new(CadVmConfig {
        known_globals: known_cad_globals(),
        ..CadVmConfig::default()
    });
    let mut host = MockCadHost::new();

    let out = vm
        .eval("const d = await cad.open(\"a.dxf\"); return d.source;", &mut host)
        .expect("await on synchronous cad.open should warn without blocking");
    assert_eq!(out.value, json!("a.dxf"));
    assert!(
        out.telemetry
            .preflight_warnings
            .iter()
            .any(|w| w.code == "PREFLIGHT_UNNECESSARY_AWAIT"),
        "expected PREFLIGHT_UNNECESSARY_AWAIT warning, got: {:?}",
        out.telemetry.preflight_warnings
    );

    let mut noop = NoopHost;
    let empty_out = vm
        .eval("// comment only\n", &mut noop)
        .expect("comment-only script should run with warning");
    assert!(
        empty_out
            .telemetry
            .preflight_warnings
            .iter()
            .any(|w| w.code == "PREFLIGHT_EMPTY_SCRIPT")
    );
}

#[test]
fn telemetry_reports_compile_exec_heap_and_gc_runs_on_allocation_loop() {
    let vm = CadVm::new(CadVmConfig {
        max_instructions: 500_000,
        max_heap_bytes: 32 * 1024 * 1024,
        ..CadVmConfig::default()
    });
    let mut host = NoopHost;
    let src = r#"
function churn(n: number): number {
    let last = 0;
    for (let i = 0; i < n; i++) {
        const tmp = { idx: i, tag: "item-" + i };
        last = tmp.idx;
    }
    return last;
}
return churn(5000);
"#;
    let out = vm
        .eval(src, &mut host)
        .expect("allocation loop should complete cleanly");
    assert_eq!(out.value, json!(4999));

    let tel = &out.telemetry;
    assert_eq!(tel.source_bytes, src.len());
    assert!(tel.ast_nodes > 0);
    assert!(tel.compiled_functions >= 2);
    assert!(tel.compiled_instructions > 0);
    assert!(tel.instructions_used > 0);
    assert_eq!(tel.instructions_used, out.instructions_used);
    assert_eq!(tel.instruction_limit, 500_000);
    assert!(tel.heap_bytes_peak > 0);
    assert_eq!(tel.heap_bytes_peak, out.heap_bytes_peak);
    assert_eq!(tel.heap_limit_bytes, 32 * 1024 * 1024);
    assert!(
        tel.gc_runs >= 1,
        "expected GC to run at least once during 5000-object allocation loop, got {}",
        tel.gc_runs
    );

    // Near-budget successful execution also captures hot_lines
    let tight_limit = (out.instructions_used as usize).saturating_add(1_000);
    let vm_near = CadVm::new(CadVmConfig {
        max_instructions: tight_limit,
        ..CadVmConfig::default()
    });
    let near_out = vm_near
        .eval(src, &mut host)
        .expect("near-budget run should still succeed");
    assert!(
        !near_out.telemetry.hot_lines.is_empty(),
        "hot_lines should be populated when instructions_used * 2 >= max_instructions"
    );
}

#[test]
fn error_telemetry_populated_on_syntax_error_and_instruction_budget_exceeded() {
    let mut host = NoopHost;

    // 1. SYNTAX_ERROR preserves syntax error code/location AND attaches telemetry
    let vm_syntax = CadVm::default();
    let bad_src = "const broken = (;\n";
    let syn_err = vm_syntax
        .eval(bad_src, &mut host)
        .expect_err("broken syntax must fail");
    assert_eq!(syn_err.code, "SYNTAX_ERROR");
    let syn_tel = syn_err
        .telemetry
        .as_ref()
        .expect("SYNTAX_ERROR must include telemetry");
    assert_eq!(syn_tel.source_bytes, bad_src.len());
    assert_eq!(syn_tel.instruction_limit, crate::DEFAULT_MAX_INSTRUCTIONS);
    assert_eq!(syn_tel.heap_limit_bytes, crate::DEFAULT_MAX_HEAP_BYTES);

    // 2. INSTRUCTION_BUDGET_EXCEEDED attaches telemetry with hot_lines pointing at tight loop
    let vm_fuel = CadVm::new(CadVmConfig {
        max_instructions: 3_000,
        ..CadVmConfig::default()
    });
    let loop_src = "let acc = 0;\nfor (let i = 0; i < 100000; i++) {\n  acc += i;\n}\nreturn acc;\n";
    let fuel_err = vm_fuel
        .eval(loop_src, &mut host)
        .expect_err("tight loop must hit instruction limit");
    assert_eq!(fuel_err.code, "INSTRUCTION_BUDGET_EXCEEDED");
    let fuel_tel = fuel_err
        .telemetry
        .as_ref()
        .expect("INSTRUCTION_BUDGET_EXCEEDED must include telemetry");
    assert_eq!(fuel_tel.source_bytes, loop_src.len());
    assert!(fuel_tel.compiled_functions >= 1);
    assert!(fuel_tel.compiled_instructions > 0);
    assert!(fuel_tel.instructions_used > 0);
    assert!(fuel_tel.heap_bytes_peak > 0);
    assert!(!fuel_tel.hot_lines.is_empty());
    let top_line = fuel_tel.hot_lines[0]["line"].as_u64().unwrap_or(0);
    assert!(
        top_line == 2 || top_line == 3,
        "expected top hot line to point to loop line 2 or 3, got {:?}",
        fuel_tel.hot_lines
    );

    // 3. eval_with_module_bootstrap also runs preflight and populates telemetry
    let vm_boot = CadVm::new(CadVmConfig {
        known_globals: known_cad_globals(),
        ..CadVmConfig::default()
    });
    let mut boot_host = NativeBootstrapHost::new();
    let boot_err = vm_boot
        .eval_with_module_bootstrap("cad", BOOTSTRAP_JS, "cad.opne(\"x.dwg\");", &mut boot_host)
        .expect_err("bootstrap eval must fail preflight on typo");
    assert_eq!(boot_err.code, "PREFLIGHT_ERROR");
    assert!(boot_err.message.contains("cad.open"));
    assert!(boot_host.opened.is_empty());
    assert!(boot_err.telemetry.is_some());
}

#[test]
fn heap_bomb_and_uncharged_array_growth_trip_heap_limit_fast() {
    let vm = CadVm::new(CadVmConfig::default());
    let mut host = NativeBootstrapHost::new();

    // 1. Tight-loop Array.fill heap bomb payload must hit HEAP_LIMIT_EXCEEDED fast.
    let err1 = vm
        .eval("const a=[]; while(true){ a.push(new Array(100000).fill(1)); }", &mut host)
        .expect_err("heap_bomb_64m must fail");
    assert_eq!(err1.code, "HEAP_LIMIT_EXCEEDED", "got {}: {}", err1.code, err1.message);

    // 2. Zero-fuel sparse array length expansion must hit HEAP_LIMIT_EXCEEDED.
    let err2 = vm
        .eval("const a=[]; for(let i=0;i<1000;i++){ const b=[]; b.length=1000000; a.push(b); }", &mut host)
        .expect_err("sparse length bomb must fail");
    assert_eq!(err2.code, "HEAP_LIMIT_EXCEEDED", "got {}: {}", err2.code, err2.message);

    // 3. Sub-1KiB string accumulation must not bypass heap accounting.
    let vm_small = CadVm::new(CadVmConfig {
        max_heap_bytes: 2 * 1024 * 1024,
        ..CadVmConfig::default()
    });
    let err3 = vm_small
        .eval("const a=[]; const s='x'.repeat(500); for(let i=0;i<10000;i++){ a.push(s); }", &mut host)
        .expect_err("sub-1KiB string bomb must fail");
    assert_eq!(err3.code, "HEAP_LIMIT_EXCEEDED", "got {}: {}", err3.code, err3.message);

    // 4. Array.prototype indexed setter still runs (fast fill falls back cleanly).
    let res4 = vm
        .eval(
            "let hits=0; Object.defineProperty(Array.prototype, 0, { configurable: true, set(v){ hits+=v; } }); const x=new Array(2).fill(3); delete Array.prototype[0]; return hits;",
            &mut host,
        )
        .expect("setter fallback must succeed");
    assert_eq!(res4.value, serde_json::json!(3));
}

#[test]
fn array_elements_written_after_a_removal_are_visible() {
    let vm = CadVm::new(CadVmConfig::default());
    for (script, expected) in [
        ("const a=[1]; a.pop(); a.push(9); return [a.length, a[0], a.at(0), 0 in a, Object.keys(a)];", json!([1, 9, 9, true, ["0"]])),
        ("const a=[1,2]; a.shift(); a.push(3); return [a[0], a[1]];", json!([2, 3])),
        ("const a=[1,2]; a.splice(1,1); a.push(3); return [a[0], a[1]];", json!([1, 3])),
        ("const a=[1,2,3]; delete a[1]; a.fill(7); return [a[0], a[1], a[2]];", json!([7, 7, 7])),
        ("const a=[3,1,2]; delete a[0]; a.sort(); return [a[0], a[1], a.length, 2 in a];", json!([1, 2, 3, false])),
        ("const a=[]; delete a[1]; a.push(4,5); return [a[0], a[1]];", json!([4, 5])),
        // Depth-first walk: every pop reads the slot that an earlier pop vacated.
        ("const kids={r:['a','b'],a:['c'],b:[],c:[]}; const stack=['r']; const seen=[]; while(stack.length){ const n=stack.pop(); seen.push(n); for(const k of kids[n]) stack.push(k); } return seen;", json!(["r", "b", "a", "c"])),
        // `delete` itself still leaves a hole.
        ("const a=[1,2]; delete a[0]; return [a.length, 0 in a, a[0] === undefined, Object.keys(a)];", json!([2, false, true, ["1"]])),
    ] {
        let out = vm
            .eval(script, &mut NoopHost)
            .unwrap_or_else(|e| panic!("{script}: {}: {}", e.code, e.message));
        assert_eq!(out.value, expected, "{script}");
    }
}
