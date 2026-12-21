//! Static SWC AST preflight analyzer for `cad-vm`.
//!
//! Performs fast, domain-agnostic AST diagnostics before bytecode compilation:
//! - Unknown member access on configured known globals (with Levenshtein suggestions)
//! - Blocked host/Node `require(...)` / `import` module specifiers
//! - Unnecessary `await` on synchronous known-global calls
//! - Empty or comment-only scripts

use crate::VmError;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::time::Instant;
use swc_common::{FileName, SourceMap, Span, sync::Lrc};
use swc_ecma_ast as ast;
use swc_ecma_parser::{Parser, StringInput, Syntax, TsSyntax, lexer::Lexer};
use swc_ecma_visit::{Visit, VisitWith};

/// Node/host modules blocked inside the sandboxed VM unless explicitly registered.
const BLOCKED_HOST_MODULES: &[&str] = &[
    "fs",
    "child_process",
    "http",
    "https",
    "net",
    "os",
    "path",
    "process",
];

/// Maximum Levenshtein edit distance for unknown API member suggestions.
const MAX_SUGGESTION_DISTANCE: usize = 3;

/// Severity of an AST preflight diagnostic.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PreflightSeverity {
    Error,
    Warning,
}

/// One static AST preflight diagnostic with 1-based source coordinates.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreflightDiagnostic {
    pub severity: PreflightSeverity,
    pub code: String,
    pub message: String,
    pub line: usize,
    pub column: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suggestion: Option<String>,
}

/// Summary report emitted by [`preflight_source`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreflightReport {
    pub ast_nodes: usize,
    pub preflight_us: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub errors: Vec<PreflightDiagnostic>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<PreflightDiagnostic>,
}

/// Run static SWC AST preflight checks on JS/TS source before compilation.
///
/// If SWC fails to parse the source (syntax error), this returns an empty
/// [`PreflightReport`] so the downstream compiler emits its canonical
/// `SYNTAX_ERROR` diagnostic with exact caret snippets unchanged.
pub fn preflight_source(
    source: &str,
    filename: &str,
    known_globals: &BTreeMap<String, Vec<String>>,
    registered_modules: &[String],
) -> Result<PreflightReport, VmError> {
    let start = Instant::now();
    let Ok(preprocessed) = crate::compiler::preprocess_raw_triple_quotes(source) else {
        return Ok(PreflightReport {
            ast_nodes: 0,
            preflight_us: elapsed_us(start),
            errors: Vec::new(),
            warnings: Vec::new(),
        });
    };

    let map: Lrc<SourceMap> = Default::default();
    let logical_name = if filename.is_empty() {
        "script.ts".to_owned()
    } else {
        filename.to_owned()
    };
    let file = map.new_source_file(FileName::Custom(logical_name).into(), preprocessed);
    let syntax = Syntax::Typescript(TsSyntax {
        tsx: false,
        ..Default::default()
    });
    let lexer = Lexer::new(syntax, Default::default(), StringInput::from(&*file), None);
    let mut parser = Parser::new_from(lexer);
    let Ok(module) = parser.parse_module() else {
        return Ok(PreflightReport {
            ast_nodes: 0,
            preflight_us: elapsed_us(start),
            errors: Vec::new(),
            warnings: Vec::new(),
        });
    };

    let mut parse_errors = parser.take_errors();
    parse_errors.retain(|e| {
        !matches!(
            e.kind(),
            swc_ecma_parser::error::SyntaxError::ReturnNotAllowed
        )
    });
    if !parse_errors.is_empty() {
        return Ok(PreflightReport {
            ast_nodes: 0,
            preflight_us: elapsed_us(start),
            errors: Vec::new(),
            warnings: Vec::new(),
        });
    }

    let mut visitor = PreflightVisitor {
        map: &map,
        known_globals,
        registered_modules,
        scopes: Vec::new(),
        ast_nodes: 0,
        errors: Vec::new(),
        warnings: Vec::new(),
    };
    module.visit_with(&mut visitor);

    Ok(PreflightReport {
        ast_nodes: visitor.ast_nodes,
        preflight_us: elapsed_us(start),
        errors: visitor.errors,
        warnings: visitor.warnings,
    })
}

fn elapsed_us(start: Instant) -> u64 {
    u64::try_from(start.elapsed().as_micros()).unwrap_or(u64::MAX)
}

struct PreflightVisitor<'a> {
    map: &'a SourceMap,
    known_globals: &'a BTreeMap<String, Vec<String>>,
    registered_modules: &'a [String],
    scopes: Vec<BTreeSet<String>>,
    ast_nodes: usize,
    errors: Vec<PreflightDiagnostic>,
    warnings: Vec<PreflightDiagnostic>,
}

impl PreflightVisitor<'_> {
    fn is_shadowed(&self, name: &str) -> bool {
        self.scopes.iter().rev().any(|scope| scope.contains(name))
    }

    fn loc(&self, span: Span) -> (usize, usize) {
        let pos = self.map.lookup_char_pos(span.lo);
        (pos.line, pos.col.0 + 1)
    }

    fn check_blocked_module(&mut self, spec: &str, span: Span) {
        if !is_blocked_module(spec, self.registered_modules) {
            return;
        }
        let (line, column) = self.loc(span);
        let suggestion = if self.registered_modules.is_empty() {
            format!(
                "Remove `require(\"{spec}\")`; host filesystem, process, and network modules are unavailable in this sandbox."
            )
        } else {
            format!(
                "Remove `require(\"{spec}\")`; use only registered sandbox modules: {}.",
                self.registered_modules.join(", ")
            )
        };
        self.errors.push(PreflightDiagnostic {
            severity: PreflightSeverity::Error,
            code: "PREFLIGHT_BLOCKED_MODULE".to_owned(),
            message: format!("blocked host module `{spec}` cannot be loaded in sandbox"),
            line,
            column,
            suggestion: Some(suggestion),
        });
    }

    fn check_member_access(&mut self, member: &ast::MemberExpr) {
        let ast::Expr::Ident(obj_ident) = unwrap_parens(&member.obj) else {
            return;
        };
        let global_name = obj_ident.sym.as_ref();
        if self.is_shadowed(global_name) {
            return;
        }
        let Some(allowed) = self.known_globals.get(global_name) else {
            return;
        };
        let ast::MemberProp::Ident(prop_ident) = &member.prop else {
            return;
        };
        let prop_name = prop_ident.sym.as_ref();
        if allowed.iter().any(|candidate| candidate == prop_name) {
            return;
        }
        let (line, column) = self.loc(prop_ident.span);
        let suggestion = closest_member(prop_name, allowed)
            .map(|closest| format!("Did you mean `{global_name}.{closest}`?"));
        self.errors.push(PreflightDiagnostic {
            severity: PreflightSeverity::Error,
            code: "PREFLIGHT_UNKNOWN_API".to_owned(),
            message: format!("unknown API member `{global_name}.{prop_name}`"),
            line,
            column,
            suggestion,
        });
    }

    fn check_unnecessary_await(&mut self, await_expr: &ast::AwaitExpr) {
        let Some((global_name, method_name)) =
            extract_known_global_call(&await_expr.arg, self.known_globals)
        else {
            return;
        };
        if self.is_shadowed(global_name) {
            return;
        }
        let (line, column) = self.loc(await_expr.span);
        let target = match method_name {
            Some(method) => format!("{global_name}.{method}(...)"),
            None => format!("{global_name}[...](...)"),
        };
        self.warnings.push(PreflightDiagnostic {
            severity: PreflightSeverity::Warning,
            code: "PREFLIGHT_UNNECESSARY_AWAIT".to_owned(),
            message: format!("unnecessary `await` on synchronous call `{target}`"),
            line,
            column,
            suggestion: Some(format!(
                "Remove `await`; `{global_name}` methods execute synchronously."
            )),
        });
    }
}

impl Visit for PreflightVisitor<'_> {
    fn visit_module(&mut self, module: &ast::Module) {
        let is_empty = module.body.is_empty()
            || module
                .body
                .iter()
                .all(|item| matches!(item, ast::ModuleItem::Stmt(ast::Stmt::Empty(_))));
        if is_empty {
            self.warnings.push(PreflightDiagnostic {
                severity: PreflightSeverity::Warning,
                code: "PREFLIGHT_EMPTY_SCRIPT".to_owned(),
                message: "script contains no executable statements".to_owned(),
                line: 1,
                column: 1,
                suggestion: Some(
                    "Add executable statements or a return expression to produce output."
                        .to_owned(),
                ),
            });
            return;
        }

        let mut scope = BTreeSet::new();
        collect_module_bindings(&module.body, self.known_globals, &mut scope);
        self.scopes.push(scope);
        module.visit_children_with(self);
        self.scopes.pop();
    }

    fn visit_module_decl(&mut self, decl: &ast::ModuleDecl) {
        self.ast_nodes += 1;
        if let ast::ModuleDecl::Import(import_decl) = decl {
            if !import_decl.type_only {
                let spec = import_decl.src.value.to_string_lossy();
                self.check_blocked_module(&spec, import_decl.span);
            }
        }
        decl.visit_children_with(self);
    }

    fn visit_stmt(&mut self, stmt: &ast::Stmt) {
        self.ast_nodes += 1;
        stmt.visit_children_with(self);
    }

    fn visit_decl(&mut self, decl: &ast::Decl) {
        self.ast_nodes += 1;
        decl.visit_children_with(self);
    }

    fn visit_expr(&mut self, expr: &ast::Expr) {
        self.ast_nodes += 1;
        expr.visit_children_with(self);
    }

    fn visit_pat(&mut self, pat: &ast::Pat) {
        self.ast_nodes += 1;
        pat.visit_children_with(self);
    }

    fn visit_block_stmt(&mut self, block: &ast::BlockStmt) {
        let mut scope = BTreeSet::new();
        collect_stmt_bindings(&block.stmts, self.known_globals, &mut scope);
        self.scopes.push(scope);
        block.visit_children_with(self);
        self.scopes.pop();
    }

    fn visit_function(&mut self, func: &ast::Function) {
        let mut scope = BTreeSet::new();
        for param in &func.params {
            collect_pat_names(&param.pat, &mut scope);
        }
        self.scopes.push(scope);
        func.visit_children_with(self);
        self.scopes.pop();
    }

    fn visit_fn_expr(&mut self, fn_expr: &ast::FnExpr) {
        let mut scope = BTreeSet::new();
        if let Some(ident) = &fn_expr.ident {
            scope.insert(ident.sym.to_string());
        }
        self.scopes.push(scope);
        fn_expr.visit_children_with(self);
        self.scopes.pop();
    }

    fn visit_arrow_expr(&mut self, arrow: &ast::ArrowExpr) {
        let mut scope = BTreeSet::new();
        for pat in &arrow.params {
            collect_pat_names(pat, &mut scope);
        }
        self.scopes.push(scope);
        arrow.visit_children_with(self);
        self.scopes.pop();
    }

    fn visit_catch_clause(&mut self, clause: &ast::CatchClause) {
        let mut scope = BTreeSet::new();
        if let Some(param) = &clause.param {
            collect_pat_names(param, &mut scope);
        }
        self.scopes.push(scope);
        clause.visit_children_with(self);
        self.scopes.pop();
    }

    fn visit_for_stmt(&mut self, node: &ast::ForStmt) {
        let mut scope = BTreeSet::new();
        if let Some(ast::VarDeclOrExpr::VarDecl(var_decl)) = &node.init {
            collect_var_decl_bindings(var_decl, self.known_globals, &mut scope);
        }
        self.scopes.push(scope);
        node.visit_children_with(self);
        self.scopes.pop();
    }

    fn visit_for_in_stmt(&mut self, node: &ast::ForInStmt) {
        let mut scope = BTreeSet::new();
        if let ast::ForHead::VarDecl(var_decl) = &node.left {
            collect_var_decl_bindings(var_decl, self.known_globals, &mut scope);
        }
        self.scopes.push(scope);
        node.visit_children_with(self);
        self.scopes.pop();
    }

    fn visit_for_of_stmt(&mut self, node: &ast::ForOfStmt) {
        let mut scope = BTreeSet::new();
        if let ast::ForHead::VarDecl(var_decl) = &node.left {
            collect_var_decl_bindings(var_decl, self.known_globals, &mut scope);
        }
        self.scopes.push(scope);
        node.visit_children_with(self);
        self.scopes.pop();
    }

    fn visit_member_expr(&mut self, member: &ast::MemberExpr) {
        self.check_member_access(member);
        member.visit_children_with(self);
    }

    fn visit_call_expr(&mut self, call: &ast::CallExpr) {
        if !self.is_shadowed("require") {
            if let ast::Callee::Expr(callee) = &call.callee {
                if matches!(unwrap_parens(callee), ast::Expr::Ident(ident) if ident.sym == *"require")
                {
                    if let Some(spec) = extract_string_arg(call) {
                        self.check_blocked_module(&spec, call.span);
                    }
                }
            }
        }
        call.visit_children_with(self);
    }

    fn visit_await_expr(&mut self, await_expr: &ast::AwaitExpr) {
        self.check_unnecessary_await(await_expr);
        await_expr.visit_children_with(self);
    }
}

fn unwrap_parens(mut expr: &ast::Expr) -> &ast::Expr {
    while let ast::Expr::Paren(paren) = expr {
        expr = &paren.expr;
    }
    expr
}

fn extract_string_arg(call: &ast::CallExpr) -> Option<String> {
    let [ast::ExprOrSpread { spread: None, expr }] = &call.args[..] else {
        return None;
    };
    match unwrap_parens(expr) {
        ast::Expr::Lit(ast::Lit::Str(s)) => Some(s.value.to_string_lossy().into_owned()),
        ast::Expr::Tpl(tpl) if tpl.exprs.is_empty() && tpl.quasis.len() == 1 => {
            let quasi = tpl.quasis.first()?;
            Some(
                quasi
                    .cooked
                    .as_ref()
                    .map(|c| c.to_string_lossy().into_owned())
                    .unwrap_or_else(|| quasi.raw.to_string()),
            )
        }
        _ => None,
    }
}

fn is_blocked_module(spec: &str, registered_modules: &[String]) -> bool {
    let without_node = spec.strip_prefix("node:").unwrap_or(spec);
    let base = without_node
        .split_once('/')
        .map_or(without_node, |(head, _)| head);
    if registered_modules
        .iter()
        .any(|reg| reg == spec || reg == without_node || reg == base)
    {
        return false;
    }
    BLOCKED_HOST_MODULES.contains(&base)
}

fn extract_known_global_call<'a>(
    expr: &'a ast::Expr,
    known_globals: &BTreeMap<String, Vec<String>>,
) -> Option<(&'a str, Option<&'a str>)> {
    match unwrap_parens(expr) {
        ast::Expr::Call(call) => {
            let ast::Callee::Expr(callee) = &call.callee else {
                return None;
            };
            extract_known_global_member(unwrap_parens(callee), known_globals)
        }
        ast::Expr::OptChain(opt) => match &*opt.base {
            ast::OptChainBase::Call(opt_call) => {
                extract_known_global_member(unwrap_parens(&opt_call.callee), known_globals)
            }
            ast::OptChainBase::Member(_) => None,
        },
        _ => None,
    }
}

fn extract_known_global_member<'a>(
    expr: &'a ast::Expr,
    known_globals: &BTreeMap<String, Vec<String>>,
) -> Option<(&'a str, Option<&'a str>)> {
    let member = match expr {
        ast::Expr::Member(member) => member,
        ast::Expr::OptChain(opt) => match &*opt.base {
            ast::OptChainBase::Member(member) => member,
            ast::OptChainBase::Call(_) => return None,
        },
        _ => return None,
    };
    let ast::Expr::Ident(obj_ident) = unwrap_parens(&member.obj) else {
        return None;
    };
    let global_name = obj_ident.sym.as_ref();
    if !known_globals.contains_key(global_name) {
        return None;
    }
    let method_name = match &member.prop {
        ast::MemberProp::Ident(prop) => Some(prop.sym.as_ref()),
        _ => None,
    };
    Some((global_name, method_name))
}

fn collect_pat_names(pat: &ast::Pat, out: &mut BTreeSet<String>) {
    struct PatNames<'a>(&'a mut BTreeSet<String>);
    impl Visit for PatNames<'_> {
        fn visit_binding_ident(&mut self, node: &ast::BindingIdent) {
            self.0.insert(node.id.sym.to_string());
        }
        fn visit_expr(&mut self, _: &ast::Expr) {}
    }
    let mut collector = PatNames(out);
    pat.visit_with(&mut collector);
}

fn is_same_module_require(init: Option<&ast::Expr>, ident: &str) -> bool {
    let Some(expr) = init else {
        return false;
    };
    let ast::Expr::Call(call) = unwrap_parens(expr) else {
        return false;
    };
    let ast::Callee::Expr(callee) = &call.callee else {
        return false;
    };
    if !matches!(unwrap_parens(callee), ast::Expr::Ident(id) if id.sym == *"require") {
        return false;
    }
    let Some(spec) = extract_string_arg(call) else {
        return false;
    };
    let normalized = spec.strip_prefix("host:").unwrap_or(&spec);
    normalized == ident
}

fn collect_var_decl_bindings(
    var_decl: &ast::VarDecl,
    known_globals: &BTreeMap<String, Vec<String>>,
    out: &mut BTreeSet<String>,
) {
    for declarator in &var_decl.decls {
        if let ast::Pat::Ident(binding) = &declarator.name {
            let name = binding.id.sym.as_ref();
            if known_globals.contains_key(name)
                && is_same_module_require(declarator.init.as_deref(), name)
            {
                continue;
            }
            out.insert(name.to_owned());
        } else {
            collect_pat_names(&declarator.name, out);
        }
    }
}

fn collect_stmt_bindings(
    stmts: &[ast::Stmt],
    known_globals: &BTreeMap<String, Vec<String>>,
    out: &mut BTreeSet<String>,
) {
    for stmt in stmts {
        if let ast::Stmt::Decl(decl) = stmt {
            match decl {
                ast::Decl::Var(var_decl) => collect_var_decl_bindings(var_decl, known_globals, out),
                ast::Decl::Fn(fn_decl) => {
                    out.insert(fn_decl.ident.sym.to_string());
                }
                ast::Decl::Class(class_decl) => {
                    out.insert(class_decl.ident.sym.to_string());
                }
                _ => {}
            }
        }
    }
}

fn collect_module_bindings(
    items: &[ast::ModuleItem],
    known_globals: &BTreeMap<String, Vec<String>>,
    out: &mut BTreeSet<String>,
) {
    for item in items {
        match item {
            ast::ModuleItem::Stmt(stmt) => {
                collect_stmt_bindings(std::slice::from_ref(stmt), known_globals, out);
            }
            ast::ModuleItem::ModuleDecl(ast::ModuleDecl::Import(import_decl))
                if !import_decl.type_only =>
            {
                let spec = import_decl.src.value.to_string_lossy();
                let normalized = spec.strip_prefix("host:").unwrap_or(&spec);
                for specifier in &import_decl.specifiers {
                    match specifier {
                        ast::ImportSpecifier::Namespace(ns) => {
                            let local = ns.local.sym.as_ref();
                            if !(known_globals.contains_key(local) && normalized == local) {
                                out.insert(local.to_owned());
                            }
                        }
                        ast::ImportSpecifier::Default(def) => {
                            let local = def.local.sym.as_ref();
                            if !(known_globals.contains_key(local) && normalized == local) {
                                out.insert(local.to_owned());
                            }
                        }
                        ast::ImportSpecifier::Named(named) if !named.is_type_only => {
                            out.insert(named.local.sym.to_string());
                        }
                        ast::ImportSpecifier::Named(_) => {}
                    }
                }
            }
            ast::ModuleItem::ModuleDecl(ast::ModuleDecl::ExportDecl(export_decl)) => match &export_decl.decl {
                ast::Decl::Var(var_decl) => collect_var_decl_bindings(var_decl, known_globals, out),
                ast::Decl::Fn(fn_decl) => {
                    out.insert(fn_decl.ident.sym.to_string());
                }
                ast::Decl::Class(class_decl) => {
                    out.insert(class_decl.ident.sym.to_string());
                }
                _ => {}
            },
            ast::ModuleItem::ModuleDecl(_) => {}
        }
    }
}

fn closest_member<'a>(target: &str, candidates: &'a [String]) -> Option<&'a str> {
    let mut best: Option<(usize, &'a str)> = None;
    for candidate in candidates {
        let dist = levenshtein_distance(target, candidate);
        if dist <= MAX_SUGGESTION_DISTANCE {
            let replace = match best {
                None => true,
                Some((best_dist, best_name)) => {
                    dist < best_dist || (dist == best_dist && candidate.as_str() < best_name)
                }
            };
            if replace {
                best = Some((dist, candidate.as_str()));
            }
        }
    }
    best.map(|(_, name)| name)
}

fn levenshtein_distance(a: &str, b: &str) -> usize {
    let a_chars: Vec<char> = a.chars().collect();
    let b_chars: Vec<char> = b.chars().collect();
    if a_chars.is_empty() {
        return b_chars.len();
    }
    if b_chars.is_empty() {
        return a_chars.len();
    }
    let mut prev: Vec<usize> = (0..=b_chars.len()).collect();
    let mut curr = vec![0usize; b_chars.len() + 1];
    for (i, &ca) in a_chars.iter().enumerate() {
        curr[0] = i + 1;
        for (j, &cb) in b_chars.iter().enumerate() {
            let cost = usize::from(ca != cb);
            let del = prev[j + 1] + 1;
            let ins = curr[j] + 1;
            let sub = prev[j] + cost;
            curr[j + 1] = del.min(ins).min(sub);
        }
        std::mem::swap(&mut prev, &mut curr);
    }
    prev[b_chars.len()]
}
