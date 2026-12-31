//! Deterministic pure-Rust JavaScript/TypeScript execution VM for Maiyulao CAD.
//!
//! SWC parses JavaScript/TypeScript (erasing type annotations) into a linear,
//! serializable instruction bytecode executed by a sandboxed VM with deterministic
//! instruction fuel, hard heap byte limits, exact `line:col` stack traces with
//! source snippets, and zero-async synchronous host callbacks.

mod builtins;
pub mod compiler;
mod heap;
mod js_collections;
mod js_date;
mod js_functions;
mod js_locale;
mod js_methods;
mod js_value;
pub mod libraries;
mod prelude;
pub mod preflight;
mod promise;
mod resource_handle;
pub mod runtime;
#[cfg(test)]
mod tests;
mod values;
mod vm_eval;

pub use compiler::{compile, compile_entry, compile_with_libraries};
pub use preflight::{PreflightDiagnostic, PreflightReport, PreflightSeverity, preflight_source};
pub use runtime::{Action, ActionKind, Runtime, State};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use web_time::Instant;

/// A number as a script sees it in text: `String(n)`, ECMA-262 `Number::toString` in
/// radix 10. A host that reports a script's number back to it writes it with this, so the
/// text is the one the script itself would print (`1e20` reads `100000000000000000000`,
/// `Number.MAX_VALUE` reads `1.7976931348623157e+308`) whatever a JSON library would write.
pub fn js_number_to_string(x: f64) -> String {
    js_value::number_to_string(x)
}

/// Default deterministic instruction cap per execution (`5,000,000` instructions).
pub const DEFAULT_MAX_INSTRUCTIONS: usize = 5_000_000;
/// Default hard heap memory cap per execution (`64 MiB`).
pub const DEFAULT_MAX_HEAP_BYTES: usize = 64 * 1024 * 1024;
/// Default non-zero xorshift64 seed for deterministic `Math.random()`.
pub const DEFAULT_RANDOM_SEED: u64 = 0x9e37_79b9_7f4a_7c15;

/// Reserved property names tagging host-backed handle objects inside the VM heap.
pub const HANDLE_TYPE_PROP: &str = "__cad_handle_type";
pub const HANDLE_ID_PROP: &str = "__cad_handle_id";

/// Configuration for deterministic sandboxed JS/TS execution.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CadVmConfig {
    /// Maximum VM instructions allowed per execution (default: `5_000_000`).
    pub max_instructions: usize,
    /// Maximum heap memory budget in bytes (default: `64 * 1024 * 1024`).
    pub max_heap_bytes: usize,
    /// Deterministic non-zero seed for `Math.random()` (xorshift64).
    pub random_seed: u64,
    /// Deterministic epoch timestamp in ms for `Date.now()` / `new Date()`.
    pub fixed_now_ms: i64,
    /// Logical filename shown in compile/runtime diagnostics.
    pub filename: String,
    /// Optional map of known global namespace identifiers to allowed member names
    /// for static SWC AST preflight checks (default: empty).
    #[serde(default)]
    pub known_globals: BTreeMap<String, Vec<String>>,
}

impl Default for CadVmConfig {
    fn default() -> Self {
        Self {
            max_instructions: DEFAULT_MAX_INSTRUCTIONS,
            max_heap_bytes: DEFAULT_MAX_HEAP_BYTES,
            random_seed: DEFAULT_RANDOM_SEED,
            fixed_now_ms: 0,
            filename: "script.js".to_owned(),
            known_globals: BTreeMap::new(),
        }
    }
}

/// Phase-by-phase telemetry across preflight, compile, and execution.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct VmPhaseTelemetry {
    pub source_bytes: usize,
    pub ast_nodes: usize,
    pub preflight_us: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub preflight_warnings: Vec<PreflightDiagnostic>,
    pub compile_us: u64,
    pub compiled_functions: usize,
    pub compiled_instructions: usize,
    pub exec_us: u64,
    pub instructions_used: u64,
    pub instruction_limit: usize,
    pub heap_bytes_peak: usize,
    pub heap_limit_bytes: usize,
    pub gc_runs: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hot_lines: Vec<Value>,
}

/// One resolved source frame in a runtime stack trace.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VmStackFrame {
    pub function: String,
    pub line: usize,
    pub column: usize,
}

/// Structured compile-time or runtime VM error with source diagnostics.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct VmError {
    pub code: String,
    pub name: String,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub location: Option<Location>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stack: Vec<VmStackFrame>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub snippet: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hot_lines: Vec<Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub logs: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub telemetry: Option<VmPhaseTelemetry>,
    pub raw: Value,
}

impl std::fmt::Display for VmError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if let Some(loc) = &self.location {
            write!(
                f,
                "{} ({}:{}:{}): {}",
                self.name, self.code, loc.line, loc.column, self.message
            )?;
        } else {
            write!(f, "{} ({}): {}", self.name, self.code, self.message)?;
        }
        if let Some(snippet) = &self.snippet {
            if !snippet.is_empty() {
                write!(f, "\n{snippet}")?;
            }
        }
        Ok(())
    }
}

impl std::error::Error for VmError {}

/// Successful execution output returned by `CadVm::eval`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct VmOutput {
    pub value: Value,
    pub logs: Vec<String>,
    pub instructions_used: u64,
    pub heap_bytes_peak: usize,
    #[serde(default)]
    pub telemetry: VmPhaseTelemetry,
}

/// Return value from a synchronous host module call or handle method call.
#[derive(Clone, Debug)]
pub enum HostReturn {
    /// Plain JSON value converted directly into JS primitives, arrays, or objects.
    Json(Value),
    /// A host-managed handle object (`__cad_handle_type` + `__cad_handle_id`)
    /// with optional initial JSON properties (for example `content` + `path` + `complete`
    /// to also enable zero-I/O `.grep()`/`.slice()`/`.head()`/`.tail()`/`.outline()`).
    Handle {
        handle_type: String,
        handle_id: String,
        properties: serde_json::Map<String, Value>,
    },
}

impl HostReturn {
    pub fn into_json(self) -> Value {
        match self {
            Self::Json(v) => v,
            Self::Handle {
                handle_type,
                handle_id,
                mut properties,
            } => {
                properties.insert(HANDLE_TYPE_PROP.to_owned(), Value::String(handle_type));
                properties.insert(HANDLE_ID_PROP.to_owned(), Value::String(handle_id));
                Value::Object(properties)
            }
        }
    }
}

/// Synchronous in-process host bridge implemented by `cadpeek_rs` (no tokio, no subprocess).
pub trait CadVmHost {
    /// Return registered built-in module names and their exported method/constructor names
    /// (e.g. `"cad"` -> `["inspect", "query", "measure", "audit", "diff", "create", "edit", "open", "Drawing"]`).
    fn modules(&self) -> BTreeMap<String, Vec<String>>;

    /// Told before each `call_module` which line of the user program the call comes from.
    fn at_user_line(&mut self, _line: Option<usize>) {}

    /// Invoke a module function synchronously (e.g. `cad.inspect(args)` or `require("cad").open(path)`).
    fn call_module(
        &mut self,
        module: &str,
        method: &str,
        args: Vec<Value>,
    ) -> std::result::Result<HostReturn, String>;

    /// Invoke a method on a host-backed handle object synchronously
    /// (e.g. `doc.circle(0, 0, 100)` or `drawing.entities({ layer: "WALL" })`).
    fn call_handle(
        &mut self,
        handle_type: &str,
        handle_id: &str,
        method: &str,
        _args: Vec<Value>,
    ) -> std::result::Result<HostReturn, String> {
        Err(format!(
            "TypeError: {handle_type} handle '{handle_id}' has no method '{method}'"
        ))
    }
}

/// Minimal host with no registered external modules (for pure JS/TS scripts).
#[derive(Clone, Copy, Debug, Default)]
pub struct NoopHost;

impl CadVmHost for NoopHost {
    fn modules(&self) -> BTreeMap<String, Vec<String>> {
        BTreeMap::new()
    }

    fn call_module(
        &mut self,
        module: &str,
        method: &str,
        _args: Vec<Value>,
    ) -> std::result::Result<HostReturn, String> {
        Err(format!(
            "ReferenceError: module '{module}' method '{method}' is not available"
        ))
    }
}

/// High-level synchronous CAD JavaScript/TypeScript VM runner.
#[derive(Clone, Debug)]
pub struct CadVm {
    config: CadVmConfig,
}

impl Default for CadVm {
    fn default() -> Self {
        Self::new(CadVmConfig::default())
    }
}

impl CadVm {
    pub fn new(config: CadVmConfig) -> Self {
        Self { config }
    }

    pub fn config(&self) -> &CadVmConfig {
        &self.config
    }

    fn build_libraries(host: &dyn CadVmHost) -> libraries::Libraries {
        let mut libs = libraries::Libraries::new();
        for (module, methods) in host.modules() {
            let mut map = BTreeMap::new();
            for method in methods {
                map.insert(method.clone(), format!("{module}.{method}"));
            }
            libs.insert(module, map);
        }
        libs
    }

    /// Compile and validate script syntax/imports without executing side effects.
    pub fn check_syntax(
        &self,
        source: &str,
        host: &dyn CadVmHost,
    ) -> std::result::Result<Program, VmError> {
        let libs = Self::build_libraries(host);
        compile_with_libraries(source, libs).map_err(|err| compile_error_to_vm_error(err, source))
    }

    fn drive_runtime(
        rt: &mut Runtime,
        libs: &libraries::Libraries,
        host: &mut dyn CadVmHost,
    ) -> std::result::Result<Value, VmError> {
        let mut state = rt.start();
        loop {
            match state {
                State::Returned(value) => return Ok(value),
                State::Failed(raw) => return Err(runtime_json_to_vm_error(raw)),
                State::Waiting => {
                    let raw = json!({
                        "code": "ASYNC_UNRESOLVED",
                        "name": "Error",
                        "message": "script suspended on an unresolved promise in synchronous cad-vm"
                    });
                    return Err(runtime_json_to_vm_error(raw));
                }
                State::Action(action) => match action.kind {
                    ActionKind::Require { library } => {
                        if let Some(methods) = libs.get(&library) {
                            state = rt.provide_library(&library, methods.clone());
                        } else {
                            let available: Vec<String> = libs.keys().cloned().collect();
                            let err = json!({
                                "code": "MODULE_NOT_FOUND",
                                "name": "Error",
                                "message": format!(
                                    "module '{library}' is not registered (available: {})",
                                    available.join(", ")
                                )
                            });
                            state = rt.resume_and_next(err, true);
                        }
                    }
                    ActionKind::Tool { name, args } => {
                        let (module, method) = match name.split_once('.') {
                            Some((m, f)) => (m, f),
                            None => ("", name.as_str()),
                        };
                        host.at_user_line(rt.user_line());
                        match host.call_module(module, method, args) {
                            Ok(ret) => {
                                state = rt.resume_and_next(ret.into_json(), false);
                            }
                            Err(msg) => {
                                state = rt.resume_and_next(host_err_json(msg), true);
                            }
                        }
                    }
                    ActionKind::HandleMethod {
                        handle_type,
                        handle_id,
                        method,
                        args,
                    } => match host.call_handle(&handle_type, &handle_id, &method, args) {
                        Ok(ret) => {
                            state = rt.resume_and_next(ret.into_json(), false);
                        }
                        Err(msg) => {
                            state = rt.resume_and_next(host_err_json(msg), true);
                        }
                    },
                    ActionKind::Call { name, .. } => {
                        let err = json!({
                            "code": "UNSUPPORTED_VIRTUAL_CALL",
                            "name": "Error",
                            "message": format!("virtual host function '{name}' is unsupported in cad-vm")
                        });
                        state = rt.resume_and_next(err, true);
                    }
                },
            }
        }
    }

    fn run_preflight(
        &self,
        source: &str,
        registered_modules: &[String],
    ) -> std::result::Result<VmPhaseTelemetry, VmError> {
        let mut telemetry = VmPhaseTelemetry {
            source_bytes: source.len(),
            instruction_limit: self.config.max_instructions,
            heap_limit_bytes: self.config.max_heap_bytes,
            ..VmPhaseTelemetry::default()
        };
        let report = preflight_source(
            source,
            &self.config.filename,
            &self.config.known_globals,
            registered_modules,
        )?;
        telemetry.ast_nodes = report.ast_nodes;
        telemetry.preflight_us = report.preflight_us;
        telemetry.preflight_warnings = report.warnings;
        if !report.errors.is_empty() {
            return Err(preflight_errors_to_vm_error(&report.errors, source, telemetry));
        }
        Ok(telemetry)
    }

    fn finalize_runtime_telemetry(
        &self,
        rt: &Runtime,
        exec_us: u64,
        telemetry: &mut VmPhaseTelemetry,
        is_error: bool,
    ) {
        telemetry.exec_us = exec_us;
        telemetry.instructions_used = rt.total_instructions();
        telemetry.heap_bytes_peak = rt.heap_bytes_peak();
        telemetry.gc_runs = rt.gc_runs();
        let near_budget = self.config.max_instructions > 0
            && telemetry.instructions_used.saturating_mul(2)
                >= self.config.max_instructions as u64;
        if is_error || near_budget {
            telemetry.hot_lines = rt.hot_lines_snapshot(8);
        }
    }

    /// Compile and execute a JS/TS script synchronously against `host`.
    pub fn eval(
        &self,
        source: &str,
        host: &mut dyn CadVmHost,
    ) -> std::result::Result<VmOutput, VmError> {
        let libs = Self::build_libraries(host);
        let registered_modules: Vec<String> = libs.keys().cloned().collect();
        let mut telemetry = self.run_preflight(source, &registered_modules)?;

        let compile_start = Instant::now();
        let program = match compile_with_libraries(source, libs.clone()) {
            Ok(prog) => {
                telemetry.compile_us = elapsed_us(compile_start);
                telemetry.compiled_functions = prog.function_count();
                telemetry.compiled_instructions = prog.instruction_count();
                prog
            }
            Err(err) => {
                telemetry.compile_us = elapsed_us(compile_start);
                let mut vm_err = compile_error_to_vm_error(err, source);
                vm_err.telemetry = Some(telemetry);
                return Err(vm_err);
            }
        };

        let mut rt = match Runtime::new_with_config(program, ENTRY, Vec::new(), &self.config) {
            Ok(rt) => rt,
            Err(err) => {
                let mut vm_err = runtime_init_error(err);
                vm_err.telemetry = Some(telemetry);
                return Err(vm_err);
            }
        };

        let exec_start = Instant::now();
        let value = match Self::drive_runtime(&mut rt, &libs, host) {
            Ok(v) => v,
            Err(mut err) => {
                self.finalize_runtime_telemetry(&rt, elapsed_us(exec_start), &mut telemetry, true);
                if err.hot_lines.is_empty() {
                    err.hot_lines = telemetry.hot_lines.clone();
                } else {
                    telemetry.hot_lines = err.hot_lines.clone();
                }
                err.logs = rt.logs().to_vec();
                err.telemetry = Some(telemetry);
                return Err(err);
            }
        };
        self.finalize_runtime_telemetry(&rt, elapsed_us(exec_start), &mut telemetry, false);
        Ok(VmOutput {
            value,
            logs: rt.logs().to_vec(),
            instructions_used: telemetry.instructions_used,
            heap_bytes_peak: telemetry.heap_bytes_peak,
            telemetry,
        })
    }

    /// Execute a host bootstrap JS script (defining rich JS classes/helpers such as
    /// `class Drawing` and `class EditTransaction` on top of native host primitives)
    /// and register its returned object BOTH as `globalThis[module_name]` AND as the
    /// live module export object for `require(module_name)` / `import ... from "<module_name>"`,
    /// then compile and execute `user_source` on the SAME VM Heap with independent
    /// 1-based line:column source locations for `user_source`.
    pub fn eval_with_module_bootstrap(
        &self,
        module_name: &str,
        bootstrap_js: &str,
        user_source: &str,
        host: &mut dyn CadVmHost,
    ) -> std::result::Result<VmOutput, VmError> {
        let libs = Self::build_libraries(host);
        let mut registered_modules: Vec<String> = libs.keys().cloned().collect();
        if !registered_modules.iter().any(|m| m == module_name) {
            registered_modules.push(module_name.to_owned());
        }
        let mut telemetry = self.run_preflight(user_source, &registered_modules)?;

        let mut user_libs = libs.clone();
        user_libs.remove(module_name);

        // Compile user_source first so syntax errors report exact 1-based user line:col
        // without running bootstrap side effects.
        let compile_start = Instant::now();
        let user_program = match compile_user_for_bootstrap(user_source, user_libs, module_name) {
            Ok(prog) => {
                telemetry.compiled_functions = prog.function_count();
                telemetry.compiled_instructions = prog.instruction_count();
                prog
            }
            Err(err) => {
                telemetry.compile_us = elapsed_us(compile_start);
                let mut vm_err = compile_error_to_vm_error(err, user_source);
                vm_err.telemetry = Some(telemetry);
                return Err(vm_err);
            }
        };
        let boot_snapshot =
            cached_bootstrap_snapshot(module_name, bootstrap_js, &libs, &self.config);
        let mut rt = match boot_snapshot {
            Ok(Some((snapshot, boot_obj_id))) => {
                telemetry.compile_us = elapsed_us(compile_start);
                let mut cloned = (*snapshot).clone();
                if let Err(err) = cloned.mount_user_on_bootstrap(
                    module_name,
                    boot_obj_id,
                    user_program,
                    &self.config,
                ) {
                    let mut vm_err = runtime_init_error(err);
                    vm_err.telemetry = Some(telemetry);
                    return Err(vm_err);
                }
                cloned
            }
            Ok(None) => {
                let boot_program = match cached_bootstrap_program(bootstrap_js, &libs) {
                    Ok(prog) => prog,
                    Err(err) => {
                        telemetry.compile_us = elapsed_us(compile_start);
                        let mut vm_err = compile_error_to_vm_error(err, bootstrap_js);
                        vm_err.telemetry = Some(telemetry);
                        return Err(vm_err);
                    }
                };
                telemetry.compile_us = elapsed_us(compile_start);
                let mut rt =
                    match Runtime::new_with_config(boot_program, ENTRY, Vec::new(), &self.config) {
                        Ok(rt) => rt,
                        Err(err) => {
                            let mut vm_err = runtime_init_error(err);
                            vm_err.telemetry = Some(telemetry);
                            return Err(vm_err);
                        }
                    };
                rt.set_skip_gc_on_suspend(true);
                rt.set_retain_root_vm_value(true);
                if let Err(mut err) = Self::drive_runtime(&mut rt, &libs, host) {
                    err.logs = rt.logs().to_vec();
                    err.telemetry = Some(telemetry);
                    return Err(err);
                }
                let Some(boot_obj_id) = rt.take_root_vm_value_id() else {
                    let raw = json!({
                        "code": "BOOTSTRAP_ERROR",
                        "name": "TypeError",
                        "message": format!(
                            "bootstrap script for module '{module_name}' must return an object"
                        )
                    });
                    let mut err = runtime_json_to_vm_error(raw);
                    err.telemetry = Some(telemetry);
                    return Err(err);
                };
                if let Err(err) = rt
                    .finalize_bootstrap_snapshot(module_name, boot_obj_id)
                    .and_then(|()| {
                        rt.mount_user_on_bootstrap(
                            module_name,
                            boot_obj_id,
                            user_program,
                            &self.config,
                        )
                    })
                {
                    let mut vm_err = runtime_init_error(err);
                    vm_err.telemetry = Some(telemetry);
                    return Err(vm_err);
                }
                rt
            }
            Err(err) => {
                telemetry.compile_us = elapsed_us(compile_start);
                let mut vm_err = compile_error_to_vm_error(err, bootstrap_js);
                vm_err.telemetry = Some(telemetry);
                return Err(vm_err);
            }
        };
        // `CadVm` drives the user phase synchronously in memory and never
        // persists the suspended `Runtime`, so the per-suspension full-heap
        // compaction (meant for host snapshots) would cost O(host calls x heap)
        // over the whole stdlib heap. Keep the pre-split policy: skip it and let
        // the allocation-driven in-run collector bound the heap.
        rt.set_skip_gc_on_suspend(true);

        let exec_start = Instant::now();
        let value = match Self::drive_runtime(&mut rt, &libs, host) {
            Ok(v) => v,
            Err(mut err) => {
                self.finalize_runtime_telemetry(&rt, elapsed_us(exec_start), &mut telemetry, true);
                if err.hot_lines.is_empty() {
                    err.hot_lines = telemetry.hot_lines.clone();
                } else {
                    telemetry.hot_lines = err.hot_lines.clone();
                }
                remap_error_to_user_frame(&mut err, user_source, bootstrap_js);
                err.logs = rt.logs().to_vec();
                err.telemetry = Some(telemetry);
                return Err(err);
            }
        };
        self.finalize_runtime_telemetry(&rt, elapsed_us(exec_start), &mut telemetry, false);
        Ok(VmOutput {
            value,
            logs: rt.logs().to_vec(),
            instructions_used: telemetry.instructions_used,
            heap_bytes_peak: telemetry.heap_bytes_peak,
            telemetry,
        })
    }
}

pub(crate) fn hex_lower(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

/// Process-wide bound on distinct bootstrap entries in each bootstrap cache.
///
/// A host normally registers one bootstrap (`cad_stdlib.js`) under one
/// `CadVmConfig`, so a handful of entries covers every steady-state caller;
/// the bound only keeps long-lived embedders that cycle through many
/// bootstrap/config combinations from growing memory without limit.
const BOOTSTRAP_CACHE_CAPACITY: usize = 8;

/// Least-recently-used map shared by the bootstrap program and snapshot caches.
///
/// Evicting only the coldest entry (instead of clearing the whole map at
/// capacity) keeps the hot `cad_stdlib.js` entry resident when a ninth key
/// appears, so alternating callers cannot thrash every entry.
struct BootstrapLru<V> {
    tick: u64,
    entries: BTreeMap<String, (u64, V)>,
}

impl<V: Clone> BootstrapLru<V> {
    fn new() -> Self {
        Self {
            tick: 0,
            entries: BTreeMap::new(),
        }
    }

    fn get(&mut self, key: &str) -> Option<V> {
        self.tick = self.tick.saturating_add(1);
        let tick = self.tick;
        let entry = self.entries.get_mut(key)?;
        entry.0 = tick;
        Some(entry.1.clone())
    }

    fn insert(&mut self, key: String, value: V) {
        self.tick = self.tick.saturating_add(1);
        if !self.entries.contains_key(&key) && self.entries.len() >= BOOTSTRAP_CACHE_CAPACITY {
            let coldest = self
                .entries
                .iter()
                .min_by_key(|(_, (tick, _))| *tick)
                .map(|(k, _)| k.clone());
            if let Some(coldest) = coldest {
                self.entries.remove(&coldest);
            }
        }
        self.entries.insert(key, (self.tick, value));
    }

    #[cfg(test)]
    fn contains(&self, key: &str) -> bool {
        self.entries.contains_key(key)
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.entries.len()
    }
}

/// Content digest of every input that determines a bootstrap cache entry.
/// Each part is length-prefixed so adjacent parts can never alias.
fn bootstrap_digest(parts: &[&[u8]], libs: &libraries::Libraries) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    for part in parts.iter().copied() {
        hasher.update((part.len() as u64).to_le_bytes());
        hasher.update(part);
    }
    for (module, methods) in libs {
        hasher.update([0u8]);
        hasher.update(module.as_bytes());
        for (k, v) in methods {
            hasher.update([1u8]);
            hasher.update(k.as_bytes());
            hasher.update([2u8]);
            hasher.update(v.as_bytes());
        }
    }
    hex_lower(&hasher.finalize())
}

/// A finalized bootstrap `Runtime` and the id of the object it returned.
type BootstrapSnapshot = (std::sync::Arc<Runtime>, heap::HeapId);

/// One snapshot-cache entry: the outcome of running a bootstrap without a host
/// under `built_budget` instructions.
///
/// The instruction budget is deliberately *not* part of the cache key. During a
/// run the budget is only ever compared against the fuel left (`fuel == 0`
/// before each instruction, and `count > fuel` for the `Array.prototype.fill`
/// fast path), so it decides *whether* a bootstrap finishes, never *what* state
/// it finishes in. Callers derive the budget per call (MCP `cad_eval` maps
/// `timeout_ms` to `timeout_ms * 500`, PyO3 `eval_cad(max_instructions=...)`),
/// and keying on it rebuilt the whole stdlib snapshot for every distinct value
/// and evicted the hot entry. Instead the entry records what the bootstrap
/// charged, and [`snapshot_reuse`] answers each caller exactly as a live
/// bootstrap under that caller's budget would.
#[derive(Clone)]
struct SnapshotEntry {
    built_budget: usize,
    /// The snapshot and the instructions its bootstrap charged, or `None` when
    /// the hostless run did not end in a clean pure return.
    outcome: Option<(BootstrapSnapshot, u64)>,
}

/// How a cached bootstrap outcome serves a caller with a given budget.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SnapshotReuse {
    /// Clone the snapshot: a live bootstrap under this budget ends in the same state.
    Clone,
    /// Run the bootstrap live, which reports the outcome with its own classification.
    Live,
    /// The entry was built under a smaller budget and failed; a larger budget may succeed.
    Rebuild,
}

/// Decide how an entry built under `built_budget` (that charged `charged`
/// instructions when it succeeded) serves a caller with `budget`.
///
/// Fuel only ever decreases, so a successful run under `built_budget` is
/// replayed identically under any `budget >= built_budget`. Under a smaller
/// budget the run is still identical while fuel never reaches zero, i.e. when
/// `charged < budget`; otherwise (`charged >= budget`) the live run decides,
/// so the exact exhaustion boundary is never guessed from the cache.
fn snapshot_reuse(built_budget: usize, charged: Option<u64>, budget: usize) -> SnapshotReuse {
    match charged {
        Some(charged) if budget >= built_budget || charged < budget as u64 => SnapshotReuse::Clone,
        Some(_) => SnapshotReuse::Live,
        None if budget > built_budget => SnapshotReuse::Rebuild,
        None => SnapshotReuse::Live,
    }
}

/// Cache key of a bootstrap snapshot: every input that shapes the finished
/// bootstrap heap (module name, source, registered libraries, heap limit,
/// `Math.random()` seed, `Date.now()`), and not the instruction budget, which
/// [`snapshot_reuse`] handles per call.
fn bootstrap_snapshot_key(
    module_name: &str,
    bootstrap_js: &str,
    libs: &libraries::Libraries,
    config: &CadVmConfig,
) -> String {
    let heap_limit = (config.max_heap_bytes as u64).to_le_bytes();
    let seed = config.random_seed.to_le_bytes();
    let now = config.fixed_now_ms.to_le_bytes();
    bootstrap_digest(
        &[
            b"snapshot".as_slice(),
            module_name.as_bytes(),
            bootstrap_js.as_bytes(),
            heap_limit.as_slice(),
            seed.as_slice(),
            now.as_slice(),
        ],
        libs,
    )
}

/// Pre-warm pure bootstrap scripts (those that only `require(...)` registered
/// libraries without issuing host tool/handle calls) into a reusable `Runtime`
/// snapshot so each `eval_with_module_bootstrap` call clones the initialized
/// heap instead of re-executing the entire stdlib.
///
/// Every config field that shapes the finished bootstrap state (heap limit,
/// `Math.random()` seed, `Date.now()`) is part of the key, so a warm clone is
/// byte-for-byte the state a live bootstrap would have produced for that call,
/// including the PRNG position the user phase continues from. The instruction
/// budget only decides whether the bootstrap finishes; see [`SnapshotEntry`].
fn cached_bootstrap_snapshot(
    module_name: &str,
    bootstrap_js: &str,
    libs: &libraries::Libraries,
    config: &CadVmConfig,
) -> anyhow::Result<Option<BootstrapSnapshot>> {
    use std::sync::{Mutex, OnceLock};
    static CACHE: OnceLock<Mutex<BootstrapLru<SnapshotEntry>>> = OnceLock::new();

    let budget = config.max_instructions;
    let key = bootstrap_snapshot_key(module_name, bootstrap_js, libs, config);
    let cache = CACHE.get_or_init(|| Mutex::new(BootstrapLru::new()));
    if let Ok(mut guard) = cache.lock() {
        if let Some(entry) = guard.get(&key) {
            let charged = entry.outcome.as_ref().map(|(_, charged)| *charged);
            match snapshot_reuse(entry.built_budget, charged, budget) {
                SnapshotReuse::Clone => return Ok(entry.outcome.map(|(snapshot, _)| snapshot)),
                SnapshotReuse::Live => return Ok(None),
                SnapshotReuse::Rebuild => {}
            }
        }
    }

    // Only compile errors propagate: they are reported against the bootstrap
    // source exactly as the live path would.
    let boot_program = cached_bootstrap_program(bootstrap_js, libs)?;
    let outcome = build_bootstrap_snapshot(module_name, boot_program, libs, config);
    let snapshot = outcome.as_ref().map(|(snapshot, _)| snapshot.clone());
    if let Ok(mut guard) = cache.lock() {
        guard.insert(
            key,
            SnapshotEntry {
                built_budget: budget,
                outcome,
            },
        );
    }
    Ok(snapshot)
}

/// Run a compiled bootstrap without a host. Any runtime-phase outcome that is
/// not a clean pure return (init failure, uncaught throw, unknown library,
/// stateful host call, unresolved promise, non-object result, finalize
/// failure) yields `None`, so the caller falls back to live execution, which
/// reports it with the same error classification, logs and telemetry as an
/// uncached bootstrap instead of mislabelling it as a compile error.
fn build_bootstrap_snapshot(
    module_name: &str,
    boot_program: Program,
    libs: &libraries::Libraries,
    config: &CadVmConfig,
) -> Option<(BootstrapSnapshot, u64)> {
    let mut rt = Runtime::new_with_config(boot_program, ENTRY, Vec::new(), config).ok()?;
    rt.set_skip_gc_on_suspend(true);
    rt.set_retain_root_vm_value(true);
    let mut state = rt.start();
    loop {
        match state {
            State::Returned(_) => {
                let boot_obj_id = rt.take_root_vm_value_id()?;
                // Read before finalizing: what the bootstrap phase charged.
                let charged = rt.total_instructions();
                rt.finalize_bootstrap_snapshot(module_name, boot_obj_id).ok()?;
                return Some(((std::sync::Arc::new(rt), boot_obj_id), charged));
            }
            State::Action(action) => match action.kind {
                ActionKind::Require { library } => {
                    let methods = libs.get(&library)?;
                    state = rt.provide_library(&library, methods.clone());
                }
                ActionKind::Tool { .. }
                | ActionKind::HandleMethod { .. }
                | ActionKind::Call { .. } => {
                    // Bootstrap depends on stateful host calls; fall back to live execution.
                    return None;
                }
            },
            State::Failed(_) | State::Waiting => return None,
        }
    }
}

/// User code mounted on a module bootstrap may not declare functions under
/// [`runtime::BOOT_FUNCTION_PREFIX`]: such a function would replace the renamed
/// bootstrap function of the same id and be attributed to bootstrap source.
/// Reported as a `SyntaxError` at the function, before the bootstrap runs.
fn compile_user_for_bootstrap(
    user_source: &str,
    libs: libraries::Libraries,
    module_name: &str,
) -> anyhow::Result<Program> {
    let program = compiler::compile_with_bootstrap_module(user_source, libs, module_name)?;
    match reserved_boot_function_error(&program) {
        Some(err) => Err(err),
        None => Ok(program),
    }
}

fn reserved_boot_function_error(program: &Program) -> Option<anyhow::Error> {
    let (id, function) = program
        .functions
        .iter()
        .find(|(id, _)| id.starts_with(runtime::BOOT_FUNCTION_PREFIX))?;
    let at = function
        .code
        .first()
        .map_or(Location { line: 0, column: 0 }, |inst| inst.at.clone());
    Some(anyhow::anyhow!(
        "TS_PROGRAM {}:{}: function '{}' uses the prefix '{}' reserved for module bootstrap code; rename it",
        at.line,
        at.column,
        id.split('@').next().unwrap_or(id),
        runtime::BOOT_FUNCTION_PREFIX
    ))
}

fn cached_bootstrap_program(
    bootstrap_js: &str,
    libs: &libraries::Libraries,
) -> anyhow::Result<Program> {
    use std::sync::{Mutex, OnceLock};
    static CACHE: OnceLock<Mutex<BootstrapLru<Program>>> = OnceLock::new();

    let key = bootstrap_digest(&[b"program".as_slice(), bootstrap_js.as_bytes()], libs);
    let cache = CACHE.get_or_init(|| Mutex::new(BootstrapLru::new()));
    if let Ok(mut guard) = cache.lock() {
        if let Some(prog) = guard.get(&key) {
            return Ok(prog);
        }
    }
    let compiled = compile_with_libraries(bootstrap_js, libs.clone())?;
    if let Ok(mut guard) = cache.lock() {
        guard.insert(key, compiled.clone());
    }
    Ok(compiled)
}

fn host_err_json(msg: String) -> Value {
    if let Ok(parsed) = serde_json::from_str::<Value>(&msg) {
        if parsed.is_object() {
            return parsed;
        }
    }
    let (name, text) = msg
        .split_once(": ")
        .filter(|(cls, _)| vm_eval::ERROR_CLASSES.contains(cls))
        .map(|(cls, rest)| (cls.to_owned(), rest.to_owned()))
        .unwrap_or_else(|| ("Error".to_owned(), msg));
    json!({
        "code": "HOST_ERROR",
        "name": name,
        "message": text,
    })
}

fn elapsed_us(start: Instant) -> u64 {
    u64::try_from(start.elapsed().as_micros()).unwrap_or(u64::MAX)
}

fn preflight_errors_to_vm_error(
    errors: &[PreflightDiagnostic],
    source: &str,
    telemetry: VmPhaseTelemetry,
) -> VmError {
    let Some(first) = errors.first() else {
        let raw = json!({
            "code": "PREFLIGHT_ERROR",
            "name": "PreflightError",
            "message": "preflight validation failed",
            "diagnostics": errors,
        });
        return VmError {
            code: "PREFLIGHT_ERROR".to_owned(),
            name: "PreflightError".to_owned(),
            message: "preflight validation failed".to_owned(),
            location: None,
            stack: Vec::new(),
            snippet: None,
            hot_lines: Vec::new(),
            logs: Vec::new(),
            telemetry: Some(telemetry),
            raw,
        };
    };
    let location = Some(Location {
        line: first.line,
        column: first.column,
    });
    let snippet = format_source_snippet(source, first.line, first.column);
    let mut message = match &first.suggestion {
        Some(suggestion) => format!("{}: {} {}", first.code, first.message, suggestion),
        None => format!("{}: {}", first.code, first.message),
    };
    if errors.len() > 1 {
        message.push_str(&format!(" (+{} more preflight error(s))", errors.len() - 1));
    }
    let raw = json!({
        "code": "PREFLIGHT_ERROR",
        "name": "PreflightError",
        "message": message,
        "location": location,
        "snippet": snippet,
        "diagnostics": errors,
    });
    VmError {
        code: "PREFLIGHT_ERROR".to_owned(),
        name: "PreflightError".to_owned(),
        message,
        location,
        stack: Vec::new(),
        snippet,
        hot_lines: Vec::new(),
        logs: Vec::new(),
        telemetry: Some(telemetry),
        raw,
    }
}

fn runtime_init_error(err: anyhow::Error) -> VmError {
    let message = format!("{err:#}");
    let raw = json!({
        "code": "VM_INIT_ERROR",
        "name": "Error",
        "message": message,
    });
    VmError {
        code: "VM_INIT_ERROR".to_owned(),
        name: "Error".to_owned(),
        message,
        location: None,
        stack: Vec::new(),
        snippet: None,
        hot_lines: Vec::new(),
        logs: Vec::new(),
        telemetry: None,
        raw,
    }
}

fn compile_error_to_vm_error(err: anyhow::Error, source: &str) -> VmError {
    let full = format!("{err:#}");
    if let Some(msg) = full.strip_prefix("SOURCE_TOO_LARGE: ") {
        let message = msg.to_owned();
        let raw = json!({
            "code": "SOURCE_TOO_LARGE",
            "name": "RangeError",
            "message": message,
        });
        return VmError {
            code: "SOURCE_TOO_LARGE".to_owned(),
            name: "RangeError".to_owned(),
            message,
            location: None,
            stack: Vec::new(),
            snippet: None,
            hot_lines: Vec::new(),
            logs: Vec::new(),
            telemetry: None,
            raw,
        };
    }
    let location = parse_compile_location(&full);
    let snippet = location
        .as_ref()
        .and_then(|loc| format_source_snippet(source, loc.line, loc.column));
    let raw = json!({
        "code": "SYNTAX_ERROR",
        "name": "SyntaxError",
        "message": full,
        "location": location,
        "snippet": snippet,
    });
    VmError {
        code: "SYNTAX_ERROR".to_owned(),
        name: "SyntaxError".to_owned(),
        message: full,
        location,
        stack: Vec::new(),
        snippet,
        hot_lines: Vec::new(),
        logs: Vec::new(),
        telemetry: None,
        raw,
    }
}

fn parse_compile_location(message: &str) -> Option<Location> {
    let rest = message.strip_prefix("TS_PROGRAM ")?;
    let (coords, _) = rest.split_once(':')?;
    let line = coords.trim().parse::<usize>().ok()?;
    let after_line = rest.split_once(':')?.1;
    let col_str = after_line.split_once(':')?.0;
    let column = col_str.trim().parse::<usize>().ok()?;
    Some(Location { line, column })
}

fn runtime_json_to_vm_error(raw: Value) -> VmError {
    let name = raw
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("Error")
        .to_owned();
    let code = raw
        .get("code")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .unwrap_or_else(|| {
            if name == "Error" {
                "RUNTIME_ERROR".to_owned()
            } else {
                name.to_uppercase()
            }
        });
    let message = raw
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or("runtime error")
        .to_owned();
    let location = raw
        .get("location")
        .and_then(|v| serde_json::from_value::<Location>(v.clone()).ok())
        .filter(|l| l.line > 0);
    let stack = raw
        .get("stack")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| {
                    let function = item.get("function")?.as_str()?.to_owned();
                    let line = item.get("line").and_then(Value::as_u64).unwrap_or(0) as usize;
                    let column = item.get("column").and_then(Value::as_u64).unwrap_or(0) as usize;
                    Some(VmStackFrame {
                        function,
                        line,
                        column,
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    let snippet = raw
        .get("snippet")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let hot_lines = raw
        .get("hot_lines")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    VmError {
        code,
        name,
        message,
        location,
        stack,
        snippet,
        hot_lines,
        logs: Vec::new(),
        telemetry: None,
        raw,
    }
}

/// When a runtime error originates inside a bootstrap stdlib wrapper method
/// (e.g. `cad_stdlib.js:1128`), hoist the top-level diagnostic `location` and
/// `snippet` onto the outermost user-script frame so AI sees its own failing line.
fn remap_error_to_user_frame(err: &mut VmError, user_source: &str, bootstrap_js: &str) {
    let user_line_count = user_source.lines().count();
    let loc_in_bootstrap = err
        .location
        .as_ref()
        .is_some_and(|l| l.line > user_line_count || err.snippet.as_deref().is_some_and(|s| {
            bootstrap_js
                .lines()
                .nth(l.line.saturating_sub(1))
                .is_some_and(|bl| !bl.trim().is_empty() && s.contains(bl.trim()))
                && user_source
                    .lines()
                    .nth(l.line.saturating_sub(1))
                    .is_none_or(|ul| !s.contains(ul.trim()) || ul.trim().is_empty())
        }));
    if !loc_in_bootstrap {
        return;
    }
    let Some(user_frame) = err
        .stack
        .iter()
        .find(|f| !f.function.contains("/method:") && f.line > 0 && f.line <= user_line_count)
    else {
        return;
    };
    let loc = Location {
        line: user_frame.line,
        column: user_frame.column.max(1),
    };
    err.snippet = format_source_snippet(user_source, loc.line, loc.column);
    err.location = Some(loc);
}

/// Format a caret-annotated single-line source snippet for 1-based `(line, column)`.
pub(crate) fn format_source_snippet(
    source: &str,
    line_1based: usize,
    col_1based: usize,
) -> Option<String> {
    if line_1based == 0 {
        return None;
    }
    let line_text = source.lines().nth(line_1based.saturating_sub(1))?;
    let chars: Vec<char> = line_text.chars().collect();
    if chars.is_empty() {
        return None;
    }
    const MAX_SNIPPET_WIDTH: usize = 160;
    let col0 = col_1based.saturating_sub(1).min(chars.len());
    let (start, end) = if chars.len() <= MAX_SNIPPET_WIDTH {
        (0, chars.len())
    } else {
        let s = col0.saturating_sub(60);
        let e = (s + MAX_SNIPPET_WIDTH).min(chars.len());
        (e.saturating_sub(MAX_SNIPPET_WIDTH), e)
    };
    let prefix = if start > 0 { "..." } else { "" };
    let suffix = if end < chars.len() { "..." } else { "" };
    let window: String = chars[start..end].iter().collect();
    let caret_offset = prefix.len() + (col0 - start);
    Some(format!(
        "  {line_1based:>4} | {prefix}{window}{suffix}\n       | {}^",
        " ".repeat(caret_offset)
    ))
}

static NEXT_ACTION_SEQ: AtomicU64 = AtomicU64::new(1);

pub(crate) fn next_action_id() -> String {
    let seq = NEXT_ACTION_SEQ.fetch_add(1, Ordering::Relaxed);
    format!("cad-action-{seq}")
}

pub(crate) fn host_qualified_hint(_name: &str) -> Option<String> {
    None
}

pub const VERSION: u32 = 15;

pub(crate) fn js_prototype_global(name: &str) -> bool {
    matches!(
        name,
        "Symbol"
            | "Object"
            | "Function"
            | "Array"
            | "String"
            | "Number"
            | "Boolean"
            | "Date"
            | "RegExp"
            | "Promise"
            | "Map"
            | "Set"
            | "WeakMap"
            | "WeakSet"
            | "globalThis"
    ) || vm_eval::ERROR_CLASSES.contains(&name)
}

/// Id of the function formed by a program's top-level statements. It is not
/// a JavaScript identifier, so no declared function can take it.
pub const ENTRY: &str = "<module>";

/// A module implementation's top-level statements.
pub const MODULE_INIT: &str = "<module-init>";

fn number_value(value: f64) -> Value {
    if value.fract() == 0.0 && value >= 0.0 && value < (u64::MAX as f64) {
        json!(value as u64)
    } else if value.fract() == 0.0 && value < 0.0 && value >= (i64::MIN as f64) {
        json!(value as i64)
    } else {
        json!(value)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Location {
    pub line: usize,
    pub column: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Program {
    pub version: u32,
    pub source: String,
    #[serde(default)]
    pub prelude_hash: String,
    pub functions: BTreeMap<String, Function>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub commonjs: bool,
}

impl Program {
    /// Count of compiled user functions (excluding internal `$$` prelude helpers).
    pub fn function_count(&self) -> usize {
        self.functions
            .keys()
            .filter(|name| !name.starts_with("$$"))
            .count()
    }

    /// Total compiled bytecode instructions across user functions (excluding `$$` prelude).
    pub fn instruction_count(&self) -> usize {
        self.functions
            .iter()
            .filter(|(name, _)| !name.starts_with("$$"))
            .map(|(_, func)| func.code.len())
            .sum()
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Function {
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub virtual_task: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub partial_virtual: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub module_task: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub explicit_module: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub uses: Vec<String>,
    #[serde(default)]
    pub leaf_tools: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub leaf_libraries: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skills: Vec<String>,
    pub params: Vec<String>,
    #[serde(default)]
    pub arguments_object: bool,
    #[serde(default)]
    pub rest_parameter: Option<usize>,
    #[serde(default)]
    pub parameter_scope: bool,
    #[serde(default)]
    pub parameter_lexical: Vec<String>,
    #[serde(default)]
    pub vars: Vec<String>,
    #[serde(default)]
    pub lexical: Vec<String>,
    #[serde(default)]
    pub module: bool,
    #[serde(default)]
    pub is_async: bool,
    #[serde(default)]
    pub is_generator: bool,
    #[serde(default)]
    pub lexical_this: bool,
    #[serde(default)]
    pub length: usize,
    #[serde(default)]
    pub constructable: bool,
    #[serde(default)]
    pub self_name: Option<String>,
    pub code: Vec<Instruction>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Instruction {
    pub at: Location,
    pub op: Op,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Op {
    Set(String, Expr),
    Declare(String, Expr),
    EnterScope(Vec<String>),
    EnterFunctionBody,
    LeaveScope,
    CopyScope,
    SetMember {
        object: Expr,
        key: Expr,
        value: Expr,
    },
    Effect(Option<String>, Effect),
    Append {
        target: String,
        items: Vec<Expr>,
        destination: String,
    },
    Await {
        value: Expr,
        destination: String,
    },
    GeneratorStart,
    Yield {
        value: Expr,
        destination: String,
        return_target: usize,
        delegated: bool,
    },
    Return(Expr),
    Branch(Expr, usize),
    Jump(usize),
    ForNext {
        items: String,
        index: String,
        item: String,
        end: usize,
    },
    Catch {
        target: usize,
        name: String,
    },
    EndCatch,
    Throw(Expr),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Expr {
    Undefined,
    Value(Value),
    Utf16(Vec<u16>),
    Variable(String),
    Array(Vec<Expr>),
    Object(Vec<(String, Expr)>),
    Member(Box<Expr>, Box<Expr>),
    Binary(String, Box<Expr>, Box<Expr>),
    Unary(String, Box<Expr>),
    Conditional(Box<Expr>, Box<Expr>, Box<Expr>),
    Stringify(Box<Expr>),
    StringMethod(Box<Expr>, String, Vec<Expr>),
    NodeBuiltin(String, Vec<Expr>),
    Template(Vec<Expr>),
    ParseJson(Box<Expr>),
    RegExp(Vec<Expr>),
    Function(String),
    Native(String),
    Intrinsic(String),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Invocation {
    pub callee: Expr,
    pub receiver: Expr,
    pub args: Expr,
    #[serde(default)]
    pub label: Option<Expr>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Effect {
    Invoke(Box<Invocation>),
    Construct(Box<Invocation>),
    PromiseCreate {
        reject: bool,
        value: Expr,
    },
    PromiseConstruct {
        executor: Expr,
    },
    Require(String),
    RequireValue(Expr),
    Tool(String, Vec<Expr>),
    Call(String, Vec<Expr>),
    Dynamic {
        callee: Expr,
        args: Vec<Expr>,
    },
    Apply {
        callee: Expr,
        args: Expr,
    },
    DynamicMethodApply {
        receiver: Expr,
        name: Expr,
        args: Expr,
    },
    MethodApply {
        receiver: Expr,
        name: String,
        args: Expr,
        #[serde(default)]
        ignore_property: bool,
    },
    Method {
        receiver: Expr,
        name: String,
        args: Vec<Expr>,
    },
}

fn unsupported_builtin(name: &str) -> String {
    let hint = match name {
        "TextEncoder.encodeInto" => {
            " Use new TextEncoder().encode(text) to get a UTF-8 byte array."
        }
        name if name.starts_with("path.") => {
            " Supported path operations: join, resolve, relative, normalize, dirname, basename, extname, and isAbsolute."
        }
        "require" | "require.resolve" => {
            " Use require(name) with one module name to load it."
        }
        _ => "",
    };
    format!("unsupported built-in {name} in cad-vm.{hint}")
}
