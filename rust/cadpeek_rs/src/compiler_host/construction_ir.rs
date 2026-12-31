//! P2: Structured CAD IR construction dependency graph (`petgraph`) & transactional
//! incremental recomputation engine.
//!
//! Models parametric CAD drawings as an explicit DAG of parameters, geometric
//! primitives, constraint-solved sketches, polar/linear patterns, and post-geometry
//! assertions. Mutations (`patch_params`, `patch_node`, `add_node`, `remove_node`)
//! propagate dirtiness strictly via `petgraph::visit::Bfs`, recompute only affected
//! nodes in `petgraph::algo::toposort` order, preserve unaffected nodes' cached
//! entities verbatim, enforce `protected` node guards, and atomically roll back on
//! any cycle, protection violation, solver failure, or assertion failure.

use petgraph::algo::toposort;
use petgraph::graph::{DiGraph, NodeIndex};
use petgraph::visit::Bfs;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

const PARAM_PREFIX: &str = "param:";
const MAX_EXPR_DEPTH: usize = 64;
const MAX_PATTERN_INSTANCES: usize = 10_000;
const MAX_FLATTEN_ENTITIES: usize = crate::drawing::MAX_DRAWING_ENTITIES;
const GEOM_EPS: f64 = 1e-9;

fn default_units() -> String {
    "mm".to_owned()
}

pub(super) fn normalize_ir_units(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "mm" | "millimeter" | "millimeters" => "mm".to_owned(),
        "cm" | "centimeter" | "centimeters" => "cm".to_owned(),
        "m" | "meter" | "meters" => "m".to_owned(),
        "in" | "inch" | "inches" => "in".to_owned(),
        "ft" | "foot" | "feet" => "ft".to_owned(),
        _ => "mm".to_owned(),
    }
}

/// Built dependency DAG (`upstream -> downstream`) plus node-ID index lookup.
pub type DependencyGraph = (DiGraph<String, &'static str>, HashMap<String, NodeIndex>);

/// Top-level structured parametric construction IR document.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConstructionIr {
    #[serde(default)]
    pub revision: u64,
    #[serde(default = "default_units")]
    pub units: String,
    #[serde(default)]
    pub params: BTreeMap<String, f64>,
    #[serde(default)]
    pub nodes: BTreeMap<String, IrNodeSpec>,
    #[serde(default)]
    pub cached_entities: BTreeMap<String, Vec<Value>>,
    #[serde(default)]
    pub cached_sketches: BTreeMap<String, Value>,
    #[serde(default)]
    pub last_patch: Option<PatchReport>,
    /// Parameters changed by [`Self::set_params`] that `cached_entities` does not show yet.
    #[serde(skip)]
    stale_params: BTreeSet<String>,
}

impl Default for ConstructionIr {
    fn default() -> Self {
        Self::new("mm")
    }
}

/// Specification of a single construction feature or assertion node in the IR DAG.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IrNodeSpec {
    pub id: String,
    pub kind: IrNodeKind,
    #[serde(default)]
    pub layer: Option<String>,
    #[serde(default)]
    pub depends_on: Vec<String>,
    #[serde(default)]
    pub protected: bool,
    #[serde(default)]
    pub spec: Value,
}

/// Discriminant for IR node evaluation semantics.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IrNodeKind {
    #[serde(alias = "Primitive")]
    Primitive,
    #[serde(alias = "Sketch")]
    Sketch,
    #[serde(alias = "PolarPattern", alias = "polarPattern")]
    PolarPattern,
    #[serde(alias = "LinearPattern", alias = "linearPattern")]
    LinearPattern,
    #[serde(alias = "Assert")]
    Assert,
}

/// Summary of an evaluation or incremental patch transaction.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PatchReport {
    pub revision: u64,
    pub changed_roots: Vec<String>,
    pub dirty_nodes: Vec<String>,
    pub preserved_nodes: Vec<String>,
    pub total_entities: usize,
    pub rolled_back: bool,
    pub error: Option<String>,
}

// ============================================================================
// Parametric Expression Evaluator & Reference Scanner
// ============================================================================

#[derive(Debug, Clone, PartialEq)]
enum Token {
    Num(f64),
    Ident(String),
    Param(String),
    Plus,
    Minus,
    Star,
    Slash,
    LParen,
    RParen,
    Comma,
}

fn tokenize_expr(input: &str) -> Result<Vec<Token>, String> {
    let bytes = input.as_bytes();
    let mut tokens = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        match b {
            b'+' => {
                tokens.push(Token::Plus);
                i += 1;
            }
            b'-' => {
                tokens.push(Token::Minus);
                i += 1;
            }
            b'*' => {
                tokens.push(Token::Star);
                i += 1;
            }
            b'/' => {
                tokens.push(Token::Slash);
                i += 1;
            }
            b'(' => {
                tokens.push(Token::LParen);
                i += 1;
            }
            b')' => {
                tokens.push(Token::RParen);
                i += 1;
            }
            b',' => {
                tokens.push(Token::Comma);
                i += 1;
            }
            b'$' => {
                let start = i + 1;
                let end = scan_ident_end(bytes, start);
                if end == start {
                    return Err(format!(
                        "COACH_IR_EXPR_SYNTAX: expected parameter name after '$' in '{input}'"
                    ));
                }
                tokens.push(Token::Param(input[start..end].to_owned()));
                i = end;
            }
            b'0'..=b'9' | b'.' => {
                let (val, next) = scan_number(input, i)?;
                tokens.push(Token::Num(val));
                i = next;
            }
            b'a'..=b'z' | b'A'..=b'Z' | b'_' => {
                let end = scan_ident_end(bytes, i);
                tokens.push(Token::Ident(input[i..end].to_owned()));
                i = end;
            }
            _ => {
                return Err(format!(
                    "COACH_IR_EXPR_SYNTAX: unexpected character '{}' in '{input}'",
                    input[i..].chars().next().unwrap_or('?')
                ));
            }
        }
    }
    Ok(tokens)
}

fn scan_ident_end(bytes: &[u8], start: usize) -> usize {
    if start >= bytes.len() {
        return start;
    }
    let first = bytes[start];
    if !(first.is_ascii_alphabetic() || first == b'_') {
        return start;
    }
    let mut i = start + 1;
    while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
        i += 1;
    }
    i
}

fn scan_number(input: &str, start: usize) -> Result<(f64, usize), String> {
    let bytes = input.as_bytes();
    let mut i = start;
    let mut saw_dot = false;
    while i < bytes.len() {
        if bytes[i].is_ascii_digit() {
            i += 1;
        } else if bytes[i] == b'.' && !saw_dot {
            saw_dot = true;
            i += 1;
        } else {
            break;
        }
    }
    if i < bytes.len() && matches!(bytes[i], b'e' | b'E') {
        let exp_start = i;
        i += 1;
        if i < bytes.len() && matches!(bytes[i], b'+' | b'-') {
            i += 1;
        }
        let digits_start = i;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
        if i == digits_start {
            i = exp_start;
        }
    }
    let slice = &input[start..i];
    let val = slice
        .parse::<f64>()
        .map_err(|_| format!("COACH_IR_EXPR_SYNTAX: invalid number '{slice}'"))?;
    if !val.is_finite() {
        return Err(format!("COACH_IR_EXPR_NON_FINITE: non-finite literal '{slice}'"));
    }
    Ok((val, i))
}

struct ExprParser<'a> {
    tokens: &'a [Token],
    pos: usize,
    params: &'a BTreeMap<String, f64>,
    depth: usize,
}

impl<'a> ExprParser<'a> {
    fn new(tokens: &'a [Token], params: &'a BTreeMap<String, f64>) -> Self {
        Self {
            tokens,
            pos: 0,
            params,
            depth: 0,
        }
    }

    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.pos)
    }

    fn bump(&mut self) -> Option<&Token> {
        let tok = self.tokens.get(self.pos);
        if tok.is_some() {
            self.pos += 1;
        }
        tok
    }

    fn parse_expr(&mut self) -> Result<f64, String> {
        let mut acc = self.parse_term()?;
        while let Some(tok) = self.peek() {
            match tok {
                Token::Plus => {
                    self.bump();
                    acc += self.parse_term()?;
                }
                Token::Minus => {
                    self.bump();
                    acc -= self.parse_term()?;
                }
                _ => break,
            }
            check_finite(acc, "expression")?;
        }
        Ok(acc)
    }

    fn parse_term(&mut self) -> Result<f64, String> {
        let mut acc = self.parse_unary()?;
        while let Some(tok) = self.peek() {
            match tok {
                Token::Star => {
                    self.bump();
                    acc *= self.parse_unary()?;
                }
                Token::Slash => {
                    self.bump();
                    let rhs = self.parse_unary()?;
                    if rhs == 0.0 {
                        return Err("COACH_IR_EXPR_DIV_ZERO: division by zero".to_owned());
                    }
                    acc /= rhs;
                }
                _ => break,
            }
            check_finite(acc, "expression")?;
        }
        Ok(acc)
    }

    fn parse_unary(&mut self) -> Result<f64, String> {
        self.depth += 1;
        if self.depth > MAX_EXPR_DEPTH {
            return Err("COACH_IR_EXPR_DEPTH: expression nesting limit exceeded".to_owned());
        }
        let res = match self.peek() {
            Some(Token::Plus) => {
                self.bump();
                self.parse_unary()
            }
            Some(Token::Minus) => {
                self.bump();
                self.parse_unary().map(|v| -v)
            }
            _ => self.parse_primary(),
        };
        self.depth -= 1;
        res
    }

    fn parse_primary(&mut self) -> Result<f64, String> {
        let Some(tok) = self.bump().cloned() else {
            return Err("COACH_IR_EXPR_SYNTAX: unexpected end of expression".to_owned());
        };
        match tok {
            Token::Num(v) => Ok(v),
            Token::Param(name) => lookup_param(&name, self.params),
            Token::LParen => {
                let v = self.parse_expr()?;
                match self.bump() {
                    Some(Token::RParen) => Ok(v),
                    _ => Err("COACH_IR_EXPR_SYNTAX: expected closing ')'".to_owned()),
                }
            }
            Token::Ident(name) => {
                if matches!(self.peek(), Some(Token::LParen)) {
                    self.parse_call(&name)
                } else if let Some(&v) = self.params.get(&name) {
                    check_finite(v, &name)
                } else {
                    eval_builtin_const(&name)
                }
            }
            other => Err(format!(
                "COACH_IR_EXPR_SYNTAX: unexpected token '{other:?}'"
            )),
        }
    }

    fn parse_call(&mut self, name: &str) -> Result<f64, String> {
        self.bump(); // consume '('
        let mut args = Vec::new();
        if !matches!(self.peek(), Some(Token::RParen)) {
            loop {
                args.push(self.parse_expr()?);
                match self.peek() {
                    Some(Token::Comma) => {
                        self.bump();
                    }
                    Some(Token::RParen) => break,
                    _ => {
                        return Err(format!(
                            "COACH_IR_EXPR_SYNTAX: expected ',' or ')' in call to '{name}'"
                        ));
                    }
                }
            }
        }
        self.bump(); // consume ')'
        eval_builtin_fn(name, &args)
    }
}

fn check_finite(v: f64, label: &str) -> Result<f64, String> {
    if v.is_finite() {
        Ok(v)
    } else {
        Err(format!(
            "COACH_IR_EXPR_NON_FINITE: '{label}' evaluated to non-finite value"
        ))
    }
}

fn lookup_param(name: &str, params: &BTreeMap<String, f64>) -> Result<f64, String> {
    let v = params
        .get(name)
        .copied()
        .ok_or_else(|| format!("COACH_IR_UNKNOWN_PARAM: parameter '{name}' is not defined"))?;
    check_finite(v, name)
}

fn eval_builtin_const(name: &str) -> Result<f64, String> {
    match name {
        "PI" | "pi" => Ok(std::f64::consts::PI),
        "TAU" | "tau" => Ok(std::f64::consts::TAU),
        "E" => Ok(std::f64::consts::E),
        _ => Err(format!(
            "COACH_IR_UNKNOWN_PARAM: unknown parameter or constant '{name}'"
        )),
    }
}

fn eval_builtin_fn(name: &str, args: &[f64]) -> Result<f64, String> {
    let res = match name.to_ascii_lowercase().as_str() {
        "sin" => require_arity(name, args, 1)?.sin(),
        "cos" => require_arity(name, args, 1)?.cos(),
        "tan" => require_arity(name, args, 1)?.tan(),
        "abs" => require_arity(name, args, 1)?.abs(),
        "floor" => require_arity(name, args, 1)?.floor(),
        "ceil" => require_arity(name, args, 1)?.ceil(),
        "round" => require_arity(name, args, 1)?.round(),
        "rad" => require_arity(name, args, 1)?.to_radians(),
        "deg" => require_arity(name, args, 1)?.to_degrees(),
        "sqrt" => {
            let x = require_arity(name, args, 1)?;
            if x < 0.0 {
                return Err(format!("COACH_IR_EXPR_DOMAIN: sqrt({x}) is negative"));
            }
            x.sqrt()
        }
        "min" => {
            if args.is_empty() {
                return Err("COACH_IR_EXPR_ARITY: min() requires at least 1 argument".to_owned());
            }
            args.iter().copied().fold(f64::INFINITY, f64::min)
        }
        "max" => {
            if args.is_empty() {
                return Err("COACH_IR_EXPR_ARITY: max() requires at least 1 argument".to_owned());
            }
            args.iter().copied().fold(f64::NEG_INFINITY, f64::max)
        }
        "hypot" => {
            if args.len() != 2 {
                return Err("COACH_IR_EXPR_ARITY: hypot() requires 2 arguments".to_owned());
            }
            args[0].hypot(args[1])
        }
        "atan2" => {
            if args.len() != 2 {
                return Err("COACH_IR_EXPR_ARITY: atan2() requires 2 arguments".to_owned());
            }
            args[0].atan2(args[1])
        }
        "pow" => {
            if args.len() != 2 {
                return Err("COACH_IR_EXPR_ARITY: pow() requires 2 arguments".to_owned());
            }
            args[0].powf(args[1])
        }
        _ => {
            return Err(format!(
                "COACH_IR_EXPR_UNKNOWN_FN: unsupported function '{name}'"
            ));
        }
    };
    check_finite(res, name)
}

fn require_arity(name: &str, args: &[f64], expected: usize) -> Result<f64, String> {
    if args.len() != expected {
        return Err(format!(
            "COACH_IR_EXPR_ARITY: {name}() expects {expected} argument(s), got {}",
            args.len()
        ));
    }
    Ok(args[0])
}

/// Evaluate a parametric arithmetic expression string against `params`.
pub fn eval_expr_str(input: &str, params: &BTreeMap<String, f64>) -> Result<f64, String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err("COACH_IR_EXPR_SYNTAX: empty expression".to_owned());
    }
    let tokens = tokenize_expr(trimmed)?;
    let mut parser = ExprParser::new(&tokens, params);
    let value = parser.parse_expr()?;
    if parser.pos != tokens.len() {
        return Err(format!(
            "COACH_IR_EXPR_SYNTAX: trailing tokens in expression '{trimmed}'"
        ));
    }
    check_finite(value, trimmed)
}

/// Evaluate a JSON value (either finite number or arithmetic expression string) against `params`.
pub fn eval_param_expr(expr: &Value, params: &BTreeMap<String, f64>) -> Result<f64, String> {
    match expr {
        Value::Number(n) => {
            let v = n
                .as_f64()
                .ok_or_else(|| "COACH_IR_EXPR_NON_FINITE: number out of f64 range".to_owned())?;
            check_finite(v, "number")
        }
        Value::String(s) => eval_expr_str(s, params),
        _ => Err(format!(
            "COACH_IR_EXPR_TYPE: expected finite number or expression string, got {expr}"
        )),
    }
}

/// Recursively scan a JSON specification for `$param` references.
pub fn extract_param_refs(value: &Value) -> BTreeSet<String> {
    let mut refs = BTreeSet::new();
    collect_param_refs(value, &mut refs);
    refs
}

fn collect_param_refs(value: &Value, refs: &mut BTreeSet<String>) {
    match value {
        Value::String(s) => {
            let bytes = s.as_bytes();
            let mut i = 0;
            while i < bytes.len() {
                if bytes[i] == b'$' {
                    let start = i + 1;
                    let end = scan_ident_end(bytes, start);
                    if end > start {
                        refs.insert(s[start..end].to_owned());
                        i = end;
                        continue;
                    }
                }
                i += 1;
            }
        }
        Value::Array(arr) => {
            for item in arr {
                collect_param_refs(item, refs);
            }
        }
        Value::Object(map) => {
            for val in map.values() {
                collect_param_refs(val, refs);
            }
        }
        _ => {}
    }
}

fn format_clean_num(v: f64) -> String {
    if !v.is_finite() {
        return "0".to_owned();
    }
    let rounded = (v * 1_000_000.0).round() / 1_000_000.0;
    let clean = if rounded.abs() < GEOM_EPS { 0.0 } else { rounded };
    if (clean - clean.round()).abs() < GEOM_EPS && clean.abs() < 1e15 {
        format!("{}", clean.round() as i64)
    } else {
        let s = format!("{clean:.6}");
        let trimmed = s.trim_end_matches('0').trim_end_matches('.');
        if trimmed.is_empty() || trimmed == "-0" {
            "0".to_owned()
        } else {
            trimmed.to_owned()
        }
    }
}

fn interpolate_text(template: &str, params: &BTreeMap<String, f64>) -> Result<String, String> {
    if !template.contains('$') {
        return Ok(template.to_owned());
    }
    let bytes = template.as_bytes();
    let mut out = String::with_capacity(template.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'$' && i + 1 < bytes.len() && bytes[i + 1] == b'{' {
            if let Some(rel_close) = template[i + 2..].find('}') {
                let inner = &template[i + 2..i + 2 + rel_close];
                let val = eval_expr_str(inner, params)?;
                out.push_str(&format_clean_num(val));
                i = i + 2 + rel_close + 1;
                continue;
            }
        }
        if bytes[i] == b'$' {
            let start = i + 1;
            let end = scan_ident_end(bytes, start);
            if end > start {
                let name = &template[start..end];
                let val = lookup_param(name, params)?;
                out.push_str(&format_clean_num(val));
                i = end;
                continue;
            }
        }
        let ch = template[i..].chars().next().unwrap_or('\0');
        out.push(ch);
        i += ch.len_utf8();
    }
    Ok(out)
}

fn resolve_sketch_expressions(val: &Value, params: &BTreeMap<String, f64>) -> Result<Value, String> {
    match val {
        Value::String(s) if s.contains('$') => {
            let v = eval_expr_str(s, params)?;
            Ok(json!(v))
        }
        Value::Array(arr) => {
            let mut out = Vec::with_capacity(arr.len());
            for item in arr {
                out.push(resolve_sketch_expressions(item, params)?);
            }
            Ok(Value::Array(out))
        }
        Value::Object(map) => {
            let mut out = Map::with_capacity(map.len());
            for (k, v) in map {
                out.insert(k.clone(), resolve_sketch_expressions(v, params)?);
            }
            Ok(Value::Object(out))
        }
        other => Ok(other.clone()),
    }
}

// ============================================================================
// ConstructionIr Core, Dependency Graph & Transactional Incremental Engine
// ============================================================================

impl ConstructionIr {
    /// Create an empty `ConstructionIr` with the given drawing units (e.g. `"mm"`).
    pub fn new(units: impl Into<String>) -> Self {
        Self {
            revision: 0,
            units: units.into(),
            params: BTreeMap::new(),
            nodes: BTreeMap::new(),
            cached_entities: BTreeMap::new(),
            cached_sketches: BTreeMap::new(),
            last_patch: None,
            stale_params: BTreeSet::new(),
        }
    }

    /// Deserialize a `ConstructionIr` from a JSON value.
    pub fn from_json(val: &Value) -> Result<Self, String> {
        let mut ir: Self = serde_json::from_value(val.clone())
            .map_err(|e| format!("COACH_IR_INVALID_JSON: {e}"))?;
        if ir.units.trim().is_empty() {
            ir.units = default_units();
        }
        for (k, v) in &ir.params {
            if !v.is_finite() {
                return Err(format!(
                    "COACH_IR_NON_FINITE_PARAM: parameter '{k}' must be finite"
                ));
            }
        }
        for (key, node) in &mut ir.nodes {
            if node.id.is_empty() {
                node.id = key.clone();
            } else if &node.id != key {
                return Err(format!(
                    "COACH_IR_NODE_ID_MISMATCH: map key '{key}' does not match node.id '{}'",
                    node.id
                ));
            }
        }
        // Older snapshots could contain a feature's output after the node became
        // an assertion, or a solved sketch after it became a different feature.
        if ir.cached_entities.keys().any(|id| {
            ir.nodes.get(id).is_some_and(|n| n.kind == IrNodeKind::Assert)
        }) || ir.cached_sketches.keys().any(|id| {
            ir.nodes.get(id).is_some_and(|n| n.kind != IrNodeKind::Sketch)
        }) {
            ir.evaluate_all_inner()?;
        }
        Ok(ir)
    }

    /// Serialize this `ConstructionIr` to a JSON value.
    pub fn to_json(&self) -> Value {
        serde_json::to_value(self).unwrap_or_else(|_| json!({ "units": self.units }))
    }

    /// Build the `petgraph::DiGraph` of parameters and feature nodes, validating
    /// missing dependencies and acyclicity via `petgraph::algo::toposort`.
    pub fn build_dependency_graph(&self) -> Result<DependencyGraph, String> {
        let mut builder = GraphBuilder::new();
        for name in self.params.keys() {
            builder.ensure_node(&param_graph_key(name));
        }
        for id in self.nodes.keys() {
            builder.ensure_node(id);
        }

        let non_assert_ids: Vec<String> = self
            .nodes
            .values()
            .filter(|n| n.kind != IrNodeKind::Assert)
            .map(|n| n.id.clone())
            .collect();

        for node in self.nodes.values() {
            builder.wire_node(self, node, &non_assert_ids)?;
        }

        if let Err(cycle) = toposort(&builder.graph, None) {
            let cyc_id = builder
                .graph
                .node_weight(cycle.node_id())
                .map(String::as_str)
                .unwrap_or("unknown");
            return Err(format!(
                "COACH_IR_CYCLE: cyclic dependency involving '{cyc_id}'"
            ));
        }

        Ok((builder.graph, builder.index_map))
    }

    /// Perform a full topological evaluation of all nodes and assertions.
    pub fn evaluate_all(&mut self) -> Result<PatchReport, String> {
        let snapshot = self.clone();
        match self.evaluate_all_inner() {
            Ok(report) => Ok(report),
            Err(err) => {
                *self = snapshot;
                Err(err)
            }
        }
    }

    fn evaluate_all_inner(&mut self) -> Result<PatchReport, String> {
        validate_params(&self.params)?;
        let (graph, _idx) = self.build_dependency_graph()?;
        let topo_features = extract_topo_features(&graph)?;

        // Rebuild from the current graph. An assertion has no geometry of its own
        // and only a sketch produces a solve result.
        self.cached_entities.clear();
        self.cached_sketches.clear();

        for id in &topo_features {
            self.eval_single_node(id)?;
        }

        self.stale_params.clear();
        self.revision = self.revision.checked_add(1)
            .ok_or("COACH_IR_INVALID_JSON: revision overflow")?;
        let report = PatchReport {
            revision: self.revision,
            changed_roots: vec!["*".to_owned()],
            dirty_nodes: topo_features,
            preserved_nodes: Vec::new(),
            total_entities: self.total_entity_count(),
            rolled_back: false,
            error: None,
        };
        self.last_patch = Some(report.clone());
        Ok(report)
    }

    /// Declare or change parameters without evaluating yet, so that several of them can change
    /// before the assertions run. [`Self::refresh`] then updates the nodes that use them.
    pub fn set_params(&mut self, updates: BTreeMap<String, f64>) {
        for (name, value) in updates {
            let old = self.params.insert(name.clone(), value);
            if old.is_some_and(|old| old.to_bits() != value.to_bits()) {
                self.stale_params.insert(name);
            }
        }
    }

    /// Bring the cached geometry up to date with [`Self::set_params`]. Like [`Self::evaluate_all`],
    /// this also updates protected nodes; a failure leaves the cached geometry as it was.
    pub fn refresh(&mut self) -> Result<(), String> {
        if self.stale_params.is_empty() || self.cached_entities.is_empty() {
            return Ok(());
        }
        let snapshot = self.clone();
        if let Err(err) = self.run_incremental_patch(Vec::new(), Vec::new(), true) {
            *self = snapshot;
            return Err(err);
        }
        Ok(())
    }

    /// Transactionally patch one or more parameters, recomputing ONLY downstream
    /// nodes discovered by `petgraph::visit::Bfs`.
    pub fn patch_params(
        &mut self,
        updates: &BTreeMap<String, f64>,
        allow_protected: bool,
    ) -> Result<PatchReport, String> {
        let snapshot = self.clone();
        match self.patch_params_inner(updates, allow_protected) {
            Ok(report) => Ok(report),
            Err(err) => {
                *self = snapshot;
                Err(err)
            }
        }
    }

    fn patch_params_inner(
        &mut self,
        updates: &BTreeMap<String, f64>,
        allow_protected: bool,
    ) -> Result<PatchReport, String> {
        validate_params(updates)?;
        let unknown: Vec<&str> = updates
            .keys()
            .filter(|k| !self.params.contains_key(*k))
            .map(String::as_str)
            .collect();
        if !unknown.is_empty() {
            return Err(format!(
                "COACH_IR_UNKNOWN_PARAM: unknown parameter(s) [{}]; declare them with ir.param() first",
                unknown.join(", ")
            ));
        }
        let mut changed_roots = Vec::new();
        for (name, &new_val) in updates {
            let changed = match self.params.get(name) {
                Some(&old) => old.to_bits() != new_val.to_bits(),
                None => true,
            };
            self.params.insert(name.clone(), new_val);
            if changed {
                changed_roots.push(param_graph_key(name));
            }
        }
        self.run_incremental_patch(changed_roots, Vec::new(), allow_protected)
    }

    /// Transactionally replace or update a node specification and recompute only
    /// that node and its downstream subgraph.
    pub fn patch_node(
        &mut self,
        id: &str,
        mut new_node: IrNodeSpec,
        allow_protected: bool,
    ) -> Result<PatchReport, String> {
        let snapshot = self.clone();
        if let Some(existing) = self.nodes.get(id) {
            if existing.protected && !allow_protected {
                return Err(format!(
                    "COACH_IR_PROTECTED_VIOLATION: cannot modify protected node '{id}' directly (pass allow_protected=true to override)"
                ));
            }
        }
        if new_node.id.is_empty() {
            new_node.id = id.to_owned();
        } else if new_node.id != id {
            return Err(format!(
                "COACH_IR_NODE_ID_MISMATCH: patch target '{id}' does not match node.id '{}'",
                new_node.id
            ));
        }
        let loses_geometry = new_node.kind == IrNodeKind::Assert
            && self.nodes.get(id).is_some_and(|n| n.kind != IrNodeKind::Assert);
        self.nodes.insert(id.to_owned(), new_node);
        self.cached_entities.remove(id);
        self.cached_sketches.remove(id);
        // Geometry -> assertion drops the old implicit edges to global checks.
        // Revalidate them just as for removal, even though the ID still exists.
        let checks = if loses_geometry { self.global_asserts() } else { Vec::new() };
        match self.run_incremental_patch(vec![id.to_owned()], checks, allow_protected) {
            Ok(report) => Ok(report),
            Err(err) => {
                *self = snapshot;
                Err(err)
            }
        }
    }

    /// Transactionally insert a new node and evaluate it (plus any downstream asserts).
    pub fn add_node(&mut self, node: IrNodeSpec) -> Result<PatchReport, String> {
        if node.id.trim().is_empty() {
            return Err("COACH_IR_INVALID_NODE: node id must not be empty".to_owned());
        }
        if self.nodes.contains_key(&node.id) {
            return Err(format!(
                "COACH_IR_DUPLICATE_NODE: node '{}' already exists",
                node.id
            ));
        }
        let snapshot = self.clone();
        let id = node.id.clone();
        self.nodes.insert(id.clone(), node);
        match self.run_incremental_patch(vec![id], Vec::new(), true) {
            Ok(report) => Ok(report),
            Err(err) => {
                *self = snapshot;
                Err(err)
            }
        }
    }

    /// Transactionally remove a node if unprotected (or `allow_protected`) and unreferenced.
    pub fn remove_node(&mut self, id: &str, allow_protected: bool) -> Result<PatchReport, String> {
        let Some(existing) = self.nodes.get(id) else {
            return Err(format!("COACH_IR_NODE_NOT_FOUND: node '{id}' does not exist"));
        };
        if existing.protected && !allow_protected {
            return Err(format!(
                "COACH_IR_PROTECTED_VIOLATION: cannot remove protected node '{id}'"
            ));
        }
        let snapshot = self.clone();
        let (graph, index_map) = self.build_dependency_graph()?;
        if let Some(&idx) = index_map.get(id) {
            let dependents: Vec<String> = graph
                .neighbors(idx)
                .filter_map(|nb| graph.node_weight(nb))
                .filter(|nb_id| {
                    self.nodes
                        .get(*nb_id)
                        .is_some_and(|n| n.kind != IrNodeKind::Assert || has_explicit_assert_target(n, id))
                })
                .cloned()
                .collect();
            if !dependents.is_empty() {
                return Err(format!(
                    "COACH_IR_HAS_DEPENDENTS: cannot remove node '{id}' while depended on by [{}]",
                    dependents.join(", ")
                ));
            }
        }
        self.nodes.remove(id);
        self.cached_entities.remove(id);
        self.cached_sketches.remove(id);

        match self.run_incremental_patch(Vec::new(), self.global_asserts(), allow_protected) {
            Ok(mut report) => {
                report.changed_roots = vec![format!("removed:{id}")];
                self.last_patch = Some(report.clone());
                Ok(report)
            }
            Err(err) => {
                *self = snapshot;
                Err(err)
            }
        }
    }

    fn global_asserts(&self) -> Vec<String> {
        self.nodes
            .values()
            .filter(|n| n.kind == IrNodeKind::Assert && is_global_assert(n))
            .map(|n| n.id.clone())
            .collect()
    }

    fn run_incremental_patch(
        &mut self,
        mut changed_roots: Vec<String>,
        checks: Vec<String>,
        allow_protected: bool,
    ) -> Result<PatchReport, String> {
        for name in &self.stale_params {
            let root = param_graph_key(name);
            if !changed_roots.contains(&root) {
                changed_roots.push(root);
            }
        }
        let (graph, index_map) = self.build_dependency_graph()?;
        let topo_features = extract_topo_features(&graph)?;

        // Implicit checks and their dependents are dirty, but the caller only
        // changed the actual roots. Preserve that distinction in PatchReport.
        let roots = changed_roots.iter().chain(&checks);
        let (mut dirty_set, parents) = collect_dirty_via_bfs(&graph, &index_map, roots);

        // Ensure any uncached non-assert node (e.g. if patched before evaluate_all) is evaluated.
        for id in &topo_features {
            if let Some(node) = self.nodes.get(id) {
                if node.kind != IrNodeKind::Assert && !self.cached_entities.contains_key(id) {
                    dirty_set.insert(id.clone());
                }
            }
        }

        // Protected-node preservation check before mutating cached outputs.
        if !allow_protected {
            for id in &topo_features {
                if !dirty_set.contains(id) {
                    continue;
                }
                if self.nodes.get(id).is_some_and(|n| n.protected) {
                    let chain = reconstruct_causal_chain(&graph, &index_map, &parents, id);
                    return Err(format!(
                        "COACH_IR_PROTECTED_VIOLATION: cannot modify protected node '{id}' via dependency chain [{}] (pass allow_protected=true to override)",
                        chain.join(" -> ")
                    ));
                }
            }
        }

        let mut dirty_nodes = Vec::new();
        let mut preserved_nodes = Vec::new();
        for id in &topo_features {
            if dirty_set.contains(id) {
                self.eval_single_node(id)?;
                dirty_nodes.push(id.clone());
            } else {
                preserved_nodes.push(id.clone());
            }
        }

        self.stale_params.clear();
        self.revision = self.revision.checked_add(1)
            .ok_or("COACH_IR_INVALID_JSON: revision overflow")?;
        let report = PatchReport {
            revision: self.revision,
            changed_roots,
            dirty_nodes,
            preserved_nodes,
            total_entities: self.total_entity_count(),
            rolled_back: false,
            error: None,
        };
        self.last_patch = Some(report.clone());
        Ok(report)
    }

    fn eval_single_node(&mut self, id: &str) -> Result<(), String> {
        let node = self
            .nodes
            .get(id)
            .cloned()
            .ok_or_else(|| format!("COACH_IR_NODE_NOT_FOUND: node '{id}' not found"))?;
        match node.kind {
            IrNodeKind::Primitive => {
                let entities = eval_primitive_node(&node, &self.params)?;
                self.cached_entities.insert(node.id, entities);
            }
            IrNodeKind::Sketch => {
                let (solved, entities) = eval_sketch_node(&node, &self.params)?;
                self.cached_sketches.insert(node.id.clone(), solved);
                self.cached_entities.insert(node.id, entities);
            }
            IrNodeKind::PolarPattern => {
                let entities = eval_polar_pattern_node(&node, &self.params, &self.cached_entities)?;
                self.cached_entities.insert(node.id, entities);
            }
            IrNodeKind::LinearPattern => {
                let entities =
                    eval_linear_pattern_node(&node, &self.params, &self.cached_entities)?;
                self.cached_entities.insert(node.id, entities);
            }
            IrNodeKind::Assert => {
                eval_assert_node(&node, self)?;
            }
        }
        Ok(())
    }

    fn total_entity_count(&self) -> usize {
        self.cached_entities.values().map(Vec::len).sum()
    }

    /// Checked variant of [`Self::flatten_draw_spec`] enforcing the `50,000` entity ceiling
    /// before handing the flattened spec to `drawing::create`.
    pub fn flatten_draw_spec_checked(&self) -> Result<Value, String> {
        let total = self.total_entity_count();
        if total > MAX_FLATTEN_ENTITIES {
            return Err(format!(
                "COACH_IR_TOO_MANY_ENTITIES: flattened IR has {total} entities (max {MAX_FLATTEN_ENTITIES})"
            ));
        }
        Ok(self.flatten_draw_spec())
    }

    /// Flatten cached node entities into a `compileDrawing`-compatible JSON spec
    /// `{ units, layers, entities }` ordered deterministically by `petgraph::algo::toposort`.
    pub fn flatten_draw_spec(&self) -> Value {
        let order = self
            .build_dependency_graph()
            .and_then(|(g, _)| extract_topo_features(&g))
            .unwrap_or_else(|_| self.nodes.keys().cloned().collect());

        let mut entities = Vec::new();
        let mut layer_colors: BTreeMap<String, u64> = BTreeMap::new();
        let mut layer_order: Vec<String> = Vec::new();

        for id in order {
            let Some(list) = self.cached_entities.get(&id) else {
                continue;
            };
            for ent in list {
                if let Some(layer) = ent.get("layer").and_then(Value::as_str) {
                    if !layer.is_empty() && layer != "0" {
                        let color = ent
                            .get("color")
                            .and_then(Value::as_u64)
                            .filter(|&c| (1..=255).contains(&c));
                        if let Some(existing) = layer_colors.get_mut(layer) {
                            if *existing == 7 {
                                if let Some(c) = color {
                                    *existing = c;
                                }
                            }
                        } else {
                            layer_colors.insert(layer.to_owned(), color.unwrap_or(7));
                            layer_order.push(layer.to_owned());
                        }
                    }
                }
                entities.push(ent.clone());
            }
        }

        let layers: Vec<Value> = layer_order
            .into_iter()
            .map(|name| {
                let color = layer_colors.get(&name).copied().unwrap_or(7);
                json!({ "name": name, "color": color })
            })
            .collect();

        json!({
            "units": normalize_ir_units(&self.units),
            "layers": layers,
            "entities": entities,
        })
    }

    /// Return a structured inspection summary of the IR graph, topological order,
    /// edges, per-node stats, and latest patch report.
    pub fn inspect_json(&self) -> Value {
        let (topo_order, node_count, edge_count, edges) = match self.build_dependency_graph() {
            Ok((graph, _)) => {
                let topo = extract_topo_features(&graph).unwrap_or_default();
                let mut edge_list: Vec<(String, String, &'static str)> = graph
                    .edge_indices()
                    .filter_map(|e| {
                        let (src, dst) = graph.edge_endpoints(e)?;
                        let from = graph.node_weight(src)?.clone();
                        let to = graph.node_weight(dst)?.clone();
                        let kind = *graph.edge_weight(e)?;
                        Some((from, to, kind))
                    })
                    .collect();
                edge_list.sort();
                let edges_json: Vec<Value> = edge_list
                    .into_iter()
                    .map(|(from, to, kind)| json!({ "from": from, "to": to, "kind": kind }))
                    .collect();
                (topo, graph.node_count(), graph.edge_count(), edges_json)
            }
            Err(_) => (
                self.nodes.keys().cloned().collect(),
                self.params.len() + self.nodes.len(),
                0,
                Vec::new(),
            ),
        };

        let nodes_summary: Vec<Value> = topo_order
            .iter()
            .filter_map(|id| self.nodes.get(id))
            .map(|n| {
                let param_refs: Vec<String> = extract_param_refs(&n.spec).into_iter().collect();
                json!({
                    "id": n.id,
                    "kind": n.kind,
                    "layer": n.layer,
                    "protected": n.protected,
                    "depends_on": n.depends_on,
                    "param_refs": param_refs,
                    "entity_count": self.cached_entities.get(&n.id).map_or(0, Vec::len),
                })
            })
            .collect();

        json!({
            "revision": self.revision,
            "units": self.units,
            "params": self.params,
            "topo_order": topo_order,
            "node_count": node_count,
            "feature_count": self.nodes.len(),
            "edge_count": edge_count,
            "edges": edges,
            "nodes_summary": nodes_summary,
            "total_entities": self.total_entity_count(),
            "last_patch": self.last_patch,
        })
    }
}

// ============================================================================
// Graph Wiring & BFS Helpers
// ============================================================================

struct GraphBuilder {
    graph: DiGraph<String, &'static str>,
    index_map: HashMap<String, NodeIndex>,
    seen_edges: HashSet<(NodeIndex, NodeIndex)>,
}

impl GraphBuilder {
    fn new() -> Self {
        Self {
            graph: DiGraph::new(),
            index_map: HashMap::new(),
            seen_edges: HashSet::new(),
        }
    }

    fn ensure_node(&mut self, key: &str) -> NodeIndex {
        if let Some(&idx) = self.index_map.get(key) {
            idx
        } else {
            let idx = self.graph.add_node(key.to_owned());
            self.index_map.insert(key.to_owned(), idx);
            idx
        }
    }

    fn add_edge(&mut self, src: NodeIndex, dst: NodeIndex, label: &'static str) {
        if self.seen_edges.insert((src, dst)) {
            self.graph.add_edge(src, dst, label);
        }
    }

    fn resolve_dep(
        &mut self,
        ir: &ConstructionIr,
        dep: &str,
        owner_id: &str,
    ) -> Result<NodeIndex, String> {
        if let Some(pname) = dep.strip_prefix(PARAM_PREFIX) {
            return Ok(self.ensure_node(&param_graph_key(pname)));
        }
        if let Some(pname) = dep.strip_prefix('$') {
            return Ok(self.ensure_node(&param_graph_key(pname)));
        }
        if let Some(&idx) = self.index_map.get(dep) {
            return Ok(idx);
        }
        if ir.params.contains_key(dep) {
            return Ok(self.ensure_node(&param_graph_key(dep)));
        }
        Err(format!(
            "COACH_IR_MISSING_DEP: node '{owner_id}' depends on unknown node or parameter '{dep}'"
        ))
    }

    fn wire_node(
        &mut self,
        ir: &ConstructionIr,
        node: &IrNodeSpec,
        non_assert_ids: &[String],
    ) -> Result<(), String> {
        let Some(&dst_idx) = self.index_map.get(&node.id) else {
            return Ok(());
        };
        for dep in &node.depends_on {
            let src_idx = self.resolve_dep(ir, dep, &node.id)?;
            self.add_edge(src_idx, dst_idx, "explicit");
        }
        for pname in extract_param_refs(&node.spec) {
            let src_idx = self.ensure_node(&param_graph_key(&pname));
            self.add_edge(src_idx, dst_idx, "param_ref");
        }
        match node.kind {
            IrNodeKind::PolarPattern | IrNodeKind::LinearPattern => {
                if let Some(src_name) = pattern_source_name(&node.spec) {
                    let src_idx = *self.index_map.get(src_name).ok_or_else(|| {
                        format!(
                            "COACH_IR_MISSING_DEP: pattern '{}' references unknown source_node '{src_name}'",
                            node.id
                        )
                    })?;
                    self.add_edge(src_idx, dst_idx, "pattern_source");
                }
            }
            IrNodeKind::Assert => {
                self.wire_assert(node, dst_idx, non_assert_ids)?;
            }
            IrNodeKind::Primitive | IrNodeKind::Sketch => {}
        }
        Ok(())
    }

    fn wire_assert(
        &mut self,
        node: &IrNodeSpec,
        dst_idx: NodeIndex,
        non_assert_ids: &[String],
    ) -> Result<(), String> {
        let check = node
            .spec
            .get("check")
            .and_then(Value::as_str)
            .unwrap_or("");
        if check == "param_range" {
            if let Some(raw) = node
                .spec
                .get("param")
                .or_else(|| node.spec.get("target"))
                .and_then(Value::as_str)
            {
                let pname = raw
                    .trim()
                    .trim_start_matches(PARAM_PREFIX)
                    .trim_start_matches('$');
                if !pname.is_empty() {
                    let src_idx = self.ensure_node(&param_graph_key(pname));
                    self.add_edge(src_idx, dst_idx, "assert_param");
                }
            }
            return Ok(());
        }
        let targets = assert_explicit_targets(&node.spec);
        if targets.is_empty() {
            for nid in non_assert_ids {
                if let Some(&src_idx) = self.index_map.get(nid) {
                    self.add_edge(src_idx, dst_idx, "assert_global");
                }
            }
            return Ok(());
        }
        for t in targets {
            let src_idx = *self.index_map.get(&t).ok_or_else(|| {
                format!(
                    "COACH_IR_MISSING_DEP: assert '{}' references unknown target '{t}'",
                    node.id
                )
            })?;
            self.add_edge(src_idx, dst_idx, "assert_target");
        }
        Ok(())
    }
}

fn param_graph_key(name: &str) -> String {
    format!("{PARAM_PREFIX}{name}")
}

fn pattern_source_name(spec: &Value) -> Option<&str> {
    spec.get("source_node")
        .or_else(|| spec.get("sourceNode"))
        .or_else(|| spec.get("source"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn assert_explicit_targets(spec: &Value) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(t) = spec.get("target").and_then(Value::as_str).map(str::trim) {
        if !t.is_empty() {
            out.push(t.to_owned());
        }
    }
    if let Some(arr) = spec.get("targets").and_then(Value::as_array) {
        for item in arr {
            if let Some(t) = item.as_str().map(str::trim) {
                if !t.is_empty() {
                    out.push(t.to_owned());
                }
            }
        }
    }
    out
}

fn has_explicit_assert_target(node: &IrNodeSpec, target_id: &str) -> bool {
    assert_explicit_targets(&node.spec)
        .iter()
        .any(|t| t == target_id)
}

fn is_global_assert(node: &IrNodeSpec) -> bool {
    let check = node
        .spec
        .get("check")
        .and_then(Value::as_str)
        .unwrap_or("");
    check != "param_range" && assert_explicit_targets(&node.spec).is_empty()
}

fn extract_topo_features(graph: &DiGraph<String, &'static str>) -> Result<Vec<String>, String> {
    let sorted = toposort(graph, None).map_err(|cycle| {
        let cyc_id = graph
            .node_weight(cycle.node_id())
            .map(String::as_str)
            .unwrap_or("unknown");
        format!("COACH_IR_CYCLE: cyclic dependency involving '{cyc_id}'")
    })?;
    Ok(sorted
        .into_iter()
        .filter_map(|idx| graph.node_weight(idx))
        .filter(|id| !id.starts_with(PARAM_PREFIX))
        .cloned()
        .collect())
}

fn collect_dirty_via_bfs<'a>(
    graph: &DiGraph<String, &'static str>,
    index_map: &HashMap<String, NodeIndex>,
    changed_roots: impl Iterator<Item = &'a String>,
) -> (HashSet<String>, HashMap<NodeIndex, NodeIndex>) {
    let mut dirty = HashSet::new();
    let mut parents: HashMap<NodeIndex, NodeIndex> = HashMap::new();
    for root_id in changed_roots {
        let Some(&root_idx) = index_map.get(root_id) else {
            continue;
        };
        let mut bfs = Bfs::new(graph, root_idx);
        while let Some(nx) = bfs.next(graph) {
            if let Some(weight) = graph.node_weight(nx) {
                if !weight.starts_with(PARAM_PREFIX) {
                    dirty.insert(weight.clone());
                }
            }
            for nb in graph.neighbors(nx) {
                if nb != root_idx {
                    parents.entry(nb).or_insert(nx);
                }
            }
        }
    }
    (dirty, parents)
}

fn reconstruct_causal_chain(
    graph: &DiGraph<String, &'static str>,
    index_map: &HashMap<String, NodeIndex>,
    parents: &HashMap<NodeIndex, NodeIndex>,
    target_id: &str,
) -> Vec<String> {
    let Some(&start) = index_map.get(target_id) else {
        return vec![target_id.to_owned()];
    };
    let mut chain = Vec::new();
    let mut cur = start;
    let mut guard = HashSet::new();
    while guard.insert(cur) {
        if let Some(w) = graph.node_weight(cur) {
            chain.push(w.clone());
        }
        match parents.get(&cur) {
            Some(&prev) => cur = prev,
            None => break,
        }
    }
    chain.reverse();
    chain
}

fn validate_params(params: &BTreeMap<String, f64>) -> Result<(), String> {
    for (k, v) in params {
        if !v.is_finite() {
            return Err(format!(
                "COACH_IR_NON_FINITE_PARAM: parameter '{k}' must be finite"
            ));
        }
    }
    Ok(())
}

// ============================================================================
// Primitive, Sketch, Pattern & Transform Evaluators
// ============================================================================

fn eval_point_opt(
    obj: &Map<String, Value>,
    key: &str,
    params: &BTreeMap<String, f64>,
) -> Result<Option<[f64; 2]>, String> {
    let Some(val) = obj.get(key) else {
        return Ok(None);
    };
    let arr = val
        .as_array()
        .filter(|a| a.len() == 2)
        .ok_or_else(|| format!("COACH_IR_INVALID_POINT: '{key}' must be a 2-element [x, y] array"))?;
    let x = eval_param_expr(&arr[0], params)?;
    let y = eval_param_expr(&arr[1], params)?;
    Ok(Some([x, y]))
}

fn eval_xy_pair(
    obj: &Map<String, Value>,
    arr_key: &str,
    x_key: &str,
    y_key: &str,
    params: &BTreeMap<String, f64>,
) -> Result<[f64; 2], String> {
    if let Some(pt) = eval_point_opt(obj, arr_key, params)? {
        return Ok(pt);
    }
    let x_val = obj
        .get(x_key)
        .ok_or_else(|| format!("COACH_IR_MISSING_FIELD: expected '{arr_key}' or '{x_key}'"))?;
    let y_val = obj
        .get(y_key)
        .ok_or_else(|| format!("COACH_IR_MISSING_FIELD: expected '{arr_key}' or '{y_key}'"))?;
    Ok([
        eval_param_expr(x_val, params)?,
        eval_param_expr(y_val, params)?,
    ])
}

fn eval_req_num(
    obj: &Map<String, Value>,
    keys: &[&str],
    params: &BTreeMap<String, f64>,
    label: &str,
) -> Result<f64, String> {
    for &k in keys {
        if let Some(v) = obj.get(k) {
            return eval_param_expr(v, params);
        }
    }
    Err(format!("COACH_IR_MISSING_FIELD: missing required '{label}'"))
}

fn eval_opt_num(
    obj: &Map<String, Value>,
    keys: &[&str],
    params: &BTreeMap<String, f64>,
    default: f64,
) -> Result<f64, String> {
    for &k in keys {
        if let Some(v) = obj.get(k) {
            return eval_param_expr(v, params);
        }
    }
    Ok(default)
}

fn apply_common_style(ent: &mut Map<String, Value>, node: &IrNodeSpec, spec: &Map<String, Value>) {
    let layer = node
        .layer
        .as_deref()
        .or_else(|| spec.get("layer").and_then(Value::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if let Some(ly) = layer {
        ent.insert("layer".into(), Value::String(ly.to_owned()));
    }
    if let Some(c) = spec.get("color").and_then(Value::as_u64) {
        if (1..=255).contains(&c) {
            ent.insert("color".into(), json!(c));
        }
    }
    if let Some(lt) = spec.get("linetype").and_then(Value::as_str) {
        if !lt.trim().is_empty() {
            ent.insert("linetype".into(), Value::String(lt.to_owned()));
        }
    }
    if let Some(lw) = spec.get("lineweight") {
        if !lw.is_null() {
            ent.insert("lineweight".into(), lw.clone());
        }
    }
}

fn eval_primitive_node(
    node: &IrNodeSpec,
    params: &BTreeMap<String, f64>,
) -> Result<Vec<Value>, String> {
    let obj = node
        .spec
        .as_object()
        .ok_or_else(|| format!("COACH_IR_INVALID_SPEC: node '{}' spec must be an object", node.id))?;
    let raw_ty = obj
        .get("type")
        .or_else(|| obj.get("kind"))
        .and_then(Value::as_str)
        .ok_or_else(|| format!("COACH_IR_MISSING_FIELD: primitive '{}' requires 'type'", node.id))?;
    let ty = raw_ty.trim().to_ascii_lowercase();
    let mut ent = match ty.as_str() {
        "line" => eval_prim_line(obj, params)?,
        "circle" => eval_prim_circle(obj, params)?,
        "arc" => eval_prim_arc(obj, params)?,
        "rect" | "centeredrect" | "centered_rect" => eval_prim_rect(obj, &ty, params)?,
        "polyline" | "lwpolyline" => eval_prim_polyline(obj, params)?,
        "point" => eval_prim_point(obj, params)?,
        "text" => eval_prim_text(obj, false, params)?,
        "mtext" => eval_prim_text(obj, true, params)?,
        "lineardim" | "linear_dim" | "dimension" => eval_prim_linear_dim(obj, params)?,
        "radialdim" | "radial_dim" => eval_prim_radial_dim(obj, "radius", params)?,
        "diameterdim" | "diameter_dim" => eval_prim_radial_dim(obj, "diameter", params)?,
        "ellipse" | "spline" | "hatch" | "wipeout" | "leader" | "multileader" | "table" => {
            let mut m = obj.clone();
            m.insert("type".into(), json!(ty));
            m
        }
        _ => {
            return Err(format!(
                "COACH_IR_UNSUPPORTED_PRIMITIVE: unsupported primitive type '{raw_ty}' in node '{}'",
                node.id
            ));
        }
    };
    apply_common_style(&mut ent, node, obj);
    Ok(vec![Value::Object(ent)])
}

fn eval_prim_line(
    obj: &Map<String, Value>,
    params: &BTreeMap<String, f64>,
) -> Result<Map<String, Value>, String> {
    let from = if let Some(p) = eval_point_opt(obj, "from", params)? {
        p
    } else if let Some(p) = eval_point_opt(obj, "start", params)? {
        p
    } else {
        eval_xy_pair(obj, "from", "x1", "y1", params)?
    };
    let to = if let Some(p) = eval_point_opt(obj, "to", params)? {
        p
    } else if let Some(p) = eval_point_opt(obj, "end", params)? {
        p
    } else {
        eval_xy_pair(obj, "to", "x2", "y2", params)?
    };
    if (from[0] - to[0]).hypot(from[1] - to[1]) <= GEOM_EPS {
        return Err("COACH_IR_DEGENERATE_LINE: line endpoints coincide".to_owned());
    }
    let mut m = Map::new();
    m.insert("type".into(), json!("line"));
    m.insert("from".into(), json!(from));
    m.insert("to".into(), json!(to));
    Ok(m)
}

fn eval_prim_circle(
    obj: &Map<String, Value>,
    params: &BTreeMap<String, f64>,
) -> Result<Map<String, Value>, String> {
    let center = eval_xy_pair(obj, "center", "cx", "cy", params)?;
    let radius = if let Some(v) = obj.get("radius").or_else(|| obj.get("r")) {
        eval_param_expr(v, params)?
    } else if let Some(d) = obj.get("diameter").or_else(|| obj.get("d")) {
        eval_param_expr(d, params)? * 0.5
    } else {
        return Err("COACH_IR_MISSING_FIELD: circle requires 'radius' or 'diameter'".to_owned());
    };
    if !radius.is_finite() || radius <= 0.0 {
        return Err(format!("COACH_IR_INVALID_RADIUS: circle radius {radius} must be > 0"));
    }
    let mut m = Map::new();
    m.insert("type".into(), json!("circle"));
    m.insert("center".into(), json!(center));
    m.insert("radius".into(), json!(radius));
    Ok(m)
}

fn eval_prim_arc(
    obj: &Map<String, Value>,
    params: &BTreeMap<String, f64>,
) -> Result<Map<String, Value>, String> {
    let center = eval_xy_pair(obj, "center", "cx", "cy", params)?;
    let radius = eval_req_num(obj, &["radius", "r"], params, "arc.radius")?;
    if radius <= 0.0 {
        return Err(format!("COACH_IR_INVALID_RADIUS: arc radius {radius} must be > 0"));
    }
    let start_deg = eval_req_num(
        obj,
        &["start_deg", "startDeg", "start_angle"],
        params,
        "arc.start_deg",
    )?;
    let end_deg = eval_req_num(
        obj,
        &["end_deg", "endDeg", "end_angle"],
        params,
        "arc.end_deg",
    )?;
    let sweep = (end_deg - start_deg).abs();
    if !(sweep > GEOM_EPS && sweep < 360.0) {
        return Err("COACH_IR_INVALID_ARC: arc sweep must be strictly in (0, 360) deg".to_owned());
    }
    let mut m = Map::new();
    m.insert("type".into(), json!("arc"));
    m.insert("center".into(), json!(center));
    m.insert("radius".into(), json!(radius));
    m.insert("start_deg".into(), json!(start_deg));
    m.insert("end_deg".into(), json!(end_deg));
    Ok(m)
}

fn eval_prim_rect(
    obj: &Map<String, Value>,
    ty: &str,
    params: &BTreeMap<String, f64>,
) -> Result<Map<String, Value>, String> {
    let (x0, y0, x1, y1) = if let (Some(f), Some(t)) = (
        eval_point_opt(obj, "from", params)?,
        eval_point_opt(obj, "to", params)?,
    ) {
        (f[0], f[1], t[0], t[1])
    } else {
        let w = eval_req_num(obj, &["w", "width"], params, "rect.width")?;
        let h = eval_req_num(obj, &["h", "height"], params, "rect.height")?;
        if w <= 0.0 || h <= 0.0 {
            return Err("COACH_IR_INVALID_RECT: rect width and height must be > 0".to_owned());
        }
        if ty != "rect" || obj.contains_key("center") || obj.contains_key("cx") {
            let [cx, cy] = eval_xy_pair(obj, "center", "cx", "cy", params)?;
            (cx - w * 0.5, cy - h * 0.5, cx + w * 0.5, cy + h * 0.5)
        } else {
            let x = eval_opt_num(obj, &["x"], params, 0.0)?;
            let y = eval_opt_num(obj, &["y"], params, 0.0)?;
            (x, y, x + w, y + h)
        }
    };
    if (x1 - x0).abs() <= GEOM_EPS || (y1 - y0).abs() <= GEOM_EPS {
        return Err("COACH_IR_DEGENERATE_RECT: rect has zero area".to_owned());
    }
    let mut m = Map::new();
    m.insert("type".into(), json!("polyline"));
    m.insert("points".into(), json!([[x0, y0], [x1, y0], [x1, y1], [x0, y1]]));
    m.insert("closed".into(), json!(true));
    Ok(m)
}

fn eval_prim_polyline(
    obj: &Map<String, Value>,
    params: &BTreeMap<String, f64>,
) -> Result<Map<String, Value>, String> {
    let raw_pts = obj
        .get("points")
        .or_else(|| obj.get("vertices"))
        .and_then(Value::as_array)
        .ok_or_else(|| "COACH_IR_MISSING_FIELD: polyline requires 'points' array".to_owned())?;
    if raw_pts.len() < 2 {
        return Err("COACH_IR_INVALID_POLYLINE: polyline requires at least 2 points".to_owned());
    }
    let mut pts = Vec::with_capacity(raw_pts.len());
    for (idx, item) in raw_pts.iter().enumerate() {
        let pair = item
            .as_array()
            .filter(|a| a.len() >= 2)
            .ok_or_else(|| format!("COACH_IR_INVALID_POINT: polyline.points[{idx}] must be [x, y]"))?;
        pts.push([
            eval_param_expr(&pair[0], params)?,
            eval_param_expr(&pair[1], params)?,
        ]);
    }
    let closed = obj.get("closed").and_then(Value::as_bool).unwrap_or(false);
    let mut m = Map::new();
    m.insert("type".into(), json!("polyline"));
    m.insert("points".into(), json!(pts));
    m.insert("closed".into(), json!(closed));
    if let Some(raw_bulges) = obj.get("bulges").and_then(Value::as_array) {
        let mut bulges = Vec::with_capacity(raw_bulges.len());
        for b in raw_bulges {
            bulges.push(eval_param_expr(b, params)?);
        }
        m.insert("bulges".into(), json!(bulges));
    }
    Ok(m)
}

fn eval_prim_point(
    obj: &Map<String, Value>,
    params: &BTreeMap<String, f64>,
) -> Result<Map<String, Value>, String> {
    let at = if let Some(p) = eval_point_opt(obj, "at", params)? {
        p
    } else {
        eval_xy_pair(obj, "center", "x", "y", params)?
    };
    let mut m = Map::new();
    m.insert("type".into(), json!("point"));
    m.insert("at".into(), json!(at));
    Ok(m)
}

fn eval_prim_text(
    obj: &Map<String, Value>,
    is_mtext: bool,
    params: &BTreeMap<String, f64>,
) -> Result<Map<String, Value>, String> {
    let at = if let Some(p) = eval_point_opt(obj, "at", params)? {
        p
    } else if let Some(p) = eval_point_opt(obj, "position", params)? {
        p
    } else {
        eval_xy_pair(obj, "at", "x", "y", params)?
    };
    let raw_val = obj
        .get("value")
        .or_else(|| obj.get("text"))
        .and_then(Value::as_str)
        .ok_or_else(|| "COACH_IR_MISSING_FIELD: text primitive requires 'value'".to_owned())?;
    let rendered = interpolate_text(raw_val, params)?;
    let height = eval_opt_num(obj, &["height", "size"], params, 2.5)?;
    if height <= 0.0 {
        return Err("COACH_IR_INVALID_TEXT: text height must be > 0".to_owned());
    }
    let rotation_deg = eval_opt_num(obj, &["rotation_deg", "rotation"], params, 0.0)?;
    let mut m = Map::new();
    m.insert("type".into(), json!(if is_mtext { "mtext" } else { "text" }));
    m.insert("at".into(), json!(at));
    m.insert("value".into(), json!(rendered));
    m.insert("height".into(), json!(height));
    m.insert("rotation_deg".into(), json!(rotation_deg));
    if is_mtext {
        let width = eval_opt_num(obj, &["width"], params, 0.0)?;
        m.insert("width".into(), json!(width.max(0.0)));
    } else if let Some(j) = obj.get("justify").or_else(|| obj.get("align")).and_then(Value::as_str) {
        m.insert("justify".into(), json!(j));
    }
    Ok(m)
}

fn eval_prim_linear_dim(
    obj: &Map<String, Value>,
    params: &BTreeMap<String, f64>,
) -> Result<Map<String, Value>, String> {
    let from = if let Some(p) = eval_point_opt(obj, "from", params)? {
        p
    } else if let Some(p) = eval_point_opt(obj, "p1", params)? {
        p
    } else {
        eval_xy_pair(obj, "from", "x1", "y1", params)?
    };
    let to = if let Some(p) = eval_point_opt(obj, "to", params)? {
        p
    } else if let Some(p) = eval_point_opt(obj, "p2", params)? {
        p
    } else {
        eval_xy_pair(obj, "to", "x2", "y2", params)?
    };
    if (to[0] - from[0]).hypot(to[1] - from[1]) <= GEOM_EPS {
        return Err("COACH_IR_COINCIDENT_DIM: dimension endpoints coincide".to_owned());
    }
    let offset = eval_opt_num(obj, &["offset"], params, 10.0)?;
    let mut m = Map::new();
    m.insert("type".into(), json!("dimension"));
    m.insert("from".into(), json!(from));
    m.insert("to".into(), json!(to));
    m.insert("offset".into(), json!(offset));
    if let Some(axis) = obj.get("axis").and_then(Value::as_str) {
        m.insert("mode".into(), json!("linear"));
        m.insert("axis".into(), json!(axis.to_ascii_lowercase()));
    } else if let Some(mode) = obj.get("mode").and_then(Value::as_str) {
        m.insert("mode".into(), json!(mode.to_ascii_lowercase()));
    } else if (to[1] - from[1]).abs() <= GEOM_EPS {
        m.insert("mode".into(), json!("linear"));
        m.insert("axis".into(), json!("x"));
    } else if (to[0] - from[0]).abs() <= GEOM_EPS {
        m.insert("mode".into(), json!("linear"));
        m.insert("axis".into(), json!("y"));
    } else {
        m.insert("mode".into(), json!("aligned"));
    }
    if let Some(txt) = obj
        .get("text_override")
        .or_else(|| obj.get("text"))
        .and_then(Value::as_str)
    {
        m.insert("text_override".into(), json!(interpolate_text(txt, params)?));
    }
    if let Some(style) = obj.get("style").and_then(Value::as_str) {
        m.insert("style".into(), json!(style));
    }
    if let Some(dlp) = eval_point_opt(obj, "dim_line_point", params)? {
        m.insert("dim_line_point".into(), json!(dlp));
    }
    Ok(m)
}

fn eval_prim_radial_dim(
    obj: &Map<String, Value>,
    mode: &str,
    params: &BTreeMap<String, f64>,
) -> Result<Map<String, Value>, String> {
    let (from, to) = if let (Some(f), Some(t)) = (
        eval_point_opt(obj, "from", params)?,
        eval_point_opt(obj, "to", params)?,
    ) {
        (f, t)
    } else {
        let center = eval_xy_pair(obj, "center", "cx", "cy", params)?;
        let radius = if let Some(v) = obj.get("radius").or_else(|| obj.get("r")) {
            eval_param_expr(v, params)?
        } else if let Some(d) = obj.get("diameter").or_else(|| obj.get("d")) {
            eval_param_expr(d, params)? * 0.5
        } else {
            return Err(format!("COACH_IR_MISSING_FIELD: {mode} dim requires 'radius' or 'from'/'to'"));
        };
        if radius <= 0.0 {
            return Err(format!("COACH_IR_INVALID_RADIUS: {mode} dim radius must be > 0"));
        }
        let ang = eval_opt_num(obj, &["angle_deg", "angleDeg"], params, 45.0)?.to_radians();
        (center, [center[0] + radius * ang.cos(), center[1] + radius * ang.sin()])
    };
    let offset = eval_opt_num(obj, &["offset"], params, 0.0)?;
    let mut m = Map::new();
    m.insert("type".into(), json!("dimension"));
    m.insert("mode".into(), json!(mode));
    m.insert("from".into(), json!(from));
    m.insert("to".into(), json!(to));
    m.insert("offset".into(), json!(offset.max(0.0)));
    if let Some(txt) = obj
        .get("text_override")
        .or_else(|| obj.get("text"))
        .and_then(Value::as_str)
    {
        m.insert("text_override".into(), json!(interpolate_text(txt, params)?));
    }
    Ok(m)
}

fn eval_sketch_node(
    node: &IrNodeSpec,
    params: &BTreeMap<String, f64>,
) -> Result<(Value, Vec<Value>), String> {
    let resolved = resolve_sketch_expressions(&node.spec, params)?;
    let solved = super::sketch_solver::solve_sketch_json(&resolved)
        .map_err(|e| format!("COACH_IR_SKETCH_FAILED: sketch '{}' failed: {e}", node.id))?;
    if solved.get("converged").and_then(Value::as_bool) == Some(false)
        || solved.get("ok").and_then(Value::as_bool) == Some(false)
    {
        let reason = solved
            .get("error")
            .or_else(|| solved.get("message"))
            .and_then(Value::as_str)
            .unwrap_or("solver did not converge");
        return Err(format!(
            "COACH_IR_SKETCH_NOT_CONVERGED: sketch '{}' failed to converge: {reason}",
            node.id
        ));
    }
    let raw_prims = solved
        .get("primitives")
        .or_else(|| solved.get("entities"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();

    let empty_params = BTreeMap::new();
    let mut entities = Vec::with_capacity(raw_prims.len());
    for (idx, prim) in raw_prims.into_iter().enumerate() {
        let fallback_layer = if prim
            .get("layer")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty())
        {
            None
        } else {
            node.layer.clone()
        };
        let sub = IrNodeSpec {
            id: format!("{}_prim_{idx}", node.id),
            kind: IrNodeKind::Primitive,
            layer: fallback_layer,
            depends_on: Vec::new(),
            protected: false,
            spec: prim,
        };
        let mut built = eval_primitive_node(&sub, &empty_params)?;
        entities.append(&mut built);
    }
    Ok((solved, entities))
}

fn eval_polar_pattern_node(
    node: &IrNodeSpec,
    params: &BTreeMap<String, f64>,
    cached: &BTreeMap<String, Vec<Value>>,
) -> Result<Vec<Value>, String> {
    let obj = node
        .spec
        .as_object()
        .ok_or_else(|| format!("COACH_IR_INVALID_SPEC: polar pattern '{}' requires object", node.id))?;
    let src_name = pattern_source_name(&node.spec)
        .ok_or_else(|| format!("COACH_IR_MISSING_FIELD: polar pattern '{}' requires 'source_node'", node.id))?;
    let src_entities = cached.get(src_name).ok_or_else(|| {
        format!(
            "COACH_IR_MISSING_SOURCE: polar pattern '{}' source '{src_name}' has no evaluated entities",
            node.id
        )
    })?;
    let count_f = eval_req_num(obj, &["count"], params, "polar_pattern.count")?;
    let count = count_f.round() as i64;
    if count < 1 || (count as usize) > MAX_PATTERN_INSTANCES {
        return Err(format!(
            "COACH_IR_INVALID_PATTERN: polar pattern '{}' count {count} out of range 1..={MAX_PATTERN_INSTANCES}",
            node.id
        ));
    }
    let radius = eval_req_num(obj, &["radius", "r"], params, "polar_pattern.radius")?;
    if radius < 0.0 {
        return Err(format!(
            "COACH_IR_INVALID_PATTERN: polar pattern '{}' radius must be >= 0",
            node.id
        ));
    }
    let center = eval_point_opt(obj, "center", params)?.unwrap_or([0.0, 0.0]);
    let start_deg = eval_opt_num(obj, &["startDeg", "start_deg"], params, 0.0)?;
    let step_deg = eval_opt_num(
        obj,
        &["stepDeg", "step_deg"],
        params,
        360.0 / (count as f64),
    )?;
    let rotate = obj.get("rotate").and_then(Value::as_bool).unwrap_or(false);
    let layer_override = node
        .layer
        .as_deref()
        .or_else(|| obj.get("layer").and_then(Value::as_str));

    let total_out = (count as usize).saturating_mul(src_entities.len());
    if total_out > MAX_PATTERN_INSTANCES {
        return Err(format!(
            "COACH_IR_INVALID_PATTERN: polar pattern '{}' would generate {total_out} entities (max {MAX_PATTERN_INSTANCES})",
            node.id
        ));
    }
    let mut out = Vec::with_capacity(total_out);
    for i in 0..(count as usize) {
        let ang_deg = start_deg + (i as f64) * step_deg;
        let rad = ang_deg.to_radians();
        let dx = center[0] + radius * rad.cos();
        let dy = center[1] + radius * rad.sin();
        let rot = rotate.then_some(ang_deg);
        for ent in src_entities {
            out.push(transform_entity(ent, dx, dy, rot, layer_override)?);
        }
    }
    Ok(out)
}

fn eval_linear_pattern_node(
    node: &IrNodeSpec,
    params: &BTreeMap<String, f64>,
    cached: &BTreeMap<String, Vec<Value>>,
) -> Result<Vec<Value>, String> {
    let obj = node
        .spec
        .as_object()
        .ok_or_else(|| format!("COACH_IR_INVALID_SPEC: linear pattern '{}' requires object", node.id))?;
    let src_name = pattern_source_name(&node.spec)
        .ok_or_else(|| format!("COACH_IR_MISSING_FIELD: linear pattern '{}' requires 'source_node'", node.id))?;
    let src_entities = cached.get(src_name).ok_or_else(|| {
        format!(
            "COACH_IR_MISSING_SOURCE: linear pattern '{}' source '{src_name}' has no evaluated entities",
            node.id
        )
    })?;
    let cx = eval_req_num(obj, &["countX", "count_x"], params, "linear_pattern.countX")?.round() as i64;
    let cy = eval_opt_num(obj, &["countY", "count_y"], params, 1.0)?.round() as i64;
    if cx < 1 || cy < 1 || (cx as usize).saturating_mul(cy as usize) > MAX_PATTERN_INSTANCES {
        return Err(format!(
            "COACH_IR_INVALID_PATTERN: linear pattern '{}' grid {cx}x{cy} out of range",
            node.id
        ));
    }
    let dx = eval_req_num(obj, &["dx"], params, "linear_pattern.dx")?;
    let dy = eval_opt_num(obj, &["dy"], params, 0.0)?;
    let layer_override = node
        .layer
        .as_deref()
        .or_else(|| obj.get("layer").and_then(Value::as_str));

    let total_out = (cx as usize)
        .saturating_mul(cy as usize)
        .saturating_mul(src_entities.len());
    if total_out > MAX_PATTERN_INSTANCES {
        return Err(format!(
            "COACH_IR_INVALID_PATTERN: linear pattern '{}' would generate {total_out} entities (max {MAX_PATTERN_INSTANCES})",
            node.id
        ));
    }
    let mut out = Vec::with_capacity(total_out);
    for iy in 0..(cy as usize) {
        for ix in 0..(cx as usize) {
            let tx = (ix as f64) * dx;
            let ty = (iy as f64) * dy;
            for ent in src_entities {
                out.push(transform_entity(ent, tx, ty, None, layer_override)?);
            }
        }
    }
    Ok(out)
}

fn transform_xy(pt: [f64; 2], dx: f64, dy: f64, rot_deg: Option<f64>) -> [f64; 2] {
    let (rx, ry) = match rot_deg {
        Some(deg) => {
            let rad = deg.to_radians();
            let (s, c) = rad.sin_cos();
            (pt[0] * c - pt[1] * s, pt[0] * s + pt[1] * c)
        }
        None => (pt[0], pt[1]),
    };
    [rx + dx, ry + dy]
}

fn read_json_xy(val: &Value) -> Option<[f64; 2]> {
    let arr = val.as_array()?;
    if arr.len() < 2 {
        return None;
    }
    let x = arr[0].as_f64().filter(|v| v.is_finite())?;
    let y = arr[1].as_f64().filter(|v| v.is_finite())?;
    Some([x, y])
}

fn transform_entity(
    ent: &Value,
    dx: f64,
    dy: f64,
    rot_deg: Option<f64>,
    layer_override: Option<&str>,
) -> Result<Value, String> {
    let mut cloned = ent.clone();
    let Some(obj) = cloned.as_object_mut() else {
        return Err("COACH_IR_INVALID_ENTITY: entity must be an object".to_owned());
    };
    if let Some(ly) = layer_override.filter(|s| !s.trim().is_empty()) {
        obj.insert("layer".into(), Value::String(ly.to_owned()));
    }
    for key in ["from", "to", "center", "at", "dim_line_point", "text_middle_point", "vertex"] {
        if let Some(pt) = obj.get(key).and_then(read_json_xy) {
            obj.insert(key.into(), json!(transform_xy(pt, dx, dy, rot_deg)));
        }
    }
    if let Some(pts_val) = obj.get("points").and_then(Value::as_array) {
        let moved: Vec<[f64; 2]> = pts_val
            .iter()
            .filter_map(read_json_xy)
            .map(|p| transform_xy(p, dx, dy, rot_deg))
            .collect();
        obj.insert("points".into(), json!(moved));
    }
    if let Some(deg) = rot_deg {
        let ty = obj.get("type").and_then(Value::as_str).unwrap_or("");
        if ty == "arc" {
            if let (Some(s), Some(e)) = (
                obj.get("start_deg").and_then(Value::as_f64),
                obj.get("end_deg").and_then(Value::as_f64),
            ) {
                let sweep = e - s;
                let ns = (s + deg).rem_euclid(360.0);
                obj.insert("start_deg".into(), json!(ns));
                obj.insert("end_deg".into(), json!(ns + sweep));
            }
        } else if matches!(ty, "text" | "mtext") {
            let cur = obj.get("rotation_deg").and_then(Value::as_f64).unwrap_or(0.0);
            obj.insert("rotation_deg".into(), json!((cur + deg).rem_euclid(360.0)));
        }
    }
    Ok(cloned)
}

// ============================================================================
// Post-Geometry Assertion Engine (Geometric Clearance, BBox, Param, Sketch)
// ============================================================================

fn eval_assert_node(node: &IrNodeSpec, ir: &ConstructionIr) -> Result<(), String> {
    let obj = node
        .spec
        .as_object()
        .ok_or_else(|| format!("COACH_IR_INVALID_SPEC: assert '{}' requires object", node.id))?;
    let check = obj
        .get("check")
        .and_then(Value::as_str)
        .ok_or_else(|| format!("COACH_IR_MISSING_FIELD: assert '{}' requires 'check'", node.id))?;
    match check {
        "non_empty" => eval_assert_non_empty(node, obj, ir),
        "param_range" => eval_assert_param_range(node, obj, ir),
        "sketch_converged" => eval_assert_sketch_converged(node, obj, ir),
        "max_bbox" => eval_assert_max_bbox(node, obj, ir),
        "min_clearance" => eval_assert_min_clearance(node, obj, ir),
        other => Err(format!(
            "COACH_IR_UNSUPPORTED_ASSERT: unknown assert check '{other}' in node '{}'",
            node.id
        )),
    }
}

fn collect_assert_entities<'a>(node: &IrNodeSpec, ir: &'a ConstructionIr) -> Vec<&'a Value> {
    let targets = assert_explicit_targets(&node.spec);
    let mut out = Vec::new();
    if targets.is_empty() {
        for list in ir.cached_entities.values() {
            out.extend(list.iter());
        }
    } else {
        for t in targets {
            if let Some(list) = ir.cached_entities.get(&t) {
                out.extend(list.iter());
            }
        }
    }
    out
}

fn eval_assert_non_empty(
    node: &IrNodeSpec,
    obj: &Map<String, Value>,
    ir: &ConstructionIr,
) -> Result<(), String> {
    let ents = collect_assert_entities(node, ir);
    let min_cnt = eval_opt_num(obj, &["min"], &ir.params, 1.0)?.ceil().max(1.0) as usize;
    if ents.len() < min_cnt {
        return Err(format!(
            "COACH_IR_ASSERT_FAILED: assert '{}' (non_empty) failed: count={} < min={min_cnt}",
            node.id,
            ents.len()
        ));
    }
    Ok(())
}

fn eval_assert_param_range(
    node: &IrNodeSpec,
    obj: &Map<String, Value>,
    ir: &ConstructionIr,
) -> Result<(), String> {
    let raw = obj
        .get("param")
        .or_else(|| obj.get("target"))
        .and_then(Value::as_str)
        .ok_or_else(|| format!("COACH_IR_MISSING_FIELD: param_range '{}' requires 'param' or 'target'", node.id))?;
    let pname = raw
        .trim()
        .trim_start_matches(PARAM_PREFIX)
        .trim_start_matches('$');
    let val = lookup_param(pname, &ir.params)?;
    if let Some(min_v) = obj.get("min") {
        let lo = eval_param_expr(min_v, &ir.params)?;
        if val < lo - GEOM_EPS {
            return Err(format!(
                "COACH_IR_ASSERT_FAILED: assert '{}' (param_range) failed: ${pname}={val:.4} < min={lo:.4}",
                node.id
            ));
        }
    }
    if let Some(max_v) = obj.get("max") {
        let hi = eval_param_expr(max_v, &ir.params)?;
        if val > hi + GEOM_EPS {
            return Err(format!(
                "COACH_IR_ASSERT_FAILED: assert '{}' (param_range) failed: ${pname}={val:.4} > max={hi:.4}",
                node.id
            ));
        }
    }
    Ok(())
}

fn eval_assert_sketch_converged(
    node: &IrNodeSpec,
    obj: &Map<String, Value>,
    ir: &ConstructionIr,
) -> Result<(), String> {
    let targets = assert_explicit_targets(&node.spec);
    let keys: Vec<String> = if targets.is_empty() {
        ir.cached_sketches.keys().cloned().collect()
    } else {
        targets
    };
    if keys.is_empty() {
        return Err(format!(
            "COACH_IR_ASSERT_FAILED: assert '{}' (sketch_converged) found no solved sketches",
            node.id
        ));
    }
    let max_res = match obj.get("max") {
        Some(v) => Some(eval_param_expr(v, &ir.params)?),
        None => None,
    };
    for key in keys {
        let solved = ir.cached_sketches.get(&key).ok_or_else(|| {
            format!(
                "COACH_IR_ASSERT_FAILED: assert '{}' sketch '{key}' has no cached solve result",
                node.id
            )
        })?;
        if solved.get("converged").and_then(Value::as_bool) == Some(false)
            || solved.get("ok").and_then(Value::as_bool) == Some(false)
        {
            return Err(format!(
                "COACH_IR_ASSERT_FAILED: assert '{}' sketch '{key}' did not converge",
                node.id
            ));
        }
        if let (Some(limit), Some(res)) = (
            max_res,
            solved
                .get("residual")
                .or_else(|| solved.get("max_residual"))
                .and_then(Value::as_f64),
        ) {
            if res > limit {
                return Err(format!(
                    "COACH_IR_ASSERT_FAILED: assert '{}' sketch '{key}' residual={res:.6} > max={limit:.6}",
                    node.id
                ));
            }
        }
    }
    Ok(())
}

fn eval_assert_max_bbox(
    node: &IrNodeSpec,
    obj: &Map<String, Value>,
    ir: &ConstructionIr,
) -> Result<(), String> {
    let ents = collect_assert_entities(node, ir);
    let Some([min_x, min_y, max_x, max_y]) = entities_bbox(&ents) else {
        return Err(format!(
            "COACH_IR_ASSERT_FAILED: assert '{}' (max_bbox) has empty geometry",
            node.id
        ));
    };
    let width = max_x - min_x;
    let height = max_y - min_y;
    if let Some(max_v) = obj.get("max") {
        let lim = eval_param_expr(max_v, &ir.params)?;
        if width > lim + GEOM_EPS || height > lim + GEOM_EPS {
            return Err(format!(
                "COACH_IR_ASSERT_FAILED: assert '{}' (max_bbox) failed: size=[{width:.4}, {height:.4}] > max={lim:.4}",
                node.id
            ));
        }
    }
    if let Some(max_w) = obj.get("max_width").or_else(|| obj.get("maxWidth")) {
        let lim = eval_param_expr(max_w, &ir.params)?;
        if width > lim + GEOM_EPS {
            return Err(format!(
                "COACH_IR_ASSERT_FAILED: assert '{}' (max_bbox) failed: width={width:.4} > max_width={lim:.4}",
                node.id
            ));
        }
    }
    if let Some(max_h) = obj.get("max_height").or_else(|| obj.get("maxHeight")) {
        let lim = eval_param_expr(max_h, &ir.params)?;
        if height > lim + GEOM_EPS {
            return Err(format!(
                "COACH_IR_ASSERT_FAILED: assert '{}' (max_bbox) failed: height={height:.4} > max_height={lim:.4}",
                node.id
            ));
        }
    }
    if let Some(min_v) = obj.get("min") {
        let lim = eval_param_expr(min_v, &ir.params)?;
        if width.max(height) < lim - GEOM_EPS {
            return Err(format!(
                "COACH_IR_ASSERT_FAILED: assert '{}' (max_bbox) failed: max_span={:.4} < min={lim:.4}",
                node.id,
                width.max(height)
            ));
        }
    }
    Ok(())
}

fn eval_assert_min_clearance(
    node: &IrNodeSpec,
    obj: &Map<String, Value>,
    ir: &ConstructionIr,
) -> Result<(), String> {
    let min_req = eval_req_num(obj, &["min"], &ir.params, "min_clearance.min")?;
    let targets = assert_explicit_targets(&node.spec);
    let mut min_dist = f64::INFINITY;

    if targets.len() >= 2 {
        for (i, target_a) in targets.iter().enumerate() {
            let Some(ea) = ir.cached_entities.get(target_a) else {
                continue;
            };
            for target_b in targets.iter().skip(i + 1) {
                let Some(eb) = ir.cached_entities.get(target_b) else {
                    continue;
                };
                for a in ea {
                    for b in eb {
                        min_dist = min_dist.min(entity_clearance(a, b));
                    }
                }
            }
        }
    } else if targets.len() == 1 {
        if let Some(ea) = ir.cached_entities.get(&targets[0]) {
            for i in 0..ea.len() {
                for j in (i + 1)..ea.len() {
                    min_dist = min_dist.min(entity_clearance(&ea[i], &ea[j]));
                }
            }
        }
    } else {
        let groups: Vec<&Vec<Value>> = ir.cached_entities.values().collect();
        for i in 0..groups.len() {
            for j in (i + 1)..groups.len() {
                for a in groups[i] {
                    for b in groups[j] {
                        min_dist = min_dist.min(entity_clearance(a, b));
                    }
                }
            }
        }
    }

    if !min_dist.is_finite() {
        return Err(format!(
            "COACH_IR_ASSERT_FAILED: assert '{}' (min_clearance) found no geometry pairs to measure",
            node.id
        ));
    }
    if min_dist < min_req - GEOM_EPS {
        return Err(format!(
            "COACH_IR_ASSERT_FAILED: assert '{}' (min_clearance) failed: actual={min_dist:.4} < min={min_req:.4}",
            node.id
        ));
    }
    if let Some(max_v) = obj.get("max") {
        let max_req = eval_param_expr(max_v, &ir.params)?;
        if min_dist > max_req + GEOM_EPS {
            return Err(format!(
                "COACH_IR_ASSERT_FAILED: assert '{}' (min_clearance) failed: actual={min_dist:.4} > max={max_req:.4}",
                node.id
            ));
        }
    }
    Ok(())
}

// ============================================================================
// 2D Geometry Bounding Box & Exact Clearance Primitives
// ============================================================================

fn entity_bbox(ent: &Value) -> Option<[f64; 4]> {
    let ty = ent.get("type").and_then(Value::as_str)?;
    match ty {
        "line" | "dimension" => {
            let a = read_json_xy(ent.get("from")?)?;
            let b = read_json_xy(ent.get("to")?)?;
            Some([a[0].min(b[0]), a[1].min(b[1]), a[0].max(b[0]), a[1].max(b[1])])
        }
        "circle" => {
            let c = read_json_xy(ent.get("center")?)?;
            let r = ent.get("radius")?.as_f64().filter(|v| v.is_finite() && *v > 0.0)?;
            Some([c[0] - r, c[1] - r, c[0] + r, c[1] + r])
        }
        "arc" => arc_bbox(ent),
        "polyline" => {
            let arr = ent.get("points")?.as_array()?;
            points_bbox(arr.iter().filter_map(read_json_xy))
        }
        "point" | "text" | "mtext" => {
            let p = read_json_xy(ent.get("at")?)?;
            Some([p[0], p[1], p[0], p[1]])
        }
        _ => None,
    }
}

fn arc_bbox(ent: &Value) -> Option<[f64; 4]> {
    let c = read_json_xy(ent.get("center")?)?;
    let r = ent.get("radius")?.as_f64().filter(|v| v.is_finite() && *v > 0.0)?;
    let s = ent.get("start_deg")?.as_f64()?.rem_euclid(360.0);
    let e = ent.get("end_deg")?.as_f64()?.rem_euclid(360.0);
    let sweep = (e - s).rem_euclid(360.0);
    let mut pts = vec![
        [c[0] + r * s.to_radians().cos(), c[1] + r * s.to_radians().sin()],
        [c[0] + r * e.to_radians().cos(), c[1] + r * e.to_radians().sin()],
    ];
    for card in [0.0_f64, 90.0, 180.0, 270.0] {
        let rel = (card - s).rem_euclid(360.0);
        if sweep > 0.0 && rel <= sweep {
            let rad = card.to_radians();
            pts.push([c[0] + r * rad.cos(), c[1] + r * rad.sin()]);
        }
    }
    points_bbox(pts.into_iter())
}

fn points_bbox(pts: impl Iterator<Item = [f64; 2]>) -> Option<[f64; 4]> {
    let mut min_x = f64::INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    let mut any = false;
    for [x, y] in pts {
        if x.is_finite() && y.is_finite() {
            min_x = min_x.min(x);
            min_y = min_y.min(y);
            max_x = max_x.max(x);
            max_y = max_y.max(y);
            any = true;
        }
    }
    any.then_some([min_x, min_y, max_x, max_y])
}

fn entities_bbox(ents: &[&Value]) -> Option<[f64; 4]> {
    let mut acc: Option<[f64; 4]> = None;
    for ent in ents {
        let Some(b) = entity_bbox(ent) else {
            continue;
        };
        acc = Some(match acc {
            None => b,
            Some(a) => [a[0].min(b[0]), a[1].min(b[1]), a[2].max(b[2]), a[3].max(b[3])],
        });
    }
    acc
}

fn entity_segments(ent: &Value) -> Vec<([f64; 2], [f64; 2])> {
    let ty = ent.get("type").and_then(Value::as_str).unwrap_or("");
    match ty {
        "line" => match (
            ent.get("from").and_then(read_json_xy),
            ent.get("to").and_then(read_json_xy),
        ) {
            (Some(a), Some(b)) => vec![(a, b)],
            _ => Vec::new(),
        },
        "polyline" => {
            let pts: Vec<[f64; 2]> = ent
                .get("points")
                .and_then(Value::as_array)
                .map(|arr| arr.iter().filter_map(read_json_xy).collect())
                .unwrap_or_default();
            if pts.len() < 2 {
                return Vec::new();
            }
            let closed = ent.get("closed").and_then(Value::as_bool).unwrap_or(false);
            let mut segs: Vec<([f64; 2], [f64; 2])> =
                pts.windows(2).map(|w| (w[0], w[1])).collect();
            if closed && pts.len() >= 3 {
                segs.push((pts[pts.len() - 1], pts[0]));
            }
            segs
        }
        _ => Vec::new(),
    }
}

fn read_circle(ent: &Value) -> Option<([f64; 2], f64)> {
    if ent.get("type").and_then(Value::as_str)? != "circle" {
        return None;
    }
    let c = read_json_xy(ent.get("center")?)?;
    let r = ent.get("radius")?.as_f64().filter(|v| v.is_finite() && *v > 0.0)?;
    Some((c, r))
}

fn entity_clearance(a: &Value, b: &Value) -> f64 {
    if let (Some((ca, ra)), Some((cb, rb))) = (read_circle(a), read_circle(b)) {
        return circle_circle_clearance(ca, ra, cb, rb);
    }
    if let Some((c, r)) = read_circle(a) {
        let segs = entity_segments(b);
        if !segs.is_empty() {
            return segs
                .iter()
                .map(|&(p0, p1)| circle_segment_clearance(c, r, p0, p1))
                .fold(f64::INFINITY, f64::min);
        }
    }
    if let Some((c, r)) = read_circle(b) {
        let segs = entity_segments(a);
        if !segs.is_empty() {
            return segs
                .iter()
                .map(|&(p0, p1)| circle_segment_clearance(c, r, p0, p1))
                .fold(f64::INFINITY, f64::min);
        }
    }
    let sa = entity_segments(a);
    let sb = entity_segments(b);
    if !sa.is_empty() && !sb.is_empty() {
        let mut best = f64::INFINITY;
        for &(p0, p1) in &sa {
            for &(q0, q1) in &sb {
                best = best.min(segment_segment_distance(p0, p1, q0, q1));
            }
        }
        return best;
    }
    match (entity_bbox(a), entity_bbox(b)) {
        (Some(ba), Some(bb)) => bbox_distance(ba, bb),
        _ => f64::INFINITY,
    }
}

/// Exact edge-to-edge clearance between two circles (handles both separate circles
/// and nested inner-hole-within-outer-boundary wall thickness; returns 0.0 on crossing).
fn circle_circle_clearance(ca: [f64; 2], ra: f64, cb: [f64; 2], rb: f64) -> f64 {
    let d = (ca[0] - cb[0]).hypot(ca[1] - cb[1]);
    let sum = ra + rb;
    let diff = (ra - rb).abs();
    if d >= sum {
        d - sum
    } else if d <= diff {
        diff - d
    } else {
        0.0
    }
}

fn circle_segment_clearance(c: [f64; 2], r: f64, p0: [f64; 2], p1: [f64; 2]) -> f64 {
    let d_seg = point_segment_distance(c, p0, p1);
    if d_seg >= r {
        return d_seg - r;
    }
    let d0 = (p0[0] - c[0]).hypot(p0[1] - c[1]);
    let d1 = (p1[0] - c[0]).hypot(p1[1] - c[1]);
    let furthest = d0.max(d1);
    if furthest <= r {
        r - furthest
    } else {
        0.0
    }
}

fn point_segment_distance(p: [f64; 2], a: [f64; 2], b: [f64; 2]) -> f64 {
    let dx = b[0] - a[0];
    let dy = b[1] - a[1];
    let len2 = dx * dx + dy * dy;
    if len2 <= GEOM_EPS * GEOM_EPS {
        return (p[0] - a[0]).hypot(p[1] - a[1]);
    }
    let t = (((p[0] - a[0]) * dx + (p[1] - a[1]) * dy) / len2).clamp(0.0, 1.0);
    let px = a[0] + t * dx;
    let py = a[1] + t * dy;
    (p[0] - px).hypot(p[1] - py)
}

fn segment_segment_distance(a0: [f64; 2], a1: [f64; 2], b0: [f64; 2], b1: [f64; 2]) -> f64 {
    if segments_intersect(a0, a1, b0, b1) {
        return 0.0;
    }
    let candidates = [
        point_segment_distance(a0, b0, b1),
        point_segment_distance(a1, b0, b1),
        point_segment_distance(b0, a0, a1),
        point_segment_distance(b1, a0, a1),
    ];
    candidates
        .into_iter()
        .min_by(f64::total_cmp)
        .unwrap_or(f64::INFINITY)
}

fn cross2d(o: [f64; 2], a: [f64; 2], b: [f64; 2]) -> f64 {
    (a[0] - o[0]) * (b[1] - o[1]) - (a[1] - o[1]) * (b[0] - o[0])
}

fn on_segment_bbox(p: [f64; 2], a: [f64; 2], b: [f64; 2]) -> bool {
    p[0] >= a[0].min(b[0]) - GEOM_EPS
        && p[0] <= a[0].max(b[0]) + GEOM_EPS
        && p[1] >= a[1].min(b[1]) - GEOM_EPS
        && p[1] <= a[1].max(b[1]) + GEOM_EPS
}

fn segments_intersect(a0: [f64; 2], a1: [f64; 2], b0: [f64; 2], b1: [f64; 2]) -> bool {
    let d1 = cross2d(b0, b1, a0);
    let d2 = cross2d(b0, b1, a1);
    let d3 = cross2d(a0, a1, b0);
    let d4 = cross2d(a0, a1, b1);
    if ((d1 > GEOM_EPS && d2 < -GEOM_EPS) || (d1 < -GEOM_EPS && d2 > GEOM_EPS))
        && ((d3 > GEOM_EPS && d4 < -GEOM_EPS) || (d3 < -GEOM_EPS && d4 > GEOM_EPS))
    {
        return true;
    }
    (d1.abs() <= GEOM_EPS && on_segment_bbox(a0, b0, b1))
        || (d2.abs() <= GEOM_EPS && on_segment_bbox(a1, b0, b1))
        || (d3.abs() <= GEOM_EPS && on_segment_bbox(b0, a0, a1))
        || (d4.abs() <= GEOM_EPS && on_segment_bbox(b1, a0, a1))
}

fn bbox_distance(a: [f64; 4], b: [f64; 4]) -> f64 {
    let dx = (b[0] - a[2]).max(a[0] - b[2]).max(0.0);
    let dy = (b[1] - a[3]).max(a[1] - b[3]).max(0.0);
    dx.hypot(dy)
}

// ============================================================================
// Entity Lifter: Raw Inspected / Decompiled Entities -> ConstructionIr JSON
// ============================================================================

/// Convert raw inspected or decompiled entities (`LINE`, `CIRCLE`, `ARC`,
/// `LWPOLYLINE`, `TEXT`, `MTEXT`, `POINT`) into an evaluated `ConstructionIr`
/// JSON document with stable `ent_<handle>` node IDs.
pub(super) fn lift_entities_to_ir(entities: &[Value], units: &str) -> Value {
    let mut ir = ConstructionIr::new(normalize_ir_units(units));
    let mut used_ids: HashSet<String> = HashSet::new();

    for (idx, raw) in entities.iter().enumerate() {
        let Some((layer, spec)) = lift_single_entity(raw) else {
            continue;
        };
        let handle = raw
            .get("handle")
            .or_else(|| raw.get("handle_hex"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| format!("{idx}"));
        let base_id = format!("ent_{handle}");
        let mut node_id = base_id.clone();
        let mut suffix = 1usize;
        while !used_ids.insert(node_id.clone()) {
            node_id = format!("{base_id}_{suffix}");
            suffix += 1;
        }
        let node = IrNodeSpec {
            id: node_id.clone(),
            kind: IrNodeKind::Primitive,
            layer,
            depends_on: Vec::new(),
            protected: false,
            spec,
        };
        // Only keep nodes whose lifted primitive passes geometric validation.
        if eval_primitive_node(&node, &ir.params).is_ok() {
            ir.nodes.insert(node_id, node);
        }
    }

    if !ir.nodes.is_empty() && ir.evaluate_all().is_err() {
        ir.revision = 1;
    }
    ir.to_json()
}

fn lift_single_entity(raw: &Value) -> Option<(Option<String>, Value)> {
    let obj = raw.as_object()?;
    let ty = obj.get("type").and_then(Value::as_str)?.trim().to_ascii_uppercase();
    let layer = obj
        .get("layer")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    let spec = match ty.as_str() {
        "LINE" => {
            let from = obj.get("from").or_else(|| obj.get("start")).and_then(read_json_xy)?;
            let to = obj.get("to").or_else(|| obj.get("end")).and_then(read_json_xy)?;
            json!({ "type": "line", "from": from, "to": to })
        }
        "CIRCLE" => {
            let center = obj.get("center").and_then(read_json_xy)?;
            let radius = obj.get("radius").and_then(Value::as_f64)?;
            json!({ "type": "circle", "center": center, "radius": radius })
        }
        "ARC" => {
            let center = obj.get("center").and_then(read_json_xy)?;
            let radius = obj.get("radius").and_then(Value::as_f64)?;
            let s = obj
                .get("start_deg")
                .or_else(|| obj.get("start_angle"))
                .and_then(Value::as_f64)?;
            let e = obj
                .get("end_deg")
                .or_else(|| obj.get("end_angle"))
                .and_then(Value::as_f64)?;
            json!({ "type": "arc", "center": center, "radius": radius, "start_deg": s, "end_deg": e })
        }
        "LWPOLYLINE" | "POLYLINE" => {
            let raw_pts = obj.get("points").or_else(|| obj.get("vertices")).and_then(Value::as_array)?;
            let pts: Vec<[f64; 2]> = raw_pts.iter().filter_map(read_json_xy).collect();
            if pts.len() < 2 {
                return None;
            }
            let closed = obj.get("closed").and_then(Value::as_bool).unwrap_or(false);
            let mut spec = json!({ "type": "polyline", "points": pts, "closed": closed });
            if let Some(bulges) = obj.get("bulges").and_then(Value::as_array) {
                if bulges.len() == pts.len() {
                    spec["bulges"] = json!(bulges);
                }
            }
            spec
        }
        "TEXT" => {
            let at = obj
                .get("at")
                .and_then(read_json_xy)
                .or_else(|| {
                    let b = obj.get("bbox").and_then(Value::as_array)?;
                    if b.len() >= 2 {
                        Some([b[0].as_f64()?, b[1].as_f64()?])
                    } else {
                        None
                    }
                })?;
            let value = obj.get("value").or_else(|| obj.get("text")).and_then(Value::as_str)?;
            let height = obj.get("height").and_then(Value::as_f64).filter(|h| *h > 0.0).unwrap_or(2.5);
            let rot = obj
                .get("rotation_deg")
                .or_else(|| obj.get("rotation"))
                .and_then(Value::as_f64)
                .unwrap_or(0.0);
            json!({ "type": "text", "at": at, "value": value, "height": height, "rotation_deg": rot })
        }
        "MTEXT" => {
            let at = obj.get("at").and_then(read_json_xy)?;
            let value = obj.get("value").or_else(|| obj.get("text")).and_then(Value::as_str)?;
            let height = obj.get("height").and_then(Value::as_f64).filter(|h| *h > 0.0).unwrap_or(2.5);
            let width = obj.get("width").and_then(Value::as_f64).unwrap_or(0.0);
            let rot = obj
                .get("rotation_deg")
                .or_else(|| obj.get("rotation"))
                .and_then(Value::as_f64)
                .unwrap_or(0.0);
            json!({ "type": "mtext", "at": at, "value": value, "height": height, "width": width, "rotation_deg": rot })
        }
        "POINT" => {
            let at = obj.get("at").or_else(|| obj.get("center")).and_then(read_json_xy)?;
            json!({ "type": "point", "at": at })
        }
        "ELLIPSE" | "SPLINE" | "HATCH" | "WIPEOUT" | "LEADER" | "MULTILEADER" | "TABLE" => {
            let mut m = obj.clone();
            m.remove("handle");
            m.remove("handle_hex");
            m.remove("layer");
            m.insert("type".into(), json!(ty.to_ascii_lowercase()));
            Value::Object(m)
        }
        _ => return None,
    };
    Some((layer, spec))
}

// ============================================================================
// Comprehensive Unit Tests
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    fn flange_ir() -> ConstructionIr {
        let mut ir = ConstructionIr::new("mm");
        ir.params.insert("od".into(), 200.0);
        ir.params.insert("id".into(), 80.0);
        ir.params.insert("pcd".into(), 140.0);
        ir.params.insert("bolt_d".into(), 16.0);
        ir.params.insert("bolt_n".into(), 6.0);

        ir.nodes.insert(
            "outer_ring".into(),
            IrNodeSpec {
                id: "outer_ring".into(),
                kind: IrNodeKind::Primitive,
                layer: Some("OUTLINE".into()),
                depends_on: Vec::new(),
                protected: false,
                spec: json!({ "type": "circle", "center": [0, 0], "radius": "$od / 2" }),
            },
        );
        ir.nodes.insert(
            "inner_bore".into(),
            IrNodeSpec {
                id: "inner_bore".into(),
                kind: IrNodeKind::Primitive,
                layer: Some("OUTLINE".into()),
                depends_on: Vec::new(),
                protected: true,
                spec: json!({ "type": "circle", "center": [0, 0], "radius": "$id / 2" }),
            },
        );
        ir.nodes.insert(
            "bolt_proto".into(),
            IrNodeSpec {
                id: "bolt_proto".into(),
                kind: IrNodeKind::Primitive,
                layer: Some("HOLES".into()),
                depends_on: Vec::new(),
                protected: false,
                spec: json!({ "type": "circle", "center": [0, 0], "radius": "$bolt_d / 2" }),
            },
        );
        ir.nodes.insert(
            "bolt_ring".into(),
            IrNodeSpec {
                id: "bolt_ring".into(),
                kind: IrNodeKind::PolarPattern,
                layer: Some("HOLES".into()),
                depends_on: Vec::new(),
                protected: false,
                spec: json!({
                    "source_node": "bolt_proto",
                    "count": "$bolt_n",
                    "radius": "$pcd / 2",
                    "center": [0, 0],
                    "startDeg": 0
                }),
            },
        );
        ir.nodes.insert(
            "rim_clearance".into(),
            IrNodeSpec {
                id: "rim_clearance".into(),
                kind: IrNodeKind::Assert,
                layer: None,
                depends_on: Vec::new(),
                protected: false,
                spec: json!({
                    "check": "min_clearance",
                    "targets": ["outer_ring", "bolt_ring"],
                    "min": 10.0
                }),
            },
        );
        ir
    }

    #[test]
    fn eval_param_expr_arithmetic_and_functions() {
        let mut p = BTreeMap::new();
        p.insert("od".into(), 200.0);
        p.insert("bolt_r".into(), 70.0);
        p.insert("ang".into(), 60.0);

        let r = eval_param_expr(&json!("$od / 2"), &p).unwrap();
        assert!((r - 100.0).abs() < 1e-9);

        let x = eval_param_expr(&json!("$bolt_r * cos(rad($ang))"), &p).unwrap();
        assert!((x - 35.0).abs() < 1e-9);

        let complex = eval_param_expr(&json!("-(min(10, 4) + max(2, sqrt(9))) * 2 + PI"), &p).unwrap();
        assert!((complex - (-14.0 + std::f64::consts::PI)).abs() < 1e-9);

        assert!(eval_param_expr(&json!("10 / ($od - 200)"), &p).is_err());
        assert!(eval_param_expr(&json!("$missing + 1"), &p).is_err());

        let refs = extract_param_refs(&json!({
            "r": "$od / 2",
            "pt": ["$bolt_r * cos($ang)", 0],
            "label": "OD=$od"
        }));
        assert_eq!(
            refs.into_iter().collect::<Vec<_>>(),
            vec!["ang", "bolt_r", "od"]
        );
    }

    #[test]
    fn dag_toposort_and_cycle_rejection() {
        let mut ir = flange_ir();
        let report = ir.evaluate_all().unwrap();
        assert_eq!(report.revision, 1);
        assert!(!report.rolled_back);

        // Verify bolt_proto precedes bolt_ring, and both outer_ring & bolt_ring precede rim_clearance.
        let pos = |name: &str| report.dirty_nodes.iter().position(|x| x == name).unwrap();
        assert!(pos("bolt_proto") < pos("bolt_ring"));
        assert!(pos("outer_ring") < pos("rim_clearance"));
        assert!(pos("bolt_ring") < pos("rim_clearance"));

        // Introduce a cycle: A -> B -> A.
        let mut cyc = ConstructionIr::new("mm");
        cyc.nodes.insert(
            "a".into(),
            IrNodeSpec {
                id: "a".into(),
                kind: IrNodeKind::Primitive,
                layer: None,
                depends_on: vec!["b".into()],
                protected: false,
                spec: json!({ "type": "point", "at": [0, 0] }),
            },
        );
        cyc.nodes.insert(
            "b".into(),
            IrNodeSpec {
                id: "b".into(),
                kind: IrNodeKind::Primitive,
                layer: None,
                depends_on: vec!["a".into()],
                protected: false,
                spec: json!({ "type": "point", "at": [1, 0] }),
            },
        );
        let err = cyc.build_dependency_graph().unwrap_err();
        assert!(err.starts_with("COACH_IR_CYCLE:"), "got: {err}");
    }

    #[test]
    fn incremental_patch_preserves_unaffected_nodes() {
        let mut ir = flange_ir();
        ir.evaluate_all().unwrap();
        let bore_before = ir.cached_entities.get("inner_bore").cloned().unwrap();
        let outer_before = ir.cached_entities.get("outer_ring").cloned().unwrap();

        let mut upd = BTreeMap::new();
        upd.insert("bolt_n".into(), 8.0);
        let patch = ir.patch_params(&upd, false).unwrap();

        assert_eq!(patch.revision, 2);
        assert_eq!(patch.changed_roots, vec!["param:bolt_n"]);
        assert!(patch.dirty_nodes.contains(&"bolt_ring".to_owned()));
        assert!(patch.dirty_nodes.contains(&"rim_clearance".to_owned()));
        assert!(patch.preserved_nodes.contains(&"inner_bore".to_owned()));
        assert!(patch.preserved_nodes.contains(&"outer_ring".to_owned()));
        assert!(patch.preserved_nodes.contains(&"bolt_proto".to_owned()));
        assert_eq!(ir.cached_entities.get("bolt_ring").unwrap().len(), 8);
        assert_eq!(ir.cached_entities.get("inner_bore").unwrap(), &bore_before);
        assert_eq!(ir.cached_entities.get("outer_ring").unwrap(), &outer_before);
    }

    #[test]
    fn protected_node_guard_and_rollback() {
        let mut ir = flange_ir();
        ir.evaluate_all().unwrap();
        let rev_before = ir.revision;

        let mut upd = BTreeMap::new();
        upd.insert("id".into(), 90.0);
        let err = ir.patch_params(&upd, false).unwrap_err();
        assert!(err.contains("COACH_IR_PROTECTED_VIOLATION"), "got: {err}");
        assert!(err.contains("inner_bore"), "got: {err}");
        assert!(err.contains("param:id -> inner_bore"), "got: {err}");
        // Verify atomic rollback of params & revision!
        assert_eq!(ir.revision, rev_before);
        assert_eq!(ir.params.get("id"), Some(&80.0));

        // Explicit override succeeds.
        let ok = ir.patch_params(&upd, true).unwrap();
        assert_eq!(ok.revision, rev_before + 1);
        assert_eq!(ir.params.get("id"), Some(&90.0));
        assert_eq!(ir.cached_entities["inner_bore"][0]["radius"], json!(45.0));
    }

    #[test]
    fn assert_failure_triggers_transactional_rollback() {
        let mut ir = flange_ir();
        ir.evaluate_all().unwrap();
        // Currently od=200 (R=100), pcd=140 (r=70), bolt_d=16 (r=8) -> rim margin = 100 - 78 = 22mm >= 10mm.
        // Shrink od to 170 (R=85) -> rim margin = 85 - 78 = 7mm < 10mm -> must fail & roll back!
        let mut bad = BTreeMap::new();
        bad.insert("od".into(), 170.0);
        let err = ir.patch_params(&bad, false).unwrap_err();
        assert!(err.contains("COACH_IR_ASSERT_FAILED"), "got: {err}");
        assert!(err.contains("rim_clearance"), "got: {err}");
        // Full rollback verified:
        assert_eq!(ir.revision, 1);
        assert_eq!(ir.params.get("od"), Some(&200.0));
        assert_eq!(ir.cached_entities["outer_ring"][0]["radius"], json!(100.0));
    }

    #[test]
    fn linear_pattern_and_flatten_draw_spec() {
        let mut ir = ConstructionIr::new("mm");
        ir.params.insert("sx".into(), 25.0);
        ir.params.insert("sy".into(), 15.0);
        ir.nodes.insert(
            "slot".into(),
            IrNodeSpec {
                id: "slot".into(),
                kind: IrNodeKind::Primitive,
                layer: Some("SLOTS".into()),
                depends_on: Vec::new(),
                protected: false,
                spec: json!({ "type": "rect", "x": 0, "y": 0, "w": 10, "h": 5 }),
            },
        );
        ir.nodes.insert(
            "grid".into(),
            IrNodeSpec {
                id: "grid".into(),
                kind: IrNodeKind::LinearPattern,
                layer: Some("SLOTS".into()),
                depends_on: Vec::new(),
                protected: false,
                spec: json!({ "source_node": "slot", "countX": 3, "countY": 2, "dx": "$sx", "dy": "$sy" }),
            },
        );
        ir.evaluate_all().unwrap();
        assert_eq!(ir.cached_entities["grid"].len(), 6);
        let last_pts = ir.cached_entities["grid"][5]["points"].as_array().unwrap();
        // (ix=2, iy=1) -> shifted by (50, 15)
        assert_eq!(last_pts[0], json!([50.0, 15.0]));

        let spec = ir.flatten_draw_spec();
        assert_eq!(spec["units"], json!("mm"));
        assert_eq!(spec["entities"].as_array().unwrap().len(), 7);
        assert_eq!(spec["layers"], json!([{ "name": "SLOTS", "color": 7 }]));
    }

    #[test]
    fn json_round_trip_and_lift_entities() {
        let mut ir = flange_ir();
        ir.evaluate_all().unwrap();
        let val = ir.to_json();
        let restored = ConstructionIr::from_json(&val).unwrap();
        assert_eq!(restored.revision, ir.revision);
        assert_eq!(restored.nodes.len(), ir.nodes.len());
        assert_eq!(restored.flatten_draw_spec(), ir.flatten_draw_spec());

        let inspect = restored.inspect_json();
        assert_eq!(inspect["feature_count"], json!(5));
        assert!(inspect["edge_count"].as_u64().unwrap() >= 6);

        let raw_entities = vec![
            json!({ "handle": "A1", "type": "LINE", "layer": "WALL", "start": [0, 0], "end": [100, 0] }),
            json!({ "handle": "B2", "type": "CIRCLE", "layer": "HOLE", "center": [50, 20], "radius": 8.0 }),
            json!({ "handle": "C3", "type": "TEXT", "layer": "ANNO", "at": [10, 10], "text": "FLANGE", "height": 5.0 }),
        ];
        let lifted_val = lift_entities_to_ir(&raw_entities, "mm");
        let lifted = ConstructionIr::from_json(&lifted_val).unwrap();
        assert!(lifted.nodes.contains_key("ent_A1"));
        assert!(lifted.nodes.contains_key("ent_B2"));
        assert!(lifted.nodes.contains_key("ent_C3"));
        assert_eq!(lifted.flatten_draw_spec()["entities"].as_array().unwrap().len(), 3);
    }

    #[test]
    fn patch_node_add_remove_and_sketch_asserts() {
        let mut ir = flange_ir();
        ir.evaluate_all().unwrap();

        // Patch unprotected node outer_ring directly.
        let new_outer = IrNodeSpec {
            id: "outer_ring".into(),
            kind: IrNodeKind::Primitive,
            layer: Some("OUTLINE".into()),
            depends_on: Vec::new(),
            protected: false,
            spec: json!({ "type": "circle", "center": [0, 0], "radius": "$od / 2 + 5" }),
        };
        let p = ir.patch_node("outer_ring", new_outer, false).unwrap();
        assert_eq!(p.revision, 2);
        assert_eq!(ir.cached_entities["outer_ring"][0]["radius"], json!(105.0));

        // Add & remove a label node.
        let label = IrNodeSpec {
            id: "title_label".into(),
            kind: IrNodeKind::Primitive,
            layer: Some("ANNO".into()),
            depends_on: Vec::new(),
            protected: false,
            spec: json!({ "type": "text", "at": [0, -120], "value": "OD=$od R=${$od / 2}", "height": 5.0 }),
        };
        ir.add_node(label).unwrap();
        assert_eq!(ir.cached_entities["title_label"][0]["value"], json!("OD=200 R=100"));

        // Cannot remove bolt_proto while bolt_ring depends on it.
        let err = ir.remove_node("bolt_proto", false).unwrap_err();
        assert!(err.contains("COACH_IR_HAS_DEPENDENTS"), "got: {err}");

        // Removing leaf title_label succeeds.
        ir.remove_node("title_label", false).unwrap();
        assert!(!ir.nodes.contains_key("title_label"));
    }

    #[test]
    fn dimensions_arc_rotation_and_segment_clearance() {
        let mut ir = ConstructionIr::new("mm");
        ir.params.insert("len".into(), 100.0);
        ir.params.insert("gap".into(), 12.0);
        ir.params.insert("rad".into(), 20.0);

        ir.nodes.insert(
            "rail_a".into(),
            IrNodeSpec {
                id: "rail_a".into(),
                kind: IrNodeKind::Primitive,
                layer: Some("FRAME".into()),
                depends_on: Vec::new(),
                protected: false,
                spec: json!({ "type": "line", "from": [0, 0], "to": ["$len", 0] }),
            },
        );
        ir.nodes.insert(
            "rail_b".into(),
            IrNodeSpec {
                id: "rail_b".into(),
                kind: IrNodeKind::Primitive,
                layer: Some("FRAME".into()),
                depends_on: Vec::new(),
                protected: false,
                spec: json!({ "type": "line", "from": [0, "$gap"], "to": ["$len", "$gap"] }),
            },
        );
        ir.nodes.insert(
            "dim_len".into(),
            IrNodeSpec {
                id: "dim_len".into(),
                kind: IrNodeKind::Primitive,
                layer: Some("DIM".into()),
                depends_on: vec!["rail_a".into()],
                protected: false,
                spec: json!({ "type": "linearDim", "from": [0, 0], "to": ["$len", 0], "offset": -15 }),
            },
        );
        ir.nodes.insert(
            "dim_dia".into(),
            IrNodeSpec {
                id: "dim_dia".into(),
                kind: IrNodeKind::Primitive,
                layer: Some("DIM".into()),
                depends_on: Vec::new(),
                protected: false,
                spec: json!({ "type": "diameterDim", "center": [50, 50], "radius": "$rad", "angle_deg": 0 }),
            },
        );
        ir.nodes.insert(
            "arc_proto".into(),
            IrNodeSpec {
                id: "arc_proto".into(),
                kind: IrNodeKind::Primitive,
                layer: Some("ARC".into()),
                depends_on: Vec::new(),
                protected: false,
                spec: json!({ "type": "arc", "center": [0, 0], "radius": "$rad", "start_deg": 0, "end_deg": 45 }),
            },
        );
        ir.nodes.insert(
            "arc_pat".into(),
            IrNodeSpec {
                id: "arc_pat".into(),
                kind: IrNodeKind::PolarPattern,
                layer: Some("ARC".into()),
                depends_on: Vec::new(),
                protected: false,
                spec: json!({ "source_node": "arc_proto", "count": 4, "radius": 0, "rotate": true }),
            },
        );
        ir.nodes.insert(
            "rail_clr".into(),
            IrNodeSpec {
                id: "rail_clr".into(),
                kind: IrNodeKind::Assert,
                layer: None,
                depends_on: Vec::new(),
                protected: false,
                spec: json!({ "check": "min_clearance", "targets": ["rail_a", "rail_b"], "min": 10.0 }),
            },
        );

        ir.evaluate_all().unwrap();
        assert_eq!(ir.cached_entities["dim_len"][0]["mode"], json!("linear"));
        assert_eq!(ir.cached_entities["dim_len"][0]["axis"], json!("x"));
        assert_eq!(ir.cached_entities["dim_dia"][0]["mode"], json!("diameter"));
        assert_eq!(ir.cached_entities["dim_dia"][0]["to"], json!([70.0, 50.0]));
        assert_eq!(ir.cached_entities["arc_pat"].len(), 4);
        assert_eq!(ir.cached_entities["arc_pat"][1]["start_deg"], json!(90.0));
        assert_eq!(ir.cached_entities["arc_pat"][1]["end_deg"], json!(135.0));

        // Shrink gap below 10mm -> segment clearance assert rolls back!
        let mut bad = BTreeMap::new();
        bad.insert("gap".into(), 5.0);
        let err = ir.patch_params(&bad, false).unwrap_err();
        assert!(err.contains("COACH_IR_ASSERT_FAILED"), "got: {err}");
        assert_eq!(ir.params["gap"], 12.0);
    }
}
