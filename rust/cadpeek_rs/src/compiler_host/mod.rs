//! In-process CAD JS/TS compiler host bridging `cad-vm` directly onto the pure-Rust
//! `cadpeek_rs` kernel (zero subprocesses, zero external Node.js, single writeback gate).

mod construction_ir;
mod count_options;
mod decompiler;
mod decompiler_ext;
mod doc_handle;
mod drawing_session;
mod edit_history;
mod geometry_audit;
mod geometry_ops;
mod help_catalog;
mod label_layout;
mod log_guard;
mod pdf_ai_handoff;
pub mod pdf_import;
mod render_call;
mod room_measure;
mod segment_relations;
mod sketch_dm;
mod sketch_solver;

use crate::command_dispatch::{canonical_query_group, QueryFlagSpec, DEFAULT_QUERY_LIMIT};
use crate::scene_ir::PageCursor;
use cad_vm::{CadVm, CadVmConfig, CadVmHost, HostReturn, VmError, VmPhaseTelemetry};
use construction_ir::{ConstructionIr, IrNodeSpec};
use count_options::{count_option, page_cursor};
use doc_handle::{parse_string_list, resolve_relative, OpenDocHandle, RegionOpts};
use geometry_audit::verify_protected_geometry;
use log_guard::{
    build_handle_trace, build_ir_handle_trace, build_module_trace, compress_console_logs,
    record_vm_phase_traces, CheckpointTracker,
};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

/// Authoritative embedded TypeScript API declaration (single source of truth for
/// `maiyulao-cad eval --dts` and `agent_task_eval.py --arm compiler`).
pub const COMPILER_DTS: &str = include_str!("../../../../scripts/eval/agent_ab/compiler.d.ts");

/// Embedded JS standard library preloaded on the same VM Heap as user scripts.
fn cad_stdlib() -> Result<&'static str, Value> {
    static SOURCE: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    const LENGTH: usize = include_bytes!("cad_stdlib.js").len();
    let packed = include_bytes!(concat!(env!("OUT_DIR"), "/cad_stdlib.zlib"));
    SOURCE.get_or_init(|| {
        let bytes = miniz_oxide::inflate::decompress_to_vec_zlib_with_limit(packed, LENGTH).ok()?;
        if bytes.len() != LENGTH {
            return None;
        }
        String::from_utf8(bytes).ok()
    }).as_deref().ok_or_else(|| json!({
        "ok": false, "error_code": "STDLIB_LOAD", "message": "Invalid embedded CAD standard library"
    }))
}

const CAD_PUBLIC_EXPORTS: &[&str] = &[
    "Drawing",
    "EditTransaction",
    "EditHistory",
    "EntityRef",
    "Path",
    "CoachError",
    "Sketch",
    "ConstructionIR",
    "snap",
    "open",
    "createHistory",
    "openHistory",
    "inspect",
    "query",
    "measure",
    "audit",
    "diff",
    "render",
    "create",
    "importPdf",
    "edit",
    "annotate",
    "assert",
    "assertProtected",
    "checkAll",
    "polarPoints",
    "axisGrid",
    "solveSketch",
    "loadIR",
    "offsetPolygon",
    "booleanPolygons",
    "layoutLabels",
    "place",
    "match",
    "exportXlsx",
    "dts",
    "help",
];

const NATIVE_METHODS: &[&str] = &[
    "open",
    "inspect",
    "query",
    "measure",
    "audit",
    "diff",
    "render",
    "compileDrawing",
    "importPdf",
    "drawingCreate",
    "drawingUsage",
    "checkSavePath",
    "commitEdit",
    "historyOp",
    "annotate",
    "assertProtected",
    "solveSketch",
    "irCreate",
    "irLoad",
    "offsetPolygon",
    "booleanPolygons",
    "cubicToBulges",
    "layoutLabels",
    "place",
    "match",
    "exportXlsx",
    "dts",
    "help",
    "sourceLine",
    "checkHatch",
    "readsOtherObjects",
    "checkLineweight",
];

/// Execution options for `maiyulao-cad eval` and MCP `cad_eval`.
#[derive(Debug, Clone)]
pub struct CompilerEvalOpts {
    pub workspace: Option<PathBuf>,
    pub max_instructions: usize,
    pub max_open_doc_bytes: u64,
    pub filename: String,
}

impl Default for CompilerEvalOpts {
    fn default() -> Self {
        Self {
            workspace: None,
            max_instructions: cad_vm::DEFAULT_MAX_INSTRUCTIONS,
            max_open_doc_bytes: DEFAULT_MAX_OPEN_DOC_BYTES,
            filename: "script.js".to_owned(),
        }
    }
}

/// Execute JavaScript/TypeScript source in-process against the CAD kernel.
/// Returns `Ok(json)` with `{ ok: true, result, logs, stats }` or `Err(json)` with
/// structured `{ ok: false, error_code, message, location, snippet, stack, hint }`.
pub fn eval_cad_script(source: &str, opts: &CompilerEvalOpts) -> Result<Value, Value> {
    crate::ensure_domain_hooks_registered();
    let known_globals = BTreeMap::from([(
        "cad".to_owned(),
        CAD_PUBLIC_EXPORTS.iter().map(|s| (*s).to_owned()).collect(),
    )]);
    let cfg = CadVmConfig {
        max_instructions: opts.max_instructions,
        filename: opts.filename.clone(),
        known_globals,
        ..CadVmConfig::default()
    };
    let vm = CadVm::new(cfg);
    let mut host = CadCompilerHost::new(opts.workspace.clone(), opts.max_open_doc_bytes);
    match vm.eval_with_module_bootstrap("cad", cad_stdlib()?, source, &mut host) {
        Ok(out) => {
            record_vm_phase_traces(Some(&out.telemetry), None);
            let compressed = compress_console_logs(&out.logs);
            let mut stats = Map::new();
            stats.insert("instructions_used".into(), json!(out.instructions_used));
            stats.insert("heap_bytes_peak".into(), json!(out.heap_bytes_peak));
            stats.insert("host_calls".into(), json!(host.total_host_calls()));
            stats.insert(
                "checkpoints".into(),
                json!(host.render_checkpoints_with_telemetry(Some(&out.telemetry), None)),
            );
            stats.insert("telemetry".into(), compact_telemetry_json(&out.telemetry));
            if compressed.raw_total > compressed.logs.len() || compressed.any_truncated {
                stats.insert("logs_total".into(), json!(compressed.raw_total));
                stats.insert("logs_omitted".into(), json!(compressed.omitted_entries));
            }
            Ok(json!({
                "ok": true,
                "result": out.value,
                "logs": compressed.logs,
                "stats": Value::Object(stats),
            }))
        }
        Err(err) => {
            record_vm_phase_traces(err.telemetry.as_ref(), Some(&err));
            Err(vm_error_to_json(&err, &host))
        }
    }
}

/// Stable error code of a failed [`eval_cad_script`] result. The CLI `eval`, PyO3 `cad_eval` and
/// MCP `cad_eval` close their traces with this code, so a script failure is recorded as a failed
/// span with the same code whether the transport returns it as data or as a tool error.
pub fn eval_error_code(err: &Value) -> &str {
    err.get("error_code")
        .and_then(Value::as_str)
        .filter(|code| !code.is_empty())
        .unwrap_or("EVAL_ERROR")
}

fn compact_telemetry_json(t: &VmPhaseTelemetry) -> Value {
    let mut m = Map::new();
    m.insert("preflight_us".into(), json!(t.preflight_us));
    m.insert("compile_us".into(), json!(t.compile_us));
    m.insert("exec_us".into(), json!(t.exec_us));
    m.insert("gc_runs".into(), json!(t.gc_runs));
    m.insert("compiled_functions".into(), json!(t.compiled_functions));
    m.insert(
        "compiled_instructions".into(),
        json!(t.compiled_instructions),
    );
    if !t.preflight_warnings.is_empty() {
        if let Ok(w) = serde_json::to_value(&t.preflight_warnings) {
            m.insert("preflight_warnings".into(), w);
        }
    }
    Value::Object(m)
}

fn vm_error_to_json(err: &VmError, host: &CadCompilerHost) -> Value {
    let hint = match err.code.as_str() {
        "PREFLIGHT_ERROR" => {
            "Static preflight caught an invalid API member or blocked host module before execution; inspect `diagnostics` and call `cad.help()` (or `cad.dts()` for full types) for valid `cad.*` exports."
        }
        "SOURCE_TOO_LARGE" => {
            "Script exceeds the 4 MiB source cap; split large generated drawings into modules or use ConstructionIR / batch files."
        }
        "SYNTAX_ERROR" => "Fix the JavaScript/TypeScript syntax error at the indicated line/column.",
        "INSTRUCTION_LIMIT" | "INSTRUCTION_BUDGET_EXCEEDED" | "INSTRUCTION_BUDGET_EXHAUSTED" => {
            "Script exceeded instruction budget; inspect `hot_lines` and filter entities in Rust via doc.entities({ type, layer }) instead of nested JS loops."
        }
        "HEAP_LIMIT" | "HEAP_LIMIT_EXCEEDED" => {
            "Script exceeded heap memory cap; aggregate or filter data before returning."
        }
        "OUTPUT_OVER_CAPACITY" => {
            "Script logged too much output via console.log; summarize or sample instead of logging every entity."
        }
        "COACH_PROTECTED_GEOMETRY_MODIFIED" => {
            "An edit modified entities on a protected layer or handle; restrict move/delete/set targets to unprotected handles."
        }
        "COACH_IR_PROTECTED_VIOLATION" => {
            "IR mutation touched a protected node (and was rolled back); avoid modifying protected upstream parameters or pass { allow_protected: true } if explicitly intended."
        }
        "COACH_IR_ASSERT_FAILED" => {
            "IR geometric/parametric assertion failed and the patch was rolled back; adjust parameters or constraints to satisfy the assertion."
        }
        _ => "Inspect the error message, stack trace, and call `cad.help()` (or `cad.help('<module|symbol>')` / `cad.dts()`) for API reference, then retry.",
    };
    let mut obj = Map::new();
    obj.insert("ok".into(), Value::Bool(false));
    obj.insert("error_code".into(), Value::String(err.code.clone()));
    obj.insert("name".into(), Value::String(err.name.clone()));
    obj.insert("message".into(), Value::String(err.message.clone()));
    if let Some(ref loc) = err.location {
        if let Ok(v) = serde_json::to_value(loc) {
            obj.insert("location".into(), v);
        }
    }
    if let Some(ref snip) = err.snippet {
        obj.insert("snippet".into(), Value::String(snip.clone()));
    }
    if !err.stack.is_empty() {
        if let Ok(v) = serde_json::to_value(&err.stack) {
            obj.insert("stack".into(), v);
        }
    }
    if let Some(detail) = err.raw.get("detail") {
        obj.insert("detail".into(), detail.clone());
    }
    if let Some(diags) = err.raw.get("diagnostics") {
        obj.insert("diagnostics".into(), diags.clone());
    }
    if !err.hot_lines.is_empty() {
        obj.insert("hot_lines".into(), Value::Array(err.hot_lines.clone()));
    }
    if let Some(ref tel) = err.telemetry {
        obj.insert("telemetry".into(), compact_telemetry_json(tel));
    }
    let checkpoints = host.render_checkpoints_with_telemetry(err.telemetry.as_ref(), Some(err));
    if !checkpoints.is_empty() {
        obj.insert("checkpoints".into(), json!(checkpoints));
        obj.insert("host_calls".into(), json!(host.total_host_calls()));
    }
    if !err.logs.is_empty() {
        let compressed = compress_console_logs(&err.logs);
        obj.insert("logs".into(), json!(compressed.logs));
    }
    obj.insert("hint".into(), Value::String(hint.to_owned()));
    Value::Object(obj)
}

const MAX_OPEN_DOCS: usize = 16;
pub const DEFAULT_MAX_OPEN_DOC_BYTES: u64 = cad_runtime::runtime_config::DEFAULT_MAX_OPEN_DOC_BYTES;
pub const HARD_MAX_OPEN_DOC_BYTES: u64 = 1024 * 1024 * 1024;
const MAX_OPEN_IRS: usize = 32;
const MAX_TOTAL_IR_ENTITIES: usize = crate::drawing::MAX_DRAWING_ENTITIES;

struct CadCompilerHost {
    workspace: Option<PathBuf>,
    max_open_doc_bytes: u64,
    next_id: u64,
    next_ir_id: u64,
    docs: HashMap<String, OpenDocHandle>,
    doc_bytes: HashMap<String, u64>,
    open_doc_bytes: u64,
    irs: HashMap<String, ConstructionIr>,
    ir_entity_counts: HashMap<String, usize>,
    total_ir_entities: usize,
    sessions: HashMap<String, drawing_session::DrawingSessionHandle>,
    next_session_id: u64,
    checkpoints: CheckpointTracker,
    /// Needed for diagnostics even when trace recording is disabled.
    user_line: Option<usize>,
}

impl CadCompilerHost {
    fn new(workspace: Option<PathBuf>, max_open_doc_bytes: u64) -> Self {
        let clamped_budget = if max_open_doc_bytes == 0 {
            DEFAULT_MAX_OPEN_DOC_BYTES
        } else {
            max_open_doc_bytes.min(HARD_MAX_OPEN_DOC_BYTES)
        };
        Self {
            workspace,
            max_open_doc_bytes: clamped_budget,
            next_id: 1,
            next_ir_id: 0,
            docs: HashMap::new(),
            doc_bytes: HashMap::new(),
            open_doc_bytes: 0,
            irs: HashMap::new(),
            ir_entity_counts: HashMap::new(),
            total_ir_entities: 0,
            sessions: HashMap::new(),
            next_session_id: 1,
            checkpoints: CheckpointTracker::new(),
            user_line: None,
        }
    }

    fn ir_cached_entity_count(ir: &ConstructionIr) -> usize {
        ir.cached_entities.values().map(Vec::len).sum()
    }

    fn release_doc(&mut self, handle_id: &str) -> bool {
        let removed = self.docs.remove(handle_id).is_some();
        if let Some(bytes) = self.doc_bytes.remove(handle_id) {
            self.open_doc_bytes = self.open_doc_bytes.saturating_sub(bytes);
        }
        removed
    }

    fn release_ir(&mut self, handle_id: &str) -> bool {
        let removed = self.irs.remove(handle_id).is_some();
        if let Some(count) = self.ir_entity_counts.remove(handle_id) {
            self.total_ir_entities = self.total_ir_entities.saturating_sub(count);
        }
        removed
    }

    fn update_ir_entity_accounting(&mut self, handle_id: &str) -> Result<(), String> {
        let new_count = self
            .irs
            .get(handle_id)
            .map(Self::ir_cached_entity_count)
            .unwrap_or(0);
        let old_count = self.ir_entity_counts.get(handle_id).copied().unwrap_or(0);
        let projected = self.total_ir_entities.saturating_sub(old_count).saturating_add(new_count);
        if projected > MAX_TOTAL_IR_ENTITIES {
            return Err(json!({
                "code": "HEAP_LIMIT_EXCEEDED",
                "name": "RangeError",
                "message": format!(
                    "total cached ConstructionIR entities ({projected}) exceeds budget ({MAX_TOTAL_IR_ENTITIES}); call ir.dispose() or reduce pattern count"
                )
            })
            .to_string());
        }
        self.total_ir_entities = projected;
        self.ir_entity_counts.insert(handle_id.to_owned(), new_count);
        Ok(())
    }

    fn total_host_calls(&self) -> usize {
        self.checkpoints.total_calls()
    }

    fn render_checkpoints_with_telemetry(
        &self,
        telemetry: Option<&VmPhaseTelemetry>,
        err: Option<&VmError>,
    ) -> Vec<String> {
        self.checkpoints.render_with_vm_telemetry(telemetry, err)
    }

    fn resolve_path(&self, raw: &str) -> Result<PathBuf, String> {
        resolve_relative(self.workspace.as_deref(), raw)
    }

    /// Trace a drawing save like `compileDrawing`, with its output path as the argument.
    fn record_save_step(
        &mut self,
        args: &[Value],
        json_out: Option<&Value>,
        err_str: Option<&str>,
    ) {
        let synthetic_args = vec![json!({}), args.first().cloned().unwrap_or(Value::Null)];
        self.checkpoints.record_step(build_module_trace(
            "compileDrawing",
            &synthetic_args,
            json_out,
            None,
            err_str,
        ));
    }

    fn resolve_str(&self, raw: &str) -> Result<String, String> {
        self.resolve_path(raw)
            .map(|p| p.to_string_lossy().into_owned())
    }

    fn handle_open_module(&mut self, args: &[Value]) -> Result<HostReturn, String> {
        if self.docs.len() >= MAX_OPEN_DOCS {
            return Err(json!({
                "code": "HEAP_LIMIT_EXCEEDED",
                "name": "RangeError",
                "message": format!("too many open DrawingDoc handles (max {MAX_OPEN_DOCS}); call doc.close() when done")
            })
            .to_string());
        }
        let raw = args
            .first()
            .and_then(Value::as_str)
            .ok_or_else(|| "InvalidArgs: cad.open(path, opts?) requires a path string".to_owned())?;
        let opts = args.get(1).and_then(Value::as_object);
        let layout = opts
            .and_then(|o| o.get("layout"))
            .and_then(Value::as_str)
            .unwrap_or("auto")
            .to_owned();
        let auto_rotate = opts
            .and_then(|o| o.get("auto_rotate"))
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let include_hidden = opts
            .and_then(|o| o.get("include_hidden").or_else(|| o.get("include_hidden_layers")))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let requested_budget = match opts.and_then(|o| o.get("max_file_bytes")) {
            None | Some(Value::Null) => None,
            Some(v) => {
                let raw_n = v.as_u64().ok_or_else(|| {
                    "InvalidArgs: max_file_bytes must be a positive integer".to_owned()
                })?;
                if raw_n == 0 || raw_n > HARD_MAX_OPEN_DOC_BYTES {
                    return Err(format!(
                        "InvalidArgs: max_file_bytes must be in 1..={HARD_MAX_OPEN_DOC_BYTES}"
                    ));
                }
                Some(raw_n)
            }
        };
        let effective_limit = requested_budget
            .map(|b| self.max_open_doc_bytes.max(b))
            .unwrap_or(self.max_open_doc_bytes);
        let path = self.resolve_path(raw)?;
        let file_bytes = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        if self.open_doc_bytes.saturating_add(file_bytes) > effective_limit {
            return Err(json!({
                "code": "HEAP_LIMIT_EXCEEDED",
                "name": "RangeError",
                "message": format!(
                    "open DrawingDoc byte budget exceeded ({} + {file_bytes} > {effective_limit} bytes; cap {HARD_MAX_OPEN_DOC_BYTES}); pass --max-open-bytes or cad.open(..., {{ max_file_bytes }}) or call doc.close()",
                    self.open_doc_bytes
                )
            })
            .to_string());
        }
        let handle = OpenDocHandle::open(path, layout, auto_rotate, include_hidden)?;
        let id = format!("doc-{}", self.next_id);
        self.next_id += 1;
        let mut props = Map::new();
        props.insert("path".into(), Value::String(handle.path_str.clone()));
        props.insert("layout".into(), Value::String(handle.layout.clone()));
        self.open_doc_bytes = self.open_doc_bytes.saturating_add(file_bytes);
        self.doc_bytes.insert(id.clone(), file_bytes);
        self.docs.insert(id.clone(), handle);
        Ok(HostReturn::Handle {
            handle_type: "DrawingDoc".to_owned(),
            handle_id: id,
            properties: props,
        })
    }

    fn handle_import_pdf(&mut self, args: &[Value]) -> Result<HostReturn, String> {
        let pdf_raw = req_arg_str(args, 0, "importPdf(pdfPath, outPath, opts?)")?;
        let out_raw = req_arg_str(args, 1, "importPdf(pdfPath, outPath, opts?)")?;
        let pdf_path = self.resolve_path(pdf_raw)?;
        let out_path = self.resolve_path(out_raw)?;
        let i_opts = args.get(2).and_then(Value::as_object);
        pdf_import::import_pdf_in_process(&pdf_path, &out_path, i_opts).map(HostReturn::Json)
    }

    fn dispatch_module_call(
        &mut self,
        method: &str,
        args: &[Value],
    ) -> Result<HostReturn, String> {
        match method {
            "open" => self.handle_open_module(args),
            "inspect" => {
                let raw = req_arg_str(args, 0, "inspect(path, opts?)")?;
                let p = self.resolve_str(raw)?;
                call_inspect_in_process(&p, args.get(1).and_then(Value::as_object))
                    .map(HostReturn::Json)
            }
            "query" => {
                let raw = req_arg_str(args, 0, "query(path, opts?)")?;
                let p = self.resolve_str(raw)?;
                in_file_layout(&p, args.get(1).and_then(Value::as_object), call_query_in_process)
                    .map(HostReturn::Json)
            }
            "measure" => {
                let raw = req_arg_str(args, 0, "measure(path, opts?)")?;
                let p = self.resolve_str(raw)?;
                // One request snapshot (as CLI, `cad.query`, `DrawingDoc.measure`): rows, loops or
                // stats and their native block fields share one file version and PDF page(s).
                let ws = self.workspace.as_deref();
                in_file_layout(&p, args.get(1).and_then(Value::as_object), |p, o| {
                    call_measure_in_process(p, o, ws)
                })
                .map(HostReturn::Json)
            }
            "audit" => {
                let raw = req_arg_str(args, 0, "audit(path, opts?)")?;
                let p = self.resolve_str(raw)?;
                in_file_layout(&p, args.get(1).and_then(Value::as_object), call_audit_in_process)
                    .map(HostReturn::Json)
            }
            "diff" => {
                let raw_a = req_arg_str(args, 0, "diff(a, b, opts?)")?;
                let raw_b = req_arg_str(args, 1, "diff(a, b, opts?)")?;
                let pa = self.resolve_str(raw_a)?;
                let pb = self.resolve_str(raw_b)?;
                call_diff_in_process(&pa, &pb, args.get(2).and_then(Value::as_object))
                    .map(HostReturn::Json)
            }
            "render" => {
                let raw_in = req_arg_str(args, 0, "render(path, out, opts?)")?;
                let raw_out = req_arg_str(args, 1, "render(path, out, opts?)")?;
                let pi = self.resolve_str(raw_in)?;
                let po = self.resolve_str(raw_out)?;
                render_call::render_file(&pi, &po, args.get(2).and_then(Value::as_object))
                    .map(HostReturn::Json)
            }
            "compileDrawing" => self.handle_compile_drawing(args).map_err(String::from),
            "importPdf" => self.handle_import_pdf(args),
            "commitEdit" => {
                let src_raw = req_arg_str(args, 0, "edit(path, tx, out)")?;
                let tx_val = args
                    .get(1)
                    .ok_or_else(|| "InvalidArgs: edit(path, tx, out) requires a transaction object".to_owned())?;
                let out_raw = req_arg_str(args, 2, "edit(path, tx, out)")?;
                let protect = args.get(3).and_then(Value::as_object);
                let src_path = self.resolve_str(src_raw)?;
                let out_path = self.resolve_str(out_raw)?;
                // Two handles of one path can hold different versions of the file.
                let snapshot = tx_val.get("snapshot_version").and_then(Value::as_str);
                let preloaded = self
                    .docs
                    .values()
                    .find(|d| d.path_str == src_path && snapshot.is_some_and(|s| s == d.snapshot))
                    .map(|d| (std::sync::Arc::clone(&d.cached), d.version));
                let res =
                    commit_edit_in_process(&src_path, tx_val, &out_path, protect, preloaded)?;
                Ok(HostReturn::Json(res))
            }
            "annotate" => {
                let src_raw = req_arg_str(args, 0, "annotate(path, out, notes, opts?)")?;
                let out_raw = req_arg_str(args, 1, "annotate(path, out, notes, opts?)")?;
                let notes_val = args
                    .get(2)
                    .ok_or_else(|| "InvalidArgs: annotate(path, out, notes, opts?) requires notes array".to_owned())?;
                let src_path = self.resolve_str(src_raw)?;
                let out_path = self.resolve_str(out_raw)?;
                call_note_in_process(
                    &src_path,
                    &out_path,
                    notes_val,
                    args.get(3).and_then(Value::as_object),
                )
                .map(HostReturn::Json)
            }
            "assertProtected" => {
                let before_raw = req_arg_str(args, 0, "assertProtected(before, after, opts)")?;
                let after_raw = req_arg_str(args, 1, "assertProtected(before, after, opts)")?;
                let opts = args.get(2).and_then(Value::as_object);
                let layers = parse_string_list(opts.and_then(|o| o.get("layers")));
                let handles = parse_string_list(opts.and_then(|o| o.get("handles")));
                let tol = opts
                    .and_then(|o| o.get("tol"))
                    .and_then(Value::as_f64)
                    .unwrap_or(1e-4);
                let before = self.resolve_str(before_raw)?;
                let after = self.resolve_str(after_raw)?;
                verify_protected_geometry(&before, &after, &layers, &handles, tol)
                    .map(HostReturn::Json)
            }
            "drawingCreate" => self.handle_drawing_create(args),
            "drawingUsage" => {
                Ok(HostReturn::Json(drawing_session::Usage::of(self.sessions.values()).to_json()))
            }
            // The same check as `beginSave` on a session, for a drawing that has no session yet.
            "checkSavePath" => {
                let raw = args
                    .first()
                    .and_then(Value::as_str)
                    .ok_or("InvalidArgs: save(out, opts?) requires output path")?;
                crate::drawing::new_target(&self.resolve_str(raw)?)?;
                Ok(HostReturn::Json(json!({ "ok": true })))
            }
            "historyOp" => self
                .handle_history_op(args)
                .map_err(edit_history::HistoryOpError::into_host_json),
            "solveSketch" => {
                let spec = args
                    .first()
                    .ok_or_else(|| "InvalidArgs: solveSketch(spec) requires a spec object".to_owned())?;
                sketch_solver::solve_sketch_json(spec).map(HostReturn::Json)
            }
            "irCreate" => self.handle_ir_create(args),
            "irLoad" => self.handle_ir_load(args),
            "exportXlsx" => self.handle_export_xlsx(args).map_err(String::from),
            "dts" => Ok(HostReturn::Json(Value::String(COMPILER_DTS.to_owned()))),
            "help" => {
                let topic = args.first().and_then(Value::as_str);
                Ok(HostReturn::Json(Value::String(help_catalog::render_help(
                    topic,
                    COMPILER_DTS,
                ))))
            }
            "sourceLine" => Ok(HostReturn::Json(json!(self.user_line))),
            "checkHatch" | "checkLineweight" | "readsOtherObjects" => {
                Self::check_drawing_argument(method, args).map_err(String::from)
            }
            _ => match dispatch_geometry_kernel(method, args) {
                Some(result) => result.map(HostReturn::Json).map_err(String::from),
                None => Err(format!(
                    "ReferenceError: unknown native method '{method}' (call cad.help() or cad.dts() for the API declaration)"
                )),
            },
        }
    }

    fn check_drawing_argument(method: &str, args: &[Value]) -> Result<HostReturn, crate::CadError> {
        let raw = args.first().ok_or_else(|| crate::CadError::invalid_args("missing drawing argument"))?;
        if method == "readsOtherObjects" {
            return Ok(HostReturn::Json(Value::Bool(
                crate::drawing::session::reads_other_objects_raw(raw),
            )));
        }
        if method == "checkHatch" {
            crate::drawing::check_hatch_boundary(raw)?;
        } else {
            crate::drawing::check_lineweight(raw, args.get(1) == Some(&Value::Bool(true)))?;
        }
        Ok(HostReturn::Json(Value::Null))
    }

    fn handle_compile_drawing(&self, args: &[Value]) -> Result<HostReturn, crate::CadError> {
        let spec = args.first().ok_or_else(|| {
            crate::CadError::invalid_args("create(spec, out) requires a spec object")
        })?;
        let out_raw = req_arg_str(args, 1, "create(spec, out)").map_err(crate::CadError::from)?;
        let out_path = self.resolve_str(out_raw).map_err(crate::CadError::from)?;
        let ver_override = args
            .get(2)
            .and_then(Value::as_object)
            .and_then(|o| o.get("version").or_else(|| o.get("dwg_version")))
            .and_then(Value::as_str);
        crate::drawing::create_with_version_typed(spec, &out_path, ver_override)
            .map(HostReturn::Json)
    }

    fn handle_export_xlsx(&self, args: &[Value]) -> Result<HostReturn, crate::CadError> {
        let out_raw =
            req_arg_str(args, 0, "exportXlsx(outPath, spec)").map_err(crate::CadError::from)?;
        let out_path = PathBuf::from(self.resolve_str(out_raw).map_err(crate::CadError::from)?);
        let spec = args.get(1).ok_or_else(|| {
            crate::CadError::invalid_args(
                "exportXlsx(outPath, spec) requires a workbook spec object",
            )
        })?;
        crate::xlsx_export::export_xlsx_spec(&out_path, spec, |raw| {
            self.resolve_path(raw).map_err(crate::CadError::from)
        })
        .map(HostReturn::Json)
    }

    fn handle_history_op(
        &mut self,
        args: &[Value],
    ) -> Result<HostReturn, edit_history::HistoryOpError> {
        let action = req_arg_str(args, 0, "historyOp(action, targetPath, opts?)")
            .map_err(crate::CadError::from)?;
        let target_raw = req_arg_str(args, 1, "historyOp(action, targetPath, opts?)")
            .map_err(crate::CadError::from)?;
        let target_path = self.resolve_path(target_raw).map_err(crate::CadError::from)?;
        let opts = args.get(2).and_then(Value::as_object);
        let journal_dir = match opts
            .and_then(|o| o.get("journalDir").or_else(|| o.get("journal_dir")))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(raw_dir) => self.resolve_path(raw_dir).map_err(crate::CadError::from)?,
            None => PathBuf::from(format!("{}.cad-history", target_path.to_string_lossy())),
        };
        let stage_path = match opts.and_then(|o| o.get("stageFile")).and_then(Value::as_str) {
            Some(sf) => {
                if sf.contains('/') || sf.contains('\\') || sf.contains("..") || sf.is_empty() {
                    return Err(crate::CadError::invalid_args("invalid stageFile name").into());
                }
                Some(journal_dir.join(sf))
            }
            None => None,
        };
        edit_history::dispatch_history_op(edit_history::HistoryCall {
            action,
            target_path: &target_path,
            journal_dir: &journal_dir,
            stage_path: stage_path.as_deref(),
            opts,
        })
        .map(HostReturn::Json)
    }

    fn handle_drawing_create(&mut self, args: &[Value]) -> Result<HostReturn, String> {
        if let Some(message) = drawing_session::Usage::of(self.sessions.values()).limit_message() {
            return Err(json!({
                "code": "HEAP_LIMIT_EXCEEDED",
                "name": "RangeError",
                "message": message,
            })
            .to_string());
        }
        let handle = drawing_session::DrawingSessionHandle::create(args)?;
        let id = format!("draw-{}", self.next_session_id);
        self.next_session_id += 1;
        self.sessions.insert(id.clone(), handle);
        Ok(HostReturn::Handle {
            handle_type: "DrawingSession".to_owned(),
            handle_id: id,
            properties: Map::new(),
        })
    }

    fn register_ir_handle(&mut self, ir: ConstructionIr) -> Result<HostReturn, String> {
        if self.irs.len() >= MAX_OPEN_IRS {
            return Err(json!({
                "code": "HEAP_LIMIT_EXCEEDED",
                "name": "RangeError",
                "message": format!("too many open ConstructionIR handles (max {MAX_OPEN_IRS}); call ir.dispose() when done")
            })
            .to_string());
        }
        let ent_count = Self::ir_cached_entity_count(&ir);
        let projected = self.total_ir_entities.saturating_add(ent_count);
        if projected > MAX_TOTAL_IR_ENTITIES {
            return Err(json!({
                "code": "HEAP_LIMIT_EXCEEDED",
                "name": "RangeError",
                "message": format!(
                    "total cached ConstructionIR entities ({projected}) exceeds budget ({MAX_TOTAL_IR_ENTITIES}); call ir.dispose() when done"
                )
            })
            .to_string());
        }
        let id = format!("ir_{}", self.next_ir_id);
        self.next_ir_id += 1;
        let mut props = Map::new();
        props.insert("units".into(), Value::String(ir.units.clone()));
        self.total_ir_entities = projected;
        self.ir_entity_counts.insert(id.clone(), ent_count);
        self.irs.insert(id.clone(), ir);
        Ok(HostReturn::Handle {
            handle_type: "ConstructionIR".to_owned(),
            handle_id: id,
            properties: props,
        })
    }

    fn handle_ir_create(&mut self, args: &[Value]) -> Result<HostReturn, String> {
        let units = args
            .first()
            .and_then(Value::as_object)
            .and_then(|o| o.get("units"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("mm");
        self.register_ir_handle(ConstructionIr::new(units))
    }

    fn handle_ir_load(&mut self, args: &[Value]) -> Result<HostReturn, String> {
        let raw = args
            .first()
            .ok_or_else(|| "InvalidArgs: loadIR(json) requires an IR JSON object".to_owned())?;
        let parsed_owned;
        let target = if let Some(s) = raw.as_str() {
            parsed_owned = serde_json::from_str::<Value>(s)
                .map_err(|e| format_coach_ir_error(format!("COACH_IR_INVALID_JSON: {e}")))?;
            &parsed_owned
        } else {
            raw
        };
        let ir = ConstructionIr::from_json(target).map_err(format_coach_ir_error)?;
        self.register_ir_handle(ir)
    }

    fn dispatch_ir_handle_call(
        &mut self,
        handle_id: &str,
        method: &str,
        args: &[Value],
    ) -> Result<Value, String> {
        if method == "dispose" || method == "close" {
            let removed = self.release_ir(handle_id);
            return Ok(json!({ "ok": true, "disposed": removed }));
        }
        if method == "compileTo" {
            let out_raw = req_arg_str(args, 0, "ir.compileTo(outputPath)")?;
            let out_path = self.resolve_str(out_raw)?;
            let ir = self.irs.get_mut(handle_id).ok_or_else(|| {
                format!("ReferenceError: ConstructionIR handle '{handle_id}' not found")
            })?;
            if ir.cached_entities.is_empty() && !ir.nodes.is_empty() {
                ir.evaluate_all().map_err(format_coach_ir_error)?;
            }
            ir.refresh().map_err(format_coach_ir_error)?;
            let spec = ir.flatten_draw_spec_checked().map_err(format_coach_ir_error)?;
            self.update_ir_entity_accounting(handle_id)?;
            return crate::drawing::create(&spec, &out_path);
        }

        let res = {
            let ir = self.irs.get_mut(handle_id).ok_or_else(|| {
                format!("ReferenceError: ConstructionIR handle '{handle_id}' not found")
            })?;
            dispatch_ir_mutation(ir, method, args)
        }?;
        if matches!(
            method,
            "addNode" | "removeNode" | "evaluate" | "patchParams" | "patchNode"
                | "inspect" | "toJSON" | "flatten"
        ) {
            self.update_ir_entity_accounting(handle_id)?;
        }
        Ok(res)
    }
}

/// The stateless geometry kernels of the `cad` module: each one reads only its
/// arguments, never host state, and reports a typed [`crate::CadError`].
/// `None` for any other method.
fn dispatch_geometry_kernel(
    method: &str,
    args: &[Value],
) -> Option<Result<Value, crate::CadError>> {
    let result = match method {
        "offsetPolygon" => geometry_ops::eval_offset_polygon(args),
        "booleanPolygons" => geometry_ops::eval_boolean_polygons(args),
        "cubicToBulges" => geometry_ops::eval_cubic_to_bulges(args),
        "layoutLabels" => label_layout::eval_layout_labels(args),
        "place" => geometry_ops::eval_place(args),
        "match" => geometry_ops::eval_match(args),
        _ => return None,
    };
    Some(result)
}

fn dispatch_ir_mutation(
    ir: &mut ConstructionIr,
    method: &str,
    args: &[Value],
) -> Result<Value, String> {
    if matches!(method, "inspect" | "toJSON" | "flatten") {
        ir.refresh().map_err(format_coach_ir_error)?;
    }
    match method {
        "param" => {
            let name = req_arg_str(args, 0, "ir.param(name, value)")?;
            let val = args
                .get(1)
                .and_then(Value::as_f64)
                .filter(|v| v.is_finite())
                .ok_or_else(|| {
                    format!("InvalidArgs: ir.param('{name}', value) requires a finite number")
                })?;
            ir.set_params(BTreeMap::from([(name.to_owned(), val)]));
            Ok(json!({ "ok": true, "name": name, "value": val }))
        }
        "setParams" => {
            let updates = parse_f64_param_map(args.first(), "ir.setParams(obj)")?;
            let count = updates.len();
            ir.set_params(updates);
            Ok(json!({ "ok": true, "count": count }))
        }
        "addNode" => {
            let raw = args
                .first()
                .ok_or_else(|| "InvalidArgs: ir.addNode(nodeSpec) requires a node spec".to_owned())?;
            let node = parse_ir_node_spec(None, raw)?;
            let report = ir.add_node(node).map_err(format_coach_ir_error)?;
            serde_json::to_value(report).map_err(|e| e.to_string())
        }
        "removeNode" => {
            let id = req_arg_str(args, 0, "ir.removeNode(id, opts?)")?;
            let allow_protected = parse_allow_protected(args.get(1));
            let report = ir
                .remove_node(id, allow_protected)
                .map_err(format_coach_ir_error)?;
            serde_json::to_value(report).map_err(|e| e.to_string())
        }
        "evaluate" => {
            let report = ir.evaluate_all().map_err(format_coach_ir_error)?;
            serde_json::to_value(report).map_err(|e| e.to_string())
        }
        "patchParams" => {
            let updates = parse_f64_param_map(args.first(), "ir.patchParams(updates, opts?)")?;
            let allow_protected = parse_allow_protected(args.get(1));
            let report = ir
                .patch_params(&updates, allow_protected)
                .map_err(format_coach_ir_error)?;
            serde_json::to_value(report).map_err(|e| e.to_string())
        }
        "patchNode" => {
            let id = req_arg_str(args, 0, "ir.patchNode(id, nodeSpec, opts?)")?;
            let raw = args.get(1).ok_or_else(|| {
                "InvalidArgs: ir.patchNode(id, nodeSpec, opts?) requires nodeSpec".to_owned()
            })?;
            let node = parse_ir_node_spec(Some(id), raw)?;
            let allow_protected = parse_allow_protected(args.get(2));
            let report = ir
                .patch_node(id, node, allow_protected)
                .map_err(format_coach_ir_error)?;
            serde_json::to_value(report).map_err(|e| e.to_string())
        }
        "inspect" => Ok(ir.inspect_json()),
        "toJSON" => Ok(ir.to_json()),
        "flatten" => Ok(ir.flatten_draw_spec()),
        _ => Err(format!(
            "TypeError: ConstructionIR has no method '{method}'. Available: param, setParams, addNode, removeNode, evaluate, patchParams, patchNode, inspect, toJSON, flatten, compileTo"
        )),
    }
}

impl CadVmHost for CadCompilerHost {
    fn modules(&self) -> BTreeMap<String, Vec<String>> {
        let mut map = BTreeMap::new();
        map.insert(
            "__cad_native".to_owned(),
            NATIVE_METHODS.iter().map(|s| (*s).to_owned()).collect(),
        );
        map.insert(
            "cad".to_owned(),
            CAD_PUBLIC_EXPORTS.iter().map(|s| (*s).to_owned()).collect(),
        );
        map
    }

    fn at_user_line(&mut self, line: Option<usize>) {
        self.user_line = line;
    }

    fn call_module(
        &mut self,
        module: &str,
        method: &str,
        args: Vec<Value>,
    ) -> Result<HostReturn, String> {
        if module != "__cad_native" {
            return Err(format!("ReferenceError: unsupported native module '{module}'"));
        }
        let res = self.dispatch_module_call(method, &args);
        if method == "checkSavePath" {
            // A good path is no step of its own. A wrong one is traced like the save it stopped.
            if let Err(e) = &res {
                self.record_save_step(&args, None, Some(e.as_str()));
            }
            return res;
        }
        let (json_out, open_summary, err_str) = match &res {
            Ok(HostReturn::Json(v)) => (Some(v), None, None),
            Ok(HostReturn::Handle { handle_id, .. }) => (
                None,
                self.docs.get(handle_id).map(OpenDocHandle::open_trace_summary),
                None,
            ),
            Err(e) => (None, None, Some(e.as_str())),
        };
        if !matches!(
            method,
            "drawingCreate" | "drawingUsage" | "sourceLine" | "checkHatch" | "checkLineweight" | "readsOtherObjects"
        ) {
            let step = build_module_trace(method, &args, json_out, open_summary, err_str);
            self.checkpoints.record_step(step);
        }
        res
    }

    fn call_handle(
        &mut self,
        handle_type: &str,
        handle_id: &str,
        method: &str,
        args: Vec<Value>,
    ) -> Result<HostReturn, String> {
        if handle_type == "DrawingSession" {
            let ws = self.workspace.as_deref();
            let res = if let Some(sess) = self.sessions.get_mut(handle_id) {
                let out = sess
                    .call_method(method, &args, |raw| resolve_relative(ws, raw))
                    .map(HostReturn::Json);
                if !sess.is_open() {
                    self.sessions.remove(handle_id);
                }
                out
            } else {
                Err(format!(
                    "ReferenceError: DrawingSession handle '{handle_id}' not found"
                ))
            };
            if method == "save" || (method == "beginSave" && res.is_err()) {
                let json_out = match &res {
                    Ok(HostReturn::Json(v)) => Some(v),
                    _ => None,
                };
                self.record_save_step(&args, json_out, res.as_ref().err().map(String::as_str));
            }
            return res;
        }
        if handle_type == "ConstructionIR" {
            let res = self
                .dispatch_ir_handle_call(handle_id, method, &args)
                .map(HostReturn::Json);
            let (json_out, err_str) = match &res {
                Ok(HostReturn::Json(v)) => (Some(v), None),
                Ok(HostReturn::Handle { .. }) => (None, None),
                Err(e) => (None, Some(e.as_str())),
            };
            let step = build_ir_handle_trace(method, &args, json_out, err_str);
            self.checkpoints.record_step(step);
            return res;
        }
        let doc_path = self.docs.get(handle_id).map(|d| d.path_str.clone());
        let res = if handle_type != "DrawingDoc" {
            Err(format!("TypeError: unknown handle type '{handle_type}'"))
        } else if method == "close" || method == "dispose" {
            let removed = self.release_doc(handle_id);
            Ok(HostReturn::Json(json!({ "ok": true, "closed": removed })))
        } else if let Some(doc) = self.docs.get(handle_id) {
            let ws = self.workspace.as_deref();
            doc.call_method(method, &args, ws).map(HostReturn::Json)
        } else {
            Err(format!(
                "ReferenceError: DrawingDoc handle '{handle_id}' not found"
            ))
        };
        let (json_out, err_str) = match &res {
            Ok(HostReturn::Json(v)) => (Some(v), None),
            Ok(HostReturn::Handle { .. }) => (None, None),
            Err(e) => (None, Some(e.as_str())),
        };
        let step = build_handle_trace(doc_path.as_deref(), method, &args, json_out, err_str);
        self.checkpoints.record_step(step);
        res
    }
}

fn format_coach_ir_error(err: String) -> String {
    if let Some((code, msg)) = err.split_once(": ") {
        if code.starts_with("COACH_") {
            return json!({
                "code": code,
                "name": "CoachError",
                "message": msg,
            })
            .to_string();
        }
    }
    err
}

fn parse_allow_protected(val: Option<&Value>) -> bool {
    val.and_then(Value::as_object)
        .and_then(|o| {
            o.get("allow_protected")
                .or_else(|| o.get("allowProtected"))
        })
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

fn parse_f64_param_map(val: Option<&Value>, sig: &str) -> Result<BTreeMap<String, f64>, String> {
    let obj = val
        .and_then(Value::as_object)
        .ok_or_else(|| format!("InvalidArgs: {sig} requires a JSON object of finite numbers"))?;
    let mut out = BTreeMap::new();
    for (k, v) in obj {
        let num = v.as_f64().filter(|n| n.is_finite()).ok_or_else(|| {
            format!("InvalidArgs: {sig} parameter '{k}' must be a finite number")
        })?;
        out.insert(k.clone(), num);
    }
    Ok(out)
}

fn parse_ir_node_spec(id_fallback: Option<&str>, raw: &Value) -> Result<IrNodeSpec, String> {
    let mut cloned = raw.clone();
    if let Some(obj) = cloned.as_object_mut() {
        if let Some(id) = id_fallback {
            let needs_id = obj
                .get("id")
                .and_then(Value::as_str)
                .is_none_or(|s| s.trim().is_empty());
            if needs_id {
                obj.insert("id".into(), Value::String(id.to_owned()));
            }
        }
        if !obj.contains_key("depends_on") {
            if let Some(deps) = obj.remove("dependsOn") {
                obj.insert("depends_on".into(), deps);
            }
        }
    }
    serde_json::from_value(cloned)
        .map_err(|e| format_coach_ir_error(format!("COACH_IR_INVALID_NODE: {e}")))
}

fn req_arg_str<'a>(args: &'a [Value], idx: usize, sig: &str) -> Result<&'a str, String> {
    args.get(idx)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| format!("InvalidArgs: {sig} requires non-empty string at argument {idx}"))
}

fn commit_edit_in_process(
    src_path: &str,
    tx_val: &Value,
    out_path: &str,
    protect: Option<&Map<String, Value>>,
    preloaded: Option<(std::sync::Arc<crate::doc_loader::CachedCadDoc>, crate::cache_version::FileVersion)>,
) -> Result<Value, String> {
    let protect_spec = crate::drawing::edit_lossy::ProtectSpec {
        layers: protect
            .map(|p| parse_string_list(p.get("layers")))
            .unwrap_or_default(),
        handles: protect
            .map(|p| parse_string_list(p.get("handles")))
            .unwrap_or_default(),
    };
    crate::drawing::edit_lossy::edit_extended_with_cached(
        src_path,
        tx_val,
        out_path,
        &protect_spec,
        preloaded,
    )
    .map_err(|err| {
        let msg = err.to_string();
        if msg.contains("COACH_PROTECTED_GEOMETRY_MODIFIED") {
            json!({
                "code": "COACH_PROTECTED_GEOMETRY_MODIFIED",
                "name": "CoachError",
                "message": msg,
            })
            .to_string()
        } else {
            msg
        }
    })
}

pub(super) fn call_inspect_in_process(
    path: &str,
    opts: Option<&Map<String, Value>>,
) -> Result<Value, String> {
    // Checked before the path picks a branch, as the JS wrapper does: a bad count is
    // an error even where this kind of path does not use it.
    let max_files = count_option(opts, "max_files")?;
    let max_kb = count_option(opts, "max_kb")?;
    let p = Path::new(path);
    let non_jpeg_output = if crate::project_audit::is_dst_path(p) {
        "a .dst sheet set inspect"
    } else if p.is_dir() {
        "a directory inspect"
    } else {
        "inspect without preview"
    };
    crate::command_dispatch::refuse_unused_max_kb(max_kb.is_some(), Some(non_jpeg_output))
        .map_err(String::from)?;
    if crate::project_audit::is_dst_path(p) {
        return crate::project_audit::inspect_dst_path(p).map_err(|e| e.message().to_owned());
    }
    if p.is_dir() {
        let recursive = opts
            .and_then(|o| o.get("recursive"))
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let found = crate::batch_frames::discover_project_files(
            path,
            recursive,
            crate::project_audit::MAX_PROJECT_DIR_DEPTH,
        )?;
        let total_found = found.total_found;
        let mut files = found.files;
        if let Some(limit) = max_files {
            files.truncate(limit);
        }
        let file_rows: Vec<Value> = files
            .iter()
            .map(|(rel, full)| {
                json!({
                    "relative_path": rel,
                    "path": full.to_string_lossy(),
                })
            })
            .collect();
        let dst_rows: Vec<Value> = found
            .dst_files
            .iter()
            .map(|(rel, full)| {
                json!({
                    "relative_path": rel,
                    "path": full.to_string_lossy(),
                })
            })
            .collect();
        return Ok(json!({
            "ok": true,
            "mode": "directory",
            "directory": path,
            "total_found": total_found,
            "files_count": file_rows.len(),
            "files": file_rows,
            "dst_files": dst_rows,
            "depth_limited": found.depth_limited,
        }));
    }
    let layout = opts
        .and_then(|o| o.get("layout"))
        .and_then(Value::as_str)
        .unwrap_or("auto");
    let auto_rotate = !opts
        .and_then(|o| o.get("no_rotate"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let include_occluded = opts
        .and_then(|o| o.get("include_occluded"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let include_entities = opts
        .and_then(|o| o.get("full"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let fields = opts.and_then(|o| o.get("fields")).and_then(Value::as_str);
    let cached = crate::doc_loader::load_cad_doc_for_layout_cached(path, layout)?;
    let (out, _frames) = crate::inspect_for_output(
        path,
        &cached,
        layout,
        auto_rotate,
        include_occluded,
        fields,
        include_entities,
    )?;
    serde_json::to_value(out).map_err(|e| e.to_string())
}

/// `cad.query` / `cad.measure` / `cad.audit(path, opts)`: the `norm` projection, the rows and
/// what is added to them all come from one version of the file, read with the PDF page scope
/// of the requested layout. `cad.open(...)` handles get the same scope from `dispatch_in_view`.
fn in_file_layout<T>(
    path: &str,
    opts: Option<&Map<String, Value>>,
    call: impl FnOnce(&str, Option<&Map<String, Value>>) -> T,
) -> T {
    let layout = opts.and_then(|o| o.get("layout")).and_then(Value::as_str).unwrap_or("auto");
    crate::with_request_layout_snapshot(path, layout, || call(path, opts))
}

pub(super) fn call_query_in_process(
    path: &str,
    opts: Option<&Map<String, Value>>,
) -> Result<Value, String> {
    let layout = opts
        .and_then(|o| o.get("layout"))
        .and_then(Value::as_str)
        .unwrap_or("auto");
    let auto_rotate = !opts
        .and_then(|o| o.get("no_rotate"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let layers = parse_string_list(opts.and_then(|o| o.get("layer").or_else(|| o.get("layers"))));
    let etypes = parse_string_list(opts.and_then(|o| o.get("type").or_else(|| o.get("types"))));
    let block = opts
        .and_then(|o| o.get("block").or_else(|| o.get("block_name")))
        .and_then(Value::as_str);
    let region = RegionOpts::parse(opts)?;
    let text = opts.and_then(|o| o.get("text")).and_then(Value::as_str);
    let regex = opts
        .and_then(|o| o.get("regex"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let include_points = opts
        .and_then(|o| o.get("include_points"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let include_occluded = opts
        .and_then(|o| o.get("include_occluded"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let include_hidden = opts
        .and_then(|o| o.get("include_hidden").or_else(|| o.get("include_hidden_layers")))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let include_properties = opts
        .and_then(|o| o.get("include_properties"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let instances = opts
        .and_then(|o| o.get("instances"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let count_only = opts
        .and_then(|o| o.get("count_only"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let raw_group = opts.and_then(|o| o.get("group_by")).and_then(Value::as_str);
    let cursor = page_cursor(opts, DEFAULT_QUERY_LIMIT)?;
    let PageCursor { offset, limit } = cursor;
    let expected_snapshot = opts
        .and_then(|o| o.get("snapshot_version"))
        .and_then(Value::as_str);
    if let Some(args) = opts.filter(|o| o.get("source").is_some_and(|v| !v.is_null())) {
        use crate::scene_ir::source::{from_options, Action};
        crate::verify_request_snapshot_version(Path::new(path), expected_snapshot)?;
        return from_options(path, args, Action::Query { offset, limit }).map_err(String::from);
    }
    let group_hint = raw_group.and_then(canonical_query_group);
    let instances = crate::scene_ir::instance_mode(&etypes, instances, group_hint)?;
    let group_by = QueryFlagSpec {
        has_source: false,
        has_text: text.is_some(),
        has_like_bbox: false,
        has_instances: instances,
        include_points,
        include_blocks: false,
        include_properties,
        all_layouts: layout.eq_ignore_ascii_case("all"),
        has_block: block.is_some(),
        count_only,
        group_by: raw_group,
        offset,
        is_dir: Path::new(path).is_dir(),
        has_spatial_filter: region.is_some(),
        has_layer_filter: !layers.is_empty(),
        has_type_filter: !etypes.is_empty(),
    }
    .validate()?;
    // Reject incompatible query scopes before opening the path as a drawing.
    crate::verify_request_snapshot_version(Path::new(path), expected_snapshot)?;
    // Pages over every layout resolve the region per layout, like `query --layout all --norm`.
    let paged_all_layouts = layout.eq_ignore_ascii_case("all") && !count_only && group_by.is_none();
    let bbox = if paged_all_layouts {
        None
    } else {
        region.resolve(path, layout, auto_rotate)?
    };
    let filter = crate::scene_ir::SceneQueryFilter {
        bbox,
        layers: &layers,
        etypes: if instances { &[] } else { &etypes },
        block_name: block,
        text_filter: text.map(|p| (p, regex)),
        include_occluded,
        include_hidden_layers: include_hidden,
    };
    if count_only || group_by.is_some() {
        let out = crate::scene_ir::QueryPage::counts_typed(
            path,
            layout,
            &crate::scene_ir::QueryCountsOpts {
                auto_rotate,
                filter,
                instances,
                group_by,
            },
        )
        .map_err(|e| e.to_string())?;
        return serde_json::to_value(out).map_err(|e| e.to_string());
    }
    if paged_all_layouts {
        let opts = crate::scene_ir::QueryExecOpts {
            auto_rotate,
            filter,
            cursor,
            include_points,
            include_raw_text: false,
            instances,
        };
        let (_, mut page) = crate::command_dispatch::query::query_all_layouts(path, &opts, |lay| {
            region.resolve(path, lay, auto_rotate)
        })?;
        if instances {
            with_listed_dynamic_blocks(path, &mut page)?;
        }
        return Ok(page);
    }
    let page = crate::scene_ir::QueryPage::load_with_opts(
        path, layout, auto_rotate, &filter, cursor, instances,
    )?
    .with_properties(path, layout, include_properties)?;
    if instances {
        let mut out = serde_json::to_value(page.instances()?)
            .map_err(|e| crate::CadError::runtime(format!("Serializing instance query: {e}")))?;
        with_listed_dynamic_blocks(path, &mut out)?;
        Ok(out)
    } else {
        let out = page.entities(include_points, include_occluded)?;
        serde_json::to_value(out).map_err(|e| e.to_string())
    }
}

/// Add the CLI's `dynamic_blocks` to a `cad.query` instance page (single layout or
/// `layout: "all"`): the dynamic INSERTs its rows list, exactly as `query --instances` reports
/// them, and nothing when no listed row is dynamic.
fn with_listed_dynamic_blocks(path: &str, page: &mut Value) -> Result<(), crate::CadError> {
    let Some(blocks) = crate::command_dispatch::query::page_dynamic_blocks(path, page) else {
        return Ok(());
    };
    let blocks = serde_json::to_value(blocks)
        .map_err(|e| crate::CadError::runtime(format!("Serializing dynamic_blocks: {e}")))?;
    if let Some(map) = page.as_object_mut() {
        map.insert("dynamic_blocks".to_owned(), blocks);
    }
    Ok(())
}

/// With a `workspace`, a `context` file path and the `.maiyulao-context.toml` discovery are
/// both confined to it before any rule pack is read.
fn resolve_measure_priors_opt(
    path: &str,
    opts: Option<&Map<String, Value>>,
    workspace: Option<&Path>,
) -> Result<(Option<String>, Option<f64>, bool), crate::CadError> {
    let context_arg = match opts {
        Some(o) => crate::rule_pack_ctx::extract_mcp_context_arg(&Value::Object(o.clone()))?,
        None => None,
    };
    let (_source_file, pack) = crate::rule_pack_ctx::resolve_rule_pack_readonly_bounded(
        Path::new(path),
        context_arg.as_deref(),
        workspace,
    )?;
    let explicit_unit = opts.and_then(|o| o.get("unit")).and_then(Value::as_str);
    let (eff_unit, eff_scale, unit_from_context) =
        crate::rule_pack_ctx::resolve_measure_priors(explicit_unit, explicit_scale(opts), &pack);
    Ok((eff_unit.map(str::to_string), eff_scale, unit_from_context))
}

/// The scale the caller gave, before the saved context fills one in.
fn explicit_scale(opts: Option<&Map<String, Value>>) -> Option<f64> {
    opts.and_then(|o| o.get("scale")).and_then(Value::as_f64)
}

fn scale_prior(
    opts: Option<&Map<String, Value>>,
    effective: Option<f64>,
) -> crate::command_dispatch::unit_prior::ScalePrior {
    crate::command_dispatch::unit_prior::ScalePrior::new(explicit_scale(opts), effective)
}

fn measure_all_layouts_in_process(
    path: &str,
    opts: Option<&Map<String, Value>>,
    layers: &[String],
    region: RegionOpts,
    PageCursor { offset, limit }: PageCursor,
    priors: (Option<&str>, Option<f64>, bool),
) -> Result<Value, crate::CadError> {
    let auto_rotate = !opts
        .and_then(|o| o.get("no_rotate"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let loops_mode = opts
        .and_then(|o| o.get("loops"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let instances = opts
        .and_then(|o| o.get("instances"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    // Each layout projects `norm` onto its own extent, like `measure --layout all --norm`.
    let bounds = |lay: &str| region.resolve(path, lay, auto_rotate);
    let layout_names =
        crate::list_target_layouts_for_all_file(path).map_err(crate::CadError::from)?;
    // Resolve each layout's region once so the rows, the aggregate and `PlacementScope` share
    // the exact same `(layout, bbox)` pairs (including `norm` regions), as CLI `write_all`.
    let regions: Vec<(&str, Option<[f64; 4]>)> = layout_names
        .iter()
        .map(|name| Ok((name.as_str(), bounds(name)?)))
        .collect::<Result<_, crate::CadError>>()?;
    if instances && !loops_mode {
        let block = opts
            .and_then(|o| o.get("block").or_else(|| o.get("block_filter")))
            .and_then(Value::as_str);
        let by_layout: std::collections::HashMap<_, _> = regions.iter().copied().collect();
        let page = crate::scene_ir::query_layouts_paged(
            path,
            &layout_names,
            auto_rotate,
            layers,
            &[],
            block,
            None,
            true,
            false,
            false,
            offset,
            limit,
            |lay| {
                by_layout
                    .get(lay)
                    .copied()
                    .ok_or_else(|| format!("missing layout bounds: {lay}"))
            },
        )
        .map_err(crate::CadError::from)?;
        // Same placements as the rows of every layout, exactly as the CLI and MCP
        // `measure --layout all --instances`.
        let native = crate::command_dispatch::PlacementScope {
            layouts: &regions,
            auto_rotate,
            layers,
            instances: true,
            block,
        }
        .native_for(path)?;
        let body = crate::response_envelope::TypedAgentEnvelope::append_only(&page, &native);
        return serde_json::to_value(body).map_err(|e| {
            crate::CadError::runtime(format!("Failed serializing measure instances: {e}"))
        });
    }
    let layer_csv = (!layers.is_empty()).then(|| layers.join(","));
    let include_vertices = !opts
        .and_then(|o| o.get("no_vertices"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let min_area = opts
        .and_then(|o| o.get("min_area"))
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    let include_nonplot = opts
        .and_then(|o| o.get("include_nonplot_layers"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let include_occluded = opts
        .and_then(|o| o.get("include_occluded"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let gap_tol = opts.and_then(|o| o.get("gap_tol")).and_then(Value::as_f64);
    let mut agg = crate::command_dispatch::MultiLayoutMeasureAggregator::new(loops_mode);
    let req = crate::command_dispatch::LayoutMeasureRequest {
        file: path,
        auto_rotate,
        layers,
        layer_csv: layer_csv.as_deref(),
        min_area,
        include_vertices,
        limit,
        unit: priors.0,
        scale: priors.1,
        include_nonplot_layers: include_nonplot,
        gap_tol,
        include_occluded,
        unit_from_context: priors.2,
        scale_from_context: scale_prior(opts, priors.1).from_context,
        skip_closed_loops: false,
    };
    let mut layouts_data = Vec::with_capacity(regions.len());
    for &(lay, bbox) in &regions {
        let bb_tuple = bbox.map(|[a, b, c, d]| (a, b, c, d));
        let res = agg.measure_layout(&req, lay, bb_tuple)?;
        layouts_data.push(
            serde_json::to_value(res).map_err(|e| crate::CadError::runtime(e.to_string()))?,
        );
    }
    // Same summary provenance as the CLI: only claim the saved unit if every layout used it.
    let from_context = priors.2 && agg.layouts_used_context;
    // Same native block fields as CLI `measure --layout all` (stats or loops): the placements
    // `by_block` counts in every layout's region, one physical placement counted once.
    let native = crate::command_dispatch::PlacementScope {
        layouts: &regions,
        auto_rotate,
        layers,
        instances: false,
        block: None,
    }
    .native_for(path)?;
    serde_json::to_value(agg.into_body(layouts_data).with_measure_finalize(from_context, Some(native)))
        .map_err(|e| crate::CadError::runtime(e.to_string()))
}

/// Callers open the request snapshot (`cad.measure` through `in_file_layout`, `DrawingDoc.measure`),
/// so every document read below, including the native block fields of
/// [`crate::command_dispatch::PlacementScope`], is pinned to the same file version.
/// `workspace` is the host's `--workspace`, which also bounds the rule pack `measure` reads.
pub(super) fn call_measure_in_process(
    path: &str,
    opts: Option<&Map<String, Value>>,
    workspace: Option<&Path>,
) -> Result<Value, String> {
    let cursor = page_cursor(opts, DEFAULT_QUERY_LIMIT)?;
    if let Some(args) = opts {
        match args.get("rooms") {
            Some(Value::Bool(true)) => {
                return room_measure::measure(path, args, cursor.limit, workspace)
                    .map_err(String::from)
            }
            None | Some(Value::Null | Value::Bool(false)) => {}
            _ => return Err("InvalidArgs: rooms must be a boolean".to_owned()),
        }
    }
    if let Some(args) = opts.filter(|o| o.get("source").is_some_and(|v| !v.is_null())) {
        use crate::scene_ir::source::{from_options, Action};
        return from_options(path, args, Action::Measure).map_err(String::from);
    }
    // A boolean option the caller set to `true`; absent, null or non-boolean reads as false.
    let flag = |key: &str| opts.and_then(|o| o.get(key)).and_then(Value::as_bool) == Some(true);
    let layout = opts
        .and_then(|o| o.get("layout"))
        .and_then(Value::as_str)
        .unwrap_or("auto");
    let auto_rotate = !flag("no_rotate");
    let loops_mode = flag("loops");
    let region = RegionOpts::parse(opts)?;
    let layers = parse_string_list(opts.and_then(|o| o.get("layer").or_else(|| o.get("layers"))));
    let (eff_unit, eff_scale, unit_from_context) =
        resolve_measure_priors_opt(path, opts, workspace).map_err(|e| e.to_string())?;
    if layout.eq_ignore_ascii_case("all") {
        return measure_all_layouts_in_process(
            path,
            opts,
            &layers,
            region,
            cursor,
            (eff_unit.as_deref(), eff_scale, unit_from_context),
        )
        .map_err(|e| e.to_string());
    }
    let bbox = region.resolve_for_measure(path, layout, auto_rotate)?;
    let gap_tol = opts.and_then(|o| o.get("gap_tol")).and_then(Value::as_f64);
    let include_nonplot = flag("include_nonplot_layers");
    let include_occluded = flag("include_occluded");
    if !loops_mode && flag("instances") {
        // Resolve auto as a measurement before loading the page. A query on "auto"
        // may select a paper layout even when measure defaults to Model.
        let read_page = || -> Result<_, crate::CadError> {
            let (active, reason) = crate::command_dispatch::resolve_measure_norm_layout(path, layout)?;
            let block = opts
                .and_then(|o| o.get("block").or_else(|| o.get("block_filter")))
                .and_then(Value::as_str);
            let filter = crate::scene_ir::SceneQueryFilter {
                bbox,
                layers: &layers,
                block_name: block,
                ..Default::default()
            };
            let page = crate::scene_ir::QueryPage::load_with_opts(
                path, &active, auto_rotate, &filter, cursor, true,
            )?;
            let result = page.instances()?;
            // Same placements as the rows, exactly as the CLI and MCP `measure --instances`.
            let native = crate::command_dispatch::PlacementScope {
                layouts: &[(result.active_layout.as_str(), bbox)],
                auto_rotate,
                layers: &layers,
                instances: true,
                block,
            }
            .native_for(path)?;
            let body = crate::response_envelope::BlockInstancesPageBody::from_instances_result(
                &result, None, None,
            ).with_measure_meta(reason.as_deref(), unit_from_context, Some(&native));
            let response = crate::response_envelope::ResponseEnvelope::with_snapshot(
                crate::request_doc_id_or_derive(path),
                result.snapshot_version.clone(),
                body,
                Default::default(),
            );
            serde_json::to_value(response)
                .map_err(|e| crate::CadError::runtime(format!("Failed serializing measure instances: {e}")))
        };
        // Callers (`in_file_layout`, `dispatch_in_view`) already hold the request scope the
        // region above was projected in; a nested scope here would read another file version.
        return read_page().map_err(String::from);
    }
    let decision = crate::command_dispatch::unit_prior::UnitScope {
        file: path,
        layout,
        auto_rotate,
        bounds: bbox,
        include_occluded,
    }.decide(eff_unit.as_deref(), unit_from_context, scale_prior(opts, eff_scale), false).map_err(String::from)?;
    if loops_mode {
        let min_area = opts
            .and_then(|o| o.get("min_area"))
            .and_then(Value::as_f64)
            .unwrap_or(0.0);
        let include_vertices = !flag("no_vertices");
        let mut out = crate::scene_ir::extract_closed_loops_rs_with_all_opts(
            path,
            layout,
            auto_rotate,
            &layers,
            bbox,
            min_area,
            include_vertices,
            cursor.limit,
            decision.unit,
            decision.scale,
            include_nonplot,
            gap_tol,
            include_occluded,
        )?;
        decision.report(&mut out.degraded, &mut out.degraded_reasons);
        crate::command_dispatch::apply_measure_context_verified_to_loops(&mut out, unit_from_context);
        let active = out.active_layout.clone();
        let out =
            crate::command_dispatch::with_measure_blocks(path, (active.as_str(), bbox), auto_rotate, &layers, out)?;
        return serde_json::to_value(out).map_err(|e| e.to_string());
    }
    let layer_csv = (!layers.is_empty()).then(|| layers.join(","));
    let mut out = crate::stats_impl_with_all_opts(
        path,
        layout,
        auto_rotate,
        layer_csv.as_deref(),
        bbox.map(|[a, b, c, d]| (a, b, c, d)),
        decision.unit,
        decision.scale,
        include_nonplot,
        gap_tol,
        include_occluded,
    )?;
    decision.report(&mut out.degraded, &mut out.degraded_reasons);
    crate::command_dispatch::apply_measure_context_verified_to_stats(&mut out, unit_from_context);
    let active = out.active_layout.clone();
    let out =
        crate::command_dispatch::with_measure_blocks(path, (active.as_str(), bbox), auto_rotate, &layers, out)?;
    serde_json::to_value(out).map_err(|e| e.to_string())
}

pub(super) fn call_audit_in_process(
    path: &str,
    opts: Option<&Map<String, Value>>,
) -> Result<Value, String> {
    let max_files = count_option(opts, "max_files")?;
    let spec = match opts.and_then(|o| o.get("spec")) {
        None | Some(Value::Null) => false,
        Some(Value::Bool(flag)) => *flag,
        Some(_) => {
            return Err(crate::CadError::invalid_args("audit: spec must be a boolean").into())
        }
    };
    let p = Path::new(path);
    if p.is_dir() || crate::project_audit::is_dst_path(p) {
        if spec {
            let err = crate::CadError::invalid_args("audit: spec requires a single drawing");
            return Err(err.into());
        }
        let has_bbox = opts.and_then(|o| o.get("bbox")).is_some_and(|v| !v.is_null());
        let has_norm = opts.and_then(|o| o.get("norm")).is_some_and(|v| !v.is_null());
        crate::project_audit::validate_project_audit_region(has_bbox, has_norm)
            .map_err(|e| e.to_string())?;
        let audit_opts = crate::project_audit::ProjectAuditOptions {
            recursive: opts
                .and_then(|o| o.get("recursive"))
                .and_then(Value::as_bool)
                .unwrap_or(true),
            max_files,
        };
        return crate::project_audit::audit_project_graph_path(p, &audit_opts)
            .map_err(|e| e.message().to_owned());
    }
    let layout = opts
        .and_then(|o| o.get("layout"))
        .and_then(Value::as_str)
        .unwrap_or("auto");
    let auto_rotate = !opts
        .and_then(|o| o.get("no_rotate"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let bbox = RegionOpts::parse(opts)?.resolve_for_measure(path, layout, auto_rotate)?;
    let layers = parse_string_list(opts.and_then(|o| o.get("layer").or_else(|| o.get("layers"))));
    let gap_tol = opts.and_then(|o| o.get("gap_tol")).and_then(Value::as_f64);
    let (audit, health) = crate::health_annotate::audit_with_health(
        path,
        layout,
        auto_rotate,
        bbox,
        &layers,
        gap_tol,
    )?;
    let body = json!({
        "ok": true,
        "audit": audit,
        "health": health,
    });
    if !spec {
        return Ok(body);
    }
    // Keep the typed error's own prefix so the host bridge classifies it the same way the CLI does.
    let checked = crate::command_dispatch::with_drawing_spec(body, p, spec)?;
    serde_json::to_value(checked)
        .map_err(|e| crate::CadError::runtime(format!("serializing audit: {e}")).into())
}

pub(super) fn call_diff_in_process(
    path_a: &str,
    path_b: &str,
    opts: Option<&Map<String, Value>>,
) -> Result<Value, String> {
    let layout = opts
        .and_then(|o| o.get("layout"))
        .and_then(Value::as_str)
        .unwrap_or("auto");
    let auto_rotate = !opts
        .and_then(|o| o.get("no_rotate"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let tol = opts.and_then(|o| o.get("tol")).and_then(Value::as_f64);
    let auto_align = opts
        .and_then(|o| o.get("auto_align"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let out = crate::topology::diff_impl_opts_with_theme(
        path_a,
        path_b,
        layout,
        auto_rotate,
        tol,
        None,
        None,
        auto_align,
        "color",
    )?;
    serde_json::to_value(out).map_err(|e| e.to_string())
}

pub(super) fn call_note_in_process(
    path: &str,
    out_path: &str,
    notes_val: &Value,
    opts: Option<&Map<String, Value>>,
) -> Result<Value, String> {
    let notes: Vec<crate::health_annotate::ReviewAnnotation> =
        serde_json::from_value(notes_val.clone())
            .map_err(|e| format!("InvalidArgs: notes array: {e}"))?;
    let layout = opts
        .and_then(|o| o.get("layout"))
        .and_then(Value::as_str)
        .unwrap_or("auto");
    let auto_rotate = !opts
        .and_then(|o| o.get("no_rotate"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let layer_name = opts.and_then(|o| o.get("layer")).and_then(Value::as_str);
    let include_audit = opts
        .and_then(|o| o.get("include_audit_anomalies"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let allow_lossy_dwg = opts
        .and_then(|o| o.get("allow_lossy_dwg"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let strict_lossless = opts
        .and_then(|o| o.get("strict_lossless"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let out = crate::health_annotate::annotate_review_dxf_with_strict_opts(
        path,
        out_path,
        &notes,
        include_audit,
        layer_name,
        layout,
        auto_rotate,
        allow_lossy_dwg,
        strict_lossless,
    )?;
    serde_json::to_value(out).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    #[test]
    fn eval_error_code_names_script_failures_for_every_transport() {
        let opts = CompilerEvalOpts::default();
        let syntax = eval_cad_script("return (", &opts).expect_err("syntax error must fail");
        assert_eq!(eval_error_code(&syntax), "SYNTAX_ERROR");
        let thrown = eval_cad_script("throw new Error(\"boom\");", &opts).expect_err("throw must fail");
        assert_eq!(eval_error_code(&thrown), "RUNTIME_ERROR");
        assert!(eval_cad_script("return 1;", &opts).is_ok());
        // A failure without a usable code still closes as failed, never as success.
        assert_eq!(eval_error_code(&json!({"ok": false})), "EVAL_ERROR");
        assert_eq!(eval_error_code(&json!({"ok": false, "error_code": ""})), "EVAL_ERROR");
        assert_eq!(eval_error_code(&json!({"ok": false, "error_code": 7})), "EVAL_ERROR");
    }

    #[test]
    fn exports_stay_in_sync_with_dts_and_stdlib_ast() {
        let module = cad_stdlib().expect("embedded module");
        assert_eq!(module, include_str!("cad_stdlib.js"));
        assert!(module.contains(&format!(
            "const maxMatchCells = {};",
            cad_kernel::matching::MAX_MATCH_CELLS
        )));
        assert!(module.contains(&format!(
            "const maxPlaceVertices = {};",
            crate::scene_ir::placement::MAX_VERTICES
        )));
        assert!(module.contains(&format!(
            "const maxPlaceHoles = {};",
            crate::scene_ir::placement::MAX_HOLES
        )));
        assert!(module.contains(&format!(
            "const maxPlaceCandidates = {};",
            crate::scene_ir::placement::MAX_CANDIDATES
        )));
        let report = cad_vm::preflight::inspect_module_contract(
            module,
            COMPILER_DTS,
            "cad",
            "__native",
        )
        .expect("SWC AST inspection of cad_stdlib.js and compiler.d.ts should succeed");

        let expected_exports: BTreeSet<String> =
            CAD_PUBLIC_EXPORTS.iter().map(|s| (*s).to_owned()).collect();
        let expected_native: BTreeSet<String> =
            NATIVE_METHODS.iter().map(|s| (*s).to_owned()).collect();

        assert_eq!(
            report.returned_object_keys, expected_exports,
            "CAD_PUBLIC_EXPORTS drifted from cad_stdlib.js returned object literal keys"
        );
        for name in &expected_exports {
            assert!(
                report.dts_declared_names.contains(name),
                "CAD_PUBLIC_EXPORTS entry '{name}' missing from parsed `declare namespace cad` in compiler.d.ts"
            );
        }
        assert_eq!(
            report.native_member_calls, expected_native,
            "NATIVE_METHODS drifted from AST-observed `__native.*` calls in cad_stdlib.js"
        );

        // Enforce two-way class/interface method parity & required-arity compatibility.
        for class_name in [
            "Drawing",
            "EditTransaction",
            "DrawingDoc",
            "EntityRef",
            "Path",
            "Sketch",
            "ConstructionIR",
        ] {
            let js_methods = report
                .js_class_methods
                .get(class_name)
                .unwrap_or_else(|| panic!("JS class '{class_name}' missing from cad_stdlib.js"));
            let dts_methods = report
                .dts_class_methods
                .get(class_name)
                .unwrap_or_else(|| panic!("TS declaration '{class_name}' missing from compiler.d.ts"));
            let js_names: BTreeSet<&String> = js_methods.keys().collect();
            let dts_names: BTreeSet<&String> = dts_methods.keys().collect();
            assert_eq!(
                js_names, dts_names,
                "class '{class_name}' public methods drifted between cad_stdlib.js and compiler.d.ts"
            );
            for (method, &dts_min_req) in dts_methods {
                let js_arity = js_methods[method];
                assert!(
                    dts_min_req <= js_arity,
                    "{class_name}.{method}: .d.ts requires {dts_min_req} args but cad_stdlib.js declares {js_arity}"
                );
            }
        }
    }

    #[test]
    fn dm_decomposition_detects_local_overconstraint_when_total_m_le_n() {
        // p0 fixed (2 eqs, 2 vars), p1 pinned (2 eqs, 2 vars) + distance(p0,p1) (1 eq)
        // plus free point p2 (0 eqs, 2 vars): total rows=5 <= vars=6, yet {p0,p1} is overconstrained.
        let spec = json!({
            "points": [
                { "id": "p0", "x": 0.0, "y": 0.0, "fixed": true },
                { "id": "p1", "x": 10.0, "y": 0.0, "fixed": true },
                { "id": "p2", "x": 30.0, "y": 20.0 }
            ],
            "constraints": [
                { "kind": "distance", "p0": "p0", "p1": "p1", "value": 10.0, "label": "redundant_len" }
            ]
        });
        let res = sketch_solver::solve_sketch_json(&spec).expect("solve should succeed");
        assert_eq!(res["ok"], json!(true));
        assert_eq!(res["dof"]["redundant_possible"], json!(true));
        assert_eq!(res["dof"]["status"], json!("mixed_over_and_under"));
        assert_eq!(res["dof"]["dm"]["rows"], json!(5));
        assert_eq!(res["dof"]["dm"]["vars"], json!(6));
        assert_eq!(res["dof"]["dm"]["overconstrained_rows"], json!(5));
        assert_eq!(res["dof"]["dm"]["overconstrained_vars"], json!(4));
        assert_eq!(res["dof"]["dm"]["underconstrained_vars"], json!(2));
        let under_names: Vec<&str> = res["dof"]["dm"]["underconstrained_var_names"]
            .as_array()
            .expect("underconstrained_var_names")
            .iter()
            .filter_map(Value::as_str)
            .collect();
        assert_eq!(under_names, vec!["p2.x", "p2.y"]);
    }

    #[test]
    fn rtree_endpoint_clustering_scales_past_old_1024_cap() {
        let mut entities = Vec::new();
        // 600 disjoint squares? Better: 1,000 lines meeting in 500 coincident pairs (2,000 endpoints > 1,024).
        for i in 0..500usize {
            let x = (i as f64) * 10.0;
            entities.push(json!({
                "handle": format!("A{i:X}"),
                "type": "line",
                "layer": "0",
                "from": [x, 0.0],
                "to": [x + 3.0, 0.0]
            }));
            entities.push(json!({
                "handle": format!("B{i:X}"),
                "type": "line",
                "layer": "0",
                "from": [x + 3.0, 0.0],
                "to": [x + 3.0, 4.0]
            }));
        }
        let structure = decompiler::infer_sketch_structure(&entities);
        assert_eq!(structure["coincident_groups"], json!(500));
    }

    #[test]
    fn arc_bisector_error_distinguishes_valid_large_arc_from_runaway_center() {
        // Legitimate highway curve: radius 1e7 centered exactly on perpendicular bisector.
        let (chord_ok, err_ok) =
            sketch_solver::arc_bisector_error([0.0, 1.0e7], [-50.0, 0.0], [50.0, 0.0]);
        assert!((chord_ok - 100.0).abs() < 1e-9);
        assert!(err_ok < 1e-9, "expected ~0 bisector error, got {err_ok}");

        // ezpz #14311 style failure: huge center shifted off perpendicular bisector.
        let (_chord_bad, err_bad) =
            sketch_solver::arc_bisector_error([10.0, 1.0e7], [-50.0, 0.0], [50.0, 0.0]);
        assert!((err_bad - 10.0).abs() < 1e-6, "expected ~10.0 bisector error, got {err_bad}");
    }

    #[test]
    fn decompiler_keeps_layer_and_object_lineweights() {
        let dir = std::env::temp_dir().join(format!("cadpeek_decompile_lineweight_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let opts = CompilerEvalOpts { workspace: Some(dir.clone()), ..CompilerEvalOpts::default() };
        let script = r#"
const d = new cad.Drawing({ units: "mm" });
d.layer("WALL", { color: 1, lineweight: 50 });
d.layer("NOPLOT", { color: 2, plot: false });
d.line(0, 0, 100, 0, { layer: "WALL", color: 3, lineweight: 30 });
d.circle(0, 0, 5, { layer: "WALL", lineweight: "ByBlock" });
d.text(0, 10, "A", { layer: "NOPLOT", height: 2, lineweight: 18 });
d.line(0, 20, 10, 20, { layer: "WALL" });
d.save("weights.dxf");
const doc = cad.open("weights.dxf", { layout: "Model", auto_rotate: false });
const dec = doc.decompile();
doc.close();
return dec.code;
"#;
        let out = eval_cad_script(script, &opts).unwrap_or_else(|e| panic!("eval failed: {e}"));
        let code = out["result"].as_str().expect("decompiled code").to_owned();
        for expected in [
            r#"d.layer("WALL", { color: 1, lineweight: 50 });"#,
            r#"d.layer("NOPLOT", { color: 2, plot: false });"#,
            r#"d.line(0, 0, 100, 0, { layer: "WALL", color: 3, lineweight: 30 });"#,
            r#"d.circle(0, 0, 5, { layer: "WALL", lineweight: "ByBlock" });"#,
            r#"d.line(0, 20, 10, 20, { layer: "WALL" });"#,
        ] {
            assert!(code.contains(expected), "missing {expected}: {code}");
        }
        assert!(code.contains("lineweight: 18"), "text lineweight must be written: {code}");
        let replay = format!(
            "{code}\nd.save(\"replay.dxf\");\nconst doc = cad.open(\"replay.dxf\", {{ layout: \"Model\", auto_rotate: false }});\nconst dec = doc.decompile();\ndoc.close();\nreturn dec.code;\n"
        );
        let again = eval_cad_script(&replay, &opts).unwrap_or_else(|e| panic!("replay failed: {e}\n{replay}"));
        assert_eq!(again["result"].as_str(), Some(code.as_str()), "the round trip must give the same code");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn decompiler_keeps_layer_linetypes() {
        let dir = std::env::temp_dir().join(format!("cadpeek_decompile_linetype_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let opts = CompilerEvalOpts { workspace: Some(dir.clone()), ..CompilerEvalOpts::default() };
        let script = r#"
const d = new cad.Drawing({ units: "mm" });
d.linetype("AXIS_DASH", [12, -6, 0, -6], { description: "Axis dash dot" });
d.layer("AXIS", { color: 1, linetype: "AXIS_DASH" });
d.layer("AXIS2", { color: 2, linetype: "AXIS_DASH", plot: false });
d.layer("WALL", { color: 3 });
d.line(0, 0, 100, 0, { layer: "AXIS" });
d.line(0, 10, 100, 10, { layer: "WALL" });
d.save("linetypes.dxf");
const doc = cad.open("linetypes.dxf", { layout: "Model", auto_rotate: false });
const dec = doc.decompile();
doc.close();
return { code: dec.code, lossy: dec.loss_report.lossy };
"#;
        let out = eval_cad_script(script, &opts).unwrap_or_else(|e| panic!("eval failed: {e}"));
        let code = out["result"]["code"].as_str().expect("decompiled code").to_owned();
        let def = r#"d.linetype("AXIS_DASH", [12, -6, 0, -6], { description: "Axis dash dot" });"#;
        assert_eq!(code.matches(def).count(), 1, "linetype must be defined once: {code}");
        for expected in [
            r#"d.layer("AXIS", { color: 1, linetype: "AXIS_DASH" });"#,
            r#"d.layer("AXIS2", { color: 2, linetype: "AXIS_DASH", plot: false });"#,
            r#"d.layer("WALL", { color: 3 });"#,
        ] {
            assert!(code.contains(expected), "missing {expected}: {code}");
        }
        assert!(code.find(def) < code.find(r#"d.layer("AXIS""#), "linetype must come before its layer: {code}");
        assert_eq!(out["result"]["lossy"], json!(false));
        let replay = format!(
            "{code}\nd.save(\"replay.dxf\");\nconst doc = cad.open(\"replay.dxf\", {{ layout: \"Model\", auto_rotate: false }});\nconst dec = doc.decompile();\ndoc.close();\nreturn dec.code;\n"
        );
        let again = eval_cad_script(&replay, &opts).unwrap_or_else(|e| panic!("replay failed: {e}\n{replay}"));
        assert_eq!(again["result"].as_str(), Some(code.as_str()), "the round trip must give the same code");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn decompiler_keeps_object_linetypes() {
        let dir = std::env::temp_dir().join(format!("cadpeek_decompile_obj_linetype_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let opts = CompilerEvalOpts { workspace: Some(dir.clone()), ..CompilerEvalOpts::default() };
        let script = r#"
const d = new cad.Drawing({ units: "mm" });
d.linetype("AXIS_DASH", [12, -6, 0, -6]);
d.linetype("HIDDEN_X", [5, -2.5]);
d.layer("AXIS", { color: 1, linetype: "AXIS_DASH" });
d.layer("WALL", { color: 3 });
d.block("PIN", (b) => { b.circle(0, 0, 2, { linetype: "HIDDEN_X" }); });
d.line(0, 0, 100, 0, { layer: "WALL", linetype: "AXIS_DASH" });
d.circle(50, 50, 10, { layer: "AXIS", linetype: "Continuous" });
d.text(0, 20, "NOTE", { layer: "WALL", height: 2.5, linetype: "HIDDEN_X" });
d.insert("PIN", 20, 20);
d.save("objlinetypes.dxf");
const doc = cad.open("objlinetypes.dxf", { layout: "Model", auto_rotate: false });
const dec = doc.decompile();
doc.close();
return { code: dec.code, lossy: dec.loss_report.lossy };
"#;
        let out = eval_cad_script(script, &opts).unwrap_or_else(|e| panic!("eval failed: {e}"));
        let code = out["result"]["code"].as_str().expect("decompiled code").to_owned();
        for expected in [
            r#"d.linetype("HIDDEN_X", [5, -2.5]);"#,
            r#"b.circle(0, 0, 2, { layer: "0", linetype: "HIDDEN_X" });"#,
            r#"d.line(0, 0, 100, 0, { layer: "WALL", linetype: "AXIS_DASH" });"#,
            r#"linetype: "Continuous""#,
        ] {
            assert!(code.contains(expected), "missing {expected}: {code}");
        }
        assert!(code.lines().any(|l| l.starts_with("d.text(") && l.contains(r#"linetype: "HIDDEN_X""#)), "text linetype: {code}");
        assert_eq!(code.matches(r#"d.linetype("HIDDEN_X""#).count(), 1, "defined once: {code}");
        assert_eq!(out["result"]["lossy"], json!(false));
        let replay = format!(
            "{code}\nd.save(\"replay.dxf\");\nconst doc = cad.open(\"replay.dxf\", {{ layout: \"Model\", auto_rotate: false }});\nconst dec = doc.decompile();\ndoc.close();\nreturn dec.code;\n"
        );
        let again = eval_cad_script(&replay, &opts).unwrap_or_else(|e| panic!("replay failed: {e}\n{replay}"));
        assert_eq!(again["result"].as_str(), Some(code.as_str()), "the round trip must give the same code");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn decompiler_keeps_the_stroke_of_ellipses_splines_and_leaders() {
        let dir = std::env::temp_dir().join(format!("cadpeek_decompile_ext_stroke_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let opts = CompilerEvalOpts { workspace: Some(dir.clone()), ..CompilerEvalOpts::default() };
        let script = r#"
const d = new cad.Drawing({ units: "mm" });
d.linetype("HIDDEN_X", [5, -2.5]);
d.ellipse([0, 0], 20, 10, { linetype: "HIDDEN_X", lineweight: 50 });
d.ellipse([60, 0], 20, 10);
d.splineFit([[0, 30], [10, 40], [20, 30]], { lineweight: 35 });
d.splineControl([[0, 60], [10, 70], [20, 60], [30, 70]], { linetype: "HIDDEN_X" });
d.leader([[0, 90], [10, 100]], { lineweight: 25, linetype: "HIDDEN_X" });
d.save("extstroke.dxf");
const doc = cad.open("extstroke.dxf", { layout: "Model", auto_rotate: false });
const dec = doc.decompile();
doc.close();
return { code: dec.code, lossy: dec.loss_report.lossy };
"#;
        let out = eval_cad_script(script, &opts).unwrap_or_else(|e| panic!("eval failed: {e}"));
        let code = out["result"]["code"].as_str().expect("decompiled code").to_owned();
        let line = |head: &str, n: usize| code.lines().filter(|l| l.starts_with(head)).nth(n).unwrap_or_else(|| panic!("no {head} #{n}: {code}"));
        assert!(line("d.ellipse(", 0).contains(r#"lineweight: 50, linetype: "HIDDEN_X""#), "{code}");
        assert!(!line("d.ellipse(", 1).contains("lineweight") && !line("d.ellipse(", 1).contains("linetype"), "ByLayer stays unwritten: {code}");
        assert!(line("d.spline", 0).contains("lineweight: 35"), "{code}");
        assert!(line("d.spline", 1).contains(r#"linetype: "HIDDEN_X""#), "{code}");
        assert!(line("d.leader(", 0).contains(r#"lineweight: 25, linetype: "HIDDEN_X""#), "{code}");
        assert_eq!(code.matches(r#"d.linetype("HIDDEN_X""#).count(), 1, "defined once: {code}");
        assert_eq!(out["result"]["lossy"], json!(false));
        let replay = format!(
            "{code}\nd.save(\"replay.dxf\");\nconst doc = cad.open(\"replay.dxf\", {{ layout: \"Model\", auto_rotate: false }});\nconst dec = doc.decompile();\ndoc.close();\nreturn dec.code;\n"
        );
        let again = eval_cad_script(&replay, &opts).unwrap_or_else(|e| panic!("replay failed: {e}\n{replay}"));
        assert_eq!(again["result"].as_str(), Some(code.as_str()), "the round trip must give the same code");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn decompiler_keeps_the_stroke_of_hatches_points_wipeouts_multileaders_and_tables() {
        let dir = std::env::temp_dir().join(format!("cadpeek_decompile_other_stroke_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let opts = CompilerEvalOpts { workspace: Some(dir.clone()), ..CompilerEvalOpts::default() };
        let script = r#"
const d = new cad.Drawing({ units: "mm" });
d.linetype("DASH_X", [5, -2.5]);
d.hatch([[0, 0], [10, 0], [10, 10], [0, 10]], { lineweight: 50, linetype: "DASH_X" });
d.hatch([[0, 20], [10, 20], [10, 30], [0, 30]]);
d.point(20, 0, { lineweight: 35, linetype: "DASH_X" });
d.wipeout([[30, 0], [40, 0], [40, 10], [30, 10]], { lineweight: 25 });
d.multileader([[50, 0]], [60, 10], "A", { height: 2.5, linetype: "DASH_X" });
d.table([80, 20], [["a", "b"], ["c", "d"]], { row_height: 5, column_width: 10, lineweight: 18, linetype: "DASH_X" });
d.save("otherstroke.dxf");
const doc = cad.open("otherstroke.dxf", { layout: "Model", auto_rotate: false });
const dec = doc.decompile();
doc.close();
return { code: dec.code, lossy: dec.loss_report.lossy };
"#;
        let out = eval_cad_script(script, &opts).unwrap_or_else(|e| panic!("eval failed: {e}"));
        let code = out["result"]["code"].as_str().expect("decompiled code").to_owned();
        let line = |head: &str, n: usize| code.lines().filter(|l| l.starts_with(head)).nth(n).unwrap_or_else(|| panic!("no {head} #{n}: {code}"));
        assert!(line("d.hatch(", 0).contains(r#"lineweight: 50, linetype: "DASH_X"});"#), "{code}");
        assert!(!line("d.hatch(", 1).contains("lineweight") && !line("d.hatch(", 1).contains("linetype"), "ByLayer stays unwritten: {code}");
        assert!(line("d.point(", 0).contains(r#"lineweight: 35, linetype: "DASH_X""#), "{code}");
        assert!(line("d.wipeout(", 0).contains("lineweight: 25"), "{code}");
        assert!(line("d.multileader(", 0).contains(r#"linetype: "DASH_X""#), "{code}");
        assert!(line("d.table(", 0).contains(r#"lineweight: 18, linetype: "DASH_X"});"#), "{code}");
        assert_eq!(code.matches(r#"d.linetype("DASH_X""#).count(), 1, "defined once: {code}");
        assert_eq!(out["result"]["lossy"], json!(false));
        let replay = format!(
            "{code}\nd.save(\"replay.dxf\");\nconst doc = cad.open(\"replay.dxf\", {{ layout: \"Model\", auto_rotate: false }});\nconst dec = doc.decompile();\ndoc.close();\nreturn dec.code;\n"
        );
        let again = eval_cad_script(&replay, &opts).unwrap_or_else(|e| panic!("replay failed: {e}\n{replay}"));
        assert_eq!(again["result"].as_str(), Some(code.as_str()), "the round trip must give the same code");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn decompiler_keeps_the_stroke_of_inserts_and_dimensions() {
        let dir = std::env::temp_dir().join(format!("cadpeek_decompile_ins_dim_stroke_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let opts = CompilerEvalOpts { workspace: Some(dir.clone()), ..CompilerEvalOpts::default() };
        let script = r#"
const d = new cad.Drawing({ units: "mm" });
d.linetype("HIDDEN_X", [5, -2.5]);
d.block("TAG", (b) => { b.circle(0, 0, 5); });
d.insert("TAG", 50, 0, { lineweight: 50, linetype: "HIDDEN_X" });
d.insert("TAG", 80, 0);
d.linearDim([0, 0], [20, 0], { offset: 5, lineweight: 35 });
d.alignedDim([0, 20], [20, 30], { offset: 5, linetype: "HIDDEN_X" });
d.angularDim([0, 50], [20, 50], [0, 70], { offset: 10, lineweight: 25 });
d.save("insdimstroke.dxf");
const doc = cad.open("insdimstroke.dxf", { layout: "Model", auto_rotate: false });
const dec = doc.decompile();
doc.close();
return { code: dec.code, lossy: dec.loss_report.lossy };
"#;
        let out = eval_cad_script(script, &opts).unwrap_or_else(|e| panic!("eval failed: {e}"));
        let code = out["result"]["code"].as_str().expect("decompiled code").to_owned();
        let line = |head: &str, n: usize| code.lines().filter(|l| l.starts_with(head)).nth(n).unwrap_or_else(|| panic!("no {head} #{n}: {code}"));
        assert!(line("d.insert(", 0).contains(r#"lineweight: 50, linetype: "HIDDEN_X""#), "{code}");
        assert!(!line("d.insert(", 1).contains("lineweight") && !line("d.insert(", 1).contains("linetype"), "ByLayer stays unwritten: {code}");
        let dim = |mode: &str| line(&format!("d.raw({{ type: \"dimension\", mode: \"{mode}\""), 0);
        assert!(dim("linear").contains("lineweight: 35"), "{code}");
        assert!(dim("aligned").contains(r#"linetype: "HIDDEN_X""#), "{code}");
        assert!(dim("angular").contains("lineweight: 25"), "{code}");
        assert_eq!(code.matches(r#"d.linetype("HIDDEN_X""#).count(), 1, "defined once: {code}");
        assert_eq!(out["result"]["lossy"], json!(false));
        let replay = format!(
            "{code}\nd.save(\"replay.dxf\");\nconst doc = cad.open(\"replay.dxf\", {{ layout: \"Model\", auto_rotate: false }});\nconst dec = doc.decompile();\ndoc.close();\nreturn dec.code;\n"
        );
        let again = eval_cad_script(&replay, &opts).unwrap_or_else(|e| panic!("replay failed: {e}\n{replay}"));
        assert_eq!(again["result"].as_str(), Some(code.as_str()), "the round trip must give the same code");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn polyline_widths_are_written_and_round_trip() {
        let dir = std::env::temp_dir().join(format!("cadpeek_polyline_widths_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let opts = CompilerEvalOpts { workspace: Some(dir.clone()), ..CompilerEvalOpts::default() };
        let script = r#"
const d = new cad.Drawing({ units: "mm" });
d.polyline([[0, 0], [40, 0], [40, 30]], { width: 2.5 });
d.polyline([[0, 50], [40, 50], [60, 80]], { widths: [[0, 4], [4, 0], [0, 0]] });
d.polyline([[80, 0], [120, 0], [120, 40], [80, 40]], { closed: true, bulges: [0, 0.5, 0, 0], widths: [[1, 1], [1, 3], [3, 3], [3, 1]] });
d.polyline([[0, 100], [40, 100]]);
d.save("widths.dxf");
const doc = cad.open("widths.dxf", { layout: "Model", auto_rotate: false });
const dec = doc.decompile();
doc.close();
return { code: dec.code, lossy: dec.loss_report.lossy };
"#;
        let out = eval_cad_script(script, &opts).unwrap_or_else(|e| panic!("eval failed: {e}"));
        let path = dir.join("widths.dxf");
        let doc = acadrust::DxfReader::from_file(&path).expect("open dxf").read().expect("read dxf");
        let polys: Vec<&acadrust::entities::LwPolyline> = doc
            .entities()
            .filter_map(|e| match e {
                acadrust::EntityType::LwPolyline(lp) => Some(lp),
                _ => None,
            })
            .collect();
        assert_eq!(polys.len(), 4);
        assert_eq!(polys[0].constant_width, 2.5);
        let pairs = |lp: &acadrust::entities::LwPolyline| lp.vertices.iter().map(|v| [v.start_width, v.end_width]).collect::<Vec<_>>();
        assert_eq!(pairs(polys[1]), [[0.0, 4.0], [4.0, 0.0], [0.0, 0.0]]);
        assert_eq!(pairs(polys[2]), [[1.0, 1.0], [1.0, 3.0], [3.0, 3.0], [3.0, 1.0]]);
        assert_eq!(polys[3].constant_width, 0.0);
        assert!(pairs(polys[3]).iter().all(|p| *p == [0.0, 0.0]));

        let code = out["result"]["code"].as_str().expect("decompiled code").to_owned();
        let line = |n: usize| code.lines().filter(|l| l.starts_with("d.polyline(")).nth(n).unwrap_or_else(|| panic!("no polyline #{n}: {code}"));
        assert!(line(0).contains("width: 2.5 }"), "{code}");
        assert!(line(1).contains("widths: [[0, 4], [4, 0], [0, 0]]"), "{code}");
        assert!(line(2).contains("bulges: [0, 0.5, 0, 0]") && line(2).contains("widths: [[1, 1], [1, 3], [3, 3], [3, 1]]"), "{code}");
        assert!(!line(3).contains("width"), "a thin polyline stays unwritten: {code}");
        assert_eq!(out["result"]["lossy"], json!(false));
        let replay = format!(
            "{code}\nd.save(\"replay.dxf\");\nconst doc = cad.open(\"replay.dxf\", {{ layout: \"Model\", auto_rotate: false }});\nconst dec = doc.decompile();\ndoc.close();\nreturn dec.code;\n"
        );
        let again = eval_cad_script(&replay, &opts).unwrap_or_else(|e| panic!("replay failed: {e}\n{replay}"));
        assert_eq!(again["result"].as_str(), Some(code.as_str()), "the round trip must give the same code");

        // The replayed drawing renders the same picture as the original, and
        // the widths are what makes it differ from a thin copy.
        let thin = "const d = new cad.Drawing({ units: \"mm\" });\nd.polyline([[0, 0], [40, 0], [40, 30]]);\nd.polyline([[0, 50], [40, 50], [60, 80]]);\nd.polyline([[80, 0], [120, 0], [120, 40], [80, 40]], { closed: true, bulges: [0, 0.5, 0, 0] });\nd.polyline([[0, 100], [40, 100]]);\nd.save(\"thin.dxf\");\nreturn true;\n";
        eval_cad_script(thin, &opts).unwrap_or_else(|e| panic!("thin failed: {e}"));
        let png = |name: &str| {
            let src = dir.join(format!("{name}.dxf"));
            let out = dir.join(format!("{name}.png"));
            crate::render::render_file_impl(
                src.to_str().expect("utf-8 path"),
                out.to_str().expect("utf-8 path"),
                "Model",
                false,
                "light",
                Some((-10.0, -10.0, 130.0, 110.0)),
                400,
                200,
                None,
            )
            .unwrap_or_else(|e| panic!("render {name}: {e}"));
            std::fs::read(&out).expect("read png")
        };
        let (original, replayed, thin) = (png("widths"), png("replay"), png("thin"));
        assert!(original == replayed, "the replay must render like the original");
        assert!(original != thin, "the widths must show in the render");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn polyline_rejects_bad_widths() {
        let opts = CompilerEvalOpts::default();
        for (bad, why) in [
            ("{ width: 1, widths: [[1, 1], [1, 1]] }", "not both"),
            ("{ width: -1 }", ">= 0"),
            ("{ widths: [[1, 1]] }", "one [start, end] pair per point"),
            ("{ widths: [[1, 1], [1, -2]] }", "widths[1]"),
        ] {
            let script = format!("const d = new cad.Drawing({{ units: \"mm\" }});\nd.polyline([[0, 0], [10, 0]], {bad});\nreturn true;\n");
            let err = eval_cad_script(&script, &opts).expect_err(bad).to_string();
            assert!(err.contains(why), "{bad}: {err}");
        }
        let dir = std::env::temp_dir().join(format!("cadpeek_polyline_widths_json_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        for (extra, why) in [
            (json!({"width": 1, "widths": [[1, 1], [1, 1]]}), "not both"),
            (json!({"width": -1}), "width must be finite and non-negative"),
            (json!({"widths": [[1, 1]]}), "one [start, end] pair per vertex"),
            (json!({"widths": [[1, 1], [1, -2]]}), "widths must be finite and non-negative"),
        ] {
            let mut ent = json!({"type": "polyline", "points": [[0, 0], [10, 0]]});
            for (k, v) in extra.as_object().expect("object") {
                ent[k] = v.clone();
            }
            let spec = json!({"units": "mm", "entities": [ent]});
            let out = dir.join("bad.dxf");
            let err = crate::drawing::create(&spec, out.to_str().expect("utf-8 path")).expect_err(why);
            assert!(err.contains(why), "{extra}: {err}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn decompiler_counts_polyline_widths_it_cannot_write() {
        use acadrust::entities::{LwPolyline, LwVertex};
        use acadrust::types::Vector2;
        let wide = |pts: &[[f64; 2]], w: f64| {
            let mut lp = LwPolyline::new();
            for &[x, y] in pts {
                let mut v = LwVertex::new(Vector2::new(x, y));
                v.start_width = w;
                v.end_width = w;
                lp.vertices.push(v);
            }
            lp
        };
        // Consecutive duplicate vertices collapse like `normalize_polyline` (keeping the last
        // vertex's outgoing widths); non-finite widths are still refused.
        assert_eq!(decompiler_ext::lwpolyline_width_opt(&wide(&[[0.0, 0.0], [0.0, 0.0], [10.0, 0.0]], 2.0)).as_deref(), Ok(", widths: [[2, 2], [2, 2]]"));
        assert_eq!(decompiler_ext::lwpolyline_width_opt(&wide(&[[0.0, 0.0], [10.0, 0.0]], f64::INFINITY)), Err(()));
        // Drawn by absolute value, like the renderer.
        assert_eq!(decompiler_ext::lwpolyline_width_opt(&wide(&[[0.0, 0.0], [10.0, 0.0]], -2.0)).as_deref(), Ok(", widths: [[2, 2], [2, 2]]"));
        let mut constant = wide(&[[0.0, 0.0], [10.0, 0.0]], 5.0);
        constant.constant_width = 1.5;
        assert_eq!(decompiler_ext::lwpolyline_width_opt(&constant).as_deref(), Ok(", width: 1.5"), "constant width wins, as in the render");
        assert_eq!(decompiler_ext::lwpolyline_width_opt(&wide(&[[0.0, 0.0], [10.0, 0.0]], 0.0)).as_deref(), Ok(""));

        // The `entities` record reads the same width as the code option: nothing where
        // the code writes nothing (a non-finite width), never `null`.
        let record = |lp: LwPolyline| {
            let mut rec = json!({});
            decompiler_ext::record_stroke(&acadrust::EntityType::LwPolyline(lp), &mut rec);
            rec
        };
        assert_eq!(record(wide(&[[0.0, 0.0], [0.0, 0.0], [10.0, 0.0]], 2.0)), json!({"widths": [[2.0, 2.0], [2.0, 2.0]]}));
        assert_eq!(record(wide(&[[0.0, 0.0], [10.0, 0.0]], f64::NAN)), json!({}));
        assert_eq!(record(wide(&[[0.0, 0.0], [10.0, 0.0]], -2.0)), json!({"widths": [[2.0, 2.0], [2.0, 2.0]]}));
        assert_eq!(record(constant), json!({"width": 1.5}));
    }

    #[test]
    fn decompiler_refuses_polyline2d_with_corrupt_frame_and_keeps_open_tail_width() {
        use acadrust::entities::polyline::Vertex2D;
        use acadrust::entities::{Polyline2D, PolylineFlags, VertexFlags};
        use acadrust::types::Vector3;
        let classic = |closed: bool, vertices: &[([f64; 3], f64, Option<VertexFlags>)]| {
            let mut p = Polyline2D::new();
            if closed {
                p.flags = PolylineFlags::CLOSED;
            }
            for &([x, y, z], w, flags) in vertices {
                let mut v = Vertex2D::new(Vector3::new(x, y, z));
                if let Some(flags) = flags {
                    v.flags = flags;
                }
                (v.start_width, v.end_width) = (w, w);
                p.vertices.push(v);
            }
            p
        };
        let record = |p: Polyline2D| {
            let mut rec = json!({});
            decompiler_ext::record_stroke(&acadrust::EntityType::Polyline2D(Box::new(p)), &mut rec);
            rec
        };
        let (frame, fit, plain) = (Some(VertexFlags::SPLINE_CONTROL), Some(VertexFlags::SPLINE_VERTEX), None);
        let emit = |p: Polyline2D| {
            let mut code = String::new();
            let done = decompiler::emit_curve_js(&acadrust::EntityType::Polyline2D(Box::new(p)), "d", "0", "", &mut code);
            (done, code)
        };

        // A hidden spline frame vertex with an undefined Z: the renderer skips the
        // polyline (`extract_polyline2d_plane` -> `checked_polyline2d_curve`), so the
        // curve itself is refused, thin or wide, instead of replayed from the
        // unchecked visible curve.
        let framed = |z: f64, w: f64| {
            classic(false, &[
                ([0.0, 0.0, z], 0.0, frame),
                ([50.0, 80.0, 0.0], 0.0, frame),
                ([0.0, 0.0, 0.0], w, fit),
                ([50.0, 40.0, 0.0], w, fit),
                ([100.0, 0.0, 0.0], w, fit),
            ])
        };
        let corrupt = |w: f64| framed(f64::NAN, w);
        assert!(cad_kernel::entity_geom::polyline::checked_polyline2d_curve(&corrupt(5.0)).is_none());
        let mut inherited = corrupt(0.0);
        (inherited.start_width, inherited.end_width) = (4.0, 4.0);
        for (p, why) in [(corrupt(5.0), "wide"), (corrupt(0.0), "thin"), (inherited, "default 40/41 inherited")] {
            assert_eq!(emit(p.clone()), (Err("Polyline2D(corrupt_frame)"), String::new()), "{why}");
            // No width is counted on top of the refusal, and the record writes none.
            assert_eq!(decompiler_ext::polyline2d_width_opt(&p).as_deref(), Ok(""), "{why}");
            assert_eq!(record(p), json!({}), "{why}");
        }
        // The same polyline with a defined frame is written from its fitted vertices.
        let (done, code) = emit(framed(0.0, 5.0));
        assert_eq!(done, Ok(true), "{code}");
        assert!(code.contains("d.polyline("), "{code}");
        assert_eq!(decompiler_ext::polyline2d_width_opt(&framed(0.0, 5.0)).as_deref(), Ok(", width: 5"));

        // The last vertex counts toward a uniform width, open or closed, so a 2D
        // POLYLINE writes the same pairs as an LWPOLYLINE with the same vertex widths.
        let tail = |closed: bool| {
            classic(closed, &[([0.0, 0.0, 0.0], 5.0, plain), ([40.0, 0.0, 0.0], 5.0, plain), ([40.0, 30.0, 0.0], 9.0, plain)])
        };
        let pairs = ", widths: [[5, 5], [5, 5], [9, 9]]";
        for closed in [false, true] {
            assert_eq!(decompiler_ext::polyline2d_width_opt(&tail(closed)).as_deref(), Ok(pairs), "closed={closed}");
            let mut lw = acadrust::entities::LwPolyline::new();
            lw.is_closed = closed;
            for (x, y, w) in [(0.0, 0.0, 5.0), (40.0, 0.0, 5.0), (40.0, 30.0, 9.0)] {
                let mut v = acadrust::entities::LwVertex::new(acadrust::types::Vector2::new(x, y));
                (v.start_width, v.end_width) = (w, w);
                lw.vertices.push(v);
            }
            assert_eq!(decompiler_ext::lwpolyline_width_opt(&lw).as_deref(), Ok(pairs), "closed={closed}");
        }
        assert_eq!(record(tail(false)), json!({"widths": [[5.0, 5.0], [5.0, 5.0], [9.0, 9.0]]}));
        // Duplicate consecutive vertices collapse with `normalize_polyline`, preserving the
        // outgoing segment's effective width instead of returning Err and dropping width (#1693).
        let dup_open = classic(
            false,
            &[([0.0, 0.0, 0.0], 5.0, plain), ([0.0, 0.0, 0.0], 5.0, plain), ([10.0, 0.0, 0.0], 9.0, plain)],
        );
        assert_eq!(
            decompiler_ext::polyline2d_width_opt(&dup_open).as_deref(),
            Ok(", widths: [[5, 5], [9, 9]]")
        );
        assert_eq!(record(dup_open), json!({"widths": [[5.0, 5.0], [9.0, 9.0]]}));
        let dup_override = classic(
            false,
            &[([0.0, 0.0, 0.0], 3.0, plain), ([0.0, 0.0, 0.0], 7.0, plain), ([10.0, 0.0, 0.0], 9.0, plain)],
        );
        assert_eq!(
            decompiler_ext::polyline2d_width_opt(&dup_override).as_deref(),
            Ok(", widths: [[7, 7], [9, 9]]")
        );
        // Non-finite vertex width is genuinely unrepresentable and still reports Err (`POLYLINE_WIDTH`).
        let bad_width = classic(
            false,
            &[([0.0, 0.0, 0.0], f64::NAN, plain), ([10.0, 0.0, 0.0], 5.0, plain)],
        );
        assert!(decompiler_ext::polyline2d_width_opt(&bad_width).is_err());
        // Closed duplicate closing vertex is dropped with its width to match `normalize_polyline`.
        let closed_dup = classic(
            true,
            &[
                ([0.0, 0.0, 0.0], 5.0, plain),
                ([40.0, 0.0, 0.0], 5.0, plain),
                ([40.0, 30.0, 0.0], 9.0, plain),
                ([0.0, 0.0, 0.0], 12.0, plain),
            ],
        );
        assert_eq!(
            decompiler_ext::polyline2d_width_opt(&closed_dup).as_deref(),
            Ok(", widths: [[5, 5], [5, 5], [9, 9]]")
        );
        // Triple consecutive duplicates and negative widths collapse/abs cleanly.
        let triple_neg = classic(
            false,
            &[
                ([0.0, 0.0, 0.0], 1.0, plain),
                ([0.0, 0.0, 0.0], 2.0, plain),
                ([0.0, 0.0, 0.0], -7.0, plain),
                ([10.0, 0.0, 0.0], -9.0, plain),
            ],
        );
        assert_eq!(
            decompiler_ext::polyline2d_width_opt(&triple_neg).as_deref(),
            Ok(", widths: [[7, 7], [9, 9]]")
        );
        // Real decompile loss-accounting path counts `POLYLINE_WIDTH: 1` for a drawable polyline
        // whose vertex width is non-finite.
        let mut doc = acadrust::CadDocument::new();
        doc.add_entity(acadrust::EntityType::Polyline2D(Box::new(bad_width))).unwrap();
        let scene = crate::scene_ir::build_normalized_scene_with_opts(&doc, None, "Model", false, &[])
            .expect("scene");
        let out = super::decompiler::decompile_document_with_opts(
            &doc,
            &scene,
            "v1",
            super::decompiler::DecompileOpts::default(),
        );
        assert_eq!(out["loss_report"]["lossy"], json!(true), "{out}");
        assert_eq!(out["loss_report"]["skipped_by_type"], json!({ "POLYLINE_WIDTH": 1 }), "{out}");
        assert_eq!(out["loss_report"]["skipped_count"], json!(1), "{out}");
    }

    #[test]
    fn linetype_scale_is_written_and_round_trips() {
        let dir = std::env::temp_dir().join(format!("cadpeek_linetype_scale_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let opts = CompilerEvalOpts { workspace: Some(dir.clone()), ..CompilerEvalOpts::default() };
        let script = r#"
const d = new cad.Drawing({ units: "mm" });
d.linetype("DASH_X", [5, -2.5]);
d.line(0, 0, 100, 0, { linetype: "DASH_X", linetype_scale: 2 });
d.line(0, 10, 100, 10, { linetype: "DASH_X" });
d.circle(0, 50, 20, { linetype_scale: 0.5 });
d.polyline([[0, 100], [50, 100], [50, 130]], { linetype: "DASH_X", linetype_scale: 3 });
d.text(0, 150, "A", { height: 5, linetype_scale: 4 });
d.ellipse([120, 50], 20, 10, { linetype: "DASH_X", linetype_scale: 1.5 });
d.block("TAG", (b) => { b.line(0, 0, 10, 0, { linetype: "DASH_X", linetype_scale: 2.5 }); });
d.insert("TAG", 150, 0);
d.save("ltscale.dxf");
const doc = cad.open("ltscale.dxf", { layout: "Model", auto_rotate: false });
const dec = doc.decompile();
doc.close();
return { code: dec.code, lossy: dec.loss_report.lossy };
"#;
        let out = eval_cad_script(script, &opts).unwrap_or_else(|e| panic!("eval failed: {e}"));
        let path = dir.join("ltscale.dxf");
        let doc = acadrust::DxfReader::from_file(&path).expect("open dxf").read().expect("read dxf");
        let mut scales: Vec<f64> = doc.entities().map(|e| e.common().linetype_scale).collect();
        scales.sort_by(f64::total_cmp);
        assert_eq!(scales, [0.5, 1.0, 1.0, 1.5, 2.0, 2.5, 3.0, 4.0], "insert and the plain line keep 1; the block line keeps 2.5");

        let code = out["result"]["code"].as_str().expect("decompiled code").to_owned();
        let line = |head: &str, n: usize| code.lines().filter(|l| l.trim_start().starts_with(head)).nth(n).unwrap_or_else(|| panic!("no {head} #{n}: {code}"));
        assert!(line("d.line(", 0).contains(r#"linetype: "DASH_X", linetype_scale: 2 }"#), "{code}");
        assert!(!line("d.line(", 1).contains("linetype_scale"), "a scale of 1 stays unwritten: {code}");
        assert!(line("d.circle(", 0).contains("linetype_scale: 0.5"), "{code}");
        assert!(line("d.polyline(", 0).contains("linetype_scale: 3"), "{code}");
        assert!(line("d.text(", 0).contains("linetype_scale: 4"), "{code}");
        assert!(line("d.ellipse(", 0).contains("linetype_scale: 1.5"), "{code}");
        assert!(line("b.line(", 0).contains("linetype_scale: 2.5"), "{code}");
        assert_eq!(out["result"]["lossy"], json!(false));
        let replay = format!(
            "{code}\nd.save(\"replay.dxf\");\nconst doc = cad.open(\"replay.dxf\", {{ layout: \"Model\", auto_rotate: false }});\nconst dec = doc.decompile();\ndoc.close();\nreturn dec.code;\n"
        );
        let again = eval_cad_script(&replay, &opts).unwrap_or_else(|e| panic!("replay failed: {e}\n{replay}"));
        assert_eq!(again["result"].as_str(), Some(code.as_str()), "the round trip must give the same code");

        // The scale changes the dashes in the render, and the replay draws them the same.
        let plain = "const d = new cad.Drawing({ units: \"mm\" });\nd.linetype(\"DASH_X\", [5, -2.5]);\nd.line(0, 0, 100, 0, { linetype: \"DASH_X\" });\nd.save(\"plain.dxf\");\nreturn true;\n";
        let scaled = "const d = new cad.Drawing({ units: \"mm\" });\nd.linetype(\"DASH_X\", [5, -2.5]);\nd.line(0, 0, 100, 0, { linetype: \"DASH_X\", linetype_scale: 2 });\nd.save(\"scaled.dxf\");\nconst doc = cad.open(\"scaled.dxf\", { layout: \"Model\", auto_rotate: false });\nconst dec = doc.decompile();\ndoc.close();\nreturn dec.code;\n";
        eval_cad_script(plain, &opts).unwrap_or_else(|e| panic!("plain failed: {e}"));
        let scaled_code = eval_cad_script(scaled, &opts).unwrap_or_else(|e| panic!("scaled failed: {e}"));
        let scaled_code = scaled_code["result"].as_str().expect("scaled code");
        eval_cad_script(&format!("{scaled_code}\nd.save(\"scaled_replay.dxf\");\nreturn true;\n"), &opts)
            .unwrap_or_else(|e| panic!("scaled replay failed: {e}"));
        let png = |name: &str| {
            let src = dir.join(format!("{name}.dxf"));
            let out = dir.join(format!("{name}.png"));
            crate::render::render_file_impl(
                src.to_str().expect("utf-8 path"),
                out.to_str().expect("utf-8 path"),
                "Model",
                false,
                "light",
                Some((-5.0, -5.0, 105.0, 5.0)),
                400,
                200,
                None,
            )
            .unwrap_or_else(|e| panic!("render {name}: {e}"));
            std::fs::read(&out).expect("read png")
        };
        let (plain_png, scaled_png, replay_png) = (png("plain"), png("scaled"), png("scaled_replay"));
        assert!(scaled_png == replay_png, "the replay must render like the original");
        assert!(scaled_png != plain_png, "the scale must show in the render");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn decompile_entities_carry_own_stroke() {
        let dir = std::env::temp_dir().join(format!("cadpeek_entities_stroke_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let opts = CompilerEvalOpts { workspace: Some(dir.clone()), ..CompilerEvalOpts::default() };
        let script = r#"
const d = new cad.Drawing({ units: "mm" });
d.linetype("DASH_X", [5, -2.5]);
d.line(0, 0, 100, 0, { lineweight: 50, linetype: "DASH_X", linetype_scale: 2 });
d.line(0, 10, 100, 10);
d.circle(0, 50, 20, { lineweight: 35 });
d.text(0, 100, "A", { height: 5, linetype: "DASH_X" });
d.polyline([[0, 150], [50, 150]], { width: 2 });
d.polyline([[0, 200], [40, 200], [60, 230]], { widths: [[0, 4], [4, 0], [0, 0]] });
d.ellipse([120, 50], 20, 10, { lineweight: "ByBlock" });
d.save("stroke.dxf");
const doc = cad.open("stroke.dxf", { layout: "Model", auto_rotate: false });
const dec = doc.decompile();
doc.close();
return dec.entities;
"#;
        let out = eval_cad_script(script, &opts).unwrap_or_else(|e| panic!("eval failed: {e}"));
        let ents = out["result"].as_array().expect("entities").clone();
        let of = |ty: &str, n: usize| ents.iter().filter(|e| e["type"] == ty).nth(n).cloned().unwrap_or_else(|| panic!("no {ty} #{n}: {ents:?}"));
        let line = of("line", 0);
        assert_eq!((&line["lineweight"], &line["linetype"]), (&json!(50), &json!("DASH_X")), "{line}");
        assert_eq!(line["linetype_scale"].as_f64(), Some(2.0), "{line}");
        let plain = of("line", 1);
        for key in ["lineweight", "linetype", "linetype_scale"] {
            assert!(plain.get(key).is_none(), "ByLayer and a scale of 1 add nothing: {plain}");
        }
        assert_eq!(of("circle", 0)["lineweight"], json!(35));
        assert_eq!(of("text", 0)["linetype"], json!("DASH_X"));
        let wide = of("polyline", 0);
        assert_eq!(wide["width"].as_f64(), Some(2.0), "{wide}");
        assert!(wide.get("widths").is_none(), "{wide}");
        let widths: Vec<Vec<f64>> = serde_json::from_value(of("polyline", 1)["widths"].clone()).expect("widths");
        assert_eq!(widths, [[0.0, 4.0], [4.0, 0.0], [0.0, 0.0]]);
        assert_eq!(of("ellipse", 0)["lineweight"], json!("ByBlock"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn linetype_scale_rejects_bad_values_and_edits_in_place() {
        let opts = CompilerEvalOpts::default();
        for bad in ["0", "-1", "\"2\""] {
            let script = format!("const d = new cad.Drawing({{ units: \"mm\" }});\nd.line(0, 0, 10, 0, {{ linetype_scale: {bad} }});\nreturn true;\n");
            let err = eval_cad_script(&script, &opts).expect_err(bad).to_string();
            assert!(err.contains("linetype_scale must be a finite number > 0"), "{bad}: {err}");
        }
        let dir = std::env::temp_dir().join(format!("cadpeek_linetype_scale_json_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let src = dir.join("src.dxf");
        let spec = json!({"units": "mm", "entities": [{"type": "line", "from": [0, 0], "to": [10, 0], "linetype_scale": 2}]});
        crate::drawing::create(&spec, src.to_str().expect("utf-8 path")).expect("create with linetype_scale");
        let bad = json!({"units": "mm", "entities": [{"type": "line", "from": [0, 0], "to": [10, 0], "linetype_scale": 0}]});
        let err = crate::drawing::create(&bad, dir.join("bad.dxf").to_str().expect("utf-8 path")).expect_err("zero scale");
        assert!(err.contains("linetype_scale must be a finite number > 0"), "{err}");

        let doc = acadrust::DxfReader::from_file(&src).expect("open dxf").read().expect("read dxf");
        let line = doc.entities().next().expect("one line");
        assert_eq!(line.common().linetype_scale, 2.0);
        let hex = format!("{:X}", line.common().handle.value());
        let version = crate::cache_version::FileVersion::read(&src, None).expect("snapshot version");
        let edits = json!({"snapshot_version": version.token(), "operations": [{"op": "set", "handle_hex": hex, "linetype_scale": 0.25}]});
        let out = dir.join("edited.dxf");
        crate::drawing::edit(src.to_str().expect("utf-8 path"), &edits, out.to_str().expect("utf-8 path"))
            .unwrap_or_else(|e| panic!("edit failed: {e}"));
        let edited = acadrust::DxfReader::from_file(&out).expect("open edited").read().expect("read edited");
        let e = edited.entities().next().expect("one line");
        assert_eq!(e.common().linetype_scale, 0.25);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn text_width_factor_oblique_and_mirroring_are_written_and_round_trip() {
        let dir = std::env::temp_dir().join(format!("cadpeek_text_format_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let opts = CompilerEvalOpts { workspace: Some(dir.clone()), ..CompilerEvalOpts::default() };
        let script = r#"
const d = new cad.Drawing({ units: "mm" });
d.text(0, 0, "WIDE", { height: 5, width_factor: 0.5, oblique_deg: 15 });
d.text(0, 20, "MIRR", { height: 5, backward: true, upside_down: true });
d.text(0, 40, "PLAIN", { height: 5 });
d.block("TAG", (b) => { b.text(0, 0, "IN", { height: 2, width_factor: 0.8, oblique_deg: -10 }); });
d.insert("TAG", 50, 0);
d.save("textfmt.dxf");
const doc = cad.open("textfmt.dxf", { layout: "Model", auto_rotate: false });
const dec = doc.decompile();
doc.close();
return { code: dec.code, lossy: dec.loss_report.lossy };
"#;
        let out = eval_cad_script(script, &opts).unwrap_or_else(|e| panic!("eval failed: {e}"));
        let path = dir.join("textfmt.dxf");
        let doc = acadrust::DxfReader::from_file(&path).expect("open dxf").read().expect("read dxf");
        let texts: Vec<&acadrust::Text> = doc
            .entities()
            .filter_map(|e| match e {
                acadrust::EntityType::Text(t) => Some(t.as_ref()),
                _ => None,
            })
            .collect();
        let wide = texts.iter().find(|t| t.value == "WIDE").expect("WIDE");
        assert_eq!(wide.width_factor, 0.5);
        assert!((wide.oblique_angle.to_degrees() - 15.0).abs() < 1e-9);
        let mirr = texts.iter().find(|t| t.value == "MIRR").expect("MIRR");
        assert_eq!(mirr.generation_flags & 6, 6);
        let plain = texts.iter().find(|t| t.value == "PLAIN").expect("PLAIN");
        assert_eq!((plain.width_factor, plain.oblique_angle, plain.generation_flags & 6), (1.0, 0.0, 0));

        let code = out["result"]["code"].as_str().expect("decompiled code").to_owned();
        let line = |needle: &str| code.lines().find(|l| l.contains(needle)).unwrap_or_else(|| panic!("no {needle}: {code}"));
        let angle = wide.oblique_angle.to_degrees();
        assert!(line("\"WIDE\"").contains(&format!("width_factor: 0.5, oblique_deg: {angle}")), "{code}");
        assert!(line("\"MIRR\"").contains("backward: true, upside_down: true"), "{code}");
        let plain = line("\"PLAIN\"");
        assert!(!plain.contains("width_factor") && !plain.contains("oblique_deg") && !plain.contains("backward"), "{code}");
        assert!(line("b.text(").contains("width_factor: 0.8, oblique_deg: -10"), "{code}");
        assert_eq!(out["result"]["lossy"], json!(false));
        let replay = format!(
            "{code}\nd.save(\"replay.dxf\");\nconst doc = cad.open(\"replay.dxf\", {{ layout: \"Model\", auto_rotate: false }});\nconst dec = doc.decompile();\ndoc.close();\nreturn dec.code;\n"
        );
        let again = eval_cad_script(&replay, &opts).unwrap_or_else(|e| panic!("replay failed: {e}\n{replay}"));
        assert_eq!(again["result"].as_str(), Some(code.as_str()), "the round trip must give the same code");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn text_format_rejects_bad_values_and_counts_what_it_cannot_write() {
        let opts = CompilerEvalOpts::default();
        for (bad, msg) in [
            ("width_factor: 0", "width_factor must be a finite number in (0, 100]"),
            ("width_factor: -1", "width_factor must be a finite number in (0, 100]"),
            ("oblique_deg: 90", "oblique_deg must be a finite number in [-85, 85]"),
            ("backward: 1", "backward must be true or false"),
        ] {
            let script = format!("const d = new cad.Drawing({{ units: \"mm\" }});\nd.text(0, 0, \"A\", {{ {bad} }});\nreturn true;\n");
            let err = eval_cad_script(&script, &opts).expect_err(bad).to_string();
            assert!(err.contains(msg), "{bad}: {err}");
        }
        let dir = std::env::temp_dir().join(format!("cadpeek_text_format_json_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let ok = json!({"units": "mm", "entities": [{"type": "text", "at": [0, 0], "value": "A", "height": 2.5, "width_factor": 0.7, "oblique_deg": 12, "backward": true}]});
        crate::drawing::create(&ok, dir.join("ok.dxf").to_str().expect("utf-8 path")).expect("create with text format");
        let bad = json!({"units": "mm", "entities": [{"type": "text", "at": [0, 0], "value": "A", "height": 2.5, "oblique_deg": -86}]});
        let err = crate::drawing::create(&bad, dir.join("bad.dxf").to_str().expect("utf-8 path")).expect_err("oblique out of range");
        assert!(err.contains("oblique_deg must be a finite number in [-85, 85]"), "{err}");

        // A width factor `d.text` refuses is left off and counted, not dropped silently.
        let mut doc = acadrust::CadDocument::new();
        let mut t = acadrust::Text::with_value("Z", acadrust::types::Vector3::new(0.0, 0.0, 0.0)).with_height(2.5);
        t.width_factor = 250.0;
        doc.add_entity(acadrust::EntityType::Text(Box::new(t))).expect("add text");
        let src = dir.join("wide.dxf");
        acadrust::DxfWriter::new(&doc).write_to_file(&src).expect("write dxf");
        let script = format!(
            "const doc = cad.open({}, {{ layout: \"Model\", auto_rotate: false }});\nconst dec = doc.decompile();\ndoc.close();\nreturn {{ code: dec.code, loss: dec.loss_report }};\n",
            serde_json::to_string(src.to_str().expect("utf-8 path")).expect("quote path")
        );
        let out = eval_cad_script(&script, &opts).unwrap_or_else(|e| panic!("eval failed: {e}"));
        let code = out["result"]["code"].as_str().expect("decompiled code");
        assert!(code.contains("\"Z\"") && !code.contains("width_factor"), "{code}");
        assert_eq!(out["result"]["loss"]["skipped_by_type"]["TEXT_FORMAT"], json!(1), "{}", out["result"]["loss"]);
        assert_eq!(out["result"]["loss"]["lossy"], json!(true));
        let _ = std::fs::remove_dir_all(&dir);
    }
    #[test]
    fn text_plan_pose_mirrors_minus_z_extrusion_and_refuses_tilted_planes() {
        use acadrust::types::Vector3;
        use super::decompiler::{text_plan_pose, TextPlanPose};
        let text = |deg: f64, normal: Vector3, flags: i16| {
            let mut t = acadrust::Text::with_value("A", Vector3::new(5.0, 30.0, 0.0)).with_height(2.0);
            t.rotation = deg.to_radians();
            t.normal = normal;
            t.generation_flags = flags;
            t
        };
        let neg_z = Vector3::new(0.0, 0.0, -1.0);
        // +Z keeps its angle and flags exactly (no normalization of existing output).
        let up = text_plan_pose(&text(370.0, Vector3::UNIT_Z, 2)).expect("+Z text");
        assert_eq!((up.x, up.y, up.generation_flags), (5.0, 30.0, 2));
        assert!((up.rotation_deg - 370.0).abs() < 1e-9, "{up:?}");
        // -Z: anchor mirrored into WCS, baseline at 180 - θ, upside_down toggled.
        for (deg, want) in [(10.0, 170.0), (0.0, 180.0), (180.0, 0.0), (359.5, 180.5), (-90.0, 270.0), (1e-9, 180.0 - 1e-9), (725.0, 175.0)] {
            let p = text_plan_pose(&text(deg, neg_z, 0)).expect("-Z text");
            assert_eq!((p.x, p.y, p.generation_flags), (-5.0, 30.0, 4), "{deg}");
            assert!((p.rotation_deg - want).abs() < 1e-7, "{deg}: {p:?}");
            assert!((0.0..360.0).contains(&p.rotation_deg), "{deg}: {p:?}");
            // Same baseline the scene reports for the source text.
            let scene = cad_kernel::effective_text_rotation_wcs_rad(&cad_kernel::KernelMat2D::identity(), neg_z, deg.to_radians());
            let d = (p.rotation_deg.to_radians() - scene).rem_euclid(std::f64::consts::TAU);
            assert!(d.min(std::f64::consts::TAU - d) < 1e-9, "{deg}: {p:?} vs scene {scene}");
        }
        assert_eq!(text_plan_pose(&text(10.0, neg_z, 4)).expect("-Z").generation_flags, 0);
        assert_eq!(text_plan_pose(&text(10.0, neg_z, 6)).expect("-Z").generation_flags, 2);
        // A non-unit -Z normal is still the mirrored plane; non-finite angles fall back to 0.
        let scaled = text_plan_pose(&text(10.0, Vector3::new(0.0, 0.0, -1e-3), 0)).expect("scaled -Z");
        assert!((scaled.rotation_deg - 170.0).abs() < 1e-9 && scaled.generation_flags == 4, "{scaled:?}");
        let nan = text_plan_pose(&text(f64::NAN, neg_z, 0)).expect("NaN angle");
        assert_eq!(nan, TextPlanPose { x: -5.0, y: 30.0, rotation_deg: 180.0, generation_flags: 4 });
        // Huge and tiny anchors survive the mirror unchanged in magnitude.
        let mut far = text(10.0, neg_z, 0);
        far.insertion_point = Vector3::new(1e12, -1e-12, 0.0);
        let far = text_plan_pose(&far).expect("far -Z");
        assert_eq!((far.x, far.y), (-1e12, -1e-12));
        // Any visible tilt is refused, like the curves.
        for n in [Vector3::new(0.6, 0.0, 0.8), Vector3::new(0.0, 1e-6, -1.0), Vector3::new(1.0, 0.0, 0.0)] {
            assert_eq!(text_plan_pose(&text(10.0, n, 0)), Err("Text(tilted_ocs)"), "{n:?}");
        }
    }

    #[test]
    fn minus_z_text_decompiles_to_its_plan_view_angle_and_round_trips() {
        use acadrust::entities::{TextHorizontalAlignment, TextVerticalAlignment};
        use acadrust::types::Vector3;
        let dir = std::env::temp_dir().join(format!("cadpeek_text_neg_z_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let neg_z = Vector3::new(0.0, 0.0, -1.0);
        let mk = |value: &str, at: Vector3, deg: f64, normal: Vector3| {
            let mut t = acadrust::Text::with_value(value, at).with_height(2.0);
            t.rotation = deg.to_radians();
            t.normal = normal;
            t
        };
        let mut src = acadrust::CadDocument::new();
        src.add_entity(acadrust::EntityType::Text(Box::new(mk("NEG", Vector3::new(5.0, 30.0, 0.0), 10.0, neg_z)))).expect("add NEG");
        let mut flip = mk("FLIP", Vector3::new(5.0, 40.0, 0.0), 0.0, Vector3::new(0.0, 0.0, -2.0));
        flip.generation_flags = 6;
        flip.oblique_angle = 15f64.to_radians();
        src.add_entity(acadrust::EntityType::Text(Box::new(flip))).expect("add FLIP");
        let mut right = mk("RIGHT", Vector3::new(1e6, -2e6, 0.0), 359.5, neg_z);
        right.horizontal_alignment = TextHorizontalAlignment::Right;
        right.vertical_alignment = TextVerticalAlignment::Baseline;
        right.alignment_point = Some(Vector3::new(1e6, -2e6, 0.0));
        src.add_entity(acadrust::EntityType::Text(Box::new(right))).expect("add RIGHT");
        src.add_entity(acadrust::EntityType::Text(Box::new(mk("UP", Vector3::new(1e-6, 2e-6, 0.0), 30.0, Vector3::UNIT_Z)))).expect("add UP");
        src.add_entity(acadrust::EntityType::Text(Box::new(mk("TILT", Vector3::new(5.0, 50.0, 0.0), 10.0, Vector3::new(0.6, 0.0, 0.8))))).expect("add TILT");
        let mut br = acadrust::tables::BlockRecord::new("NEGBLK".to_owned());
        br.handle = src.allocate_handle();
        let br_handle = br.handle;
        src.block_records.add(br).expect("add block record");
        let mut inner = mk("INNER", Vector3::new(1.0, 2.0, 0.0), 10.0, neg_z);
        inner.common.owner_handle = br_handle;
        src.add_entity(acadrust::EntityType::Text(Box::new(inner))).expect("add INNER");
        let ins = acadrust::entities::Insert::new("NEGBLK", Vector3::new(100.0, 0.0, 0.0));
        src.add_entity(acadrust::EntityType::Insert(Box::new(ins))).expect("add insert");
        acadrust::DxfWriter::new(&src).write_to_file(&dir.join("negz.dxf")).expect("write negz.dxf");

        let opts = CompilerEvalOpts { workspace: Some(dir.clone()), ..CompilerEvalOpts::default() };
        let script = r#"
const doc = cad.open("negz.dxf", { layout: "Model", auto_rotate: false });
const dec = doc.decompile();
const texts = doc.texts();
doc.close();
return { code: dec.code, entities: dec.entities, loss: dec.loss_report, texts };
"#;
        let out = eval_cad_script(script, &opts).unwrap_or_else(|e| panic!("eval failed: {e}"));
        let res = &out["result"];
        let code = res["code"].as_str().expect("decompiled code").to_owned();
        let line = |needle: &str| code.lines().find(|l| l.contains(needle)).unwrap_or_else(|| panic!("no {needle}: {code}")).to_owned();
        let num_of = |l: &str, key: &str| -> f64 {
            let tail = &l[l.find(key).unwrap_or_else(|| panic!("no {key} in {l}")) + key.len()..];
            tail[..tail.find([',', ' ']).expect("number ends")].parse().expect("number")
        };
        let rot_of = |l: &str| num_of(l, "rotation: ");
        let close = |a: f64, b: f64| (a - b).abs() < 1e-7;

        let neg = line("\"NEG\"");
        assert!(neg.starts_with("d.text(-5, 30,") && neg.contains("upside_down: true") && !neg.contains("backward"), "{neg}");
        assert!(close(rot_of(&neg), 170.0), "{neg}");
        let flip = line("\"FLIP\"");
        assert!(flip.contains("backward: true") && !flip.contains("upside_down") && (num_of(&flip, "oblique_deg: ") - 15.0).abs() < 1e-6, "{flip}");
        assert!(close(rot_of(&flip), 180.0), "{flip}");
        let right = line("\"RIGHT\"");
        assert!(right.starts_with("d.text(-1000000, -2000000,") && right.contains("justify: \"R\""), "{right}");
        assert!(close(rot_of(&right), 180.5), "{right}");
        let up = line("\"UP\"");
        assert!(close(rot_of(&up), 30.0) && !up.contains("upside_down") && !up.contains("backward"), "{up}");
        let inner = line("b.text(");
        assert!(inner.starts_with("b.text(-1, 2,") && inner.contains("upside_down: true") && close(rot_of(&inner), 170.0), "{inner}");
        assert!(!code.contains("\"TILT\""), "a tilted TEXT must not be flattened: {code}");

        let loss = &res["loss"];
        assert_eq!(loss["lossy"], json!(true), "{loss}");
        assert_eq!(loss["skipped_by_type"]["Text(tilted_ocs)"], json!(1), "{loss}");
        assert_eq!(loss["skipped_count"], json!(1), "only the tilted text is lost: {loss}");

        let ents = res["entities"].as_array().expect("entities");
        let ent = |v: &str| ents.iter().find(|e| e["value"] == json!(v)).unwrap_or_else(|| panic!("no {v} in {ents:?}"));
        // The records reach Rust through the script VM, which hands JS numbers
        // back as JSON integers when they are integral (`-5`, not `-5.0`), so
        // coordinates are compared by value rather than by JSON representation.
        let nums = |v: &Value| -> Vec<f64> {
            v.as_array()
                .unwrap_or_else(|| panic!("number array expected: {v}"))
                .iter()
                .map(|n| n.as_f64().unwrap_or_else(|| panic!("number expected: {n}")))
                .collect()
        };
        assert_eq!(nums(&ent("NEG")["at"]), [-5.0, 30.0]);
        assert_eq!(nums(&ent("RIGHT")["at"]), [-1e6, -2e6], "a -Z anchor far from the origin keeps its plan-view x");
        assert_eq!(nums(&ent("UP")["at"]), [1e-6, 2e-6], "a +Z anchor near the origin is written as stored");
        assert!(close(ent("NEG")["rotation_deg"].as_f64().expect("deg"), 170.0) && ent("NEG")["upside_down"] == json!(true));
        assert!(ent("NEG").get("normal").is_none() && ent("NEG").get("backward").is_none());
        assert!(ent("FLIP")["backward"] == json!(true) && ent("FLIP").get("upside_down").is_none());
        assert!(close(ent("UP")["rotation_deg"].as_f64().expect("deg"), 30.0) && ent("UP").get("upside_down").is_none());
        assert_eq!(nums(&ent("TILT")["normal"]), [0.6, 0.0, 0.8]);
        assert!(close(ent("TILT")["rotation_deg"].as_f64().expect("deg"), 10.0));

        // Replay the code: every text keeps the plan-view angle the scene reported for the source.
        let replay = format!(
            "{code}\nd.save(\"replay.dxf\");\nconst doc = cad.open(\"replay.dxf\", {{ layout: \"Model\", auto_rotate: false }});\nconst texts = doc.texts();\ndoc.close();\nreturn {{ texts }};\n"
        );
        let again = eval_cad_script(&replay, &opts).unwrap_or_else(|e| panic!("replay failed: {e}\n{replay}"));
        let scene_rot = |texts: &Value, v: &str| -> Option<f64> {
            texts.as_array()?.iter().find(|t| t["text"] == json!(v))?["rotation"].as_f64()
        };
        for v in ["NEG", "FLIP", "RIGHT", "UP", "INNER"] {
            let (a, b) = (scene_rot(&res["texts"], v), scene_rot(&again["result"]["texts"], v));
            let (a, b) = (a.unwrap_or_else(|| panic!("source {v}")), b.unwrap_or_else(|| panic!("replay {v}")));
            let d = (a - b).rem_euclid(360.0);
            assert!(d.min(360.0 - d) < 1e-6, "{v}: source {a} vs replay {b}");
        }
        let doc = acadrust::DxfReader::from_file(&dir.join("replay.dxf")).expect("open replay").read().expect("read replay");
        let neg = doc
            .entities()
            .find_map(|e| match e {
                acadrust::EntityType::Text(t) if t.value == "NEG" => Some(t.clone()),
                _ => None,
            })
            .expect("NEG replayed");
        assert!(cad_kernel::transform::is_ocs_normal_standard_z(neg.normal), "{:?}", neg.normal);
        assert_eq!(neg.generation_flags & 6, 4);
        assert!(close(neg.rotation.to_degrees().rem_euclid(360.0), 170.0), "{}", neg.rotation.to_degrees());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn wrap_deg_keeps_mirrored_angles_within_one_turn() {
        use super::decompiler::{text_plan_pose, wrap_deg};
        use acadrust::types::Vector3;
        // `rem_euclid` rounds these up to exactly 360 or hands back -0.0; both are plan-view 0.
        for v in [180.0 - 180.00000000000003, -1e-300, -0.0, 0.0, 360.0, -360.0, -1e300] {
            let w = wrap_deg(v);
            assert_eq!(w.to_bits(), 0f64.to_bits(), "{v} -> {w}");
        }
        for (v, want) in [(725.0, 5.0), (-90.0, 270.0), (359.5, 359.5), (180.5, 180.5), (-5.684341886080802e-14, 359.99999999999994)] {
            assert_eq!(wrap_deg(v), want, "{v}");
        }
        assert!(wrap_deg(f64::NAN).is_nan() && wrap_deg(f64::INFINITY).is_nan());
        // A -Z text a hair either side of 180° reads at plan-view ~0, never 360.
        // `deg.to_radians()` is the first use of `deg`, so the array is typed
        // explicitly: an untyped `{float}` literal cannot resolve the method (E0689).
        for deg in [180.00000000000003_f64, 180.00000000000006, 179.99999999999997, 540.0000000000001] {
            let mut t = acadrust::Text::with_value("A", Vector3::new(5.0, 30.0, 0.0)).with_height(2.0);
            t.rotation = deg.to_radians();
            t.normal = Vector3::new(0.0, 0.0, -1.0);
            let p = text_plan_pose(&t).expect("-Z text");
            assert!((0.0..360.0).contains(&p.rotation_deg), "{deg}: {p:?}");
            assert!(p.rotation_deg.min(360.0 - p.rotation_deg) < 1e-9, "{deg}: {p:?}");
        }
    }

    #[test]
    fn tilted_text_and_mtext_are_refused_once_and_mirrored_angles_stay_below_360() {
        fn g(code: u16, value: impl std::fmt::Display) -> String {
            format!("{code}\n{value}\n")
        }
        fn text(value: &str, x: f64, y: f64, rot: &str, n: [f64; 3], extra: &str) -> String {
            [g(0, "TEXT"), g(8, "T"), g(10, x), g(20, y), g(30, 0), g(40, 2), g(1, value), g(50, rot), extra.to_owned(), g(210, n[0]), g(220, n[1]), g(230, n[2])].concat()
        }
        fn mtext(value: &str, x: f64, y: f64, n: [f64; 3], extra: &str) -> String {
            [g(0, "MTEXT"), g(8, "T"), g(10, x), g(20, y), g(30, 0), g(40, 2), g(41, 20), g(1, value), extra.to_owned(), g(210, n[0]), g(220, n[1]), g(230, n[2])].concat()
        }
        let dir = std::env::temp_dir().join(format!("cadpeek_text_tilted_once_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let (tilt, neg, up) = ([0.6, 0.0, 0.8], [0.0, 0.0, -1.0], [0.0, 0.0, 1.0]);
        // Written by hand so the tilted MTEXT normals and the angle one ulp past
        // 180° reach the reader exactly as an AutoCAD DXF would carry them.
        // TILTWF / MTILT / BMTILT also carry a width factor / line spacing that
        // `d.text` / `d.mtext` would refuse: with the entity refused, those must
        // not be counted a second time as TEXT_FORMAT / MTEXT_LAYOUT.
        let blocks = [
            g(0, "SECTION"), g(2, "BLOCKS"),
            g(0, "BLOCK"), g(8, "0"), g(2, "TBLK"), g(70, 0), g(10, 0), g(20, 0), g(30, 0), g(3, "TBLK"),
            text("BKEEP", 1.0, 2.0, "0", up, ""),
            mtext("BMTILT", 1.0, 5.0, tilt, &g(44, 9)),
            g(0, "ENDBLK"), g(8, "0"), g(0, "ENDSEC"),
        ]
        .concat();
        let entities = [
            g(0, "SECTION"), g(2, "ENTITIES"),
            text("EDGE", 5.0, 40.0, "180.00000000000003", neg, ""),
            text("TILTWF", 5.0, 50.0, "10", tilt, &g(41, 250)),
            mtext("MTILT", 5.0, 60.0, tilt, &g(44, 9)),
            mtext("MNEG", 5.0, 70.0, neg, ""),
            mtext("MUP", 5.0, 80.0, up, ""),
            g(0, "INSERT"), g(8, "0"), g(2, "TBLK"), g(10, 100), g(20, 0), g(30, 0),
            g(0, "ENDSEC"), g(0, "EOF"),
        ]
        .concat();
        std::fs::write(dir.join("tilted.dxf"), blocks + &entities).expect("write tilted.dxf");

        let opts = CompilerEvalOpts { workspace: Some(dir.clone()), ..CompilerEvalOpts::default() };
        let script = r#"
const doc = cad.open("tilted.dxf", { layout: "Model", auto_rotate: false });
const dec = doc.decompile();
const texts = doc.texts();
doc.close();
return { code: dec.code, entities: dec.entities, loss: dec.loss_report, texts };
"#;
        let out = eval_cad_script(script, &opts).unwrap_or_else(|e| panic!("eval failed: {e}"));
        let res = &out["result"];
        let code = res["code"].as_str().expect("decompiled code").to_owned();
        let loss = &res["loss"];
        assert_eq!(loss["skipped_by_type"], json!({ "Text(tilted_ocs)": 1, "MText(tilted_ocs)": 2 }), "{loss}");
        assert_eq!(loss["skipped_count"], json!(3), "each tilted entity is counted once: {loss}");
        assert_eq!(loss["lossy"], json!(true), "{loss}");
        assert_eq!(loss["emitted_entity_count"], json!(4), "EDGE, MNEG, MUP and the insert: {loss}");
        assert_eq!(loss["emitted_block_count"], json!(1), "{loss}");
        for gone in ["\"TILTWF\"", "\"MTILT\"", "\"BMTILT\"", "width_factor", "line_spacing"] {
            assert!(!code.contains(gone), "{gone} must not be written: {code}");
        }
        for kept in ["b.text(1, 2, \"BKEEP\"", "d.mtext(5, 70, \"MNEG\"", "d.mtext(5, 80, \"MUP\""] {
            assert!(code.contains(kept), "{kept} missing: {code}");
        }
        let edge = code.lines().find(|l| l.contains("\"EDGE\"")).unwrap_or_else(|| panic!("no EDGE: {code}"));
        assert!(edge.starts_with("d.text(-5, 40,") && edge.contains("rotation: 0,") && edge.contains("upside_down: true"), "{edge}");

        let ents = res["entities"].as_array().expect("entities");
        let ent = |v: &str| ents.iter().find(|e| e["value"] == json!(v)).unwrap_or_else(|| panic!("no {v} in {ents:?}"));
        let nums = |v: &Value| -> Vec<f64> {
            v.as_array()
                .unwrap_or_else(|| panic!("number array expected: {v}"))
                .iter()
                .map(|n| n.as_f64().unwrap_or_else(|| panic!("number expected: {n}")))
                .collect()
        };
        assert_eq!(ent("EDGE")["rotation_deg"].as_f64(), Some(0.0), "{}", ent("EDGE"));
        assert_eq!(nums(&ent("TILTWF")["normal"]), [0.6, 0.0, 0.8]);
        assert_eq!(nums(&ent("MTILT")["normal"]), [0.6, 0.0, 0.8]);
        for v in ["EDGE", "MNEG", "MUP"] {
            assert!(ent(v).get("normal").is_none(), "{v} is in plan view: {}", ent(v));
        }

        // Replay: EDGE keeps the plan-view angle the scene reported for the source.
        let replay = format!(
            "{code}\nd.save(\"replay.dxf\");\nconst doc = cad.open(\"replay.dxf\", {{ layout: \"Model\", auto_rotate: false }});\nconst texts = doc.texts();\ndoc.close();\nreturn {{ texts }};\n"
        );
        let again = eval_cad_script(&replay, &opts).unwrap_or_else(|e| panic!("replay failed: {e}\n{replay}"));
        let scene_rot = |texts: &Value, v: &str| -> Option<f64> {
            texts.as_array()?.iter().find(|t| t["text"] == json!(v))?["rotation"].as_f64()
        };
        let (a, b) = (scene_rot(&res["texts"], "EDGE").expect("source EDGE"), scene_rot(&again["result"]["texts"], "EDGE").expect("replay EDGE"));
        let d = (a - b).rem_euclid(360.0);
        assert!(d.min(360.0 - d) < 1e-9, "EDGE: source {a} vs replay {b}");
        for v in ["TILTWF", "MTILT", "BMTILT"] {
            assert!(scene_rot(&again["result"]["texts"], v).is_none(), "{v} must not be replayed flattened");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn mtext_attachment_and_line_spacing_are_written_and_round_trip() {
        let dir = std::env::temp_dir().join(format!("cadpeek_mtext_layout_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let opts = CompilerEvalOpts { workspace: Some(dir.clone()), ..CompilerEvalOpts::default() };
        let script = r#"
const d = new cad.Drawing({ units: "mm" });
d.mtext(50, 0, "BOTTOMRIGHT", { height: 5, width: 40, attach: "bottom_right" });
d.mtext(50, 30, "TWO\nLINES", { height: 5, width: 40, line_spacing: 2 });
d.mtext(50, 60, "MID", { height: 5, width: 40, attach: "middle_center", line_spacing: 0.5 });
d.mtext(50, 90, "PLAIN", { height: 5, width: 40, attach: "top_left" });
d.block("TAG", (b) => { b.mtext(0, 0, "IN", { height: 2, width: 10, attach: "top_right" }); });
d.insert("TAG", 0, 0);
d.save("mtextlayout.dxf");
const doc = cad.open("mtextlayout.dxf", { layout: "Model", auto_rotate: false });
const dec = doc.decompile();
doc.close();
return { code: dec.code, lossy: dec.loss_report.lossy };
"#;
        let out = eval_cad_script(script, &opts).unwrap_or_else(|e| panic!("eval failed: {e}"));
        let path = dir.join("mtextlayout.dxf");
        let doc = acadrust::DxfReader::from_file(&path).expect("open dxf").read().expect("read dxf");
        let layout = |value: &str| {
            doc.entities()
                .find_map(|e| match e {
                    acadrust::EntityType::MText(m) if m.value.starts_with(value) => {
                        Some((m.attachment_point as i16, m.line_spacing_factor))
                    }
                    _ => None,
                })
                .unwrap_or_else(|| panic!("no MTEXT {value}"))
        };
        assert_eq!(layout("BOTTOMRIGHT"), (9, 1.0));
        assert_eq!(layout("TWO"), (1, 2.0));
        assert_eq!(layout("MID"), (5, 0.5));
        assert_eq!(layout("PLAIN"), (1, 1.0));

        let code = out["result"]["code"].as_str().expect("decompiled code").to_owned();
        let line = |needle: &str| code.lines().find(|l| l.contains(needle)).unwrap_or_else(|| panic!("no {needle}: {code}"));
        assert!(line("\"BOTTOMRIGHT\"").contains(r#"attach: "bottom_right""#), "{code}");
        assert!(line("LINES").contains("line_spacing: 2"), "{code}");
        assert!(line("\"MID\"").contains(r#"attach: "middle_center", line_spacing: 0.5"#), "{code}");
        let plain = line("\"PLAIN\"");
        assert!(!plain.contains("attach") && !plain.contains("line_spacing"), "{code}");
        assert!(line("b.mtext(").contains(r#"attach: "top_right""#), "{code}");
        assert_eq!(out["result"]["lossy"], json!(false));
        let replay = format!(
            "{code}\nd.save(\"replay.dxf\");\nconst doc = cad.open(\"replay.dxf\", {{ layout: \"Model\", auto_rotate: false }});\nconst dec = doc.decompile();\ndoc.close();\nreturn dec.code;\n"
        );
        let again = eval_cad_script(&replay, &opts).unwrap_or_else(|e| panic!("replay failed: {e}\n{replay}"));
        assert_eq!(again["result"].as_str(), Some(code.as_str()), "the round trip must give the same code");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn mtext_layout_rejects_bad_values_and_counts_what_it_cannot_write() {
        let opts = CompilerEvalOpts::default();
        for (bad, msg) in [
            ("attach: \"left\"", "mtext attach must be one of top_left"),
            ("attach: 7", "mtext attach must be one of top_left"),
            ("line_spacing: 0.1", "mtext line_spacing must be a finite number in [0.25, 4]"),
            ("line_spacing: 5", "mtext line_spacing must be a finite number in [0.25, 4]"),
        ] {
            let script = format!("const d = new cad.Drawing({{ units: \"mm\" }});\nd.mtext(0, 0, \"A\", {{ {bad} }});\nreturn true;\n");
            let err = eval_cad_script(&script, &opts).expect_err(bad).to_string();
            assert!(err.contains(msg), "{bad}: {err}");
        }
        let dir = std::env::temp_dir().join(format!("cadpeek_mtext_layout_json_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let ok = json!({"units": "mm", "entities": [{"type": "mtext", "at": [0, 0], "value": "A", "height": 2.5, "width": 10, "attach": "bottom_center", "line_spacing": 1.5}]});
        crate::drawing::create(&ok, dir.join("ok.dxf").to_str().expect("utf-8 path")).expect("create with mtext layout");
        let bad = json!({"units": "mm", "entities": [{"type": "mtext", "at": [0, 0], "value": "A", "height": 2.5, "width": 10, "attach": "centre"}]});
        let err = crate::drawing::create(&bad, dir.join("bad.dxf").to_str().expect("utf-8 path")).expect_err("unknown attach");
        assert!(err.contains("mtext attach must be one of"), "{err}");

        // A line spacing `d.mtext` refuses is left off and counted, not dropped silently.
        let mut doc = acadrust::CadDocument::new();
        let mut m = acadrust::entities::MText::with_value("Z", acadrust::types::Vector3::new(0.0, 0.0, 0.0)).with_height(2.5);
        m.line_spacing_factor = 9.0;
        doc.add_entity(acadrust::EntityType::MText(Box::new(m))).expect("add mtext");
        let src = dir.join("spaced.dxf");
        acadrust::DxfWriter::new(&doc).write_to_file(&src).expect("write dxf");
        let script = format!(
            "const doc = cad.open({}, {{ layout: \"Model\", auto_rotate: false }});\nconst dec = doc.decompile();\ndoc.close();\nreturn {{ code: dec.code, loss: dec.loss_report }};\n",
            serde_json::to_string(src.to_str().expect("utf-8 path")).expect("quote path")
        );
        let out = eval_cad_script(&script, &opts).unwrap_or_else(|e| panic!("eval failed: {e}"));
        let code = out["result"]["code"].as_str().expect("decompiled code");
        assert!(code.contains("\"Z\"") && !code.contains("line_spacing"), "{code}");
        assert_eq!(out["result"]["loss"]["skipped_by_type"]["MTEXT_LAYOUT"], json!(1), "{}", out["result"]["loss"]);
        assert_eq!(out["result"]["loss"]["lossy"], json!(true));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn mtext_line_spacing_range_ends_round_trip_and_one_step_beyond_is_counted() {
        let dir = std::env::temp_dir().join(format!("cadpeek_mtext_spacing_ends_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let opts = CompilerEvalOpts { workspace: Some(dir.clone()), ..CompilerEvalOpts::default() };
        let lo = cad_kernel::mtext::MTEXT_LINE_SPACING_FACTOR_MIN;
        let hi = cad_kernel::mtext::MTEXT_LINE_SPACING_FACTOR_MAX;
        // Decompile in memory, so one ulp beyond either end is held exactly (no DXF text rounding).
        let mut doc = acadrust::CadDocument::new();
        for (value, factor) in [("LO", lo), ("HI", hi), ("UNDER", lo.next_down()), ("OVER", hi.next_up())] {
            let mut m = acadrust::entities::MText::new();
            m.value = value.into();
            m.height = 2.5;
            m.rectangle_width = 30.0;
            m.line_spacing_factor = factor;
            doc.add_entity(acadrust::EntityType::MText(Box::new(m))).expect("add mtext");
        }
        let scene = crate::scene_ir::build_normalized_scene_with_opts(&doc, None, "Model", false, &[])
            .expect("scene");
        let out = super::decompiler::decompile_document_with_opts(
            &doc,
            &scene,
            "test",
            super::decompiler::DecompileOpts::default(),
        );
        let code = out["code"].as_str().expect("decompiled code").to_owned();
        let line = |v: &str| {
            let needle = format!("\"{v}\"");
            code.lines().find(|l| l.contains(&needle)).unwrap_or_else(|| panic!("no {v}: {code}")).to_owned()
        };
        // Both ends of the range are factors `d.mtext` takes, so they are written, not counted.
        assert!(line("LO").contains("line_spacing: 0.25"), "{code}");
        assert!(line("HI").contains("line_spacing: 4"), "{code}");
        // One ulp beyond either end is a factor `d.mtext` refuses: left off and counted.
        assert!(!line("UNDER").contains("line_spacing") && !line("OVER").contains("line_spacing"), "{code}");
        assert_eq!(out["loss_report"]["skipped_by_type"]["MTEXT_LAYOUT"], json!(2), "{}", out["loss_report"]);

        // The decompiled code replays: the writer takes both ends as given.
        let replay = format!("{code}\nd.save(\"replay.dxf\");\nreturn true;\n");
        eval_cad_script(&replay, &opts).unwrap_or_else(|e| panic!("replay failed: {e}\n{replay}"));
        let path = dir.join("replay.dxf");
        let again = acadrust::DxfReader::from_file(&path).expect("open dxf").read().expect("read dxf");
        let factor = |value: &str| {
            again
                .entities()
                .find_map(|e| match e {
                    acadrust::EntityType::MText(m) if m.value.starts_with(value) => Some(m.line_spacing_factor),
                    _ => None,
                })
                .unwrap_or_else(|| panic!("no MTEXT {value}"))
        };
        assert_eq!((factor("LO"), factor("HI")), (lo, hi));
        assert_eq!((factor("UNDER"), factor("OVER")), (1.0, 1.0));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn decompiler_counts_layer_linetypes_it_cannot_rebuild() {
        let mut doc = acadrust::CadDocument::new();
        let mut lt = acadrust::tables::LineType::new("TOO_LONG");
        for _ in 0..13 {
            lt.add_element(acadrust::tables::LineTypeElement { length: 1.0, complex: None });
        }
        doc.line_types.add(lt).expect("add linetype");
        // Tiny nonzero elements survive replay. Zero and overflowing patterns remain invalid.
        for (name, lengths) in [("TINY", vec![1e-20]), ("ZERO", vec![0.0]), ("HUGE", vec![1e308, -1e308])] {
            let mut lt = acadrust::tables::LineType::new(name);
            for length in lengths {
                lt.add_element(acadrust::tables::LineTypeElement { length, complex: None });
            }
            doc.line_types.add(lt).expect("add linetype");
        }
        let mut defs = Vec::new();
        let mut lost = 0usize;
        assert_eq!(decompiler::layer_linetype_opt(&doc, "Continuous", &mut defs, &mut lost), "");
        assert_eq!(decompiler::layer_linetype_opt(&doc, "TOO_LONG", &mut defs, &mut lost), "");
        assert_eq!(decompiler::layer_linetype_opt(&doc, "too_long", &mut defs, &mut lost), "");
        assert_eq!(decompiler::layer_linetype_opt(&doc, "MISSING", &mut defs, &mut lost), "");
        assert_eq!(decompiler::layer_linetype_opt(&doc, "ZERO", &mut defs, &mut lost), "");
        assert_eq!(decompiler::layer_linetype_opt(&doc, "HUGE", &mut defs, &mut lost), "");
        assert_eq!(lost, 5, "each layer that loses its linetype is counted");
        assert!(defs.iter().all(|(_, def)| def.is_empty()));
        assert_eq!(decompiler::layer_linetype_opt(&doc, "TINY", &mut defs, &mut lost), r#", linetype: "TINY""#);
        let (_, code) = defs.last().expect("tiny pattern definition");
        assert_eq!(code, &format!(r#"d.linetype("TINY", [{}]);"#, 1e-20_f64));
        assert_eq!(lost, 5);
    }

    #[test]
    fn decompile_radius_and_diameter_dimensions_round_trip_fields() {
        let rad = acadrust::entities::Dimension::Radius(
            acadrust::entities::DimensionRadius::new(
                acadrust::Vector3::new(10.0, 20.0, 0.0),
                acadrust::Vector3::new(15.0, 20.0, 0.0),
            ),
        );
        let dia = acadrust::entities::Dimension::Diameter(
            acadrust::entities::DimensionDiameter::new(
                acadrust::Vector3::new(40.0, 0.0, 0.0),
                acadrust::Vector3::new(20.0, 0.0, 0.0),
            ),
        );
        let mut entities_json = Vec::new();
        let mut code = String::new();
        assert_eq!(decompiler::decompile_dimension_entity(&rad, "1", "DIM", &decompiler_ext::ExtStyle { target: "d", color: Some(1), stroke: "" }, &mut entities_json, &mut code), Ok(()));
        assert_eq!(decompiler::decompile_dimension_entity(&dia, "2", "DIM", &decompiler_ext::ExtStyle { target: "d", color: None, stroke: "" }, &mut entities_json, &mut code), Ok(()));
        assert!(code.contains("mode: \"radius\""));
        assert!(code.contains("from: [10, 20], to: [15, 20]"));
        assert!(code.contains("color: 1"));
        assert!(code.contains("mode: \"diameter\""));
        assert!(code.contains("from: [30, 0], to: [40, 0]"));
        assert_eq!(entities_json[0]["color"], json!(1));
        assert!(entities_json[1].get("color").is_none());
    }

    #[test]
    fn decompiled_dimensions_keep_their_text_and_its_place_1260() {
        let up = acadrust::Vector3::UNIT_Z;
        let mut d = linear_dim_on(0.0, up);
        d.base_mut().set_text_override(Some("<> TYP".to_owned()));
        d.base_mut().text_middle_point = acadrust::Vector3::new(-5.0, 8.25, 0.0);
        d.base_mut().text_user_positioned = true;
        let (res, ents, code) = decompile_one_dim(&d);
        assert_eq!(res, Ok(()), "{code}");
        assert!(code.contains(r#"text_override: "<> TYP", text_middle_point: [-5, 8.25]"#), "{code}");
        assert_eq!((&ents[0]["text_override"], &ents[0]["text_middle_point"]), (&json!("<> TYP"), &json!([-5.0, 8.25])), "{ents:?}");
        assert!(ents[0].get("style").is_none(), "{ents:?}");
        // DXF 11 is in the OCS: on a -Z plane its x is WCS -x, like the 50 angle.
        d.base_mut().normal = acadrust::Vector3::new(0.0, 0.0, -1.0);
        let (res, _, code) = decompile_one_dim(&d);
        assert_eq!(res, Ok(()), "{code}");
        assert!(code.contains("text_middle_point: [5, 8.25]"), "{code}");
        // A stored point counts even when the text was not placed by hand, and
        // so does the origin when it was.
        for (at, by_hand, js) in [((3.0, 4.0), false, "[3, 4]"), ((0.0, 0.0), true, "[0, 0]")] {
            let mut d = linear_dim_on(0.0, up);
            d.base_mut().text_middle_point = acadrust::Vector3::new(at.0, at.1, 0.0);
            d.base_mut().text_user_positioned = by_hand;
            let (_, _, code) = decompile_one_dim(&d);
            assert!(code.contains(&format!("text_middle_point: {js}")), "{code}");
        }
        // The measured text ("" or "<>") at its default place needs no option.
        for text in [None, Some(""), Some("<>")] {
            let mut d = linear_dim_on(0.0, up);
            d.base_mut().set_text_override(text.map(str::to_owned));
            d.base_mut().style_name = "standard".to_owned();
            let (res, ents, code) = decompile_one_dim(&d);
            assert_eq!(res, Ok(()), "{code}");
            assert!(!code.contains("text_override") && !code.contains("text_middle_point"), "{text:?}: {code}");
            assert!(["text_override", "text_middle_point", "style"].iter().all(|k| ents[0].get(*k).is_none()), "{ents:?}");
        }
        // Radial and angular dimensions carry the same options.
        let mut rad = acadrust::entities::DimensionRadius::new(
            acadrust::Vector3::new(10.0, 20.0, 0.0),
            acadrust::Vector3::new(15.0, 20.0, 0.0),
        );
        rad.base.set_text_override(Some("R-X".to_owned()));
        let mut ang = acadrust::entities::DimensionAngular3Pt::new(
            acadrust::Vector3::new(0.0, 0.0, 0.0),
            acadrust::Vector3::new(10.0, 0.0, 0.0),
            acadrust::Vector3::new(10.0, 10.0, 0.0),
        );
        ang.definition_point = acadrust::Vector3::new(8.0, 3.0, 0.0);
        ang.base.set_text_override(Some("45 DEG".to_owned()));
        for d in [acadrust::entities::Dimension::Radius(rad), acadrust::entities::Dimension::Angular3Pt(ang)] {
            let (res, _, code) = decompile_one_dim(&d);
            assert_eq!(res, Ok(()), "{code}");
            assert!(code.contains("text_override: \"R-X\"") || code.contains("text_override: \"45 DEG\""), "{code}");
        }
    }

    #[test]
    fn a_dimension_text_or_style_replay_cannot_rebuild_is_recorded_not_written_1260() {
        let mut d = linear_dim_on(0.0, acadrust::Vector3::UNIT_Z);
        d.base_mut().set_text_override(Some("A\nB".to_owned()));
        d.base_mut().style_name = "BIG".to_owned();
        let (res, ents, code) = decompile_one_dim(&d);
        // The geometry still replays; only the text and the style are lost.
        assert_eq!(res, Ok(()), "{code}");
        assert!(code.contains("mode: \"linear\"") && !code.contains("text_override") && !code.contains("BIG"), "{code}");
        assert_eq!((&ents[0]["text_override"], &ents[0]["style"]), (&json!("A\nB"), &json!("BIG")), "{ents:?}");
    }

    #[test]
    fn decompile_writes_a_dxf_dimension_text_and_its_place_1260() {
        fn g(code: u16, value: impl std::fmt::Display) -> String {
            format!("{code}\n{value}\n")
        }
        fn dim(layer: &str, extra: &str) -> String {
            [g(0, "DIMENSION"), g(8, layer), g(70, 0)].concat()
                + &[(10, [10.0, 5.0]), (13, [0.0, 0.0]), (14, [20.0, 0.0])]
                    .iter()
                    .map(|&(code, [x, y])| [g(code, x), g(code + 10, y), g(code + 20, 0)].concat())
                    .collect::<String>()
                + extra
        }
        let dir = std::env::temp_dir().join(format!("cadpeek_dim_text_1260_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let entities = [
            g(0, "SECTION"), g(2, "ENTITIES"),
            dim("KEEP", &[g(1, "ABC"), g(11, 10), g(21, 6), g(31, 0)].concat()),
            dim("PLAIN", ""),
            g(0, "ENDSEC"), g(0, "EOF"),
        ]
        .concat();
        std::fs::write(dir.join("dims.dxf"), entities).expect("write dims.dxf");
        let opts = CompilerEvalOpts { workspace: Some(dir.clone()), ..CompilerEvalOpts::default() };
        let script = r#"
const doc = cad.open("dims.dxf", { layout: "Model", auto_rotate: false });
const dec = doc.decompile();
doc.close();
return { code: dec.code, loss: dec.loss_report };
"#;
        let out = eval_cad_script(script, &opts).unwrap_or_else(|e| panic!("eval failed: {e}"));
        let (code, loss) = (out["result"]["code"].as_str().expect("code"), &out["result"]["loss"]);
        let keep = code.lines().find(|l| l.contains("layer: \"KEEP\"")).unwrap_or_else(|| panic!("no KEEP: {code}"));
        assert!(keep.contains("text_override: \"ABC\", text_middle_point: [10, 6]"), "{keep}");
        let plain = code.lines().find(|l| l.contains("layer: \"PLAIN\"")).unwrap_or_else(|| panic!("no PLAIN: {code}"));
        assert!(!plain.contains("text_override") && !plain.contains("text_middle_point"), "{plain}");
        // With no DIMSTYLE table both are on the imperial Standard (DIMTXT 0.18,
        // DIMDEC 4: "20.0000"), which `dimension_height` cannot give replay.
        assert_eq!(loss["skipped_by_type"], json!({ "DIMENSION_STYLE": 2 }), "{loss}");
        assert_eq!(loss["emitted_entity_count"], json!(2), "{loss}");
        assert_eq!(loss["lossy"], json!(true), "{loss}");
        assert!(code.starts_with("const d = new cad.Drawing({ units: \"mm\" });\n"), "{code}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn decompile_rebuilds_the_standard_dimension_style_replay_draws_alike_1260() {
        let dir = std::env::temp_dir().join(format!("cadpeek_dim_standard_1260_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let opts = CompilerEvalOpts { workspace: Some(dir.clone()), ..CompilerEvalOpts::default() };
        let decompile = |file: &str| format!(
            "const doc = cad.open({file:?}, {{ layout: \"Model\", auto_rotate: false }});\nconst dec = doc.decompile();\ndoc.close();\nreturn {{ code: dec.code, loss: dec.loss_report }};\n"
        );
        let source = format!(
            "const d = new cad.Drawing({{ units: \"mm\", dimension_height: 1.75 }});\nd.linearDim([0, 0], [20, 0], {{ offset: 5 }});\nd.alignedDim([0, 20], [20, 30], {{ offset: 5 }});\nd.save(\"std.dxf\");\n{}",
            decompile("std.dxf")
        );
        let out = eval_cad_script(&source, &opts).unwrap_or_else(|e| panic!("eval failed: {e}"));
        let (code, loss) = (out["result"]["code"].as_str().expect("code").to_owned(), &out["result"]["loss"]);
        // 1.75 is not the 20 / 24 replay would infer: only the option keeps it.
        assert!(code.starts_with("const d = new cad.Drawing({ units: \"mm\", dimension_height: 1.75 });\n"), "{code}");
        assert_eq!(loss["skipped_by_type"], json!({}), "{loss}");
        assert_eq!(loss["lossy"], json!(false), "{loss}");
        let replay = format!("{code}d.save(\"replay.dxf\");\n{}", decompile("replay.dxf"));
        let again = eval_cad_script(&replay, &opts).unwrap_or_else(|e| panic!("replay failed: {e}\n{replay}"));
        assert_eq!(again["result"]["code"].as_str(), Some(code.as_str()), "the round trip must give the same code");
        // A drawing without dimensions needs no option.
        let lines = format!("const d = new cad.Drawing({{ units: \"mm\", dimension_height: 1.75 }});\nd.line(0, 0, 20, 0);\nd.save(\"lines.dxf\");\n{}", decompile("lines.dxf"));
        let out = eval_cad_script(&lines, &opts).unwrap_or_else(|e| panic!("eval failed: {e}"));
        assert!(out["result"]["code"].as_str().expect("code").starts_with("const d = new cad.Drawing({ units: \"mm\" });\n"), "{out}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Linear dimension (0,0)-(-10,5) stored with OCS rotation `deg` on `normal`,
    /// its dimension line through (4.33, 7.5): the X mirror of (0,0)-(10,5) at 30°.
    fn linear_dim_on(deg: f64, normal: acadrust::Vector3) -> acadrust::entities::Dimension {
        let mut dl = acadrust::entities::DimensionLinear::new(
            acadrust::Vector3::new(0.0, 0.0, 0.0),
            acadrust::Vector3::new(-10.0, 5.0, 0.0),
        );
        dl.rotation = deg.to_radians();
        dl.definition_point = acadrust::Vector3::new(4.330127018922192, 7.500000000000002, 0.0);
        dl.base.normal = normal;
        acadrust::entities::Dimension::Linear(dl)
    }

    fn decompile_one_dim(d: &acadrust::entities::Dimension) -> (Result<(), &'static str>, Vec<Value>, String) {
        let (mut entities_json, mut code) = (Vec::new(), String::new());
        let style = decompiler_ext::ExtStyle { target: "d", color: None, stroke: "" };
        let res = decompiler::decompile_dimension_entity(d, "1", "DIM", &style, &mut entities_json, &mut code);
        (res, entities_json, code)
    }

    fn written_rotation_deg(code: &str) -> f64 {
        let tail = &code[code.find("rotation_deg: ").unwrap_or_else(|| panic!("no rotation_deg: {code}")) + 14..];
        tail[..tail.find(',').expect("number ends")].parse().expect("rotation_deg number")
    }

    #[test]
    fn minus_z_linear_dimension_writes_its_plan_view_angle() {
        let neg_z = acadrust::Vector3::new(0.0, 0.0, -1.0);
        let measure = |deg: f64| (-10.0 * deg.to_radians().cos() + 5.0 * deg.to_radians().sin()).abs();
        // DXF 50 is an OCS angle: θ = 30° on -Z runs along WCS 150°, measuring
        // |(-10,5)·(cos150°, sin150°)| = 11.1603, not the 6.1603 of WCS 30°.
        let (res, ents, code) = decompile_one_dim(&linear_dim_on(30.0, neg_z));
        assert_eq!(res, Ok(()), "{code}");
        let rot = written_rotation_deg(&code);
        assert!((rot - 150.0).abs() < 1e-9, "{code}");
        assert!((ents[0]["rotation_deg"].as_f64().expect("deg") - 150.0).abs() < 1e-9, "{ents:?}");
        assert!(ents[0].get("normal").is_none(), "{ents:?}");
        assert!((measure(rot) - 11.160254037844387).abs() < 1e-9, "{rot}");
        assert!(code.contains("from: [0, 0], to: [-10, 5]"), "defining points stay in WCS: {code}");
        // A non-unit -Z normal mirrors the same way.
        let (res, _, code) = decompile_one_dim(&linear_dim_on(30.0, acadrust::Vector3::new(0.0, 0.0, -2.0)));
        assert_eq!(res, Ok(()));
        assert!((written_rotation_deg(&code) - 150.0).abs() < 1e-9, "{code}");
        // Angles a hair either side of 180° wrap to plan-view ~0, never 360.
        for deg in [180.00000000000003_f64, 179.99999999999997] {
            let mut d = linear_dim_on(deg, neg_z);
            if let acadrust::entities::Dimension::Linear(dl) = &mut d {
                dl.second_point = acadrust::Vector3::new(-10.0, 0.0, 0.0);
                dl.definition_point = acadrust::Vector3::new(-10.0, 5.0, 0.0);
            }
            let (res, ents, code) = decompile_one_dim(&d);
            assert_eq!(res, Ok(()), "{deg}: {code}");
            let r = ents[0]["rotation_deg"].as_f64().expect("deg");
            assert!((0.0..360.0).contains(&r) && r.min(360.0 - r) < 1e-9, "{deg}: {r}");
        }
        // +Z keeps the stored angle.
        let (res, ents, code) = decompile_one_dim(&linear_dim_on(30.0, acadrust::Vector3::UNIT_Z));
        assert_eq!(res, Ok(()));
        assert!((written_rotation_deg(&code) - 30.0).abs() < 1e-9, "{code}");
        assert!((ents[0]["rotation_deg"].as_f64().expect("deg") - 30.0).abs() < 1e-9);
    }

    #[test]
    fn tilted_dimensions_are_refused_as_tilted_ocs_and_keep_their_normal() {
        let tilt = acadrust::Vector3::new(0.0, -0.6427876096865393, 0.766044443118978);
        let (res, ents, code) = decompile_one_dim(&linear_dim_on(30.0, tilt));
        assert_eq!(res, Err("Dimension(tilted_ocs)"));
        assert!(code.is_empty(), "a tilted dimension must not be flattened: {code}");
        assert_eq!(ents.len(), 1, "{ents:?}");
        assert_eq!(ents[0]["normal"], json!([tilt.x, tilt.y, tilt.z]));
        assert!((ents[0]["rotation_deg"].as_f64().expect("deg") - 30.0).abs() < 1e-9, "keeps the OCS angle: {ents:?}");
        let mut aligned = acadrust::entities::DimensionAligned::new(
            acadrust::Vector3::new(0.0, 0.0, 0.0),
            acadrust::Vector3::new(10.0, 0.0, 0.0),
        );
        aligned.definition_point = acadrust::Vector3::new(10.0, 5.0, 0.0);
        aligned.base.normal = tilt;
        let (res, ents, code) = decompile_one_dim(&acadrust::entities::Dimension::Aligned(aligned.clone()));
        assert_eq!(res, Err("Dimension(tilted_ocs)"));
        assert!(code.is_empty() && ents[0]["normal"] == json!([tilt.x, tilt.y, tilt.z]), "{code} {ents:?}");
        // The same aligned dimension on a -Z plane measures along its WCS points and is kept.
        aligned.base.normal = acadrust::Vector3::new(0.0, 0.0, -1.0);
        let (res, ents, code) = decompile_one_dim(&acadrust::entities::Dimension::Aligned(aligned));
        assert_eq!(res, Ok(()), "{code}");
        assert!(code.contains("mode: \"aligned\"") && ents[0].get("normal").is_none(), "{code}");
        // A degenerate plan-view dimension is still reported as unsupported, not tilted.
        let (res, _, code) = decompile_one_dim(&linear_dim_on(63.43494882292201, acadrust::Vector3::UNIT_Z));
        assert_eq!(res, Err("Dimension(unsupported)"), "{code}");
    }

    #[test]
    fn tilted_radial_and_angular_dimensions_are_refused_and_keep_their_normal() {
        let tilt = acadrust::Vector3::new(0.6, 0.0, 0.8);
        let mut rad = acadrust::entities::DimensionRadius::new(
            acadrust::Vector3::new(10.0, 20.0, 0.0),
            acadrust::Vector3::new(15.0, 20.0, 0.0),
        );
        let mut dia = acadrust::entities::DimensionDiameter::new(
            acadrust::Vector3::new(40.0, 0.0, 0.0),
            acadrust::Vector3::new(20.0, 0.0, 0.0),
        );
        let mut ang = acadrust::entities::DimensionAngular3Pt::new(
            acadrust::Vector3::new(0.0, 0.0, 0.0),
            acadrust::Vector3::new(10.0, 0.0, 0.0),
            acadrust::Vector3::new(10.0, 10.0, 0.0),
        );
        ang.definition_point = acadrust::Vector3::new(8.0, 3.0, 0.0);
        let mut degenerate = ang.clone();
        degenerate.definition_point = degenerate.angle_vertex;
        for (n, tilted) in [(tilt, true), (acadrust::Vector3::new(0.0, 0.0, 1.0), false), (acadrust::Vector3::new(0.0, 0.0, -1.0), false)] {
            rad.base.normal = n;
            dia.base.normal = n;
            ang.base.normal = n;
            for (d, subtype) in [
                (acadrust::entities::Dimension::Radius(rad.clone()), "radius"),
                (acadrust::entities::Dimension::Diameter(dia.clone()), "diameter"),
                (acadrust::entities::Dimension::Angular3Pt(ang.clone()), "angular"),
            ] {
                let (res, ents, code) = decompile_one_dim(&d);
                assert_eq!(ents.len(), 1, "{subtype} {n:?}: {ents:?}");
                assert_eq!(ents[0]["subtype"], json!(subtype), "{ents:?}");
                if tilted {
                    assert_eq!(res, Err("Dimension(tilted_ocs)"), "{subtype}: {code}");
                    assert!(code.is_empty(), "a tilted {subtype} dimension must not be flattened: {code}");
                    assert_eq!(ents[0]["normal"], json!([0.6, 0.0, 0.8]), "{subtype}: {ents:?}");
                } else {
                    // Radial and angular points are WCS: a +Z or -Z plane is written as stored.
                    assert_eq!(res, Ok(()), "{subtype} {n:?}: {code}");
                    assert!(code.contains(&format!("mode: \"{subtype}\"")), "{subtype}: {code}");
                    assert!(ents[0].get("normal").is_none(), "{subtype} is in plan view: {ents:?}");
                }
            }
        }
        // The tilted angular record keeps its stored points, and a tilted plane is
        // refused before a degenerate arc could read as merely unsupported.
        ang.base.normal = tilt;
        let (_, ents, _) = decompile_one_dim(&acadrust::entities::Dimension::Angular3Pt(ang));
        assert_eq!((&ents[0]["vertex"], &ents[0]["dim_line_point"]), (&json!([0.0, 0.0]), &json!([8.0, 3.0])), "{ents:?}");
        degenerate.base.normal = tilt;
        let (res, ents, code) = decompile_one_dim(&acadrust::entities::Dimension::Angular3Pt(degenerate.clone()));
        assert_eq!(res, Err("Dimension(tilted_ocs)"), "{code}");
        assert!(code.is_empty() && ents[0]["normal"] == json!([0.6, 0.0, 0.8]), "{code} {ents:?}");
        degenerate.base.normal = acadrust::Vector3::new(0.0, 0.0, 1.0);
        let (res, _, code) = decompile_one_dim(&acadrust::entities::Dimension::Angular3Pt(degenerate));
        assert_eq!(res, Err("Dimension(unsupported)"), "{code}");
    }

    /// #1305: a three-point angle replays with its arc point, so the reflex
    /// sector it measures is not folded back to the smaller angle.
    #[test]
    fn angular_dimension_decompiles_its_arc_point_not_only_the_radius() {
        for (arc, written) in [((-5.0, -5.0), "dim_line_point: [-5, -5]"), ((5.0, 5.0), "dim_line_point: [5, 5]")] {
            let mut ang = acadrust::entities::DimensionAngular3Pt::new(
                acadrust::Vector3::new(0.0, 0.0, 0.0),
                acadrust::Vector3::new(0.0, 10.0, 0.0),
                acadrust::Vector3::new(10.0, 0.0, 0.0),
            );
            ang.definition_point = acadrust::Vector3::new(arc.0, arc.1, 0.0);
            let (res, ents, code) = decompile_one_dim(&acadrust::entities::Dimension::Angular3Pt(ang));
            assert_eq!(res, Ok(()), "{code}");
            assert!(code.contains("mode: \"angular\"") && code.contains(written), "{code}");
            assert!(!code.contains("offset:"), "the radius alone loses the sector: {code}");
            assert_eq!(ents[0]["dim_line_point"], json!([arc.0, arc.1]), "{ents:?}");
        }
    }

    #[test]
    fn decompile_counts_tilted_dimensions_in_loss_report_and_keeps_their_normal() {
        fn g(code: u16, value: impl std::fmt::Display) -> String {
            format!("{code}\n{value}\n")
        }
        fn dim(layer: &str, kind: u8, pts: &[(u16, [f64; 2])], n: [f64; 3], extra: &str) -> String {
            let mut s = [g(0, "DIMENSION"), g(8, layer), g(70, kind)].concat();
            for &(code, [x, y]) in pts {
                s += &[g(code, x), g(code + 10, y), g(code + 20, 0)].concat();
            }
            s + extra + &[g(210, n[0]), g(220, n[1]), g(230, n[2])].concat()
        }
        let dir = std::env::temp_dir().join(format!("cadpeek_dim_tilted_e2e_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let (tilt, neg, up) = ([0.6, 0.0, 0.8], [0.0, 0.0, -1.0], [0.0, 0.0, 1.0]);
        // Written by hand so the 210 normals reach the reader as an AutoCAD DXF
        // carries them: 70 = 0 rotated, 4 radius, 5 three-point angular.
        let entities = [
            g(0, "SECTION"), g(2, "ENTITIES"),
            dim("LTILT", 0, &[(10, [10.0, 5.0]), (13, [0.0, 0.0]), (14, [10.0, 0.0])], tilt, &g(50, 30)),
            dim("LNEG", 0, &[(10, [4.330127018922192, 7.500000000000002]), (13, [0.0, 0.0]), (14, [-10.0, 5.0])], neg, &g(50, 30)),
            dim("RTILT", 4, &[(10, [10.0, 20.0]), (15, [15.0, 20.0])], tilt, &g(40, 2)),
            dim("ATILT", 5, &[(10, [8.0, 3.0]), (13, [10.0, 0.0]), (14, [10.0, 10.0]), (15, [0.0, 0.0])], tilt, ""),
            dim("RUP", 4, &[(10, [10.0, 20.0]), (15, [15.0, 20.0])], up, &g(40, 2)),
            g(0, "ENDSEC"), g(0, "EOF"),
        ]
        .concat();
        std::fs::write(dir.join("tilted_dims.dxf"), entities).expect("write tilted_dims.dxf");

        let opts = CompilerEvalOpts { workspace: Some(dir.clone()), ..CompilerEvalOpts::default() };
        let script = r#"
const doc = cad.open("tilted_dims.dxf", { layout: "Model", auto_rotate: false });
const dec = doc.decompile();
doc.close();
return { code: dec.code, entities: dec.entities, loss: dec.loss_report };
"#;
        let out = eval_cad_script(script, &opts).unwrap_or_else(|e| panic!("eval failed: {e}"));
        let res = &out["result"];
        let code = res["code"].as_str().expect("decompiled code").to_owned();
        let loss = &res["loss"];
        // LNEG and RUP replay, but on the imperial Standard a DXF with no
        // DIMSTYLE table reads as, which `dimension_height` cannot give replay.
        assert_eq!(loss["skipped_by_type"], json!({ "Dimension(tilted_ocs)": 3, "DIMENSION_STYLE": 2 }), "{loss}");
        assert_eq!(loss["skipped_by_type"]["Dimension(tilted_ocs)"], json!(3), "each tilted dimension is counted once: {loss}");
        assert_eq!(loss["skipped_count"], json!(5), "{loss}");
        assert_eq!(loss["emitted_entity_count"], json!(2), "LNEG and RUP: {loss}");
        assert_eq!(loss["lossy"], json!(true), "{loss}");
        for gone in ["LTILT", "RTILT", "ATILT"] {
            assert!(!code.contains(&format!("layer: \"{gone}\"")), "{gone} must not be flattened: {code}");
        }
        let neg_line = code.lines().find(|l| l.contains("layer: \"LNEG\"")).unwrap_or_else(|| panic!("no LNEG: {code}"));
        assert!(neg_line.contains("rotation_deg: 150,") && neg_line.contains("from: [0, 0], to: [-10, 5]"), "{neg_line}");
        assert!(code.contains("mode: \"radius\", layer: \"RUP\""), "{code}");

        let ents = res["entities"].as_array().expect("entities");
        let ent = |layer: &str| ents.iter().find(|e| e["layer"] == json!(layer)).unwrap_or_else(|| panic!("no {layer} in {ents:?}"));
        // Numbers come back through the script VM, so integral ones arrive as JSON integers.
        let nums = |v: &Value| -> Vec<f64> {
            v.as_array()
                .unwrap_or_else(|| panic!("number array expected: {v}"))
                .iter()
                .map(|n| n.as_f64().unwrap_or_else(|| panic!("number expected: {n}")))
                .collect()
        };
        for (layer, subtype) in [("LTILT", "linear"), ("RTILT", "radius"), ("ATILT", "angular")] {
            assert_eq!(ent(layer)["subtype"], json!(subtype), "{}", ent(layer));
            assert_eq!(nums(&ent(layer)["normal"]), [0.6, 0.0, 0.8], "{}", ent(layer));
        }
        assert!((ent("LTILT")["rotation_deg"].as_f64().expect("deg") - 30.0).abs() < 1e-9, "keeps the OCS angle: {}", ent("LTILT"));
        assert_eq!(nums(&ent("ATILT")["vertex"]), [0.0, 0.0]);
        assert!((ent("LNEG")["rotation_deg"].as_f64().expect("deg") - 150.0).abs() < 1e-9, "{}", ent("LNEG"));
        for layer in ["LNEG", "RUP"] {
            assert!(ent(layer).get("normal").is_none(), "{layer} is in plan view: {}", ent(layer));
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn host_tracks_and_releases_ir_entity_budget() {
        let mut host = CadCompilerHost::new(None, DEFAULT_MAX_OPEN_DOC_BYTES);
        let mut ir = ConstructionIr::new("mm");
        ir.cached_entities
            .insert("n1".to_owned(), vec![json!({ "type": "point" }); 10]);
        let res = host.register_ir_handle(ir).expect("register within budget");
        let HostReturn::Handle { handle_id, .. } = res else {
            panic!("expected handle");
        };
        assert_eq!(host.total_ir_entities, 10);
        assert!(host.release_ir(&handle_id));
        assert_eq!(host.total_ir_entities, 0);
    }

    #[test]
    fn linear_pattern_rejects_total_output_exceeding_max_instances() {
        let mut ir = ConstructionIr::new("mm");
        ir.add_node(IrNodeSpec {
            id: "seed".to_owned(),
            kind: construction_ir::IrNodeKind::Primitive,
            spec: json!({ "type": "point", "at": [0.0, 0.0] }),
            layer: Some("0".to_owned()),
            depends_on: Vec::new(),
            protected: false,
        })
        .expect("seed node should succeed");
        ir.cached_entities.insert(
            "seed".to_owned(),
            vec![json!({ "type": "point", "at": [0.0, 0.0] }); 200],
        );
        let err = ir
            .add_node(IrNodeSpec {
                id: "grid".to_owned(),
                kind: construction_ir::IrNodeKind::LinearPattern,
                spec: json!({ "source_node": "seed", "countX": 10, "countY": 10, "dx": 10.0, "dy": 10.0 }),
                layer: Some("0".to_owned()),
                depends_on: vec!["seed".to_owned()],
                protected: false,
            })
            .expect_err("200 * 10 * 10 exceeds MAX_PATTERN_INSTANCES");
        assert!(
            err.contains("COACH_IR_INVALID_PATTERN") && err.contains("20000"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn pr2_js_drafting_facade_entity_ref_tables_snaps_and_derive_round_trip() {
        let dir = std::env::temp_dir().join(format!("cadpeek_pr2_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let opts = CompilerEvalOpts {
            workspace: Some(dir.clone()),
            ..CompilerEvalOpts::default()
        };
        let script = r#"
const d = new cad.Drawing({ units: "mm", point_display_mode: 34, point_display_size: 2 });
d.linetype("DASHED_TEST", [12, -6], { description: "Dashed" })
  .dimStyle("ISO_TEST", { text_height: 25, arrow_size: 12, arrow_type: "closed_filled" })
  .textStyle("NOTE_TEST", { width_factor: 0.9 })
  .layer("AXIS", { color: 1, linetype: "DASHED_TEST" })
  .layer("ANNO", { color: 3 })
  .layout("A3", [420, 297], [{ center: [210, 148.5], size: [380, 250], view_center: [50, 50], view_height: 200 }]);

const l1 = d.addLine(0, 0, 100, 0, { layer: "AXIS" });
const l2 = d.addLine(0, 0, 0, 80, { layer: "AXIS" });
const c1 = d.addCircle(60, 40, 20);
d.point(l1.end(), { layer: "ANNO" });
d.text(cad.snap.intersection(l1, l2, { offset: [5, 5] }), "ORIGIN", { height: 10, style: "NOTE_TEST", layer: "ANNO" });
d.mtext(120, 80, "LINE1\nLINE2", { height: 8, width: 60, style: "NOTE_TEST", layer: "ANNO" });
d.wipeout([[10, 10], [30, 10], [30, 25], [10, 25]], { show_frame: false });
d.leader([[60, 60], [85, 85], [110, 85]], { style: "ISO_TEST" });
d.multileader([[60, 40]], [120, 50], "R20", { height: 8 });
d.table([150, 80], [["Item", "Qty"], ["Bolt", "8"]], { row_height: 12, column_widths: [30, 20] });
d.alignedDim([0, 0], [100, 0], { offset: -20, style: "ISO_TEST" });
d.radialDim(c1, { offset: 8, style: "ISO_TEST" });
d.diameterDim(c1, { parameter: 0.25, offset: 8, style: "ISO_TEST" });
d.angularDim([0, 0], [50, 0], [0, 50], { offset: 30, style: "ISO_TEST" });
d.fillet(l1, l2, 10, { picks: [[80, 0], [0, 60]] });
const saved = d.save("pr2.dxf");

const doc = cad.open("pr2.dxf", { layout: "Model", auto_rotate: false });
const edited = doc.beginEdit()
  .point(200, 10, { layer: "ANNO" })
  .set(doc.entities({ type: "MTEXT" })[0].handle, { text: "UPDATED\nTEXT" })
  .commit("pr2-edited.dxf");
doc.close();
return { saved, editedOk: edited.executed };
"#;
        let out = eval_cad_script(script, &opts).unwrap_or_else(|e| panic!("eval failed: {e}"));
        assert_eq!(out["ok"], json!(true));
        assert_eq!(out["result"]["saved"]["readback_verified"], json!(true));
        assert_eq!(out["result"]["editedOk"], json!(true));
        let loaded = crate::doc_loader::load_cad_doc(&dir.join("pr2.dxf"))
            .unwrap_or_else(|e| panic!("load pr2.dxf: {e}"));
        let ml = loaded
            .0
            .entities()
            .find_map(|e| match e {
                acadrust::EntityType::MultiLeader(ml) => Some(ml),
                _ => None,
            })
            .expect("multileader missing from pr2.dxf");
        assert!(
            ml.style_handle.is_some_and(|h| !h.is_null()),
            "multileader style_handle must reference ACAD_MLEADERSTYLE"
        );
        assert!(
            ml.text_style_handle.is_some_and(|h| !h.is_null()),
            "multileader text_style_handle must reference Standard text style"
        );
        assert!(
            ml.context.text_style_handle.is_some_and(|h| !h.is_null()),
            "multileader context.text_style_handle must reference Standard text style"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn snap_expr_overload_dispatch_line_circle_arc_insert() {
        let dir = std::env::temp_dir().join(format!("cadpeek_snap_dispatch_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let opts = CompilerEvalOpts {
            workspace: Some(dir.clone()),
            ..CompilerEvalOpts::default()
        };
        let script = r#"
const d = new cad.Drawing({ units: "mm" });
d.block("PIN", function (b) { b.circle(0, 0, 2); });
const l1 = d.addLine(0, 0, 100, 0);
const l2 = d.addLine(0, 0, 0, 80);
const c1 = d.addCircle(50, 40, 10);

d.line(l1.mid(), l2.end(), { layer: "SNAP_LINE" });
d.addLine(cad.snap.midpoint(l1), cad.snap.endpoint(l2, { end: "start" }), { layer: "SNAP_ADDLINE" });
d.line(l1.mid(), cad.snap.tangent(c1, { near: [60, 40] }), { layer: "SNAP_CHAIN" });
d.line({ from: l1.start(), to: l2.end(), layer: "SPEC_LINE" });
d.circle(l1.mid(), 6, { layer: "SNAP_CIRCLE" });
d.addCircle(cad.snap.center(c1), 4, { layer: "SNAP_ADDCIRCLE" });
d.arc(l2.mid(), 8, 0, 90, { layer: "SNAP_ARC" });
d.insert("PIN", l1.mid(), { layer: "SNAP_INSERT" });

let badCaught = false;
try {
  d.line({ foo: 1 });
} catch (err) {
  badCaught = err && err.code === "COACH_INVALID_POINT";
}
const saved = d.save("snap-dispatch.dxf");
return { saved, badCaught };
"#;
        let out = eval_cad_script(script, &opts).unwrap_or_else(|e| panic!("eval failed: {e}"));
        assert_eq!(out["ok"], json!(true));
        assert_eq!(out["result"]["badCaught"], json!(true));
        assert_eq!(out["result"]["saved"]["readback_verified"], json!(true));
        let loaded = crate::doc_loader::load_cad_doc(&dir.join("snap-dispatch.dxf"))
            .unwrap_or_else(|e| panic!("load snap-dispatch.dxf: {e}"));
        let find_line = |layer: &str| {
            loaded
                .0
                .entities()
                .find_map(|e| match e {
                    acadrust::EntityType::Line(l) if l.common.layer == layer => Some(l),
                    _ => None,
                })
                .unwrap_or_else(|| panic!("missing line on layer {layer}"))
        };
        let snap_line = find_line("SNAP_LINE");
        assert!((snap_line.start.x - 50.0).abs() < 1e-6 && snap_line.start.y.abs() < 1e-6);
        assert!(snap_line.end.x.abs() < 1e-6 && (snap_line.end.y - 80.0).abs() < 1e-6);
        let snap_add = find_line("SNAP_ADDLINE");
        assert!((snap_add.start.x - 50.0).abs() < 1e-6 && snap_add.end.x.abs() < 1e-6);
        let snap_chain = find_line("SNAP_CHAIN");
        assert!((snap_chain.start.x - 50.0).abs() < 1e-6 && snap_chain.start.y.abs() < 1e-6);
        let dx = snap_chain.end.x - 50.0;
        let dy = snap_chain.end.y - 40.0;
        assert!(((dx * dx + dy * dy).sqrt() - 10.0).abs() < 1e-4, "end must lie on c1");
        let spec_line = find_line("SPEC_LINE");
        assert!(spec_line.start.x.abs() < 1e-6 && (spec_line.end.y - 80.0).abs() < 1e-6);
        let circle = loaded
            .0
            .entities()
            .find_map(|e| match e {
                acadrust::EntityType::Circle(c) if c.common.layer == "SNAP_CIRCLE" => Some(c),
                _ => None,
            })
            .expect("missing SNAP_CIRCLE");
        assert!((circle.center.x - 50.0).abs() < 1e-6 && circle.center.y.abs() < 1e-6);
        let add_circle = loaded
            .0
            .entities()
            .find_map(|e| match e {
                acadrust::EntityType::Circle(c) if c.common.layer == "SNAP_ADDCIRCLE" => Some(c),
                _ => None,
            })
            .expect("missing SNAP_ADDCIRCLE");
        assert!((add_circle.center.x - 50.0).abs() < 1e-6 && (add_circle.center.y - 40.0).abs() < 1e-6);
        let arc = loaded
            .0
            .entities()
            .find_map(|e| match e {
                acadrust::EntityType::Arc(a) if a.common.layer == "SNAP_ARC" => Some(a),
                _ => None,
            })
            .expect("missing SNAP_ARC");
        assert!(arc.center.x.abs() < 1e-6 && (arc.center.y - 40.0).abs() < 1e-6);
        let ins = loaded
            .0
            .entities()
            .find_map(|e| match e {
                acadrust::EntityType::Insert(i) if i.common.layer == "SNAP_INSERT" => Some(i),
                _ => None,
            })
            .expect("missing SNAP_INSERT");
        assert!((ins.insert_point.x - 50.0).abs() < 1e-6 && ins.insert_point.y.abs() < 1e-6);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn nested_snap_expr_base_near_and_depth_bound() {
        let dir = std::env::temp_dir().join(format!("cadpeek_nested_snap_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let opts = CompilerEvalOpts {
            workspace: Some(dir.clone()),
            ..CompilerEvalOpts::default()
        };
        let script = r#"
const d = new cad.Drawing({ units: "mm" });
const baseLine = d.addLine(0, 0, 100, 0);
const sideLine = d.addLine(0, 0, 0, 80);
const refCircle = d.addCircle(50, 40, 10);

d.line(baseLine.mid(), cad.snap.tangent(refCircle, baseLine.mid(), { near: sideLine.end() }), { layer: "NEST_TAN" });
d.point(cad.snap.perpendicular(sideLine, refCircle.center()), { layer: "NEST_PERP" });
d.point(cad.snap.nearest(baseLine, refCircle.center()), { layer: "NEST_NEAREST" });
d.point(cad.snap.endpoint(baseLine, { near: sideLine.end() }), { layer: "NEST_END" });

let badNearest = false;
try {
  cad.snap.nearest(baseLine, "bad");
} catch (err) {
  badNearest = err && err.code === "COACH_INVALID_POINT";
}
const saved = d.save("nested-snap.dxf");
return { saved, badNearest };
"#;
        let out = eval_cad_script(script, &opts).unwrap_or_else(|e| panic!("eval failed: {e}"));
        assert_eq!(out["ok"], json!(true));
        assert_eq!(out["result"]["badNearest"], json!(true));
        assert_eq!(out["result"]["saved"]["readback_verified"], json!(true));
        let loaded = crate::doc_loader::load_cad_doc(&dir.join("nested-snap.dxf"))
            .unwrap_or_else(|e| panic!("load nested-snap.dxf: {e}"));
        let tan = loaded
            .0
            .entities()
            .find_map(|e| match e {
                acadrust::EntityType::Line(l) if l.common.layer == "NEST_TAN" => Some(l),
                _ => None,
            })
            .expect("missing NEST_TAN");
        let vx = tan.end.x - tan.start.x;
        let vy = tan.end.y - tan.start.y;
        let rx = tan.end.x - 50.0;
        let ry = tan.end.y - 40.0;
        assert!(((rx * rx + ry * ry).sqrt() - 10.0).abs() < 1e-4, "must lie on circle");
        assert!((vx * rx + vy * ry).abs() < 1e-3, "tangent must be orthogonal to radius");
        assert!(tan.end.x < 50.0, "near sideLine.end()=(0,80) must select left tangent");
        let find_pt = |layer: &str| {
            loaded
                .0
                .entities()
                .find_map(|e| match e {
                    acadrust::EntityType::Point(p) if p.common.layer == layer => Some(p),
                    _ => None,
                })
                .unwrap_or_else(|| panic!("missing point on {layer}"))
        };
        let perp = find_pt("NEST_PERP");
        assert!(perp.location.x.abs() < 1e-6 && (perp.location.y - 40.0).abs() < 1e-6);
        let near = find_pt("NEST_NEAREST");
        assert!((near.location.x - 50.0).abs() < 1e-6 && near.location.y.abs() < 1e-6);
        let end = find_pt("NEST_END");
        assert!(end.location.x.abs() < 1e-6 && end.location.y.abs() < 1e-6);

        // Over-deep nesting must fail cleanly with SNAP_DEPTH_EXCEEDED rather than overflowing stack.
        let deep_script = "const d = new cad.Drawing({ units: 'mm' }); const l = d.addLine(0,0,10,0); let e = [0,0]; for (let i = 0; i < 66; i++) e = { snap: 'perpendicular', of: l.id, base: e }; d.point(e); return d.save('deep.dxf');";
        let deep_err = eval_cad_script(deep_script, &opts).unwrap_err().to_string();
        assert!(
            deep_err.contains("SNAP_DEPTH_EXCEEDED"),
            "expected SNAP_DEPTH_EXCEEDED, got: {deep_err}"
        );

        // Unknown field inside nested snap must still surface deny_unknown_fields error.
        let unk_script = "const d = new cad.Drawing({ units: 'mm' }); const l = d.addLine(0,0,10,0); d.point({ snap: 'nearest', of: l.id, near: { snap: 'midpoint', of: l.id, bogus_field: 1 } }); return d.save('unk.dxf');";
        let unk_err = eval_cad_script(unk_script, &opts).unwrap_err().to_string();
        assert!(
            unk_err.contains("unknown field") && unk_err.contains("bogus_field"),
            "expected deny_unknown_fields error, got: {unk_err}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn pr3_elliptic_arcs_c2_closed_spline_fit_and_rational_nurbs_circle_round_trip() {
        let dir = std::env::temp_dir().join(format!("cadpeek_pr3_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let opts = CompilerEvalOpts {
            workspace: Some(dir.clone()),
            ..CompilerEvalOpts::default()
        };
        let s = std::f64::consts::FRAC_1_SQRT_2;
        let script = format!(
            r#"
const d = new cad.Drawing({{ units: "mm" }});
// 1. Elliptic arc (major=100, minor=50, non-axis geometric angles 30..135 deg)
d.ellipse([0, 0], 100, 50, {{ startAngleDeg: 30, endAngleDeg: 135, layer: "EL" }});
// 2. Closed C2 periodic splineFit (must materialize as Scenario 1 clamped NURBS, empty fit_points)
d.splineFit([[0, 0], [100, 0], [100, 100], [0, 100]], {{ closed: true, parameterization: "chord", layer: "SP" }});
// 3. Exact rational degree-2 NURBS circle (radius=10, 9 control points)
const w = {s:.16};
d.splineControl(
  [[10,0],[10,10],[0,10],[-10,10],[-10,0],[-10,-10],[0,-10],[10,-10],[10,0]],
  {{
    degree: 2,
    knots: [0,0,0, 1,1, 2,2, 3,3, 4,4,4],
    weights: [1, w, 1, w, 1, w, 1, w, 1],
    closed: true,
    layer: "NR",
  }}
);
const rDxf = d.save("pr3.dxf");

const d2 = new cad.Drawing({{ units: "mm" }});
d2.ellipse([0, 0], [100, 0], 0.5, {{ startAngleDeg: 30, endAngleDeg: 135 }});
d2.splineFit([[0, 0], [100, 0], [100, 100], [0, 100]], {{ closed: true }});
d2.splineControl(
  [[10,0],[10,10],[0,10],[-10,10],[-10,0],[-10,-10],[0,-10],[10,-10],[10,0]],
  {{
    degree: 2,
    knots: [0,0,0, 1,1, 2,2, 3,3, 4,4,4],
    weights: [1, w, 1, w, 1, w, 1, w, 1],
    closed: true,
  }}
);
const rDwg = d2.save("pr3.dwg");
return {{ rDxf, rDwg }};
"#
        );
        let out = eval_cad_script(&script, &opts).unwrap_or_else(|e| panic!("eval failed: {e}"));
        assert_eq!(out["result"]["rDxf"]["readback_verified"], json!(true));
        assert_eq!(out["result"]["rDwg"]["readback_verified"], json!(true));

        // Verify exact C2 Scenario 1 materialization and elliptic-arc endpoint angle on readback.
        for file in ["pr3.dxf", "pr3.dwg"] {
            let loaded = crate::doc_loader::load_cad_doc(&dir.join(file))
                .unwrap_or_else(|e| panic!("load {file}: {e}"));
            let mut saw_ell = false;
            let mut saw_fit = false;
            let mut saw_rat = false;
            for ent in loaded.0.entities() {
                match ent {
                    acadrust::EntityType::Ellipse(el) => {
                        let t0 = el.start_parameter;
                        let t1 = el.end_parameter;
                        let p0x = el.center.x + el.major_axis.x * t0.cos() - el.major_axis.y * el.minor_axis_ratio * t0.sin();
                        let p0y = el.center.y + el.major_axis.y * t0.cos() + el.major_axis.x * el.minor_axis_ratio * t0.sin();
                        let p1x = el.center.x + el.major_axis.x * t1.cos() - el.major_axis.y * el.minor_axis_ratio * t1.sin();
                        let p1y = el.center.y + el.major_axis.y * t1.cos() + el.major_axis.x * el.minor_axis_ratio * t1.sin();
                        let deg0 = p0y.atan2(p0x).to_degrees().rem_euclid(360.0);
                        let deg1 = p1y.atan2(p1x).to_degrees().rem_euclid(360.0);
                        assert!((deg0 - 30.0).abs() < 1e-8 && (deg1 - 135.0).abs() < 1e-8, "{file}: {deg0}, {deg1}");
                        saw_ell = true;
                    }
                    acadrust::EntityType::Spline(sp) if sp.degree == 3 => {
                        assert!(sp.fit_points.is_empty(), "{file}: fit_points must stay empty");
                        assert!(sp.flags.closed, "{file}: closed flag lost");
                        assert_eq!(sp.control_points.len() + 4, sp.knots.len());
                        // Square has equal chord lengths, so C1 & C2 continuity at seam match directly.
                        let cp = &sp.control_points;
                        let n = cp.len();
                        assert!((cp[0].x - cp[n - 1].x).abs() < 1e-9 && (cp[0].y - cp[n - 1].y).abs() < 1e-9);
                        let t_start = (cp[1].x - cp[0].x, cp[1].y - cp[0].y);
                        let t_end = (cp[n - 1].x - cp[n - 2].x, cp[n - 1].y - cp[n - 2].y);
                        assert!((t_start.0 - t_end.0).abs() < 1e-8 && (t_start.1 - t_end.1).abs() < 1e-8, "{file}: C1 seam mismatch {t_start:?} vs {t_end:?}");
                        let d2_start = (cp[0].x - 2.0 * cp[1].x + cp[2].x, cp[0].y - 2.0 * cp[1].y + cp[2].y);
                        let d2_end = (cp[n - 3].x - 2.0 * cp[n - 2].x + cp[n - 1].x, cp[n - 3].y - 2.0 * cp[n - 2].y + cp[n - 1].y);
                        assert!((d2_start.0 - d2_end.0).abs() < 1e-8 && (d2_start.1 - d2_end.1).abs() < 1e-8, "{file}: C2 seam mismatch {d2_start:?} vs {d2_end:?}");
                        saw_fit = true;
                    }
                    acadrust::EntityType::Spline(sp) if sp.degree == 2 => {
                        assert!(sp.flags.rational, "{file}: rational flag lost");
                        assert_eq!(sp.weights.len(), 9);
                        saw_rat = true;
                    }
                    _ => {}
                }
            }
            assert!(saw_ell && saw_fit && saw_rat, "{file}: {saw_ell},{saw_fit},{saw_rat}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn pr4_hatch_bulge_edgepath_builtin_patterns_boolean_and_gradient_round_trip() {
        let dir = std::env::temp_dir().join(format!("cadpeek_pr4_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let opts = CompilerEvalOpts {
            workspace: Some(dir.clone()),
            ..CompilerEvalOpts::default()
        };
        let script = r#"
function makeDoc() {
  const d = new cad.Drawing({ units: "mm" });
  d.layer("H", { color: 8 });
  // 1. Bulge ring hatch (two-vertex closed circle via bulge=1,1) with AR-CONC built-in pattern
  d.hatch(
    { points: [[0, 0], [100, 0]], bulges: [1, 1] },
    { pattern: "AR-CONC", scale: 2, angleDeg: 15, style: "outer", layer: "H" }
  );
  // 2. Mixed EdgePath (line + arc + ellipse + spline) with BRICK pattern
  d.hatch(
    {
      edges: [
        { type: "line", from: [200, 0], to: [300, 0] },
        { type: "arc", center: [300, 50], radius: 50, start_deg: 270, end_deg: 90, ccw: true },
        { type: "spline", fit_points: [[300, 100], [250, 120], [200, 100]], closed: false },
        { type: "line", from: [200, 100], to: [200, 0] },
      ],
    },
    { pattern: "BRICK", scale: 1, double: false, layer: "H" }
  );
  // 3. Direct chaining from cad.booleanPolygons() difference (square minus hole)
  const diff = cad.booleanPolygons(
    "difference",
    [[400, 0], [500, 0], [500, 100], [400, 100]],
    [[425, 25], [475, 25], [475, 75], [425, 75]]
  );
  d.hatch(diff, { pattern: "SOLID", layer: "H" });
  // 4. Gradient hatch
  d.hatch(
    [[600, 0], [700, 0], [700, 100], [600, 100]],
    { gradient: { name: "LINEAR", angle_deg: 45, shift: 0.5, colors: [{ pos: 0, aci: 1 }, { pos: 1, aci: 5 }] }, layer: "H" }
  );
  return d;
}
const rDxf = makeDoc().save("pr4.dxf");
const rDwg = makeDoc().save("pr4.dwg");
const meas = cad.measure("pr4.dxf", { loops: true });
return { rDxf, rDwg, diffLoopCount: meas.loop_count };
"#;
        let out = eval_cad_script(script, &opts).unwrap_or_else(|e| panic!("eval failed: {e}"));
        assert_eq!(out["result"]["rDxf"]["readback_verified"], json!(true));
        assert_eq!(out["result"]["rDwg"]["readback_verified"], json!(true));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn associative_hatch_from_refs_round_trip_and_comove() {
        let dir = std::env::temp_dir().join(format!("cadpeek_assoc_hatch_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let opts = CompilerEvalOpts {
            workspace: Some(dir.clone()),
            ..CompilerEvalOpts::default()
        };
        let script = r#"
const d = new cad.Drawing({ units: "mm" });
const outer = d.addPolyline([[0, 0], [200, 0], [200, 100], [0, 100]], { closed: true });
const hole = d.addCircle(100, 50, 20);
d.hatch({ refs: [outer], holeRefs: [hole] }, { associative: true, pattern: "ANSI31", scale: 2 });
const savedDxf = d.save("assoc.dxf");

const d2 = new cad.Drawing({ units: "mm" });
const outer2 = d2.addPolyline([[0, 0], [200, 0], [200, 100], [0, 100]], { closed: true });
const hole2 = d2.addCircle(100, 50, 20);
d2.hatch({ refs: [outer2], holeRefs: [hole2] }, { associative: true, pattern: "ANSI31", scale: 2 });
const savedDwg = d2.save("assoc.dwg");

const doc = cad.open("assoc.dxf", { layout: "Model", auto_rotate: false });
const poly = doc.entities({ type: "LWPOLYLINE" })[0].handle;
const circ = doc.entities({ type: "CIRCLE" })[0].handle;
const moved = doc.beginEdit()
  .move(poly, 25, 10)
  .move(circ, 25, 10)
  .commit("assoc-moved.dxf");
doc.close();
return { savedDxf, savedDwg, moved };
"#;
        let out = eval_cad_script(script, &opts).unwrap_or_else(|e| panic!("eval failed: {e}"));
        assert_eq!(out["result"]["savedDxf"]["readback_verified"], json!(true));
        assert_eq!(out["result"]["savedDwg"]["readback_verified"], json!(true));
        assert_eq!(out["result"]["moved"]["executed"], json!(true));
        for file in ["assoc.dxf", "assoc.dwg", "assoc-moved.dxf"] {
            let loaded = crate::doc_loader::load_cad_doc(&dir.join(file))
                .unwrap_or_else(|e| panic!("load {file}: {e}"));
            let h = loaded
                .0
                .entities()
                .find_map(|e| match e {
                    acadrust::EntityType::Hatch(h) => Some(h),
                    _ => None,
                })
                .unwrap_or_else(|| panic!("missing hatch in {file}"));
            assert!(h.is_associative, "{file}: lost is_associative");
            assert_eq!(h.paths.len(), 2, "{file}: expected outer + hole");
            for p in &h.paths {
                assert_eq!(p.boundary_handles.len(), 1, "{file}: expected boundary handle");
                let be = loaded.0.get_entity(p.boundary_handles[0]).expect("boundary entity");
                assert!(
                    be.common().reactors.contains(&h.common.handle),
                    "{file}: missing reciprocal reactor"
                );
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn pr5_path_biarc_and_offset_bulge_preservation() {
        let dir = std::env::temp_dir().join(format!("cadpeek_pr5_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let opts = CompilerEvalOpts {
            workspace: Some(dir.clone()),
            ..CompilerEvalOpts::default()
        };
        let script = r#"
const openPath = new cad.Path([0, 0]).lineTo([100, 0]).cubicTo([100, 50], [50, 100], [0, 100]);
let threwOpen = false;
try {
  new cad.Drawing({ units: "mm" }).hatch(openPath, { pattern: "SOLID" });
} catch (e) {
  threwOpen = e.code === "COACH_OPEN_HATCH_BOUNDARY";
}
const bp = openPath.toBulgePolyline({ maxError: 0.25 });
const closedPath = new cad.Path([0, 0]).lineTo([100, 0]).cubicTo([100, 50], [50, 100], [0, 100]).close();
const d = new cad.Drawing({ units: "mm" });
d.hatch(closedPath, { pattern: "ANSI31", scale: 2 });
d.polyline(bp.points, { bulges: bp.bulges, closed: false });
const saved = d.save("pr5.dxf");
const off = cad.offsetPolygon([[0, 0], [100, 0], [100, 100]], 10, { closed: false });
const hasBulge = off.bulge_contours && off.bulge_contours.length === 1 && off.bulge_contours[0].bulges.some(function (b) { return Math.abs(b) > 1e-4; });
return { threwOpen, segCount: bp.bulges.length, maxBulge: Math.max.apply(null, bp.bulges.map(Math.abs)), readback: saved.readback_verified, hasBulge };
"#;
        let out = eval_cad_script(script, &opts).unwrap_or_else(|e| panic!("eval failed: {e}"));
        assert_eq!(out["result"]["threwOpen"], json!(true));
        assert_eq!(out["result"]["readback"], json!(true));
        assert_eq!(out["result"]["hasBulge"], json!(true));
        let max_b = out["result"]["maxBulge"].as_f64().unwrap();
        assert!(max_b <= std::f64::consts::FRAC_PI_8.tan() + 1e-6, "max bulge {max_b} > 90 deg cap");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn pr6_decompiler_and_ir_preserve_new_entities_and_bulges() {
        let dir = std::env::temp_dir().join(format!("cadpeek_pr6_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let opts = CompilerEvalOpts {
            workspace: Some(dir.clone()),
            ..CompilerEvalOpts::default()
        };
        let script = r#"
const d = new cad.Drawing({ units: "mm" });
d.point(5, 10);
d.polyline([[0, 0], [50, 0], [50, 50]], { closed: false, bulges: [0.5, 0, 0] });
d.ellipse([100, 50], 40, 20, { startAngleDeg: 20, endAngleDeg: 140 });
d.splineFit([[0, 100], [40, 120], [80, 100], [40, 80]], { closed: true });
d.hatch({ points: [[200, 0], [260, 0]], bulges: [1, 1] }, { pattern: "SOLID" });
d.wipeout([[300, 0], [340, 0], [340, 30], [300, 30]]);
d.leader([[350, 0], [380, 20], [410, 20]]);
d.multileader([[420, 0]], [460, 20], "NOTE", { height: 5 });
d.table([500, 50], [["A", "B"], ["1", "2"]], { row_height: 8, column_widths: [20, 15] });
d.angularDim([0, 200], [40, 200], [0, 240], { offset: 20 });
d.save("pr6.dxf");

const doc = cad.open("pr6.dxf", { layout: "Model", auto_rotate: false });
const dec = doc.decompile();
doc.close();
return dec;
"#;
        let out = eval_cad_script(script, &opts).unwrap_or_else(|e| panic!("eval failed: {e}"));
        let dec = &out["result"];
        assert_eq!(
            dec["loss_report"]["skipped_count"],
            json!(0),
            "unexpected skipped entities: {}",
            dec["loss_report"]
        );
        let raw_entities = dec["entities"].as_array().expect("entities array");
        let lifted = construction_ir::lift_entities_to_ir(raw_entities, "mm");
        let nodes = lifted["nodes"].as_object().expect("ir nodes");
        assert!(nodes.len() >= 9, "expected >= 9 lifted nodes, got {}", nodes.len());
        let has_bulge_node = nodes.values().any(|n| {
            n["spec"]["type"] == "polyline"
                && n["spec"]["bulges"]
                    .as_array()
                    .is_some_and(|bs| bs.iter().any(|b| b.as_f64().unwrap_or(0.0).abs() > 0.1))
        });
        assert!(has_bulge_node, "expected lifted polyline node to preserve bulges");
        let has_ellipse_node = nodes.values().any(|n| n["spec"]["type"] == "ellipse");
        let has_hatch_node = nodes.values().any(|n| n["spec"]["type"] == "hatch");
        assert!(has_ellipse_node && has_hatch_node, "expected lifted ellipse and hatch nodes");

        // Replay decompiled JS code end-to-end and verify clean readback!
        let code = dec["code"].as_str().expect("decompiled code");
        let replay_code = format!("{code}\nreturn d.save(\"pr6-replay.dxf\").readback_verified;");
        let replayed =
            eval_cad_script(&replay_code, &opts).unwrap_or_else(|e| panic!("replay failed: {e}\nCODE:\n{code}"));
        assert_eq!(replayed["result"], json!(true));
        let _ = std::fs::remove_dir_all(&dir);
    }


    #[test]
    fn decompiler_turns_mtext_codes_back_into_plain_text() {
        assert_eq!(decompiler::mtext_plain_text(r"Line 1\PLine 2 \{x\} C:\\tmp"), "Line 1\nLine 2 {x} C:\\tmp");
        assert_eq!(decompiler::mtext_plain_text(r"{\fArial|b1;Hello}\PWorld"), "Hello\nWorld");

        let dir = std::env::temp_dir().join(format!("cadpeek_decompile_mtext_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let opts = CompilerEvalOpts { workspace: Some(dir.clone()), ..CompilerEvalOpts::default() };
        let script = r#"
const d = new cad.Drawing({ units: "mm" });
d.mtext(10, 30, "Line 1\nLine 2 {x} C:\\tmp", { height: 3, width: 40 });
d.multileader([[0, 0]], [60, 30], "Line 1\nLine 2 {x} C:\\tmp", { height: 3 });
d.save("mtext.dxf");
const doc = cad.open("mtext.dxf", { layout: "Model", auto_rotate: false });
const dec = doc.decompile();
doc.close();
return dec.code;
"#;
        let out = eval_cad_script(script, &opts).unwrap_or_else(|e| panic!("eval failed: {e}"));
        let code = out["result"].as_str().expect("decompiled code").to_owned();
        assert!(code.contains(r#"d.mtext(10, 30, "Line 1\nLine 2 {x} C:\\tmp", "#), "MTEXT must come back as written: {code}");
        assert!(
            code.contains(r#"d.multileader([[0, 0]], [60, 30], "Line 1\nLine 2 {x} C:\\tmp", "#),
            "MULTILEADER must come back as written, like MTEXT (#1338): {code}"
        );
        let replay = format!(
            "{code}\nd.save(\"replay.dxf\");\nconst doc = cad.open(\"replay.dxf\", {{ layout: \"Model\", auto_rotate: false }});\nconst dec = doc.decompile();\ndoc.close();\nreturn dec.code;\n"
        );
        let again = eval_cad_script(&replay, &opts).unwrap_or_else(|e| panic!("replay failed: {e}\n{replay}"));
        assert_eq!(again["result"].as_str(), Some(code.as_str()), "the round trip must give the same code");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn decompiler_keeps_text_justification() {
        let dir = std::env::temp_dir().join(format!("cadpeek_decompile_justify_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let opts = CompilerEvalOpts { workspace: Some(dir.clone()), ..CompilerEvalOpts::default() };
        let script = r#"
const d = new cad.Drawing({ units: "mm" });
d.text(30, 0, "ABCD", { height: 2, justify: "MC" });
d.text(30, 10, "ABCD", { height: 2, justify: "R" });
d.text(30, 20, "ABCD", { height: 2, justify: "TL" });
d.text(30, 30, "ABCD", { height: 2 });
d.save("justify.dxf");
const doc = cad.open("justify.dxf", { layout: "Model", auto_rotate: false });
const dec = doc.decompile();
doc.close();
return dec.code;
"#;
        let out = eval_cad_script(script, &opts).unwrap_or_else(|e| panic!("eval failed: {e}"));
        let code = out["result"].as_str().expect("decompiled code").to_owned();
        for expected in [
            r#"d.text(30, 0, "ABCD", { layer: "0", height: 2, rotation: 0, justify: "MC" });"#,
            r#"d.text(30, 10, "ABCD", { layer: "0", height: 2, rotation: 0, justify: "R" });"#,
            r#"d.text(30, 20, "ABCD", { layer: "0", height: 2, rotation: 0, justify: "TL" });"#,
            r#"d.text(30, 30, "ABCD", { layer: "0", height: 2, rotation: 0 });"#,
        ] {
            assert!(code.contains(expected), "missing {expected}: {code}");
        }
        let replay = format!(
            "{code}\nd.save(\"replay.dxf\");\nconst doc = cad.open(\"replay.dxf\", {{ layout: \"Model\", auto_rotate: false }});\nconst dec = doc.decompile();\ndoc.close();\nreturn dec.code;\n"
        );
        let again = eval_cad_script(&replay, &opts).unwrap_or_else(|e| panic!("replay failed: {e}\n{replay}"));
        assert_eq!(again["result"].as_str(), Some(code.as_str()), "the round trip must give the same code");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn decompiler_reports_unsupported_entities_inside_referenced_blocks() {
        let dir = std::env::temp_dir().join(format!(
            "cadpeek_decompile_block_loss_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let mut src = acadrust::CadDocument::new();
        let mut br = acadrust::tables::BlockRecord::new("MIXED".to_owned());
        br.handle = src.allocate_handle();
        let br_handle = br.handle;
        src.block_records.add(br).expect("add block record");
        let mut ln = acadrust::entities::Line::from_coords(0.0, 0.0, 0.0, 10.0, 0.0, 0.0);
        ln.common.owner_handle = br_handle;
        src.add_entity(acadrust::EntityType::Line(ln)).expect("add line");
        let mut ray = acadrust::entities::Ray::along_x(acadrust::types::Vector3::ZERO);
        ray.common.owner_handle = br_handle;
        src.add_entity(acadrust::EntityType::Ray(ray)).expect("add ray");
        let ins = acadrust::entities::Insert::new("MIXED", acadrust::types::Vector3::new(20.0, 20.0, 0.0));
        src.add_entity(acadrust::EntityType::Insert(Box::new(ins))).expect("add insert");
        let dxf_path = dir.join("block.dxf");
        acadrust::DxfWriter::new(&src).write_to_file(&dxf_path).expect("write block.dxf");

        let opts = CompilerEvalOpts {
            workspace: Some(dir.clone()),
            ..CompilerEvalOpts::default()
        };
        let script = r#"
const doc = cad.open("block.dxf", { layout: "Model", auto_rotate: false });
const dec = doc.decompile();
doc.close();
return dec;
"#;
        let out = eval_cad_script(script, &opts).unwrap_or_else(|e| panic!("eval failed: {e}"));
        let report = &out["result"]["loss_report"];
        assert!(
            report["skipped_count"].as_u64().unwrap_or(0) > 0,
            "referenced block loss must be reported: {report}"
        );
        let skipped = report["skipped_by_type"]
            .as_object()
            .expect("skipped_by_type object");
        assert!(
            skipped.keys().any(|key| key.contains("Ray")),
            "expected unsupported block RAY in loss report: {skipped:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }


    #[test]
    fn decompiler_keeps_mtext_rotation() {
        let dir = std::env::temp_dir().join(format!("cadpeek_decompile_mtext_rot_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let opts = CompilerEvalOpts { workspace: Some(dir.clone()), ..CompilerEvalOpts::default() };
        let script = r#"
const d = new cad.Drawing({ units: "mm" });
d.mtext(10, 10, "ROTATED", { height: 2.5, width: 30, rotation: 90 });
d.mtext(50, 10, "TILTED", { height: 2.5, width: 30, rotation: -30 });
d.mtext(90, 10, "FLAT", { height: 2.5, width: 30 });
d.save("mtext_rot.dxf");
const doc = cad.open("mtext_rot.dxf", { layout: "Model", auto_rotate: false });
const dec = doc.decompile();
doc.close();
return dec.code;
"#;
        let out = eval_cad_script(script, &opts).unwrap_or_else(|e| panic!("eval failed: {e}"));
        let code = out["result"].as_str().expect("decompiled code").to_owned();
        for expected in [
            r#"d.mtext(10, 10, "ROTATED", { layer: "0", height: 2.5, width: 30, rotation: 90 });"#,
            r#"d.mtext(50, 10, "TILTED", { layer: "0", height: 2.5, width: 30, rotation: 330 });"#,
            r#"d.mtext(90, 10, "FLAT", { layer: "0", height: 2.5, width: 30 });"#,
        ] {
            assert!(code.contains(expected), "missing {expected}: {code}");
        }
        let replay = format!(
            "{code}\nd.save(\"replay.dxf\");\nconst doc = cad.open(\"replay.dxf\", {{ layout: \"Model\", auto_rotate: false }});\nconst dec = doc.decompile();\ndoc.close();\nreturn dec.code;\n"
        );
        let again = eval_cad_script(&replay, &opts).unwrap_or_else(|e| panic!("replay failed: {e}\n{replay}"));
        assert_eq!(again["result"].as_str(), Some(code.as_str()), "the round trip must give the same code");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Decompile one MTEXT and return its `d.mtext(...)` line and its entities JSON record.
    fn decompile_single_mtext(rotation_deg: f64, axis: Option<acadrust::Vector3>) -> (String, serde_json::Value) {
        let mut doc = acadrust::CadDocument::new();
        let mut m = acadrust::entities::MText::new();
        m.value = "NOTE".into();
        m.height = 2.5;
        m.rectangle_width = 30.0;
        m.insertion_point = acadrust::Vector3::new(10.0, 20.0, 0.0);
        m.rotation = rotation_deg.to_radians();
        m.dwg_x_direction = axis;
        doc.add_entity(acadrust::EntityType::MText(Box::new(m))).expect("add mtext");
        let scene = crate::scene_ir::build_normalized_scene_with_opts(&doc, None, "Model", false, &[])
            .expect("scene");
        let out = super::decompiler::decompile_document_with_opts(
            &doc,
            &scene,
            "test",
            super::decompiler::DecompileOpts::default(),
        );
        let code = out["code"].as_str().expect("decompiled code");
        let line = code
            .lines()
            .find(|l| l.starts_with("d.mtext(") && l.contains("\"NOTE\""))
            .unwrap_or_else(|| panic!("no mtext line: {code}"))
            .to_owned();
        let rec = out["entities"]
            .as_array()
            .expect("entities")
            .iter()
            .find(|r| r["type"] == "mtext")
            .cloned()
            .unwrap_or_else(|| panic!("no mtext record: {out}"));
        (line, rec)
    }

    /// The record's `rotation_deg`, which must already lie in `[0, 360)` like block defs report it.
    fn rec_rotation_deg(rec: &serde_json::Value) -> f64 {
        let deg = rec["rotation_deg"].as_f64().expect("rotation_deg");
        assert!((0.0..360.0).contains(&deg) && deg.is_sign_positive(), "unnormalized rotation_deg: {rec}");
        deg
    }

    /// The `rotation` option of a decompiled `d.mtext(...)` line, if it has one.
    fn line_rotation_deg(line: &str) -> Option<f64> {
        let rest = line.split(", rotation: ").nth(1)?;
        let end = rest.find(|c: char| c == ',' || c == ' ' || c == '}').unwrap_or(rest.len());
        Some(rest[..end].parse().unwrap_or_else(|e| panic!("bad rotation in {line}: {e}")))
    }

    fn assert_line_rotation(line: &str, expected_deg: f64) {
        let got = line_rotation_deg(line).unwrap_or_else(|| panic!("no rotation option: {line}"));
        assert!((got - expected_deg).abs() < 1e-9, "{line}");
    }

    #[test]
    fn decompiler_keeps_the_direction_of_a_dwg_mtext() {
        // DWG MTEXT: the direction lives only in the X axis and `rotation` is 0.
        let (line, rec) = decompile_single_mtext(0.0, Some(acadrust::Vector3::new(0.0, 1.0, 0.0)));
        assert_line_rotation(&line, 90.0);
        assert!((rec_rotation_deg(&rec) - 90.0).abs() < 1e-9, "{rec}");

        let (s, c) = 210_f64.to_radians().sin_cos();
        let (line, rec) = decompile_single_mtext(0.0, Some(acadrust::Vector3::new(c, s, 0.0)));
        assert_line_rotation(&line, 210.0);
        assert!((rec_rotation_deg(&rec) - 210.0).abs() < 1e-9, "{rec}");
    }

    #[test]
    fn decompiler_mtext_direction_falls_back_to_the_angle_and_omits_zero() {
        // A horizontal DWG axis must not be overridden by a stale angle, and needs no option.
        let (line, rec) = decompile_single_mtext(40.0, Some(acadrust::Vector3::new(1.0, 0.0, 0.0)));
        assert_eq!(line_rotation_deg(&line), None, "{line}");
        assert!(rec_rotation_deg(&rec).abs() < 1e-9, "{rec}");
        // No usable axis: the DXF angle is still emitted.
        for axis in [None, Some(acadrust::Vector3::new(0.0, 0.0, 0.0))] {
            let (line, rec) = decompile_single_mtext(40.0, axis);
            assert_line_rotation(&line, 40.0);
            assert!((rec_rotation_deg(&rec) - 40.0).abs() < 1e-9, "{rec}");
        }
    }

    #[test]
    fn decompiler_reports_mtext_rotation_in_the_half_open_turn() {
        // atan2 reports a downward DWG axis as -90; both outputs must say 270.
        let (line, rec) = decompile_single_mtext(0.0, Some(acadrust::Vector3::new(0.0, -1.0, 0.0)));
        assert_line_rotation(&line, 270.0);
        assert!((rec_rotation_deg(&rec) - 270.0).abs() < 1e-9, "{rec}");
        // Negative DXF angles fold the same way.
        let (line, rec) = decompile_single_mtext(-30.0, None);
        assert_line_rotation(&line, 330.0);
        assert!((rec_rotation_deg(&rec) - 330.0).abs() < 1e-9, "{rec}");
        // An axis a hair below +X must not round up to a full turn: it is 0 and gets no option.
        for axis in [acadrust::Vector3::new(1.0, -1e-17, 0.0), acadrust::Vector3::new(1.0, -0.0, 0.0)] {
            let (line, rec) = decompile_single_mtext(0.0, Some(axis));
            assert_eq!(line_rotation_deg(&line), None, "{line}");
            assert_eq!(rec_rotation_deg(&rec), 0.0, "{rec}");
        }
    }

    #[test]
    fn decompiler_keeps_the_base_point_of_referenced_blocks() {
        let dir = std::env::temp_dir().join(format!("cadpeek_decompile_block_base_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let opts = CompilerEvalOpts { workspace: Some(dir.clone()), ..CompilerEvalOpts::default() };
        let script = r#"
const d = new cad.Drawing({ units: "mm" });
d.block("TAG", (b) => { b.circle(0, 0, 5); }, { base_point: [1, 2] });
d.block("PLAIN", (b) => { b.circle(0, 0, 5); });
d.insert("TAG", 50, 50);
d.insert("PLAIN", 80, 50);
d.save("block.dxf");
const doc = cad.open("block.dxf", { layout: "Model", auto_rotate: false });
const dec = doc.decompile();
doc.close();
return dec.code;
"#;
        let out = eval_cad_script(script, &opts).unwrap_or_else(|e| panic!("eval failed: {e}"));
        let code = out["result"].as_str().expect("decompiled code").to_owned();
        assert!(code.contains("}, { base_point: [1, 2] });"), "base point must be written: {code}");
        assert_eq!(code.matches("base_point").count(), 1, "a block at the origin needs no base point: {code}");
        let replay = format!(
            "{code}\nd.save(\"replay.dxf\");\nconst doc = cad.open(\"replay.dxf\", {{ layout: \"Model\", auto_rotate: false }});\nconst dec = doc.decompile();\ndoc.close();\nreturn dec.code;\n"
        );
        let again = eval_cad_script(&replay, &opts).unwrap_or_else(|e| panic!("replay failed: {e}\n{replay}"));
        assert_eq!(again["result"].as_str(), Some(code.as_str()), "the round trip must give the same code");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn decompiler_places_mirrored_ocs_curves_in_plan_view() {
        use acadrust::types::{Vector2, Vector3};
        let down = Vector3::new(0.0, 0.0, -1.0);
        let mut circle = acadrust::entities::Circle::from_coords(10.0, 0.0, 0.0, 5.0);
        circle.normal = down;
        let mut arc = acadrust::entities::Arc::from_coords(20.0, 0.0, 0.0, 5.0, 0.0, std::f64::consts::FRAC_PI_2);
        arc.normal = down;
        let mut pl = acadrust::entities::LwPolyline::from_points(vec![Vector2::new(1.0, 2.0), Vector2::new(3.0, 2.0)]);
        pl.vertices[0].bulge = 0.5;
        pl.normal = down;
        let mut tilted = acadrust::entities::Circle::from_coords(0.0, 0.0, 0.0, 1.0);
        tilted.normal = Vector3::new(1.0, 0.0, 0.0);
        let mut code = String::new();
        for e in [acadrust::EntityType::Circle(circle), acadrust::EntityType::Arc(arc), acadrust::EntityType::LwPolyline(pl)] {
            assert_eq!(decompiler::emit_curve_js(&e, "d", "0", "", &mut code), Ok(true));
        }
        assert_eq!(
            code,
            concat!(
                "d.circle(-10, 0, 5, { layer: \"0\" });\n",
                "d.arc(-20, 0, 5, 90, 180, { layer: \"0\" });\n",
                "d.polyline([[-1, 2], [-3, 2]], { layer: \"0\", closed: false, bulges: [-0.5, 0] });\n",
            )
        );
        let mut skipped = String::new();
        assert_eq!(decompiler::emit_curve_js(&acadrust::EntityType::Circle(tilted), "d", "0", "", &mut skipped), Err("Circle(tilted_ocs)"));
        assert!(skipped.is_empty());
    }

    #[test]
    fn decompiler_entities_json_puts_mirrored_curves_in_plan_view() {
        use acadrust::types::{Vector2, Vector3};
        let down = Vector3::new(0.0, 0.0, -1.0);
        let mut circle = acadrust::entities::Circle::from_coords(10.0, 0.0, 0.0, 5.0);
        circle.normal = down;
        let mut arc = acadrust::entities::Arc::from_coords(20.0, 0.0, 0.0, 5.0, 0.0, std::f64::consts::FRAC_PI_2);
        arc.normal = down;
        let mut pl = acadrust::entities::LwPolyline::from_points(vec![Vector2::new(1.0, 2.0), Vector2::new(3.0, 2.0)]);
        pl.vertices[0].bulge = 0.5;
        pl.normal = down;
        let mut tilted = acadrust::entities::Circle::from_coords(4.0, 0.0, 0.0, 1.0);
        tilted.normal = Vector3::new(1.0, 0.0, 0.0);
        let j = |e: acadrust::EntityType| decompiler::curve_to_json(&e, "1", "0").expect("curve record");
        let c = j(acadrust::EntityType::Circle(circle));
        assert_eq!(c["center"], json!([-10.0, 0.0]));
        assert!(c.get("normal").is_none());
        let a = j(acadrust::EntityType::Arc(arc));
        assert_eq!(a["center"], json!([-20.0, 0.0]));
        assert!((a["start_deg"].as_f64().unwrap() - 90.0).abs() < 1e-9 && (a["end_deg"].as_f64().unwrap() - 180.0).abs() < 1e-9, "{a}");
        let p = j(acadrust::EntityType::LwPolyline(pl));
        assert_eq!(p["points"], json!([[-1.0, 2.0], [-3.0, 2.0]]));
        assert_eq!(p["bulges"], json!([-0.5, -0.0]));
        let t = j(acadrust::EntityType::Circle(tilted));
        assert_eq!(t["center"], json!([4.0, 0.0]), "a tilted curve keeps its OCS values");
        assert_eq!(t["normal"], json!([1.0, 0.0, 0.0]));
    }

    #[test]
    fn decompiler_draws_mirrored_ellipse_arcs_on_the_same_side() {
        use acadrust::types::Vector3;
        let mut el = acadrust::entities::Ellipse::new();
        el.center = Vector3::new(5.0, 1.0, 0.0);
        el.major_axis = Vector3::new(10.0, 0.0, 0.0);
        el.minor_axis_ratio = 0.5;
        el.start_parameter = 0.0;
        el.end_parameter = std::f64::consts::FRAC_PI_2;
        el.normal = Vector3::new(0.0, 0.0, -1.0);
        let emit = |el: &acadrust::entities::Ellipse| {
            let mut list = Some(Vec::new());
            let mut code = String::new();
            let e = acadrust::EntityType::Ellipse(Box::new(el.clone()));
            let doc = acadrust::CadDocument::new();
            let done = decompiler_ext::try_emit_extended(
                &e,
                decompiler_ext::ExtSource { doc: &doc, handle: "1", raw_layer: "0", safe_layer: "0" },
                &decompiler_ext::ExtStyle { target: "d", color: None, stroke: "" },
                &mut list,
                &mut code,
            );
            (done, list.unwrap_or_default(), code)
        };
        let (done, list, code) = emit(&el);
        assert_eq!(done, Ok(Some(decompiler_ext::ExtLosses::default())), "{code}");
        let rec = &list[0];
        let (sp, ep) = (rec["start_parameter"].as_f64().unwrap(), rec["end_parameter"].as_f64().unwrap());
        assert!((sp + std::f64::consts::FRAC_PI_2).abs() < 1e-12 && ep.abs() < 1e-12, "{rec}");
        assert!(code.contains("endParamRad: 0 "), "{code}");
        // The rewritten +Z ellipse must trace the same points as the mirrored one.
        let mut flat = el.clone();
        flat.normal = Vector3::new(0.0, 0.0, 1.0);
        (flat.start_parameter, flat.end_parameter) = (sp, ep);
        let m = cad_kernel::transform::Mat4::IDENTITY;
        let (a, b) = (m.project_ellipse(&el).expect("mirrored"), m.project_ellipse(&flat).expect("flat"));
        let at = |p: &cad_kernel::transform::ProjectedArc, k: f64| {
            let t = p.start + p.sweep * k;
            (p.center.0 + p.u.0 * t.cos() + p.v.0 * t.sin(), p.center.1 + p.u.1 * t.cos() + p.v.1 * t.sin())
        };
        for k in [0.0, 0.5, 1.0] {
            let (pa, pb) = (at(&a, k), at(&b, 1.0 - k));
            assert!((pa.0 - pb.0).abs() < 1e-9 && (pa.1 - pb.1).abs() < 1e-9, "k={k}: {pa:?} vs {pb:?}");
        }
        let mut tilted = el.clone();
        tilted.normal = Vector3::new(1.0, 0.0, 0.0);
        let (done, list, code) = emit(&tilted);
        assert_eq!(done, Err("Ellipse(tilted_ocs)"));
        assert!(list.is_empty() && code.is_empty());
    }

    /// #878: a complete ellipse must decompile to a complete ellipse, and an
    /// open arc to the very same parameter span, whatever the mirroring.
    #[test]
    fn decompiler_writes_ellipse_parameters_that_round_trip_exactly() {
        use acadrust::types::Vector3;
        use std::f64::consts::{PI, TAU};
        let opts = |s: f64, e: f64| decompiler_ext::ellipse_param_opts(s, e).expect("finite span");
        // Positive: a full turn from 0 is the Drawing default and writes nothing,
        // also when it arrives mirrored as [-TAU, -0] or one ULP off TAU.
        assert_eq!(opts(0.0, TAU), "");
        assert_eq!(opts(-TAU, -0.0), "");
        assert_eq!(opts(0.0, f64::from_bits(TAU.to_bits() - 1)), "");
        assert_eq!(opts(TAU, 2.0 * TAU), "");
        // Positive: a full turn from elsewhere keeps its start and spans exactly one turn.
        let shifted = opts(1.0, 1.0 + TAU);
        assert_eq!(shifted, format!(", startParamRad: 1, endParamRad: {}", 1.0 + TAU));
        // Negative: a real near-full arc stays open with its exact bits, not 6.283185.
        for (s, e) in [(0.0, TAU - 1e-7), (0.3, 0.3 + TAU - 2e-7), (-PI / 2.0, -0.0), (0.5235987755982988, 2.356194490192345)] {
            let text = opts(s, e);
            let num = |key: &str| -> f64 {
                let at = text.find(key).unwrap_or_else(|| panic!("{key} in {text}")) + key.len();
                text[at..].split(',').next().unwrap().trim().parse().unwrap()
            };
            assert_eq!(num("startParamRad: ").to_bits(), (if s == 0.0 { 0.0 } else { s }).to_bits(), "{text}");
            assert_eq!(num("endParamRad: ").to_bits(), (if e == 0.0 { 0.0 } else { e }).to_bits(), "{text}");
            assert!(!text.contains("-0,") && !text.ends_with("-0"), "{text}");
        }
        assert_ne!(opts(0.0, TAU - 1e-7), opts(0.0, TAU), "a near-full arc is not promoted to a full ellipse");
        assert!(decompiler_ext::ellipse_param_opts(0.0, f64::NAN).is_none());

        // The emitted call: a full ellipse carries no parameters, mirrored or not.
        let mut el = acadrust::entities::Ellipse::new();
        el.center = Vector3::new(0.0, 0.0, 0.0);
        el.major_axis = Vector3::new(20.0, 0.0, 0.0);
        el.minor_axis_ratio = 0.5;
        el.start_parameter = 0.0;
        el.end_parameter = TAU;
        let emit = |el: &acadrust::entities::Ellipse| {
            let mut list = Some(Vec::new());
            let mut code = String::new();
            let e = acadrust::EntityType::Ellipse(Box::new(el.clone()));
            let doc = acadrust::CadDocument::new();
            let done = decompiler_ext::try_emit_extended(
                &e,
                decompiler_ext::ExtSource { doc: &doc, handle: "1", raw_layer: "0", safe_layer: "0" },
                &decompiler_ext::ExtStyle { target: "d", color: None, stroke: "" },
                &mut list,
                &mut code,
            );
            assert_eq!(done, Ok(Some(decompiler_ext::ExtLosses::default())), "{code}");
            code
        };
        for nz in [1.0, -1.0] {
            el.normal = Vector3::new(0.0, 0.0, nz);
            let code = emit(&el);
            assert!(code.contains(r#"d.ellipse([0, 0], [20, 0], 0.5, { layer: "0""#), "nz={nz}: {code}");
            assert!(!code.contains("ParamRad"), "nz={nz}: {code}");
        }
        el.normal = Vector3::new(0.0, 0.0, 1.0);
        el.end_parameter = TAU - 1e-7;
        let code = emit(&el);
        assert!(code.contains(&format!("startParamRad: 0, endParamRad: {}", TAU - 1e-7)), "{code}");
    }

    #[test]
    fn decompiler_preserves_entity_level_aci_colors_across_types_and_blocks() {
        let dir = std::env::temp_dir().join(format!("cadpeek_decompile_color_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let opts = CompilerEvalOpts {
            workspace: Some(dir.clone()),
            ..CompilerEvalOpts::default()
        };
        let script = r#"
const d = new cad.Drawing({ units: "mm" });
d.layer("LOGO", { color: 152 });
d.layer("MIX", { color: 7 });

// Bureau 14 single-layer LOGO regression: 2 blue (152) + 2 red (242) solid hatches on layer LOGO (152)
d.hatch([[0, 0], [20, 0], [20, 20], [0, 20]], { layer: "LOGO", pattern: "SOLID", color: 152 });
d.hatch([[25, 0], [45, 0], [45, 20], [25, 20]], { layer: "LOGO", pattern: "SOLID", color: 242 });
d.hatch([[50, 0], [70, 0], [70, 20], [50, 20]], { layer: "LOGO", pattern: "SOLID", color: 152 });
d.hatch([[75, 0], [95, 0], [95, 20], [75, 20]], { layer: "LOGO", pattern: "SOLID", color: 242 });

// Control ByLayer line (no explicit color -> must NOT gain color field)
d.line(0, 40, 50, 40, { layer: "MIX" });

// Distinct entity-level ACI overrides across every supported primitive
d.line(0, 50, 50, 50, { layer: "MIX", color: 1 });
d.circle(25, 80, 12, { layer: "MIX", color: 2 });
d.arc(75, 80, 12, 0, 180, { layer: "MIX", color: 3 });
d.polyline([[0, 100], [40, 100], [40, 120]], { layer: "MIX", closed: false, color: 4 });
d.polyline([[60, 100], [100, 100], [100, 120]], { layer: "MIX", closed: false, bulges: [0.5, 0, 0], color: 5 });
d.text(0, 140, "COLOR_TXT", { layer: "MIX", height: 5, color: 6 });
d.mtext(60, 140, "COLOR_MTXT", { layer: "MIX", height: 5, width: 40, color: 30 });
d.point(120, 40, { layer: "MIX", color: 40 });
d.wipeout([[130, 40], [160, 40], [160, 60], [130, 60]], { layer: "MIX", color: 50 });
d.ellipse([180, 80], 20, 10, { layer: "MIX", startAngleDeg: 0, endAngleDeg: 270, color: 60 });
d.splineFit([[130, 100], [150, 120], [170, 100], [190, 120]], { layer: "MIX", closed: false, color: 70 });
d.hatch([[130, 140], [170, 140], [170, 165], [130, 165]], { layer: "MIX", pattern: "ANSI31", scale: 4, color: 80 });
d.leader([[210, 40], [230, 60], [250, 60]], { layer: "MIX", color: 90 });
d.multileader([[210, 90]], [240, 110], "ML_CLR", { layer: "MIX", height: 4, color: 100 });
d.table([210, 165], [["K", "V"], ["A", "1"]], { layer: "MIX", row_height: 8, column_widths: [15, 15], color: 110 });
d.linearDim([0, 180], [50, 180], { layer: "MIX", offset: 12, color: 120 });
d.alignedDim([60, 180], [100, 200], { layer: "MIX", offset: 12, color: 130 });
d.radialDim([140, 200], [160, 200], { layer: "MIX", offset: 8, color: 140 });
d.diameterDim([190, 200], [210, 200], { layer: "MIX", offset: 8, color: 150 });
d.angularDim([240, 190], [270, 190], [240, 220], { layer: "MIX", offset: 15, color: 160 });

d.block("COLOR_BLK", (b) => {
  b.line(0, 0, 10, 0, { layer: "MIX", color: 200 });
  b.text(0, 4, "BLK_T", { layer: "MIX", height: 3, color: 210 });
});
d.insert("COLOR_BLK", 280, 40, { layer: "MIX", color: 220 });
d.save("color_src.dxf");

const doc = cad.open("color_src.dxf", { layout: "Model", auto_rotate: false });
const dec = doc.decompile();
doc.close();
return dec;
"#;
        let out = eval_cad_script(script, &opts).unwrap_or_else(|e| panic!("eval failed: {e}"));
        let dec = &out["result"];
        assert_eq!(dec["loss_report"]["skipped_count"], json!(0), "{}", dec["loss_report"]);
        let ents = dec["entities"].as_array().expect("entities array");

        // Control ByLayer line must omit explicit entity color
        let bylayer_lines: Vec<&Value> = ents
            .iter()
            .filter(|e| {
                e["type"] == "line"
                    && e["from"]
                        .as_array()
                        .is_some_and(|a| {
                            a.len() == 2
                                && a[0].as_f64().is_some_and(|x| x.abs() < 1e-6)
                                && a[1].as_f64().is_some_and(|y| (y - 40.0).abs() < 1e-6)
                        })
            })
            .collect();
        assert_eq!(bylayer_lines.len(), 1, "expected control ByLayer line in {ents:?}");
        assert!(bylayer_lines[0].get("color").is_none(), "ByLayer line must omit color: {}", bylayer_lines[0]);

        // Verify JSON entities carry explicit ACI colors
        let mut logo_json_colors: Vec<u64> = ents
            .iter()
            .filter(|e| e["type"] == "hatch" && e["layer"] == "LOGO")
            .filter_map(|e| e["color"].as_u64())
            .collect();
        logo_json_colors.sort();
        assert_eq!(logo_json_colors, vec![152, 152, 242, 242]);

        let expected_present = [
            1, 2, 3, 4, 5, 6, 30, 40, 50, 60, 70, 80, 90, 100, 110, 120, 130, 140, 150, 160, 220,
        ];
        for c in expected_present {
            assert!(
                ents.iter().any(|e| e["color"].as_u64() == Some(c)),
                "missing color {c} in decompiled JSON entities"
            );
        }

        // Replay decompiled JS code into a brand-new Drawing, save DXF, reopen, verify all colors survived
        let code = dec["code"].as_str().expect("decompiled code");
        assert!(code.contains("color: 200") && code.contains("color: 210"), "block children colors missing in code:\n{code}");
        let replay = format!(
            r#"{code}
d.save("color_replay.dxf");
const r = cad.open("color_replay.dxf", {{ layout: "Model", auto_rotate: false }});
const logoColors = r.entities({{ type: "HATCH", layer: "LOGO" }}).map(e => e.color).sort((a, b) => a - b);
const allColors = r.entities({{ include_hidden: true }}).map(e => e.color);
const blkKids = r.entities({{ expand_blocks: true, include_hidden: true }}).map(e => e.color);
const dec2 = r.decompile();
const insertColors = dec2.entities.filter(e => e.type === "insert").map(e => e.color);
r.close();
return {{ logoColors, allColors, blkKids, insertColors }};"#
        );
        let rep_out = eval_cad_script(&replay, &opts).unwrap_or_else(|e| panic!("replay failed: {e}\nCODE:\n{code}"));
        let res = &rep_out["result"];
        assert_eq!(res["logoColors"], json!([152, 152, 242, 242]), "LOGO hatch colors lost on replay!");
        assert_eq!(res["insertColors"], json!([220]), "INSERT color lost across double decompile roundtrip!");
        let all_colors: Vec<i64> = res["allColors"]
            .as_array()
            .expect("allColors")
            .iter()
            .filter_map(Value::as_i64)
            .collect();
        for c in [1, 2, 3, 4, 5, 6, 30, 40, 50, 60, 70, 80, 90, 100, 110, 120, 130, 140, 150, 160] {
            assert!(all_colors.contains(&c), "replayed DXF lost entity color {c}; got {all_colors:?}");
        }
        let blk_colors: Vec<i64> = res["blkKids"]
            .as_array()
            .expect("blkKids")
            .iter()
            .filter_map(Value::as_i64)
            .collect();
        for c in [200, 210] {
            assert!(blk_colors.contains(&c), "replayed block child lost color {c}; got {blk_colors:?}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn explicit_entity_aci_filters_non_explicit_colors() {
        let mut c = acadrust::entities::EntityCommon::default();
        c.color = acadrust::Color::ByLayer;
        assert_eq!(decompiler::explicit_entity_aci(&c), None);
        c.color = acadrust::Color::ByBlock;
        assert_eq!(decompiler::explicit_entity_aci(&c), None);
        c.color = acadrust::Color::None;
        assert_eq!(decompiler::explicit_entity_aci(&c), None);
        c.color = acadrust::Color::Index(0);
        assert_eq!(decompiler::explicit_entity_aci(&c), None);
        c.color = acadrust::Color::Rgb { r: 255, g: 0, b: 0 };
        assert_eq!(decompiler::explicit_entity_aci(&c), None);
        c.color = acadrust::Color::Index(242);
        assert_eq!(decompiler::explicit_entity_aci(&c), Some(242));
        assert_eq!(decompiler::fmt_color_opt(None), "");
        assert_eq!(decompiler::fmt_color_opt(Some(242)), ", color: 242");
    }

    #[test]
    fn pr1_pdf_import_multipage_begin_edit_guard_and_hybrid_handoff() {
        use std::io::Write as _;
        let dir = std::env::temp_dir().join(format!("cadpeek-pr1-pdf-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let write_pdf = |name: &str, pages: &[&str], with_image: bool| -> PathBuf {
            let mut objs: Vec<String> = Vec::new();
            objs.push("<< /Type /Catalog /Pages 2 0 R >>".to_string()); // 1
            let extra_img_obj = if with_image { 4 } else { 0 };
            let first_page_obj = if with_image { 5 } else { 4 };
            let kids: String = (0..pages.len())
                .map(|i| format!("{} 0 R", first_page_obj + i * 2))
                .collect::<Vec<_>>()
                .join(" ");
            objs.push(format!("<< /Type /Pages /Kids [{kids}] /Count {} >>", pages.len())); // 2
            objs.push("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_string()); // 3
            if with_image {
                objs.push("<< /Type /XObject /Subtype /Image /Width 1 /Height 1 /ColorSpace /DeviceGray /BitsPerComponent 8 /Length 1 >>\nstream\n\x7f\nendstream".to_string());
            }
            for (i, stream) in pages.iter().enumerate() {
                let content_obj = first_page_obj + i * 2 + 1;
                let xobj = if with_image { format!(" /XObject << /Im0 {extra_img_obj} 0 R >>") } else { String::new() };
                objs.push(format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 200] /Resources << /Font << /F1 3 0 R >>{xobj} >> /Contents {content_obj} 0 R >>"));
                objs.push(format!("<< /Length {} >>\nstream\n{stream}\nendstream", stream.len()));
            }
            let mut buf = Vec::new();
            buf.extend_from_slice(b"%PDF-1.4\n%\xE2\xE3\xCF\xD3\n");
            let mut offsets = vec![0usize];
            for (idx, body) in objs.iter().enumerate() {
                offsets.push(buf.len());
                let _ = writeln!(buf, "{} 0 obj\n{body}\nendobj", idx + 1);
            }
            let xref_pos = buf.len();
            let _ = writeln!(buf, "xref\n0 {}", objs.len() + 1);
            let _ = writeln!(buf, "0000000000 65535 f ");
            for off in offsets.iter().skip(1) {
                let _ = writeln!(buf, "{off:010} 00000 n ");
            }
            let _ = writeln!(buf, "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref_pos}\n%%EOF", objs.len() + 1);
            let p = dir.join(name);
            std::fs::write(&p, buf).unwrap();
            p
        };

        let _book = write_pdf(
            "book.pdf",
            &[
                "BT /F1 10 Tf 20 20 Td (COVER PAGE) Tj ET\n",
                "0 0 0 RG 1 w 30 30 80 50 re S\nBT /F1 9 Tf 35 45 Td (PAGE2_OK) Tj ET\nBT /F1 9 Tf 20 20 Td (SCALE 1:100) Tj ET\n",
            ],
            false,
        );
        let _hyb = write_pdf(
            "hybrid.pdf",
            &["q 300 0 0 200 0 0 cm /Im0 Do Q\n0 0 0 RG 1 w 10 10 20 10 re S\nBT /F1 9 Tf 15 15 Td (SCALE 1:100) Tj ET\n"],
            true,
        );

        let opts = CompilerEvalOpts { workspace: Some(dir.clone()), ..Default::default() };
        let script = r#"
const p2 = cad.open("book.pdf", { layout: "Page 2", auto_rotate: false });
const p2Ents = p2.entities().length;
const p2Texts = p2.texts().map(t => t.text);
let editErr = "";
try { p2.beginEdit(); } catch (e) { editErr = e.code + ":" + e.message; }
const savedAs = p2.saveAs("page2-saveas.dxf");
p2.close();

const imp = cad.importPdf("book.pdf", "page2.dxf", { page: 2, scale: "auto" });
const base = cad.open("page2.dxf", { layout: "Model", auto_rotate: false });
const edited = base.beginEdit().line(0, 0, 1000, 0, { layer: "0" }).commit("page2-edited.dxf");
base.close();

let hybErr = "";
try { cad.importPdf("hybrid.pdf", "hyb-fail.dxf"); } catch (e) { hybErr = e.code || String(e); }
const hybOk = cad.importPdf("hybrid.pdf", "hyb-ok.dxf", { allowPartialHybrid: true });

return { p2Ents, p2Texts, editErr, savedAsOk: savedAs.ok, imp, editedOk: edited.ok, hybErr, hybOk: hybOk.ok };
"#;
        let out = eval_cad_script(script, &opts).unwrap_or_else(|e| panic!("eval failed: {e}"));
        let r = &out["result"];
        assert!(r["p2Ents"].as_u64().unwrap_or(0) >= 2, "Page 2 should not be empty: {r}");
        assert!(r["p2Texts"].as_array().unwrap().iter().any(|t| t.as_str() == Some("PAGE2_OK")), "{r}");
        assert!(r["editErr"].as_str().unwrap_or("").starts_with("UNSUPPORTED_FORMAT"), "{r}");
        assert_eq!(r["savedAsOk"], json!(true), "{r}");
        assert_eq!(r["imp"]["insertion_units"], json!(4), "{r}");
        assert_eq!(r["imp"]["scale_ratio"].as_f64(), Some(100.0), "{r}");
        assert_eq!(r["editedOk"], json!(true), "{r}");
        assert!(r["hybErr"].as_str().unwrap_or("").contains("HYBRID_RASTER_HANDOFF_TO_VLM"), "{r}");
        assert_eq!(r["hybOk"], json!(true), "{r}");

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// #919: a script that converts a whole book learns which pages were blank, by their source
    /// page number, instead of receiving zero-entity drawings reported as converted.
    #[test]
    fn import_pdf_batch_reports_blank_pages_by_number_and_save_as_refuses_empty_pdfs() {
        use crate::pdf_ingest::tests::{build_book_pdf, build_mesh_only_pdf};
        let dir = tempfile::tempdir().unwrap();
        let pages = [
            (612.0, 792.0, "0 0 0 RG 1 w 72 72 m 540 720 l S"),
            (612.0, 792.0, ""),
            (3.0, 3.0, "BT /F1 0.5 Tf 0 0.2 Td (A) Tj ET"),
            (14_400.0, 14_400.0, "q q q Q Q Q"),
        ];
        std::fs::write(dir.path().join("book.pdf"), build_book_pdf(&pages, false)).unwrap();
        std::fs::write(dir.path().join("blank.pdf"), build_book_pdf(&[(612.0, 792.0, "")], false)).unwrap();
        std::fs::write(dir.path().join("mesh.pdf"), build_mesh_only_pdf()).unwrap();
        let opts = CompilerEvalOpts { workspace: Some(dir.path().to_path_buf()), ..Default::default() };
        let script = r#"
const converted = [], skipped = [];
for (let page = 1; page <= 4; page++) {
  for (const ext of ["dwg", "dxf"]) {
    try {
      const r = cad.importPdf("book.pdf", "p" + page + "." + ext, { page });
      converted.push({ page: r.page, ext, content: r.page_content, empty: r.empty_output });
    } catch (e) {
      skipped.push({ page: e.detail.page, pages: e.detail.page_count, ext, code: e.code, content: e.detail.page_content });
    }
  }
}
const kept = cad.importPdf("book.pdf", "kept.dwg", { page: 2, allowEmptyPage: true });
let renderKept = "";
try { cad.render("kept.dwg", "kept.pdf"); } catch (e) { renderKept = e.code + ":" + e.message; }
let meshErr = null;
try { cad.importPdf("mesh.pdf", "mesh.dwg", { allowEmptyPage: true }); } catch (e) { meshErr = e.code; }
const doc = cad.open("blank.pdf");
let saveErr = null;
try { doc.saveAs("blank-save.dxf"); } catch (e) { saveErr = e.code; }
const saved = doc.saveAs("blank-kept.dxf", { allowEmptyPage: true });
doc.close();
return { converted, skipped, kept, renderKept, meshErr, saveErr, savedOk: saved.ok, savedCount: saved.entity_count };
"#;
        let out = eval_cad_script(script, &opts).unwrap_or_else(|e| panic!("eval failed: {e}"));
        let r = &out["result"];
        let converted: Vec<_> = r["converted"].as_array().unwrap().iter()
            .map(|c| (c["page"].as_u64().unwrap(), c["content"].as_str().unwrap(), c["empty"].as_bool().unwrap()))
            .collect();
        assert_eq!(converted, [(1_u64, "drawing", false), (1, "drawing", false), (3, "drawing", false), (3, "drawing", false)], "{r}");
        let skipped: Vec<_> = r["skipped"].as_array().unwrap().iter()
            .map(|s| (s["page"].as_u64().unwrap(), s["pages"].as_u64().unwrap(), s["code"].as_str().unwrap(), s["content"].as_str().unwrap()))
            .collect();
        let blank = |page: u64| (page, 4_u64, "EMPTY_DRAWING", "blank");
        assert_eq!(skipped, [blank(2), blank(2), blank(4), blank(4)], "{r}");
        for page in [2, 4] {
            for ext in ["dwg", "dxf"] {
                assert!(!dir.path().join(format!("p{page}.{ext}")).exists(), "page {page} {ext} written");
            }
        }
        assert_eq!(r["kept"]["page_content"], json!("blank"), "{r}");
        assert_eq!(r["kept"]["empty_output"], json!(true), "{r}");
        let render_kept = r["renderKept"].as_str().unwrap_or("");
        assert!(render_kept.contains("EMPTY_DRAWING") || render_kept.contains("EmptyFile"), "{r}");
        assert_eq!(r["meshErr"], json!("PDF_CONTENT_UNMATERIALIZED"), "{r}");
        assert_eq!(r["saveErr"], json!("EMPTY_DRAWING"), "{r}");
        assert!(!dir.path().join("blank-save.dxf").exists());
        assert_eq!(r["savedOk"], json!(true), "{r}");
        assert_eq!(r["savedCount"], json!(0), "{r}");
    }

    #[test]
    fn decompiler_roundtrips_blank_table_cells_and_uppercase_defpoints_layer() {
        let dir = std::env::temp_dir().join(format!("cadpeek_decompile_bug12_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");

        let opts = CompilerEvalOpts { workspace: Some(dir.clone()), ..Default::default() };
        let dec_table = eval_cad_script(
            r#"
const d = new cad.Drawing({ units: "mm" });
d.table([0, 100], [["COL_A", ""], ["", "V2"]], { row_height: 10, column_widths: [30, 30] });
d.save("blank_table.dwg");
const doc = cad.open("blank_table.dwg", { layout: "Model", auto_rotate: false });
const dec = doc.decompile();
doc.close();
return dec;
"#,
            &opts,
        )
        .unwrap_or_else(|e| panic!("table decompile failed: {e}"));
        assert_eq!(dec_table["result"]["loss_report"]["lossy"], json!(false));
        let table_code = dec_table["result"]["code"].as_str().expect("table code");
        let table_replay = eval_cad_script(
            &format!("{table_code}\nreturn d.save(\"blank_table_replay.dwg\");"),
            &opts,
        )
        .unwrap_or_else(|e| panic!("table replay failed: {e}\nCODE:\n{table_code}"));
        assert_eq!(table_replay["result"]["ok"], json!(true));

        // Bug #2 fixture: uppercase DEFPOINTS layer + Dimension (whose *D block puts defpoints on "Defpoints")
        let dec_dp = eval_cad_script(
            r#"
const d = new cad.Drawing({ units: "mm" });
d.layer("DEFPOINTS", { color: 7 });
d.alignedDim([0, 0], [100, 0], { offset: 20 });
d.save("defpoints.dwg");
const doc = cad.open("defpoints.dwg", { layout: "Model", auto_rotate: false });
const dec = doc.decompile();
doc.close();
return dec;
"#,
            &opts,
        )
        .unwrap_or_else(|e| panic!("defpoints decompile failed: {e}"));
        let dp_code = dec_dp["result"]["code"].as_str().expect("defpoints code");
        let dp_replay = eval_cad_script(
            &format!("{dp_code}\nreturn d.save(\"defpoints_replay.dwg\");"),
            &opts,
        )
        .unwrap_or_else(|e| panic!("defpoints replay failed: {e}\nCODE:\n{dp_code}"));
        assert_eq!(dp_replay["result"]["ok"], json!(true));
        assert_eq!(dp_replay["result"]["readback_verified"], json!(true));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn decompiler_filters_invisible_dynamic_members_and_mirrors_neg_z_inserts_and_polyline2d() {
        use acadrust::types::Vector3;
        let dir = std::env::temp_dir().join(format!("cadpeek_decompile_bug35_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");

        let mut src = acadrust::CadDocument::new();

        // 1. Dynamic block *U2 with 1 visible square and 1 invisible (hidden visibility state) giant square
        let mut dyn_br = acadrust::tables::BlockRecord::new("*U2".to_owned());
        dyn_br.handle = src.allocate_handle();
        let dyn_h = dyn_br.handle;
        src.block_records.add(dyn_br).expect("add *U2");
        let mut vis_pl = acadrust::entities::LwPolyline::from_points(vec![
            acadrust::types::Vector2::new(0.0, 0.0),
            acadrust::types::Vector2::new(10.0, 0.0),
            acadrust::types::Vector2::new(10.0, 10.0),
            acadrust::types::Vector2::new(0.0, 10.0),
        ]);
        vis_pl.is_closed = true;
        vis_pl.common.owner_handle = dyn_h;
        src.add_entity(acadrust::EntityType::LwPolyline(vis_pl)).expect("add vis");
        let mut hid_pl = acadrust::entities::LwPolyline::from_points(vec![
            acadrust::types::Vector2::new(0.0, 0.0),
            acadrust::types::Vector2::new(100.0, 0.0),
            acadrust::types::Vector2::new(100.0, 100.0),
            acadrust::types::Vector2::new(0.0, 100.0),
        ]);
        hid_pl.is_closed = true;
        hid_pl.common.invisible = true;
        hid_pl.common.owner_handle = dyn_h;
        src.add_entity(acadrust::EntityType::LwPolyline(hid_pl)).expect("add hidden");
        src.add_entity(acadrust::EntityType::Insert(
            Box::new(acadrust::entities::Insert::new("*U2", Vector3::ZERO)),
        ))
        .expect("insert *U2");

        // 2. -Z OCS mirrored INSERT of an asymmetric triangle block
        let mut leaf_br = acadrust::tables::BlockRecord::new("TRI".to_owned());
        leaf_br.handle = src.allocate_handle();
        let leaf_h = leaf_br.handle;
        src.block_records.add(leaf_br).expect("add TRI");
        let mut tri = acadrust::entities::LwPolyline::from_points(vec![
            acadrust::types::Vector2::new(0.0, 0.0),
            acadrust::types::Vector2::new(10.0, 0.0),
            acadrust::types::Vector2::new(0.0, 5.0),
        ]);
        tri.is_closed = true;
        tri.common.owner_handle = leaf_h;
        src.add_entity(acadrust::EntityType::LwPolyline(tri)).expect("add tri");

        let mut mirrored_ins = acadrust::entities::Insert::new("TRI", Vector3::new(-50.0, 10.0, 0.0))
            .with_scale(2.0, 1.0, 1.0)
            .with_rotation(30_f64.to_radians());
        mirrored_ins.normal = Vector3::new(0.0, 0.0, -1.0);
        src.add_entity(acadrust::EntityType::Insert(Box::new(mirrored_ins))).expect("add mirrored ins");

        // 3. Top-level Polyline2D (Bug #7 partial)
        let mut p2 = acadrust::entities::Polyline2D::new();
        p2.flags.set_closed(true);
        p2.add_vertex(acadrust::entities::Vertex2D::new(Vector3::new(200.0, 0.0, 0.0)));
        p2.add_vertex(acadrust::entities::Vertex2D::new(Vector3::new(220.0, 0.0, 0.0)));
        p2.add_vertex(acadrust::entities::Vertex2D::new(Vector3::new(220.0, 20.0, 0.0)));
        p2.add_vertex(acadrust::entities::Vertex2D::new(Vector3::new(200.0, 20.0, 0.0)));
        src.add_entity(acadrust::EntityType::Polyline2D(Box::new(p2))).expect("add poly2d");

        let src_dxf = dir.join("blocks_mirror_poly2d.dxf");
        acadrust::DxfWriter::new(&src).write_to_file(&src_dxf).expect("write dxf");

        let opts = CompilerEvalOpts { workspace: Some(dir.clone()), ..Default::default() };
        let dec1 = eval_cad_script(
            r#"
const doc = cad.open("blocks_mirror_poly2d.dxf", { layout: "Model", auto_rotate: false });
const origSummary = doc.summary();
const dec = doc.decompile();
doc.close();
return { origSummary, dec };
"#,
            &opts,
        )
        .unwrap_or_else(|e| panic!("decompile failed: {e}"));
        let code1 = dec1["result"]["dec"]["code"].as_str().expect("code1");
        assert_eq!(dec1["result"]["dec"]["loss_report"]["lossy"], json!(false), "{}", dec1["result"]["dec"]);
        let rep1 = eval_cad_script(
            &format!(
                r#"{code1}
const saved = d.save("replay.dxf");
const rep = cad.open("replay.dxf", {{ layout: "Model", auto_rotate: false }});
const repSummary = rep.summary();
rep.close();
return {{ saved, repSummary }};"#
            ),
            &opts,
        )
        .unwrap_or_else(|e| panic!("replay failed: {e}\nCODE:\n{code1}"));
        let orig_sum = &dec1["result"]["origSummary"];
        let rep_sum = &rep1["result"]["repSummary"];
        assert_eq!(rep1["result"]["saved"]["ok"], json!(true));
        assert_eq!(orig_sum["visible_entity_count"], rep_sum["visible_entity_count"]);
        let ob = orig_sum["bbox"].as_array().unwrap();
        let rb = rep_sum["bbox"].as_array().unwrap();
        for i in 0..4 {
            assert!(
                (ob[i].as_f64().unwrap() - rb[i].as_f64().unwrap()).abs() < 1e-4,
                "bbox[{i}] mismatch: orig={ob:?} rep={rb:?}"
            );
        }

        // 4. Nested blocks + rich block entities + ATTDEF/ATTRIB round-trip
        let nested_dec = eval_cad_script(
            r#"
const d = new cad.Drawing({ units: "mm" });
d.block("CHILD", b => b.circle(0, 0, 5));
d.block("PARENT", b => {
  b.insert("CHILD", 10, 0);
  b.attdef("TAG1", 0, 12, { height: 3, prompt: "Enter TAG1" });
  b.ellipse([0, 0], 15, 8);
  b.splineFit([[0, 0], [5, 5], [10, 0]]);
  b.hatch([[0, 0], [4, 0], [4, 4], [0, 4]], { pattern: "SOLID" });
});
d.insert("PARENT", 30, 40, { attrs: { TAG1: "HELLO" } });
d.save("nested_src.dwg");
const od = cad.open("nested_src.dwg", { layout: "Model", auto_rotate: false });
const dec = od.decompile();
od.close();
return dec;
"#,
            &opts,
        )
        .unwrap_or_else(|e| panic!("nested decompile failed: {e}"));
        assert_eq!(nested_dec["result"]["loss_report"]["lossy"], json!(false), "{}", nested_dec["result"]);
        let ncode = nested_dec["result"]["code"].as_str().expect("ncode");
        let nested_rep = eval_cad_script(
            &format!(
                r#"{ncode}
d.save("nested_replay.dwg");
const rd = cad.open("nested_replay.dwg", {{ layout: "Model", auto_rotate: false }});
const ins = rd.inserts();
const parentIns = ins.find(i => i.block === "PARENT");
const childKept = rd.decompile().code.includes('b.insert("CHILD"');
rd.close();
return {{ count: ins.length, attrs: parentIns ? parentIns.attrs : null, childKept }};"#
            ),
            &opts,
        )
        .unwrap_or_else(|e| panic!("nested replay failed: {e}\nCODE:\n{ncode}"));
        // `inserts()` lists the top-level PARENT only; the CHILD nested in its definition
        // survives the round trip inside the block, not as a reference of the layout (#1334).
        assert_eq!(nested_rep["result"]["count"], json!(1), "{nested_rep}");
        assert_eq!(nested_rep["result"]["childKept"], json!(true), "{nested_rep}");
        assert_eq!(nested_rep["result"]["attrs"]["TAG1"], json!("HELLO"), "{nested_rep}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn js_inserts_keep_every_value_of_a_repeated_attrib_tag() {
        // #1360: `attrs` keeps the first ATTRIB of a repeated tag, `attrib_entries` keeps them all.
        let dir = std::env::temp_dir().join(format!("cadpeek_dup_attrib_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let mut doc = acadrust::CadDocument::new();
        let mut blk = acadrust::tables::BlockRecord::new("REVTB".to_owned());
        blk.handle = doc.allocate_handle();
        let blk_h = blk.handle;
        doc.block_records.add(blk).expect("add block");
        let mut ln = acadrust::entities::Line::from_coords(0.0, 0.0, 0.0, 10.0, 0.0, 0.0);
        ln.common.owner_handle = blk_h;
        doc.add_entity(acadrust::EntityType::Line(ln)).expect("add block line");
        let rows = [("NAME", "ALICE"), ("NAME", "BOB"), ("REV", "A"), ("DATE", "2026-12-31")];
        for (block, attribs) in [("REVTB", &rows[..]), ("REVTB", &rows[2..])] {
            let mut ins = acadrust::entities::Insert::new(block, acadrust::Vector3::new(0.0, 0.0, 0.0));
            for (i, &(tag, value)) in attribs.iter().enumerate() {
                let mut att = acadrust::entities::AttributeEntity::default();
                att.common.handle = doc.allocate_handle();
                att.tag = tag.to_owned();
                att.value = value.to_owned();
                att.insertion_point = acadrust::Vector3::new(0.0, i as f64, 0.0);
                att.height = 1.0;
                ins.attributes.push(att);
            }
            doc.add_entity(acadrust::EntityType::Insert(Box::new(ins))).expect("add insert");
        }
        acadrust::DwgWriter::write_to_file(&dir.join("dup_attrib.dwg"), &doc).expect("write dwg");
        let opts = CompilerEvalOpts { workspace: Some(dir.clone()), ..Default::default() };
        let out = eval_cad_script(
            r#"
const od = cad.open("dup_attrib.dwg", { layout: "Model", auto_rotate: false });
const ins = od.inserts();
od.close();
return ins.map(i => ({ attrs: i.attrs, entries: i.attrib_entries || null }));
"#,
            &opts,
        )
        .unwrap_or_else(|e| panic!("inserts failed: {e}"));
        let rows_out = out["result"].as_array().expect("rows");
        assert_eq!(rows_out.len(), 2, "{out}");
        let dup = rows_out.iter().find(|r| r["attrs"].get("NAME").is_some()).expect("dup row");
        assert_eq!(dup["attrs"], json!({"NAME": "ALICE", "REV": "A", "DATE": "2026-12-31"}), "{out}");
        let values: Vec<_> = dup["entries"]
            .as_array()
            .unwrap_or_else(|| panic!("missing attrib_entries: {out}"))
            .iter()
            .map(|e| (e["tag"].as_str().unwrap(), e["value"].as_str().unwrap()))
            .collect();
        assert_eq!(values, rows);
        let plain = rows_out.iter().find(|r| r["attrs"].get("NAME").is_none()).expect("plain row");
        assert_eq!(plain["entries"], Value::Null, "{out}");
        assert_eq!(plain["attrs"], json!({"REV": "A", "DATE": "2026-12-31"}));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn decompiler_roundtrips_formatted_multileader_and_clamped_duplicate_cv_spline() {
        let dir = std::env::temp_dir().join(format!(
            "cadpeek_mleader_spline_rt_{}",
            std::process::id()
        ));
        let _ = std::fs::create_dir_all(&dir);
        let src_path = dir.join("mleader_spline_src.dwg");
        {
            let mut doc = acadrust::CadDocument::new();
            let mut ml = acadrust::entities::MultiLeaderBuilder::new()
                .text(r"MULTILEADER\PTEST\P123", acadrust::Vector3::new(100.0, 50.0, 0.0))
                .text_height(4.0)
                .leader_line(vec![
                    acadrust::Vector3::new(40.0, 10.0, 0.0),
                    acadrust::Vector3::new(100.0, 50.0, 0.0),
                ])
                .build();
            ml.context.leader_roots[0].connection_point = acadrust::Vector3::new(100.0, 50.0, 0.0);
            // As AutoCAD stores a leader with more than one line: at the middle of the first.
            let top = acadrust::entities::multileader::TextAttachmentType::MiddleOfTopLine;
            (ml.text_left_attachment, ml.text_right_attachment) = (top, top);
            (ml.context.text_left_attachment, ml.context.text_right_attachment) = (top, top);
            doc.add_entity(acadrust::EntityType::MultiLeader(Box::new(ml)))
                .expect("add multileader");

            let mut blk = acadrust::tables::BlockRecord::new("CHAIR_SP".to_owned());
            blk.handle = doc.allocate_handle();
            let blk_h = blk.handle;
            doc.block_records.add(blk).expect("add block");
            let mut sp = acadrust::entities::Spline::from_control_points(
                3,
                vec![
                    acadrust::Vector3::new(0.0, 0.0, 0.0),
                    acadrust::Vector3::new(0.0, 0.0, 0.0),
                    acadrust::Vector3::new(15.0, 10.0, 0.0),
                    acadrust::Vector3::new(30.0, 5.0, 0.0),
                    acadrust::Vector3::new(45.0, 0.0, 0.0),
                ],
            );
            sp.knots = vec![0.0, 0.0, 0.0, 0.0, 0.5, 1.0, 1.0, 1.0, 1.0];
            sp.flags.planar = true;
            sp.normal = acadrust::Vector3::UNIT_Z;
            sp.common.owner_handle = blk_h;
            doc.add_entity(acadrust::EntityType::Spline(Box::new(sp))).expect("add block spline");
            let ins = acadrust::entities::Insert::new("CHAIR_SP", acadrust::Vector3::new(200.0, 0.0, 0.0));
            doc.add_entity(acadrust::EntityType::Insert(Box::new(ins)))
                .expect("add insert");
            acadrust::DwgWriter::write_to_file(&src_path, &doc).expect("write src dwg");
        }
        let opts = CompilerEvalOpts { workspace: Some(dir.clone()), ..Default::default() };
        let dec = eval_cad_script(
            r#"
const doc = cad.open("mleader_spline_src.dwg", { layout: "Model", auto_rotate: false });
const d = doc.decompile();
doc.close();
return d;
"#,
            &opts,
        )
        .unwrap_or_else(|e| panic!("decompile failed: {e}"));
        let code = dec["result"]["code"].as_str().expect("code");
        // The `\P` line breaks come back as lines, not as spaces (#1338).
        assert!(code.contains(r#""MULTILEADER\nTEST\n123""#), "{code}");
        assert!(!code.contains("MULTILEADER TEST 123"), "{code}");
        assert_eq!(dec["result"]["loss_report"]["lossy"], json!(false), "{}", dec["result"]);
        let rep = eval_cad_script(
            &format!(
                r#"{code}
return d.save("mleader_spline_replay.dxf");"#
            ),
            &opts,
        )
        .unwrap_or_else(|e| panic!("replay failed: {e}\nCODE:\n{code}"));
        assert_eq!(rep["result"]["ok"], json!(true), "{rep}");
        let replayed = acadrust::DxfReader::from_file(dir.join("mleader_spline_replay.dxf"))
            .expect("open replay")
            .read()
            .expect("read replay");
        let texts: Vec<_> = replayed
            .entities()
            .filter_map(|e| match e {
                acadrust::EntityType::MultiLeader(ml) => Some((
                    ml.context.text_string.clone(),
                    [ml.text_left_attachment, ml.text_right_attachment],
                    [ml.context.text_left_attachment, ml.context.text_right_attachment],
                )),
                _ => None,
            })
            .collect();
        // The replay keeps the lines and where the leader lines meet them, so "not lossy" holds.
        let top = acadrust::entities::multileader::TextAttachmentType::MiddleOfTopLine;
        assert_eq!(texts, vec![(r"MULTILEADER\PTEST\P123".to_owned(), [top, top], [top, top])]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn decompiler_roundtrips_complex_custom_hatch_over_64_lines() {
        let dir = std::env::temp_dir().join(format!("cadpeek_hatch_78_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let opts = CompilerEvalOpts { workspace: Some(dir.clone()), ..Default::default() };
        let res = eval_cad_script(
            r#"
const d = new cad.Drawing({ units: "mm" });
const lines = [];
for (let i = 0; i < 80; i++) {
  lines.push({ angle_deg: (i * 3) % 180, base: [i * 0.1, 0], offset: [0, 5], dashes: [2, -1] });
}
d.hatch([[0, 0], [50, 0], [50, 50], [0, 50]], { pattern: "COMPLEX80", scale: 1, pattern_lines: lines });
d.save("hatch80.dwg");
const doc = cad.open("hatch80.dwg", { layout: "Model", auto_rotate: false });
const dec = doc.decompile();
doc.close();
return dec;
"#,
            &opts,
        )
        .unwrap_or_else(|e| panic!("decompile failed: {e}"));
        let code = res["result"]["code"].as_str().expect("code");
        let rep = eval_cad_script(
            &format!("{code}\nreturn d.save(\"hatch80_replay.dwg\");"),
            &opts,
        )
        .unwrap_or_else(|e| panic!("replay failed: {e}"));
        assert_eq!(rep["result"]["ok"], json!(true), "{rep}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
