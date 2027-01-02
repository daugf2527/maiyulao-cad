use super::*;
use anyhow::{Context, Result, bail, ensure};
use std::collections::BTreeSet;
use swc_common::{FileName, SourceMap, Span, Spanned, sync::Lrc};
use swc_ecma_ast as ast;
use swc_ecma_parser::{EsSyntax, Parser, StringInput, Syntax, lexer::Lexer};
use swc_ecma_visit::{Visit, VisitWith};

#[path="compiler_properties.rs"]
mod properties;
#[path="compiler_iteration.rs"]
mod iteration;
#[path="compiler_classes.rs"]
mod classes;
#[path = "compiler_generators.rs"]
mod generators;
#[path = "compiler_ts.rs"]
mod ts;
pub(crate) use ts::{MAX_AST_DEPTH, ast_depth_overflow, source_depth_overflow};
// The bare bracket counter and its limit stay reachable for the scanner's unit
// tests only: every production entry point (compile, preflight) goes through
// `source_depth_overflow`, which also bounds zero-bracket chains. Re-exporting
// them unconditionally trips `-D unused-imports` / `-D dead-code` in non-test
// builds (cargo build, the PyO3 wheel, the CLI).
#[cfg(test)]
pub(crate) use ts::{MAX_SOURCE_NESTING, nesting_overflow};

/// Stack a compiler step must find left before it recurses into a deeper AST
/// node, and the size of the heap-allocated segment it continues on when less
/// remains.
#[cfg(not(any(target_arch = "wasm32", target_arch = "arm")))]
const STACK_RED_ZONE: usize = 256 * 1024;
#[cfg(not(any(target_arch = "wasm32", target_arch = "arm")))]
const STACK_SEGMENT: usize = 4 * 1024 * 1024;
/// Minimum headroom reserved before handing source to SWC's parser and
/// dropping the resulting AST, so even a 2 MiB native thread moves parse/drop
/// onto an 8 MiB heap segment.
#[cfg(not(any(target_arch = "wasm32", target_arch = "arm")))]
const PARSE_RED_ZONE: usize = 2 * 1024 * 1024;
#[cfg(not(any(target_arch = "wasm32", target_arch = "arm")))]
const PARSE_SEGMENT: usize = 8 * 1024 * 1024;

/// `f(arg)` run on a fresh heap-allocated stack segment when this thread has
/// less than [`STACK_RED_ZONE`] left, else `arg` handed back so the caller goes
/// on where it is. Lowering expressions, statements and nested functions
/// recurses once per nesting level, and an unoptimised build spends tens of
/// kilobytes of stack on each, so even the nesting [`MAX_SOURCE_NESTING`]
/// admits would exhaust a 2 MiB thread. This is the same crate and platform
/// gate SWC's parser uses for its own recursive descent; where stacks cannot
/// grow, the source nesting limit is the only bound.
#[inline]
pub(crate) fn with_compiler_stack<R>(f: impl FnOnce() -> R) -> R {
    #[cfg(not(any(target_arch = "wasm32", target_arch = "arm")))]
    {
        return stacker::maybe_grow(STACK_RED_ZONE, STACK_SEGMENT, f);
    }
    #[cfg(any(target_arch = "wasm32", target_arch = "arm"))]
    {
        f()
    }
}

/// Run SWC parsing, depth checking, and AST dropping on a generous heap stack
/// segment so 2 MiB worker/test threads cannot overflow inside SWC rules that
/// do not invoke `stacker` at every recursion step.
#[inline]
pub(crate) fn with_parse_stack<R>(f: impl FnOnce() -> R) -> R {
    #[cfg(not(any(target_arch = "wasm32", target_arch = "arm")))]
    {
        return stacker::maybe_grow(PARSE_RED_ZONE, PARSE_SEGMENT, f);
    }
    #[cfg(any(target_arch = "wasm32", target_arch = "arm"))]
    {
        f()
    }
}

#[inline]
fn fresh_stack_if_low<T, R>(arg: T, f: impl FnOnce(T) -> R) -> std::result::Result<R, T> {
    #[cfg(not(any(target_arch = "wasm32", target_arch = "arm")))]
    if stacker::remaining_stack().is_some_and(|left| left < STACK_RED_ZONE) {
        return Ok(stacker::grow(STACK_SEGMENT, || f(arg)));
    }
    let _ = f;
    Err(arg)
}

struct Compiler {
    map: Lrc<SourceMap>,
    /// Where the source binds each name, so a rejected declaration is
    /// reported at the name itself rather than at its enclosing body.
    binding_spans: Lrc<BTreeMap<String, Vec<Span>>>,
    names: BTreeSet<String>,
    arities: BTreeMap<String, usize>,
    async_entry: Option<String>,
    libraries: super::libraries::Libraries,
    imports: BTreeMap<String, String>,
    /// Lexical scopes, outermost first: module, function, then blocks. Each
    /// maps a declared name to whether it may be reassigned.
    scopes: Vec<BTreeMap<String, bool>>,
    /// Names inherited from the calling scope of task bodies.
    external: BTreeSet<String>,
    /// Compiler temporaries that rewritten source refers to by name.
    temp_names: BTreeSet<String>,
    /// Block scopes entered at run time at the current point of the code.
    runtime_scopes: usize,
    /// Id of the function being compiled; nested functions extend it.
    function_id: String,
    /// Nested functions compiled so far, including their own nested ones.
    nested: Vec<(String, Function)>,
    /// Top-level @virtual functions: their calls keep exact arity.
    virtuals: BTreeSet<String>,
    /// Top-level async functions, whose calls return a Promise.
    async_functions: BTreeSet<String>,
    async_generator: bool,
    code: Vec<Instruction>,
    temp: usize,
    loops: Vec<LoopContext>,
    handlers: usize,
    finalizers: Vec<FinallyContext>,
    /// Branches that leave the optional chain being compiled.
    chain_exits: Option<Vec<usize>>,
    /// The next lowered expression is the object of the current chain link.
    chain_object: bool,
    /// Header contracts of every function declaration, nested ones included,
    /// keyed by the position of the function: whether it is AI work, whether
    /// it is a @module, and its description.
    contracts: std::sync::Arc<BTreeMap<u32, (bool, bool, String)>>,
    /// The tools a @virtual declared here may use: what this source imports.
    leaf_tools: Option<Vec<String>>,
    /// And the third-party libraries this source requires.
    leaf_libraries: Vec<String>,
    /// Private class names are lowered to per-class collision-free keys.
    private_names: BTreeMap<String, String>,
    /// True only on the top-level module compiler of an appended REPL segment.
    segment_root: bool,
}

/// The library a `require("ppt")` call names: one string argument.
fn required_name(call: &ast::CallExpr) -> Option<String> {
    let [ast::ExprOrSpread { spread: None, expr }] = &call.args[..] else { return None };
    let ast::Expr::Lit(ast::Lit::Str(name)) = &**expr else { return None };
    Some(name.value.to_string_lossy().into_owned())
}
/// A library name, optionally with /promises for its async methods.
fn valid_library(spec: &str) -> bool {
    let name = spec.strip_suffix("/promises").unwrap_or(spec);
    !name.is_empty() && name.chars().all(|c| c.is_alphanumeric() || matches!(c, '_' | '-'))
}
/// `host:` is a compatibility alias, independent of import/require syntax.
/// A `node:` prefix is dropped too, so `require("node:fs")` gets the same
/// guidance as `require("fs")` when it is linked.
fn library_specifier(spec: &str) -> Option<&str> {
    let spec = spec.strip_prefix("host:").or_else(|| spec.strip_prefix("node:")).unwrap_or(spec);
    valid_library(spec).then_some(spec)
}
/// Node built-in modules the runtime implements itself, and their functions:
/// `require("path")` gives the same pure operations as the `path` global.
fn node_builtin_module(spec: &str) -> Option<(&'static str, &'static [&'static str])> {
    Some(match spec.strip_prefix("node:").unwrap_or(spec) {
        "path" => ("path", &["join", "resolve", "relative", "basename", "normalize", "dirname", "extname", "isAbsolute"]),
        _ => return None,
    })
}
/// The library a `require("ppt")` call names, without /promises.
fn required_library(call: &ast::CallExpr) -> Option<String> {
    let ast::Callee::Expr(callee) = &call.callee else { return None };
    if !matches!(&**callee, ast::Expr::Ident(i) if i.sym == *"require") {
        return None;
    }
    let name = required_name(call)?;
    if node_builtin_module(&name).is_some() {
        return None;
    }
    let spec = library_specifier(&name)?;
    Some(spec.strip_suffix("/promises").unwrap_or(spec).to_owned())
}
/// The libraries a source requires, wherever the calls are, and the
/// variables `const md = require("markdown")` binds to them.
#[derive(Default)]
struct Requires {
    libraries: BTreeSet<String>,
    bindings: BTreeMap<String, String>,
}
impl Visit for Requires {
    fn visit_call_expr(&mut self, call: &ast::CallExpr) {
        if let Some(library) = required_library(call) {
            self.libraries.insert(library);
        }
        call.visit_children_with(self);
    }
    fn visit_var_declarator(&mut self, declarator: &ast::VarDeclarator) {
        if let ast::Pat::Ident(name) = &declarator.name {
            if let Some(ast::Expr::Call(call)) = declarator.init.as_deref() {
                if let Some(library) = required_library(call) {
                    self.bindings.insert(name.id.sym.to_string(), library);
                }
            }
        }
        declarator.visit_children_with(self);
    }
}
/// Every name a source binds: declarations, parameters, catch bindings and
/// function names.
struct Bound(BTreeSet<String>, BTreeMap<String, Vec<Span>>);
impl Bound {
    fn bind(&mut self, name: &ast::Ident) {
        self.0.insert(name.sym.to_string());
        self.1.entry(name.sym.to_string()).or_default().push(name.span);
    }
}
impl Visit for Bound {
    fn visit_binding_ident(&mut self, name: &ast::BindingIdent) {
        self.bind(&name.id);
    }
    fn visit_fn_decl(&mut self, f: &ast::FnDecl) {
        self.bind(&f.ident);
        f.visit_children_with(self);
    }
    fn visit_class_decl(&mut self, class: &ast::ClassDecl) {
        self.bind(&class.ident);
        class.visit_children_with(self);
    }
}
/// The libraries a source requires, read without compiling it. A source that
/// does not parse requires nothing.
#[cfg(test)]
pub fn required_libraries(source: &str) -> Vec<String> {
    let map: Lrc<SourceMap> = Default::default();
    let file = map.new_source_file(FileName::Custom("script.ts".into()).into(), source.to_owned());
    let ts::ParseOutcome::Ok { mut module, .. } = ts::parse_module_ts_or_es(&file, true, false) else {
        return Vec::new();
    };
    ts::strip_typescript(&mut module, false);
    let mut requires = Requires::default();
    module.visit_with(&mut requires);
    requires.libraries.into_iter().collect()
}

/// A module probe written as a script, the way one tries something out:
/// top-level statements, perhaps with `await` or a final `return`, and no
/// definition of the function the host calls. Its top-level code becomes the
/// body of `async function entry(params)`, so `await` and `return` mean what
/// they would in that function and the parameters hold this call's
/// arguments. Imports move after the function, where they still hoist; the
/// source keeps its line numbers. None when the source defines `entry`, has
/// no top-level statements to run, or does not parse.
#[cfg(test)]
pub fn probe_as_entry(source: &str, entry: &str, params: &[String]) -> Option<String> {
    let map: Lrc<SourceMap> = Default::default();
    let file = map.new_source_file(FileName::Custom("agent-program.js".into()).into(), source.to_owned());
    // Same pre-SWC gate as compile and preflight, so a zero-bracket chain
    // (`x => x => ...`, `!!!x`, `1 + 1 + ...`) is refused here too instead of
    // reaching SWC's recursive descent.
    if ts::source_depth_overflow(source).is_some() {
        return None;
    }
    let syntax = Syntax::Es(EsSyntax { allow_return_outside_function: true, ..Default::default() });
    let mut parser = Parser::new_from(Lexer::new(syntax, Default::default(), StringInput::from(&*file), None));
    let module = with_parse_stack(|| parser.parse_module()).ok()?;
    if ts::ast_depth_overflow(&module, file.start_pos.0, ts::MAX_AST_DEPTH).is_some() {
        return None;
    }
    if !parser.take_errors().is_empty() {
        return None;
    }
    let offset = |pos: swc_common::BytePos| (pos - file.start_pos).0 as usize;
    let mut imports = Vec::new();
    let mut runs = false;
    for item in &module.body {
        match item {
            ast::ModuleItem::ModuleDecl(ast::ModuleDecl::Import(import)) => imports.push(offset(import.span.lo)..offset(import.span.hi)),
            ast::ModuleItem::ModuleDecl(_) => return None,
            ast::ModuleItem::Stmt(ast::Stmt::Decl(ast::Decl::Fn(function))) => {
                if function.ident.sym == *entry {
                    return None;
                }
            }
            ast::ModuleItem::Stmt(ast::Stmt::Decl(ast::Decl::Class(_)) | ast::Stmt::Empty(_)) => {}
            ast::ModuleItem::Stmt(_) => runs = true,
        }
    }
    if !runs {
        return None;
    }
    let mut body = source.to_owned();
    let mut moved = Vec::new();
    for range in imports.iter().rev() {
        moved.push(source[range.clone()].to_owned());
        let blank: String = source[range.clone()].chars().map(|c| if c == '\n' { '\n' } else { ' ' }).collect();
        body.replace_range(range.clone(), &blank);
    }
    moved.reverse();
    Some(format!("async function {entry}({}) {{{body}\n}}\n{}", params.join(", "), moved.join("\n")))
}

/// Global built-in functions that can be used as values, as in `.filter(Boolean)`.
/// `console` methods: output for the AI that wrote the program to read.
const CONSOLE_METHODS: [&str; 6] = ["log", "info", "warn", "error", "debug", "dir"];
const NATIVE_GLOBALS: &[&str] = &[
    "String", "Number", "Boolean", "parseInt", "parseFloat", "isNaN", "isFinite",
    "Symbol", "Array", "Date", "encodeURI", "decodeURI", "encodeURIComponent", "decodeURIComponent", "structuredClone",
    "Map", "Set", "WeakMap", "WeakSet",
    "Object", "Function", "RegExp", "Promise", "globalThis", "Error", "TypeError", "RangeError", "ReferenceError", "SyntaxError", "EvalError", "URIError", "AggregateError",
    "queueMicrotask",
];

/// A numeric constant, including NaN and the infinities that JSON cannot hold.
fn number_expr(value: f64) -> Expr {
    if value.is_finite() {
        Expr::Value(number_value(value))
    } else {
        Expr::Unary(
            "+".into(),
            Box::new(Expr::Value(json!(super::js_value::number_to_string(value)))),
        )
    }
}

#[derive(Clone)]
struct FinallyContext {
    block: ast::BlockStmt,
    handlers: usize,
    runtime_scopes: usize,
    scopes_len: usize,
    loops_len: usize,
}

#[derive(Default)]
struct LoopContext {
    breaks: Vec<usize>,
    continues: Vec<usize>,
    handlers: usize,
    scopes: usize,
    is_switch: bool,
    label: Option<String>,
    label_loop: bool,
}

/// Names bound by a declaration pattern, without default-value expressions.
fn pattern_names(pattern: &ast::Pat) -> Vec<String> {
    struct Names(Vec<String>);
    impl Visit for Names {
        fn visit_binding_ident(&mut self, node: &ast::BindingIdent) {
            self.0.push(node.id.sym.to_string());
        }
        fn visit_expr(&mut self, _: &ast::Expr) {}
    }
    let mut names = Names(Vec::new());
    pattern.visit_with(&mut names);
    names.0
}

/// let/const and function declarations directly in a statement list, with
/// whether each may be reassigned. Nested blocks have their own scopes.
fn lexical_names(statements: &[ast::Stmt]) -> Vec<(String, bool)> {
    let mut names = Vec::new();
    for statement in statements {
        match statement {
            ast::Stmt::Decl(ast::Decl::Var(v)) if v.kind != ast::VarDeclKind::Var => {
                for d in &v.decls {
                    for name in pattern_names(&d.name) {
                        names.push((name, v.kind == ast::VarDeclKind::Let));
                    }
                }
            }
            ast::Stmt::Decl(ast::Decl::Fn(f)) => names.push((f.ident.sym.to_string(), true)),
            ast::Stmt::Decl(ast::Decl::Class(c)) => names.push((c.ident.sym.to_string(), true)),
            _ => {}
        }
    }
    names
}

/// The parts of a function, arrow or method that the compiler needs.
struct FunctionSource<'a> {
    /// Its own name, used in its id and, for a named function expression,
    /// visible inside its body.
    name: Option<String>,
    self_name: Option<String>,
    params: Vec<&'a ast::Pat>,
    body: FunctionBody<'a>,
    is_async: bool,
    is_generator: bool,
    lexical_this: bool,
    constructable: bool,
    span: Span,
}
enum FunctionBody<'a> {
    Block { span: Span, stmts: &'a [ast::Stmt] },
    Expr(&'a ast::Expr),
    Missing,
    ClassElements(Vec<ClassElement<'a>>),
}
enum ClassElement<'a> {
    Field { span: Span, key: Expr, hint: Expr, value: Option<&'a ast::Expr>, private: bool },
    Private { span: Span, key: Expr, kind: &'static str, value: Expr, setter: Expr },
    Block { span: Span, function: Expr },
}
impl<'a> FunctionSource<'a> {
    fn method(f:&'a ast::Function,name:Option<String>)->Self {let mut source=Self::function(f,name,None);source.constructable=false;source}
    fn function(f: &'a ast::Function, name: Option<String>, self_name: Option<String>) -> Self {
        Self {
            name,
            self_name,
            params: f.params.iter().map(|p| &p.pat).collect(),
            body: match &f.body {
                Some(body) => FunctionBody::Block { span: body.span, stmts: &body.stmts },
                None => FunctionBody::Missing,
            },
            is_async: f.is_async,
            is_generator: f.is_generator,
            lexical_this: false,
            constructable: !f.is_async && !f.is_generator,
            span: f.span,
        }
    }
    fn arrow(a: &'a ast::ArrowExpr) -> Self {
        Self {
            name: None,
            self_name: None,
            params: a.params.iter().collect(),
            body: match &*a.body {
                ast::ArrowFunctionBody::FunctionBody(body) => {
                    FunctionBody::Block { span: body.span, stmts: &body.stmts }
                }
                ast::ArrowFunctionBody::Expr(body) => FunctionBody::Expr(body),
            },
            is_async: a.is_async,
            is_generator: a.is_generator,
            lexical_this: true,
            constructable: false,
            span: a.span,
        }
    }
}

/// var names hoisted to the enclosing function, including those in nested
/// blocks and loop heads but not in nested functions.
fn var_names(statements: &[ast::Stmt]) -> Vec<String> {
    struct Vars(Vec<String>);
    impl Visit for Vars {
        fn visit_var_decl(&mut self, node: &ast::VarDecl) {
            if node.kind == ast::VarDeclKind::Var {
                for d in &node.decls {
                    for name in pattern_names(&d.name) {
                        if !self.0.contains(&name) {
                            self.0.push(name);
                        }
                    }
                }
            }
        }
        fn visit_function(&mut self, _: &ast::Function) {}
        fn visit_arrow_expr(&mut self, _: &ast::ArrowExpr) {}
        fn visit_class(&mut self, _: &ast::Class) {}
    }
    let mut vars = Vars(Vec::new());
    for statement in statements {
        statement.visit_with(&mut vars);
    }
    vars.0
}
/// Where a member access happens, as V8 reports it: at its property name.
/// Only `lo` becomes a location, and the span of `a.b\n.c` starts at `a`.
fn member_site(member: &ast::MemberExpr) -> Span {
    Span::new(member.prop.span_lo(), member.span.hi)
}
/// Where a call happens: a method call runs at its property name, so each
/// link of a chain `a.b(..)\n.c(..)` keeps its own line. Other calls keep
/// the whole call span.
fn callee_site(callee: &ast::Expr, span: Span) -> Span {
    let mut target = callee;
    while let ast::Expr::Paren(p) = target {
        target = &p.expr;
    }
    match target {
        ast::Expr::Member(member) => Span::new(member.prop.span_lo(), span.hi),
        ast::Expr::OptChain(chain) => match &*chain.base {
            ast::OptChainBase::Member(member) => Span::new(member.prop.span_lo(), span.hi),
            _ => span,
        },
        _ => span,
    }
}
fn call_site(call: &ast::CallExpr) -> Span {
    match &call.callee {
        ast::Callee::Expr(callee) => callee_site(callee, call.span),
        _ => call.span,
    }
}
include!("parts/compiler_impl_1.inc.rs");
include!("parts/compiler_impl_2.inc.rs");

pub fn compile(source: &str) -> Result<Program> {
    compile_with_libraries(source, super::libraries::builtin())
}
pub fn compile_body(source: &str, entry: &str) -> Result<Program> {
    compile_body_with_libraries(source, entry, super::libraries::builtin())
}
pub fn compile_with_libraries(
    source: &str,
    libraries: super::libraries::Libraries,
) -> Result<Program> {
    link_prelude(compile_inner(source, super::ENTRY, false, libraries, BTreeSet::new(), false, false, BTreeSet::new())?)
}

/// Compile a user script that has a live JS-bootstrapped module available both
/// as a global identifier (`module_name`) and via `require(module_name)` /
/// `import ... from "<module_name>"`.
pub(crate) fn compile_with_bootstrap_module(
    source: &str,
    libraries: super::libraries::Libraries,
    module_name: &str,
) -> Result<Program> {
    let mut external = BTreeSet::new();
    let mut live_modules = BTreeSet::new();
    if super::libraries::identifier(module_name) {
        external.insert(module_name.to_owned());
    }
    live_modules.insert(module_name.to_owned());
    link_prelude(compile_inner(
        source,
        super::ENTRY,
        false,
        libraries,
        external,
        false,
        false,
        live_modules,
    )?)
}

/// Compile one top-level REPL segment.  A segment is a module entry whose
/// lexical environment is supplied by the caller, so declarations can be
/// appended to a live Runtime without wrapping them in a short-lived helper
/// function.  The entry name is intentionally supplied by the caller to keep
/// segment ids stable in the context document.
pub fn compile_segment(
    source: &str,
    entry: &str,
    libraries: super::libraries::Libraries,
    external_names: BTreeSet<String>,
) -> Result<Program> {
    ensure!(!entry.is_empty(), "segment entry must not be empty");
    link_prelude(compile_inner(source, entry, false, libraries, external_names, false, true, BTreeSet::new())?)
}

/// A declared function nothing calls or passes on is work the author meant to
/// run: a one-shot program executes its top-level statements, while a module
/// implementation is entered by its declared capability entry. Name an
/// otherwise unused helper instead of letting the program end having done
/// nothing (2026-11-11: a
/// main() that was never called made eighteen programs finish silently).
/// The host checks what an AI submits; one-shot programs execute their
/// top-level statements directly and return their final value.
///
/// It also names a called function whose body is empty and which carries a
/// contract comment but no @virtual or @module tag: that is AI work with its
/// tag left out, and as ordinary JS it would silently return undefined
/// (2026-11-14: a 20-line contract without @virtual made the first program of
/// a test investigation print `undefined`, and the main AI gave up
/// orchestrating). Ordinary functions are never handed to AI on their own.
pub fn uncalled_functions(source: &str, entry: Option<&str>) -> Result<()> {
    let preprocessed = preprocess_raw_triple_quotes(source).unwrap_or_else(|_| source.to_owned());
    let map: Lrc<SourceMap> = Default::default();
    let file = map.new_source_file(FileName::Custom("script.ts".into()).into(), preprocessed.clone());
    let ts::ParseOutcome::Ok { mut module, comments } = ts::parse_module_ts_or_es(&file, true, false) else {
        return Ok(());
    };
    let mut exported_top = ts::collect_exported_names(&module);
    ts::strip_typescript(&mut module, false);
    /// Name, function span and body span of a declaration whose body holds no statement.
    type Empty = (String, Span, Span);
    struct Scan { declared: Vec<(String, Span)>, empty: Vec<Empty>, exported: BTreeSet<String>, uses: BTreeMap<String, usize> }
    impl Visit for Scan {
        fn visit_fn_decl(&mut self, node: &ast::FnDecl) {
            self.declared.push((node.ident.sym.to_string(), node.ident.span));
            if let Some(body) = &node.function.body {
                if body.stmts.iter().all(|s| matches!(s, ast::Stmt::Empty(_))) {
                    self.empty.push((node.ident.sym.to_string(), node.function.span, body.span));
                }
            }
            node.visit_children_with(self);
        }
        fn visit_export_decl(&mut self, node: &ast::ExportDecl) {
            if let ast::Decl::Fn(function) = &node.decl { self.exported.insert(function.ident.sym.to_string()); }
            node.visit_children_with(self);
        }
        fn visit_ident(&mut self, node: &ast::Ident) {
            *self.uses.entry(node.sym.to_string()).or_default() += 1;
        }
    }
    let mut scan = Scan { declared: Vec::new(), empty: Vec::new(), exported: std::mem::take(&mut exported_top), uses: BTreeMap::new() };
    module.visit_with(&mut scan);
    let (leading, trailing) = comments.take_all();
    let mut notes = leading.borrow().values().chain(trailing.borrow().values()).flat_map(|v| v.clone()).collect::<Vec<_>>();
    notes.sort_by_key(|c| c.span.lo);
    notes.dedup_by_key(|c| (c.span.lo, c.span.hi));
    let offset = |pos: swc_common::BytePos| (pos.0 - file.start_pos.0) as usize;
    for (name, function, body) in &scan.empty {
        if Some(name.as_str()) == entry || scan.uses.get(name).copied().unwrap_or(0) <= 1 {
            continue;
        }
        // The header is the comments directly above, as compile reads a contract.
        let mut header = Vec::new();
        let mut start = function.lo;
        for note in notes.iter().rev().filter(|n| n.span.hi <= function.lo) {
            if !preprocessed.get(offset(note.span.hi)..offset(start)).is_some_and(|gap| gap.trim().is_empty() && gap.matches('\n').count() <= 1) {
                break;
            }
            header.push(note.text.to_string());
            start = note.span.lo;
        }
        header.extend(notes.iter().filter(|n| n.span.lo >= body.lo && n.span.hi <= body.hi).map(|n| n.text.to_string()));
        let contract = header.join("\n");
        let tagged = contract
            .split(|ch: char| !(ch.is_alphanumeric() || matches!(ch, '@' | '_')))
            .any(|word| word == "@virtual" || word == "@module");
        if contract.trim().is_empty() || tagged {
            continue;
        }
        let at = map.lookup_char_pos(function.lo);
        bail!("TS_PROGRAM {}:{}: function {name} has a contract comment and an empty body but no @virtual tag, so calling it would do nothing and return undefined. Add @virtual to its JSDoc to hand this work over, or give it a real body", at.line, at.col.0 + 1);
    }
    for (name, span) in &scan.declared {
        // Its own declaration is one occurrence; any other is a call or a hand-off.
        if Some(name.as_str()) == entry || scan.exported.contains(name) || scan.uses.get(name).copied().unwrap_or(0) > 1 {
            continue;
        }
        let at = map.lookup_char_pos(span.lo);
        let who = match entry {
            Some(entry) => format!("the host calls only {entry}, the implementation entry"),
            None => "the host calls no function for you; a program runs its top-level statements in order".to_owned(),
        };
        bail!("TS_PROGRAM {}:{}: function {name} is declared but never called, so it would never run: {who}. Call it where it should run (for a main() helper, add `await main();` at the top level) or remove it", at.line, at.col.0 + 1);
    }
    Ok(())
}
pub fn compile_body_with_libraries(
    source: &str,
    entry: &str,
    libraries: super::libraries::Libraries,
) -> Result<Program> {
    compile_body_with_scope(source, entry, libraries, BTreeSet::new())
}
pub fn compile_body_with_scope(
    source: &str,
    entry: &str,
    libraries: super::libraries::Libraries,
    external_names: BTreeSet<String>,
) -> Result<Program> {
    let program = link_prelude(compile_inner(source, entry, true, libraries, external_names, false, false, BTreeSet::new())?)?;
    ensure!(
        !program.functions[entry].virtual_task,
        "the implementation of {entry} needs a real body; its original contract annotation is optional, while empty helpers declare AI work"
    );
    Ok(program)
}
pub fn compile_entry(source: &str, entry: &str) -> Result<Program> {
    compile_entry_with_libraries(source, entry, super::libraries::builtin())
}
pub fn compile_entry_with_libraries(
    source: &str,
    entry: &str,
    libraries: super::libraries::Libraries,
) -> Result<Program> {
    link_prelude(compile_inner(source, entry, false, libraries, BTreeSet::new(), false, false, BTreeSet::new())?)
}
/// Parse a non-raw triple-double-quoted string starting right after the opening `"""`.
/// Aligns with Python's `"""..."""`: unescaped backticks, `${...}`, quotes (`"` / `""`)
/// and real newlines stay literal; standard escapes (`\t`, `\n`, `\r`, `\\`, `\"`, `\'`,
/// `\b`, `\f`, `\v`, `\0` when not followed by an octal digit, `\<newline>`, `\xHH`,
/// `\uHHHH`, `\u{...}`) are decoded; unrecognized escapes such as `\1`, `\d`, `\s` stay
/// verbatim (`\1`, `\d`, `\s`) just like Python 3.
fn parse_escaped_triple_quote(
    source: &str,
    content_start: usize,
    start_line: usize,
    start_col: usize,
) -> Result<(String, usize)> {
    let bytes = source.as_bytes();
    let len = bytes.len();
    let mut out = String::new();
    let mut j = content_start;
    while j < len {
        let b = bytes[j];
        if b == b'"' && j + 2 < len && bytes[j + 1] == b'"' && bytes[j + 2] == b'"' {
            // Support trailing quotes inside the string (e.g. `"""baz""""` -> `baz"`).
            while j + 3 < len && bytes[j + 3] == b'"' {
                out.push('"');
                j += 1;
            }
            return Ok((out, j + 3));
        }
        if b == b'\\' && j + 1 < len {
            let next = bytes[j + 1];
            match next {
                b'\\' => {
                    out.push('\\');
                    j += 2;
                }
                b'"' => {
                    out.push('"');
                    j += 2;
                }
                b'\'' => {
                    out.push('\'');
                    j += 2;
                }
                b'n' => {
                    out.push('\n');
                    j += 2;
                }
                b'r' => {
                    out.push('\r');
                    j += 2;
                }
                b't' => {
                    out.push('\t');
                    j += 2;
                }
                b'b' => {
                    out.push('\u{0008}');
                    j += 2;
                }
                b'f' => {
                    out.push('\u{000C}');
                    j += 2;
                }
                b'v' => {
                    out.push('\u{000B}');
                    j += 2;
                }
                b'0' if j + 2 >= len || !matches!(bytes[j + 2], b'0'..=b'7') => {
                    out.push('\0');
                    j += 2;
                }
                b'\n' => {
                    j += 2;
                }
                b'\r' => {
                    if j + 2 < len && bytes[j + 2] == b'\n' {
                        j += 3;
                    } else {
                        j += 2;
                    }
                }
                b'x' if j + 3 < len
                    && bytes[j + 2].is_ascii_hexdigit()
                    && bytes[j + 3].is_ascii_hexdigit() =>
                {
                    if let Ok(v) = u8::from_str_radix(&source[j + 2..j + 4], 16) {
                        out.push(v as char);
                        j += 4;
                    } else {
                        out.push('\\');
                        out.push('x');
                        j += 2;
                    }
                }
                b'u' => {
                    if j + 2 < len && bytes[j + 2] == b'{' {
                        if let Some(rel_close) = source[j + 3..].find('}') {
                            let hex = &source[j + 3..j + 3 + rel_close];
                            if !hex.is_empty() && hex.bytes().all(|c| c.is_ascii_hexdigit()) {
                                if let Ok(code) = u32::from_str_radix(hex, 16) {
                                    if let Some(ch) = char::from_u32(code) {
                                        out.push(ch);
                                        j += 3 + rel_close + 1;
                                        continue;
                                    }
                                }
                            }
                        }
                    } else if j + 5 < len
                        && bytes[j + 2..j + 6].iter().all(|c| c.is_ascii_hexdigit())
                    {
                        if let Ok(code) = u32::from_str_radix(&source[j + 2..j + 6], 16) {
                            if let Some(ch) = char::from_u32(code) {
                                out.push(ch);
                                j += 6;
                                continue;
                            }
                        }
                    }
                    out.push('\\');
                    out.push('u');
                    j += 2;
                }
                _ => {
                    let Some(ch) = source[j + 1..].chars().next() else {
                        break;
                    };
                    out.push('\\');
                    out.push(ch);
                    j += 1 + ch.len_utf8();
                }
            }
            continue;
        }
        let Some(ch) = source[j..].chars().next() else {
            break;
        };
        out.push(ch);
        j += ch.len_utf8();
    }
    bail!(
        "TS_PROGRAM {start_line}:{start_col}: Unterminated triple-quoted string (missing closing \"\"\")"
    );
}

/// Rewrite triple-double-quoted literals (`"""..."""` Python-style escaped, or
/// `r"""..."""` / `R"""..."""` raw verbatim) into standard JSON-escaped JS string
/// literals while preserving exact line numbers via newline-bearing block comments.
/// Standard JS never permits `"""`, so this cannot alter any valid JS/TS program.
pub(crate) fn preprocess_raw_triple_quotes(source: &str) -> Result<String> {
    if !source.contains("\"\"\"") {
        return Ok(source.to_owned());
    }
    let bytes = source.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(len + 64);
    let mut i = 0usize;
    let mut line = 1usize;
    let mut col = 1usize;
    let mut template_expr_depths: Vec<usize> = Vec::new();
    let mut in_template = false;
    let mut regex_allowed = true;

    let advance_pos = |ch: char, line: &mut usize, col: &mut usize| {
        if ch == '\n' {
            *line += 1;
            *col = 1;
        } else {
            *col += 1;
        }
    };

    while i < len {
        if in_template {
            let b = bytes[i];
            if b == b'\\' && i + 1 < len {
                let Some(c1) = source[i..].chars().next() else { break; };
                out.push(c1);
                advance_pos(c1, &mut line, &mut col);
                i += c1.len_utf8();
                let Some(c2) = source[i..].chars().next() else { break; };
                out.push(c2);
                advance_pos(c2, &mut line, &mut col);
                i += c2.len_utf8();
                continue;
            }
            if b == b'`' {
                out.push('`');
                advance_pos('`', &mut line, &mut col);
                i += 1;
                in_template = false;
                regex_allowed = false;
                continue;
            }
            if b == b'$' && i + 1 < len && bytes[i + 1] == b'{' {
                out.push_str("${");
                col += 2;
                i += 2;
                template_expr_depths.push(0);
                in_template = false;
                regex_allowed = true;
                continue;
            }
            let Some(ch) = source[i..].chars().next() else { break; };
            out.push(ch);
            advance_pos(ch, &mut line, &mut col);
            i += ch.len_utf8();
            continue;
        }

        let b = bytes[i];
        // Line comment
        if b == b'/' && i + 1 < len && bytes[i + 1] == b'/' {
            while i < len && bytes[i] != b'\n' {
                let Some(ch) = source[i..].chars().next() else { break; };
                out.push(ch);
                advance_pos(ch, &mut line, &mut col);
                i += ch.len_utf8();
            }
            continue;
        }
        // Block comment
        if b == b'/' && i + 1 < len && bytes[i + 1] == b'*' {
            out.push_str("/*");
            col += 2;
            i += 2;
            while i < len {
                if bytes[i] == b'*' && i + 1 < len && bytes[i + 1] == b'/' {
                    out.push_str("*/");
                    col += 2;
                    i += 2;
                    break;
                }
                let Some(ch) = source[i..].chars().next() else { break; };
                out.push(ch);
                advance_pos(ch, &mut line, &mut col);
                i += ch.len_utf8();
            }
            continue;
        }
        // Regex literal (skip so quotes or `"""` inside `/.../` are untouched)
        if b == b'/' && regex_allowed {
            out.push('/');
            col += 1;
            i += 1;
            let mut in_char_class = false;
            while i < len {
                let c = bytes[i];
                if c == b'\\' && i + 1 < len {
                    let Some(c1) = source[i..].chars().next() else { break; };
                    out.push(c1);
                    advance_pos(c1, &mut line, &mut col);
                    i += c1.len_utf8();
                    let Some(c2) = source[i..].chars().next() else { break; };
                    out.push(c2);
                    advance_pos(c2, &mut line, &mut col);
                    i += c2.len_utf8();
                    continue;
                }
                if c == b'[' {
                    in_char_class = true;
                } else if c == b']' {
                    in_char_class = false;
                }
                let Some(ch) = source[i..].chars().next() else { break; };
                out.push(ch);
                advance_pos(ch, &mut line, &mut col);
                i += ch.len_utf8();
                if (c == b'/' && !in_char_class) || c == b'\n' {
                    break;
                }
            }
            regex_allowed = false;
            continue;
        }
        // Triple-double-quoted string: `"""..."""` (Python-style escaped) or `r"""..."""` (raw verbatim)
        let triple_kind = if b == b'"' && i + 2 < len && bytes[i + 1] == b'"' && bytes[i + 2] == b'"' {
            Some((0usize, false))
        } else if (b == b'r' || b == b'R')
            && i + 3 < len
            && bytes[i + 1] == b'"'
            && bytes[i + 2] == b'"'
            && bytes[i + 3] == b'"'
            && (i == 0
                || !source[..i]
                    .chars()
                    .next_back()
                    .is_some_and(|c| c.is_alphanumeric() || matches!(c, '_' | '$')))
        {
            Some((1usize, true))
        } else {
            None
        };
        if let Some((prefix_len, is_raw)) = triple_kind {
            let start_line = line;
            let start_col = col;
            let content_start = i + prefix_len + 3;
            let (decoded, close_end) = if is_raw {
                let Some(rel_end) = source[content_start..].find("\"\"\"") else {
                    bail!("TS_PROGRAM {start_line}:{start_col}: Unterminated raw triple-quoted string (missing closing \"\"\")");
                };
                let mut close_pos = content_start + rel_end;
                // Support trailing quotes inside the raw string (e.g. `r"""foo""""` -> `foo"`).
                while close_pos + 3 < len && bytes[close_pos + 3] == b'"' {
                    close_pos += 1;
                }
                (source[content_start..close_pos].to_owned(), close_pos + 3)
            } else {
                parse_escaped_triple_quote(source, content_start, start_line, start_col)?
            };
            let escaped = serde_json::to_string(&decoded)?;
            out.push_str(&escaped);
            let span_src = &source[i..close_end];
            let newline_count = span_src.bytes().filter(|&byte| byte == b'\n').count();
            if newline_count > 0 {
                out.push_str("/*");
                for _ in 0..newline_count {
                    out.push('\n');
                }
                out.push_str("*/");
            }
            for ch in span_src.chars() {
                advance_pos(ch, &mut line, &mut col);
            }
            i = close_end;
            regex_allowed = false;
            continue;
        }
        // Standard single- or double-quoted string literal
        if b == b'\'' || b == b'"' {
            let quote = b;
            out.push(quote as char);
            col += 1;
            i += 1;
            while i < len {
                let c = bytes[i];
                if c == b'\\' && i + 1 < len {
                    let Some(c1) = source[i..].chars().next() else { break; };
                    out.push(c1);
                    advance_pos(c1, &mut line, &mut col);
                    i += c1.len_utf8();
                    let Some(c2) = source[i..].chars().next() else { break; };
                    out.push(c2);
                    advance_pos(c2, &mut line, &mut col);
                    i += c2.len_utf8();
                    continue;
                }
                let Some(ch) = source[i..].chars().next() else { break; };
                out.push(ch);
                advance_pos(ch, &mut line, &mut col);
                i += ch.len_utf8();
                if c == quote || c == b'\n' {
                    break;
                }
            }
            regex_allowed = false;
            continue;
        }
        if b == b'`' {
            out.push('`');
            col += 1;
            i += 1;
            in_template = true;
            continue;
        }
        if b == b'{' {
            if let Some(depth) = template_expr_depths.last_mut() {
                *depth += 1;
            }
        } else if b == b'}' {
            if let Some(depth) = template_expr_depths.last_mut() {
                if *depth == 0 {
                    template_expr_depths.pop();
                    out.push('}');
                    col += 1;
                    i += 1;
                    in_template = true;
                    continue;
                }
                *depth -= 1;
            }
        }
        // Identifier / keyword token (keeps `regex_allowed` accurate after keywords like `return` or `in`)
        if b.is_ascii_alphabetic() || b == b'_' || b == b'$' {
            let start = i;
            while i < len && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_' || bytes[i] == b'$') {
                let ch = bytes[i] as char;
                out.push(ch);
                col += 1;
                i += 1;
            }
            let word = &source[start..i];
            regex_allowed = matches!(
                word,
                "return"
                    | "case"
                    | "throw"
                    | "in"
                    | "instanceof"
                    | "typeof"
                    | "void"
                    | "delete"
                    | "new"
                    | "yield"
                    | "await"
                    | "of"
                    | "else"
                    | "do"
            );
            continue;
        }
        let Some(ch) = source[i..].chars().next() else { break; };
        out.push(ch);
        advance_pos(ch, &mut line, &mut col);
        i += ch.len_utf8();
        if !b.is_ascii_whitespace() {
            regex_allowed = matches!(
                b,
                b'(' | b'[' | b'{' | b'}' | b',' | b';' | b':' | b'?' | b'=' | b'!' | b'&'
                    | b'|' | b'^' | b'~' | b'<' | b'>' | b'+' | b'-' | b'*' | b'%' | b'/'
            );
        }
    }
    Ok(out)
}

/// If SWC only rejected legacy octal escapes inside untagged template literals
/// (e.g. `` `sed 's/(a)/\1/'` ``), escape those backslashes (`\1` -> `\\1`) so
/// the runtime string preserves the literal `\1` the author intended.
fn repair_template_legacy_octals(
    source: &str,
    base_pos: u32,
    errors: &[swc_ecma_parser::error::Error],
) -> Option<String> {
    if errors.is_empty() {
        return None;
    }
    let bytes = source.as_bytes();
    let mut offsets = Vec::with_capacity(errors.len());
    for err in errors {
        let kind_str = format!("{:?}", err.kind());
        if kind_str != "LegacyOctal" {
            return None;
        }
        let lo = err.span().lo.0.checked_sub(base_pos)? as usize;
        if lo + 1 >= bytes.len() || bytes[lo] != b'\\' || !matches!(bytes[lo + 1], b'0'..=b'7') {
            return None;
        }
        offsets.push(lo);
    }
    offsets.sort_unstable();
    offsets.dedup();
    let mut repaired = source.to_owned();
    for offset in offsets.into_iter().rev() {
        repaired.insert(offset, '\\');
    }
    Some(repaired)
}

fn compile_inner(
    source: &str,
    entry: &str,
    refinement: bool,
    libraries: super::libraries::Libraries,
    external_names: BTreeSet<String>,
    internal: bool,
    segment: bool,
    live_modules: BTreeSet<String>,
) -> Result<Program> {
    const MAX_SOURCE_BYTES: usize = 4 * 1024 * 1024;
    ensure!(
        source.len() <= MAX_SOURCE_BYTES,
        "SOURCE_TOO_LARGE: TS_PROGRAM source exceeds {MAX_SOURCE_BYTES} bytes ({} bytes)",
        source.len()
    );
    let preprocessed = preprocess_raw_triple_quotes(source)?;
    let mut active_source = preprocessed;
    let mut repairs = 0usize;
    let (map, file, comments, mut module) = loop {
        let map: Lrc<SourceMap> = Default::default();
        let file = map.new_source_file(
            FileName::Custom("script.ts".into()).into(),
            active_source.clone(),
        );
        let base_pos = file.start_pos.0;
        // Parser errors are named, not explained; the ones a flow meets get words.
        let describe = |kind: String| -> String {
            match kind.as_str() {
                "ReturnNotAllowed" if refinement => format!(
                    "return is only allowed inside a function; the host calls {entry} itself with this call's arguments, so put this code inside {entry}"
                ),
                "ReturnNotAllowed" => "top-level return is supported only by a one-shot program; use it to deliver the final structured result".to_owned(),
                _ => kind,
            }
        };
        let format_snippet = |line_no: usize, col_1based: usize| -> String {
            let Some(line_text) = active_source.lines().nth(line_no.saturating_sub(1)) else {
                return String::new();
            };
            let chars: Vec<char> = line_text.chars().collect();
            if chars.is_empty() {
                return String::new();
            }
            let col0 = col_1based.saturating_sub(1).min(chars.len());
            let start = col0.saturating_sub(45);
            let end = (col0 + 35).min(chars.len());
            let prefix = if start > 0 { "..." } else { "" };
            let suffix = if end < chars.len() { "..." } else { "" };
            let window: String = chars[start..end].iter().collect();
            let caret_offset = prefix.len() + (col0 - start);
            format!("\n  {prefix}{window}{suffix}\n  {}^", " ".repeat(caret_offset))
        };
        let diagnostic_hint = |line_1based: usize, kind_str: &str| -> &'static str {
            if kind_str == "LegacyOctal" {
                return "\n  Hint: octal escapes like `\\1` are forbidden in template literals (`...`); use `\"\"\"...\"\"\"` raw strings, `String.raw`...``, or double the backslash (`\\\\1`).";
            }
            let lines: Vec<&str> = active_source.lines().collect();
            let idx = line_1based.saturating_sub(1);
            let tail = active_source.trim_end();
            let unclosed_template_at_eof = (kind_str == "UnterminatedTpl"
                || kind_str.contains("<lexing error>")
                || kind_str == "Eof")
                && (active_source.matches('`').count() % 2 == 1)
                && line_1based >= lines.len();
            let truncated_tail = tail.ends_with("'{")
                || tail.ends_with("\"{")
                || tail.ends_with('{')
                || tail.ends_with('(')
                || tail.ends_with('[')
                || tail.ends_with(':')
                || tail.ends_with(',');
            if unclosed_template_at_eof && truncated_tail {
                return "\n  Hint: your `run_js` code appears truncated before closing the template/string (often caused by an upstream unescaped `\"` such as `-d '{\"...\"'` inside the tool JSON). Avoid double-quoted JSON payloads inside shell template strings; pass data via `JSON.stringify(...)` or a single-quoted Python/JS script instead.";
            }
            let current_has_backtick = lines.get(idx).is_some_and(|l| l.contains('`'));
            let prior_opens_template = lines
                .get(..idx)
                .is_some_and(|prev| prev.iter().any(|l| l.contains("String.raw`") || l.contains('`')));
            if current_has_backtick && prior_opens_template {
                "\n  Hint: an unescaped backtick (`) or ${ inside a template literal / String.raw terminates it early. For multi-line code or docs containing backticks (Go, Markdown, TS, shell), use triple-double-quotes `\"\"\"...\"\"\"` (supports \\t/\\n/\\\\ escapes) or raw `r\"\"\"...\"\"\"` (verbatim with zero escaping)."
            } else {
                ""
            }
        };
        match ts::parse_module_ts_or_es(&file, !refinement, internal) {
            ts::ParseOutcome::Ok { module, comments } => break (map, file, comments, module),
            ts::ParseOutcome::TooDeep { offset } => {
                let p = map.lookup_char_pos(swc_common::BytePos(file.start_pos.0 + offset as u32));
                let col = p.col.0 + 1;
                bail!(
                    "TS_PROGRAM {}:{}: SyntaxError: source or expression nests deeper than {} levels (or {} AST levels) here; the parser would exhaust its stack. Flatten the expression or move inner parts into named helpers{}",
                    p.line,
                    col,
                    ts::MAX_SOURCE_NESTING,
                    ts::MAX_AST_DEPTH,
                    format_snippet(p.line, col)
                );
            }
            ts::ParseOutcome::Err { errors } => {
                if repairs < 64 {
                    if let Some(repaired) = repair_template_legacy_octals(&active_source, base_pos, &errors) {
                        if repaired != active_source { active_source = repaired; repairs += 1; continue; }
                    }
                }
                let e = &errors[0];
                let p = map.lookup_char_pos(e.span().lo);
                let col = p.col.0 + 1;
                let kind_str = format!("{:?}", e.kind());
                bail!("TS_PROGRAM {}:{}: {}{}{}", p.line, col, describe(kind_str.clone()), format_snippet(p.line, col), diagnostic_hint(p.line, &kind_str));
            }
        }
    };
    if !internal {
        ts::strip_typescript(&mut module, !segment);
    }
    if !internal {
        struct Reserved(bool);
        impl Visit for Reserved {
            fn visit_ident(&mut self, node: &ast::Ident) {
                if node.sym.starts_with("$$") { self.0 = true; }
            }
            fn visit_expr(&mut self, expr: &ast::Expr) {
                with_compiler_stack(|| expr.visit_children_with(self));
            }
            fn visit_stmt(&mut self, stmt: &ast::Stmt) {
                with_compiler_stack(|| stmt.visit_children_with(self));
            }
        }
        let mut reserved = Reserved(false);
        with_compiler_stack(|| module.visit_with(&mut reserved));
        ensure!(!reserved.0, "TS_PROGRAM: names beginning with $$ are reserved for the prelude");
    }
    let (leading, trailing) = comments.take_all();
    let mut notes = leading
        .borrow()
        .values()
        .chain(trailing.borrow().values())
        .flat_map(|v| v.clone())
        .collect::<Vec<_>>();
    notes.sort_by_key(|c| c.span.lo);
    notes.dedup_by_key(|c| (c.span.lo, c.span.hi));
    let mut external = external_names;
    struct LiveImport {
        span: Span,
        module: String,
        bindings: Vec<(String, Option<String>)>,
    }
    let mut declarations = Vec::new();
    let mut top_level = Vec::new();
    let mut imports = BTreeMap::new();
    let mut live_imports: Vec<LiveImport> = Vec::new();
    let mut imported_libraries = super::libraries::Libraries::new();
    let mut imported_names = BTreeSet::new();
    let mut has_import = false;
    // Every function declaration, nested ones included, for their contracts.
    struct Declarations(Vec<ast::FnDecl>);
    impl Visit for Declarations {
        fn visit_fn_decl(&mut self, node: &ast::FnDecl) {
            self.0.push(node.clone());
            with_compiler_stack(|| node.visit_children_with(self));
        }
        fn visit_expr(&mut self, expr: &ast::Expr) {
            with_compiler_stack(|| expr.visit_children_with(self));
        }
        fn visit_stmt(&mut self, stmt: &ast::Stmt) {
            with_compiler_stack(|| stmt.visit_children_with(self));
        }
    }
    let mut all_declarations = Declarations(Vec::new());
    with_compiler_stack(|| module.visit_with(&mut all_declarations));
    let mut requires = Requires::default();
    with_compiler_stack(|| module.visit_with(&mut requires));
    let mut bound = Bound(BTreeSet::new(), BTreeMap::new());
    with_compiler_stack(|| module.visit_with(&mut bound));
    let binding_spans = Lrc::new(std::mem::take(&mut bound.1));
    // Node gives every module `module` and `exports`; so does the runtime
    // when the source uses them without declaring its own.
    struct CommonJs(bool);
    impl Visit for CommonJs {
        fn visit_ident(&mut self, node: &ast::Ident) {
            if matches!(node.sym.as_ref(), "module" | "exports") { self.0 = true; }
        }
    }
    let commonjs = !internal && !bound.0.contains("module") && !bound.0.contains("exports") && {
        let mut found = CommonJs(false);
        module.visit_with(&mut found);
        found.0
    };
    if commonjs {
        external.insert("module".into());
        external.insert("exports".into());
    }
    // Main programs are one-shot top-level scripts. Module implementations
    // still compile against their named entry function.
    let implicit_entry = (!refinement && entry == super::ENTRY) || segment;
    for item in module.body {
        match item {
            ast::ModuleItem::ModuleDecl(ast::ModuleDecl::Import(import)) => {
                if import.type_only {
                    continue;
                }
                let runtime_specs: Vec<_> = import
                    .specifiers
                    .into_iter()
                    .filter(|s| !matches!(s, ast::ImportSpecifier::Named(n) if n.is_type_only))
                    .collect();
                if runtime_specs.is_empty() {
                    continue;
                }
                let module_name = import.src.value.to_string_lossy();
                let Some(namespace) = library_specifier(&module_name) else {
                    bail!("TS_PROGRAM 1:1: invalid library specifier {module_name}");
                };
                let (library, asynchronous) = namespace
                    .strip_suffix("/promises")
                    .map(|base| (base, true))
                    .unwrap_or((namespace, false));
                if !asynchronous && live_modules.contains(library) {
                    let mut bindings = Vec::with_capacity(runtime_specs.len());
                    for spec in runtime_specs {
                        let (local, prop) = match spec {
                            ast::ImportSpecifier::Named(named) => {
                                let prop = match named.imported {
                                    Some(ast::ModuleExportName::Ident(i)) => i.sym.to_string(),
                                    Some(ast::ModuleExportName::Str(s)) => {
                                        s.value.to_string_lossy().into_owned()
                                    }
                                    None => named.local.sym.to_string(),
                                };
                                (named.local.sym.to_string(), Some(prop))
                            }
                            ast::ImportSpecifier::Namespace(ns) => (ns.local.sym.to_string(), None),
                            ast::ImportSpecifier::Default(default) => {
                                (default.local.sym.to_string(), None)
                            }
                        };
                        ensure!(
                            !super::libraries::reserved(&local)
                                && imported_names.insert(local.clone()),
                            "TS_PROGRAM 1:1: duplicate or reserved import {local}"
                        );
                        bindings.push((local, prop));
                    }
                    live_imports.push(LiveImport {
                        span: import.span,
                        module: library.to_owned(),
                        bindings,
                    });
                    continue;
                }
                has_import = true;
                let Some(base_methods) = libraries.get(library) else {
                    bail!(
                        "TS_PROGRAM 1:1: library '{namespace}' is unavailable for static import; check registered host modules"
                    );
                };
                let methods: BTreeMap<String, String> = base_methods
                    .iter()
                    .map(|(name, tool)| {
                        (
                            name.clone(),
                            if asynchronous {
                                format!("async-tool:{tool}")
                            } else {
                                tool.clone()
                            },
                        )
                    })
                    .collect();
                for spec in runtime_specs {
                    let (local, method) = match spec {
                        ast::ImportSpecifier::Named(named) => {
                            let method = match named.imported {
                                Some(ast::ModuleExportName::Ident(i)) => i.sym.to_string(),
                                Some(ast::ModuleExportName::Str(s)) => {
                                    s.value.to_string_lossy().into_owned()
                                }
                                None => named.local.sym.to_string(),
                            };
                            (named.local.sym.to_string(), Some(method))
                        }
                        ast::ImportSpecifier::Namespace(ns) => (ns.local.sym.to_string(), None),
                        ast::ImportSpecifier::Default(default) => {
                            (default.local.sym.to_string(), None)
                        }
                    };
                    ensure!(
                        !super::libraries::reserved(&local) && imported_names.insert(local.clone()),
                        "TS_PROGRAM 1:1: duplicate or reserved import {local}"
                    );
                    if let Some(method) = method {
                        let tool = methods.get(&method).with_context(|| {
                            format!("TS_PROGRAM 1:1: unknown method {namespace}.{method}")
                        })?;
                        imports.insert(local, tool.clone());
                    } else {
                        imported_libraries.insert(local, methods.clone());
                    }
                }
            }
            ast::ModuleItem::ModuleDecl(ast::ModuleDecl::ExportDecl(export)) => match export.decl {
                ast::Decl::Fn(f) => {
                    if f.function.body.is_some() {
                        declarations.push(f);
                    }
                }
                ast::Decl::Class(c) => top_level.push(ast::Stmt::Decl(ast::Decl::Class(c))),
                ast::Decl::Var(v) => top_level.push(ast::Stmt::Decl(ast::Decl::Var(v))),
                ast::Decl::TsInterface(_)
                | ast::Decl::TsTypeAlias(_)
                | ast::Decl::TsModule(_) => {}
                other => {
                    let p = map.lookup_char_pos(other.span().lo);
                    bail!(
                        "TS_PROGRAM {}:{}: unsupported export declaration",
                        p.line,
                        p.col.0 + 1
                    );
                }
            },
            ast::ModuleItem::ModuleDecl(ast::ModuleDecl::ExportNamed(export))
                if export.type_only => {}
            ast::ModuleItem::Stmt(ast::Stmt::Decl(
                ast::Decl::TsInterface(_) | ast::Decl::TsTypeAlias(_) | ast::Decl::TsModule(_),
            )) => {}
            ast::ModuleItem::Stmt(ast::Stmt::Decl(ast::Decl::Fn(f))) => {
                if f.function.body.is_some() {
                    declarations.push(f);
                }
            }
            ast::ModuleItem::Stmt(ast::Stmt::Decl(ast::Decl::Class(c))) => {
                top_level.push(ast::Stmt::Decl(ast::Decl::Class(c)));
            }
            ast::ModuleItem::Stmt(stmt) if refinement || implicit_entry => top_level.push(stmt),
            other => {
                let p = map.lookup_char_pos(other.span().lo);
                bail!(
                    "TS_PROGRAM {}:{}: unsupported module declaration or statement",
                    p.line,
                    p.col.0 + 1
                );
            }
        }
    }
    let imported_tools = imports
        .values()
        .chain(imported_libraries.values().flat_map(|methods| methods.values()))
        .map(|tool| tool.trim_start_matches("async-tool:").to_owned())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    // The top-level statements are the program, as in a JavaScript module.
    // An implementation's own top-level statements initialize its module scope.
    let module_init = refinement && !top_level.is_empty();
    if module_init {
        struct TopLevelAwait<'a>(Option<Span>, &'a str, Option<Span>);
        impl Visit for TopLevelAwait<'_> {
            fn visit_await_expr(&mut self, node: &ast::AwaitExpr) { self.0.get_or_insert(node.span); }
            // `if (require.main === module) work()` never runs in the host.
            fn visit_if_stmt(&mut self, node: &ast::IfStmt) {
                let is = |e: &ast::Expr, main: bool| match e {
                    ast::Expr::Member(m) if main => matches!(&*m.obj, ast::Expr::Ident(i) if i.sym == *"require")
                        && matches!(&m.prop, ast::MemberProp::Ident(p) if p.sym == *"main"),
                    ast::Expr::Ident(i) => !main && i.sym == *"module",
                    _ => false,
                };
                let guard = matches!(&*node.test, ast::Expr::Bin(b) if matches!(b.op, ast::BinaryOp::EqEqEq | ast::BinaryOp::EqEq)
                    && ((is(&b.left, true) && is(&b.right, false)) || (is(&b.left, false) && is(&b.right, true))));
                node.test.visit_with(self);
                if !guard { node.cons.visit_with(self); }
                if let Some(alt) = &node.alt { alt.visit_with(self); }
            }
            fn visit_call_expr(&mut self, node: &ast::CallExpr) {
                if matches!(&node.callee, ast::Callee::Expr(e) if matches!(&**e, ast::Expr::Ident(i) if i.sym == *self.1)) {
                    self.2.get_or_insert(node.span);
                }
                node.visit_children_with(self);
            }
            fn visit_for_of_stmt(&mut self, node: &ast::ForOfStmt) {
                if node.is_await { self.0.get_or_insert(node.span); }
                node.visit_children_with(self);
            }
            fn visit_function(&mut self, _: &ast::Function) {}
            fn visit_arrow_expr(&mut self, _: &ast::ArrowExpr) {}
            fn visit_class(&mut self, _: &ast::Class) {}
        }
        let mut found = TopLevelAwait(None, entry, None);
        for stmt in &top_level { stmt.visit_with(&mut found); }
        if let Some(span) = found.2 {
            let p = map.lookup_char_pos(span.lo);
            bail!("TS_PROGRAM {}:{}: the host calls {entry} itself for each request; calling it at the top level would run it twice, so remove this call", p.line, p.col.0 + 1);
        }
        if let Some(span) = found.0 {
            let p = map.lookup_char_pos(span.lo);
            bail!("TS_PROGRAM {}:{}: the host calls {entry} itself with this call's arguments and the top level only declares, so put this await inside {entry}", p.line, p.col.0 + 1);
        }
    }
    // Without imports the host's libraries are in scope by name. A name the
    // source binds itself, as in `const io = require("io")`, is its own.
    let host_library_names: BTreeSet<String> = libraries.keys().cloned().collect();
    let libraries = if has_import {
        imported_libraries
    } else {
        libraries.into_iter().filter(|(name, _)| !bound.0.contains(name)).collect()
    };
    ensure!(
        internal || declarations.len() <= 64,
        "TS_PROGRAM supports at most 64 functions"
    );
    let mut names = BTreeSet::new();
    if implicit_entry {
        names.insert(entry.into());
    }
    for f in &declarations {
        ensure!(
            !imported_names.contains(f.ident.sym.as_ref()),
            "function name conflicts with import {}",
            f.ident.sym
        );
        ensure!(
            !libraries.contains_key(f.ident.sym.as_ref()),
            "function name conflicts with library namespace {}",
            f.ident.sym
        );
        ensure!(
            !matches!(f.ident.sym.as_ref(), "JSON" | "Promise"),
            "reserved function name {}",
            f.ident.sym
        );
        ensure!(
            names.insert(f.ident.sym.to_string()),
            "duplicate function {}",
            f.ident.sym
        );
    }
    ensure!(
        names.contains(entry),
        "TS_PROGRAM 1:1: declare the required entry function {entry}"
    );
    let mut functions = BTreeMap::new();
    let mut arities = declarations
        .iter()
        .map(|f| (f.ident.sym.to_string(), f.function.params.len()))
        .collect::<BTreeMap<_, _>>();
    if implicit_entry {
        arities.insert(entry.into(), 0);
    }
    let async_entry = declarations
        .iter()
        .find(|f| f.ident.sym.as_ref() == entry && f.function.is_async && !f.function.is_generator)
        .map(|f| f.ident.sym.to_string());
    let implementation_entry = declarations.iter()
        .find(|f| refinement && f.ident.sym.as_ref() == entry)
        .map(|f| f.function.span.lo);
    // A leading JSDoc and comments inside the body form the task contract.
    // Walk only adjacent comments: a tag inside the previous function must
    // never attach to the next declaration. Every contract is read first, so
    // calls compiled before a declaration know whether it is AI work.
    let contract_of = |f: &ast::FnDecl| -> Result<(bool, bool, String)> {
        let Some(body) = &f.function.body else {
            return Ok((false, false, String::new()));
        };
        let mut header_start = f.function.span.lo;
        let mut header = Vec::new();
        for note in notes.iter().rev().filter(|n| n.span.hi <= f.function.span.lo) {
            let lo = (note.span.hi.0 - file.start_pos.0) as usize;
            let hi = (header_start.0 - file.start_pos.0) as usize;
            // A blank line ends the header: a comment above it belongs to the code before.
            if !active_source.get(lo..hi).is_some_and(|gap| gap.trim().is_empty() && gap.matches('\n').count() <= 1) {
                break;
            }
            header.push(note.text.to_string());
            header_start = note.span.lo;
        }
        header.reverse();
        let marked = |text: &str, tag: &str| {
            text.split(|ch: char| !(ch.is_alphanumeric() || matches!(ch, '@' | '_')))
                .any(|word| word == tag)
        };
        let inner = notes
            .iter()
            .filter(|n| n.span.lo >= body.span.lo && n.span.hi <= body.span.hi)
            .map(|n| n.text.to_string())
            .collect::<Vec<_>>();
        // The header marks a function, and so does a marker in a body that
        // holds only comments. A nested helper's marker belongs to it.
        let comment_only = body.stmts.iter().all(|s| matches!(s, ast::Stmt::Empty(_)));
        let (header_text, inner_text) = (header.join("\n"), inner.join("\n"));
        let has = |tag: &str| marked(&header_text, tag) || (comment_only && marked(&inner_text, tag));
        let (hook, module_task) = (has("@virtual"), has("@module"));
        if hook && module_task {
            let p = map.lookup_char_pos(f.function.span.lo);
            bail!("TS_PROGRAM {}:{}: {} is marked both @virtual and @module; a @virtual is AI work done in a loop, a @module is code AI writes once, so pick one", p.line, p.col.0 + 1, f.ident.sym);
        }
        let virtual_task = hook || module_task;
        // An author/fixer is implementing this exact entry, not declaring it
        // for another author. Retaining its contract JSDoc is harmless. Keep
        // empty declarations and all nested AI contracts strict.
        if implementation_entry == Some(f.function.span.lo) && virtual_task && !comment_only {
            return Ok((false, false, String::new()));
        }
        header.extend(inner);
        let contract = header.join("\n");
        let description = contract
            .lines()
            .map(|line| line.trim().trim_start_matches('*').trim())
            .map(|line| {
                if virtual_task {
                    line.replace("@virtual", "").replace("@module", "")
                } else {
                    line.to_owned()
                }
            })
            .filter(|line| !line.trim().is_empty())
            .collect::<Vec<_>>()
            .join("\n");
        Ok((virtual_task, module_task, description))
    };
    let contracts = declarations
        .iter()
        .map(|f| Ok((f.ident.sym.to_string(), contract_of(f)?)))
        .collect::<Result<BTreeMap<_, _>>>()?;
    let contracts_by_position = std::sync::Arc::new(
        all_declarations.0.iter().map(|f| Ok((f.function.span.lo.0, contract_of(f)?))).collect::<Result<BTreeMap<_, _>>>()?,
    );
    // A @virtual is limited to what the source declaring it imports, whether
    // that source is a main program or a module. In an appended REPL segment
    // without explicit imports, pre-injected non-shell libraries are in scope.
    let leaf_tools = if segment && !has_import && requires.libraries.is_empty() {
        Some(
            libraries
                .iter()
                .flat_map(|(_, methods)| methods.values().cloned())
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect(),
        )
    } else {
        Some(imported_tools.clone())
    };
    let leaf_libraries = requires.libraries.iter().cloned().collect::<Vec<_>>();
    let virtuals = contracts
        .iter()
        .filter(|(_, (virtual_task, _, _))| *virtual_task)
        .map(|(name, _)| name.clone())
        .collect::<BTreeSet<_>>();
    let async_functions = declarations
        .iter()
        .filter(|f| f.function.is_async && !f.function.is_generator)
        .map(|f| f.ident.sym.to_string())
        .collect::<BTreeSet<_>>();
    // Top-level declarations form the module scope. The top-level flow runs
    // in it, and every top-level function sees it through its scope chain.
    // Top-level functions are bindings of it too, so they can be used as values.
    let function_bindings = declarations
        .iter()
        .map(|f| (f.ident.sym.to_string(), false))
        .collect::<BTreeMap<_, _>>();
    let mut module_scope = function_bindings.clone();
    if implicit_entry || module_init {
        let init_id = if implicit_entry { entry } else { super::MODULE_INIT };
        let mut module_vars = var_names(&top_level);
        // A segment keeps the value of its last bare expression in the
        // DevTools-style `$_` binding.  It is an ordinary module binding so
        // the next segment can read it without a host round trip.
        if segment {
            for special in ["$_", "\0explicit_return", "\0has_last_expr", "\0expr_sinks"] {
                if !module_vars.iter().any(|name| name == special) {
                    module_vars.push(special.into());
                }
            }
        }
        let mut module_lexical = lexical_names(&top_level);
        for imp in &live_imports {
            for (local, _) in &imp.bindings {
                module_lexical.push((local.clone(), false));
            }
        }
        if segment && implicit_entry {
            // REPL ergonomics (like Python / DevTools): a bare top-level `x = expr`
            // implicitly declares `x` as a mutable module variable if it is not
            // already declared, imported, a library/builtin, or an external binding.
            // Assignments inside functions or blocks remain strictly checked.
            for stmt in &top_level {
                let ast::Stmt::Expr(expr_stmt) = stmt else { continue };
                let ast::Expr::Assign(assign) = &*expr_stmt.expr else { continue };
                if assign.op != ast::AssignOp::Assign {
                    continue;
                }
                let ast::AssignTarget::Simple(ast::SimpleAssignTarget::Ident(ident)) = &assign.left else {
                    continue;
                };
                let name = ident.id.sym.as_ref();
                if module_vars.iter().any(|v| v == name)
                    || module_lexical.iter().any(|(v, _)| v == name)
                    || external.contains(name)
                    || function_bindings.contains_key(name)
                    || names.contains(name)
                    || libraries.contains_key(name)
                    || host_library_names.contains(name)
                    || imports.contains_key(name)
                    || matches!(
                        name,
                        "JSON" | "Promise" | "undefined" | "NaN" | "Infinity" | "globalThis"
                    )
                    || name.starts_with("$temp")
                {
                    continue;
                }
                module_vars.push(name.to_owned());
            }
        }
        let mut c = Compiler {
            map: map.clone(),
            binding_spans: binding_spans.clone(),
            names: names.clone(),
            arities: arities.clone(),
            async_entry: None,
            libraries: libraries.clone(),
            imports: imports.clone(),
            scopes: vec![BTreeMap::new()],
            external: external.clone(),
            temp_names: BTreeSet::new(),
            runtime_scopes: 0,
            function_id: init_id.into(),
            nested: Vec::new(),
            virtuals: virtuals.clone(),
            async_functions: async_functions.clone(),
            async_generator: false,
            code: Vec::new(),
            temp: 0,
            loops: Vec::new(),
            handlers: 0,
            finalizers: Vec::new(),
            chain_exits: None,
            chain_object: false,
            contracts: contracts_by_position.clone(),
            leaf_tools: leaf_tools.clone(),
            leaf_libraries: leaf_libraries.clone(),
            private_names: BTreeMap::new(),
            segment_root: segment && implicit_entry,
        };
        for name in &module_vars {
            c.declare(name, true, module.span)?;
        }
        for (name, mutable) in &module_lexical {
            c.declare(name, *mutable, module.span)?;
        }
        if let Some(name) = c.scopes[0].keys().find(|name| names.contains(*name)) {
            return c.error(
                module.span,
                &format!("{name} is declared both as a function and as a variable"),
            );
        }
        c.scopes[0].extend(function_bindings.clone());
        module_scope = c.scopes[0].clone();
        for imp in &live_imports {
            let mod_tmp = c.temp();
            c.emit(
                imp.span,
                Op::Effect(Some(mod_tmp.clone()), Effect::Require(imp.module.clone())),
            );
            for (local, prop) in &imp.bindings {
                let value = match prop {
                    None => Expr::Variable(mod_tmp.clone()),
                    Some(key) => Expr::Member(
                        Box::new(Expr::Variable(mod_tmp.clone())),
                        Box::new(Expr::Value(json!(key))),
                    ),
                };
                c.emit(imp.span, Op::Declare(local.clone(), value));
            }
        }
        let last_idx = top_level.len().saturating_sub(1);
        let mut emitted_implicit_return = false;
        for (idx, stmt) in top_level.iter().enumerate() {
            if segment {
                if let ast::Stmt::Expr(expr) = stmt {
                    let is_query = is_bare_query_expr(&expr.expr);
                    if is_query || idx == last_idx {
                        let value = c.lower(&expr.expr)?;
                        let value = c.snapshot(expr.span, value);
                        if is_query {
                            let tmp = c.temp();
                            c.emit(
                                expr.span,
                                Op::Append {
                                    target: "\0expr_sinks".into(),
                                    items: vec![value.clone()],
                                    destination: tmp,
                                },
                            );
                        }
                        if idx == last_idx {
                            c.emit(
                                expr.span,
                                Op::Set("\0has_last_expr".into(), Expr::Value(json!(true))),
                            );
                            c.emit(expr.span, Op::Set("$_".into(), value));
                        }
                        continue;
                    }
                }
                c.stmt(stmt)?;
            } else if implicit_entry && !refinement && idx == last_idx {
                if let ast::Stmt::Expr(expr) = stmt {
                    let value = c.lower(&expr.expr)?;
                    c.emit(expr.span, Op::Return(value));
                    emitted_implicit_return = true;
                } else {
                    c.stmt(stmt)?;
                }
            } else {
                c.stmt(stmt)?;
            }
        }
        if !emitted_implicit_return {
            c.emit(module.span, Op::Return(Expr::Undefined));
        }
        functions.extend(std::mem::take(&mut c.nested));
        functions.insert(
            init_id.into(),
            Function {
                uses: Vec::new(),
                description: String::new(),
                virtual_task: false,
                partial_virtual: false,
                module_task: false,
                explicit_module: false,
                leaf_tools: None,
                leaf_libraries: Vec::new(),
                skills: Vec::new(),
                params: Vec::new(),
                arguments_object: false,
                rest_parameter: None,
                parameter_scope: false,
                parameter_lexical: Vec::new(),
                vars: module_vars,
                lexical: module_lexical.into_iter().map(|(name, _)| name).collect(),
                module: true,
                is_async: implicit_entry,
                is_generator: false,
                lexical_this: false,
                constructable: false,
                length: 0,
                self_name: None,
                code: c.code,
            },
        );
    }
    for f in declarations {
        let mut c = Compiler {
            map: map.clone(),
            binding_spans: binding_spans.clone(),
            names: names.clone(),
            arities: arities.clone(),
            async_entry: async_entry.clone(),
            libraries: libraries.clone(),
            imports: imports.clone(),
            scopes: vec![module_scope.clone(), BTreeMap::new()],
            external: external.clone(),
            temp_names: BTreeSet::new(),
            runtime_scopes: 0,
            function_id: f.ident.sym.to_string(),
            nested: Vec::new(),
            virtuals: virtuals.clone(),
            async_functions: async_functions.clone(),
            async_generator: f.function.is_async && f.function.is_generator,
            code: Vec::new(),
            temp: 0,
            loops: Vec::new(),
            handlers: 0,
            finalizers: Vec::new(),
            chain_exits: None,
            chain_object: false,
            contracts: contracts_by_position.clone(),
            leaf_tools: leaf_tools.clone(),
            leaf_libraries: leaf_libraries.clone(),
            private_names: BTreeMap::new(),
            segment_root: false,
        };
        let mut params = Vec::new();
        let mut parameter_names = Vec::new();
        let mut parameter_lexical = Vec::new();
        let mut parameter_patterns = Vec::new();
        let patterned = f.function.params.iter().any(|p| !matches!(p.pat, ast::Pat::Ident(_)));
        let rest_parameter = f.function.params.iter().position(|p| matches!(p.pat, ast::Pat::Rest(_)));
        for (index, p) in f.function.params.iter().enumerate() {
            let names = pattern_names(&p.pat);
            for name in &names { c.declare(name, true, p.span)?; }
            parameter_names.extend(names.iter().cloned());
            if !patterned {
                if let ast::Pat::Ident(i) = &p.pat {
                    params.push(i.id.sym.to_string());
                    continue;
                }
            }
            {
                let argument = format!("$$param{index}");
                params.push(argument.clone());
                parameter_lexical.extend(names);
                let pattern = match &p.pat { ast::Pat::Rest(rest) => &*rest.arg, other => other };
                parameter_patterns.push((pattern, argument));
            }
        }
        let arguments_object = !parameter_names.iter().any(|name| name == "arguments");
        if arguments_object {
            c.declare("arguments", false, f.function.span)?;
        }
        let body = f
            .function
            .body
            .as_ref()
            .context("function body is required")?;
        let (virtual_task, module_task, description) = contracts[f.ident.sym.as_ref()].clone();
        // Parameter patterns are lowered to ordinary positional parameters and
        // rebound in the function scope below. Virtual declarations use the
        // same JavaScript binding rules as ordinary functions.
        for (pattern, argument) in parameter_patterns {
            c.bind_value(pattern, Expr::Variable(argument), true)?;
        }
        if f.function.is_generator {
            if virtual_task {
                return c.error(f.function.span, "@module and @virtual must not be generators");
            }
            c.emit(f.function.span, Op::GeneratorStart);
        }
        let vars: Vec<String> = var_names(&body.stmts).into_iter()
            .filter(|name| patterned || !parameter_names.contains(name)).collect();
        let lexical = lexical_names(&body.stmts);
        let lexical_only = body.stmts.iter().filter(|stmt| matches!(stmt, ast::Stmt::Decl(ast::Decl::Var(v)) if v.kind != ast::VarDeclKind::Var)).cloned().collect::<Vec<_>>();
        if let Some((name, _)) = lexical_names(&lexical_only).iter().find(|(name, _)| parameter_names.contains(name)) {
            return c.error(c.binding_span(name, body.span, 0), &format!("duplicate parameter and lexical binding {name}"));
        }
        if patterned { c.scopes.push(BTreeMap::new()); }
        for name in &vars { c.declare(name, true, body.span)?; }
        for (name, mutable) in &lexical { c.declare(name, *mutable, body.span)?; }
        if patterned { c.emit(body.span, Op::EnterFunctionBody); }
        let (empty, error_placeholder) = block_is_virtual_placeholder(&body.stmts);
        let partial_virtual = virtual_task && !module_task && !empty && !error_placeholder;
        let uses = if virtual_task {
            if description.is_empty() {
                return c.error(
                    body.span,
                    "@virtual and @module need a task description and return contract",
                );
            }
            if module_task && !empty && !error_placeholder {
                return c.error(
                    body.span,
                    "@module declares reusable AI work: use an empty body or a sole throw new Error with a literal message",
                );
            }
            let uses = if module_task {
                c.no_uses(&description, f.function.span)?;
                Vec::new()
            } else {
                c.captures(&description, &params, f.function.span)?
            };
            if partial_virtual {
                c.hoist_functions(&body.stmts)?;
                for s in &body.stmts {
                    c.stmt(s)?;
                }
            }
            emit_virtual_task_tail(
                &mut c,
                body.span,
                &f.ident.sym,
                description.clone(),
                &params,
                &uses,
            );
            uses
        } else {
            c.hoist_functions(&body.stmts)?;
            for s in &body.stmts {
                c.stmt(s)?;
            }
            c.emit(body.span, Op::Return(Expr::Undefined));
            Vec::new()
        };
        functions.extend(std::mem::take(&mut c.nested));
        functions.insert(
            f.ident.sym.to_string(),
            Function {
                description,
                virtual_task,
                partial_virtual,
                module_task,
                explicit_module: module_task,
                uses,
                leaf_tools: if virtual_task && !module_task { leaf_tools.clone() } else { None },
                leaf_libraries: if virtual_task && !module_task { leaf_libraries.clone() } else { Vec::new() },
                skills: Vec::new(),
                params,
                arguments_object,
                rest_parameter,
                parameter_scope: patterned,
                parameter_lexical,
                vars,
                lexical: lexical.into_iter().map(|(name, _)| name).collect(),
                module: false,
                is_async: f.function.is_async,
                is_generator: f.function.is_generator,
                lexical_this: false,
                constructable: !f.function.is_async && !f.function.is_generator,
                length: f.function.params.iter().take_while(|p|!matches!(&p.pat,ast::Pat::Assign(_) | ast::Pat::Rest(_))).count(),
                self_name: None,
                code: c.code,
            },
        );
    }
    ensure!(
        functions.len() <= 1024,
        "TS_PROGRAM supports at most 1024 functions, including nested functions and arrows"
    );
    // A hook carries the instructions of a library only when its contract
    // names, with @uses, the variable the library was required into.
    for function in functions.values_mut() {
        if function.virtual_task && !function.module_task {
            function.skills = function.uses.iter().filter_map(|name| requires.bindings.get(name).cloned()).collect::<BTreeSet<_>>().into_iter().collect();
        }
    }
    Ok(Program {
        version: VERSION,
        source: source.into(),
        prelude_hash: String::new(),
        functions,
        commonjs,
    })
}

fn link_prelude(mut program: Program) -> Result<Program> {
    let prelude_prog = super::prelude::program()?;
    for (name, function) in &prelude_prog.functions {
        if name.starts_with("$$") {
            program.functions.insert(name.clone(), function.clone());
        }
    }
    program.prelude_hash = super::prelude::hash();
    Ok(program)
}

pub(super) fn compile_prelude() -> Result<Program> {
    compile_inner(super::prelude::SOURCE, "$$map", false, super::libraries::Libraries::new(), BTreeSet::new(), true, false, BTreeSet::new())
}

fn block_is_virtual_placeholder(stmts: &[ast::Stmt]) -> (bool, bool) {
    let empty = stmts.iter().all(|s| matches!(s, ast::Stmt::Empty(_)));
    // A sole `throw new Error("literal")` is a conventional unavailable-implementation
    // sentinel for empty stubs.
    let executable: Vec<_> = stmts.iter().filter(|s| !matches!(s, ast::Stmt::Empty(_))).collect();
    let error_placeholder = matches!(executable.as_slice(), [ast::Stmt::Throw(t)]
        if matches!(&*t.arg, ast::Expr::New(n)
            if matches!(&*n.callee, ast::Expr::Ident(i) if i.sym == *"Error")
                && n.args.as_ref().is_some_and(|args| args.len() == 1
                    && args[0].spread.is_none()
                    && matches!(&*args[0].expr, ast::Expr::Lit(ast::Lit::Str(_))))));
    (empty, error_placeholder)
}

fn emit_virtual_task_tail(
    c: &mut Compiler,
    span: Span,
    name: &str,
    _description: String,
    _params: &[String],
    _uses: &[String],
) {
    c.emit(
        span,
        Op::Throw(Expr::Value(json!({
            "name": "Error",
            "message": format!("virtual task '{name}' is unsupported in cad-vm")
        }))),
    );
}

fn is_bare_query_expr(mut expr: &ast::Expr) -> bool {
    while let ast::Expr::Paren(p) = expr {
        expr = &p.expr;
    }
    match expr {
        ast::Expr::Assign(_) | ast::Expr::Update(_) => false,
        ast::Expr::Unary(u) if u.op == ast::UnaryOp::Void => false,
        ast::Expr::Call(call) => {
            if let ast::Callee::Expr(callee) = &call.callee {
                if let ast::Expr::Member(member) = &**callee {
                    if let ast::Expr::Ident(obj) = &*member.obj {
                        if obj.sym.as_ref() == "console" {
                            return false;
                        }
                    }
                    if let ast::MemberProp::Ident(prop) = &member.prop {
                        if matches!(
                            prop.sym.as_ref(),
                            "push"
                                | "pop"
                                | "shift"
                                | "unshift"
                                | "splice"
                                | "sort"
                                | "reverse"
                                | "set"
                                | "add"
                                | "delete"
                                | "clear"
                        ) {
                            return false;
                        }
                    }
                }
            }
            true
        }
        _ => true,
    }
}

