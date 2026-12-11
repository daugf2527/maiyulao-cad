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

/// Runtime value in the AutoLISP sandbox.
#[derive(Debug, Clone, PartialEq)]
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
        match self {
            LispValue::Nil => serde_json::Value::Null,
            LispValue::Bool(b) => serde_json::Value::Bool(*b),
            LispValue::Int(i) => serde_json::json!(i),
            LispValue::Real(r) => serde_json::json!(r),
            LispValue::Str(s) => serde_json::json!(s),
            LispValue::Symbol(s) => serde_json::json!(s),
            LispValue::EntityName(idx) => serde_json::json!({ "ename_index": idx }),
            LispValue::SelectionSet(ids) => serde_json::json!({ "selection_set": ids }),
            LispValue::Lambda { params, .. } => serde_json::json!({ "lambda_params": params }),
            LispValue::Cons(a, b) => {
                if let Ok(items) = self.to_vec() {
                    serde_json::Value::Array(items.iter().map(LispValue::to_json).collect())
                } else {
                    serde_json::json!([a.to_json(), b.to_json()])
                }
            }
        }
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
    steps_used: usize,
    call_depth: usize,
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
        let entities: Vec<&'a EntityType> = doc.entities().collect();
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
            steps_used: 0,
            call_depth: 0,
        }
    }

    pub fn steps_used(&self) -> usize {
        self.steps_used
    }

    pub fn eval_str(&mut self, source: &str) -> Result<LispValue, LispError> {
        let exprs = parse_program(source)?;
        let mut last = LispValue::Nil;
        let mut env = BTreeMap::new();
        for expr in &exprs {
            last = self.eval(expr, &mut env)?;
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

    fn lookup_var(&self, name: &str, locals: &BTreeMap<String, LispValue>) -> LispValue {
        if name == "NIL" {
            return LispValue::Nil;
        }
        if name == "T" {
            return LispValue::Bool(true);
        }
        if let Some(v) = locals.get(name) {
            return v.clone();
        }
        if let Some(v) = self.globals.get(name) {
            return v.clone();
        }
        if let Some(f) = self.functions.get(name) {
            return f.clone();
        }
        LispValue::Nil
    }

    fn set_var(&mut self, name: &str, val: LispValue, locals: &mut BTreeMap<String, LispValue>) {
        if locals.contains_key(name) {
            locals.insert(name.to_string(), val);
        } else {
            self.globals.insert(name.to_string(), val);
        }
    }

    fn eval(
        &mut self,
        expr: &LispValue,
        locals: &mut BTreeMap<String, LispValue>,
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
            | LispValue::Lambda { .. } => Ok(expr.clone()),
            LispValue::Symbol(name) => Ok(self.lookup_var(name, locals)),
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
                        "QUOTE" => {
                            if args.len() != 1 {
                                return Err(LispError::ArityError("quote requires 1 argument".into()));
                            }
                            return Ok(args[0].clone());
                        }
                        "SETQ" => {
                            if args.len() % 2 != 0 {
                                return Err(LispError::ArityError(
                                    "setq requires an even number of arguments".into(),
                                ));
                            }
                            let mut last = LispValue::Nil;
                            for pair in args.chunks_exact(2) {
                                let var = match &pair[0] {
                                    LispValue::Symbol(s) => s.clone(),
                                    other => {
                                        return Err(LispError::TypeError(format!(
                                            "setq target must be symbol, got {other:?}"
                                        )))
                                    }
                                };
                                let val = self.eval(&pair[1], locals)?;
                                self.set_var(&var, val.clone(), locals);
                                last = val;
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
                                return self.eval(&args[1], locals);
                            } else if args.len() == 3 {
                                return self.eval(&args[2], locals);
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
                                    for body_expr in &parts[1..] {
                                        res = self.eval(body_expr, locals)?;
                                    }
                                    return Ok(res);
                                }
                            }
                            return Ok(LispValue::Nil);
                        }
                        "PROGN" => {
                            let mut last = LispValue::Nil;
                            for e in args {
                                last = self.eval(e, locals)?;
                            }
                            return Ok(last);
                        }
                        "WHILE" => {
                            if args.is_empty() {
                                return Err(LispError::ArityError("while requires condition".into()));
                            }
                            let mut last = LispValue::Nil;
                            while self.eval(&args[0], locals)?.is_truthy() {
                                for body_expr in &args[1..] {
                                    last = self.eval(body_expr, locals)?;
                                }
                            }
                            return Ok(last);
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
                            for item in items {
                                locals.insert(var.clone(), item);
                                for body_expr in &args[2..] {
                                    last = self.eval(body_expr, locals)?;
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
                                lists.push(v.to_vec()?);
                            }
                            let min_len = lists.iter().map(Vec::len).min().unwrap_or(0);
                            let mut results = Vec::with_capacity(min_len);
                            for i in 0..min_len {
                                let call_args: Vec<LispValue> =
                                    lists.iter().map(|l| l[i].clone()).collect();
                                results.push(self.apply(&func_val, &call_args)?);
                            }
                            return Ok(LispValue::from_vec(results));
                        }
                        "APPLY" => {
                            if args.len() != 2 {
                                return Err(LispError::ArityError(
                                    "apply requires function and argument list".into(),
                                ));
                            }
                            let func_val = self.eval(&args[0], locals)?;
                            let arg_list = self.eval(&args[1], locals)?.to_vec()?;
                            return self.apply(&func_val, &arg_list);
                        }
                        _ => {}
                    }

                    // Standard eager function call
                    let mut eval_args = Vec::with_capacity(args.len());
                    for a in args {
                        eval_args.push(self.eval(a, locals)?);
                    }
                    return self.call_by_name(op, &eval_args);
                }

                // Head is an expression evaluating to a Lambda or Symbol
                let callee = self.eval(head, locals)?;
                let mut eval_args = Vec::with_capacity(args.len());
                for a in args {
                    eval_args.push(self.eval(a, locals)?);
                }
                self.apply(&callee, &eval_args)
            }
        }
    }

    fn apply(&mut self, callee: &LispValue, args: &[LispValue]) -> Result<LispValue, LispError> {
        match callee {
            LispValue::Symbol(name) => self.call_by_name(name, args),
            LispValue::Lambda {
                params,
                locals: fn_locals,
                body,
            } => self.call_lambda(params, fn_locals, body, args),
            other => Err(LispError::TypeError(format!(
                "value is not callable: {other:?}"
            ))),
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
            for e in body {
                last = self.eval(e, &mut frame)?;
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
        }) = self.functions.get(op).cloned()
        {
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
                    LispValue::Cons(a, _) => Ok((**a).clone()),
                    other => Err(LispError::TypeError(format!("car expects list, got {other:?}"))),
                }
            }
            "CDR" => {
                require_arity(op, args, 1)?;
                match &args[0] {
                    LispValue::Nil => Ok(LispValue::Nil),
                    LispValue::Cons(_, b) => Ok((**b).clone()),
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
                let list = args[1].to_vec()?;
                Ok(list.get(n as usize).cloned().unwrap_or(LispValue::Nil))
            }
            "LENGTH" => {
                require_arity(op, args, 1)?;
                let list = args[0].to_vec()?;
                Ok(LispValue::Int(list.len() as i64))
            }
            "CONS" => {
                require_arity(op, args, 2)?;
                Ok(LispValue::dotted(args[0].clone(), args[1].clone()))
            }
            "LIST" => Ok(LispValue::from_vec(args.to_vec())),
            "APPEND" => {
                let mut combined = Vec::new();
                for a in args {
                    combined.extend(a.to_vec()?);
                }
                Ok(LispValue::from_vec(combined))
            }
            "REVERSE" => {
                require_arity(op, args, 1)?;
                let mut items = args[0].to_vec()?;
                items.reverse();
                Ok(LispValue::from_vec(items))
            }
            "MEMBER" => {
                require_arity(op, args, 2)?;
                let list = args[1].to_vec()?;
                if let Some(pos) = list.iter().position(|x| lisp_equal(x, &args[0])) {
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
                        sum = sum.wrapping_add(a.as_i64()?);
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
                        Ok(LispValue::Int(-args[0].as_i64()?))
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
                        acc = acc.wrapping_sub(a.as_i64()?);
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
                        prod = prod.wrapping_mul(a.as_i64()?);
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
                    let v = args[0].as_f64()?;
                    if v == 0.0 {
                        return Err(LispError::DivisionByZero);
                    }
                    return Ok(LispValue::Real(1.0 / v));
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
                        acc /= d;
                    }
                    Ok(LispValue::Int(acc))
                }
            }
            "1+" => {
                require_arity(op, args, 1)?;
                match &args[0] {
                    LispValue::Int(i) => Ok(LispValue::Int(i + 1)),
                    LispValue::Real(r) => Ok(LispValue::Real(r + 1.0)),
                    other => Err(LispError::TypeError(format!("1+ expects number, got {other:?}"))),
                }
            }
            "1-" => {
                require_arity(op, args, 1)?;
                match &args[0] {
                    LispValue::Int(i) => Ok(LispValue::Int(i - 1)),
                    LispValue::Real(r) => Ok(LispValue::Real(r - 1.0)),
                    other => Err(LispError::TypeError(format!("1- expects number, got {other:?}"))),
                }
            }
            "ABS" => {
                require_arity(op, args, 1)?;
                match &args[0] {
                    LispValue::Int(i) => Ok(LispValue::Int(i.abs())),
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
                let mut best = args[0].as_f64()?;
                for a in &args[1..] {
                    best = best.min(a.as_f64()?);
                }
                Ok(LispValue::Real(best))
            }
            "MAX" => {
                if args.is_empty() {
                    return Err(LispError::ArityError("max requires >= 1 arg".into()));
                }
                let mut best = args[0].as_f64()?;
                for a in &args[1..] {
                    best = best.max(a.as_f64()?);
                }
                Ok(LispValue::Real(best))
            }
            "=" | "EQUAL" | "EQ" => {
                if args.len() < 2 {
                    return Err(LispError::ArityError(format!("{op} requires >= 2 args")));
                }
                let eq = args.windows(2).all(|w| lisp_equal(&w[0], &w[1]));
                Ok(lisp_bool(eq))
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
                let mut out = String::new();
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

    fn builtin_ssget(&self, args: &[LispValue]) -> Result<LispValue, LispError> {
        let filter_val = match args.len() {
            0 => None,
            1 => match &args[0] {
                LispValue::Str(mode) if mode.eq_ignore_ascii_case("X") => None,
                LispValue::Cons(_, _) | LispValue::Nil => Some(&args[0]),
                _ => None,
            },
            2 => {
                // e.g. (ssget "X" '((0 . "LINE") (8 . "WALL")))
                Some(&args[1])
            }
            _ => {
                return Err(LispError::ArityError(
                    "ssget accepts 0, 1, or 2 arguments".into(),
                ))
            }
        };

        let filter_nodes = match filter_val {
            None | Some(LispValue::Nil) => Vec::new(),
            Some(v) => parse_ssget_filter(v)?,
        };

        let mut matched = Vec::new();
        for (idx, ent) in self.entities.iter().enumerate() {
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
        EntityType::Insert(_) => "INSERT",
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
        EntityType::Insert(ins) => {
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

fn parse_ssget_filter(val: &LispValue) -> Result<Vec<FilterNode>, LispError> {
    let entries = val.to_vec()?;
    let mut idx = 0usize;
    parse_filter_seq(&entries, &mut idx, None)
}

fn parse_filter_seq(
    entries: &[LispValue],
    idx: &mut usize,
    stop_tag: Option<&str>,
) -> Result<Vec<FilterNode>, LispError> {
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
                    let sub = parse_filter_seq(entries, idx, Some("OR>"))?;
                    nodes.push(FilterNode::Or(sub));
                }
                "<AND" => {
                    let sub = parse_filter_seq(entries, idx, Some("AND>"))?;
                    nodes.push(FilterNode::And(sub));
                }
                "<NOT" => {
                    let sub = parse_filter_seq(entries, idx, Some("NOT>"))?;
                    let inner = if sub.len() == 1 {
                        sub.into_iter().next().expect("len == 1")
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
            2 => match ent {
                EntityType::Insert(ins) => expected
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
    match (a, b) {
        (LispValue::Nil, LispValue::Nil) => true,
        (LispValue::Bool(x), LispValue::Bool(y)) => x == y,
        (LispValue::Int(x), LispValue::Int(y)) => x == y,
        (LispValue::Real(x), LispValue::Real(y)) => (x - y).abs() <= 1e-9,
        (LispValue::Int(x), LispValue::Real(y)) | (LispValue::Real(y), LispValue::Int(x)) => {
            ((*x as f64) - y).abs() <= 1e-9
        }
        (LispValue::Str(x), LispValue::Str(y)) => x == y,
        (LispValue::Symbol(x), LispValue::Symbol(y)) => x == y,
        (LispValue::EntityName(x), LispValue::EntityName(y)) => x == y,
        (LispValue::Cons(a1, a2), LispValue::Cons(b1, b2)) => {
            lisp_equal(a1, b1) && lisp_equal(a2, b2)
        }
        _ => false,
    }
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
        let sym = match item {
            LispValue::Symbol(s) => s,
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
        exprs.push(parse_expr(&tokens, &mut pos)?);
    }
    Ok(exprs)
}

fn parse_expr(tokens: &[Token], pos: &mut usize) -> Result<LispValue, LispError> {
    if *pos >= tokens.len() {
        return Err(LispError::ParseError("unexpected EOF".into()));
    }
    match &tokens[*pos] {
        Token::Quote => {
            *pos += 1;
            let inner = parse_expr(tokens, pos)?;
            Ok(LispValue::from_vec(vec![
                LispValue::Symbol("QUOTE".to_string()),
                inner,
            ]))
        }
        Token::LParen => {
            *pos += 1;
            parse_list(tokens, pos)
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

fn parse_list(tokens: &[Token], pos: &mut usize) -> Result<LispValue, LispError> {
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
                let tail = parse_expr(tokens, pos)?;
                dotted_tail = Some(tail);
                if tokens.get(*pos) != Some(&Token::RParen) {
                    return Err(LispError::ParseError(
                        "expected ')' after dotted pair tail".into(),
                    ));
                }
            }
            _ => {
                elems.push(parse_expr(tokens, pos)?);
            }
        }
    }

    Err(LispError::ParseError("unterminated list '('".into()))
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
