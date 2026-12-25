//! Embedded pure-Rust read-only AutoLISP DXF-group-code sandbox.
//!
//! Executes community `.lsp` takeoff and audit scripts safely with:
//! - **Zero I/O**: no filesystem, network, subprocess, or document-mutating primitives.
//! - **Guaranteed termination**: hard step budget (`max_eval_steps = 100_000`) & recursion cap.
//! - **AutoCAD DXF group-code bridge**: `ssget`, `sslength`, `ssname`, `entget`, `assoc`,
//!   `tblsearch`, `getvar`, plus core AutoLISP list/math/string/control forms (`setq`, `defun`,
//!   `if`, `cond`, `progn`, `while`, `foreach`, `mapcar`, `distance`, `strcat`, `itoa`, `rtos`, ...).

use std::collections::BTreeMap;
use std::fmt;

use acadrust::{CadDocument, EntityType};
use serde::{Deserialize, Serialize};

/// Sandbox execution limits.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct LispConfig {
    pub max_eval_steps: usize,
    pub max_call_depth: usize,
}

impl Default for LispConfig {
    fn default() -> Self {
        Self {
            max_eval_steps: 100_000,
            max_call_depth: 128,
        }
    }
}

/// Errors returned by the AutoLISP parser or evaluator.
#[derive(Debug, Clone, PartialEq)]
pub enum LispError {
    ParseError(String),
    StepBudgetExceeded(usize),
    CallDepthExceeded(usize),
    MemoryLimitExceeded(usize),
    ArithmeticOverflow(&'static str),
    TypeError(String),
    ArityError(String),
    UndefinedFunction(String),
    DivisionByZero,
    ForbiddenOperation(String),
}

impl fmt::Display for LispError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ParseError(m) => write!(f, "AutoLISP parse error: {m}"),
            Self::StepBudgetExceeded(n) => {
                write!(f, "AutoLISP step budget exceeded (limit={n} steps)")
            }
            Self::CallDepthExceeded(n) => {
                write!(f, "AutoLISP recursion depth exceeded (limit={n})")
            }
            Self::MemoryLimitExceeded(n) => {
                write!(f, "AutoLISP memory/allocation limit exceeded (limit={n})")
            }
            Self::ArithmeticOverflow(op) => {
                write!(f, "AutoLISP integer arithmetic overflow in {op}")
            }
            Self::TypeError(m) => write!(f, "AutoLISP type error: {m}"),
            Self::ArityError(m) => write!(f, "AutoLISP arity error: {m}"),
            Self::UndefinedFunction(name) => write!(f, "undefined AutoLISP function: {name}"),
            Self::DivisionByZero => write!(f, "AutoLISP division by zero"),
            Self::ForbiddenOperation(op) => {
                write!(f, "forbidden I/O or mutating operation in read-only sandbox: {op}")
            }
        }
    }
}

impl std::error::Error for LispError {}

/// Hard nesting cap for S-expression and `ssget` filter parsers to prevent stack overflow.
const MAX_PARSE_DEPTH: usize = 256;
/// Hard per-string byte cap (1 MiB) to stop exponential `(strcat s s)` bombs.
const MAX_STRING_BYTES: usize = 1_048_576;
/// Hard cumulative heap byte budget per AutoLISP evaluation (16 MiB).
const MAX_TOTAL_ALLOC_BYTES: usize = 16 * 1024 * 1024;
/// Hard cumulative cons/tree node allocation budget per AutoLISP evaluation.
const MAX_CONS_NODES: usize = 200_000;

/// Runtime value in the AutoLISP sandbox.
pub enum LispValue {
    Nil,
    Bool(bool),
    Int(i64),
    Real(f64),
    Str(String),
    Symbol(String),
    Cons(Box<LispValue>, Box<LispValue>),
    EntityName(usize),
    SelectionSet(Vec<usize>),
    Lambda {
        params: Vec<String>,
        locals: Vec<String>,
        body: Vec<LispValue>,
    },
}

impl Drop for LispValue {
    fn drop(&mut self) {
        match self {
            LispValue::Cons(head, tail)
                if matches!(&**head, LispValue::Nil) && matches!(&**tail, LispValue::Nil) =>
            {
                return;
            }
            LispValue::Lambda { body, .. } if body.is_empty() => return,
            LispValue::Cons(_, _) | LispValue::Lambda { .. } => {}
            _ => return,
        }
        let root = std::mem::replace(self, LispValue::Nil);
        let mut stack = vec![root];
        while let Some(mut node) = stack.pop() {
            match node {
                LispValue::Cons(ref mut head, ref mut tail) => {
                    let h = std::mem::replace(&mut **head, LispValue::Nil);
                    let t = std::mem::replace(&mut **tail, LispValue::Nil);
                    if matches!(h, LispValue::Cons(_, _) | LispValue::Lambda { .. }) {
                        stack.push(h);
                    }
                    if matches!(t, LispValue::Cons(_, _) | LispValue::Lambda { .. }) {
                        stack.push(t);
                    }
                }
                LispValue::Lambda { ref mut body, .. } => {
                    for item in body.drain(..) {
                        if matches!(item, LispValue::Cons(_, _) | LispValue::Lambda { .. }) {
                            stack.push(item);
                        }
                    }
                }
                _ => {}
            }
        }
    }
}

impl Clone for LispValue {
    fn clone(&self) -> Self {
        enum Task<'a> {
            Visit(&'a LispValue),
            BuildCons,
            BuildLambda {
                params: Vec<String>,
                locals: Vec<String>,
                body_len: usize,
            },
        }

        match self {
            Self::Nil => return Self::Nil,
            Self::Bool(b) => return Self::Bool(*b),
            Self::Int(i) => return Self::Int(*i),
            Self::Real(r) => return Self::Real(*r),
            Self::Str(s) => return Self::Str(s.clone()),
            Self::Symbol(s) => return Self::Symbol(s.clone()),
            Self::EntityName(e) => return Self::EntityName(*e),
            Self::SelectionSet(s) => return Self::SelectionSet(s.clone()),
            Self::Cons(_, _) | Self::Lambda { .. } => {}
        }

        let mut tasks = vec![Task::Visit(self)];
        let mut results: Vec<LispValue> = Vec::new();

        while let Some(task) = tasks.pop() {
            match task {
                Task::Visit(val) => match val {
                    Self::Nil => results.push(Self::Nil),
                    Self::Bool(b) => results.push(Self::Bool(*b)),
                    Self::Int(i) => results.push(Self::Int(*i)),
                    Self::Real(r) => results.push(Self::Real(*r)),
                    Self::Str(s) => results.push(Self::Str(s.clone())),
                    Self::Symbol(s) => results.push(Self::Symbol(s.clone())),
                    Self::EntityName(e) => results.push(Self::EntityName(*e)),
                    Self::SelectionSet(s) => results.push(Self::SelectionSet(s.clone())),
                    Self::Cons(a, b) => {
                        tasks.push(Task::BuildCons);
                        tasks.push(Task::Visit(b));
                        tasks.push(Task::Visit(a));
                    }
                    Self::Lambda { params, locals, body } => {
                        tasks.push(Task::BuildLambda {
                            params: params.clone(),
                            locals: locals.clone(),
                            body_len: body.len(),
                        });
                        for item in body.iter().rev() {
                            tasks.push(Task::Visit(item));
                        }
                    }
                },
                Task::BuildCons => {
                    let tail = results.pop().unwrap_or(Self::Nil);
                    let head = results.pop().unwrap_or(Self::Nil);
                    results.push(Self::Cons(Box::new(head), Box::new(tail)));
                }
                Task::BuildLambda {
                    params,
                    locals,
                    body_len,
                } => {
                    let start = results.len() - body_len;
                    let body = results.drain(start..).collect();
                    results.push(Self::Lambda {
                        params,
                        locals,
                        body,
                    });
                }
            }
        }

        results.pop().unwrap_or(Self::Nil)
    }
}

impl PartialEq for LispValue {
    fn eq(&self, other: &Self) -> bool {
        let mut stack = vec![(self, other)];
        while let Some((a, b)) = stack.pop() {
            match (a, b) {
                (Self::Nil, Self::Nil) => {}
                (Self::Bool(x), Self::Bool(y)) => {
                    if x != y {
                        return false;
                    }
                }
                (Self::Int(x), Self::Int(y)) => {
                    if x != y {
                        return false;
                    }
                }
                (Self::Real(x), Self::Real(y)) => {
                    if x != y {
                        return false;
                    }
                }
                (Self::Str(x), Self::Str(y)) => {
                    if x != y {
                        return false;
                    }
                }
                (Self::Symbol(x), Self::Symbol(y)) => {
                    if x != y {
                        return false;
                    }
                }
                (Self::EntityName(x), Self::EntityName(y)) => {
                    if x != y {
                        return false;
                    }
                }
                (Self::SelectionSet(x), Self::SelectionSet(y)) => {
                    if x != y {
                        return false;
                    }
                }
                (Self::Cons(a1, a2), Self::Cons(b1, b2)) => {
                    stack.push((a2, b2));
                    stack.push((a1, b1));
                }
                (
                    Self::Lambda {
                        params: p1,
                        locals: l1,
                        body: b1,
                    },
                    Self::Lambda {
                        params: p2,
                        locals: l2,
                        body: b2,
                    },
                ) => {
                    if p1 != p2 || l1 != l2 || b1.len() != b2.len() {
                        return false;
                    }
                    for (x, y) in b1.iter().zip(b2.iter()).rev() {
                        stack.push((x, y));
                    }
                }
                _ => return false,
            }
        }
        true
    }
}

impl fmt::Debug for LispValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        enum Task<'a> {
            Val(&'a LispValue),
            Lit(&'static str),
        }
        let mut stack = vec![Task::Val(self)];
        while let Some(task) = stack.pop() {
            match task {
                Task::Lit(s) => f.write_str(s)?,
                Task::Val(v) => match v {
                    Self::Nil => f.write_str("Nil")?,
                    Self::Bool(b) => write!(f, "Bool({b})")?,
                    Self::Int(i) => write!(f, "Int({i})")?,
                    Self::Real(r) => write!(f, "Real({r:?})")?,
                    Self::Str(s) => write!(f, "Str({s:?})")?,
                    Self::Symbol(s) => write!(f, "Symbol({s:?})")?,
                    Self::EntityName(e) => write!(f, "EntityName({e})")?,
                    Self::SelectionSet(ids) => write!(f, "SelectionSet({ids:?})")?,
                    Self::Cons(a, b) => {
                        f.write_str("Cons(")?;
                        stack.push(Task::Lit(")"));
                        stack.push(Task::Val(b));
                        stack.push(Task::Lit(", "));
                        stack.push(Task::Val(a));
                    }
                    Self::Lambda {
                        params,
                        locals,
                        body,
                    } => {
                        write!(
                            f,
                            "Lambda {{ params: {params:?}, locals: {locals:?}, body: ["
                        )?;
                        stack.push(Task::Lit("] }"));
                        for (idx, item) in body.iter().enumerate().rev() {
                            stack.push(Task::Val(item));
                            if idx > 0 {
                                stack.push(Task::Lit(", "));
                            }
                        }
                    }
                },
            }
        }
        Ok(())
    }
}

impl fmt::Display for LispValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        enum Task<'a> {
            Val(&'a LispValue),
            Lit(&'static str),
        }
        let mut stack = vec![Task::Val(self)];
        while let Some(task) = stack.pop() {
            match task {
                Task::Lit(s) => f.write_str(s)?,
                Task::Val(v) => match v {
                    Self::Nil | Self::Bool(false) => f.write_str("nil")?,
                    Self::Bool(true) => f.write_str("T")?,
                    Self::Int(i) => write!(f, "{i}")?,
                    Self::Real(r) => write!(f, "{r}")?,
                    Self::Str(s) => write!(f, "{s:?}")?,
                    Self::Symbol(s) => f.write_str(s)?,
                    Self::EntityName(e) => write!(f, "<Entity:{e}>")?,
                    Self::SelectionSet(ids) => write!(f, "<SelectionSet:{}>", ids.len())?,
                    Self::Lambda { params, .. } => write!(f, "<Lambda:{params:?}>")?,
                    Self::Cons(_, _) => {
                        let mut items = Vec::new();
                        let mut cur = v;
                        let tail = loop {
                            match cur {
                                Self::Cons(h, t) => {
                                    items.push(h.as_ref());
                                    cur = t.as_ref();
                                }
                                other => break other,
                            }
                        };
                        f.write_str("(")?;
                        stack.push(Task::Lit(")"));
                        if !matches!(tail, Self::Nil) {
                            stack.push(Task::Val(tail));
                            stack.push(Task::Lit(" . "));
                        }
                        for (idx, item) in items.iter().enumerate().rev() {
                            stack.push(Task::Val(item));
                            if idx > 0 {
                                stack.push(Task::Lit(" "));
                            }
                        }
                    }
                },
            }
        }
        Ok(())
    }
}

impl LispValue {
    pub fn is_truthy(&self) -> bool {
        !matches!(self, Self::Nil | Self::Bool(false))
    }

    pub fn from_vec(items: Vec<LispValue>) -> Self {
        let mut acc = LispValue::Nil;
        for item in items.into_iter().rev() {
            acc = LispValue::Cons(Box::new(item), Box::new(acc));
        }
        acc
    }

    pub fn dotted(a: LispValue, b: LispValue) -> Self {
        LispValue::Cons(Box::new(a), Box::new(b))
    }

    pub fn to_vec(&self) -> Result<Vec<LispValue>, LispError> {
        let mut out = Vec::new();
        let mut cur = self;
        loop {
            match cur {
                LispValue::Nil => return Ok(out),
                LispValue::Cons(head, tail) => {
                    out.push((**head).clone());
                    cur = tail;
                }
                other => {
                    return Err(LispError::TypeError(format!(
                        "expected proper list, found improper tail {other:?}"
                    )))
                }
            }
        }
    }

    pub fn as_f64(&self) -> Result<f64, LispError> {
        match self {
            LispValue::Int(i) => Ok(*i as f64),
            LispValue::Real(r) => Ok(*r),
            other => Err(LispError::TypeError(format!(
                "expected number, got {other:?}"
            ))),
        }
    }

    pub fn as_i64(&self) -> Result<i64, LispError> {
        match self {
            LispValue::Int(i) => Ok(*i),
            LispValue::Real(r) => Ok(*r as i64),
            other => Err(LispError::TypeError(format!(
                "expected integer, got {other:?}"
            ))),
        }
    }

    pub fn as_str(&self) -> Result<&str, LispError> {
        match self {
            LispValue::Str(s) => Ok(s.as_str()),
            other => Err(LispError::TypeError(format!(
                "expected string, got {other:?}"
            ))),
        }
    }

    /// Convert a [`LispValue`] into a JSON representation for structured downstream consumption.
    pub fn to_json(&self) -> serde_json::Value {
        enum Task<'a> {
            Visit(&'a LispValue),
            BuildArray(usize),
        }
        let mut tasks = vec![Task::Visit(self)];
        let mut results: Vec<serde_json::Value> = Vec::new();
        while let Some(task) = tasks.pop() {
            match task {
                Task::Visit(v) => match v {
                    LispValue::Nil => results.push(serde_json::Value::Null),
                    LispValue::Bool(b) => results.push(serde_json::Value::Bool(*b)),
                    LispValue::Int(i) => results.push(serde_json::json!(i)),
                    LispValue::Real(r) => results.push(serde_json::json!(r)),
                    LispValue::Str(s) => results.push(serde_json::json!(s)),
                    LispValue::Symbol(s) => results.push(serde_json::json!(s)),
                    LispValue::EntityName(idx) => {
                        results.push(serde_json::json!({ "ename_index": idx }))
                    }
                    LispValue::SelectionSet(ids) => {
                        results.push(serde_json::json!({ "selection_set": ids }))
                    }
                    LispValue::Lambda { params, .. } => {
                        results.push(serde_json::json!({ "lambda_params": params }))
                    }
                    LispValue::Cons(a, b) => {
                        let mut elems = Vec::new();
                        let mut cur = v;
                        let mut is_proper = false;
                        loop {
                            match cur {
                                LispValue::Cons(h, t) => {
                                    elems.push(h.as_ref());
                                    cur = t.as_ref();
                                }
                                LispValue::Nil => {
                                    is_proper = true;
                                    break;
                                }
                                _ => break,
                            }
                        }
                        if is_proper {
                            tasks.push(Task::BuildArray(elems.len()));
                            for elem in elems.into_iter().rev() {
                                tasks.push(Task::Visit(elem));
                            }
                        } else {
                            tasks.push(Task::BuildArray(2));
                            tasks.push(Task::Visit(b));
                            tasks.push(Task::Visit(a));
                        }
                    }
                },
                Task::BuildArray(len) => {
                    let start = results.len() - len;
                    let arr = results.drain(start..).collect();
                    results.push(serde_json::Value::Array(arr));
                }
            }
        }
        results.pop().unwrap_or(serde_json::Value::Null)
    }
}

/// Evaluation summary returned by [`eval_autolisp`].
#[derive(Debug, Clone)]
pub struct LispEvalReport {
    pub value: LispValue,
    pub steps_used: usize,
}

/// Read-only AutoLISP sandbox bound to a `&CadDocument`.
pub struct LispSandbox<'a> {
    doc: &'a CadDocument,
    entities: Vec<&'a EntityType>,
    config: LispConfig,
    globals: BTreeMap<String, LispValue>,
    functions: BTreeMap<String, LispValue>,
    dynamic_frames: Vec<BTreeMap<String, LispValue>>,
    steps_used: usize,
    call_depth: usize,
    alloc_bytes: usize,
    cons_nodes_allocated: usize,
}

/// Convenience helper: evaluate an AutoLISP program with default step budget (`100_000`).
pub fn eval_autolisp(doc: &CadDocument, code: &str) -> Result<LispEvalReport, LispError> {
    eval_autolisp_with_config(doc, code, LispConfig::default())
}

/// Evaluate an AutoLISP program with explicit sandbox limits.
pub fn eval_autolisp_with_config(
    doc: &CadDocument,
    code: &str,
    config: LispConfig,
) -> Result<LispEvalReport, LispError> {
    let mut vm = LispSandbox::new(doc, config);
    let value = vm.eval_str(code)?;
    Ok(LispEvalReport {
        value,
        steps_used: vm.steps_used(),
    })
}

impl<'a> LispSandbox<'a> {
    pub fn new(doc: &'a CadDocument, config: LispConfig) -> Self {
        let entities: Vec<&'a EntityType> = doc.model_space_entities().collect();
        let mut globals = BTreeMap::new();
        globals.insert("PI".to_string(), LispValue::Real(std::f64::consts::PI));
        globals.insert("T".to_string(), LispValue::Bool(true));
        globals.insert("NIL".to_string(), LispValue::Nil);
        Self {
            doc,
            entities,
            config,
            globals,
            functions: BTreeMap::new(),
            dynamic_frames: Vec::new(),
            steps_used: 0,
            call_depth: 0,
            alloc_bytes: 0,
            cons_nodes_allocated: 0,
        }
    }

    fn charge_bytes(&mut self, bytes: usize) -> Result<(), LispError> {
        self.alloc_bytes = self.alloc_bytes.saturating_add(bytes);
        if self.alloc_bytes > MAX_TOTAL_ALLOC_BYTES {
            return Err(LispError::MemoryLimitExceeded(MAX_TOTAL_ALLOC_BYTES));
        }
        Ok(())
    }

    fn charge_cons(&mut self, nodes: usize) -> Result<(), LispError> {
        self.cons_nodes_allocated = self.cons_nodes_allocated.saturating_add(nodes);
        if self.cons_nodes_allocated > MAX_CONS_NODES {
            return Err(LispError::MemoryLimitExceeded(MAX_CONS_NODES));
        }
        Ok(())
    }

    fn charge_value_clone(&mut self, val: &LispValue) -> Result<(), LispError> {
        let rem_nodes = MAX_CONS_NODES.saturating_sub(self.cons_nodes_allocated);
        let rem_bytes = MAX_TOTAL_ALLOC_BYTES.saturating_sub(self.alloc_bytes);
        let (nodes, bytes) = value_footprint_capped(
            val,
            rem_nodes.saturating_add(1),
            rem_bytes.saturating_add(1),
        );
        if nodes > rem_nodes {
            return Err(LispError::MemoryLimitExceeded(MAX_CONS_NODES));
        }
        if bytes > rem_bytes {
            return Err(LispError::MemoryLimitExceeded(MAX_TOTAL_ALLOC_BYTES));
        }
        if nodes > 0 {
            self.charge_cons(nodes)?;
        }
        if bytes > 0 {
            self.charge_bytes(bytes)?;
        }
        Ok(())
    }

    fn clone_value_charged(&mut self, val: &LispValue) -> Result<LispValue, LispError> {
        self.charge_value_clone(val)?;
        Ok(val.clone())
    }

    pub fn steps_used(&self) -> usize {
        self.steps_used
    }

    pub fn eval_str(&mut self, source: &str) -> Result<LispValue, LispError> {
        let exprs = parse_program(source)?;
        let mut last = LispValue::Nil;
        let mut env = BTreeMap::new();
        let len = exprs.len();
        for (idx, expr) in exprs.iter().enumerate() {
            let need_value = idx + 1 == len;
            last = self.eval_with_mode(expr, &mut env, need_value)?;
        }
        Ok(last)
    }

    fn tick(&mut self) -> Result<(), LispError> {
        self.steps_used += 1;
        if self.steps_used > self.config.max_eval_steps {
            return Err(LispError::StepBudgetExceeded(self.config.max_eval_steps));
        }
        Ok(())
    }

    fn lookup_var(
        &mut self,
        name: &str,
        locals: &BTreeMap<String, LispValue>,
    ) -> Result<LispValue, LispError> {
        if name == "NIL" {
            return Ok(LispValue::Nil);
        }
        if name == "T" {
            return Ok(LispValue::Bool(true));
        }
        if let Some(v) = locals.get(name) {
            return self.clone_value_charged(v);
        }
        for frame in self.dynamic_frames.iter().rev() {
            if let Some(v) = frame.get(name) {
                let rem_nodes = MAX_CONS_NODES.saturating_sub(self.cons_nodes_allocated);
                let rem_bytes = MAX_TOTAL_ALLOC_BYTES.saturating_sub(self.alloc_bytes);
                let (nodes, bytes) = value_footprint_capped(
                    v,
                    rem_nodes.saturating_add(1),
                    rem_bytes.saturating_add(1),
                );
                if nodes > rem_nodes {
                    return Err(LispError::MemoryLimitExceeded(MAX_CONS_NODES));
                }
                if bytes > rem_bytes {
                    return Err(LispError::MemoryLimitExceeded(MAX_TOTAL_ALLOC_BYTES));
                }
                let cloned = v.clone();
                if nodes > 0 {
                    self.charge_cons(nodes)?;
                }
                if bytes > 0 {
                    self.charge_bytes(bytes)?;
                }
                return Ok(cloned);
            }
        }
        if let Some(v) = self.globals.get(name) {
            let rem_nodes = MAX_CONS_NODES.saturating_sub(self.cons_nodes_allocated);
            let rem_bytes = MAX_TOTAL_ALLOC_BYTES.saturating_sub(self.alloc_bytes);
            let (nodes, bytes) = value_footprint_capped(
                v,
                rem_nodes.saturating_add(1),
                rem_bytes.saturating_add(1),
            );
            if nodes > rem_nodes {
                return Err(LispError::MemoryLimitExceeded(MAX_CONS_NODES));
            }
            if bytes > rem_bytes {
                return Err(LispError::MemoryLimitExceeded(MAX_TOTAL_ALLOC_BYTES));
            }
            let cloned = v.clone();
            if nodes > 0 {
                self.charge_cons(nodes)?;
            }
            if bytes > 0 {
                self.charge_bytes(bytes)?;
            }
            return Ok(cloned);
        }
        if let Some(f) = self.functions.get(name) {
            let rem_nodes = MAX_CONS_NODES.saturating_sub(self.cons_nodes_allocated);
            let rem_bytes = MAX_TOTAL_ALLOC_BYTES.saturating_sub(self.alloc_bytes);
            let (nodes, bytes) = value_footprint_capped(
                f,
                rem_nodes.saturating_add(1),
                rem_bytes.saturating_add(1),
            );
            if nodes > rem_nodes {
                return Err(LispError::MemoryLimitExceeded(MAX_CONS_NODES));
            }
            if bytes > rem_bytes {
                return Err(LispError::MemoryLimitExceeded(MAX_TOTAL_ALLOC_BYTES));
            }
            let cloned = f.clone();
            if nodes > 0 {
                self.charge_cons(nodes)?;
            }
            if bytes > 0 {
                self.charge_bytes(bytes)?;
            }
            return Ok(cloned);
        }
        Ok(LispValue::Nil)
    }

    fn set_var(&mut self, name: &str, val: LispValue, locals: &mut BTreeMap<String, LispValue>) {
        if locals.contains_key(name) {
            locals.insert(name.to_string(), val);
            return;
        }
        for frame in self.dynamic_frames.iter_mut().rev() {
            if frame.contains_key(name) {
                frame.insert(name.to_string(), val);
                return;
            }
        }
        self.globals.insert(name.to_string(), val);
    }

    fn take_var(&mut self, name: &str, locals: &mut BTreeMap<String, LispValue>) -> LispValue {
        if name == "NIL" {
            return LispValue::Nil;
        }
        if name == "T" {
            return LispValue::Bool(true);
        }
        if let Some(slot) = locals.get_mut(name) {
            return std::mem::replace(slot, LispValue::Nil);
        }
        for frame in self.dynamic_frames.iter_mut().rev() {
            if let Some(slot) = frame.get_mut(name) {
                return std::mem::replace(slot, LispValue::Nil);
            }
        }
        if let Some(slot) = self.globals.get_mut(name) {
            return std::mem::replace(slot, LispValue::Nil);
        }
        if let Some(f) = self.functions.get(name) {
            return f.clone();
        }
        LispValue::Nil
    }

    fn eval(
        &mut self,
        expr: &LispValue,
        locals: &mut BTreeMap<String, LispValue>,
    ) -> Result<LispValue, LispError> {
        self.eval_with_mode(expr, locals, true)
    }

    fn eval_with_mode(
        &mut self,
        expr: &LispValue,
        locals: &mut BTreeMap<String, LispValue>,
        need_value: bool,
    ) -> Result<LispValue, LispError> {
        if self.call_depth >= self.config.max_call_depth {
            return Err(LispError::CallDepthExceeded(self.config.max_call_depth));
        }
        self.call_depth += 1;
        let res = self.eval_inner(expr, locals, need_value);
        self.call_depth -= 1;
        res
    }

    fn eval_inner(
        &mut self,
        expr: &LispValue,
        locals: &mut BTreeMap<String, LispValue>,
        need_value: bool,
    ) -> Result<LispValue, LispError> {
        self.tick()?;
        match expr {
            LispValue::Nil
            | LispValue::Bool(_)
            | LispValue::Int(_)
            | LispValue::Real(_)
            | LispValue::Str(_)
            | LispValue::EntityName(_)
            | LispValue::SelectionSet(_)
            | LispValue::Lambda { .. } => self.clone_value_charged(expr),
            LispValue::Symbol(name) => self.lookup_var(name, locals),
            LispValue::Cons(_, _) => {
                let items = expr.to_vec()?;
                if items.is_empty() {
                    return Ok(LispValue::Nil);
                }
                let head = &items[0];
                let args = &items[1..];

                if let LispValue::Symbol(op) = head {
                    // Reject I/O or mutating AutoLISP functions explicitly.
                    if matches!(
                        op.as_str(),
                        "OPEN"
                            | "CLOSE"
                            | "WRITE-LINE"
                            | "WRITE-CHAR"
                            | "LOAD"
                            | "ARXLOAD"
                            | "COMMAND"
                            | "COMMAND-S"
                            | "STARTAPP"
                            | "ENTMAKE"
                            | "ENTMAKEX"
                            | "ENTMOD"
                            | "ENTDEL"
                            | "SETVAR"
                    ) {
                        return Err(LispError::ForbiddenOperation(op.clone()));
                    }

                    // Special forms
                    match op.as_str() {
                        "QUOTE" | "FUNCTION" => {
                            if args.len() != 1 {
                                return Err(LispError::ArityError(
                                    "quote/function requires 1 argument".into(),
                                ));
                            }
                            return self.clone_value_charged(&args[0]);
                        }
                        "SETQ" => {
                            if args.len() % 2 != 0 {
                                return Err(LispError::ArityError(
                                    "setq requires an even number of arguments".into(),
                                ));
                            }
                            let mut last = LispValue::Nil;
                            let pair_count = args.len() / 2;
                            for (pidx, pair) in args.chunks_exact(2).enumerate() {
                                let var = match &pair[0] {
                                    LispValue::Symbol(s) => s.clone(),
                                    other => {
                                        return Err(LispError::TypeError(format!(
                                            "setq target must be symbol, got {other:?}"
                                        )))
                                    }
                                };
                                let want_ret = need_value && pidx + 1 == pair_count;

                                // Fast-path O(1) move for `(setq var (cons head var))` so building
                                // large lists in a loop does not degrade to O(N^2) deep clones.
                                let in_place_cons_head = if !self.functions.contains_key("CONS")
                                    && var != "NIL"
                                    && var != "T"
                                {
                                    extract_self_cons_head(&pair[1], &var)
                                } else {
                                    None
                                };

                                if let Some(head_expr) = in_place_cons_head {
                                    if self.call_depth >= self.config.max_call_depth {
                                        return Err(LispError::CallDepthExceeded(
                                            self.config.max_call_depth,
                                        ));
                                    }
                                    self.call_depth += 1;
                                    let step_res = (|| {
                                        self.tick()?; // for `(cons ...)`
                                        let head_val = self.eval(&head_expr, locals)?;
                                        if self.call_depth >= self.config.max_call_depth {
                                            return Err(LispError::CallDepthExceeded(
                                                self.config.max_call_depth,
                                            ));
                                        }
                                        self.tick()?; // for `var` lookup
                                        self.charge_cons(1)?;
                                        let tail_val = self.take_var(&var, locals);
                                        Ok(LispValue::dotted(head_val, tail_val))
                                    })();
                                    self.call_depth -= 1;
                                    let combined = step_res?;
                                    if want_ret {
                                        last = self.clone_value_charged(&combined)?;
                                    }
                                    self.set_var(&var, combined, locals);
                                } else {
                                    let val = self.eval(&pair[1], locals)?;
                                    if want_ret {
                                        last = self.clone_value_charged(&val)?;
                                    }
                                    self.set_var(&var, val, locals);
                                }
                            }
                            return Ok(last);
                        }
                        "DEFUN" => {
                            if args.len() < 3 {
                                return Err(LispError::ArityError(
                                    "defun requires name, params, and body".into(),
                                ));
                            }
                            let fn_name = match &args[0] {
                                LispValue::Symbol(s) => s.clone(),
                                other => {
                                    return Err(LispError::TypeError(format!(
                                        "defun name must be symbol, got {other:?}"
                                    )))
                                }
                            };
                            let (params, fn_locals) = parse_param_spec(&args[1])?;
                            let body = args[2..].to_vec();
                            let lam = LispValue::Lambda {
                                params,
                                locals: fn_locals,
                                body,
                            };
                            self.functions.insert(fn_name.clone(), lam);
                            return Ok(LispValue::Symbol(fn_name));
                        }
                        "LAMBDA" => {
                            if args.len() < 2 {
                                return Err(LispError::ArityError(
                                    "lambda requires params and body".into(),
                                ));
                            }
                            let (params, fn_locals) = parse_param_spec(&args[0])?;
                            return Ok(LispValue::Lambda {
                                params,
                                locals: fn_locals,
                                body: args[1..].to_vec(),
                            });
                        }
                        "IF" => {
                            if args.len() < 2 || args.len() > 3 {
                                return Err(LispError::ArityError("if requires 2 or 3 arguments".into()));
                            }
                            let cond = self.eval(&args[0], locals)?;
                            if cond.is_truthy() {
                                return self.eval_with_mode(&args[1], locals, need_value);
                            } else if args.len() == 3 {
                                return self.eval_with_mode(&args[2], locals, need_value);
                            } else {
                                return Ok(LispValue::Nil);
                            }
                        }
                        "COND" => {
                            for clause in args {
                                let parts = clause.to_vec()?;
                                if parts.is_empty() {
                                    continue;
                                }
                                let test = self.eval(&parts[0], locals)?;
                                if test.is_truthy() {
                                    if parts.len() == 1 {
                                        return Ok(test);
                                    }
                                    let mut res = test;
                                    let body_parts = &parts[1..];
                                    for (idx, body_expr) in body_parts.iter().enumerate() {
                                        let want = need_value && idx + 1 == body_parts.len();
                                        res = self.eval_with_mode(body_expr, locals, want)?;
                                    }
                                    return Ok(res);
                                }
                            }
                            return Ok(LispValue::Nil);
                        }
                        "PROGN" => {
                            let mut last = LispValue::Nil;
                            for (idx, e) in args.iter().enumerate() {
                                let want = need_value && idx + 1 == args.len();
                                last = self.eval_with_mode(e, locals, want)?;
                            }
                            return Ok(last);
                        }
                        "WHILE" => {
                            if args.is_empty() {
                                return Err(LispError::ArityError("while requires condition".into()));
                            }
                            let mut last = LispValue::Nil;
                            let body = &args[1..];
                            while self.eval(&args[0], locals)?.is_truthy() {
                                for (idx, body_expr) in body.iter().enumerate() {
                                    let want = need_value && idx + 1 == body.len();
                                    last = self.eval_with_mode(body_expr, locals, want)?;
                                }
                            }
                            return Ok(last);
                        }
                        "REPEAT" => {
                            return self.eval_repeat(args, locals, need_value);
                        }
                        "FOREACH" => {
                            if args.len() < 3 {
                                return Err(LispError::ArityError(
                                    "foreach requires var, list, and body".into(),
                                ));
                            }
                            let var = match &args[0] {
                                LispValue::Symbol(s) => s.clone(),
                                other => {
                                    return Err(LispError::TypeError(format!(
                                        "foreach variable must be symbol, got {other:?}"
                                    )))
                                }
                            };
                            let list_val = self.eval(&args[1], locals)?;
                            let items = list_val.to_vec()?;
                            let prev = locals.get(&var).cloned();
                            let mut last = LispValue::Nil;
                            let body = &args[2..];
                            for item in items {
                                locals.insert(var.clone(), item);
                                for (idx, body_expr) in body.iter().enumerate() {
                                    let want = need_value && idx + 1 == body.len();
                                    last = self.eval_with_mode(body_expr, locals, want)?;
                                }
                            }
                            match prev {
                                Some(old) => {
                                    locals.insert(var, old);
                                }
                                None => {
                                    locals.remove(&var);
                                }
                            }
                            return Ok(last);
                        }
                        "AND" => {
                            for e in args {
                                if !self.eval(e, locals)?.is_truthy() {
                                    return Ok(LispValue::Nil);
                                }
                            }
                            return Ok(LispValue::Bool(true));
                        }
                        "OR" => {
                            for e in args {
                                if self.eval(e, locals)?.is_truthy() {
                                    return Ok(LispValue::Bool(true));
                                }
                            }
                            return Ok(LispValue::Nil);
                        }
                        "MAPCAR" => {
                            if args.len() < 2 {
                                return Err(LispError::ArityError(
                                    "mapcar requires function and at least one list".into(),
                                ));
                            }
                            let func_val = self.eval(&args[0], locals)?;
                            let mut lists: Vec<Vec<LispValue>> = Vec::with_capacity(args.len() - 1);
                            for a in &args[1..] {
                                let v = self.eval(a, locals)?;
                                self.charge_value_clone(&v)?;
                                lists.push(v.to_vec()?);
                            }
                            let min_len = lists.iter().map(Vec::len).min().unwrap_or(0);
                            self.charge_cons(min_len)?;
                            let mut results = Vec::with_capacity(min_len);
                            self.dynamic_frames.push(std::mem::take(locals));
                            let map_res = (|| {
                                for i in 0..min_len {
                                    let mut call_args = Vec::with_capacity(lists.len());
                                    for l in &lists {
                                        call_args.push(self.clone_value_charged(&l[i])?);
                                    }
                                    results.push(self.apply(&func_val, &call_args)?);
                                }
                                Ok(LispValue::from_vec(results))
                            })();
                            if let Some(restored) = self.dynamic_frames.pop() {
                                *locals = restored;
                            }
                            return map_res;
                        }
                        "APPLY" => {
                            if args.len() != 2 {
                                return Err(LispError::ArityError(
                                    "apply requires function and argument list".into(),
                                ));
                            }
                            let func_val = self.eval(&args[0], locals)?;
                            let arg_list = self.eval(&args[1], locals)?.to_vec()?;
                            self.dynamic_frames.push(std::mem::take(locals));
                            let apply_res = self.apply(&func_val, &arg_list);
                            if let Some(restored) = self.dynamic_frames.pop() {
                                *locals = restored;
                            }
                            return apply_res;
                        }
                        _ => {}
                    }

                    // Standard eager function call
                    let mut eval_args = Vec::with_capacity(args.len());
                    for a in args {
                        eval_args.push(self.eval(a, locals)?);
                    }
                    self.dynamic_frames.push(std::mem::take(locals));
                    let call_res = self.call_by_name(op, &eval_args);
                    if let Some(restored) = self.dynamic_frames.pop() {
                        *locals = restored;
                    }
                    return call_res;
                }

                // Head is an expression evaluating to a Lambda or Symbol
                let callee = self.eval(head, locals)?;
                let mut eval_args = Vec::with_capacity(args.len());
                for a in args {
                    eval_args.push(self.eval(a, locals)?);
                }
                self.dynamic_frames.push(std::mem::take(locals));
                let apply_res = self.apply(&callee, &eval_args);
                if let Some(restored) = self.dynamic_frames.pop() {
                    *locals = restored;
                }
                apply_res
            }
        }
    }

    #[inline(never)]
    fn eval_repeat(
        &mut self,
        args: &[LispValue],
        locals: &mut BTreeMap<String, LispValue>,
        need_value: bool,
    ) -> Result<LispValue, LispError> {
        if args.is_empty() {
            return Err(LispError::ArityError(
                "repeat requires iteration count".into(),
            ));
        }
        let count = self.eval(&args[0], locals)?.as_i64()?;
        let mut last = LispValue::Nil;
        if count > 0 {
            let body = &args[1..];
            for _ in 0..count {
                self.tick()?;
                for (idx, body_expr) in body.iter().enumerate() {
                    let want = need_value && idx + 1 == body.len();
                    last = self.eval_with_mode(body_expr, locals, want)?;
                }
            }
        }
        Ok(last)
    }

    fn apply(&mut self, callee: &LispValue, args: &[LispValue]) -> Result<LispValue, LispError> {
        match callee {
            LispValue::Symbol(name) => self.call_by_name(name, args),
            LispValue::Lambda {
                params,
                locals: fn_locals,
                body,
            } => self.call_lambda(params, fn_locals, body, args),
            // AutoLISP idiom: quoted lambda list `'(lambda (x) (* x 2))` passed to `mapcar`/`apply` (#5.14).
            LispValue::Cons(head, _)
                if matches!(head.as_ref(), LispValue::Symbol(s) if s == "LAMBDA") =>
            {
                let items = callee.to_vec()?;
                if items.len() < 3 {
                    return Err(LispError::ArityError(
                        "lambda requires params and body".into(),
                    ));
                }
                let (params, fn_locals) = parse_param_spec(&items[1])?;
                self.call_lambda(&params, &fn_locals, &items[2..], args)
            }
            other => {
                let mut preview = format!("{other:?}");
                if preview.len() > 80 {
                    let cut = preview
                        .char_indices()
                        .take_while(|(i, _)| *i <= 80)
                        .last()
                        .map(|(i, _)| i)
                        .unwrap_or(0);
                    preview.truncate(cut);
                    preview.push_str("...");
                }
                Err(LispError::TypeError(format!(
                    "value is not callable: {preview}"
                )))
            }
        }
    }

    fn call_lambda(
        &mut self,
        params: &[String],
        fn_locals: &[String],
        body: &[LispValue],
        args: &[LispValue],
    ) -> Result<LispValue, LispError> {
        if self.call_depth >= self.config.max_call_depth {
            return Err(LispError::CallDepthExceeded(self.config.max_call_depth));
        }
        self.call_depth += 1;
        let mut frame = BTreeMap::new();
        for (idx, p) in params.iter().enumerate() {
            frame.insert(
                p.clone(),
                args.get(idx).cloned().unwrap_or(LispValue::Nil),
            );
        }
        for l in fn_locals {
            frame.insert(l.clone(), LispValue::Nil);
        }
        let mut last = LispValue::Nil;
        let res = (|| {
            for (idx, e) in body.iter().enumerate() {
                let want = idx + 1 == body.len();
                last = self.eval_with_mode(e, &mut frame, want)?;
            }
            Ok(last)
        })();
        self.call_depth -= 1;
        res
    }

    fn call_by_name(&mut self, op: &str, args: &[LispValue]) -> Result<LispValue, LispError> {
        // User-defined function takes precedence if registered.
        if let Some(LispValue::Lambda {
            params,
            locals,
            body,
        }) = self.functions.get(op)
        {
            let (params, locals, body) = (params.clone(), locals.clone(), body.clone());
            return self.call_lambda(&params, &locals, &body, args);
        }

        match op {
            // ==================== CAD Read-Only Builtins ====================
            "SSGET" => self.builtin_ssget(args),
            "SSLENGTH" => {
                require_arity(op, args, 1)?;
                match &args[0] {
                    LispValue::SelectionSet(ids) => Ok(LispValue::Int(ids.len() as i64)),
                    LispValue::Nil => Ok(LispValue::Int(0)),
                    other => Err(LispError::TypeError(format!(
                        "sslength expects selection set, got {other:?}"
                    ))),
                }
            }
            "SSNAME" => {
                require_arity(op, args, 2)?;
                let idx = args[1].as_i64()?;
                if idx < 0 {
                    return Ok(LispValue::Nil);
                }
                match &args[0] {
                    LispValue::SelectionSet(ids) => Ok(ids
                        .get(idx as usize)
                        .copied()
                        .map(LispValue::EntityName)
                        .unwrap_or(LispValue::Nil)),
                    LispValue::Nil => Ok(LispValue::Nil),
                    other => Err(LispError::TypeError(format!(
                        "ssname expects selection set, got {other:?}"
                    ))),
                }
            }
            "ENTGET" => {
                require_arity(op, args, 1)?;
                match &args[0] {
                    LispValue::EntityName(idx) => {
                        if let Some(ent) = self.entities.get(*idx) {
                            Ok(entity_to_dxf_alist(ent))
                        } else {
                            Ok(LispValue::Nil)
                        }
                    }
                    LispValue::Nil => Ok(LispValue::Nil),
                    other => Err(LispError::TypeError(format!(
                        "entget expects ename, got {other:?}"
                    ))),
                }
            }
            "TBLSEARCH" => self.builtin_tblsearch(args),
            "GETVAR" => self.builtin_getvar(args),

            // ==================== List Primitives ====================
            "ASSOC" => {
                require_arity(op, args, 2)?;
                let key = &args[0];
                let items = match &args[1] {
                    LispValue::Nil => return Ok(LispValue::Nil),
                    other => other.to_vec()?,
                };
                for entry in items {
                    if let LispValue::Cons(head, _) = &entry {
                        if lisp_equal(head, key) {
                            return Ok(entry);
                        }
                    }
                }
                Ok(LispValue::Nil)
            }
            "CAR" => {
                require_arity(op, args, 1)?;
                match &args[0] {
                    LispValue::Nil => Ok(LispValue::Nil),
                    LispValue::Cons(a, _) => self.clone_value_charged(a),
                    other => Err(LispError::TypeError(format!("car expects list, got {other:?}"))),
                }
            }
            "CDR" => {
                require_arity(op, args, 1)?;
                match &args[0] {
                    LispValue::Nil => Ok(LispValue::Nil),
                    LispValue::Cons(_, b) => self.clone_value_charged(b),
                    other => Err(LispError::TypeError(format!("cdr expects list, got {other:?}"))),
                }
            }
            "CADR" => {
                require_arity(op, args, 1)?;
                let c1 = self.call_by_name("CDR", args)?;
                self.call_by_name("CAR", &[c1])
            }
            "CADDR" => {
                require_arity(op, args, 1)?;
                let c1 = self.call_by_name("CDR", args)?;
                let c2 = self.call_by_name("CDR", &[c1])?;
                self.call_by_name("CAR", &[c2])
            }
            "CAAR" => {
                require_arity(op, args, 1)?;
                let c1 = self.call_by_name("CAR", args)?;
                self.call_by_name("CAR", &[c1])
            }
            "CDAR" => {
                require_arity(op, args, 1)?;
                let c1 = self.call_by_name("CAR", args)?;
                self.call_by_name("CDR", &[c1])
            }
            "CDDR" => {
                require_arity(op, args, 1)?;
                let c1 = self.call_by_name("CDR", args)?;
                self.call_by_name("CDR", &[c1])
            }
            "NTH" => {
                require_arity(op, args, 2)?;
                let n = args[0].as_i64()?;
                if n < 0 {
                    return Ok(LispValue::Nil);
                }
                let mut cur = &args[1];
                let mut idx = 0i64;
                while let LispValue::Cons(head, tail) = cur {
                    if idx == n {
                        return self.clone_value_charged(head);
                    }
                    idx += 1;
                    cur = tail;
                }
                Ok(LispValue::Nil)
            }
            "LENGTH" => {
                require_arity(op, args, 1)?;
                let mut cur = &args[0];
                let mut len = 0i64;
                while let LispValue::Cons(_, tail) = cur {
                    len += 1;
                    cur = tail;
                }
                if !matches!(cur, LispValue::Nil) {
                    return Err(LispError::TypeError("expected proper list".into()));
                }
                Ok(LispValue::Int(len))
            }
            "CONS" => {
                require_arity(op, args, 2)?;
                self.charge_cons(1)?;
                let a = self.clone_value_charged(&args[0])?;
                let b = self.clone_value_charged(&args[1])?;
                Ok(LispValue::dotted(a, b))
            }
            "LIST" => {
                self.charge_cons(args.len())?;
                let mut cloned = Vec::with_capacity(args.len());
                for a in args {
                    cloned.push(self.clone_value_charged(a)?);
                }
                Ok(LispValue::from_vec(cloned))
            }
            "APPEND" => {
                // Charge full deep-copy cost BEFORE `to_vec()` allocates anything.
                for a in args {
                    self.charge_value_clone(a)?;
                }
                let mut combined = Vec::new();
                for a in args {
                    let items = a.to_vec()?;
                    self.charge_cons(items.len())?;
                    combined.extend(items);
                }
                Ok(LispValue::from_vec(combined))
            }
            "REVERSE" => {
                require_arity(op, args, 1)?;
                self.charge_value_clone(&args[0])?;
                let mut items = args[0].to_vec()?;
                self.charge_cons(items.len())?;
                items.reverse();
                Ok(LispValue::from_vec(items))
            }
            "MEMBER" => {
                require_arity(op, args, 2)?;
                self.charge_value_clone(&args[1])?;
                let list = args[1].to_vec()?;
                if let Some(pos) = list.iter().position(|x| lisp_equal(x, &args[0])) {
                    self.charge_cons(list.len() - pos)?;
                    Ok(LispValue::from_vec(list[pos..].to_vec()))
                } else {
                    Ok(LispValue::Nil)
                }
            }

            // ==================== Arithmetic & Logic ====================
            "+" => {
                let is_real = args.iter().any(|a| matches!(a, LispValue::Real(_)));
                if is_real {
                    let mut sum = 0.0;
                    for a in args {
                        sum += a.as_f64()?;
                    }
                    Ok(LispValue::Real(sum))
                } else {
                    let mut sum = 0i64;
                    for a in args {
                        sum = sum
                            .checked_add(a.as_i64()?)
                            .ok_or(LispError::ArithmeticOverflow("+"))?;
                    }
                    Ok(LispValue::Int(sum))
                }
            }
            "-" => {
                if args.is_empty() {
                    return Ok(LispValue::Int(0));
                }
                let is_real = args.iter().any(|a| matches!(a, LispValue::Real(_)));
                if args.len() == 1 {
                    return if is_real {
                        Ok(LispValue::Real(-args[0].as_f64()?))
                    } else {
                        let v = args[0]
                            .as_i64()?
                            .checked_neg()
                            .ok_or(LispError::ArithmeticOverflow("-"))?;
                        Ok(LispValue::Int(v))
                    };
                }
                if is_real {
                    let mut acc = args[0].as_f64()?;
                    for a in &args[1..] {
                        acc -= a.as_f64()?;
                    }
                    Ok(LispValue::Real(acc))
                } else {
                    let mut acc = args[0].as_i64()?;
                    for a in &args[1..] {
                        acc = acc
                            .checked_sub(a.as_i64()?)
                            .ok_or(LispError::ArithmeticOverflow("-"))?;
                    }
                    Ok(LispValue::Int(acc))
                }
            }
            "*" => {
                let is_real = args.iter().any(|a| matches!(a, LispValue::Real(_)));
                if is_real {
                    let mut prod = 1.0;
                    for a in args {
                        prod *= a.as_f64()?;
                    }
                    Ok(LispValue::Real(prod))
                } else {
                    let mut prod = 1i64;
                    for a in args {
                        prod = prod
                            .checked_mul(a.as_i64()?)
                            .ok_or(LispError::ArithmeticOverflow("*"))?;
                    }
                    Ok(LispValue::Int(prod))
                }
            }
            "/" => {
                if args.is_empty() {
                    return Err(LispError::ArityError("/ requires at least 1 argument".into()));
                }
                let is_real = args.iter().any(|a| matches!(a, LispValue::Real(_)));
                if args.len() == 1 {
                    // AutoLISP spec: unary `(/ n)` returns `n` itself (#5.14).
                    return match &args[0] {
                        LispValue::Int(i) => Ok(LispValue::Int(*i)),
                        LispValue::Real(r) => Ok(LispValue::Real(*r)),
                        other => Err(LispError::TypeError(format!(
                            "/ expects number, got {other:?}"
                        ))),
                    };
                }
                if is_real {
                    let mut acc = args[0].as_f64()?;
                    for a in &args[1..] {
                        let d = a.as_f64()?;
                        if d == 0.0 {
                            return Err(LispError::DivisionByZero);
                        }
                        acc /= d;
                    }
                    Ok(LispValue::Real(acc))
                } else {
                    let mut acc = args[0].as_i64()?;
                    for a in &args[1..] {
                        let d = a.as_i64()?;
                        if d == 0 {
                            return Err(LispError::DivisionByZero);
                        }
                        acc = acc
                            .checked_div(d)
                            .ok_or(LispError::ArithmeticOverflow("/"))?;
                    }
                    Ok(LispValue::Int(acc))
                }
            }
            "1+" => {
                require_arity(op, args, 1)?;
                match &args[0] {
                    LispValue::Int(i) => Ok(LispValue::Int(
                        i.checked_add(1).ok_or(LispError::ArithmeticOverflow("1+"))?,
                    )),
                    LispValue::Real(r) => Ok(LispValue::Real(r + 1.0)),
                    other => Err(LispError::TypeError(format!("1+ expects number, got {other:?}"))),
                }
            }
            "1-" => {
                require_arity(op, args, 1)?;
                match &args[0] {
                    LispValue::Int(i) => Ok(LispValue::Int(
                        i.checked_sub(1).ok_or(LispError::ArithmeticOverflow("1-"))?,
                    )),
                    LispValue::Real(r) => Ok(LispValue::Real(r - 1.0)),
                    other => Err(LispError::TypeError(format!("1- expects number, got {other:?}"))),
                }
            }
            "ABS" => {
                require_arity(op, args, 1)?;
                match &args[0] {
                    LispValue::Int(i) => Ok(LispValue::Int(
                        i.checked_abs().ok_or(LispError::ArithmeticOverflow("abs"))?,
                    )),
                    LispValue::Real(r) => Ok(LispValue::Real(r.abs())),
                    other => Err(LispError::TypeError(format!("abs expects number, got {other:?}"))),
                }
            }
            "SQRT" => {
                require_arity(op, args, 1)?;
                Ok(LispValue::Real(args[0].as_f64()?.sqrt()))
            }
            "FIX" => {
                require_arity(op, args, 1)?;
                Ok(LispValue::Int(args[0].as_f64()?.trunc() as i64))
            }
            "FLOAT" => {
                require_arity(op, args, 1)?;
                Ok(LispValue::Real(args[0].as_f64()?))
            }
            "MIN" => {
                if args.is_empty() {
                    return Err(LispError::ArityError("min requires >= 1 arg".into()));
                }
                if args.iter().all(|a| matches!(a, LispValue::Int(_))) {
                    let mut best = args[0].as_i64()?;
                    for a in &args[1..] {
                        best = best.min(a.as_i64()?);
                    }
                    Ok(LispValue::Int(best))
                } else {
                    let mut best = args[0].as_f64()?;
                    for a in &args[1..] {
                        best = best.min(a.as_f64()?);
                    }
                    Ok(LispValue::Real(best))
                }
            }
            "MAX" => {
                if args.is_empty() {
                    return Err(LispError::ArityError("max requires >= 1 arg".into()));
                }
                if args.iter().all(|a| matches!(a, LispValue::Int(_))) {
                    let mut best = args[0].as_i64()?;
                    for a in &args[1..] {
                        best = best.max(a.as_i64()?);
                    }
                    Ok(LispValue::Int(best))
                } else {
                    let mut best = args[0].as_f64()?;
                    for a in &args[1..] {
                        best = best.max(a.as_f64()?);
                    }
                    Ok(LispValue::Real(best))
                }
            }
            "=" | "EQ" => {
                if args.len() < 2 {
                    return Err(LispError::ArityError(format!("{op} requires >= 2 args")));
                }
                let eq = args.windows(2).all(|w| lisp_equal(&w[0], &w[1]));
                Ok(lisp_bool(eq))
            }
            "EQUAL" => {
                if args.len() != 2 && args.len() != 3 {
                    return Err(LispError::ArityError(
                        "equal requires 2 or 3 args (a b [fuzz])".into(),
                    ));
                }
                let fuzz = if args.len() == 3 {
                    args[2].as_f64()?.abs()
                } else {
                    1e-9
                };
                Ok(lisp_bool(lisp_equal_tol(&args[0], &args[1], fuzz)))
            }
            "/=" => {
                require_arity(op, args, 2)?;
                Ok(lisp_bool(!lisp_equal(&args[0], &args[1])))
            }
            "<" | "<=" | ">" | ">=" => {
                if args.len() < 2 {
                    return Err(LispError::ArityError(format!("{op} requires >= 2 args")));
                }
                let mut ok = true;
                for w in args.windows(2) {
                    let cmp = compare_atoms(&w[0], &w[1])?;
                    let pass = match op {
                        "<" => cmp < 0,
                        "<=" => cmp <= 0,
                        ">" => cmp > 0,
                        ">=" => cmp >= 0,
                        _ => false,
                    };
                    if !pass {
                        ok = false;
                        break;
                    }
                }
                Ok(lisp_bool(ok))
            }
            "NOT" | "NULL" => {
                require_arity(op, args, 1)?;
                Ok(lisp_bool(!args[0].is_truthy()))
            }
            "ZEROP" => {
                require_arity(op, args, 1)?;
                Ok(lisp_bool(args[0].as_f64()? == 0.0))
            }
            "NUMBERP" => {
                require_arity(op, args, 1)?;
                Ok(lisp_bool(matches!(
                    args[0],
                    LispValue::Int(_) | LispValue::Real(_)
                )))
            }
            "LISTP" => {
                require_arity(op, args, 1)?;
                Ok(lisp_bool(matches!(
                    args[0],
                    LispValue::Nil | LispValue::Cons(_, _)
                )))
            }

            // ==================== Geometry & Strings ====================
            "DISTANCE" => {
                require_arity(op, args, 2)?;
                let p1 = extract_point3(&args[0])?;
                let p2 = extract_point3(&args[1])?;
                let dx = p2[0] - p1[0];
                let dy = p2[1] - p1[1];
                let dz = p2[2] - p1[2];
                Ok(LispValue::Real((dx * dx + dy * dy + dz * dz).sqrt()))
            }
            "ANGLE" => {
                require_arity(op, args, 2)?;
                let p1 = extract_point3(&args[0])?;
                let p2 = extract_point3(&args[1])?;
                Ok(LispValue::Real((p2[1] - p1[1]).atan2(p2[0] - p1[0])))
            }
            "STRCAT" => {
                let mut total_len = 0usize;
                for a in args {
                    total_len = total_len.saturating_add(a.as_str()?.len());
                    if total_len > MAX_STRING_BYTES {
                        return Err(LispError::MemoryLimitExceeded(MAX_STRING_BYTES));
                    }
                }
                self.charge_bytes(total_len)?;
                let mut out = String::with_capacity(total_len);
                for a in args {
                    out.push_str(a.as_str()?);
                }
                Ok(LispValue::Str(out))
            }
            "STRLEN" => {
                require_arity(op, args, 1)?;
                Ok(LispValue::Int(args[0].as_str()?.chars().count() as i64))
            }
            "STRCASE" => {
                if args.is_empty() || args.len() > 2 {
                    return Err(LispError::ArityError("strcase requires 1 or 2 args".into()));
                }
                let s = args[0].as_str()?;
                if s.len() > MAX_STRING_BYTES {
                    return Err(LispError::MemoryLimitExceeded(MAX_STRING_BYTES));
                }
                self.charge_bytes(s.len())?;
                let lower = args.get(1).is_some_and(LispValue::is_truthy);
                Ok(LispValue::Str(if lower {
                    s.to_lowercase()
                } else {
                    s.to_uppercase()
                }))
            }
            "WCMATCH" => {
                require_arity(op, args, 2)?;
                let text = args[0].as_str()?;
                let pat = args[1].as_str()?;
                Ok(lisp_bool(wcmatch(text, pat)))
            }
            "ITOA" => {
                require_arity(op, args, 1)?;
                Ok(LispValue::Str(args[0].as_i64()?.to_string()))
            }
            "ATOI" => {
                require_arity(op, args, 1)?;
                Ok(LispValue::Int(args[0].as_str()?.trim().parse().unwrap_or(0)))
            }
            "ATOF" => {
                require_arity(op, args, 1)?;
                Ok(LispValue::Real(
                    args[0].as_str()?.trim().parse().unwrap_or(0.0),
                ))
            }
            "RTOS" => {
                if args.is_empty() || args.len() > 3 {
                    return Err(LispError::ArityError("rtos requires 1..3 arguments".into()));
                }
                let num = args[0].as_f64()?;
                let _mode = args.get(1).map(|v| v.as_i64()).transpose()?.unwrap_or(2);
                let prec = args
                    .get(2)
                    .map(|v| v.as_i64())
                    .transpose()?
                    .unwrap_or(4)
                    .clamp(0, 12) as usize;
                Ok(LispValue::Str(format!("{num:.prec$}")))
            }
            _ => Err(LispError::UndefinedFunction(op.to_string())),
        }
    }

    fn builtin_ssget(&mut self, args: &[LispValue]) -> Result<LispValue, LispError> {
        let filter_val = match args {
            [] => None,
            [LispValue::Str(mode), rest @ ..] => {
                check_ssget_mode(mode)?;
                match rest {
                    [] => None,
                    [filter] => Some(filter),
                    _ => {
                        return Err(LispError::ArityError(
                            "ssget \"X\" accepts one filter list".into(),
                        ))
                    }
                }
            }
            [filter @ (LispValue::Cons(_, _) | LispValue::Nil)] => Some(filter),
            // e.g. (ssget nil '((0 . "LINE") (8 . "WALL")))
            [LispValue::Nil, filter] => Some(filter),
            [other, ..] => {
                return Err(LispError::TypeError(format!(
                    "ssget expects \"X\" and a filter list, got {other:?}"
                )))
            }
        };

        let filter_nodes = match filter_val {
            None | Some(LispValue::Nil) => Vec::new(),
            Some(v) => parse_ssget_filter(v)?,
        };

        let mut matched = Vec::new();
        for idx in 0..self.entities.len() {
            // Charge step budget proportionally so repeated `ssget` cannot amplify CPU work.
            if (idx & 63) == 63 {
                self.tick()?;
            }
            let ent = self.entities[idx];
            if eval_filter_and(&filter_nodes, ent) {
                matched.push(idx);
            }
        }
        if matched.is_empty() {
            Ok(LispValue::Nil)
        } else {
            Ok(LispValue::SelectionSet(matched))
        }
    }

    fn builtin_tblsearch(&self, args: &[LispValue]) -> Result<LispValue, LispError> {
        if args.len() < 2 || args.len() > 3 {
            return Err(LispError::ArityError(
                "tblsearch requires table name and symbol name".into(),
            ));
        }
        let table = args[0].as_str()?.to_ascii_uppercase();
        let target = args[1].as_str()?;

        match table.as_str() {
            "LAYER" => {
                let found = self
                    .doc
                    .layers
                    .iter()
                    .find(|l| l.name.eq_ignore_ascii_case(target));
                match found {
                    Some(layer) => {
                        let aci = layer.color.index().unwrap_or(7) as i64;
                        let alist = vec![
                            LispValue::dotted(LispValue::Int(0), LispValue::Str("LAYER".into())),
                            LispValue::dotted(LispValue::Int(2), LispValue::Str(layer.name.clone())),
                            LispValue::dotted(LispValue::Int(62), LispValue::Int(aci)),
                            LispValue::dotted(
                                LispValue::Int(6),
                                LispValue::Str(layer.line_type.clone()),
                            ),
                        ];
                        Ok(LispValue::from_vec(alist))
                    }
                    None => Ok(LispValue::Nil),
                }
            }
            "BLOCK" => {
                let found = self
                    .doc
                    .block_records
                    .iter()
                    .find(|b| b.name.eq_ignore_ascii_case(target));
                match found {
                    Some(br) => {
                        let alist = vec![
                            LispValue::dotted(LispValue::Int(0), LispValue::Str("BLOCK".into())),
                            LispValue::dotted(LispValue::Int(2), LispValue::Str(br.name.clone())),
                            LispValue::dotted(LispValue::Int(70), LispValue::Int(0)),
                        ];
                        Ok(LispValue::from_vec(alist))
                    }
                    None => Ok(LispValue::Nil),
                }
            }
            _ => Ok(LispValue::Nil),
        }
    }

    fn builtin_getvar(&self, args: &[LispValue]) -> Result<LispValue, LispError> {
        require_arity("GETVAR", args, 1)?;
        let var = args[0].as_str()?.to_ascii_uppercase();
        match var.as_str() {
            "INSUNITS" => Ok(LispValue::Int(self.doc.header.insertion_units as i64)),
            "ACADVER" => Ok(LispValue::Str(self.doc.version.as_str().to_string())),
            "EXTMIN" => {
                let p = self.doc.header.model_space_extents_min;
                Ok(LispValue::from_vec(vec![
                    LispValue::Real(p.x),
                    LispValue::Real(p.y),
                    LispValue::Real(p.z),
                ]))
            }
            "EXTMAX" => {
                let p = self.doc.header.model_space_extents_max;
                Ok(LispValue::from_vec(vec![
                    LispValue::Real(p.x),
                    LispValue::Real(p.y),
                    LispValue::Real(p.z),
                ]))
            }
            _ => Ok(LispValue::Nil),
        }
    }
}

// ==================== DXF Entity Association List & ssget Filters ====================

fn entity_type_name(ent: &EntityType) -> &'static str {
    match ent {
        EntityType::Line(_) => "LINE",
        EntityType::LwPolyline(_) => "LWPOLYLINE",
        EntityType::Circle(_) => "CIRCLE",
        EntityType::Arc(_) => "ARC",
        other if cad_kernel::is_insert(other) => "INSERT",
        EntityType::Text(_) => "TEXT",
        EntityType::MText(_) => "MTEXT",
        EntityType::Spline(_) => "SPLINE",
        EntityType::Point(_) => "POINT",
        EntityType::Ellipse(_) => "ELLIPSE",
        EntityType::Hatch(_) => "HATCH",
        EntityType::Table(_) => "ACAD_TABLE",
        EntityType::Leader(_) => "LEADER",
        EntityType::MultiLeader(_) => "MULTILEADER",
        EntityType::AttributeEntity(_) => "ATTRIB",
        EntityType::AttributeDefinition(_) => "ATTDEF",
        EntityType::Polyline(_) | EntityType::Polyline2D(_) | EntityType::Polyline3D(_) => {
            "POLYLINE"
        }
        EntityType::Solid(_) => "SOLID",
        EntityType::Solid3D(_) => "3DSOLID",
        EntityType::Dimension(_) => "DIMENSION",
        EntityType::Viewport(_) => "VIEWPORT",
        EntityType::Wipeout(_) => "WIPEOUT",
        _ => "UNKNOWN",
    }
}

fn entity_common_ref(ent: &EntityType) -> &acadrust::entities::EntityCommon {
    acadrust::entities::Entity::common(ent)
}

fn entity_aci_color(ent: &EntityType) -> i64 {
    entity_common_ref(ent).color.index().unwrap_or(256) as i64
}

fn point3_dxf(code: i64, x: f64, y: f64, z: f64) -> LispValue {
    LispValue::from_vec(vec![
        LispValue::Int(code),
        LispValue::Real(x),
        LispValue::Real(y),
        LispValue::Real(z),
    ])
}

fn entity_to_dxf_alist(ent: &EntityType) -> LispValue {
    let common = entity_common_ref(ent);
    let handle_hex = format!("{:X}", common.handle.value());
    let mut pairs = vec![
        LispValue::dotted(
            LispValue::Int(0),
            LispValue::Str(entity_type_name(ent).to_string()),
        ),
        LispValue::dotted(LispValue::Int(5), LispValue::Str(handle_hex)),
        LispValue::dotted(LispValue::Int(8), LispValue::Str(common.layer.clone())),
    ];

    match ent {
        EntityType::Line(l) => {
            pairs.push(point3_dxf(10, l.start.x, l.start.y, l.start.z));
            pairs.push(point3_dxf(11, l.end.x, l.end.y, l.end.z));
        }
        EntityType::LwPolyline(pl) => {
            pairs.push(LispValue::dotted(
                LispValue::Int(90),
                LispValue::Int(pl.vertices.len() as i64),
            ));
            pairs.push(LispValue::dotted(
                LispValue::Int(70),
                LispValue::Int(if pl.is_closed { 1 } else { 0 }),
            ));
            pairs.push(LispValue::dotted(
                LispValue::Int(38),
                LispValue::Real(pl.elevation),
            ));
            pairs.push(LispValue::dotted(
                LispValue::Int(43),
                LispValue::Real(pl.constant_width),
            ));
            for v in &pl.vertices {
                pairs.push(LispValue::from_vec(vec![
                    LispValue::Int(10),
                    LispValue::Real(v.location.x),
                    LispValue::Real(v.location.y),
                ]));
                if v.bulge != 0.0 {
                    pairs.push(LispValue::dotted(
                        LispValue::Int(42),
                        LispValue::Real(v.bulge),
                    ));
                }
            }
        }
        EntityType::Circle(c) => {
            pairs.push(point3_dxf(10, c.center.x, c.center.y, c.center.z));
            pairs.push(LispValue::dotted(LispValue::Int(40), LispValue::Real(c.radius)));
        }
        EntityType::Arc(a) => {
            pairs.push(point3_dxf(10, a.center.x, a.center.y, a.center.z));
            pairs.push(LispValue::dotted(LispValue::Int(40), LispValue::Real(a.radius)));
            pairs.push(LispValue::dotted(
                LispValue::Int(50),
                LispValue::Real(a.start_angle),
            ));
            pairs.push(LispValue::dotted(
                LispValue::Int(51),
                LispValue::Real(a.end_angle),
            ));
        }
        other if cad_kernel::is_insert(other) => {
            if let Some(ins) = cad_kernel::as_insert(other) {
                pairs.push(LispValue::dotted(
                    LispValue::Int(2),
                    LispValue::Str(ins.block_name.clone()),
                ));
                pairs.push(point3_dxf(
                    10,
                    ins.insert_point.x,
                    ins.insert_point.y,
                    ins.insert_point.z,
                ));
                pairs.push(LispValue::dotted(
                    LispValue::Int(41),
                    LispValue::Real(ins.x_scale()),
                ));
                pairs.push(LispValue::dotted(
                    LispValue::Int(42),
                    LispValue::Real(ins.y_scale()),
                ));
                pairs.push(LispValue::dotted(
                    LispValue::Int(43),
                    LispValue::Real(ins.z_scale()),
                ));
                pairs.push(LispValue::dotted(
                    LispValue::Int(50),
                    LispValue::Real(ins.rotation),
                ));
            }
        }
        EntityType::Text(t) => {
            pairs.push(LispValue::dotted(
                LispValue::Int(1),
                LispValue::Str(t.value.clone()),
            ));
            pairs.push(point3_dxf(
                10,
                t.insertion_point.x,
                t.insertion_point.y,
                t.insertion_point.z,
            ));
            pairs.push(LispValue::dotted(LispValue::Int(40), LispValue::Real(t.height)));
            pairs.push(LispValue::dotted(
                LispValue::Int(50),
                LispValue::Real(t.rotation),
            ));
            pairs.push(LispValue::dotted(
                LispValue::Int(7),
                LispValue::Str(t.style.clone()),
            ));
        }
        EntityType::MText(mt) => {
            pairs.push(LispValue::dotted(
                LispValue::Int(1),
                LispValue::Str(mt.value.clone()),
            ));
            pairs.push(point3_dxf(
                10,
                mt.insertion_point.x,
                mt.insertion_point.y,
                mt.insertion_point.z,
            ));
            pairs.push(LispValue::dotted(LispValue::Int(40), LispValue::Real(mt.height)));
            pairs.push(LispValue::dotted(
                LispValue::Int(41),
                LispValue::Real(mt.rectangle_width),
            ));
            pairs.push(LispValue::dotted(
                LispValue::Int(50),
                LispValue::Real(mt.rotation),
            ));
            pairs.push(LispValue::dotted(
                LispValue::Int(7),
                LispValue::Str(mt.style.clone()),
            ));
        }
        _ => {}
    }

    pairs.push(LispValue::dotted(
        LispValue::Int(62),
        LispValue::Int(entity_aci_color(ent)),
    ));

    LispValue::from_vec(pairs)
}

#[derive(Debug, Clone)]
enum FilterNode {
    Predicate {
        code: i64,
        op: Option<String>,
        expected: LispValue,
    },
    Or(Vec<FilterNode>),
    And(Vec<FilterNode>),
    Not(Box<FilterNode>),
}

/// Selecting by window, crossing, fence, point or previous selection needs the screen of an editor.
/// Without one those modes would return every entity, so only `"X"` (the whole drawing) is accepted.
fn check_ssget_mode(mode: &str) -> Result<(), LispError> {
    if mode.strip_prefix('_').unwrap_or(mode).eq_ignore_ascii_case("X") {
        return Ok(());
    }
    Err(LispError::TypeError(format!(
        "unsupported ssget mode \"{mode}\"; use (ssget \"X\" filter-list)"
    )))
}

fn parse_ssget_filter(val: &LispValue) -> Result<Vec<FilterNode>, LispError> {
    let entries = val.to_vec()?;
    let mut idx = 0usize;
    parse_filter_seq(&entries, &mut idx, None, 0)
}

fn parse_filter_seq(
    entries: &[LispValue],
    idx: &mut usize,
    stop_tag: Option<&str>,
    depth: usize,
) -> Result<Vec<FilterNode>, LispError> {
    if depth >= MAX_PARSE_DEPTH {
        return Err(LispError::CallDepthExceeded(MAX_PARSE_DEPTH));
    }
    let mut nodes = Vec::new();
    let mut pending_rel_op: Option<String> = None;

    while *idx < entries.len() {
        let (code, val) = match &entries[*idx] {
            LispValue::Cons(h, t) => (h.as_i64()?, (**t).clone()),
            other => {
                return Err(LispError::TypeError(format!(
                    "ssget filter entry must be dotted pair, got {other:?}"
                )))
            }
        };
        *idx += 1;

        if code == -4 {
            let tag = val.as_str()?.trim().to_ascii_uppercase();
            if let Some(stop) = stop_tag {
                if tag == stop {
                    return Ok(nodes);
                }
            }
            match tag.as_str() {
                "<OR" => {
                    let sub = parse_filter_seq(entries, idx, Some("OR>"), depth + 1)?;
                    nodes.push(FilterNode::Or(sub));
                }
                "<AND" => {
                    let sub = parse_filter_seq(entries, idx, Some("AND>"), depth + 1)?;
                    nodes.push(FilterNode::And(sub));
                }
                "<NOT" => {
                    let mut sub = parse_filter_seq(entries, idx, Some("NOT>"), depth + 1)?;
                    let inner = if sub.len() == 1 {
                        sub.pop().unwrap_or_else(|| FilterNode::And(Vec::new()))
                    } else {
                        FilterNode::And(sub)
                    };
                    nodes.push(FilterNode::Not(Box::new(inner)));
                }
                "<" | "<=" | ">" | ">=" | "=" | "!=" | "/=" | "<>" => {
                    pending_rel_op = Some(tag);
                }
                _ => {
                    return Err(LispError::ParseError(format!(
                        "unsupported ssget -4 operator '{tag}'"
                    )));
                }
            }
        } else {
            nodes.push(FilterNode::Predicate {
                code,
                op: pending_rel_op.take(),
                expected: val,
            });
        }
    }

    Ok(nodes)
}

fn eval_filter_and(nodes: &[FilterNode], ent: &EntityType) -> bool {
    nodes.iter().all(|n| eval_filter_node(n, ent))
}

fn eval_filter_node(node: &FilterNode, ent: &EntityType) -> bool {
    match node {
        FilterNode::And(sub) => sub.iter().all(|n| eval_filter_node(n, ent)),
        FilterNode::Or(sub) => sub.iter().any(|n| eval_filter_node(n, ent)),
        FilterNode::Not(inner) => !eval_filter_node(inner, ent),
        FilterNode::Predicate { code, op, expected } => match *code {
            0 => {
                let actual = entity_type_name(ent);
                expected
                    .as_str()
                    .is_ok_and(|pat| wcmatch_ci(actual, pat))
            }
            8 => {
                let actual = entity_common_ref(ent).layer.as_str();
                expected
                    .as_str()
                    .is_ok_and(|pat| wcmatch_ci(actual, pat))
            }
            2 => match cad_kernel::as_insert(ent) {
                Some(ins) => expected
                    .as_str()
                    .is_ok_and(|pat| wcmatch_ci(&ins.block_name, pat)),
                _ => false,
            },
            1 => match ent {
                EntityType::Text(t) => expected
                    .as_str()
                    .is_ok_and(|pat| wcmatch_ci(&t.value, pat)),
                EntityType::MText(mt) => expected
                    .as_str()
                    .is_ok_and(|pat| wcmatch_ci(&mt.value, pat)),
                _ => false,
            },
            62 => {
                let actual = entity_aci_color(ent) as f64;
                expected
                    .as_f64()
                    .is_ok_and(|rhs| compare_numeric_op(actual, rhs, op.as_deref()))
            }
            40 => {
                let actual = match ent {
                    EntityType::Circle(c) => Some(c.radius),
                    EntityType::Arc(a) => Some(a.radius),
                    EntityType::Text(t) => Some(t.height),
                    EntityType::MText(mt) => Some(mt.height),
                    _ => None,
                };
                match (actual, expected.as_f64()) {
                    (Some(a), Ok(b)) => compare_numeric_op(a, b, op.as_deref()),
                    _ => false,
                }
            }
            _ => false,
        },
    }
}

fn compare_numeric_op(a: f64, b: f64, op: Option<&str>) -> bool {
    match op.unwrap_or("=") {
        "=" => (a - b).abs() <= 1e-9,
        "!=" | "/=" | "<>" => (a - b).abs() > 1e-9,
        "<" => a < b,
        "<=" => a <= b,
        ">" => a > b,
        ">=" => a >= b,
        _ => false,
    }
}

// ==================== Helpers & Wildcard Matching ====================

fn extract_self_cons_head(expr: &LispValue, target_var: &str) -> Option<LispValue> {
    if let LispValue::Cons(op, rest1) = expr {
        if matches!(&**op, LispValue::Symbol(s) if s == "CONS") {
            if let LispValue::Cons(head_expr, rest2) = &**rest1 {
                if let LispValue::Cons(tail_expr, end) = &**rest2 {
                    if matches!(&**end, LispValue::Nil)
                        && matches!(&**tail_expr, LispValue::Symbol(s) if s == target_var)
                    {
                        return Some((**head_expr).clone());
                    }
                }
            }
        }
    }
    None
}

fn require_arity(op: &str, args: &[LispValue], expected: usize) -> Result<(), LispError> {
    if args.len() != expected {
        return Err(LispError::ArityError(format!(
            "{op} expects {expected} argument(s), got {}",
            args.len()
        )));
    }
    Ok(())
}

fn lisp_bool(b: bool) -> LispValue {
    if b {
        LispValue::Bool(true)
    } else {
        LispValue::Nil
    }
}

fn lisp_equal(a: &LispValue, b: &LispValue) -> bool {
    lisp_equal_tol(a, b, 1e-9)
}

fn lisp_equal_tol(a: &LispValue, b: &LispValue, fuzz: f64) -> bool {
    let mut stack = vec![(a, b)];
    while let Some((lhs, rhs)) = stack.pop() {
        match (lhs, rhs) {
            (LispValue::Nil, LispValue::Nil) => {}
            (LispValue::Bool(x), LispValue::Bool(y)) => {
                if x != y {
                    return false;
                }
            }
            (LispValue::Int(x), LispValue::Int(y)) => {
                if ((*x as f64) - (*y as f64)).abs() > fuzz {
                    return false;
                }
            }
            (LispValue::Real(x), LispValue::Real(y)) => {
                if (x - y).abs() > fuzz {
                    return false;
                }
            }
            (LispValue::Int(x), LispValue::Real(y)) | (LispValue::Real(y), LispValue::Int(x)) => {
                if ((*x as f64) - y).abs() > fuzz {
                    return false;
                }
            }
            (LispValue::Str(x), LispValue::Str(y)) => {
                if x != y {
                    return false;
                }
            }
            (LispValue::Symbol(x), LispValue::Symbol(y)) => {
                if x != y {
                    return false;
                }
            }
            (LispValue::EntityName(x), LispValue::EntityName(y)) => {
                if x != y {
                    return false;
                }
            }
            (LispValue::Cons(a1, a2), LispValue::Cons(b1, b2)) => {
                stack.push((a2, b2));
                stack.push((a1, b1));
            }
            _ => return false,
        }
    }
    true
}

fn compare_atoms(a: &LispValue, b: &LispValue) -> Result<i32, LispError> {
    match (a, b) {
        (LispValue::Str(x), LispValue::Str(y)) => Ok(match x.cmp(y) {
            std::cmp::Ordering::Less => -1,
            std::cmp::Ordering::Equal => 0,
            std::cmp::Ordering::Greater => 1,
        }),
        _ => {
            let x = a.as_f64()?;
            let y = b.as_f64()?;
            if (x - y).abs() <= 1e-12 {
                Ok(0)
            } else if x < y {
                Ok(-1)
            } else {
                Ok(1)
            }
        }
    }
}

fn extract_point3(val: &LispValue) -> Result<[f64; 3], LispError> {
    let items = val.to_vec()?;
    if items.len() < 2 || items.len() > 3 {
        return Err(LispError::TypeError(format!(
            "expected 2D/3D point list, got {val:?}"
        )));
    }
    let x = items[0].as_f64()?;
    let y = items[1].as_f64()?;
    let z = if items.len() == 3 {
        items[2].as_f64()?
    } else {
        0.0
    };
    Ok([x, y, z])
}

fn parse_param_spec(val: &LispValue) -> Result<(Vec<String>, Vec<String>), LispError> {
    let items = val.to_vec()?;
    let mut params = Vec::new();
    let mut locals = Vec::new();
    let mut in_locals = false;
    for item in items {
        let sym = match &item {
            LispValue::Symbol(s) => s.clone(),
            other => {
                return Err(LispError::TypeError(format!(
                    "parameter must be symbol, got {other:?}"
                )))
            }
        };
        if sym == "/" {
            in_locals = true;
            continue;
        }
        if in_locals {
            locals.push(sym);
        } else {
            params.push(sym);
        }
    }
    Ok((params, locals))
}

/// AutoCAD-compatible wildcard matching (`*`, `?`, `#`, comma-separated alternatives, `~` negation).
pub fn wcmatch(text: &str, pattern: &str) -> bool {
    for alt in pattern.split(',') {
        let alt = alt.trim();
        if let Some(neg) = alt.strip_prefix('~') {
            if !wildcard_match_single(text, neg) {
                return true;
            }
        } else if wildcard_match_single(text, alt) {
            return true;
        }
    }
    false
}

fn wcmatch_ci(text: &str, pattern: &str) -> bool {
    wcmatch(&text.to_ascii_uppercase(), &pattern.to_ascii_uppercase())
}

fn wildcard_match_single(text: &str, pat: &str) -> bool {
    let t: Vec<char> = text.chars().collect();
    let p: Vec<char> = pat.chars().collect();
    let (mut ti, mut pi) = (0usize, 0usize);
    let (mut star_p, mut star_t) = (None, 0usize);

    while ti < t.len() {
        if pi < p.len()
            && (p[pi] == '?'
                || (p[pi] == '#' && t[ti].is_ascii_digit())
                || (p[pi] == '@' && t[ti].is_alphabetic())
                || p[pi] == t[ti])
        {
            ti += 1;
            pi += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_p = Some(pi);
            star_t = ti;
            pi += 1;
        } else if let Some(sp) = star_p {
            pi = sp + 1;
            star_t += 1;
            ti = star_t;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

// ==================== S-Expression Lexer & Parser ====================

#[derive(Debug, Clone, PartialEq)]
enum Token {
    LParen,
    RParen,
    Quote,
    Dot,
    Str(String),
    Atom(String),
}

fn tokenize(src: &str) -> Result<Vec<Token>, LispError> {
    let chars: Vec<char> = src.chars().collect();
    let mut i = 0usize;
    let mut tokens = Vec::new();

    while i < chars.len() {
        let ch = chars[i];
        if ch.is_whitespace() {
            i += 1;
            continue;
        }
        // Comments: ;... to EOL or ;| ... |;
        if ch == ';' {
            if i + 1 < chars.len() && chars[i + 1] == '|' {
                i += 2;
                let mut closed = false;
                while i + 1 < chars.len() {
                    if chars[i] == '|' && chars[i + 1] == ';' {
                        i += 2;
                        closed = true;
                        break;
                    }
                    i += 1;
                }
                if !closed {
                    return Err(LispError::ParseError("unterminated block comment ;|".into()));
                }
            } else {
                while i < chars.len() && chars[i] != '\n' {
                    i += 1;
                }
            }
            continue;
        }
        match ch {
            '(' => {
                tokens.push(Token::LParen);
                i += 1;
            }
            ')' => {
                tokens.push(Token::RParen);
                i += 1;
            }
            '\'' => {
                tokens.push(Token::Quote);
                i += 1;
            }
            '"' => {
                i += 1;
                let mut s = String::new();
                let mut closed = false;
                while i < chars.len() {
                    if chars[i] == '\\' && i + 1 < chars.len() {
                        i += 1;
                        match chars[i] {
                            'n' => s.push('\n'),
                            't' => s.push('\t'),
                            'r' => s.push('\r'),
                            '"' => s.push('"'),
                            '\\' => s.push('\\'),
                            other => s.push(other),
                        }
                        i += 1;
                    } else if chars[i] == '"' {
                        i += 1;
                        closed = true;
                        break;
                    } else {
                        s.push(chars[i]);
                        i += 1;
                    }
                }
                if !closed {
                    return Err(LispError::ParseError("unterminated string literal".into()));
                }
                tokens.push(Token::Str(s));
            }
            _ => {
                let start = i;
                while i < chars.len()
                    && !chars[i].is_whitespace()
                    && !matches!(chars[i], '(' | ')' | '\'' | '"' | ';')
                {
                    i += 1;
                }
                let word: String = chars[start..i].iter().collect();
                if word == "." {
                    tokens.push(Token::Dot);
                } else {
                    tokens.push(Token::Atom(word));
                }
            }
        }
    }

    Ok(tokens)
}

fn parse_program(src: &str) -> Result<Vec<LispValue>, LispError> {
    let tokens = tokenize(src)?;
    let mut pos = 0usize;
    let mut exprs = Vec::new();
    while pos < tokens.len() {
        exprs.push(parse_expr(&tokens, &mut pos, 0)?);
    }
    Ok(exprs)
}

fn parse_expr(tokens: &[Token], pos: &mut usize, depth: usize) -> Result<LispValue, LispError> {
    if depth >= MAX_PARSE_DEPTH {
        return Err(LispError::CallDepthExceeded(MAX_PARSE_DEPTH));
    }
    if *pos >= tokens.len() {
        return Err(LispError::ParseError("unexpected EOF".into()));
    }
    match &tokens[*pos] {
        Token::Quote => {
            *pos += 1;
            let inner = parse_expr(tokens, pos, depth + 1)?;
            Ok(LispValue::from_vec(vec![
                LispValue::Symbol("QUOTE".to_string()),
                inner,
            ]))
        }
        Token::LParen => {
            *pos += 1;
            parse_list(tokens, pos, depth + 1)
        }
        Token::RParen => Err(LispError::ParseError("unexpected ')'".into())),
        Token::Dot => Err(LispError::ParseError("unexpected '.' outside list".into())),
        Token::Str(s) => {
            let v = LispValue::Str(s.clone());
            *pos += 1;
            Ok(v)
        }
        Token::Atom(word) => {
            let v = parse_atom(word);
            *pos += 1;
            Ok(v)
        }
    }
}

fn parse_list(tokens: &[Token], pos: &mut usize, depth: usize) -> Result<LispValue, LispError> {
    if depth >= MAX_PARSE_DEPTH {
        return Err(LispError::CallDepthExceeded(MAX_PARSE_DEPTH));
    }
    let mut elems = Vec::new();
    let mut dotted_tail: Option<LispValue> = None;

    while *pos < tokens.len() {
        match &tokens[*pos] {
            Token::RParen => {
                *pos += 1;
                let mut acc = dotted_tail.unwrap_or(LispValue::Nil);
                for item in elems.into_iter().rev() {
                    acc = LispValue::Cons(Box::new(item), Box::new(acc));
                }
                return Ok(acc);
            }
            Token::Dot => {
                if elems.is_empty() {
                    return Err(LispError::ParseError("missing car before '.'".into()));
                }
                *pos += 1;
                let tail = parse_expr(tokens, pos, depth)?;
                dotted_tail = Some(tail);
                if tokens.get(*pos) != Some(&Token::RParen) {
                    return Err(LispError::ParseError(
                        "expected ')' after dotted pair tail".into(),
                    ));
                }
            }
            _ => {
                elems.push(parse_expr(tokens, pos, depth)?);
            }
        }
    }

    Err(LispError::ParseError("unterminated list '('".into()))
}

fn value_footprint_capped(val: &LispValue, max_nodes: usize, max_bytes: usize) -> (usize, usize) {
    let mut nodes = 0usize;
    let mut bytes = 0usize;
    let mut stack = vec![val];
    while let Some(cur) = stack.pop() {
        match cur {
            LispValue::Cons(head, tail) => {
                nodes = nodes.saturating_add(1);
                if nodes >= max_nodes {
                    return (max_nodes, bytes);
                }
                stack.push(head);
                stack.push(tail);
            }
            LispValue::Str(s) => {
                bytes = bytes.saturating_add(s.len());
                if bytes >= max_bytes {
                    return (nodes, max_bytes);
                }
            }
            LispValue::SelectionSet(ids) => {
                bytes = bytes.saturating_add(ids.len().saturating_mul(std::mem::size_of::<usize>()));
                if bytes >= max_bytes {
                    return (nodes, max_bytes);
                }
            }
            LispValue::Lambda { body, .. } => {
                nodes = nodes.saturating_add(1);
                if nodes >= max_nodes {
                    return (max_nodes, bytes);
                }
                for item in body {
                    stack.push(item);
                }
            }
            _ => {}
        }
    }
    (nodes, bytes)
}

fn parse_atom(word: &str) -> LispValue {
    let up = word.to_ascii_uppercase();
    if up == "NIL" {
        return LispValue::Nil;
    }
    if up == "T" {
        return LispValue::Bool(true);
    }
    if let Ok(i) = word.parse::<i64>() {
        return LispValue::Int(i);
    }
    if let Ok(r) = word.parse::<f64>() {
        if r.is_finite() {
            return LispValue::Real(r);
        }
    }
    LispValue::Symbol(up)
}
