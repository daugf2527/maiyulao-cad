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

#[test]
fn native_typescript_execution_covers_types_param_props_enums_namespaces_exports_and_suspend() {
    let vm = CadVm::default();
    let res = vm
        .eval(
            r#"
            import type { Foo } from "cad";
            declare const ambientUnused: number;
            interface Point { x: number; y: number; label?: string; }
            type Pair<T, U = T> = [T, U];
            function wrap(v: number): string;
            function wrap(v: string): string;
            function wrap(v: number | string): string { return String(v); }
            function identity<T>(this: unknown, value: T): T { return value; }
            const p = { x: 3, y: 4 } satisfies Point;
            const tuple: Pair<number> = [p.x as number, (<number>p.y)!];
            const readonlyArr = [10, 20] as const;
            const boxed = identity<number>(tuple[0] + tuple[1]);
            const obj: { count?: number } = {};
            (obj.count as number) = boxed + readonlyArr[1];
            return { wrapped: [wrap(7), wrap("ok")], total: obj.count! };
            "#,
            &mut NoopHost,
        )
        .expect("TS types/generics/overloads/assertions must execute");
    assert_eq!(res.value, json!({ "wrapped": ["7", "ok"], "total": 27 }));

    let cls = vm
        .eval(
            r#"
            interface Named { readonly name: string; }
            abstract class Entity implements Named {
                abstract describe(): string;
                constructor(public readonly name: string, protected level: number = 1) {}
            }
            class Hero extends Entity {
                override describe(): string {
                    return `${this.name}:${this.level}:${this.role}:${this.power}`;
                }
                constructor(name: string, private readonly role: string, public power: number = 99) {
                    super(name, 5);
                }
            }
            const h = new Hero("Ada", "mage");
            return [h.name, h.power, h.describe()];
            "#,
            &mut NoopHost,
        )
        .expect("TS parameter properties must work in base and derived classes");
    assert_eq!(cls.value, json!(["Ada", 99, "Ada:5:mage:99"]));

    let enums = vm
        .eval(
            r#"
            enum Status { Idle, Running = 10, Done, Failed = -1 }
            enum Dir { Up = "UP", Down = "DOWN" }
            const enum Flags { Read = 1, Write = 2 }
            namespace MathUtil {
                export const factor: number = 3;
                export function scale(v: number): number { return v * factor; }
            }
            return {
                vals: [Status.Idle, Status.Running, Status.Done, Status.Failed],
                rev: [Status[0], Status[10], Status[11], Status[-1]],
                dir: [Dir.Up, Dir.Down],
                flags: Flags.Read | Flags.Write,
                scaled: MathUtil.scale(7),
            };
            "#,
            &mut NoopHost,
        )
        .expect("TS enums and namespaces must execute");
    assert_eq!(
        enums.value,
        json!({
            "vals": [0, 10, 11, -1],
            "rev": ["Idle", "Running", "Done", "Failed"],
            "dir": ["UP", "DOWN"],
            "flags": 3,
            "scaled": 21,
        })
    );

    let exported = vm
        .eval(
            r#"
            export type UserId = string;
            export interface User { id: UserId; name: string; }
            export const version: number = 2;
            export function greet(u: User): string { return `hi ${u.name}`; }
            export enum Role { Admin = "admin" }
            const hidden = 42;
            export { hidden as answer };
            export default function mainExport(): string { return greet({ id: "1", name: "QA" }); }
            return {
                version: exports.version,
                greeted: exports.default(),
                role: module.exports.Role.Admin,
                answer: exports.answer,
            };
            "#,
            &mut NoopHost,
        )
        .expect("ESM exports must populate CommonJS exports");
    assert_eq!(
        exported.value,
        json!({ "version": 2, "greeted": "hi QA", "role": "admin", "answer": 42 })
    );

    // Verify suspend/snapshot/resume across host tool call preserves TS classes & types.
    let ts_src = r#"
        import { read } from "io";
        interface Summary { path: string; bytes: number; }
        class Report {
            constructor(public readonly path: string, public readonly content: string) {}
            toSummary(): Summary { return { path: this.path, bytes: this.content.length }; }
        }
        const raw = read({ path: "demo.ts" }) as string;
        return new Report("demo.ts", raw).toSummary();
    "#;
    let prog = crate::compile_with_libraries(
        ts_src,
        BTreeMap::from([("io".to_owned(), BTreeMap::from([("read".to_owned(), "io.read".to_owned())]))]),
    )
    .expect("compile TS suspend script");
    let mut rt = crate::Runtime::new(prog, crate::ENTRY, Vec::new()).expect("runtime init");
    let _action = match rt.next() {
        crate::State::Action(a) => a,
        other => panic!("expected Action, got {other:?}"),
    };
    let snap = serde_json::to_string(&rt).expect("serialize suspended TS VM");
    let mut restored: crate::Runtime =
        serde_json::from_str(&snap).expect("restore suspended TS VM");
    restored.resume(json!("hello ts"), false).expect("resume");
    match restored.next() {
        crate::State::Returned(v) => assert_eq!(v, json!({ "path": "demo.ts", "bytes": 8 })),
        other => panic!("expected Returned, got {other:?}"),
    }
}

#[test]
fn generators_yield_star_finally_throw_and_async_generators_work() {
    let vm = CadVm::default();
    let sync_res = vm
        .eval(
            r#"
            function* inner() {
                yield 2;
                yield 3;
                return 99;
            }
            function* outer() {
                yield 1;
                const got = yield* inner();
                yield got;
            }
            const values = [];
            for (const v of outer()) values.push(v);

            class Counter {
                constructor(n) { this.n = n; }
                *[Symbol.iterator]() {
                    for (let i = 0; i < this.n; i++) yield i * 10;
                }
            }

            let closed = false;
            function* withFinally() {
                try {
                    yield "a";
                    yield "b";
                } finally {
                    closed = true;
                }
            }
            const f = withFinally();
            const first = f.next();
            const ret = f.return("stop");

            function* catchThrow() {
                try {
                    yield "ready";
                    yield "never";
                } catch (e) {
                    yield "caught:" + e;
                }
            }
            const t = catchThrow();
            t.next();
            const afterThrow = t.throw("boom");

            return {
                values,
                spread: [...new Counter(3)],
                first,
                ret,
                closed,
                afterThrow,
            };
            "#,
            &mut NoopHost,
        )
        .expect("sync generators must succeed");
    assert_eq!(
        sync_res.value,
        json!({
            "values": [1, 2, 3, 99],
            "spread": [0, 10, 20],
            "first": { "value": "a", "done": false },
            "ret": { "value": "stop", "done": true },
            "closed": true,
            "afterThrow": { "value": "caught:boom", "done": false },
        })
    );

    let async_res = vm
        .eval(
            r#"
            async function* stream() {
                yield await Promise.resolve(10);
                yield 20;
                yield* [30, 40];
            }
            const out = [];
            for await (const item of stream()) {
                out.push(item);
            }
            return out;
            "#,
            &mut NoopHost,
        )
        .expect("async generators must succeed");
    assert_eq!(async_res.value, json!([10, 20, 30, 40]));

    let mut host = NativeBootstrapHost::new();
    let boot_gen = vm
        .eval_with_module_bootstrap(
            "cad",
            BOOTSTRAP_JS,
            r#"
            function* pairs(xs) {
                for (let i = 0; i < xs.length; i++) yield [i, xs[i]];
            }
            return [...pairs(["a", "b"])];
            "#,
            &mut host,
        )
        .expect("generator inside eval_with_module_bootstrap must succeed");
    assert_eq!(boot_gen.value, json!([[0, "a"], [1, "b"]]));
}

#[test]
fn sync_generator_throw_without_local_handler_unwinds_to_the_resuming_caller() {
    let vm = CadVm::default();
    let res = vm
        .eval(
            r#"
            function* boom() {
                yield 1;
                throw new Error("gen-fail");
            }

            // next() caller catches; the generator is completed afterwards.
            const g = boom();
            const first = g.next();
            let caught = null;
            try { g.next(); } catch (e) { caught = e.message; }
            const afterCatch = g.next();
            const afterCatchState = [afterCatch.value === undefined, afterCatch.done];

            // for...of driver catches after consuming the yielded value.
            const seen = [];
            let forOf = null;
            try { for (const v of boom()) seen.push(v); } catch (e) { forOf = e.message; }

            // Spread driver catches.
            let spread = null;
            try { [...boom()]; } catch (e) { spread = e.message; }

            // yield* without a handler: escapes the inner AND outer generator.
            function* outerNoCatch() { yield* boom(); yield "never"; }
            const o = outerNoCatch();
            o.next();
            let nested = null;
            try { o.next(); } catch (e) { nested = e.message; }
            const outerAfterNext = o.next();
            const outerAfter = [outerAfterNext.value === undefined, outerAfterNext.done];

            // yield* inside the outer generator's own try/catch keeps it alive.
            function* outerCatch() {
                try { yield* boom(); } catch (e) { yield "outer:" + e.message; }
                yield "outer-done";
            }
            const recovered = [...outerCatch()];

            // throw() injected at a yield with no handler propagates back out.
            function* plain() { yield 1; yield 2; }
            const p = plain();
            p.next();
            let injected = null;
            try { p.throw("injected"); } catch (e) { injected = e; }
            const plainAfterNext = p.next();
            const plainAfter = [plainAfterNext.value === undefined, plainAfterNext.done];

            // An async caller sees the generator's exception as a rejection.
            async function viaAsync() {
                const it = boom();
                it.next();
                it.next();
                return "unreached";
            }
            let asyncCaught = null;
            try { await viaAsync(); } catch (e) { asyncCaught = e.message; }
            const viaThen = await viaAsync().then(() => "fulfilled", (e) => "rejected:" + e.message);

            // An async function failing inside a generator body owns its own
            // exception: it rejects its promise and the generator keeps going.
            async function failing() { throw new Error("inner-async"); }
            function* withAsync() {
                const pending = failing();
                yield pending;
                yield "still-alive";
            }
            const w = withAsync();
            const innerRejection = await w.next().value.catch((e) => e.message);
            const alive = w.next();

            // Async generators keep rejecting the pending request.
            async function* agen() { yield 1; throw new Error("ag-fail"); }
            const agSeen = [];
            let agCaught = null;
            try { for await (const v of agen()) agSeen.push(v); } catch (e) { agCaught = e.message; }

            return {
                first, caught, afterCatch: afterCatchState,
                seen, forOf, spread,
                nested, outerAfter, recovered,
                injected, plainAfter,
                asyncCaught, viaThen,
                innerRejection, alive,
                agSeen, agCaught,
            };
            "#,
            &mut NoopHost,
        )
        .expect("generator exceptions must reach the caller's handlers");
    assert_eq!(
        res.value,
        json!({
            "first": { "value": 1, "done": false },
            "caught": "gen-fail",
            "afterCatch": [true, true],
            "seen": [1],
            "forOf": "gen-fail",
            "spread": "gen-fail",
            "nested": "gen-fail",
            "outerAfter": [true, true],
            "recovered": [1, "outer:gen-fail", "outer-done"],
            "injected": "injected",
            "plainAfter": [true, true],
            "asyncCaught": "gen-fail",
            "viaThen": "rejected:gen-fail",
            "innerRejection": "inner-async",
            "alive": { "value": "still-alive", "done": false },
            "agSeen": [1],
            "agCaught": "ag-fail",
        })
    );

    // Negative: with no handler anywhere the program still fails, with the
    // generator's own error class and message.
    let err = vm
        .eval(
            r#"
            function* broken() { yield 1; throw new RangeError("gen-unhandled"); }
            const it = broken();
            it.next();
            it.next();
            return "unreached";
            "#,
            &mut NoopHost,
        )
        .expect_err("an exception no frame handles must still fail the program");
    assert_eq!(err.name, "RangeError");
    assert!(err.message.contains("gen-unhandled"), "{err:?}");
}

#[test]
fn typescript_enums_fold_constant_and_member_reference_initializers() {
    let vm = CadVm::default();
    let res = vm
        .eval(
            r#"
            enum Shift { A = 1 << 1, B, C = ~A, D }
            enum Perm {
                None = 0, R = 1 << 2, W = 1 << 1, X = 1,
                RW = R | W, RWX = RW | X, Alias = Perm.R, Br = Perm["W"], Next,
            }
            const W = 100;
            enum Shadow { W = 2, Y = W + 1 }
            enum Mixed {
                Base = 10, Neg = -Base, Pow = 2 ** 10, Mod = -7 % 3, Ushr = -1 >>> 28,
                Sh = 1 << 33, Div = Base / 4, Tpl = `v${Base}`, Cat = "a" + Base + 0.5,
            }
            enum Self { One = 1, Three = Self.One * 3 }
            let calls = 0;
            function seed(): number { calls++; return 40; }
            enum Computed { A = seed(), B = A + 1, C = A + B, D = Computed.C + 1 }
            enum Runtime { Base = 3, Scaled = Math.max(Base, 2) * 2, Next = Scaled + 1 }
            enum NonFinite { Inf = 1 / 0, NegZero = -0, Nan = 0 / 0, AfterNeg = -1 >>> 0 }
            return {
                shift: [Shift.A, Shift.B, Shift.C, Shift.D, Shift[3], Shift[-3]],
                perm: [Perm.RW, Perm.RWX, Perm.Alias, Perm.Br, Perm.Next, Perm[6], Perm[7]],
                shadow: [Shadow.W, Shadow.Y, W],
                mixed: [Mixed.Neg, Mixed.Pow, Mixed.Mod, Mixed.Ushr, Mixed.Sh, Mixed.Div,
                        Mixed.Tpl, Mixed.Cat, Mixed["v10"] === undefined, Mixed[1024]],
                self: [Self.Three, Self[3]],
                computed: [Computed.A, Computed.B, Computed.C, Computed.D,
                           Computed[40], Computed[82], calls],
                runtime: [Runtime.Scaled, Runtime.Next, Runtime[7]],
                nonFinite: [NonFinite.Inf > 1e308, 1 / NonFinite.NegZero === 1 / 0,
                            NonFinite.Nan !== NonFinite.Nan, NonFinite.AfterNeg],
            };
            "#,
            &mut NoopHost,
        )
        .expect("computed and referencing enum initializers must execute");
    assert_eq!(
        res.value,
        json!({
            "shift": [2, 3, -3, -2, "B", "C"],
            "perm": [6, 7, 4, 2, 3, "RW", "RWX"],
            "shadow": [2, 3, 100],
            "mixed": [-10, 1024, -1, 15, 2, 2.5, "v10", "a100.5", true, "Pow"],
            "self": [3, "Three"],
            "computed": [40, 41, 81, 82, "A", "D", 1],
            "runtime": [6, 7, "Next"],
            // `tsc` folds -0 to 0; ToUint32(-1) is beyond i32, so the literal
            // needs an explicit width.
            "nonFinite": [true, true, true, 4_294_967_295_u32],
        })
    );

    // Negative: a member without an initializer after a string member or a
    // computed member is TypeScript error 1061 (as `tsc` reports it) and must
    // not silently become 0, NaN or undefined.
    for (source, member) in [
        (r#"enum Bad { S = "s", T } return Bad.T;"#, "Bad.T"),
        (r#"enum Bad { S = `t${"s"}`, T } return Bad.T;"#, "Bad.T"),
        ("enum Rt { A = Math.floor(1.5), B } return Rt.B;", "Rt.B"),
        ("enum Rt { A = 1, B = [2].length, C, D = 4 } return Rt.D;", "Rt.C"),
    ] {
        let err = vm
            .eval(source, &mut NoopHost)
            .expect_err("an initializer-less member after a non-numeric constant must fail");
        assert_eq!(err.name, "SyntaxError", "{source}");
        assert!(
            err.message.contains(&format!("Enum member must have initializer: {member}")),
            "{source}: {err:?}"
        );
    }

    // Boundary: the auto-increment keeps counting from any folded number,
    // including negative, fractional and beyond-i32 constants.
    let res = vm
        .eval(
            "enum Edge { Neg = -2, N1, Frac = 0.5, F1, Big = 2 ** 31, B1, Zero = -0, Z1 }
             return [Edge.N1, Edge.F1, Edge.B1, Edge.Z1, Edge[-1], Edge[1.5], Edge[2147483649]];",
            &mut NoopHost,
        )
        .expect("auto-increment after folded constants must execute");
    assert_eq!(
        res.value,
        json!([-1, 1.5, 2_147_483_649_u32, 1, "N1", "F1", "B1"])
    );
}

#[test]
fn loop_guard_persists_across_host_tool_suspensions() {
    let libs = BTreeMap::from([(
        "sys".to_owned(),
        BTreeMap::from([("ping".to_owned(), "sys.ping".to_owned())]),
    )]);
    let mut repl = crate::Runtime::new_repl(libs.clone()).expect("new repl");
    let mut state = repl
        .append_segment("while (true) { sys.ping(); }", libs.clone(), false)
        .expect("append stuck loop");
    let mut calls = 0usize;
    let err = loop {
        match state {
            crate::State::Action(_) => {
                calls += 1;
                assert!(calls <= 5_000, "loop_guard failed to trip within 5000 calls");
                state = repl.resume_and_next(json!(0), false);
            }
            crate::State::Failed(err) => break err,
            other => panic!("expected INFINITE_LOOP_DETECTED, got {other:?}"),
        }
    };
    assert_eq!(err["code"], "INFINITE_LOOP_DETECTED");
    assert_eq!(err["reason"], "state_cycle");

    let mut ok_repl = crate::Runtime::new_repl(libs.clone()).expect("new repl");
    let mut ok_state = ok_repl
        .append_segment(
            "let i = 0; while (i < 5) { sys.ping(); i += 1; } return i;",
            libs,
            true,
        )
        .expect("append progressing loop");
    let mut ok_calls = 0usize;
    let val = loop {
        match ok_state {
            crate::State::Action(_) => {
                ok_calls += 1;
                ok_state = ok_repl.resume_and_next(json!(0), false);
            }
            crate::State::Returned(v) => break v,
            other => panic!("expected Returned(5), got {other:?}"),
        }
    };
    assert_eq!(val, json!(5));
    assert_eq!(ok_calls, 5);
}

#[test]
fn bootstrap_snapshot_isolates_runs_honors_per_call_config_and_falls_back_for_stateful_boot() {
    let pure_boot = r#"
        const __native = require("__cad_native");
        return {
            tag: "v1",
            read: function (p) { return __native.open(p); },
        };
    "#;
    let mut h1 = NativeBootstrapHost::new();
    let r1 = CadVm::new(CadVmConfig {
        fixed_now_ms: 1_700_000_000_000,
        ..CadVmConfig::default()
    })
    .eval_with_module_bootstrap(
        "cad",
        pure_boot,
        r#"
        globalThis.leaked = 123;
        cad.tag = "mutated";
        return { now: Date.now(), tag: cad.tag, leaked: globalThis.leaked };
        "#,
        &mut h1,
    )
    .expect("first snapshot call");
    assert_eq!(
        r1.value,
        json!({ "now": 1_700_000_000_000i64, "tag": "mutated", "leaked": 123 })
    );

    let mut h2 = NativeBootstrapHost::new();
    let r2 = CadVm::new(CadVmConfig {
        fixed_now_ms: 1_800_000_000_000,
        max_instructions: 500_000,
        ..CadVmConfig::default()
    })
    .eval_with_module_bootstrap(
        "cad",
        pure_boot,
        r#"
        return { now: Date.now(), tag: cad.tag, leaked: globalThis.leaked === undefined };
        "#,
        &mut h2,
    )
    .expect("second snapshot call");
    assert_eq!(
        r2.value,
        json!({ "now": 1_800_000_000_000i64, "tag": "v1", "leaked": true })
    );

    // Stateful bootstrap calling a native tool during init falls back to live execution.
    let stateful_boot = r#"
        const __native = require("__cad_native");
        const init = __native.open("seed.dwg");
        return { seed: init };
    "#;
    let mut h3 = NativeBootstrapHost::new();
    let r3 = CadVm::default()
        .eval_with_module_bootstrap("cad", stateful_boot, "return cad.seed;", &mut h3)
        .expect("stateful bootstrap must fall back cleanly");
    assert_eq!(r3.value, json!({ "id": "doc-boot-1", "path": "seed.dwg" }));
    assert_eq!(h3.opened, vec!["seed.dwg"]);
}

#[test]
fn bootstrap_snapshot_matches_live_bootstrap_for_per_call_clock_and_prng() {
    // A bootstrap that observes `Date.now()` / `Math.random()` must see the
    // caller's config, and the user phase must continue the same PRNG stream,
    // exactly as an uncached live bootstrap on one heap would.
    let boot = r#"
        const __native = require("__cad_native");
        return { t: Date.now(), r: Math.random() };
    "#;
    let user = "return { t: cad.t, r: cad.r, next: Math.random() };";
    let reference = "return { t: Date.now(), r: Math.random(), next: Math.random() };";
    let configs = [
        CadVmConfig {
            random_seed: 7,
            fixed_now_ms: 111,
            ..CadVmConfig::default()
        },
        CadVmConfig {
            random_seed: 99,
            fixed_now_ms: 1_800_000_000_000,
            ..CadVmConfig::default()
        },
    ];
    let mut seen = Vec::new();
    for config in configs {
        let expected = CadVm::new(config.clone())
            .eval(reference, &mut NativeBootstrapHost::new())
            .expect("reference eval")
            .value;
        // Cold (first) and warm (cached clone) calls must both match.
        for _ in 0..2 {
            let got = CadVm::new(config.clone())
                .eval_with_module_bootstrap("cad", boot, user, &mut NativeBootstrapHost::new())
                .expect("bootstrap eval")
                .value;
            assert_eq!(got, expected, "snapshot diverged from live bootstrap for {config:?}");
        }
        seen.push(expected);
    }
    // Negative: different configs must not share one cached snapshot.
    assert_ne!(seen[0], seen[1]);
}

#[test]
fn bootstrap_user_phase_keeps_skip_gc_on_suspend_policy() {
    // `VM_GC_STRESS` collects on every heartbeat by design.
    if crate::heap::gc_stress() {
        return;
    }
    let boot = r#"
        const __native = require("__cad_native");
        return { add: function (i) { return __native.addCircle(i, i, 1); } };
    "#;
    const HOST_CALLS: usize = 100;
    let user = format!(
        "let last = 0; for (let i = 0; i < {HOST_CALLS}; i++) {{ last = cad.add(i); }} return last;"
    );
    for _ in 0..2 {
        let mut host = NativeBootstrapHost::new();
        let out = CadVm::default()
            .eval_with_module_bootstrap("cad", boot, &user, &mut host)
            .expect("host-call loop");
        assert_eq!(out.value, json!(HOST_CALLS));
        assert_eq!(host.ops.len(), HOST_CALLS);
        // Every host call suspends the runtime. With per-suspension compaction
        // re-enabled this would be ~HOST_CALLS full-heap collections; the
        // in-run collector may run at most once for this small working set
        // (its first schedule), independent of the number of host calls.
        assert!(
            out.telemetry.gc_runs <= 1,
            "user phase ran {} GCs for {HOST_CALLS} host calls",
            out.telemetry.gc_runs
        );
    }
}

#[test]
fn bootstrap_snapshot_runtime_failures_fall_back_to_live_classification() {
    // A pure bootstrap that throws is not a compile error: it must surface the
    // same runtime error on the cold and the warm call.
    let boot = r#"
        const __native = require("__cad_native");
        throw new RangeError("boot exploded");
    "#;
    for _ in 0..2 {
        let err = CadVm::default()
            .eval_with_module_bootstrap("cad", boot, "return 1;", &mut NativeBootstrapHost::new())
            .expect_err("throwing bootstrap must fail");
        assert_eq!(err.name, "RangeError", "runtime failure mislabelled: {err:?}");
        assert_ne!(err.code, "SYNTAX_ERROR", "{err:?}");
        assert!(err.message.contains("boot exploded"), "{err:?}");
    }
    // A bootstrap that returns a non-object keeps its BOOTSTRAP_ERROR.
    for _ in 0..2 {
        let err = CadVm::default()
            .eval_with_module_bootstrap("cad", "return 42;", "return 1;", &mut NativeBootstrapHost::new())
            .expect_err("non-object bootstrap must fail");
        assert_eq!(err.code, "BOOTSTRAP_ERROR", "{err:?}");
    }
}

#[test]
fn bootstrap_snapshot_renames_suspended_generator_frames() {
    // A generator paused at `yield` during the bootstrap keeps durable frames
    // that name bootstrap functions by id. Finalizing must rename them with the
    // bootstrap prefix too, or resuming from the user phase would run the
    // user's same-named function (or fail to find the function at all).
    let boot = r#"
        const __native = require("__cad_native");
        function* counter() {
            let i = 0;
            while (true) { yield i; i += 1; }
        }
        const it = counter();
        it.next();
        return { it, counter };
    "#;
    let user = r#"
        function counter() { return "user"; }
        const a = cad.it.next().value;
        const b = cad.it.next().value;
        const fresh = cad.counter();
        return [a, b, fresh.next().value, counter()];
    "#;
    // Cold (live bootstrap) and warm (cloned snapshot) calls must agree.
    for _ in 0..2 {
        let out = CadVm::default()
            .eval_with_module_bootstrap("cad", boot, user, &mut NativeBootstrapHost::new())
            .expect("resuming a bootstrap generator must succeed");
        assert_eq!(out.value, json!([1, 2, 0, "user"]));
    }
}

#[test]
fn bootstrap_snapshot_keeps_pending_async_continuations_and_reactions() {
    // An async function awaiting, and a `.then` registered on, a promise the
    // bootstrap leaves pending are not transient state: the user phase settles
    // the promise and both must run the bootstrap's code, not be dropped and
    // not resolve to a user function of the same name.
    let boot = r#"
        const __native = require("__cad_native");
        let release;
        const gate = new Promise((resolve) => { release = resolve; });
        const state = { awaited: false, thened: 0 };
        async function waiter() {
            const v = await gate;
            state.awaited = true;
            return v * 2;
        }
        const result = waiter();
        gate.then((v) => { state.thened = v; });
        return { release, state, result };
    "#;
    let user = r#"
        function waiter() { return "user"; }
        cad.release(21);
        const doubled = await cad.result;
        return { doubled, awaited: cad.state.awaited, thened: cad.state.thened, mine: waiter() };
    "#;
    for _ in 0..2 {
        let out = CadVm::default()
            .eval_with_module_bootstrap("cad", boot, user, &mut NativeBootstrapHost::new())
            .expect("settling a bootstrap promise from user code must succeed");
        assert_eq!(
            out.value,
            json!({ "doubled": 42, "awaited": true, "thened": 21, "mine": "user" })
        );
    }
}

#[test]
fn bootstrap_reserved_prefix_is_rejected_in_user_code() {
    let boot = r#"
        const __native = require("__cad_native");
        function read(p) { return "boot:" + p; }
        return { read: read };
    "#;
    // Negative: a user function under the bootstrap prefix would replace the
    // renamed bootstrap `read` and be attributed to bootstrap source.
    let hijack = "\nfunction __boot$read(p) { return \"hijacked\"; }\nreturn cad.read(\"x\");\n";
    for _ in 0..2 {
        let err = CadVm::default()
            .eval_with_module_bootstrap("cad", boot, hijack, &mut NativeBootstrapHost::new())
            .expect_err("reserved bootstrap prefix must be rejected");
        assert_eq!(err.code, "SYNTAX_ERROR", "{err:?}");
        assert_eq!(err.name, "SyntaxError", "{err:?}");
        assert!(err.message.contains("__boot$read"), "{err:?}");
        assert!(err.message.contains("reserved"), "{err:?}");
        assert!(
            matches!(err.location, Some(ref at) if at.line == 2),
            "error must point at the user function: {err:?}"
        );
    }
    // Positive boundaries: a name that merely resembles the prefix, a nested
    // function (whose id is scoped under its parent), and a plain same-named
    // user function all keep working and never touch the bootstrap's `read`.
    let allowed = r#"
        function __bootX() { return 1; }
        function outer() {
            function __boot$inner() { return 2; }
            return __boot$inner();
        }
        function read() { return "user"; }
        return [__bootX(), outer(), read(), cad.read("x")];
    "#;
    for _ in 0..2 {
        let out = CadVm::default()
            .eval_with_module_bootstrap("cad", boot, allowed, &mut NativeBootstrapHost::new())
            .expect("names outside the reserved prefix must run");
        assert_eq!(out.value, json!([1, 2, "user", "boot:x"]));
    }
}

#[test]
fn finalize_bootstrap_snapshot_is_single_shot_and_guards_mount() {
    let config = CadVmConfig::default();
    let boot = crate::compile("function helper() { return 7; } return { helper: helper };")
        .expect("compile bootstrap");
    let mut rt = crate::Runtime::new_with_config(boot, crate::ENTRY, Vec::new(), &config)
        .expect("bootstrap runtime");
    rt.set_retain_root_vm_value(true);
    let state = rt.start();
    assert!(matches!(state, crate::State::Returned(_)), "bootstrap did not return: {state:?}");
    let boot_obj = rt.take_root_vm_value_id().expect("bootstrap export object");

    // Negative: user code cannot be mounted on an unfinalized bootstrap.
    let user_program = |source: &str| {
        crate::compiler::compile_with_bootstrap_module(source, crate::libraries::builtin(), "cad")
    };
    let user = user_program("return cad.helper();").expect("compile user");
    let err = rt
        .clone()
        .mount_user_on_bootstrap("cad", boot_obj, user.clone(), &config)
        .expect_err("mount before finalize must fail");
    assert!(format!("{err:#}").contains("must be finalized"), "{err:#}");

    rt.finalize_bootstrap_snapshot("cad", boot_obj).expect("first finalize");
    let ids: Vec<String> = rt.program.functions.keys().cloned().collect();
    assert!(
        ids.iter().all(|id| id.starts_with("$$") || id.starts_with("__boot$")),
        "every bootstrap function must carry the prefix: {ids:?}"
    );
    assert!(ids.iter().any(|id| id == "__boot$helper"), "{ids:?}");

    // Negative: a second finalize must not prefix the functions again.
    let err = rt
        .finalize_bootstrap_snapshot("cad", boot_obj)
        .expect_err("second finalize must fail");
    assert!(format!("{err:#}").contains("already finalized"), "{err:#}");
    let after: Vec<String> = rt.program.functions.keys().cloned().collect();
    assert_eq!(ids, after, "a rejected finalize must leave the snapshot untouched");
    assert!(after.iter().all(|id| !id.starts_with("__boot$__boot$")), "{after:?}");

    // Negative: a reserved user name is rejected and leaves the snapshot clonable.
    let reserved = user_program("function __boot$helper() { return 0; } return __boot$helper();")
        .expect("compile reserved user");
    let err = rt
        .clone()
        .mount_user_on_bootstrap("cad", boot_obj, reserved, &config)
        .expect_err("reserved prefix must be rejected at mount");
    assert!(format!("{err:#}").contains("reserved"), "{err:#}");

    rt.mount_user_on_bootstrap("cad", boot_obj, user, &config)
        .expect("mount on finalized bootstrap");
    match rt.start() {
        crate::State::Returned(value) => assert_eq!(value, json!(7)),
        other => panic!("expected Returned(7), got {other:?}"),
    }
}

/// Run a host-free bootstrap to completion and return it with its export.
fn finished_bootstrap(source: &str) -> (crate::Runtime, crate::heap::HeapId) {
    let config = CadVmConfig::default();
    let boot = crate::compile(source).expect("compile bootstrap");
    let mut rt = crate::Runtime::new_with_config(boot, crate::ENTRY, Vec::new(), &config)
        .expect("bootstrap runtime");
    rt.set_retain_root_vm_value(true);
    let state = rt.start();
    assert!(matches!(state, crate::State::Returned(_)), "bootstrap did not return: {state:?}");
    let boot_obj = rt.take_root_vm_value_id().expect("bootstrap export object");
    (rt, boot_obj)
}

#[test]
fn finalize_bootstrap_snapshot_is_all_or_nothing_when_global_exposure_fails() {
    let config = CadVmConfig::default();
    let user = crate::compiler::compile_with_bootstrap_module(
        "return cad.helper();",
        crate::libraries::builtin(),
        "cad",
    )
    .expect("compile user");
    // Negative: each way a bootstrap can make `globalThis.cad = exports` throw.
    let cases = [
        ("Object.freeze(globalThis);", "not extensible"),
        ("Object.preventExtensions(globalThis);", "not extensible"),
        (
            "Object.defineProperty(globalThis, 'cad', { value: 0, writable: false, configurable: true });",
            "read-only",
        ),
        (
            "Object.defineProperty(globalThis, 'cad', { get() { return 0; }, configurable: true });",
            "read-only",
        ),
    ];
    for (lockdown, reason) in cases {
        let source =
            format!("function helper() {{ return 7; }} {lockdown} return {{ helper: helper }};");
        let (mut rt, boot_obj) = finished_bootstrap(&source);
        let before: Vec<String> = rt.program.functions.keys().cloned().collect();
        for attempt in 0..2 {
            let err = rt
                .finalize_bootstrap_snapshot("cad", boot_obj)
                .expect_err("a global that refuses the module must reject finalize");
            let msg = format!("{err:#}");
            assert!(msg.contains("globalThis.cad"), "{lockdown} #{attempt}: {msg}");
            assert!(msg.contains(reason), "{lockdown} #{attempt}: {msg}");
            // A retry fails for the same reason, never as "already finalized".
            assert!(!msg.contains("already finalized"), "{lockdown} #{attempt}: {msg}");
            let after: Vec<String> = rt.program.functions.keys().cloned().collect();
            assert_eq!(before, after, "{lockdown}: a rejected finalize must not rename");
            assert!(after.iter().any(|id| id == "helper"), "{after:?}");
            assert!(after.iter().all(|id| !id.starts_with("__boot$")), "{after:?}");
        }
        let err = rt
            .clone()
            .mount_user_on_bootstrap("cad", boot_obj, user.clone(), &config)
            .expect_err("a rejected finalize must leave the bootstrap unmountable");
        assert!(format!("{err:#}").contains("must be finalized"), "{lockdown}: {err:#}");
    }

    // Positive boundaries: a writable or configurable-only earlier `cad`, and
    // a frozen object other than `globalThis`, do not block the exposure, and
    // `globalThis.cad` ends up as the export object the bare `cad` names.
    for prelude in [
        "globalThis.cad = 0;",
        "Object.defineProperty(globalThis, 'cad', { value: 0, writable: true, configurable: false });",
        "Object.freeze({ cad: 1 });",
    ] {
        let source =
            format!("function helper() {{ return 7; }} {prelude} return {{ helper: helper }};");
        let (mut rt, boot_obj) = finished_bootstrap(&source);
        rt.finalize_bootstrap_snapshot("cad", boot_obj)
            .unwrap_or_else(|err| panic!("{prelude}: {err:#}"));
        let user = crate::compiler::compile_with_bootstrap_module(
            "return [globalThis.cad === cad, cad.helper()];",
            crate::libraries::builtin(),
            "cad",
        )
        .expect("compile user");
        rt.mount_user_on_bootstrap("cad", boot_obj, user, &config)
            .unwrap_or_else(|err| panic!("{prelude}: {err:#}"));
        match rt.start() {
            crate::State::Returned(value) => assert_eq!(value, json!([true, 7]), "{prelude}"),
            other => panic!("{prelude}: expected Returned, got {other:?}"),
        }
    }
}

#[test]
fn bootstrap_that_freezes_global_fails_the_same_way_cached_and_live() {
    let boot = r#"
        const __native = require("__cad_native");
        function read(p) { return "boot:" + p; }
        Object.freeze(globalThis);
        return { read: read };
    "#;
    // The snapshot build rejects it and falls back to the live path, which
    // reports it; the cached negative outcome must report it identically.
    let mut first: Option<String> = None;
    for _ in 0..3 {
        let user = "return cad.read(\"x\");";
        let err = CadVm::default()
            .eval_with_module_bootstrap("cad", boot, user, &mut NativeBootstrapHost::new())
            .expect_err("a frozen globalThis cannot receive the module");
        assert_eq!(err.code, "VM_INIT_ERROR", "{err:?}");
        assert!(err.message.contains("globalThis.cad"), "{err:?}");
        assert!(err.message.contains("not extensible"), "{err:?}");
        match &first {
            None => first = Some(err.message.clone()),
            Some(msg) => assert_eq!(msg, &err.message, "cached and live outcomes must agree"),
        }
    }
}

#[test]
fn bootstrap_lru_evicts_only_the_coldest_entry_at_capacity() {
    let mut lru = crate::BootstrapLru::new();
    for i in 0..crate::BOOTSTRAP_CACHE_CAPACITY {
        lru.insert(format!("k{i}"), i);
    }
    assert_eq!(lru.len(), crate::BOOTSTRAP_CACHE_CAPACITY);
    // Touch k0 so k1 becomes the coldest.
    assert_eq!(lru.get("k0"), Some(0));
    // Re-inserting a resident key at capacity evicts nothing.
    lru.insert("k2".to_owned(), 22);
    assert_eq!(lru.len(), crate::BOOTSTRAP_CACHE_CAPACITY);
    assert_eq!(lru.get("k2"), Some(22));
    // One new key evicts exactly the coldest entry, never the hot one.
    lru.insert("new".to_owned(), 100);
    assert_eq!(lru.len(), crate::BOOTSTRAP_CACHE_CAPACITY);
    assert!(lru.contains("k0"));
    assert!(!lru.contains("k1"));
    assert!(lru.contains("new"));
    assert_eq!(lru.get("missing"), None);
}

#[test]
fn program_version_15_reads_v14_shaped_json_but_refuses_to_run_it() {
    let program = crate::compile("function f() { return 1; } f();").expect("compile");
    let mut raw = serde_json::to_value(&program).expect("serialize");
    // Strip every Stage 8 field so the JSON looks like a VERSION 14 program.
    if let Some(functions) = raw.get_mut("functions").and_then(Value::as_object_mut) {
        for function in functions.values_mut() {
            if let Some(obj) = function.as_object_mut() {
                obj.remove("is_generator");
            }
        }
    }
    let current: crate::Program = serde_json::from_value(raw.clone()).expect("serde(default) fills is_generator");
    assert!(current.functions.values().all(|f| !f.is_generator));
    assert_eq!(current.version, crate::VERSION);
    crate::Runtime::new(current, crate::ENTRY, Vec::new()).expect("current version runs");

    raw["version"] = json!(crate::VERSION - 1);
    let legacy: crate::Program = serde_json::from_value(raw).expect("v14 JSON deserializes");
    let err = crate::Runtime::new(legacy, crate::ENTRY, Vec::new())
        .err()
        .expect("v14 program must be refused, not run with new opcodes");
    assert!(format!("{err:#}").contains("unsupported program version"), "{err:#}");
}

/// PR #948 review B1: top-level ESM `export`s lower to `exports["x"] = x`, which
/// marks the program `commonjs`; the bootstrap mount path (cadpeek's production
/// `eval_with_module_bootstrap`) must then install `module` / `exports` exactly
/// like `Runtime::new` does, fresh for every call.
#[test]
fn eval_with_module_bootstrap_installs_commonjs_bindings_for_esm_exports() {
    let vm = CadVm::default();
    let run = |source: &str| {
        let mut host = NativeBootstrapHost::new();
        vm.eval_with_module_bootstrap("cad", BOOTSTRAP_JS, source, &mut host)
            .unwrap_or_else(|e| panic!("{source}: {}: {}", e.code, e.message))
            .value
    };

    // ESM exports (TS-typed) next to the bare global bootstrap module.
    let out = run(r#"
export const version: number = 2;
export function greet(name: string): string { return `hi ${name}`; }
export default function mainExport(): string { return greet("QA"); }
const hidden = 42;
export { hidden as answer };
const doc = new cad.Drawing();
doc.circle(0, 0, 1);
({
    version: exports.version,
    viaModule: module.exports.greet("x"),
    def: exports.default(),
    answer: exports.answer,
    same: module.exports === exports,
    circles: doc.circles.length,
})
"#);
    assert_eq!(
        out,
        json!({ "version": 2, "viaModule": "hi x", "def": "hi QA", "answer": 42, "same": true, "circles": 1 })
    );

    // A plain `export` script that never names `exports` itself (the reviewer's
    // repro: `exports is not defined` at 1:1).
    assert_eq!(run("export function f() { return 1; } f()"), json!(1));
    assert_eq!(run("export const x = 3; x * 2"), json!(6));

    // Hand-written CommonJS under the bootstrap, including reassignment.
    assert_eq!(
        run("module.exports = { a: 1 }; exports.b = 2; ({ a: module.exports.a, b: exports.b, replaced: module.exports !== exports })"),
        json!({ "a": 1, "b": 2, "replaced": true })
    );

    // Every call gets its own pair: nothing leaks through the cached snapshot.
    assert_eq!(run("export const leak = 1; Object.keys(exports)"), json!(["leak"]));
    assert_eq!(run("exports.marker = 1; Object.keys(exports)"), json!(["marker"]));
}

/// The `exports[...]` lowering is emitted only when the compiler will install
/// the CommonJS pair, i.e. when the program binds neither `module` nor
/// `exports` anywhere (same rule as the compiler's `commonjs` gate).
#[test]
fn esm_export_lowering_respects_user_bound_module_and_exports_names() {
    let vm = CadVm::default();
    let run_plain = |source: &str| {
        vm.eval(source, &mut NoopHost)
            .unwrap_or_else(|e| panic!("{source}: {}: {}", e.code, e.message))
            .value
    };
    let run_boot = |source: &str| {
        let mut host = NativeBootstrapHost::new();
        vm.eval_with_module_bootstrap("cad", BOOTSTRAP_JS, source, &mut host)
            .unwrap_or_else(|e| panic!("{source}: {}: {}", e.code, e.message))
            .value
    };
    for (source, expected) in [
        // The user's own `exports` is never clobbered.
        (
            "const exports = { mine: true }; export const a = 1; ({ mine: exports.mine, a, hasA: \"a\" in exports })",
            json!({ "mine": true, "a": 1, "hasA": false }),
        ),
        // Parameter / catch / class bindings count too: no assignment is
        // emitted, so no write to an `exports` that is never installed.
        (
            "function pick(exports: { k: number }) { return exports.k; } export const a = 5; pick({ k: a })",
            json!(5),
        ),
        (
            "let caught = 0; try { throw 9; } catch (module) { caught = module; } export const a = 1; caught + a",
            json!(10),
        ),
        (
            "class module { constructor() { this.v = 3; } } export function f() { return new module().v; } f()",
            json!(3),
        ),
        // A name that only appears in an erased type position binds nothing.
        (
            "type Sink = (exports: number) => void; export const a = 7; exports.a",
            json!(7),
        ),
        (
            "function over(exports: number): number; function over(x: any) { return x; } export const a = 8; [over(1), exports.a]",
            json!([1, 8]),
        ),
    ] {
        assert_eq!(run_plain(source), expected, "Runtime::new: {source}");
        assert_eq!(run_boot(source), expected, "bootstrap mount: {source}");
    }
}

/// PR #948 review B2: user programs are parsed as TypeScript first. `f<T>(x)` and
/// `new Set<number>(...)` are also valid ES (`(f < T) > (x)`), so an ES-first parse
/// turned a script whose only TS syntax is a generic call into a comparison
/// (ReferenceError on the type name, or a silent boolean when it resolves).
#[test]
fn typescript_first_parse_keeps_generic_calls_and_plain_js_semantics() {
    let vm = CadVm::default();
    let run = |source: &str| {
        vm.eval(source, &mut NoopHost)
            .unwrap_or_else(|e| panic!("{source}: {}: {}", e.code, e.message))
            .value
    };
    for (source, expected) in [
        // Generic calls / constructions with no other TypeScript syntax.
        ("function id(x) { return x; } return id<number>(5);", json!(5)),
        ("const s = new Set<number>([1, 2, 2]); return s.size;", json!(2)),
        ("const m = new Map<string, number>([[\"a\", 1]]); return m.get(\"a\");", json!(1)),
        ("function pair(a, b) { return [a, b]; } return pair<string, number>(\"k\", 3);", json!(["k", 3])),
        ("class Box { constructor(v) { this.v = v; } } return new Box<number>(4).v;", json!(4)),
        ("return Array.from<number>([1, 2]).length;", json!(2)),
        // The type name also resolves as a value: ES-first silently returned `false`.
        ("const number = 0; function id(x) { return x; } return id<number>(5);", json!(5)),
        // Plain JS keeps its JS meaning under the TypeScript grammar.
        ("const a = 1, b = 2, c = 0; return a < b > c;", json!(true)),
        ("const a = 3, b = 2, c = 1; return [a < b, b > c, (a < b) > c];", json!([false, true, false])),
        (
            "let as = 1, type = 2, declare = 3, namespace = 4, readonly = 5, satisfies = 6, abstract = 7; return as + type + declare + namespace + readonly + satisfies + abstract;",
            json!(28),
        ),
        ("const y = 0; const f = y ? (y) : (z) => z + 1; return f(1);", json!(2)),
    ] {
        assert_eq!(run(source), expected, "{source}");
    }

    // Same on cadpeek's production bootstrap path.
    let mut host = NativeBootstrapHost::new();
    let out = vm
        .eval_with_module_bootstrap(
            "cad",
            BOOTSTRAP_JS,
            "const ids = new Set<string>([\"a\", \"b\", \"a\"]); ids.size",
            &mut host,
        )
        .unwrap_or_else(|e| panic!("{}: {}", e.code, e.message));
    assert_eq!(out.value, json!(2));

    // Source that neither grammar accepts is still a positioned SyntaxError.
    let err = vm
        .eval("const = 1;", &mut NoopHost)
        .expect_err("invalid source must not compile");
    assert_eq!(err.name, "SyntaxError", "{err:?}");
    assert!(err.message.starts_with("TS_PROGRAM 1:7:"), "{err:?}");
}

/// PR #948 review: the instruction budget decides only *whether* a hostless
/// bootstrap finishes, never the state it finishes in, so the cache answers by
/// the instructions the bootstrap charged instead of keying on the budget.
#[test]
fn snapshot_reuse_decides_by_charged_instructions_at_every_boundary() {
    use crate::{SnapshotReuse, snapshot_reuse};
    // Successful entry built under 1_000 that charged 400 instructions.
    assert_eq!(snapshot_reuse(1_000, Some(400), 1_000), SnapshotReuse::Clone);
    assert_eq!(snapshot_reuse(1_000, Some(400), usize::MAX), SnapshotReuse::Clone);
    assert_eq!(snapshot_reuse(1_000, Some(400), 401), SnapshotReuse::Clone);
    // Fuel would reach zero exactly at the boundary: the live run decides.
    assert_eq!(snapshot_reuse(1_000, Some(400), 400), SnapshotReuse::Live);
    assert_eq!(snapshot_reuse(1_000, Some(400), 399), SnapshotReuse::Live);
    assert_eq!(snapshot_reuse(1_000, Some(400), 1), SnapshotReuse::Live);
    assert_eq!(snapshot_reuse(1_000, Some(400), 0), SnapshotReuse::Live);
    // A bootstrap that charged its whole budget is still replayed at that budget.
    assert_eq!(snapshot_reuse(400, Some(400), 400), SnapshotReuse::Clone);
    // A zero-instruction bootstrap needs at least one unit of fuel below its build budget.
    assert_eq!(snapshot_reuse(10, Some(0), 1), SnapshotReuse::Clone);
    assert_eq!(snapshot_reuse(10, Some(0), 0), SnapshotReuse::Live);
    // Failed or stateful entries: never cloned; only a larger budget retries.
    assert_eq!(snapshot_reuse(1_000, None, 1_000), SnapshotReuse::Live);
    assert_eq!(snapshot_reuse(1_000, None, 999), SnapshotReuse::Live);
    assert_eq!(snapshot_reuse(1_000, None, 1_001), SnapshotReuse::Rebuild);
    assert_eq!(snapshot_reuse(0, None, usize::MAX), SnapshotReuse::Rebuild);
    assert_eq!(snapshot_reuse(usize::MAX, None, usize::MAX), SnapshotReuse::Live);
}

#[test]
fn bootstrap_snapshot_key_ignores_budget_but_not_heap_shaping_inputs() {
    let libs: crate::libraries::Libraries = BTreeMap::from([(
        "__cad_native".to_owned(),
        BTreeMap::from([("open".to_owned(), "__cad_native.open".to_owned())]),
    )]);
    let base = CadVmConfig::default();
    let key = |config: &CadVmConfig| crate::bootstrap_snapshot_key("cad", "return {};", &libs, config);
    let reference = key(&base);
    for budget in [0, 1, 500, 60_000_000, usize::MAX] {
        let config = CadVmConfig { max_instructions: budget, ..base.clone() };
        assert_eq!(key(&config), reference, "budget {budget} must share the snapshot");
    }
    // Filename and preflight globals never reach the bootstrap heap either.
    let config = CadVmConfig { filename: "other.js".to_owned(), ..base.clone() };
    assert_eq!(key(&config), reference);
    // Negative: every input that shapes the finished heap splits the key.
    let shaped = [
        CadVmConfig { max_heap_bytes: base.max_heap_bytes / 2, ..base.clone() },
        CadVmConfig { random_seed: base.random_seed.wrapping_add(1), ..base.clone() },
        CadVmConfig { fixed_now_ms: 1, ..base.clone() },
    ];
    for config in &shaped {
        assert_ne!(key(config), reference, "{config:?} must not share the snapshot");
    }
    assert_ne!(crate::bootstrap_snapshot_key("cad2", "return {};", &libs, &base), reference);
    assert_ne!(crate::bootstrap_snapshot_key("cad", "return { a: 1 };", &libs, &base), reference);
    assert_ne!(
        crate::bootstrap_snapshot_key("cad", "return {};", &crate::libraries::Libraries::new(), &base),
        reference
    );
}

#[test]
fn bootstrap_snapshot_shared_across_budgets_matches_live_outcome() {
    // A unique, pure, loop-heavy bootstrap so no other test shares its entry.
    let boot = r#"
        const __native = require("__cad_native");
        let acc = 0;
        for (let i = 0; i < 3000; i++) acc += i;
        return { acc: acc, probe: "pr948-budget-shared" };
    "#;
    let run = |budget: usize| {
        CadVm::new(CadVmConfig { max_instructions: budget, ..CadVmConfig::default() })
            .eval_with_module_bootstrap("cad", boot, "return cad.acc;", &mut NativeBootstrapHost::new())
    };
    let starved = |budget: usize| {
        let err = run(budget).expect_err("a bootstrap that cannot finish must fail like a live run");
        assert_eq!(err.code, "INSTRUCTION_BUDGET_EXCEEDED", "{err:?}");
    };
    // Cold entry built under a starving budget, then a larger budget rebuilds it.
    starved(1_000);
    let mut used = Vec::new();
    for budget in [crate::DEFAULT_MAX_INSTRUCTIONS, 2_000_000, 3_000_001, usize::MAX] {
        let out = run(budget).expect("bootstrap fits this budget");
        assert_eq!(out.value, json!(4_498_500));
        used.push(out.telemetry.instructions_used);
    }
    // The user phase is charged the same whatever budget the caller chose.
    assert!(used.windows(2).all(|w| w[0] == w[1]), "{used:?}");
    // A warm successful entry must not leak into a budget too small for the bootstrap.
    starved(1_000);
    starved(1);
    starved(0);
    assert_eq!(run(2_500_000).expect("warm again").value, json!(4_498_500));
}

/// PR #948 review: Stage 8 adds `heap.generators`, `heap.generator_functions`,
/// `heap.async_generator_functions`, `Frame::generator` and
/// `Frame::generator_function` to the persisted runtime. A suspended runtime
/// saved without them must still restore and resume.
#[test]
fn runtime_snapshot_without_stage8_generator_fields_restores_and_resumes() {
    let libs = BTreeMap::from([(
        "io".to_owned(),
        BTreeMap::from([("read".to_owned(), "io.read".to_owned())]),
    )]);
    let prog = crate::compile_with_libraries(
        r#"
        import { read } from "io";
        const raw = read({ path: "legacy.txt" });
        return raw + "!";
        "#,
        libs,
    )
    .expect("compile");
    let mut rt = crate::Runtime::new(prog, crate::ENTRY, Vec::new()).expect("runtime init");
    match rt.next() {
        crate::State::Action(_) => {}
        other => panic!("expected a host suspension, got {other:?}"),
    }
    let mut raw = serde_json::to_value(&rt).expect("serialize suspended runtime");
    let heap = raw.get_mut("heap").and_then(Value::as_object_mut).expect("heap object");
    for key in ["generators", "generator_functions", "async_generator_functions"] {
        assert!(heap.remove(key).is_some(), "current snapshots carry heap.{key}");
    }
    let frames = raw.get_mut("frames").and_then(Value::as_array_mut).expect("frames");
    assert!(!frames.is_empty(), "a suspended runtime keeps its frames");
    for frame in frames.iter_mut() {
        let frame = frame.as_object_mut().expect("frame object");
        for key in ["generator", "generator_function"] {
            assert!(frame.remove(key).is_some(), "current frames carry {key}");
        }
    }
    let mut restored: crate::Runtime =
        serde_json::from_value(raw).expect("serde(default) fills the Stage 8 fields");
    restored.resume(json!("legacy"), false).expect("resume");
    match restored.next() {
        crate::State::Returned(v) => assert_eq!(v, json!("legacy!")),
        other => panic!("expected Returned, got {other:?}"),
    }
}

#[test]
fn runtime_snapshot_suspended_inside_generator_round_trips() {
    let libs = BTreeMap::from([(
        "io".to_owned(),
        BTreeMap::from([("read".to_owned(), "io.read".to_owned())]),
    )]);
    let prog = crate::compile_with_libraries(
        r#"
        import { read } from "io";
        function* steps() {
            yield "a";
            const mid = read({ path: "g" });
            yield mid;
            yield "z";
        }
        const out = [];
        for (const v of steps()) out.push(v);
        return out.join(",");
        "#,
        libs,
    )
    .expect("compile");
    let mut rt = crate::Runtime::new(prog, crate::ENTRY, Vec::new()).expect("runtime init");
    match rt.next() {
        crate::State::Action(_) => {}
        other => panic!("expected a host suspension inside the generator, got {other:?}"),
    }
    let snap = serde_json::to_string(&rt).expect("serialize");
    let mut restored: crate::Runtime = serde_json::from_str(&snap).expect("restore");
    restored.resume(json!("m"), false).expect("resume");
    match restored.next() {
        crate::State::Returned(v) => assert_eq!(v, json!("a,m,z")),
        other => panic!("expected Returned, got {other:?}"),
    }
}

// Issue #1407: every link of a chain spread over several lines keeps its own
// line. A method call and a property read run at their property name, as V8
// reports them, never at the head of the chain.
fn module_frame_line(err: &crate::VmError) -> Option<usize> {
    err.stack.iter().find(|f| f.function == "<module>").map(|f| f.line)
}

#[test]
fn multiline_method_chain_reports_the_failing_link() {
    let mut host = MockCadHost::new();
    // A call of a missing method fails at that link's property name.
    let src = "const b = { n: 0, add(v) { this.n += v; return this; } };\nb.add(1)\n  .add(2)\n  .nope(3);\n";
    let err = CadVm::default()
        .eval(src, &mut host)
        .expect_err("calling a missing method must fail");
    assert_eq!(err.name, "TypeError", "{err:?}");
    let at = err.location.as_ref().expect("location");
    assert_eq!((at.line, at.column), (4, 4), "{err:?}");
    assert_eq!(module_frame_line(&err), Some(4), "{err:?}");
    assert!(err.snippet.as_deref().unwrap_or("").contains(".nope(3)"), "{err:?}");

    // A throw inside the method: the caller's frame is the failing link.
    let src = "const b = {\n  add(v) {\n    if (v < 0) throw new RangeError('negative');\n    return this;\n  },\n};\nb.add(1)\n  .add(2)\n  .add(-1);\n";
    let err = CadVm::default()
        .eval(src, &mut host)
        .expect_err("the third link must throw");
    assert_eq!(err.name, "RangeError", "{err:?}");
    assert_eq!(err.location.as_ref().map(|l| l.line), Some(3), "{err:?}");
    assert!(err.stack.iter().any(|f| f.function == "<module>" && f.line == 9), "{err:?}");
    assert!(!err.stack.iter().any(|f| f.function == "<module>" && f.line == 7), "{err:?}");

    // Optional-chain and parenthesised callees keep their link too.
    let src = "const b = { add() { return this; } };\nb?.add()\n  ?.add()\n  .nope();\n";
    let err = CadVm::default().eval(src, &mut host).expect_err("optional chain");
    assert_eq!(err.location.as_ref().map(|l| l.line), Some(4), "{err:?}");
    let src = "const b = { add() { return this; } };\n(b.add()\n  .nope)();\n";
    let err = CadVm::default().eval(src, &mut host).expect_err("parenthesised callee");
    assert_eq!(err.location.as_ref().map(|l| l.line), Some(3), "{err:?}");
}

#[test]
fn multiline_property_read_reports_the_failing_link() {
    let mut host = MockCadHost::new();
    let src = "const x = { a: { b: null } };\nconst v = x.a\n  .b\n  .c;\n";
    let err = CadVm::default()
        .eval(src, &mut host)
        .expect_err("reading a property of null must fail");
    assert_eq!(err.name, "TypeError", "{err:?}");
    let at = err.location.as_ref().expect("location");
    assert_eq!((at.line, at.column), (4, 4), "{err:?}");
    assert_eq!(module_frame_line(&err), Some(4), "{err:?}");
    assert!(err.snippet.as_deref().unwrap_or("").contains(".c;"), "{err:?}");

    // A computed key and an optional chain read at their own line.
    let src = "const x = { a: null };\nconst k = 'b';\nconst v = x\n  .a\n  [k];\n";
    let err = CadVm::default().eval(src, &mut host).expect_err("computed read");
    assert_eq!(err.location.as_ref().map(|l| l.line), Some(5), "{err:?}");
    let src = "const x = { a: { b: null } };\nconst v = x?.a\n  .b\n  .c;\n";
    let err = CadVm::default().eval(src, &mut host).expect_err("optional read");
    assert_eq!(err.location.as_ref().map(|l| l.line), Some(4), "{err:?}");
}

#[test]
fn single_line_positions_and_lazy_reads_are_unchanged() {
    let mut host = MockCadHost::new();
    // Single-line chains still report their own line.
    let err = CadVm::default()
        .eval("const x = { a: null };\nconst v = x.a.b;\n", &mut host)
        .expect_err("null read");
    assert_eq!(err.location.as_ref().map(|l| l.line), Some(2), "{err:?}");
    let err = CadVm::default()
        .eval("const b = { add() { return this; } };\nb.add().add().nope();\n", &mut host)
        .expect_err("missing method");
    assert_eq!(err.location.as_ref().map(|l| l.line), Some(2), "{err:?}");
    assert_eq!(module_frame_line(&err), Some(2), "{err:?}");

    // Reads stay lazy where the language says so: short-circuit, ternary and
    // optional branches never read, and loop tests re-read every iteration.
    let out = CadVm::default()
        .eval(
            "const x = { a: null, list: [1, 2, 3] };\n\
             const and = x.a && x.a\n  .b;\n\
             const or = x.list.length > 0 || x.a.b;\n\
             const pick = x.a === null ? 0 : x.a\n  .b;\n\
             const opt = x.a?.b\n  .c;\n\
             let n = 0;\n\
             while (x.list\n  .length) { x.list.pop(); n++; }\n\
             ({ and, or, pick, opt: opt === undefined, n, chained: [1, 2].map((v) => v * 2)\n  .filter((v) => v > 2)\n  .length })",
            &mut host,
        )
        .expect("guarded reads must not throw");
    assert_eq!(
        out.value,
        json!({"and": null, "or": true, "pick": 0, "opt": true, "n": 3, "chained": 1})
    );
}

#[test]
fn array_flat_ends_cycles_and_deep_nesting_with_catchable_range_errors() {
    let script = r#"
const a = [];
a.push(a);
let cyclic = "";
try { a.flat(Infinity); cyclic = "returned"; } catch (e) { cyclic = e.name; }
const b = [1];
b.push(b);
const bounded = b.flat(3).length;
let deep = [7];
for (let i = 0; i < 20000; i++) deep = [deep];
let tooDeep = "";
try { deep.flat(Infinity); tooDeep = "returned"; } catch (e) { tooDeep = e.name; }
let moderate = [1];
for (let i = 0; i < 2000; i++) moderate = [moderate, i];
const flatModerate = moderate.flat(Infinity);
const normal = [1, [2, [3, [4, 5]]], [[6]]];
return {
    cyclic, bounded, tooDeep,
    moderateLen: flatModerate.length, moderateHead: flatModerate.slice(0, 3), moderateLast: flatModerate[2000],
    one: normal.flat(), two: normal.flat(2), all: normal.flat(Infinity), none: normal.flat(0).length,
    holes: [1, , [2, , 3]].flat(),
};
"#;
    let out = CadVm::default().eval(script, &mut NoopHost).expect("flat script must not abort");
    assert_eq!(out.value["cyclic"], json!("RangeError"));
    assert_eq!(out.value["bounded"], json!(5));
    assert_eq!(out.value["tooDeep"], json!("RangeError"));
    assert_eq!(out.value["moderateLen"], json!(2001));
    assert_eq!(out.value["moderateHead"], json!([1, 0, 1]));
    assert_eq!(out.value["moderateLast"], json!(1999));
    assert_eq!(out.value["one"], json!([1, 2, [3, [4, 5]], [6]]));
    assert_eq!(out.value["two"], json!([1, 2, 3, [4, 5], 6]));
    assert_eq!(out.value["all"], json!([1, 2, 3, 4, 5, 6]));
    assert_eq!(out.value["none"], json!(3));
    assert_eq!(out.value["holes"], json!([1, 2, 3]));
}

#[test]
fn to_string_ends_cyclic_errors_and_deep_arrays_with_catchable_range_errors() {
    let script = r#"
const e = new Error("x");
e.name = e;
let selfNamed = "";
try { selfNamed = "" + e; } catch (err) { selfNamed = err.name; }
let viaToString = "";
try { viaToString = e.toString(); } catch (err) { viaToString = err.name; }
const m = new Error("y");
m.message = [m, 1];
let viaMessage = "";
try { viaMessage = String(m); } catch (err) { viaMessage = err.name; }
let a = [1];
for (let i = 0; i < 50000; i++) a = [a];
let deepJoin = "";
try { a.join(","); deepJoin = "returned"; } catch (err) { deepJoin = err.name; }
let deepConcat = "";
try { const text = "" + a; deepConcat = "returned"; } catch (err) { deepConcat = err.name; }
const c = [1, 2];
c.push(c);
let ok = [1];
for (let i = 0; i < 100; i++) ok = [ok, i];
const okJoin = ok.join(",");
const named = new TypeError("bad");
named.name = ["Custom", "Name"];
const twice = new Error("t");
return {
    selfNamed, viaToString, viaMessage, deepJoin, deepConcat,
    cyclicJoin: c.join("-"), cyclicString: String(c),
    okCount: okJoin.split(",").length, okHead: okJoin.slice(0, 5),
    named: String(named), plain: "" + new RangeError("r"), twice: [twice, twice].join(" | "),
};
"#;
    let out = CadVm::default().eval(script, &mut NoopHost).expect("toString script must not abort");
    assert_eq!(out.value["selfNamed"], json!("RangeError"));
    assert_eq!(out.value["viaToString"], json!("RangeError"));
    assert_eq!(out.value["viaMessage"], json!("RangeError"));
    assert_eq!(out.value["deepJoin"], json!("RangeError"));
    assert_eq!(out.value["deepConcat"], json!("RangeError"));
    assert_eq!(out.value["cyclicJoin"], json!("1-2-"));
    assert_eq!(out.value["cyclicString"], json!("1,2,"));
    assert_eq!(out.value["okCount"], json!(101));
    assert_eq!(out.value["okHead"], json!("1,0,1"));
    assert_eq!(out.value["named"], json!("Custom,Name: bad"));
    assert_eq!(out.value["plain"], json!("RangeError: r"));
    assert_eq!(out.value["twice"], json!("Error: t | Error: t"));
}

#[test]
fn console_dir_of_self_named_error_stays_bounded() {
    // console.dir previews an Error through its ToString; the preview already
    // tracks the error for cycles, so the error text gets its own bounded cycle
    // set instead of recursing through `name` without end.
    let script = r#"
const e = new Error("x");
e.name = e;
console.dir(e);
const f = new Error("inner");
f.message = [[f, 2], 1];
console.dir(f);
console.dir(new TypeError("plain"));
return "done";
"#;
    let out = CadVm::default().eval(script, &mut NoopHost).expect("console.dir must not abort");
    assert_eq!(out.value, json!("done"));
}

#[test]
fn deeply_nested_brackets_fail_as_syntax_errors_before_parsing() {
    let limit = crate::compiler::MAX_SOURCE_NESTING;
    let sources = [
        format!("return {}1{};", "(".repeat(2000), ")".repeat(2000)),
        format!("return {}1{};", "[".repeat(2000), "]".repeat(2000)),
        format!("{}{}return 1;", "{".repeat(2000), "}".repeat(2000)),
        format!("return {}0{};", "`${".repeat(1000), "}`".repeat(1000)),
    ];
    for source in &sources {
        let err = CadVm::default().eval(source, &mut NoopHost).expect_err("deep nesting must be refused");
        assert_eq!(err.code, "SYNTAX_ERROR", "{}", err.message);
        assert!(err.message.contains(&format!("deeper than {limit} levels")), "{}", err.message);
        assert_eq!(err.location.as_ref().map(|l| l.line), Some(1));
        let report = crate::preflight::preflight_source(source, "", &BTreeMap::new(), &[]).expect("preflight");
        assert_eq!(report.ast_nodes, 0);
    }
    // Nesting right at the limit still compiles and runs on a default 2 MiB
    // test thread, unoptimised compiler included, and one more level is refused.
    let at_limit = format!("return {}1{};", "(".repeat(limit), ")".repeat(limit));
    assert_eq!(CadVm::default().eval(&at_limit, &mut NoopHost).expect("parens at the limit").value, json!(1));
    let arrows = format!("const g = {}1{}; return 1;", "() => (".repeat(limit), ")".repeat(limit));
    assert_eq!(CadVm::default().eval(&arrows, &mut NoopHost).expect("arrows at the limit").value, json!(1));
    let functions = format!("{}{}return 1;", "function f() {".repeat(limit), "}".repeat(limit));
    assert_eq!(CadVm::default().eval(&functions, &mut NoopHost).expect("functions at the limit").value, json!(1));
    let past_limit = format!("return {}1{};", "(".repeat(limit + 1), ")".repeat(limit + 1));
    let err = CadVm::default().eval(&past_limit, &mut NoopHost).expect_err("one level past the limit");
    assert_eq!(err.code, "SYNTAX_ERROR", "{}", err.message);
    assert_eq!(err.location.as_ref().map(|l| (l.line, l.column)), Some((1, limit + 8)));
    // Ordinary nesting still compiles and runs.
    let parens = format!("return {}1{};", "(".repeat(64), ")".repeat(64));
    assert_eq!(CadVm::default().eval(&parens, &mut NoopHost).expect("64 parens").value, json!(1));
    let arrays = format!("return {}1{}.flat(Infinity)[0];", "[".repeat(64), "]".repeat(64));
    assert_eq!(CadVm::default().eval(&arrays, &mut NoopHost).expect("64 arrays").value, json!(1));
    let blocks = format!("let x = 0;{}x = 2;{}return x;", "{".repeat(64), "}".repeat(64));
    assert_eq!(CadVm::default().eval(&blocks, &mut NoopHost).expect("64 blocks").value, json!(2));
    // Brackets inside strings, template text, comments and regex literals do not nest.
    let decoys = format!(
        "const s = '{p}'; const d = \"{p}\"; const t = `{p}`; // {p}\n/* {p} */\nconst r = /{e}[(]/;\nreturn s.length + d.length + t.length + r.source.length;",
        p = "(".repeat(2000),
        e = "\\(".repeat(2000),
    );
    assert_eq!(CadVm::default().eval(&decoys, &mut NoopHost).expect("decoy brackets").value, json!(10003));
}

#[test]
fn nesting_scan_counts_code_brackets_only() {
    use crate::compiler::nesting_overflow;
    assert_eq!(nesting_overflow("((()))", 3), None);
    assert_eq!(nesting_overflow("(((())))", 3), Some(3));
    assert_eq!(nesting_overflow("f(a[{ b: [1] }])", 4), None);
    assert_eq!(nesting_overflow("f(a[{ b: [1] }])", 3), Some(9));
    // Template substitutions nest; template text does not.
    assert_eq!(nesting_overflow("`${`${`${x}`}`}`", 2), Some(6));
    assert_eq!(nesting_overflow("`((( ${ (x) } )))`", 2), None);
    assert_eq!(nesting_overflow("`${ {a: 1} }` + `${ {b: 2} }`", 2), None);
    // Regex literals against division.
    assert_eq!(nesting_overflow("x = /[(]((/; (y)", 1), None);
    assert_eq!(nesting_overflow("return /\\((/.test(s)", 1), None);
    assert_eq!(nesting_overflow("a / ((b)) / c", 1), Some(5));
    assert_eq!(nesting_overflow("i++ / ((b))", 1), Some(7));
    // Strings, escapes and comments.
    assert_eq!(nesting_overflow("'\\'(((' + \"\\\"(((\"", 0), None);
    assert_eq!(nesting_overflow("// (((\n/* ((( */ ()", 1), None);
    // Unbalanced closers never go below zero.
    assert_eq!(nesting_overflow(")))(((", 3), None);
    assert_eq!(nesting_overflow(")))((((", 3), Some(6));
    // Carbon audit repros: TS non-null assertion division, member access keyword division,
    // regex after `if (...)` / block `{ ... }`, and template `${` offset accuracy.
    let parens = "(".repeat(260) + &")".repeat(260);
    assert_eq!(nesting_overflow(&format!(r#"const a = w! / 2, label = "a/b {parens}";"#), 256), None);
    assert_eq!(nesting_overflow(&format!(r#"const a = box.in / 2, s = "x/y {parens}";"#), 256), None);
    assert_eq!(nesting_overflow(r#"if (ok) /\(/g.test(s);"#, 1), None);
    assert_eq!(nesting_overflow("if (ok) {\n  foo;\n}\n/\\(/.test(s);", 1), None);
    assert_eq!(nesting_overflow("`${`${`${x}`}`}`", 2), Some(6));
    // Backtick inside a regex after `if (...)` must not enter template-text mode and hide real nesting.
    let hidden_arrows = format!("if (false) /`/; const f = {}1{}; // `", "() => (".repeat(300), ")".repeat(300));
    assert!(nesting_overflow(&hidden_arrows, 256).is_some(), "hidden arrows must still be caught");
}

#[test]
fn zero_bracket_deep_syntax_and_shared_dag_to_string_fail_cleanly() {
    let deep_sources = [
        format!("const f = {}1;", "x => ".repeat(1500)),
        format!("return {}1;", "1 + ".repeat(5000)),
        format!("return {}x;", "!".repeat(5000)),
        format!("const f = {}1;", "() => ".repeat(1500)),
        format!("{}let y = 1;", "if (true) ".repeat(500)),
    ];
    for source in &deep_sources {
        let err = CadVm::default()
            .eval(source, &mut NoopHost)
            .expect_err("deep zero-bracket syntax must fail cleanly");
        assert_eq!(err.code, "SYNTAX_ERROR", "{}: {}", &source[..source.len().min(40)], err.message);
    }
    let big_array = format!("return [{}].length;", vec!["1"; 2000].join(","));
    assert_eq!(CadVm::default().eval(&big_array, &mut NoopHost).expect("big array").value, json!(2000));
    let asi_stmts = format!("let acc = 0\n{}return acc", "acc += 1\n".repeat(400));
    assert_eq!(CadVm::default().eval(&asi_stmts, &mut NoopHost).expect("asi stmts").value, json!(400));
    let block_arrows = (0..400)
        .map(|i| format!("const f{i} = () => {{ return 1 }}"))
        .collect::<Vec<_>>()
        .join("\n");
    let block_arrows_src = format!("{block_arrows}\nreturn f0() + f399()");
    assert_eq!(CadVm::default().eval(&block_arrows_src, &mut NoopHost).expect("block arrows").value, json!(2));
    let valid_ts_and_regex = format!(
        "const w: number | null = 10; const box = {{ in: 6 }}; const ok = true; const s = \"(\"; \
         const a = w! / 2, b = box.in / 2, label = \"a/b {p}\"; \
         const m = ok ? /\\(/.test(s) : false; \
         return [a, b, label.length, m];",
        p = "(".repeat(260),
    );
    let out = CadVm::default()
        .eval(&valid_ts_and_regex, &mut NoopHost)
        .expect("valid TS division and regex must not be rejected");
    assert_eq!(out.value, json!([5, 3, 264, true]));

    let dag_bomb = r#"
let x = ["a"];
for (let i = 0; i < 30; i++) x = [x, x];
let byString = "";
try { String(x); byString = "returned"; } catch (e) { byString = e.name; }
let byJoin = "";
try { x.join(","); byJoin = "returned"; } catch (e) { byJoin = e.name; }
// Carbon Round 2 repro A: shared DAG repeated across top-level array elements.
let x14 = ["a"];
for (let i = 0; i < 14; i++) x14 = [x14, x14];
let byFillJoin = "";
try { new Array(200000).fill(x14).join(","); byFillJoin = "returned"; } catch (e) { byFillJoin = e.name; }
let byFillStr = "";
try { new Array(200000).fill(x14).toString(); byFillStr = "returned"; } catch (e) { byFillStr = e.name; }
// Carbon Round 2 repro B: repeated 4 MiB string (kept below 64 MiB heap cap so .join runs)
// and oversized separator must both trip the limit before allocating the full joined result.
const big = "x".repeat(4000000);
let byBigJoin = "";
try { new Array(10).fill(big).join(","); byBigJoin = "returned"; } catch (e) { byBigJoin = e.name; }
let bySepJoin = "";
try { new Array(10).fill(null).join("x".repeat(500000)); bySepJoin = "returned"; } catch (e) { bySepJoin = e.name; }
const err = new Error("dag");
err.message = x;
console.dir(err);
return [byString, byJoin, byFillJoin, byFillStr, byBigJoin, bySepJoin];
"#;
    let dag = CadVm::default()
        .eval(dag_bomb, &mut NoopHost)
        .expect("shared DAG ToString must not hang or OOM");
    assert_eq!(dag.value, json!(["RangeError", "RangeError", "RangeError", "RangeError", "RangeError", "RangeError"]));
    let large_valid = r#"
const bigPairLen = ["x".repeat(2000000), "y".repeat(2000000)].join(",").length;
const nestedBigLen = [[["x".repeat(3500000)]]].toString().length;
return [bigPairLen, nestedBigLen];
"#;
    let valid_len = CadVm::default()
        .eval(large_valid, &mut NoopHost)
        .expect("valid strings up to 4 MiB must not be rejected or double-charged");
    assert_eq!(valid_len.value, json!([4000001, 3500000]));
}
