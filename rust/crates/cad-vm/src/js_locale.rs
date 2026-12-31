//! Deterministic pure-Rust collation without ICU data tables.
//! Only normalized primitive options reach this module; getters and user
//! coercions run in the prelude's durable VM frames.
use super::heap::{Heap, JsNumber, VmValue};
use super::js_value::{string_units, to_string};
use anyhow::{Result, bail};
use std::cmp::Ordering;

pub(super) fn option(heap: &Heap, value: &VmValue, name: &str) -> Result<VmValue> {
    if let VmValue::Reference(id) = value {
        Ok(heap.own_property(*id, name)?.unwrap_or(VmValue::Undefined))
    } else {
        Ok(VmValue::Undefined)
    }
}

fn compare_numeric(a: &str, b: &str, case_insensitive: bool) -> Ordering {
    let mut ai = a.chars().peekable();
    let mut bi = b.chars().peekable();
    loop {
        match (ai.peek().copied(), bi.peek().copied()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(ac), Some(bc)) if ac.is_ascii_digit() && bc.is_ascii_digit() => {
                let mut an = String::new();
                while let Some(&c) = ai.peek() {
                    if c.is_ascii_digit() {
                        an.push(c);
                        ai.next();
                    } else {
                        break;
                    }
                }
                let mut bn = String::new();
                while let Some(&c) = bi.peek() {
                    if c.is_ascii_digit() {
                        bn.push(c);
                        bi.next();
                    } else {
                        break;
                    }
                }
                let a_trim = an.trim_start_matches('0');
                let b_trim = bn.trim_start_matches('0');
                let ord = a_trim
                    .len()
                    .cmp(&b_trim.len())
                    .then_with(|| a_trim.cmp(b_trim));
                if ord != Ordering::Equal {
                    return ord;
                }
            }
            (Some(ac), Some(bc)) => {
                ai.next();
                bi.next();
                let ord = if case_insensitive {
                    ac.to_ascii_lowercase().cmp(&bc.to_ascii_lowercase())
                } else {
                    ac.cmp(&bc)
                };
                if ord != Ordering::Equal {
                    return ord;
                }
            }
        }
    }
}

pub(super) fn compare(heap: &Heap, args: &[VmValue]) -> Result<VmValue> {
    let a_val = args.first().unwrap_or(&VmValue::Undefined);
    let b_val = args.get(1).unwrap_or(&VmValue::Undefined);
    let opts = args.get(3).unwrap_or(&VmValue::Undefined);
    let numeric = match option(heap, opts, "numeric")? {
        VmValue::Boolean(v) => v,
        VmValue::Undefined => false,
        _ => bail!("TypeError: invalid localeCompare numeric option"),
    };
    let sensitivity = match option(heap, opts, "sensitivity")? {
        VmValue::Undefined => "variant".to_owned(),
        VmValue::String(s) => match s.as_str() {
            "base" | "accent" | "case" | "variant" => s,
            _ => bail!("RangeError: invalid localeCompare sensitivity"),
        },
        _ => bail!("RangeError: invalid localeCompare sensitivity"),
    };
    let case_first = match option(heap, opts, "caseFirst")? {
        VmValue::Undefined => "false".to_owned(),
        VmValue::String(s) => match s.as_str() {
            "upper" | "lower" | "false" => s,
            _ => bail!("RangeError: invalid localeCompare caseFirst"),
        },
        _ => bail!("RangeError: invalid localeCompare caseFirst"),
    };
    let case_insensitive = matches!(sensitivity.as_str(), "base" | "accent");
    let ord = if numeric {
        let a_str = to_string(heap, a_val)?;
        let b_str = to_string(heap, b_val)?;
        compare_numeric(&a_str, &b_str, case_insensitive)
    } else if case_insensitive {
        let a_str = to_string(heap, a_val)?.to_ascii_lowercase();
        let b_str = to_string(heap, b_val)?.to_ascii_lowercase();
        a_str.cmp(&b_str)
    } else if case_first == "lower" {
        let a_str = to_string(heap, a_val)?;
        let b_str = to_string(heap, b_val)?;
        let base = a_str.to_ascii_lowercase().cmp(&b_str.to_ascii_lowercase());
        if base != Ordering::Equal {
            base
        } else {
            b_str.cmp(&a_str)
        }
    } else {
        let au = string_units(heap, a_val)?;
        let bu = string_units(heap, b_val)?;
        au.cmp(&bu)
    };
    Ok(VmValue::Number(JsNumber::new(match ord {
        Ordering::Less => -1.0,
        Ordering::Equal => 0.0,
        Ordering::Greater => 1.0,
    })))
}
