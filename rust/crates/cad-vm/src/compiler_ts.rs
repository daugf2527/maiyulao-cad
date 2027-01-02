//! TypeScript syntax support for the resumable JS/TS VM.
//!
//! User programs are parsed with SWC's `TsSyntax` first, exactly as the
//! production preflight (`preflight.rs`) and the pre-Stage-8 compiler always did,
//! and fall back to plain `EsSyntax` only when the TypeScript grammar rejects the
//! source. TypeScript-first is required, not a preference: `f<T>(x)` and
//! `new Set<number>([1, 2])` are *also* valid ES (`(f < T) > (x)`), so an
//! ES-first parse silently turns a TypeScript generic call into a comparison
//! whenever the script carries no other TypeScript syntax. Internal (prelude /
//! stdlib) sources stay ES-only. The parsed module then goes through a single
//! AST-to-AST pass that:
//! - erases type-only declarations (`interface`, `type`, `declare`, `import type`,
//!   `export type`, overloads, `this: T` parameters, type annotations, generics)
//! - unwraps expression/target wrappers (`as`, `satisfies`, `!`, `<T>x`, `as const`, `fn<T>`)
//! - lowers TS parameter properties (`constructor(public x: number, private y = 1)`)
//! - lowers `enum` / `const enum` (constant folding, auto-increment, member references,
//!   reverse mapping for numeric/computed members & string enums)
//! - lowers simple `namespace` blocks and ESM `export` / `export default` declarations.

use swc_common::{DUMMY_SP, Span, Spanned, comments::SingleThreadedComments, sync::Lrc};
use swc_ecma_ast as ast;
use swc_ecma_parser::{
    EsSyntax, Parser, StringInput, Syntax, TsSyntax, error::SyntaxError, lexer::Lexer,
};
use swc_ecma_visit::{Visit, VisitMut, VisitMutWith, VisitWith};

/// Result of attempting TS-first, ES-fallback parsing.
pub(super) enum ParseOutcome {
    Ok {
        module: ast::Module,
        comments: SingleThreadedComments,
    },
    Err {
        errors: Vec<swc_ecma_parser::error::Error>,
    },
    /// Brackets nest deeper than [`MAX_SOURCE_NESTING`]; the source was not
    /// handed to SWC. `offset` is the byte offset of the first opener past it.
    TooDeep { offset: usize },
}

/// Deepest `(`, `[`, `{` or `${` nesting a source may reach before it is
/// handed to SWC. SWC's recursive-descent parser spends several stack frames
/// per level, the instruction budget never sees parsing, and a few thousand
/// `(` overflow the thread stack and abort the process. SWC's own stack
/// growth does not cover every construct: 512 nested arrow functions
/// (`() => (() => (...))`) still overflow a 2 MiB thread in an optimised
/// build, while 256 fit in an unoptimised one. Real programs stay far below
/// this.
pub(crate) const MAX_SOURCE_NESTING: usize = 256;
pub(crate) const MAX_AST_DEPTH: usize = 768;

/// Byte offset of the first AST node deeper than `limit` (`expr`, `stmt`, `pat`,
/// or `ts_type`), bounding zero-bracket constructs such as `x => x => ...`,
/// `1 + 1 + ...`, `a ? b : ...`, and `!!!x` on every target including `wasm32`.
pub(crate) fn ast_depth_overflow(module: &ast::Module, base_pos: u32, limit: usize) -> Option<usize> {
    struct DepthChecker {
        base_pos: u32,
        limit: usize,
        depth: usize,
        overflow: Option<usize>,
    }
    impl DepthChecker {
        fn enter<T: Spanned>(&mut self, node: &T, visit_children: impl FnOnce(&mut Self)) {
            if self.overflow.is_some() {
                return;
            }
            self.depth += 1;
            if self.depth > self.limit {
                self.overflow = Some(node.span().lo.0.saturating_sub(self.base_pos) as usize);
                self.depth -= 1;
                return;
            }
            crate::compiler::with_compiler_stack(|| visit_children(self));
            self.depth -= 1;
        }
    }
    impl Visit for DepthChecker {
        fn visit_expr(&mut self, node: &ast::Expr) {
            self.enter(node, |me| node.visit_children_with(me));
        }
        fn visit_stmt(&mut self, node: &ast::Stmt) {
            self.enter(node, |me| node.visit_children_with(me));
        }
        fn visit_pat(&mut self, node: &ast::Pat) {
            self.enter(node, |me| node.visit_children_with(me));
        }
        fn visit_ts_type(&mut self, node: &ast::TsType) {
            self.enter(node, |me| node.visit_children_with(me));
        }
    }
    let mut checker = DepthChecker {
        base_pos,
        limit,
        depth: 0,
        overflow: None,
    };
    crate::compiler::with_compiler_stack(|| module.visit_with(&mut checker));
    checker.overflow
}

/// Byte offset of the first `(`, `[`, `{` or template `${` that nests deeper
/// than `limit`, found in one lexical pass before parsing. Brackets inside
/// string literals, template text, regular expression literals and comments do
/// not count. A `/` is read as a regular expression where an operand may begin
/// (after an operator, an opening bracket or an operator keyword) and as
/// division after an operand; a string or regular expression that reaches a
/// line end stops there, as an unterminated one does in the real grammar.
/// Unbalanced closers are ignored: reporting them is the parser's job.
struct NestScanState {
    stack: Vec<(u8, usize, usize)>,
    regex_allowed: bool,
    after_dot: bool,
    cond_keyword: bool,
    expr_value_expected: bool,
    flow_depth: usize,
    prefix_ops: usize,
    expr_ops: usize,
    saw_newline: bool,
    after_arrow: bool,
    pending_if_chain: bool,
    max_flow: Option<usize>,
    max_ops: Option<usize>,
}

impl NestScanState {
    fn new(chain_limits: Option<(usize, usize)>) -> Self {
        Self {
            stack: Vec::new(),
            regex_allowed: true,
            after_dot: false,
            cond_keyword: false,
            expr_value_expected: true,
            flow_depth: 0,
            prefix_ops: 0,
            expr_ops: 0,
            saw_newline: false,
            after_arrow: false,
            pending_if_chain: false,
            max_flow: chain_limits.map(|(flow, _)| flow),
            max_ops: chain_limits.map(|(_, ops)| ops),
        }
    }

    fn reset_stmt(&mut self) {
        self.flow_depth = 0;
        self.prefix_ops = 0;
        self.expr_ops = 0;
        self.after_arrow = false;
        self.pending_if_chain = false;
    }

    fn clear_pending_if(&mut self) {
        if self.pending_if_chain {
            self.flow_depth = 0;
            self.pending_if_chain = false;
        }
    }

    fn check_asi_reset(&mut self) {
        if !self.regex_allowed && self.saw_newline && !self.after_dot {
            self.reset_stmt();
        }
    }

    fn bump_flow(&mut self, pos: usize) -> Option<usize> {
        self.flow_depth += 1;
        self.max_flow.filter(|&limit| self.flow_depth > limit).map(|_| pos)
    }

    fn bump_prefix(&mut self, pos: usize) -> Option<usize> {
        self.prefix_ops += 1;
        self.max_flow.filter(|&limit| self.prefix_ops > limit).map(|_| pos)
    }

    fn bump_expr_op(&mut self, pos: usize) -> Option<usize> {
        self.expr_ops += 1;
        self.max_ops.filter(|&limit| self.expr_ops > limit).map(|_| pos)
    }

    fn set_after_operand(&mut self) {
        self.regex_allowed = false;
        self.after_dot = false;
        self.cond_keyword = false;
        self.expr_value_expected = false;
        self.prefix_ops = 0;
        self.after_arrow = false;
    }

    fn push_template_if_interp(
        &mut self,
        b: &[u8],
        i: &mut usize,
        open_pos: Option<usize>,
        limit: usize,
    ) -> Option<usize> {
        if scan_template_text(b, i) {
            self.stack.push((b'$', self.flow_depth, self.expr_ops));
            if self.stack.len() > limit {
                return Some(open_pos.unwrap_or(*i - 2));
            }
            self.regex_allowed = true;
            self.expr_value_expected = true;
            self.flow_depth = 0;
            self.expr_ops = 0;
            self.prefix_ops = 0;
            self.after_arrow = false;
            self.pending_if_chain = false;
        } else {
            self.set_after_operand();
        }
        self.after_dot = false;
        self.cond_keyword = false;
        self.saw_newline = false;
        None
    }

    fn push_open(
        &mut self,
        tag: u8,
        pos: usize,
        limit: usize,
        expr_val: bool,
        saved_flow: usize,
    ) -> Option<usize> {
        self.stack.push((tag, saved_flow, self.expr_ops));
        if self.stack.len() > limit {
            return Some(pos);
        }
        self.regex_allowed = true;
        self.after_dot = false;
        self.cond_keyword = false;
        self.expr_value_expected = expr_val;
        self.flow_depth = 0;
        self.expr_ops = 0;
        self.prefix_ops = 0;
        self.after_arrow = false;
        self.pending_if_chain = false;
        None
    }

    fn consume_word(&mut self, b: &[u8], i: &mut usize) -> Option<usize> {
        const OPERATOR_WORDS: &[&[u8]] = &[
            b"return", b"typeof", b"case", b"do", b"else", b"in", b"of", b"new", b"delete",
            b"void", b"throw", b"instanceof", b"yield", b"await",
        ];
        const BINARY_OP_WORDS: &[&[u8]] = &[b"as", b"satisfies", b"in", b"instanceof", b"of", b"is"];
        const PREFIX_OP_WORDS: &[&[u8]] = &[b"typeof", b"void", b"delete", b"await", b"yield", b"new"];
        const COND_WORDS: &[&[u8]] = &[b"if", b"while", b"for", b"with"];
        const STMT_START_WORDS: &[&[u8]] = &[
            b"const", b"let", b"var", b"return", b"throw", b"break", b"continue", b"debugger",
            b"import", b"export", b"switch", b"try", b"catch", b"finally",
            b"case", b"default", b"function", b"class", b"enum", b"interface",
        ];
        let start = *i;
        while *i < b.len() && is_js_word_byte(b[*i]) {
            *i += if b[*i] == b'\\' { 2 } else { 1 };
        }
        let word = &b[start..(*i).min(b.len())];
        if self.after_dot {
            self.set_after_operand();
            return None;
        }
        let is_binary_word = BINARY_OP_WORDS.contains(&word);
        if word == b"else" {
            self.pending_if_chain = false;
        } else {
            self.clear_pending_if();
            if !is_binary_word {
                self.check_asi_reset();
            }
        }
        if STMT_START_WORDS.contains(&word) {
            self.reset_stmt();
        } else if COND_WORDS.contains(&word) {
            if let Some(off) = self.bump_flow(start) {
                return Some(off);
            }
        } else if PREFIX_OP_WORDS.contains(&word) {
            if let Some(off) = self.bump_prefix(start) {
                return Some(off);
            }
        } else if is_binary_word {
            if let Some(off) = self.bump_expr_op(start) {
                return Some(off);
            }
        }
        let is_op = OPERATOR_WORDS.contains(&word) || is_binary_word;
        self.regex_allowed = is_op;
        self.cond_keyword = COND_WORDS.contains(&word);
        self.expr_value_expected = is_op && word != b"else" && word != b"do";
        self.after_dot = false;
        self.after_arrow = false;
        if !PREFIX_OP_WORDS.contains(&word) {
            self.prefix_ops = 0;
        }
        None
    }

    fn scan_open_delim(&mut self, c: u8, pos: usize, limit: usize) -> Option<usize> {
        let is_postfix = matches!(c, b'(' | b'[') && !self.regex_allowed && !self.cond_keyword;
        if is_postfix {
            if let Some(off) = self.bump_expr_op(pos) {
                return Some(off);
            }
        }
        let (tag, expr_val, saved_flow) = match c {
            b'(' => (if self.cond_keyword { b'I' } else { b'(' }, true, self.flow_depth),
            b'[' => (b'[', true, self.flow_depth),
            _ if self.after_arrow => (b'A', false, self.flow_depth.saturating_sub(1)),
            _ if self.regex_allowed && !self.expr_value_expected => (b'B', false, self.flow_depth),
            _ => (b'{', false, self.flow_depth),
        };
        self.push_open(tag, pos, limit, expr_val, saved_flow)
    }

    fn scan_close_delim(&mut self) {
        let popped = self
            .stack
            .last()
            .is_some_and(|(o, _, _)| *o != b'$')
            .then(|| self.stack.pop())
            .flatten();
        if let Some((tag, saved_flow, saved_ops)) = popped {
            self.flow_depth = saved_flow;
            self.expr_ops = saved_ops;
            self.set_after_operand();
            self.regex_allowed = matches!(tag, b'I' | b'B');
            self.pending_if_chain = tag == b'B';
        } else {
            self.set_after_operand();
        }
    }

    fn scan_operator_punct(&mut self, c: u8, pos: usize) -> Option<usize> {
        self.clear_pending_if();
        if c == b',' {
            self.reset_stmt();
            self.regex_allowed = true;
            self.after_dot = false;
            self.cond_keyword = false;
            self.expr_value_expected = true;
            return None;
        }
        if c == b'~' || ((c == b'+' || c == b'-') && self.regex_allowed) {
            if let Some(off) = self.bump_prefix(pos) {
                return Some(off);
            }
        } else if !self.regex_allowed {
            if let Some(off) = self.bump_expr_op(pos) {
                return Some(off);
            }
        }
        self.regex_allowed = true;
        self.after_dot = false;
        self.cond_keyword = false;
        self.after_arrow = false;
        self.expr_value_expected = matches!(
            c,
            b'=' | b':' | b'?' | b'&' | b'|' | b'^' | b'+' | b'-' | b'*' | b'/' | b'%' | b'<' | b'>' | b'~'
        );
        None
    }
}

fn is_js_word_byte(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_' || c == b'$' || c == b'\\' || c >= 0x80
}

fn scan_template_text(b: &[u8], i: &mut usize) -> bool {
    while *i < b.len() {
        match b[*i] {
            b'\\' => *i += 2,
            b'`' => {
                *i += 1;
                return false;
            }
            b'$' if b.get(*i + 1) == Some(&b'{') => {
                *i += 2;
                return true;
            }
            _ => *i += 1,
        }
    }
    false
}

fn skip_regex_literal(b: &[u8], i: &mut usize) {
    *i += 1;
    let mut class = false;
    while *i < b.len() && b[*i] != b'\n' && b[*i] != b'\r' {
        match b[*i] {
            b'\\' => *i += 1,
            b'[' => class = true,
            b']' => class = false,
            b'/' if !class => break,
            _ => {}
        }
        *i += 1;
    }
    *i += 1;
}

fn skip_quoted_string(b: &[u8], i: &mut usize, quote: u8) {
    *i += 1;
    while *i < b.len() && b[*i] != quote && b[*i] != b'\n' && b[*i] != b'\r' {
        *i += if b[*i] == b'\\' { 2 } else { 1 };
    }
    *i += 1;
}

impl NestScanState {
    fn scan_dot(&mut self, b: &[u8], i: &mut usize) -> Option<usize> {
        self.clear_pending_if();
        let is_spread = b.get(*i + 1) == Some(&b'.') && b.get(*i + 2) == Some(&b'.');
        if !is_spread && !self.regex_allowed {
            if let Some(off) = self.bump_expr_op(*i) {
                return Some(off);
            }
        }
        self.set_after_operand();
        self.after_dot = !is_spread && !b.get(*i + 1).is_some_and(u8::is_ascii_digit);
        self.regex_allowed = is_spread;
        self.expr_value_expected = is_spread;
        *i += if is_spread { 3 } else { 1 };
        None
    }

    fn scan_bang(&mut self, pos: usize) -> Option<usize> {
        self.clear_pending_if();
        if self.regex_allowed {
            if let Some(off) = self.bump_prefix(pos) {
                return Some(off);
            }
        } else if let Some(off) = self.bump_expr_op(pos) {
            return Some(off);
        }
        self.after_dot = false;
        self.cond_keyword = false;
        self.after_arrow = false;
        self.expr_value_expected = self.regex_allowed;
        None
    }
}

fn scan_source_limits(
    source: &str,
    bracket_limit: usize,
    chain_limits: Option<(usize, usize)>,
) -> Option<usize> {
    let b = source.as_bytes();
    let mut st = NestScanState::new(chain_limits);
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        match c {
            b'\r' | b'\n' => {
                st.saw_newline = true;
                i += 1;
                continue;
            }
            b' ' | b'\t' | 0x0b | 0x0c => {
                i += 1;
                continue;
            }
            b'/' if b.get(i + 1) == Some(&b'/') => {
                while i < b.len() && b[i] != b'\n' {
                    i += 1;
                }
                continue;
            }
            b'/' if b.get(i + 1) == Some(&b'*') => {
                let end = source[i + 2..].find("*/").map_or(b.len(), |off| i + 2 + off + 2);
                if source[i + 2..end.min(b.len())].contains(['\n', '\r']) {
                    st.saw_newline = true;
                }
                i = end;
                continue;
            }
            b'\'' | b'"' => {
                st.clear_pending_if();
                st.check_asi_reset();
                skip_quoted_string(b, &mut i, c);
                st.set_after_operand();
            }
            b'`' => {
                st.clear_pending_if();
                st.check_asi_reset();
                let start = i;
                i += 1;
                if let Some(off) = st.push_template_if_interp(b, &mut i, Some(start), bracket_limit) {
                    return Some(off);
                }
            }
            b'/' if st.regex_allowed => {
                st.clear_pending_if();
                skip_regex_literal(b, &mut i);
                st.set_after_operand();
            }
            b'(' | b'[' | b'{' => {
                st.clear_pending_if();
                if let Some(off) = st.scan_open_delim(c, i, bracket_limit) {
                    return Some(off);
                }
                i += 1;
            }
            b'}' if st.stack.last().is_some_and(|(o, _, _)| *o == b'$') => {
                st.stack.pop();
                i += 1;
                if let Some(off) = st.push_template_if_interp(b, &mut i, None, bracket_limit) {
                    return Some(off);
                }
            }
            b')' | b']' | b'}' => {
                st.clear_pending_if();
                st.scan_close_delim();
                i += 1;
            }
            b'.' => {
                if let Some(off) = st.scan_dot(b, &mut i) {
                    return Some(off);
                }
            }
            b'!' if b.get(i + 1) != Some(&b'=') => {
                if let Some(off) = st.scan_bang(i) {
                    return Some(off);
                }
                i += 1;
            }
            b'+' | b'-' if b.get(i + 1) == Some(&c) => {
                st.clear_pending_if();
                if st.regex_allowed {
                    if let Some(off) = st.bump_prefix(i) {
                        return Some(off);
                    }
                }
                i += 2;
                st.set_after_operand();
            }
            b'=' if b.get(i + 1) == Some(&b'>') => {
                st.clear_pending_if();
                if let Some(off) = st.bump_flow(i) {
                    return Some(off);
                }
                i += 2;
                st.regex_allowed = true;
                st.after_dot = false;
                st.cond_keyword = false;
                st.expr_value_expected = true;
                st.prefix_ops = 0;
                st.after_arrow = true;
            }
            b';' => {
                i += 1;
                st.reset_stmt();
                st.set_after_operand();
                st.regex_allowed = true;
            }
            c if is_js_word_byte(c) => {
                if let Some(off) = st.consume_word(b, &mut i) {
                    return Some(off);
                }
            }
            _ => {
                if let Some(off) = st.scan_operator_punct(c, i) {
                    return Some(off);
                }
                i += 1;
            }
        }
        st.saw_newline = false;
    }
    None
}

/// Bracket-only scan (no zero-bracket chain limits), kept for the scanner's
/// unit tests; production callers use [`source_depth_overflow`].
#[cfg(test)]
pub(crate) fn nesting_overflow(source: &str, limit: usize) -> Option<usize> {
    scan_source_limits(source, limit, None)
}

pub(crate) fn source_depth_overflow(source: &str) -> Option<usize> {
    scan_source_limits(source, MAX_SOURCE_NESTING, Some((MAX_SOURCE_NESTING, MAX_AST_DEPTH)))
}

fn try_parse_once(
    file: &Lrc<swc_common::SourceFile>,
    syntax: Syntax,
    allow_top_level_return: bool,
) -> (
    Option<ast::Module>,
    SingleThreadedComments,
    Vec<swc_ecma_parser::error::Error>,
) {
    let comments = SingleThreadedComments::default();
    let lexer = Lexer::new(
        syntax,
        Default::default(),
        StringInput::from(&**file),
        Some(&comments),
    );
    let mut parser = Parser::new_from(lexer);
    match crate::compiler::with_parse_stack(|| parser.parse_module()) {
        Ok(module) => {
            let mut errs = parser.take_errors();
            if allow_top_level_return {
                errs.retain(|e| !matches!(e.kind(), SyntaxError::ReturnNotAllowed));
            }
            (Some(module), comments, errs)
        }
        Err(err) => {
            let mut errs = vec![err];
            errs.extend(parser.take_errors());
            (None, comments, errs)
        }
    }
}

/// Parse a module. Internal sources (`strict_es_only`) are parsed as plain ES
/// only. User sources are parsed as TypeScript first, so a generic call such as
/// `f<T>(x)` or `new Set<number>(xs)` keeps its TypeScript meaning instead of
/// the ES reading `(f < T) > (x)`; plain ES is tried only when the TypeScript
/// grammar rejects the source.
pub(super) fn parse_module_ts_or_es(
    file: &Lrc<swc_common::SourceFile>,
    allow_top_level_return: bool,
    strict_es_only: bool,
) -> ParseOutcome {
    if let Some(offset) = source_depth_overflow(&file.src) {
        return ParseOutcome::TooDeep { offset };
    }
    crate::compiler::with_parse_stack(|| {
        let es_syntax = Syntax::Es(EsSyntax {
            allow_return_outside_function: allow_top_level_return,
            ..Default::default()
        });
        if strict_es_only {
            return match try_parse_once(file, es_syntax, allow_top_level_return) {
                (Some(module), comments, errs) if errs.is_empty() => {
                    ParseOutcome::Ok { module, comments }
                }
                (_, _, errors) => ParseOutcome::Err { errors },
            };
        }
        let ts_syntax = Syntax::Typescript(TsSyntax {
            tsx: false,
            ..Default::default()
        });
        let (ts_mod, ts_comments, ts_errs) = try_parse_once(file, ts_syntax, allow_top_level_return);
        if let Some(module) = ts_mod {
            if ts_errs.is_empty() {
                if let Some(offset) = ast_depth_overflow(&module, file.start_pos.0, MAX_AST_DEPTH) {
                    return ParseOutcome::TooDeep { offset };
                }
                return ParseOutcome::Ok {
                    module,
                    comments: ts_comments,
                };
            }
        }
        let (es_mod, es_comments, es_errs) = try_parse_once(file, es_syntax, allow_top_level_return);
        if let Some(module) = es_mod {
            if es_errs.is_empty() {
                if let Some(offset) = ast_depth_overflow(&module, file.start_pos.0, MAX_AST_DEPTH) {
                    return ParseOutcome::TooDeep { offset };
                }
                return ParseOutcome::Ok {
                    module,
                    comments: es_comments,
                };
            }
        }
        // Both grammars rejected it: report whichever error reached further into
        // the source (the more specific diagnostic); on a tie keep the TypeScript
        // diagnostic, which is what user programs have always been reported with.
        let first_pos =
            |errs: &[swc_ecma_parser::error::Error]| errs.first().map(|e| e.span().lo.0);
        match (first_pos(&ts_errs), first_pos(&es_errs)) {
            (Some(ts_pos), Some(es_pos)) if es_pos > ts_pos => ParseOutcome::Err { errors: es_errs },
            (None, Some(_)) => ParseOutcome::Err { errors: es_errs },
            _ => ParseOutcome::Err { errors: ts_errs },
        }
    })
}

/// Collect names explicitly exported via ESM `export` before stripping, so
/// `uncalled_functions` treats exported helpers as intentionally reachable.
pub(super) fn collect_exported_names(module: &ast::Module) -> std::collections::BTreeSet<String> {
    let mut out = std::collections::BTreeSet::new();
    for item in &module.body {
        match item {
            ast::ModuleItem::ModuleDecl(ast::ModuleDecl::ExportDecl(exp)) => match &exp.decl {
                ast::Decl::Fn(f) => {
                    out.insert(f.ident.sym.to_string());
                }
                ast::Decl::Class(c) => {
                    out.insert(c.ident.sym.to_string());
                }
                ast::Decl::Var(v) => {
                    for d in &v.decls {
                        collect_pat_ident_names(&d.name, &mut out);
                    }
                }
                ast::Decl::TsEnum(e) => {
                    out.insert(e.id.sym.to_string());
                }
                _ => {}
            },
            ast::ModuleItem::ModuleDecl(ast::ModuleDecl::ExportDefaultDecl(exp)) => {
                match &exp.decl {
                    ast::DefaultDecl::Fn(f) => {
                        if let Some(id) = &f.ident {
                            out.insert(id.sym.to_string());
                        }
                    }
                    ast::DefaultDecl::Class(c) => {
                        if let Some(id) = &c.ident {
                            out.insert(id.sym.to_string());
                        }
                    }
                    _ => {}
                }
            }
            ast::ModuleItem::ModuleDecl(ast::ModuleDecl::ExportNamed(named))
                if !named.type_only =>
            {
                for spec in &named.specifiers {
                    if let ast::ExportSpecifier::Named(n) = spec {
                        if !n.is_type_only {
                            if let ast::ModuleExportName::Ident(id) = &n.orig {
                                out.insert(id.sym.to_string());
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }
    out
}

/// Erase TypeScript-only syntax and lower TS runtime sugar (`enum`, parameter
/// properties, `namespace`) plus ESM `export` declarations into plain JS AST.
///
/// With `allow_exports_assign`, each runtime `export` also assigns
/// `exports["name"]`. Those assignments are emitted only when the program will
/// actually get Node's `module` / `exports` pair, which the compiler installs
/// exactly when the program binds neither name anywhere (`commonjs` in
/// `compiler.rs`, decided with the same `Bound` visitor used here). Deciding it
/// any other way would either clobber a user's own `exports` binding or emit
/// writes to an `exports` that is never defined.
pub(super) fn strip_typescript(module: &mut ast::Module, allow_exports_assign: bool) {
    let emit_exports =
        allow_exports_assign && has_export_items(module) && !binds_commonjs_names(module);
    lower_and_strip(module, emit_exports);
}

fn lower_and_strip(module: &mut ast::Module, emit_exports: bool) {
    // 1. Transform top-level ModuleItems (imports, exports, ambient decls).
    let old_body = std::mem::take(&mut module.body);
    let mut new_body = Vec::with_capacity(old_body.len());
    for item in old_body {
        lower_module_item(item, emit_exports, &mut new_body);
    }
    module.body = new_body;

    // 2. Recursively strip types and lower TS sugar across the entire AST.
    let mut stripper = TsStripper;
    crate::compiler::with_compiler_stack(|| module.visit_mut_with(&mut stripper));
}

/// Whether the module has any ESM `export` (or TS `export =`) item that could
/// lower to an `exports[...]` / `module.exports` assignment.
fn has_export_items(module: &ast::Module) -> bool {
    module.body.iter().any(|item| {
        matches!(
            item,
            ast::ModuleItem::ModuleDecl(
                ast::ModuleDecl::ExportDecl(_)
                    | ast::ModuleDecl::ExportDefaultDecl(_)
                    | ast::ModuleDecl::ExportDefaultExpr(_)
                    | ast::ModuleDecl::ExportNamed(_)
                    | ast::ModuleDecl::TsExportAssignment(_)
            )
        )
    })
}

/// Whether the program the compiler will see binds `module` or `exports`
/// itself (a variable, parameter, catch binding, function or class anywhere),
/// in which case the compiler installs no CommonJS pair. Measured on the
/// stripped program, with the compiler's own `Bound` visitor, so a name that
/// only occurs in an erased type position (`(exports: T) => void`) or an erased
/// overload signature does not count. The generated assignments bind nothing,
/// so stripping without them yields the same bound names.
fn binds_commonjs_names(module: &ast::Module) -> bool {
    let mut probe = module.clone();
    lower_and_strip(&mut probe, false);
    let mut bound = super::Bound(
        std::collections::BTreeSet::new(),
        std::collections::BTreeMap::new(),
    );
    probe.visit_with(&mut bound);
    bound.0.contains("module") || bound.0.contains("exports")
}

fn lower_export_decl(
    exp: ast::ExportDecl,
    emit_exports: bool,
    out: &mut Vec<ast::ModuleItem>,
) {
    let span = exp.span;
    match exp.decl {
        ast::Decl::TsInterface(_) | ast::Decl::TsTypeAlias(_) => {}
        ast::Decl::Fn(f) if f.declare || f.function.body.is_none() => {}
        ast::Decl::Var(v) if v.declare => {}
        ast::Decl::Class(c) if c.declare => {}
        ast::Decl::TsEnum(e) if e.declare => {}
        ast::Decl::TsModule(m) if m.declare => {}
        ast::Decl::Fn(f) => {
            let name = f.ident.sym.to_string();
            out.push(ast::ModuleItem::Stmt(ast::Stmt::Decl(ast::Decl::Fn(f))));
            if emit_exports {
                out.push(ast::ModuleItem::Stmt(make_export_assign(
                    &name,
                    make_ident_expr(&name, span),
                    span,
                )));
            }
        }
        ast::Decl::Class(c) => {
            let name = c.ident.sym.to_string();
            out.push(ast::ModuleItem::Stmt(ast::Stmt::Decl(ast::Decl::Class(c))));
            if emit_exports {
                out.push(ast::ModuleItem::Stmt(make_export_assign(
                    &name,
                    make_ident_expr(&name, span),
                    span,
                )));
            }
        }
        ast::Decl::Var(v) => {
            let mut exported = Vec::new();
            for d in &v.decls {
                let mut names = std::collections::BTreeSet::new();
                collect_pat_ident_names(&d.name, &mut names);
                exported.extend(names);
            }
            out.push(ast::ModuleItem::Stmt(ast::Stmt::Decl(ast::Decl::Var(v))));
            if emit_exports {
                for name in exported {
                    out.push(ast::ModuleItem::Stmt(make_export_assign(
                        &name,
                        make_ident_expr(&name, span),
                        span,
                    )));
                }
            }
        }
        ast::Decl::TsEnum(e) => {
            let name = e.id.sym.to_string();
            out.push(ast::ModuleItem::Stmt(lower_enum_decl(*e)));
            if emit_exports {
                out.push(ast::ModuleItem::Stmt(make_export_assign(
                    &name,
                    make_ident_expr(&name, span),
                    span,
                )));
            }
        }
        ast::Decl::TsModule(m) => {
            if let Some((name, stmt)) = lower_namespace_decl(*m) {
                out.push(ast::ModuleItem::Stmt(stmt));
                if emit_exports {
                    out.push(ast::ModuleItem::Stmt(make_export_assign(
                        &name,
                        make_ident_expr(&name, span),
                        span,
                    )));
                }
            }
        }
        other => {
            out.push(ast::ModuleItem::Stmt(ast::Stmt::Decl(other)));
        }
    }
}

fn lower_export_default_decl(
    exp: ast::ExportDefaultDecl,
    emit_exports: bool,
    out: &mut Vec<ast::ModuleItem>,
) {
    let span = exp.span;
    match exp.decl {
        ast::DefaultDecl::TsInterfaceDecl(_) => {}
        ast::DefaultDecl::Fn(f) => {
            if f.function.body.is_none() {
                return;
            }
            if let Some(ident) = f.ident {
                let name = ident.sym.to_string();
                out.push(ast::ModuleItem::Stmt(ast::Stmt::Decl(ast::Decl::Fn(
                    ast::FnDecl {
                        ident,
                        declare: false,
                        function: f.function,
                    },
                ))));
                if emit_exports {
                    out.push(ast::ModuleItem::Stmt(make_export_assign(
                        "default",
                        make_ident_expr(&name, span),
                        span,
                    )));
                }
            } else if emit_exports {
                out.push(ast::ModuleItem::Stmt(make_export_assign(
                    "default",
                    ast::Expr::Fn(f),
                    span,
                )));
            }
        }
        ast::DefaultDecl::Class(c) => {
            if let Some(ident) = c.ident {
                let name = ident.sym.to_string();
                out.push(ast::ModuleItem::Stmt(ast::Stmt::Decl(ast::Decl::Class(
                    ast::ClassDecl {
                        ident,
                        declare: false,
                        class: c.class,
                    },
                ))));
                if emit_exports {
                    out.push(ast::ModuleItem::Stmt(make_export_assign(
                        "default",
                        make_ident_expr(&name, span),
                        span,
                    )));
                }
            } else if emit_exports {
                out.push(ast::ModuleItem::Stmt(make_export_assign(
                    "default",
                    ast::Expr::Class(c),
                    span,
                )));
            }
        }
    }
}

fn lower_export_named(
    named: ast::NamedExport,
    emit_exports: bool,
    out: &mut Vec<ast::ModuleItem>,
) {
    if named.type_only {
        return;
    }
    if named.src.is_some() {
        // Re-exports from external files are not supported (keep error downstream).
        out.push(ast::ModuleItem::ModuleDecl(ast::ModuleDecl::ExportNamed(
            named,
        )));
        return;
    }
    for spec in named.specifiers {
        if let ast::ExportSpecifier::Named(n) = spec {
            if n.is_type_only || !emit_exports {
                continue;
            }
            if let ast::ModuleExportName::Ident(orig) = n.orig {
                let exported_name = match n.exported {
                    Some(ast::ModuleExportName::Ident(e)) => e.sym.to_string(),
                    Some(ast::ModuleExportName::Str(s)) => {
                        s.value.to_string_lossy().into_owned()
                    }
                    None => orig.sym.to_string(),
                };
                out.push(ast::ModuleItem::Stmt(make_export_assign(
                    &exported_name,
                    ast::Expr::Ident(orig),
                    n.span,
                )));
            }
        }
    }
}

fn lower_module_item(
    item: ast::ModuleItem,
    emit_exports: bool,
    out: &mut Vec<ast::ModuleItem>,
) {
    match item {
        ast::ModuleItem::ModuleDecl(ast::ModuleDecl::Import(mut import)) => {
            if import.type_only {
                return;
            }
            import.specifiers.retain(|spec| match spec {
                ast::ImportSpecifier::Named(n) => !n.is_type_only,
                _ => true,
            });
            if import.specifiers.is_empty() {
                return;
            }
            out.push(ast::ModuleItem::ModuleDecl(ast::ModuleDecl::Import(import)));
        }
        ast::ModuleItem::ModuleDecl(ast::ModuleDecl::ExportDecl(exp)) => {
            lower_export_decl(exp, emit_exports, out);
        }
        ast::ModuleItem::ModuleDecl(ast::ModuleDecl::ExportDefaultDecl(exp)) => {
            lower_export_default_decl(exp, emit_exports, out);
        }
        ast::ModuleItem::ModuleDecl(ast::ModuleDecl::ExportDefaultExpr(exp)) => {
            if emit_exports {
                out.push(ast::ModuleItem::Stmt(make_export_assign(
                    "default",
                    *exp.expr,
                    exp.span,
                )));
            } else {
                out.push(ast::ModuleItem::Stmt(ast::Stmt::Expr(ast::ExprStmt {
                    span: exp.span,
                    expr: exp.expr,
                })));
            }
        }
        ast::ModuleItem::ModuleDecl(ast::ModuleDecl::ExportNamed(named)) => {
            lower_export_named(named, emit_exports, out);
        }
        ast::ModuleItem::ModuleDecl(ast::ModuleDecl::TsExportAssignment(exp)) => {
            if emit_exports {
                out.push(ast::ModuleItem::Stmt(ast::Stmt::Expr(ast::ExprStmt {
                    span: exp.span,
                    expr: Box::new(ast::Expr::Assign(ast::AssignExpr {
                        span: exp.span,
                        op: ast::AssignOp::Assign,
                        left: ast::AssignTarget::Simple(ast::SimpleAssignTarget::Member(
                            ast::MemberExpr {
                                span: exp.span,
                                obj: Box::new(make_ident_expr("module", exp.span)),
                                prop: ast::MemberProp::Ident(ast::IdentName::new(
                                    "exports".into(),
                                    exp.span,
                                )),
                            },
                        )),
                        right: exp.expr,
                    })),
                })));
            }
        }
        ast::ModuleItem::Stmt(stmt) => {
            if let Some(lowered) = lower_stmt_decl(stmt) {
                out.push(ast::ModuleItem::Stmt(lowered));
            }
        }
        other => out.push(other),
    }
}

fn lower_stmt_decl(stmt: ast::Stmt) -> Option<ast::Stmt> {
    match stmt {
        ast::Stmt::Decl(ast::Decl::TsInterface(_) | ast::Decl::TsTypeAlias(_)) => None,
        ast::Stmt::Decl(ast::Decl::Fn(f)) if f.declare || f.function.body.is_none() => None,
        ast::Stmt::Decl(ast::Decl::Var(v)) if v.declare => None,
        ast::Stmt::Decl(ast::Decl::Class(c)) if c.declare => None,
        ast::Stmt::Decl(ast::Decl::TsEnum(e)) => {
            if e.declare {
                None
            } else {
                Some(lower_enum_decl(*e))
            }
        }
        ast::Stmt::Decl(ast::Decl::TsModule(m)) => {
            if m.declare {
                None
            } else {
                lower_namespace_decl(*m).map(|(_, s)| s)
            }
        }
        other => Some(other),
    }
}

/// A value TypeScript folds at compile time inside an enum body
/// ("constant enum expression", TS handbook / checker `evaluate`).
#[derive(Clone, Debug)]
enum EnumConst {
    Num(f64),
    Str(String),
}

/// What the previous member left behind for an initializer-less successor.
enum EnumPrev {
    Const(EnumConst),
    /// A computed member: its value only exists at runtime, so `tsc` rejects
    /// an initializer-less successor (TS1061) instead of guessing `+ 1`.
    Runtime,
}

/// Lower `enum E { A, B = 1 << 1, C, D = "x", RW = B | C, X = f() }` the way
/// `tsc` emits it, as an immediately-invoked closure:
///
/// ```text
/// const E = (() => {
///     const E = {};          // `E.A` / `E["A"]` inside initializers
///     let A, B, C, RW, X;    // bare member references inside initializers
///     E[E["A"] = 0] = "A"; A = E["A"];
///     E[E["B"] = 2] = "B"; B = E["B"];       // folded: 1 << 1
///     E[E["C"] = 3] = "C"; C = E["C"];       // previous constant + 1
///     E["D"] = "x";                          // strings are never reverse-mapped
///     E[E["RW"] = 3] = "RW"; RW = E["RW"];   // folded through earlier members
///     E["X"] = f(); if (typeof E["X"] !== "string") E[E["X"]] = "X"; X = E["X"];
///     return E;
/// })();
/// ```
///
/// Constant initializers (numeric/string literals, templates, parentheses,
/// unary `+ - ~`, binary `+ - * / % ** << >> >>> & | ^`, and references to
/// earlier constant members by bare name, `E.A` or `E["A"]`) are folded with
/// ECMAScript number semantics and inlined; like `tsc`, a folded `-0` is
/// emitted as `0`. A member without an initializer takes the previous
/// constant + 1; after a string or a computed member it is TypeScript error
/// TS1061 ("Enum member must have initializer"), raised when the enum is
/// evaluated rather than silently becoming `0`, `NaN` or `undefined`.
fn lower_enum_decl(decl: ast::TsEnumDecl) -> ast::Stmt {
    let span = decl.span;
    let enum_name = decl.id.sym.to_string();
    let members: Vec<(String, Span, Option<Box<ast::Expr>>)> = decl
        .members
        .into_iter()
        .map(|member| {
            let key = match member.id {
                ast::TsEnumMemberId::Ident(i) => i.sym.to_string(),
                ast::TsEnumMemberId::Str(s) => s.value.to_string_lossy().into_owned(),
            };
            (key, member.span, member.init)
        })
        .collect();

    let mut bindings: Vec<String> = Vec::new();
    for (key, _, _) in &members {
        if is_bindable_enum_member(key, &enum_name) && !bindings.contains(key) {
            bindings.push(key.clone());
        }
    }

    let mut stmts: Vec<ast::Stmt> = Vec::with_capacity(members.len() * 2 + 3);
    stmts.push(make_const_decl(
        &enum_name,
        ast::Expr::Object(ast::ObjectLit {
            span,
            props: Vec::new(),
        }),
        span,
    ));
    if !bindings.is_empty() {
        stmts.push(make_let_decls(&bindings, span));
    }

    let mut known: std::collections::HashMap<String, EnumConst> = std::collections::HashMap::new();
    let mut prev: Option<EnumPrev> = None;
    for (key, mspan, init) in members {
        let member_ref = || enum_member_expr(&enum_name, &key, mspan);
        // Ok: a constant folded at compile time; Err: a computed initializer.
        let folded: Result<EnumConst, Box<ast::Expr>> = match init {
            Some(init) => eval_enum_const(&init, &known, &enum_name).ok_or(init),
            None => match &prev {
                None => Ok(EnumConst::Num(0.0)),
                Some(EnumPrev::Const(EnumConst::Num(n))) => Ok(EnumConst::Num(n + 1.0)),
                Some(EnumPrev::Const(EnumConst::Str(_)) | EnumPrev::Runtime) => {
                    stmts.push(make_throw_syntax_error(
                        &format!("Enum member must have initializer: {enum_name}.{key}"),
                        mspan,
                    ));
                    break;
                }
            },
        };
        match folded {
            Ok(EnumConst::Num(n)) => {
                // `tsc` prints folded constants as number literals, so -0 is 0.
                let n = if n == 0.0 { 0.0 } else { n };
                // E[E["K"] = n] = "K"
                let forward = make_assign(member_ref(), make_number_expr(n, mspan), mspan);
                stmts.push(enum_reverse_mapping(&enum_name, forward, &key, mspan));
                known.insert(key.clone(), EnumConst::Num(n));
                prev = Some(EnumPrev::Const(EnumConst::Num(n)));
            }
            Ok(EnumConst::Str(text)) => {
                // E["K"] = "text"
                stmts.push(make_expr_stmt(
                    make_assign(member_ref(), make_str_expr(&text, mspan), mspan),
                    mspan,
                ));
                known.insert(key.clone(), EnumConst::Str(text.clone()));
                prev = Some(EnumPrev::Const(EnumConst::Str(text)));
            }
            Err(init) => {
                // E["K"] = init;
                stmts.push(make_expr_stmt(make_assign(member_ref(), *init, mspan), mspan));
                // if (typeof E["K"] !== "string") E[E["K"]] = "K";
                stmts.push(ast::Stmt::If(ast::IfStmt {
                    span: mspan,
                    test: Box::new(ast::Expr::Bin(ast::BinExpr {
                        span: mspan,
                        op: ast::BinaryOp::NotEqEq,
                        left: Box::new(ast::Expr::Unary(ast::UnaryExpr {
                            span: mspan,
                            op: ast::UnaryOp::TypeOf,
                            arg: Box::new(member_ref()),
                        })),
                        right: Box::new(make_str_expr("string", mspan)),
                    })),
                    cons: Box::new(enum_reverse_mapping(&enum_name, member_ref(), &key, mspan)),
                    alt: None,
                }));
                known.remove(&key);
                prev = Some(EnumPrev::Runtime);
            }
        }
        if bindings.contains(&key) {
            // K = E["K"]: later initializers may name this member directly.
            stmts.push(make_expr_stmt(
                make_assign(make_ident_expr(&key, mspan), member_ref(), mspan),
                mspan,
            ));
        }
    }

    stmts.push(ast::Stmt::Return(ast::ReturnStmt {
        span,
        arg: Some(Box::new(make_ident_expr(&enum_name, span))),
    }));
    let iife = make_iife(stmts, span);
    make_const_decl(&enum_name, iife, span)
}

/// A member name an initializer can refer to as a bare identifier. The enum's
/// own name stays bound to the enum object; reserved words (legal as enum
/// member names, never as bindings), names strict code may not rebind, and
/// the global value properties are left to `E.name` / `E["name"]` access.
fn is_bindable_enum_member(key: &str, enum_name: &str) -> bool {
    const NOT_BINDABLE: &[&str] = &[
        "await", "break", "case", "catch", "class", "const", "continue", "debugger",
        "default", "delete", "do", "else", "enum", "export", "extends", "false",
        "finally", "for", "function", "if", "import", "in", "instanceof", "new",
        "null", "return", "super", "switch", "this", "throw", "true", "try", "typeof",
        "var", "void", "while", "with", "yield", "let", "static", "implements",
        "interface", "package", "private", "protected", "public", "eval", "arguments",
        "undefined", "NaN", "Infinity",
    ];
    let mut chars = key.chars();
    let starts = chars
        .next()
        .is_some_and(|c| c == '_' || c == '$' || c.is_alphabetic());
    starts
        && chars.all(|c| c == '_' || c == '$' || c.is_alphanumeric())
        && key != enum_name
        && !NOT_BINDABLE.contains(&key)
}

/// Fold a TypeScript constant enum expression with ECMAScript semantics, or
/// `None` when the initializer must be evaluated at runtime.
fn eval_enum_const(
    expr: &ast::Expr,
    known: &std::collections::HashMap<String, EnumConst>,
    enum_name: &str,
) -> Option<EnumConst> {
    let eval = |e: &ast::Expr| eval_enum_const(e, known, enum_name);
    match expr {
        ast::Expr::Lit(ast::Lit::Num(n)) => Some(EnumConst::Num(n.value)),
        ast::Expr::Lit(ast::Lit::Str(s)) => s.value.as_str().map(|t| EnumConst::Str(t.to_owned())),
        ast::Expr::Tpl(tpl) => {
            let mut out = String::new();
            for (i, quasi) in tpl.quasis.iter().enumerate() {
                out.push_str(quasi.cooked.as_ref()?.as_str()?);
                if let Some(part) = tpl.exprs.get(i) {
                    match eval(&**part)? {
                        EnumConst::Num(n) => out.push_str(&crate::js_value::number_to_string(n)),
                        EnumConst::Str(text) => out.push_str(&text),
                    }
                }
            }
            Some(EnumConst::Str(out))
        }
        ast::Expr::Paren(p) => eval(&*p.expr),
        ast::Expr::TsAs(n) => eval(&*n.expr),
        ast::Expr::TsSatisfies(n) => eval(&*n.expr),
        ast::Expr::TsNonNull(n) => eval(&*n.expr),
        ast::Expr::TsTypeAssertion(n) => eval(&*n.expr),
        ast::Expr::TsConstAssertion(n) => eval(&*n.expr),
        ast::Expr::Ident(i) => known.get(&i.sym.to_string()).cloned(),
        ast::Expr::Member(m) => {
            let ast::Expr::Ident(obj) = &*m.obj else {
                return None;
            };
            if obj.sym != *enum_name {
                return None;
            }
            let name = match &m.prop {
                ast::MemberProp::Ident(name) => name.sym.to_string(),
                ast::MemberProp::Computed(c) => match eval(&*c.expr)? {
                    EnumConst::Str(text) => text,
                    EnumConst::Num(_) => return None,
                },
                _ => return None,
            };
            known.get(&name).cloned()
        }
        ast::Expr::Unary(u) => {
            let EnumConst::Num(n) = eval(&*u.arg)? else {
                return None;
            };
            match u.op {
                ast::UnaryOp::Plus => Some(EnumConst::Num(n)),
                ast::UnaryOp::Minus => Some(EnumConst::Num(-n)),
                ast::UnaryOp::Tilde => Some(EnumConst::Num(!crate::vm_eval::to_int32(n) as f64)),
                _ => None,
            }
        }
        ast::Expr::Bin(b) => {
            let left = eval(&*b.left)?;
            let right = eval(&*b.right)?;
            let (a, c) = match (left, right) {
                (EnumConst::Num(a), EnumConst::Num(c)) => (a, c),
                (left, right) if b.op == ast::BinaryOp::Add => {
                    let text = |v: EnumConst| match v {
                        EnumConst::Num(n) => crate::js_value::number_to_string(n),
                        EnumConst::Str(text) => text,
                    };
                    return Some(EnumConst::Str(text(left) + &text(right)));
                }
                _ => return None,
            };
            let shift = crate::vm_eval::to_uint32(c) & 31;
            let i32_of = crate::vm_eval::to_int32;
            Some(EnumConst::Num(match b.op {
                ast::BinaryOp::Add => a + c,
                ast::BinaryOp::Sub => a - c,
                ast::BinaryOp::Mul => a * c,
                ast::BinaryOp::Div => a / c,
                ast::BinaryOp::Mod => a % c,
                ast::BinaryOp::Exp => crate::js_methods::js_pow(a, c),
                ast::BinaryOp::BitAnd => (i32_of(a) & i32_of(c)) as f64,
                ast::BinaryOp::BitOr => (i32_of(a) | i32_of(c)) as f64,
                ast::BinaryOp::BitXor => (i32_of(a) ^ i32_of(c)) as f64,
                ast::BinaryOp::LShift => i32_of(a).wrapping_shl(shift) as f64,
                ast::BinaryOp::RShift => (i32_of(a) >> shift) as f64,
                ast::BinaryOp::ZeroFillRShift => (crate::vm_eval::to_uint32(a) >> shift) as f64,
                _ => return None,
            }))
        }
        _ => None,
    }
}

/// `E[value] = "key"`: the reverse (value to name) mapping of a member.
fn enum_reverse_mapping(enum_name: &str, value: ast::Expr, key: &str, span: Span) -> ast::Stmt {
    let reverse = ast::Expr::Member(ast::MemberExpr {
        span,
        obj: Box::new(make_ident_expr(enum_name, span)),
        prop: ast::MemberProp::Computed(ast::ComputedPropName {
            span,
            expr: Box::new(value),
        }),
    });
    make_expr_stmt(make_assign(reverse, make_str_expr(key, span), span), span)
}

/// `E["key"]`
fn enum_member_expr(enum_name: &str, key: &str, span: Span) -> ast::Expr {
    ast::Expr::Member(ast::MemberExpr {
        span,
        obj: Box::new(make_ident_expr(enum_name, span)),
        prop: ast::MemberProp::Computed(ast::ComputedPropName {
            span,
            expr: Box::new(make_str_expr(key, span)),
        }),
    })
}

fn make_assign(target: ast::Expr, value: ast::Expr, span: Span) -> ast::Expr {
    let left = match target {
        ast::Expr::Member(m) => ast::SimpleAssignTarget::Member(m),
        ast::Expr::Ident(i) => ast::SimpleAssignTarget::Ident(ast::BindingIdent {
            id: i,
            type_ann: None,
        }),
        _ => unreachable!("enum lowering only assigns members and identifiers"),
    };
    ast::Expr::Assign(ast::AssignExpr {
        span,
        op: ast::AssignOp::Assign,
        left: ast::AssignTarget::Simple(left),
        right: Box::new(value),
    })
}

fn make_expr_stmt(expr: ast::Expr, span: Span) -> ast::Stmt {
    ast::Stmt::Expr(ast::ExprStmt {
        span,
        expr: Box::new(expr),
    })
}

fn make_let_decls(names: &[String], span: Span) -> ast::Stmt {
    ast::Stmt::Decl(ast::Decl::Var(Box::new(ast::VarDecl {
        span,
        ctxt: Default::default(),
        kind: ast::VarDeclKind::Let,
        declare: false,
        decls: names
            .iter()
            .map(|name| ast::VarDeclarator {
                span,
                name: ast::Pat::Ident(ast::BindingIdent {
                    id: ast::Ident::new_no_ctxt(name.as_str().into(), span),
                    type_ann: None,
                }),
                init: None,
                definite: false,
            })
            .collect(),
    })))
}

/// `throw new SyntaxError(message)`
fn make_throw_syntax_error(message: &str, span: Span) -> ast::Stmt {
    ast::Stmt::Throw(ast::ThrowStmt {
        span,
        arg: Box::new(ast::Expr::New(ast::NewExpr {
            span,
            ctxt: Default::default(),
            callee: Box::new(make_ident_expr("SyntaxError", span)),
            args: Some(vec![ast::ExprOrSpread {
                spread: None,
                expr: Box::new(make_str_expr(message, span)),
            }]),
            type_args: None,
        })),
    })
}

/// Lower simple `namespace Foo { export const x = 1; export function f() {} }`
/// into `const Foo = (() => { const exports = {}; ... return exports; })();`.
fn lower_namespace_decl(decl: ast::TsModuleDecl) -> Option<(String, ast::Stmt)> {
    if decl.declare || decl.global {
        return None;
    }
    let ast::TsModuleName::Ident(id) = decl.id else {
        return None;
    };
    let body = decl.body?;
    let span = decl.span;
    let name = id.sym.to_string();
    let mut stmts = vec![make_const_decl(
        "exports",
        ast::Expr::Object(ast::ObjectLit {
            span,
            props: Vec::new(),
        }),
        span,
    )];
    match body {
        ast::TsNamespaceBody::TsModuleBlock(block) => {
            let mut lowered = Vec::new();
            for item in block.body {
                lower_module_item(item, true, &mut lowered);
            }
            for item in lowered {
                if let ast::ModuleItem::Stmt(s) = item {
                    stmts.push(s);
                }
            }
        }
        ast::TsNamespaceBody::TsNamespaceDecl(nested) => {
            let inner = ast::TsModuleDecl {
                span: nested.span,
                declare: nested.declare,
                global: nested.global,
                namespace: true,
                id: ast::TsModuleName::Ident(nested.id),
                body: Some(*nested.body),
            };
            if let Some((inner_name, inner_stmt)) = lower_namespace_decl(inner) {
                stmts.push(inner_stmt);
                stmts.push(make_export_assign(
                    &inner_name,
                    make_ident_expr(&inner_name, nested.span),
                    nested.span,
                ));
            }
        }
    }
    stmts.push(ast::Stmt::Return(ast::ReturnStmt {
        span,
        arg: Some(Box::new(make_ident_expr("exports", span))),
    }));
    let iife = make_iife(stmts, span);
    Some((name.clone(), make_const_decl(&name, iife, span)))
}

struct TsStripper;

fn lower_constructor_member(
    mut c: ast::Constructor,
    is_derived: bool,
    stripper: &mut TsStripper,
) -> Option<ast::ClassMember> {
    c.body.as_ref()?;
    c.accessibility = None;
    c.is_optional = false;
    let mut param_props: Vec<(String, Span)> = Vec::new();
    let old_params = std::mem::take(&mut c.params);
    let mut new_params = Vec::with_capacity(old_params.len());
    for param in old_params {
        match param {
            ast::ParamOrTsParamProp::Param(p) => {
                new_params.push(ast::ParamOrTsParamProp::Param(p));
            }
            ast::ParamOrTsParamProp::TsParamProp(prop) => {
                let pspan = prop.span;
                let pat = match prop.param {
                    ast::TsParamPropParam::Ident(binding) => {
                        param_props.push((binding.id.sym.to_string(), pspan));
                        ast::Pat::Ident(binding)
                    }
                    ast::TsParamPropParam::Assign(assign) => {
                        if let ast::Pat::Ident(ref b) = *assign.left {
                            param_props.push((b.id.sym.to_string(), pspan));
                        }
                        ast::Pat::Assign(assign)
                    }
                };
                new_params.push(ast::ParamOrTsParamProp::Param(ast::Param {
                    span: pspan,
                    decorators: Vec::new(),
                    pat,
                }));
            }
        }
    }
    c.params = new_params;
    if !param_props.is_empty() {
        if let Some(body) = c.body.as_mut() {
            let assigns: Vec<ast::Stmt> = param_props
                .into_iter()
                .map(|(name, pspan)| make_this_prop_assign(&name, pspan))
                .collect();
            let insert_at = if is_derived {
                find_super_call_stmt_index(&body.stmts)
                    .map(|i| i + 1)
                    .unwrap_or(0)
            } else {
                0
            };
            body.stmts.splice(insert_at..insert_at, assigns);
        }
    }
    c.visit_mut_with(stripper);
    Some(ast::ClassMember::Constructor(c))
}

impl VisitMut for TsStripper {
    fn visit_mut_stmts(&mut self, stmts: &mut Vec<ast::Stmt>) {
        let old = std::mem::take(stmts);
        for s in old {
            if let Some(mut kept) = lower_stmt_decl(s) {
                kept.visit_mut_with(self);
                stmts.push(kept);
            }
        }
    }

    fn visit_mut_class(&mut self, class: &mut ast::Class) {
        class.type_params = None;
        class.super_type_params = None;
        class.implements.clear();
        class.is_abstract = false;

        let is_derived = class.super_class.is_some();
        let old_members = std::mem::take(&mut class.body);
        let mut new_members = Vec::with_capacity(old_members.len());
        for member in old_members {
            match member {
                ast::ClassMember::TsIndexSignature(_) => continue,
                ast::ClassMember::Method(mut m) => {
                    if m.is_abstract || m.function.body.is_none() {
                        continue;
                    }
                    m.accessibility = None;
                    m.is_abstract = false;
                    m.is_optional = false;
                    m.is_override = false;
                    m.visit_mut_with(self);
                    new_members.push(ast::ClassMember::Method(m));
                }
                ast::ClassMember::PrivateMethod(mut m) => {
                    if m.is_abstract || m.function.body.is_none() {
                        continue;
                    }
                    m.accessibility = None;
                    m.is_abstract = false;
                    m.is_optional = false;
                    m.is_override = false;
                    m.visit_mut_with(self);
                    new_members.push(ast::ClassMember::PrivateMethod(m));
                }
                ast::ClassMember::ClassProp(mut p) => {
                    if p.declare || p.is_abstract {
                        continue;
                    }
                    p.type_ann = None;
                    p.accessibility = None;
                    p.is_abstract = false;
                    p.is_optional = false;
                    p.is_override = false;
                    p.readonly = false;
                    p.definite = false;
                    p.visit_mut_with(self);
                    new_members.push(ast::ClassMember::ClassProp(p));
                }
                ast::ClassMember::PrivateProp(mut p) => {
                    p.type_ann = None;
                    p.accessibility = None;
                    p.is_optional = false;
                    p.is_override = false;
                    p.readonly = false;
                    p.definite = false;
                    p.visit_mut_with(self);
                    new_members.push(ast::ClassMember::PrivateProp(p));
                }
                ast::ClassMember::Constructor(c) => {
                    if let Some(lowered) = lower_constructor_member(c, is_derived, self) {
                        new_members.push(lowered);
                    }
                }
                mut other => {
                    other.visit_mut_with(self);
                    new_members.push(other);
                }
            }
        }
        class.body = new_members;
        if let Some(super_class) = class.super_class.as_mut() {
            super_class.visit_mut_with(self);
        }
    }

    fn visit_mut_function(&mut self, f: &mut ast::Function) {
        f.type_params = None;
        f.return_type = None;
        // Drop TypeScript's fake `this: SomeType` first parameter.
        if let Some(first) = f.params.first() {
            if let ast::Pat::Ident(id) = &first.pat {
                if id.id.sym.as_ref() == "this" {
                    f.params.remove(0);
                }
            }
        }
        f.visit_mut_children_with(self);
    }

    fn visit_mut_arrow_expr(&mut self, arrow: &mut ast::ArrowExpr) {
        arrow.type_params = None;
        arrow.return_type = None;
        arrow.visit_mut_children_with(self);
    }

    fn visit_mut_pat(&mut self, pat: &mut ast::Pat) {
        match pat {
            ast::Pat::Ident(id) => {
                id.type_ann = None;
                id.id.optional = false;
            }
            ast::Pat::Array(a) => {
                a.type_ann = None;
                a.optional = false;
            }
            ast::Pat::Object(o) => {
                o.type_ann = None;
                o.optional = false;
            }
            ast::Pat::Rest(r) => {
                r.type_ann = None;
            }
            _ => {}
        }
        pat.visit_mut_children_with(self);
    }

    fn visit_mut_call_expr(&mut self, call: &mut ast::CallExpr) {
        call.type_args = None;
        call.visit_mut_children_with(self);
    }

    fn visit_mut_new_expr(&mut self, new_expr: &mut ast::NewExpr) {
        new_expr.type_args = None;
        new_expr.visit_mut_children_with(self);
    }

    fn visit_mut_tagged_tpl(&mut self, tpl: &mut ast::TaggedTpl) {
        tpl.type_params = None;
        tpl.visit_mut_children_with(self);
    }

    fn visit_mut_stmt(&mut self, stmt: &mut ast::Stmt) {
        crate::compiler::with_compiler_stack(|| stmt.visit_mut_children_with(self));
    }

    fn visit_mut_expr(&mut self, expr: &mut ast::Expr) {
        crate::compiler::with_compiler_stack(|| expr.visit_mut_children_with(self));
        loop {
            let unwrapped = match std::mem::replace(
                expr,
                ast::Expr::Invalid(ast::Invalid { span: DUMMY_SP }),
            ) {
                ast::Expr::TsAs(n) => Ok(*n.expr),
                ast::Expr::TsSatisfies(n) => Ok(*n.expr),
                ast::Expr::TsNonNull(n) => Ok(*n.expr),
                ast::Expr::TsTypeAssertion(n) => Ok(*n.expr),
                ast::Expr::TsConstAssertion(n) => Ok(*n.expr),
                ast::Expr::TsInstantiation(n) => Ok(*n.expr),
                other => Err(other),
            };
            match unwrapped {
                Ok(inner) => *expr = inner,
                Err(original) => {
                    *expr = original;
                    break;
                }
            }
        }
    }

    fn visit_mut_simple_assign_target(&mut self, target: &mut ast::SimpleAssignTarget) {
        target.visit_mut_children_with(self);
        loop {
            let unwrapped_expr = match target {
                ast::SimpleAssignTarget::Paren(p) => Some(*p.expr.clone()),
                ast::SimpleAssignTarget::TsAs(n) => Some(*n.expr.clone()),
                ast::SimpleAssignTarget::TsSatisfies(n) => Some(*n.expr.clone()),
                ast::SimpleAssignTarget::TsNonNull(n) => Some(*n.expr.clone()),
                ast::SimpleAssignTarget::TsTypeAssertion(n) => Some(*n.expr.clone()),
                ast::SimpleAssignTarget::TsInstantiation(n) => Some(*n.expr.clone()),
                _ => None,
            };
            let Some(mut inner) = unwrapped_expr else {
                break;
            };
            self.visit_mut_expr(&mut inner);
            if let Some(simple) = expr_to_simple_assign_target(inner) {
                *target = simple;
            } else {
                break;
            }
        }
    }
}

fn expr_to_simple_assign_target(expr: ast::Expr) -> Option<ast::SimpleAssignTarget> {
    match expr {
        ast::Expr::Ident(i) => Some(ast::SimpleAssignTarget::Ident(ast::BindingIdent {
            id: i,
            type_ann: None,
        })),
        ast::Expr::Member(m) => Some(ast::SimpleAssignTarget::Member(m)),
        ast::Expr::SuperProp(s) => Some(ast::SimpleAssignTarget::SuperProp(s)),
        ast::Expr::Paren(p) => expr_to_simple_assign_target(*p.expr),
        ast::Expr::OptChain(o) => Some(ast::SimpleAssignTarget::OptChain(o)),
        _ => None,
    }
}

fn find_super_call_stmt_index(stmts: &[ast::Stmt]) -> Option<usize> {
    struct HasSuper(bool);
    impl Visit for HasSuper {
        fn visit_call_expr(&mut self, n: &ast::CallExpr) {
            if matches!(n.callee, ast::Callee::Super(_)) {
                self.0 = true;
            }
            n.visit_children_with(self);
        }
        fn visit_function(&mut self, _: &ast::Function) {}
        fn visit_arrow_expr(&mut self, _: &ast::ArrowExpr) {}
        fn visit_class(&mut self, _: &ast::Class) {}
    }
    stmts.iter().position(|s| {
        let mut v = HasSuper(false);
        s.visit_with(&mut v);
        v.0
    })
}

fn collect_pat_ident_names(pat: &ast::Pat, out: &mut std::collections::BTreeSet<String>) {
    match pat {
        ast::Pat::Ident(i) => {
            out.insert(i.id.sym.to_string());
        }
        ast::Pat::Array(a) => {
            for e in a.elems.iter().flatten() {
                collect_pat_ident_names(e, out);
            }
        }
        ast::Pat::Object(o) => {
            for p in &o.props {
                match p {
                    ast::ObjectPatProp::KeyValue(kv) => collect_pat_ident_names(&kv.value, out),
                    ast::ObjectPatProp::Assign(a) => {
                        out.insert(a.key.id.sym.to_string());
                    }
                    ast::ObjectPatProp::Rest(r) => collect_pat_ident_names(&r.arg, out),
                }
            }
        }
        ast::Pat::Assign(a) => collect_pat_ident_names(&a.left, out),
        ast::Pat::Rest(r) => collect_pat_ident_names(&r.arg, out),
        _ => {}
    }
}

fn make_ident_expr(name: &str, span: Span) -> ast::Expr {
    ast::Expr::Ident(ast::Ident::new_no_ctxt(name.into(), span))
}

fn make_str_expr(value: &str, span: Span) -> ast::Expr {
    ast::Expr::Lit(ast::Lit::Str(ast::Str {
        span,
        value: value.into(),
        raw: None,
    }))
}

fn make_number_expr(value: f64, span: Span) -> ast::Expr {
    let lit = |value: f64| {
        ast::Expr::Lit(ast::Lit::Num(ast::Number {
            span,
            value,
            raw: None,
        }))
    };
    if !value.is_finite() {
        // Literals must stay finite: spell NaN / ±Infinity as 0/0 and ±1/0.
        let numerator = if value.is_nan() {
            0.0
        } else {
            value.signum()
        };
        return ast::Expr::Bin(ast::BinExpr {
            span,
            op: ast::BinaryOp::Div,
            left: Box::new(make_number_expr(numerator, span)),
            right: Box::new(lit(0.0)),
        });
    }
    if value.is_sign_negative() {
        // Also keeps -0 distinct from 0.
        ast::Expr::Unary(ast::UnaryExpr {
            span,
            op: ast::UnaryOp::Minus,
            arg: Box::new(lit(-value)),
        })
    } else {
        lit(value)
    }
}

fn make_const_decl(name: &str, init: ast::Expr, span: Span) -> ast::Stmt {
    ast::Stmt::Decl(ast::Decl::Var(Box::new(ast::VarDecl {
        span,
        ctxt: Default::default(),
        kind: ast::VarDeclKind::Const,
        declare: false,
        decls: vec![ast::VarDeclarator {
            span,
            name: ast::Pat::Ident(ast::BindingIdent {
                id: ast::Ident::new_no_ctxt(name.into(), span),
                type_ann: None,
            }),
            init: Some(Box::new(init)),
            definite: false,
        }],
    })))
}

fn make_export_assign(prop: &str, value: ast::Expr, span: Span) -> ast::Stmt {
    ast::Stmt::Expr(ast::ExprStmt {
        span,
        expr: Box::new(ast::Expr::Assign(ast::AssignExpr {
            span,
            op: ast::AssignOp::Assign,
            left: ast::AssignTarget::Simple(ast::SimpleAssignTarget::Member(ast::MemberExpr {
                span,
                obj: Box::new(make_ident_expr("exports", span)),
                prop: ast::MemberProp::Computed(ast::ComputedPropName {
                    span,
                    expr: Box::new(make_str_expr(prop, span)),
                }),
            })),
            right: Box::new(value),
        })),
    })
}

fn make_this_prop_assign(name: &str, span: Span) -> ast::Stmt {
    ast::Stmt::Expr(ast::ExprStmt {
        span,
        expr: Box::new(ast::Expr::Assign(ast::AssignExpr {
            span,
            op: ast::AssignOp::Assign,
            left: ast::AssignTarget::Simple(ast::SimpleAssignTarget::Member(ast::MemberExpr {
                span,
                obj: Box::new(ast::Expr::This(ast::ThisExpr { span })),
                prop: ast::MemberProp::Ident(ast::IdentName::new(name.into(), span)),
            })),
            right: Box::new(make_ident_expr(name, span)),
        })),
    })
}

fn make_iife(stmts: Vec<ast::Stmt>, span: Span) -> ast::Expr {
    let arrow = ast::Expr::Arrow(ast::ArrowExpr {
        span,
        ctxt: Default::default(),
        params: Vec::new(),
        body: Box::new(ast::ArrowFunctionBody::FunctionBody(ast::FunctionBody {
            span,
            stmts,
        })),
        is_async: false,
        is_generator: false,
        type_params: None,
        return_type: None,
    });
    ast::Expr::Call(ast::CallExpr {
        span,
        ctxt: Default::default(),
        callee: ast::Callee::Expr(Box::new(ast::Expr::Paren(ast::ParenExpr {
            span,
            expr: Box::new(arrow),
        }))),
        args: Vec::new(),
        type_args: None,
    })
}
