//! ECMAScript value conversions over VM values: ToString, ToNumber,
//! ToPrimitive and loose equality. Each follows the specification algorithm
//! for the value kinds this runtime has; nothing is approximated through JSON.
use super::heap::{Heap, HeapId, HeapNode, VmValue};
use anyhow::{Result, ensure};
use std::collections::BTreeSet;

pub(super) fn from_utf16(units: Vec<u16>) -> VmValue {
    match String::from_utf16(&units) {
        Ok(text) => VmValue::String(text),
        Err(_) => VmValue::Utf16(units),
    }
}

pub(super) fn string_units(heap: &Heap, value: &VmValue) -> Result<Vec<u16>> {
    match value {
        VmValue::Utf16(units) => Ok(units.clone()),
        value => Ok(to_string(heap, value)?.encode_utf16().collect()),
    }
}

/// WhiteSpace and LineTerminator code points, as trimmed by String.prototype.trim
/// and skipped by StringToNumber.
pub(super) fn is_js_whitespace(c: char) -> bool {
    matches!(
        c,
        '\u{0009}'
            | '\u{000A}'
            | '\u{000B}'
            | '\u{000C}'
            | '\u{000D}'
            | '\u{0020}'
            | '\u{00A0}'
            | '\u{1680}'
            | '\u{2000}'..='\u{200A}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{202F}'
            | '\u{205F}'
            | '\u{3000}'
            | '\u{FEFF}'
    )
}

/// Number::toString(10): the shortest round-trip digits, laid out with the
/// specification's thresholds for plain and exponential notation.
pub(super) fn number_to_string(x: f64) -> String {
    if x.is_nan() {
        return "NaN".into();
    }
    if x == 0.0 {
        return "0".into();
    }
    if x.is_infinite() {
        return if x > 0.0 { "Infinity" } else { "-Infinity" }.into();
    }
    if x < 0.0 {
        return format!("-{}", number_to_string(-x));
    }
    // Rust prints the shortest digits that round-trip, as `d.ddde±x`.
    let scientific = format!("{x:e}");
    let Some((mantissa, exponent)) = scientific.split_once('e') else {
        return scientific;
    };
    let digits: String = mantissa.chars().filter(|c| *c != '.').collect();
    let k = digits.len() as i64;
    let Ok(exp_val) = exponent.parse::<i64>() else {
        return scientific;
    };
    let n = exp_val + 1;
    if k <= n && n <= 21 {
        format!("{digits}{}", "0".repeat((n - k) as usize))
    } else if 0 < n && n <= 21 {
        format!("{}.{}", &digits[..n as usize], &digits[n as usize..])
    } else if -6 < n && n <= 0 {
        format!("0.{}{digits}", "0".repeat((-n) as usize))
    } else {
        let sign = if n - 1 >= 0 { "+" } else { "-" };
        let power = (n - 1).abs();
        if k == 1 {
            format!("{digits}e{sign}{power}")
        } else {
            format!("{}.{}e{sign}{power}", &digits[..1], &digits[1..])
        }
    }
}

/// StringToNumber: whitespace-trimmed decimal, Infinity, or an unsigned
/// 0x/0o/0b integer. Anything else, including Rust-only spellings such as
/// "inf" or "nan", is NaN.
pub(super) fn string_to_number(s: &str) -> f64 {
    let s = s.trim_matches(is_js_whitespace);
    if s.is_empty() {
        return 0.0;
    }
    match s {
        "Infinity" | "+Infinity" => return f64::INFINITY,
        "-Infinity" => return f64::NEG_INFINITY,
        _ => {}
    }
    let radix = match s.get(..2) {
        Some("0x" | "0X") => Some(16),
        Some("0o" | "0O") => Some(8),
        Some("0b" | "0B") => Some(2),
        _ => None,
    };
    if let Some(radix) = radix {
        let digits = &s[2..];
        if digits.is_empty() {
            return f64::NAN;
        }
        let mut value = 0.0f64;
        for c in digits.chars() {
            let Some(digit) = c.to_digit(radix) else {
                return f64::NAN;
            };
            value = value * radix as f64 + digit as f64;
        }
        return value;
    }
    // StrDecimalLiteral: sign? (digits [. digits?] | . digits) exponent?
    let bytes = s.as_bytes();
    let mut i = 0;
    if matches!(bytes.first(), Some(b'+' | b'-')) {
        i += 1;
    }
    let integer_start = i;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    let mut digits = i - integer_start;
    if i < bytes.len() && bytes[i] == b'.' {
        i += 1;
        let fraction_start = i;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
        digits += i - fraction_start;
    }
    if digits == 0 {
        return f64::NAN;
    }
    if i < bytes.len() && matches!(bytes[i], b'e' | b'E') {
        i += 1;
        if i < bytes.len() && matches!(bytes[i], b'+' | b'-') {
            i += 1;
        }
        let exponent_start = i;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
        if i == exponent_start {
            return f64::NAN;
        }
    }
    if i != bytes.len() {
        return f64::NAN;
    }
    s.parse::<f64>().unwrap_or(f64::NAN)
}

/// Deepest chain of nested values a native ToString walks (an array inside an
/// array, an Error whose `name` is an array, ...). The conversion recurses on
/// the Rust stack, which the instruction budget never sees, so the chain is
/// bounded here, as `Heap::export_json` bounds JSON export, and a deeper one
/// is a catchable RangeError instead of a thread stack overflow.
pub(super) const MAX_TO_STRING_DEPTH: usize = 128;
/// Total value visits and leaf output bytes `ToString` may traverse in one
/// conversion so shared acyclic DAGs (`for (i=0; i<30; i++) x = [x, x]; String(x)`)
/// terminate as a RangeError without rejecting valid strings up to 4 MiB.
pub(super) const MAX_TO_STRING_VISITS: usize = 262_144;
pub(super) const MAX_TO_STRING_BYTES: usize = 4 * 1024 * 1024;

#[derive(Default)]
pub(super) struct ToStringBudget {
    visits: usize,
    bytes: usize,
}

impl ToStringBudget {
    pub(super) fn charge_visit(&mut self) -> Result<()> {
        self.visits = self.visits.saturating_add(1);
        ensure!(
            self.visits <= MAX_TO_STRING_VISITS,
            "RangeError: Maximum call stack size exceeded (ToString work limit)"
        );
        Ok(())
    }

    pub(super) fn charge_bytes(&mut self, amount: usize) -> Result<()> {
        self.bytes = self.bytes.saturating_add(amount);
        ensure!(
            self.bytes <= MAX_TO_STRING_BYTES,
            "RangeError: string result exceeds 4 MiB"
        );
        Ok(())
    }
}

/// Error.prototype.toString for objects created by an Error constructor.
/// `name` and `message` are converted within the same cycle set, depth and work
/// budget as the value holding the error, so an error reachable from its own
/// `name` or `message` ends instead of recursing without bound.
fn error_string(
    heap: &Heap,
    id: HeapId,
    active: &mut BTreeSet<HeapId>,
    depth: usize,
    budget: &mut ToStringBudget,
) -> Result<Option<String>> {
    let Some(class) = heap.class_of(id) else {
        return Ok(None);
    };
    // Engines overflow their call stack on an error that names itself; report
    // the same RangeError rather than recursing.
    ensure!(active.insert(id), "RangeError: Maximum call stack size exceeded (cyclic Error name or message)");
    let converted = (|| -> Result<String> {
        let name = match heap.property(id, "name")? {
            VmValue::Undefined => {
                budget.charge_bytes(class.len())?;
                class.to_owned()
            }
            value => to_string_inner(heap, &value, active, depth + 1, budget)?,
        };
        let message = match heap.property(id, "message")? {
            VmValue::Undefined => String::new(),
            value => to_string_inner(heap, &value, active, depth + 1, budget)?,
        };
        Ok(match (name.is_empty(), message.is_empty()) {
            (true, _) => message,
            (false, true) => name,
            (false, false) => {
                budget.charge_bytes(2)?;
                format!("{name}: {message}")
            }
        })
    })();
    active.remove(&id);
    converted.map(Some)
}

fn to_string_inner(
    heap: &Heap,
    value: &VmValue,
    active: &mut BTreeSet<HeapId>,
    depth: usize,
    budget: &mut ToStringBudget,
) -> Result<String> {
    ensure!(
        depth <= MAX_TO_STRING_DEPTH,
        "RangeError: Maximum call stack size exceeded (value nesting exceeds {MAX_TO_STRING_DEPTH} levels)"
    );
    budget.charge_visit()?;
    if let VmValue::Reference(id) = value {
        if let Some(value) = heap.boxed_value(*id) {
            return to_string_inner(heap, value, active, depth + 1, budget);
        }
    }
    let mut already_charged = false;
    let out = match value {
        VmValue::Symbol(_) => anyhow::bail!("TypeError: Cannot convert a Symbol value to a string"),
        VmValue::Undefined => "undefined".into(),
        VmValue::Null => "null".into(),
        VmValue::Boolean(value) => value.to_string(),
        VmValue::Number(value) => number_to_string(value.get()),
        VmValue::String(value) => value.clone(),
        VmValue::Utf16(_) => anyhow::bail!("TypeError: unpaired UTF-16 surrogate cannot be converted to a Unicode scalar string"),
        VmValue::Promise(_) => "[object Promise]".into(),
        VmValue::Reference(id) => match heap.get(*id)? {
            HeapNode::Array(items) => {
                // Array.prototype.join(","): holes, null and undefined are
                // empty; a cyclic element joins as empty, as engines do.
                if !active.insert(*id) {
                    return Ok(String::new());
                }
                let joined = join_elements(heap, *id, items, ",", active, depth, budget);
                active.remove(id);
                already_charged = true;
                joined?
            }
            HeapNode::Object(_) => {
                if let Some(ms) = heap.date_value(*id) {
                    super::js_date::display(ms)
                } else if let Some(text) = error_string(heap, *id, active, depth, budget)? {
                    already_charged = true;
                    text
                } else if let Some((pattern, flags)) = heap.regex_parts(*id) {
                    format!("/{pattern}/{flags}")
                } else {
                    "[object Object]".into()
                }
            }
            HeapNode::Collection(c)=>format!("[object {}]",c.kind.name()),
            HeapNode::Iterator(it)=>format!("[object {}]",it.tag),
            HeapNode::Closure { function, .. } => {
                format!("function {}() {{ [flow code] }}", function_name(function))
            }
            HeapNode::Native(name) => format!("function {}() {{ [native code] }}", function_name(name)),
            HeapNode::BoundFunction {..} => "function () { [native code] }".into(),
            HeapNode::PromiseResolver { .. } => "function () { [native code] }".into(),
            HeapNode::PromiseCapability { .. } => "[object Object]".into(),
            HeapNode::Promise { .. } => "[object Promise]".into(),
            HeapNode::Environment { .. } => "[object Object]".into(),
        },
    };
    if !already_charged {
        budget.charge_bytes(out.len())?;
    }
    Ok(out)
}

/// The elements of the array `id` joined by `separator`, each converted one
/// level below the array itself. The caller has put `id` in `active`.
fn join_elements(
    heap: &Heap,
    id: HeapId,
    items: &[VmValue],
    separator: &str,
    active: &mut BTreeSet<HeapId>,
    depth: usize,
    budget: &mut ToStringBudget,
) -> Result<String> {
    let mut parts = Vec::with_capacity(items.len());
    for (index, item) in items.iter().enumerate() {
        if index > 0 {
            budget.charge_bytes(separator.len())?;
        }
        if !heap.has_array_index(id, index)? || matches!(item, VmValue::Null | VmValue::Undefined) {
            budget.charge_visit()?;
            parts.push(String::new());
        } else {
            parts.push(to_string_inner(heap, item, active, depth + 1, budget)?);
        }
    }
    Ok(parts.join(separator))
}

/// ToString of a value read from inside the heap object `owner` (an array
/// element being joined, a property of an Error being printed). `owner` is
/// already being converted, so it counts as the outer level: reaching it
/// again is a cycle, not a fresh conversion.
pub(super) fn to_string_within(
    heap: &Heap,
    value: &VmValue,
    owner: HeapId,
    budget: &mut ToStringBudget,
) -> Result<String> {
    let mut active = BTreeSet::from([owner]);
    to_string_inner(heap, value, &mut active, 1, budget)
}

/// The `name` of a function value: "outer/inner@3:5" is "inner", "Math.max"
/// is "max", "tool:read_file" is "read_file"; anonymous functions have "".
pub(super) fn function_name(id: &str) -> &str {
    if id=="Function.prototype" {return "";}
    let id = id.strip_prefix(crate::runtime::BOOT_FUNCTION_PREFIX).unwrap_or(id);
    let name = id.rsplit('/').next().unwrap_or(id);
    let name = name.split('@').next().unwrap_or(name);
    let name = name.rsplit(['.', ':']).next().unwrap_or(name);
    if name.starts_with('<') { "" } else { name }
}

/// ToString, including ToPrimitive for objects and arrays.
pub(super) fn to_string(heap: &Heap, value: &VmValue) -> Result<String> {
    let mut budget = ToStringBudget::default();
    to_string_inner(heap, value, &mut BTreeSet::new(), 0, &mut budget)
}

/// Bounded inspection options for the ordinary `console.dir` compatibility
/// method. These options are never used as a VM state or context protocol.
#[derive(Clone, Copy)]
pub(super) struct InspectOptions {
    pub max_depth: usize,
    pub max_items: usize,
    pub max_string_chars: usize,
    pub max_total_chars: usize,
}

impl InspectOptions {
    pub fn dir() -> Self {
        Self { max_depth: 3, max_items: 20, max_string_chars: 240, max_total_chars: 8_000 }
    }
}

fn clamp_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_owned();
    }
    let keep = max_chars.saturating_sub(3);
    let mut out = text.chars().take(keep).collect::<String>();
    out.push_str("...");
    out
}

fn preview_string(text: &str, max_chars: usize) -> String {
    let total_chars = text.chars().count();
    if total_chars <= max_chars {
        return serde_json::to_string(text).unwrap_or_else(|_| format!("{text:?}"));
    }
    let prefix = text.chars().take(max_chars).collect::<String>();
    let quoted = serde_json::to_string(&prefix).unwrap_or_else(|_| format!("{prefix:?}"));
    let body = quoted.strip_prefix('"').and_then(|s| s.strip_suffix('"')).unwrap_or(&quoted);
    format!("string({total_chars} chars: \"{body}...\")")
}

fn preview_inner(
    heap: &Heap,
    value: &VmValue,
    opts: InspectOptions,
    depth: usize,
    active: &mut BTreeSet<HeapId>,
) -> String {
    if let VmValue::Reference(id) = value {
        if let Some(inner) = heap.boxed_value(*id) {
            return preview_inner(heap, inner, opts, depth, active);
        }
    }
    match value {
        VmValue::Undefined => "undefined".into(),
        VmValue::Null => "null".into(),
        VmValue::Symbol(_) => "Symbol()".into(),
        VmValue::Boolean(b) => b.to_string(),
        VmValue::Number(n) => number_to_string(n.get()),
        VmValue::String(text) => preview_string(text, opts.max_string_chars),
        VmValue::Utf16(units) => preview_string(&String::from_utf16_lossy(units), opts.max_string_chars),
        VmValue::Promise(_) => "Promise".into(),
        VmValue::Reference(id) => preview_reference(heap, *id, opts, depth, active),
    }
}

fn preview_reference(
    heap: &Heap,
    id: HeapId,
    opts: InspectOptions,
    depth: usize,
    active: &mut BTreeSet<HeapId>,
) -> String {
    let Ok(node) = heap.get(id) else {
        return "[unknown]".into();
    };
    if !active.insert(id) {
        return "[Circular]".into();
    }
    let rendered = match node {
        HeapNode::Array(items) => {
            if items.is_empty() {
                "[]".into()
            } else if depth >= opts.max_depth {
                format!("Array({})", items.len())
            } else {
                let mut parts = Vec::new();
                for (i, item) in items.iter().take(opts.max_items).enumerate() {
                    if heap.has_array_index(id, i).unwrap_or(false) {
                        parts.push(preview_inner(heap, item, opts, depth + 1, active));
                    } else {
                        parts.push("<empty>".into());
                    }
                    if parts.iter().map(String::len).sum::<usize>() > opts.max_total_chars {
                        break;
                    }
                }
                if items.len() > parts.len() {
                    parts.push(format!("+{} more", items.len() - parts.len()));
                }
                format!("Array({}) [{}]", items.len(), parts.join(", "))
            }
        }
        HeapNode::Object(props) => {
            if let Some(ms) = heap.date_value(id) {
                format!("Date({})", super::js_date::display(ms))
            } else if let Ok(Some(err)) = error_string(heap, id, &mut BTreeSet::new(), 0, &mut ToStringBudget::default()) {
                // The preview already holds `id` in its own `active` set, so the
                // error text gets a fresh cycle set; `error_string` still bounds
                // it by cycle and by MAX_TO_STRING_DEPTH.
                clamp_chars(&err, opts.max_string_chars + 32)
            } else if let Some((pat, flags)) = heap.regex_parts(id) {
                format!("/{pat}/{flags}")
            } else if props.is_empty() {
                "{}".into()
            } else if depth >= opts.max_depth {
                let keys = props.iter().take(opts.max_items).map(|(k, _)| k.as_str()).collect::<Vec<_>>();
                let extra = props.len().saturating_sub(keys.len());
                if extra > 0 {
                    format!("Object({} keys: {}, +{extra} more)", props.len(), keys.join(", "))
                } else {
                    format!("Object({} keys: {})", props.len(), keys.join(", "))
                }
            } else {
                let mut parts = Vec::new();
                for (k, v) in props.iter().take(opts.max_items) {
                    let val = preview_inner(heap, v, opts, depth + 1, active);
                    parts.push(format!("{k}: {val}"));
                    if parts.iter().map(String::len).sum::<usize>() > opts.max_total_chars {
                        break;
                    }
                }
                if props.len() > parts.len() {
                    parts.push(format!("+{} more", props.len() - parts.len()));
                }
                format!("{{{}}}", parts.join(", "))
            }
        }
        HeapNode::Collection(c) => {
            let label = c.kind.name();
            if c.size == 0 || depth >= opts.max_depth {
                format!("{label}({})", c.size)
            } else {
                let mut parts = Vec::new();
                for (k, v) in c.entries.iter().flatten().take(opts.max_items) {
                    let ks = preview_inner(heap, k, opts, depth + 1, active);
                    if c.kind.map() {
                        let vs = preview_inner(heap, v, opts, depth + 1, active);
                        parts.push(format!("{ks} => {vs}"));
                    } else {
                        parts.push(ks);
                    }
                    if parts.iter().map(String::len).sum::<usize>() > opts.max_total_chars {
                        break;
                    }
                }
                if c.size > parts.len() {
                    parts.push(format!("+{} more", c.size - parts.len()));
                }
                format!("{label}({}) {{{}}}", c.size, parts.join(", "))
            }
        }
        HeapNode::Iterator(it) => format!("[object {}]", it.tag),
        HeapNode::Closure { function, .. } => {
            let n = function_name(function);
            if n.is_empty() { "[Function]".into() } else { format!("function {n}()") }
        }
        HeapNode::Native(name) => format!("function {}() {{ [native] }}", function_name(name)),
        HeapNode::BoundFunction { name, .. } => {
            if name.is_empty() { "function bound()".into() } else { format!("function bound {name}()") }
        }
        HeapNode::Promise { outcome, .. } => {
            if outcome.is_some() { "Promise { <settled> }".into() } else { "Promise { <pending> }".into() }
        }
        HeapNode::PromiseCapability { .. } | HeapNode::PromiseResolver { .. } | HeapNode::Environment { .. } => {
            "[object Object]".into()
        }
    };
    active.remove(&id);
    rendered
}

/// Produce a bounded Chrome-DevTools-style inspection preview of any VM value.
pub(super) fn preview(heap: &Heap, value: &VmValue, opts: InspectOptions) -> String {
    clamp_chars(&preview_inner(heap, value, opts, 0, &mut BTreeSet::new()), opts.max_total_chars)
}




pub(super) fn inspect_older_binding(heap: &Heap, value: &VmValue) -> String {
    preview(
        heap,
        value,
        InspectOptions {
            max_depth: 2,
            max_items: 8,
            max_string_chars: 120,
            max_total_chars: 600,
        },
    )
}

/// ToPrimitive: objects and arrays become their string form, as for plain
/// objects whose valueOf returns the object itself.
pub(super) fn to_primitive(heap: &Heap, value: &VmValue) -> Result<VmValue> {
    if let VmValue::Reference(id) = value {
        if let Some(value) = heap.boxed_value(*id) {
            return Ok(value.clone());
        }
    }
    Ok(match value {
        VmValue::Reference(_) | VmValue::Promise(_) => VmValue::String(to_string(heap, value)?),
        other => other.clone(),
    })
}

/// Date's default primitive hint is string; arithmetic and relational
/// operations instead request its internal numeric time value.
pub(super) fn to_numeric_primitive(heap: &Heap, value: &VmValue) -> Result<VmValue> {
    if let VmValue::Reference(id) = value {
        if let Some(ms) = heap.date_value(*id) {
            return Ok(VmValue::Number(super::heap::JsNumber::new(ms)));
        }
    }
    to_primitive(heap, value)
}

/// ToNumber, including ToPrimitive for objects and arrays.
pub(super) fn to_number(heap: &Heap, value: &VmValue) -> Result<f64> {
    Ok(match value {
        VmValue::Symbol(_) => anyhow::bail!("TypeError: Cannot convert a Symbol value to a number"),
        VmValue::Undefined => f64::NAN,
        VmValue::Null => 0.0,
        VmValue::Boolean(value) => {
            if *value {
                1.0
            } else {
                0.0
            }
        }
        VmValue::Number(value) => value.get(),
        VmValue::String(value) => string_to_number(value),
        VmValue::Utf16(_) => f64::NAN,
        VmValue::Reference(_) | VmValue::Promise(_) => match to_numeric_primitive(heap, value)? {
            VmValue::Number(n) => n.get(),
            value => string_to_number(&to_string(heap, &value)?),
        },
    })
}

/// IsStrictlyEqual: numbers by IEEE value, everything else by identity.
pub(super) fn strict_equal(a: &VmValue, b: &VmValue) -> bool {
    match (a, b) {
        (VmValue::Number(a), VmValue::Number(b)) => a.get() == b.get(),
        _ => a == b,
    }
}

/// IsLooselyEqual for the value kinds of this runtime.
pub(super) fn loose_equal(heap: &Heap, a: &VmValue, b: &VmValue) -> Result<bool> {
    use VmValue as V;
    let object = |v: &VmValue| matches!(v, V::Reference(_) | V::Promise(_));
    Ok(match (a, b) {
        (V::Undefined | V::Null, V::Undefined | V::Null) => true,
        (V::Undefined | V::Null, _) | (_, V::Undefined | V::Null) => false,
        _ if std::mem::discriminant(a) == std::mem::discriminant(b) => strict_equal(a, b),
        (V::Number(x), V::String(y)) => x.get() == string_to_number(y),
        (V::String(x), V::Number(y)) => string_to_number(x) == y.get(),
        (V::Boolean(_), _) => {
            let number = V::Number(super::heap::JsNumber::new(to_number(heap, a)?));
            loose_equal(heap, &number, b)?
        }
        (_, V::Boolean(_)) => {
            let number = V::Number(super::heap::JsNumber::new(to_number(heap, b)?));
            loose_equal(heap, a, &number)?
        }
        _ if object(a) && !object(b) => loose_equal(heap, &to_primitive(heap, a)?, b)?,
        _ if object(b) && !object(a) => loose_equal(heap, a, &to_primitive(heap, b)?)?,
        _ => false,
    })
}

/// ToIntegerOrInfinity.
pub(super) fn integer_or_infinity(number: f64) -> f64 {
    if number.is_nan() {
        0.0
    } else if number.is_infinite() {
        number
    } else {
        number.trunc()
    }
}

/// A relative start/end position (slice, splice, fill, at...), clamped to
/// [0, length].
pub(super) fn relative_position(number: f64, length: usize) -> usize {
    let relative = integer_or_infinity(number);
    if relative < 0.0 {
        (length as f64 + relative).max(0.0) as usize
    } else {
        relative.min(length as f64) as usize
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_print_like_javascript() {
        // Expected strings come from Node.js 24 String(n).
        let cases = [
            (0.0, "0"),
            (-0.0, "0"),
            (1.5, "1.5"),
            (0.1 + 0.2, "0.30000000000000004"),
            (1e21, "1e+21"),
            (1e-7, "1e-7"),
            (123456789012345680000.0, "123456789012345680000"),
            (1.5e-10, "1.5e-10"),
            (9007199254740992.0, "9007199254740992"),
            (0.000001, "0.000001"),
            (1e20, "100000000000000000000"),
            (-1e21, "-1e+21"),
            (f64::NAN, "NaN"),
            (f64::INFINITY, "Infinity"),
            (f64::NEG_INFINITY, "-Infinity"),
            (100.0, "100"),
            (1.0 / 3.0, "0.3333333333333333"),
            (5e-324, "5e-324"),
            (1.7976931348623157e308, "1.7976931348623157e+308"),
        ];
        for (number, expected) in cases {
            assert_eq!(number_to_string(number), expected, "{number:?}");
        }
    }

    #[test]
    fn strings_convert_to_numbers_like_javascript() {
        // Expected values come from Node.js 24 Number(s).
        let cases: [(&str, f64); 18] = [
            ("", 0.0),
            ("  12  ", 12.0),
            ("0x1A", 26.0),
            ("-0x10", f64::NAN),
            ("0b101", 5.0),
            ("0o17", 15.0),
            ("Infinity", f64::INFINITY),
            ("-Infinity", f64::NEG_INFINITY),
            ("+Infinity", f64::INFINITY),
            ("inf", f64::NAN),
            ("nan", f64::NAN),
            ("1e3", 1000.0),
            (".5", 0.5),
            ("5.", 5.0),
            ("1_000", f64::NAN),
            (" \n\t42\n", 42.0),
            ("12px", f64::NAN),
            ("  7 \u{FEFF}", 7.0),
        ];
        for (text, expected) in cases {
            let actual = string_to_number(text);
            assert!(
                actual == expected || (actual.is_nan() && expected.is_nan()),
                "{text:?}: {actual}"
            );
        }
    }
}
