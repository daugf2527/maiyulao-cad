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
use std::path::Path;

/// Response field that carries the hints.
pub const HINTS_FIELD: &str = "degraded_hints";
/// Response field the hints mirror.
pub const REASONS_FIELD: &str = "degraded_reasons";
/// Per-layout arrays whose entries carry their own `degraded_reasons`.
const CONTAINERS: [&str; 2] = ["layouts_data", "layouts_inspected"];
/// Default `limit` of `cad_query` and `cad_measure`.
const DEFAULT_LIMIT: u64 = 200;
/// Default `max_anomalies` of `cad_audit`.
const DEFAULT_MAX_ANOMALIES: u64 = 150;
/// Approximate JSON bytes per inspect budget token.
const BYTES_PER_TOKEN: u128 = 4;

/// Return whether `path` has a `.dst` AutoCAD Sheet Set extension (case-insensitive).
pub fn is_dst_path(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("dst"))
}

/// A narrower call for a read-only result that exceeded the MCP result limit, built from the
/// request alone: `{tool, arguments}`, where `arguments` is a copy of `args` with one
/// narrowing key replaced in place or appended. Counts are taken from what the result
/// actually returned, so a scaled count is below what the call already got. `value` is the
/// oversized result, `result_bytes` the whole frame the call yields as `tools/call` in this
/// session, `limit_bytes` the frame cap, and `structured` tells that such a frame carries the
/// result twice (text and `structuredContent`). Returns `None` when the request has nothing
/// left to narrow.
pub fn output_too_large_call(
    tool: &str,
    args: &Value,
    value: &Value,
    result_bytes: usize,
    limit_bytes: usize,
    structured: bool,
) -> Option<Value> {
    let uint = |v: &Value, key: &str| v.get(key).and_then(Value::as_u64);
    let flag = |key: &str| args.get(key) == Some(&Value::Bool(true));
    let is_dst = args
        .get("file")
        .and_then(Value::as_str)
        .is_some_and(|f| is_dst_path(Path::new(f.trim())));
    // A scaled count only narrows when it ends up below the current one.
    let narrower = |cur: u64| Some(scale(cur, limit_bytes, result_bytes)).filter(|&n| n < cur);
    // The rows in effect: `limit` 0 means unlimited and the result's `returned` count stands
    // in for it; a larger limit than the rows returned counts as those rows.
    let returned = uint(value, "returned");
    let limit = || match uint(args, "limit").unwrap_or(DEFAULT_LIMIT) {
        0 => returned,
        n => Some(returned.map_or(n, |r| n.min(r))),
    };
    let (key, narrowed): (&str, Value) = match tool {
        "cad_inspect" => {
            if is_dst || value.get("catalog_json_path").is_some() {
                return None;
            }
            let copies: u128 = if structured { 2 } else { 1 };
            let cap = (limit_bytes as u128 * 8 / (10 * BYTES_PER_TOKEN * copies)).max(1);
            let cap = u64::try_from(cap).unwrap_or(u64::MAX);
            // budget_tokens 0 means no budget.
            let budget = match uint(args, "budget_tokens").filter(|&b| b > 0 && b <= cap) {
                Some(b) => narrower(b)?,
                None => cap,
            };
            ("budget_tokens", budget.into())
        }
        "cad_query" => match narrower(limit()?) {
            Some(n) => ("limit", n.into()),
            None if flag("include_points") => ("include_points", false.into()),
            None => return None,
        },
        "cad_measure" => {
            let loops = flag("loops");
            // As in the tool, a boolean `no_vertices` takes precedence over `include_vertices`
            // (which defaults to true); the suggestion flips whichever one is in effect.
            let no_vertices = args.get("no_vertices").and_then(Value::as_bool);
            let vertices = match no_vertices {
                Some(no) => !no,
                None => args.get("include_vertices") != Some(&Value::Bool(false)),
            };
            if loops && vertices {
                match no_vertices {
                    Some(_) => ("no_vertices", true.into()),
                    None => ("include_vertices", false.into()),
                }
            } else if loops || flag("instances") {
                ("limit", narrower(limit()?)?.into())
            } else {
                return None;
            }
        }
        "cad_audit" => {
            if is_dst || value.get("mode").and_then(Value::as_str) == Some("project_graph") {
                return None;
            }
            let all = args
                .get("layout")
                .and_then(Value::as_str)
                .is_some_and(|l| l.trim().eq_ignore_ascii_case("all"));
            match value.pointer("/layouts_data/0/active_layout").and_then(Value::as_str) {
                Some(first) if all => ("layout", first.into()),
                _ => {
                    // Fewer anomalies than the cap count as the reported total.
                    let cur = uint(args, "max_anomalies").unwrap_or(DEFAULT_MAX_ANOMALIES);
                    let cur = uint(value, "dim_anomalies_total").map_or(cur, |t| cur.min(t));
                    ("max_anomalies", narrower(cur)?.into())
                }
            }
        }
        _ => return None,
    };
    Some(serde_json::json!({"tool": tool, "arguments": with_arg(args, key, narrowed)}))
}

/// `max(1, cur × limit × 8 / (result × 10))` in integer arithmetic: the count whose share
/// of a `result`-byte frame fills about 80% of `limit`.
fn scale(cur: u64, limit: usize, result: usize) -> u64 {
    let num = u128::from(cur).saturating_mul(limit as u128).saturating_mul(8);
    let den = (result as u128).max(1) * 10;
    u64::try_from(num / den).unwrap_or(u64::MAX).max(1)
}

/// `args` with `key` set to `v`: an existing key keeps its position, a new key goes last.
/// Arguments that are not an object count as an empty object.
fn with_arg(args: &Value, key: &str, v: Value) -> Value {
    let mut out = args.as_object().cloned().unwrap_or_default();
    out.insert(key.to_owned(), v);
    Value::Object(out)
}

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
pub fn attach_degraded_hints_map(obj: &mut Map<String, Value>) {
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

    /// An omitted `limit` / `max_anomalies` is narrowed from these fallbacks, so they must stay
    /// equal to the defaults the tools declare; otherwise the hint starts from a count the call
    /// never used and can suggest a value that is not narrower than the real default.
    #[test]
    fn fallback_defaults_match_declared_defaults() {
        let declared = |tool: &str, key: &str| -> u64 {
            let spec = cad_plugin_api::COMMAND_SPECS
                .iter()
                .find(|s| s.mcp_tool_name == tool)
                .unwrap_or_else(|| panic!("{tool} is a core tool"));
            let arg = spec
                .args
                .iter()
                .find(|a| a.name == key)
                .unwrap_or_else(|| panic!("{tool} declares {key}"));
            arg.default_json
                .and_then(|d| d.parse().ok())
                .unwrap_or_else(|| panic!("{tool}.{key} has an integer default"))
        };
        assert_eq!(declared("cad_query", "limit"), DEFAULT_LIMIT);
        assert_eq!(declared("cad_measure", "limit"), DEFAULT_LIMIT);
        assert_eq!(declared("cad_audit", "max_anomalies"), DEFAULT_MAX_ANOMALIES);
    }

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

    /// Default MCP result limit (6 MiB).
    const L6: usize = 6_291_456;
    /// 1 MiB.
    const L1: usize = 1_048_576;

    fn suggest(tool: &str, args: &Value, value: &Value, result: usize, limit: usize) -> Option<Value> {
        output_too_large_call(tool, args, value, result, limit, false)
    }

    fn expected(tool: &str, arguments: Value) -> Option<Value> {
        Some(json!({"tool": tool, "arguments": arguments}))
    }

    #[test]
    fn inspect_budget_tokens_from_limit() {
        let args = json!({"file": "a.dwg", "full": true});
        let ok = json!({"ok": true});
        let plain = output_too_large_call("cad_inspect", &args, &ok, 9_000_000, L6, false);
        let want = |budget: u64| {
            expected("cad_inspect", json!({"file": "a.dwg", "full": true, "budget_tokens": budget}))
        };
        assert_eq!(plain, want(1_258_291));
        let structured = output_too_large_call("cad_inspect", &args, &ok, 9_000_000, L6, true);
        assert_eq!(structured, want(629_145));
        // budget_tokens 0 means no budget, and a budget above the cap is lowered to it
        for budget in [0, 2_000_000] {
            let args = json!({"file": "a.dwg", "full": true, "budget_tokens": budget});
            assert_eq!(suggest("cad_inspect", &args, &ok, 9_000_000, L6), want(1_258_291));
        }
    }

    #[test]
    fn inspect_scales_existing_budget() {
        let ok = json!({"ok": true});
        let args = json!({"file": "a.dwg", "budget_tokens": 1000});
        let want = expected("cad_inspect", json!({"file": "a.dwg", "budget_tokens": 629}));
        assert_eq!(suggest("cad_inspect", &args, &ok, 8_000_000, L6), want);
        // a budget of one token cannot shrink
        let args = json!({"file": "a.dwg", "budget_tokens": 1});
        assert_eq!(suggest("cad_inspect", &args, &ok, 8_000_000, L6), None);
    }

    #[test]
    fn inspect_dst_has_no_call() {
        let ok = json!({"ok": true});
        for file in ["set.dst", "SET.DST"] {
            assert_eq!(suggest("cad_inspect", &json!({"file": file}), &ok, 8_000_000, L6), None);
        }
        let catalog = json!({"ok": true, "catalog_json_path": "c/catalog.json"});
        assert_eq!(suggest("cad_inspect", &json!({"file": "dir"}), &catalog, 8_000_000, L6), None);
    }

    #[test]
    fn query_scales_returned_when_unlimited() {
        let args = json!({"file": "a.dwg", "limit": 0});
        let value = json!({"ok": true, "returned": 5000});
        let want = expected("cad_query", json!({"file": "a.dwg", "limit": 1258}));
        assert_eq!(suggest("cad_query", &args, &value, 20_000_000, L6), want);
        // without a returned count there is nothing to scale
        assert_eq!(suggest("cad_query", &args, &json!({"ok": true}), 20_000_000, L6), None);
    }

    #[test]
    fn query_default_limit() {
        let args = json!({"file": "a.dwg"});
        let want = expected("cad_query", json!({"file": "a.dwg", "limit": 80}));
        assert_eq!(suggest("cad_query", &args, &json!({"ok": true}), 12_582_912, L6), want);
    }

    #[test]
    fn query_falls_back_to_include_points() {
        let args = json!({"file": "a.dwg", "limit": 1, "include_points": true});
        let want = expected("cad_query", json!({"file": "a.dwg", "limit": 1, "include_points": false}));
        assert_eq!(suggest("cad_query", &args, &json!({"ok": true}), 2_000_000, L1), want);
    }

    #[test]
    fn query_without_narrowing_is_none() {
        for args in [
            json!({"file": "a.dwg", "limit": 1}),
            json!({"file": "a.dwg", "limit": 1, "include_points": false}),
        ] {
            assert_eq!(suggest("cad_query", &args, &json!({"ok": true}), 2_000_000, L1), None);
        }
    }

    #[test]
    fn measure_drops_vertices_first() {
        let ok = json!({"ok": true});
        for args in [
            json!({"file": "a.dwg", "loops": true}),
            json!({"file": "a.dwg", "loops": true, "include_vertices": true, "limit": 500}),
        ] {
            let mut arguments = args.clone();
            arguments["include_vertices"] = json!(false);
            let want = expected("cad_measure", arguments);
            assert_eq!(suggest("cad_measure", &args, &ok, 12_582_912, L6), want);
        }
    }

    #[test]
    fn measure_scales_limit_after_vertices() {
        let ok = json!({"ok": true});
        let args = json!({"file": "a.dwg", "loops": true, "include_vertices": false});
        let want = expected(
            "cad_measure",
            json!({"file": "a.dwg", "loops": true, "include_vertices": false, "limit": 80}),
        );
        assert_eq!(suggest("cad_measure", &args, &ok, 12_582_912, L6), want);
        let args = json!({"file": "a.dwg", "instances": true});
        let want = expected("cad_measure", json!({"file": "a.dwg", "instances": true, "limit": 80}));
        assert_eq!(suggest("cad_measure", &args, &ok, 12_582_912, L6), want);
    }

    #[test]
    fn measure_plain_is_none() {
        let ok = json!({"ok": true});
        for args in [json!({"file": "a.dwg"}), json!({"file": "a.dwg", "loops": false, "limit": 500})] {
            assert_eq!(suggest("cad_measure", &args, &ok, 12_582_912, L6), None);
        }
    }

    #[test]
    fn audit_picks_first_layout() {
        let value = json!({
            "ok": true,
            "layouts_data": [{"active_layout": "Model"}, {"active_layout": "Sheet1"}],
        });
        for layout in ["all", "ALL"] {
            let args = json!({"file": "a.dwg", "layout": layout, "max_anomalies": 10});
            let want =
                expected("cad_audit", json!({"file": "a.dwg", "layout": "Model", "max_anomalies": 10}));
            assert_eq!(suggest("cad_audit", &args, &value, 10_000_000, L6), want);
        }
    }

    #[test]
    fn audit_scales_max_anomalies() {
        let ok = json!({"ok": true});
        let args = json!({"file": "a.dwg"});
        let want = expected("cad_audit", json!({"file": "a.dwg", "max_anomalies": 75}));
        assert_eq!(suggest("cad_audit", &args, &ok, 10_000_000, L6), want);
    }

    #[test]
    fn audit_project_graph_is_none() {
        let graph = json!({"ok": true, "mode": "project_graph"});
        assert_eq!(suggest("cad_audit", &json!({"file": "dir"}), &graph, 10_000_000, L6), None);
        let ok = json!({"ok": true});
        assert_eq!(suggest("cad_audit", &json!({"file": "set.dst"}), &ok, 10_000_000, L6), None);
    }

    #[test]
    fn diff_render_and_legacy_are_none() {
        let args = json!({"file": "a.dwg", "file_a": "a.dwg", "file_b": "b.dwg", "out": "o.jpg", "limit": 0});
        let value = json!({"ok": true, "returned": 5000});
        for tool in ["cad_diff", "cad_render", "cad_crop", "cad_stats", "cad_loops", "cad_search"] {
            assert_eq!(output_too_large_call(tool, &args, &value, 20_000_000, L6, true), None, "{tool}");
        }
    }

    #[test]
    fn arguments_keep_other_keys_and_order() {
        let args = json!({"file": "f", "limit": 0, "offset": 10});
        let value = json!({"ok": true, "returned": 5000});
        let call = suggest("cad_query", &args, &value, 20_000_000, L6).expect("a narrower call");
        assert_eq!(keys(&call), ["tool", "arguments"]);
        assert_eq!(keys(&call["arguments"]), ["file", "limit", "offset"]);
        assert_eq!(call["arguments"], json!({"file": "f", "limit": 1258, "offset": 10}));
        // arguments that are not an object count as empty
        let call = suggest("cad_audit", &json!(null), &json!({"ok": true}), 10_000_000, L6);
        assert_eq!(call, expected("cad_audit", json!({"max_anomalies": 75})));
    }

    #[test]
    fn query_scales_the_returned_count_not_the_requested_limit() {
        // A limit far above the rows returned scales those rows: 48077 × L6 × 8 / (77459740 × 10).
        let args = json!({"file": "a.dwg", "limit": 1_000_000});
        let value = json!({"ok": true, "returned": 48077});
        let want = expected("cad_query", json!({"file": "a.dwg", "limit": 3123}));
        assert_eq!(suggest("cad_query", &args, &value, 77_459_740, L6), want);
    }

    #[test]
    fn query_falls_back_to_include_points_when_rows_cannot_shrink() {
        // One row returned cannot shrink, whatever the requested limit.
        let args = json!({"file": "a.dwg", "limit": 1_000_000, "include_points": true});
        let want = expected(
            "cad_query",
            json!({"file": "a.dwg", "limit": 1_000_000, "include_points": false}),
        );
        assert_eq!(suggest("cad_query", &args, &json!({"returned": 1}), 2 * L1, L1), want);
    }

    #[test]
    fn measure_follows_no_vertices_precedence() {
        // Vertices already dropped by no_vertices: only the rows returned are narrowed.
        let args = json!({"file": "a.dwg", "loops": true, "no_vertices": true, "limit": 0});
        let call = suggest("cad_measure", &args, &json!({"returned": 5000}), 2 * L1, L1)
            .expect("a narrower call");
        let arguments = &call["arguments"];
        assert_eq!(keys(arguments), ["file", "loops", "no_vertices", "limit"]);
        assert_eq!(arguments["no_vertices"], json!(true));
        let limit = arguments["limit"].as_u64().expect("an integer limit");
        assert!(limit > 0 && limit < 5000, "limit {limit}");
        // A boolean no_vertices overrides include_vertices, so it is the key that changes.
        let args = json!({"file": "a.dwg", "loops": true, "no_vertices": false, "include_vertices": true});
        let want = expected(
            "cad_measure",
            json!({"file": "a.dwg", "loops": true, "no_vertices": true, "include_vertices": true}),
        );
        let call = suggest("cad_measure", &args, &json!({"ok": true}), 2 * L1, L1);
        assert_eq!(call, want);
        assert_eq!(
            keys(&call.expect("a narrower call")["arguments"]),
            ["file", "loops", "no_vertices", "include_vertices"]
        );
    }

    #[test]
    fn audit_scales_the_reported_total() {
        let args = json!({"file": "a.dwg"});
        let value = json!({"ok": true, "dim_anomalies_total": 40});
        let call = suggest("cad_audit", &args, &value, 2 * L1, L1).expect("a narrower call");
        let max = call["arguments"]["max_anomalies"].as_u64().expect("an integer max_anomalies");
        assert!(max >= 1 && max < 40, "max_anomalies {max}");
        // A single anomaly cannot shrink.
        let value = json!({"ok": true, "dim_anomalies_total": 1});
        assert_eq!(suggest("cad_audit", &args, &value, 2 * L1, L1), None);
    }
}
