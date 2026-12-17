//! Agent-facing `degraded_hints`: the hints mirror `degraded_reasons` one-to-one by index.
//!
//! * `degraded_hints[i].reason_code` is `reason_codes::classify(degraded_reasons[i])`; the raw
//!   reasons keep their text, order and position.
//! * `message` is the registry's static text: no paths, no drawing content, no runtime values.
//! * `suggested_call` is null unless a narrower call can be built from the request itself.
//! * Hints sit directly after `degraded_reasons`, on the result root and on each entry of the
//!   per-layout containers; other nested objects are not visited.

use cad_plugin_api::reason_codes;
use serde_json::{Map, Value};

/// Response field that carries the hints.
pub const HINTS_FIELD: &str = "degraded_hints";
/// Response field the hints mirror.
pub const REASONS_FIELD: &str = "degraded_reasons";
/// Per-layout arrays whose entries carry their own `degraded_reasons`.
const CONTAINERS: [&str; 2] = ["layouts_data", "layouts_inspected"];

/// One hint per reason, in reason order. A reason that is not a string is unclassified.
pub fn degraded_hints(reasons: &[Value]) -> Vec<Value> {
    reasons
        .iter()
        .map(|r| {
            let code = reason_codes::classify(r.as_str().unwrap_or(""));
            serde_json::json!({
                "reason_code": code.as_str(),
                "message": code.message(),
                "suggested_call": null,
            })
        })
        .collect()
}

/// Mirror `degraded_reasons` into `degraded_hints` on the result root and on every object
/// entry of the per-layout containers. Non-object values are left untouched.
pub fn attach_degraded_hints(value: &mut Value) {
    let Some(obj) = value.as_object_mut() else {
        return;
    };
    attach_degraded_hints_map(obj);
    for container in CONTAINERS {
        if let Some(entries) = obj.get_mut(container).and_then(Value::as_array_mut) {
            for entry in entries.iter_mut().filter_map(Value::as_object_mut) {
                attach_degraded_hints_map(entry);
            }
        }
    }
}

/// Rebuild the hints of one object from its `degraded_reasons` array and place them directly
/// after it; an object without a reasons array keeps no hints.
pub(crate) fn attach_degraded_hints_map(obj: &mut Map<String, Value>) {
    obj.shift_remove(HINTS_FIELD);
    let Some(at) = obj.keys().position(|k| k == REASONS_FIELD) else {
        return;
    };
    let Some(reasons) = obj.get(REASONS_FIELD).and_then(Value::as_array) else {
        return;
    };
    let hints = Value::Array(degraded_hints(reasons));
    obj.shift_insert(at + 1, HINTS_FIELD.to_owned(), hints);
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn keys(value: &Value) -> Vec<&str> {
        value.as_object().expect("object").keys().map(String::as_str).collect()
    }

    fn hint(reason: &str) -> Value {
        let code = reason_codes::classify(reason);
        json!({"reason_code": code.as_str(), "message": code.message(), "suggested_call": null})
    }

    #[test]
    fn hints_mirror_reasons_by_index() {
        let reasons = [json!("missing_xrefs(2)"), json!("xref_blocked_by_sandbox(1)")];
        let expected = [
            ("missing_xrefs(2)", "missing_xrefs"),
            ("xref_blocked_by_sandbox(1)", "xref_blocked_by_sandbox"),
        ];
        let hints = degraded_hints(&reasons);
        assert_eq!(hints.len(), 2);
        for (h, (reason, code)) in hints.iter().zip(expected) {
            assert_eq!(keys(h), ["reason_code", "message", "suggested_call"]);
            assert_eq!(h["reason_code"], code);
            assert_eq!(h["reason_code"], reason_codes::classify(reason).as_str());
            assert_eq!(h["message"], reason_codes::classify(reason).message());
            assert!(h.as_object().expect("object").contains_key("suggested_call"));
            assert!(h["suggested_call"].is_null());
        }
    }

    #[test]
    fn non_string_reason_is_unclassified() {
        let hints = degraded_hints(&[json!(1)]);
        assert_eq!(hints.len(), 1);
        assert_eq!(hints[0]["reason_code"], "unclassified");
        assert_eq!(hints[0]["message"], reason_codes::ReasonCode::Unclassified.message());
    }

    #[test]
    fn hints_follow_reasons() {
        let mut value = json!({"ok": true, "degraded_reasons": ["x"], "z": 1});
        attach_degraded_hints(&mut value);
        assert_eq!(keys(&value), ["ok", REASONS_FIELD, HINTS_FIELD, "z"]);
        assert_eq!(value[REASONS_FIELD], json!(["x"]));
        assert_eq!(value[HINTS_FIELD], json!([hint("x")]));
    }

    #[test]
    fn stale_hints_are_replaced_in_place() {
        let reasons = json!(["missing_xrefs(1)", "cancelled"]);
        let expected = json!([hint("missing_xrefs(1)"), hint("cancelled")]);
        // stale hints already follow the reasons: rebuilt where they are
        let stale = json!([{"reason_code": "stale"}]);
        let mut value = json!({"ok": true, "degraded_reasons": reasons, "degraded_hints": stale, "z": 1});
        attach_degraded_hints(&mut value);
        assert_eq!(keys(&value), ["ok", REASONS_FIELD, HINTS_FIELD, "z"]);
        assert_eq!(value[HINTS_FIELD], expected);
        // stale hints elsewhere: moved to follow the reasons
        for mut value in [
            json!({"degraded_hints": [], "ok": true, "degraded_reasons": reasons, "z": 1}),
            json!({"ok": true, "degraded_reasons": reasons, "z": 1, "degraded_hints": []}),
        ] {
            attach_degraded_hints(&mut value);
            assert_eq!(keys(&value), ["ok", REASONS_FIELD, HINTS_FIELD, "z"]);
            assert_eq!(value[REASONS_FIELD], reasons);
            assert_eq!(value[HINTS_FIELD], expected);
        }
    }

    #[test]
    fn hints_without_reasons_are_removed() {
        for mut value in [
            json!({"ok": true, "degraded_hints": [hint("x")], "z": 1}),
            json!({"ok": true, "degraded_hints": [hint("x")], "degraded_reasons": null, "z": 1}),
        ] {
            let had_reasons = value.as_object().expect("object").contains_key(REASONS_FIELD);
            attach_degraded_hints(&mut value);
            let obj = value.as_object().expect("object");
            assert!(!obj.contains_key(HINTS_FIELD));
            assert_eq!(obj.contains_key(REASONS_FIELD), had_reasons);
        }
    }

    #[test]
    fn empty_reasons_give_empty_hints() {
        let mut value = json!({"ok": true, "degraded_reasons": []});
        attach_degraded_hints(&mut value);
        assert_eq!(keys(&value), ["ok", REASONS_FIELD, HINTS_FIELD]);
        assert_eq!(value[HINTS_FIELD], json!([]));
    }

    #[test]
    fn containers_are_visited_one_level() {
        let nested = json!({"degraded_reasons": ["missing_xrefs(1)"]});
        let mut value = json!({
            "ok": true,
            "aec": nested,
            "layouts_data": [
                {"layout": "A", "degraded_reasons": ["missing_xrefs(1)"], "frames": nested, "aec": nested},
                {"layout": "B"},
            ],
            "layouts_inspected": [{"degraded_reasons": ["cancelled"], "z": 1}, 3],
        });
        attach_degraded_hints(&mut value);
        let root = value.as_object().expect("object");
        assert!(!root.contains_key(HINTS_FIELD));
        assert_eq!(value["aec"], nested);
        let first = &value["layouts_data"][0];
        assert_eq!(keys(first), ["layout", REASONS_FIELD, HINTS_FIELD, "frames", "aec"]);
        assert_eq!(first[HINTS_FIELD], json!([hint("missing_xrefs(1)")]));
        assert_eq!(first["frames"], nested);
        assert_eq!(first["aec"], nested);
        assert_eq!(value["layouts_data"][1], json!({"layout": "B"}));
        assert_eq!(keys(&value["layouts_inspected"][0]), [REASONS_FIELD, HINTS_FIELD, "z"]);
        assert_eq!(value["layouts_inspected"][0][HINTS_FIELD], json!([hint("cancelled")]));
        assert_eq!(value["layouts_inspected"][1], 3);
    }

    #[test]
    fn non_object_is_noop() {
        for original in [json!([{"degraded_reasons": ["x"]}]), json!("text"), json!(null)] {
            let mut value = original.clone();
            attach_degraded_hints(&mut value);
            assert_eq!(value, original);
        }
    }
}
