//! Single legal post-serialization JSON projection point (`--fields` & `--budget-tokens`).
//!
//! All default CAD read paths serialize strongly-typed structs directly via
//! `ResponseEnvelope` (in `maiyulao-cad`) without constructing intermediate
//! `serde_json::Value` DOM trees. Only when the caller explicitly requests arbitrary
//! `--fields` filtering or a `--budget-tokens N` cap does a response pass through this module.

use std::collections::{BTreeMap, HashSet};
use std::path::Path;

use serde_json::{Map, Value};

struct CountingWriter(usize);

impl std::io::Write for CountingWriter {
    #[inline]
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0 += buf.len();
        Ok(buf.len())
    }

    #[inline]
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Zero-allocation serialized JSON byte length measurement (replaces `serde_json::to_string(v).len()`).
#[inline]
pub(crate) fn json_byte_len<T: serde::Serialize + ?Sized>(val: &T) -> usize {
    let mut cw = CountingWriter(0);
    if serde_json::to_writer(&mut cw, val).is_ok() {
        cw.0
    } else {
        0
    }
}

/// Parse an optional comma-separated `--fields` list into a lookup set.
pub fn parse_fields_set(fields: Option<&str>) -> Option<HashSet<String>> {
    let raw = fields?;
    let set: HashSet<String> = raw
        .split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    if set.is_empty() {
        None
    } else {
        Some(set)
    }
}

/// Truncate a JSON array in place to at most `cap` entries, returning `(original_len, truncated)`.
pub fn truncate_json_array(val: Option<&mut Value>, cap: usize) -> (usize, bool) {
    let Some(Value::Array(arr)) = val else {
        return (0, false);
    };
    let total = arr.len();
    if total > cap {
        arr.truncate(cap);
        (total, true)
    } else {
        (total, false)
    }
}

/// Narrow projections can skip note extraction entirely. Only include its
/// counts when the caller asks for the notes or their summary.
pub fn wants_design_notes(fields: &HashSet<String>) -> bool {
    fields.contains("design_notes")
        || fields.contains("design_notes_total")
        || fields.contains("design_notes_truncated")
}

/// Project a serialized JSON object to the explicit comma-separated `fields_csv` allowlist
/// while always retaining mandatory envelope/pagination keys (`ok`, `doc_id`, `*_total`,
/// `*_truncated`) and keeping `degraded_reasons` + `degraded_hints` paired.
pub fn project_fields(val: &mut Value, fields_csv: &str) {
    let Some(wanted) = parse_fields_set(Some(fields_csv)) else {
        return;
    };
    let Some(obj) = val.as_object_mut() else {
        return;
    };
    let keep_degraded = wanted.contains("degraded_reasons") || wanted.contains("degraded_hints");
    let keep_note_counts = wants_design_notes(&wanted);
    obj.retain(|k, _| {
        if matches!(k.as_str(), "design_notes_total" | "design_notes_truncated") {
            return keep_note_counts;
        }
        k == "ok"
            || k == "doc_id"
            || k.ends_with("_truncated")
            || k.ends_with("_total")
            || wanted.contains(k.as_str())
            || (keep_degraded && (k == "degraded_reasons" || k == "degraded_hints"))
    });
}

// Recovery hints are copyable across shells. Only print conventional layout
// names literally; uncommon names need the user's shell-specific quoting.
fn inspect_recovery_layout_arg(layout: &str) -> String {
    if !layout.starts_with('-')
        && layout.chars().all(|c| {
            c.is_alphanumeric() || matches!(c, ' ' | '_' | '-' | '.' | '(' | ')' | '\'')
        })
    {
        format!(" --layout \"{layout}\"")
    } else {
        " --layout \"REPLACE WITH EXACT LAYOUT NAME\"".to_string()
    }
}

/// Apply an explicit `--budget-tokens N` cap to a serialized `inspect` JSON value
/// (single-layout when `multi_layout == false`, or `--layout all` envelope when `true`).
pub fn apply_token_budget(
    val: &mut Value,
    budget_tokens: usize,
    file_hint: &str,
    multi_layout: bool,
) {
    if budget_tokens == 0 {
        return;
    }
    let Some(obj) = val.as_object_mut() else {
        return;
    };
    if multi_layout {
        apply_multi_layout_token_budget_map(obj, budget_tokens, file_hint);
    } else {
        apply_inspect_token_budget_map(obj, budget_tokens, file_hint);
    }
}

/// Apply an explicit `--budget-tokens N` cap to a serialized `inspect` JSON object map without
/// altering default JSON field types when `--budget-tokens` is omitted. Prunes in reverse agent
/// priority: duplicate frame payloads / `dynamic_fields` -> bulky arrays (`ole_tables`, `dims`,
/// `texts`, `sub_views`, tables, `design_notes`) -> native enrichments (`custom_object_enablers`,
/// `underlays_and_gis`, `layer_states`, etc.) -> secondary count maps -> boilerplate/probe,
/// always preserving `title_block`, bboxes, `degraded_reasons`, `degraded_hints`,
/// `calibrated_scale`, `other_layouts`, and lossless `retrieval_hints`.
pub fn apply_inspect_token_budget_map(
    obj: &mut Map<String, Value>,
    budget_tokens: usize,
    file_hint: &str,
) {
    if budget_tokens == 0 {
        return;
    }
    // Explicit-layout recovery must not switch to the default tab. Leave auto
    // recovery alone: auto Model may also collect certain paper-layout fields.
    let explicit_layout =
        obj.get("layout_selection_reason").and_then(Value::as_str) == Some("explicit_arg");
    let layout_arg = obj
        .get("active_layout")
        .filter(|_| explicit_layout)
        .and_then(Value::as_str)
        .filter(|layout| !layout.is_empty() && !layout.eq_ignore_ascii_case("all"))
        .map_or_else(String::new, inspect_recovery_layout_arg);
    let max_bytes = budget_tokens.saturating_mul(4).max(1024);
    let cur_len = |m: &Map<String, Value>| -> usize { json_byte_len(m) };
    if cur_len(obj) <= max_bytes {
        return;
    }

    let mut pruned: Vec<String> = Vec::new();
    let mut hints: BTreeMap<String, String> = BTreeMap::new();

    // First, so that every older field keeps the space it had under the same budget.
    if obj.shift_remove("linetype_counts").is_some() {
        pruned.push("linetype_counts".to_string());
    }

    // Step 1: Drop redundant copies inside frames[] (preserving design_note_indices & compact frame meta)
    // and dynamic_fields.
    if let Some(fr_obj) = obj.get_mut("frames").and_then(|v| v.as_object_mut()) {
        if let Some(arr) = fr_obj.get_mut("frames").and_then(|v| v.as_array_mut()) {
            let mut stripped_notes = false;
            for f in arr.iter_mut() {
                if let Some(fm) = f.as_object_mut() {
                    if fm.remove("design_notes").is_some() {
                        stripped_notes = true;
                        // A reader of this frame alone must still see that its notes are gone.
                        fm.insert("design_notes_truncated".into(), Value::Bool(true));
                    }
                }
            }
            if stripped_notes {
                pruned.push("frames[].design_notes".to_string());
                hints.insert(
                    "frames[].design_notes".to_string(),
                    "Use top-level design_notes indexed by frames[].design_note_indices"
                        .to_string(),
                );
            }
        }
    }
    if cur_len(obj) > max_bytes
        && obj
            .get("dynamic_fields")
            .and_then(|v| v.as_array())
            .is_some_and(|a| !a.is_empty())
    {
        obj.insert("dynamic_fields".into(), serde_json::json!([]));
        pruned.push("dynamic_fields".to_string());
    }

    // Step 2: Progressively prune bulky arrays (including top-level sub_views and ole_tables) -> design_notes
    let steps: &[(&str, &str, Option<&str>)] = &[
        (
            "ole_tables",
            "",
            Some("inspect \"{file}\" --fields ole_tables --full --json"),
        ),
        ("stitched_tables", "", None),
        ("diagonal_headers", "", None),
        (
            "dims",
            "dims_truncated",
            Some("query \"{file}\" --type DIMENSION --offset 0 --limit 200 --json"),
        ),
        (
            "texts",
            "texts_truncated",
            Some("query \"{file}\" --type ANY_TEXT --offset 0 --limit 200 --json"),
        ),
        ("callout_clusters", "callout_clusters_truncated", None),
        ("vertical_labels", "", None),
        (
            "sub_views",
            "",
            Some("inspect \"{file}\" --fields frames --full --json"),
        ),
        (
            "native_tables",
            "",
            Some("query \"{file}\" --type ACAD_TABLE_CELL --offset 0 --limit 200 --json"),
        ),
        (
            "grid_tables",
            "grid_tables_truncated",
            Some("inspect \"{file}\" --fields grid_tables --full --json"),
        ),
        (
            "design_notes",
            "design_notes_truncated",
            Some("inspect \"{file}\" --fields design_notes --full --json"),
        ),
    ];

    // Track live native_tables length so frames[].table_indices (which packs
    // `0..native_len` followed by `native_len + grid_idx`) stays synchronized and
    // free of dangling indices when native_tables or grid_tables are pruned (#7.3).
    let mut cur_native_len = obj
        .get("native_tables")
        .and_then(|v| v.as_array())
        .map(|a| a.len())
        .unwrap_or(0);

    for &(field, trunc_flag, hint_tpl) in steps {
        if cur_len(obj) <= max_bytes {
            break;
        }
        let cur_n = obj
            .get(field)
            .and_then(|v| v.as_array())
            .map(|a| a.len())
            .unwrap_or(0);
        if cur_n == 0 {
            continue;
        }
        // First try shrinking to a small preview (min 5), then empty if still over budget.
        for &target in &[cur_n / 3, 5usize, 0usize] {
            if cur_len(obj) <= max_bytes {
                break;
            }
            if target < cur_n {
                if let Some(arr) = obj.get_mut(field).and_then(|v| v.as_array_mut()) {
                    arr.truncate(target);
                }
                if field == "native_tables" {
                    let prev_native_len = cur_native_len;
                    cur_native_len = target;
                    if let Some(fr_obj) = obj.get_mut("frames").and_then(|v| v.as_object_mut()) {
                        if let Some(farr) = fr_obj.get_mut("frames").and_then(|v| v.as_array_mut())
                        {
                            for f in farr.iter_mut() {
                                if let Some(idxs) = f
                                    .as_object_mut()
                                    .and_then(|fm| fm.get_mut("table_indices"))
                                    .and_then(|v| v.as_array_mut())
                                {
                                    let mut remapped = Vec::with_capacity(idxs.len());
                                    for v in idxs.iter() {
                                        if let Some(idx_u64) = v.as_u64() {
                                            let idx = idx_u64 as usize;
                                            if idx < prev_native_len {
                                                if idx < target {
                                                    remapped.push(serde_json::json!(idx));
                                                }
                                            } else {
                                                let grid_idx = idx - prev_native_len;
                                                remapped
                                                    .push(serde_json::json!(target + grid_idx));
                                            }
                                        }
                                    }
                                    *idxs = remapped;
                                }
                            }
                        }
                    }
                } else if field == "grid_tables" {
                    let native_len = cur_native_len;
                    if let Some(fr_obj) = obj.get_mut("frames").and_then(|v| v.as_object_mut()) {
                        if let Some(farr) = fr_obj.get_mut("frames").and_then(|v| v.as_array_mut())
                        {
                            for f in farr.iter_mut() {
                                if let Some(idxs) = f
                                    .as_object_mut()
                                    .and_then(|fm| fm.get_mut("table_indices"))
                                    .and_then(|v| v.as_array_mut())
                                {
                                    idxs.retain(|v| {
                                        v.as_u64().is_some_and(|idx_u64| {
                                            let idx = idx_u64 as usize;
                                            idx < native_len || (idx - native_len) < target
                                        })
                                    });
                                }
                            }
                        }
                    }
                } else if field == "design_notes" {
                    // Synchronize frames[].design_note_indices so zero out-of-bounds indices survive!
                    trim_frame_note_indices(obj, target);
                    if target == 0 {
                        hints.insert(
                            "frames[].design_notes".to_string(),
                            format!(
                                "maiyulao-cad inspect \"{file_hint}\" --fields design_notes --full --json"
                            ),
                        );
                    }
                }
                if !trunc_flag.is_empty() {
                    obj.insert(trunc_flag.into(), Value::Bool(true));
                }
                if !pruned.iter().any(|p| p == field) {
                    pruned.push(field.to_string());
                }
                if let Some(tpl) = hint_tpl {
                    hints.insert(
                        field.to_string(),
                        format!(
                            "maiyulao-cad {}{layout_arg}",
                            tpl.replace("{file}", file_hint)
                        ),
                    );
                }
            }
        }
    }

    // Step 3: If still over budget, prune optional native enrichments (including bulky
    // `custom_object_enablers`, `underlays_and_gis`, `layer_states`), secondary count maps,
    // bulky raw title_block arrays, and nested/secondary summary arrays while strictly
    // preserving title_block structured fields, bboxes, degraded_reasons, calibrated_scale,
    // and interactive elicitation contracts.
    for opt_field in [
        "custom_object_enablers",
        "underlays_and_gis",
        "layer_states",
        "dynamic_blocks",
        "evaluated_fields",
        "evaluated_fields_sheet_set",
        "vertical_classes",
        "annotative_scale",
        "exploded_stroke_text",
        "upstream_metadata",
        "vba_scan",
        "underlays",
        "context_applied",
    ] {
        if cur_len(obj) <= max_bytes {
            break;
        }
        if obj.shift_remove(opt_field).is_some() {
            pruned.push(opt_field.to_string());
        }
    }
    // Never silently drop `"elicitation"` under tight token budgets; instead compact it to
    // `{compact, question_ids, recommended}` (~120 bytes) so the agent still knows which
    // ambiguities need confirmation while honoring `--budget-tokens`.
    if cur_len(obj) > max_bytes {
        if let Some(questions) = obj
            .get("elicitation")
            .and_then(|e| e.get("questions"))
            .and_then(|q| q.as_array())
        {
            let mut ids = Vec::with_capacity(questions.len());
            let mut rec = Map::new();
            for q in questions {
                if let Some(id) = q.get("id").and_then(|v| v.as_str()) {
                    ids.push(Value::String(id.to_string()));
                    if let Some(val) = q
                        .get("recommended_option")
                        .and_then(|r| r.get("value"))
                        .cloned()
                    {
                        rec.insert(id.to_string(), val);
                    }
                }
            }
            obj.insert(
                "elicitation".into(),
                serde_json::json!({
                    "compact": true,
                    "question_ids": ids,
                    "recommended": rec,
                }),
            );
            pruned.push("elicitation_details".to_string());
        }
    }
    for map_field in ["layers_counts", "aci_counts", "entity_types"] {
        if cur_len(obj) <= max_bytes {
            break;
        }
        if obj
            .get(map_field)
            .and_then(|v| v.as_object())
            .is_some_and(|m| !m.is_empty())
        {
            obj.insert(map_field.into(), serde_json::json!({}));
            pruned.push(map_field.to_string());
        }
    }
    for sub in ["raw_rows", "title_block_raw_cells", "grid"] {
        if cur_len(obj) <= max_bytes {
            break;
        }
        if let Some(tb_obj) = obj.get_mut("title_block").and_then(|v| v.as_object_mut()) {
            if tb_obj
                .get(sub)
                .and_then(|v| v.as_array())
                .is_some_and(|a| !a.is_empty())
            {
                tb_obj.insert(sub.into(), serde_json::json!([]));
                pruned.push(format!("title_block.{sub}"));
            }
        }
    }
    if cur_len(obj) > max_bytes {
        if let Some(fr_obj) = obj.get_mut("frames").and_then(|v| v.as_object_mut()) {
            if let Some(farr) = fr_obj.get_mut("frames").and_then(|v| v.as_array_mut()) {
                let mut stripped_sv = false;
                for f in farr.iter_mut() {
                    if let Some(fm) = f.as_object_mut() {
                        if fm
                            .get("sub_views")
                            .and_then(|v| v.as_array())
                            .is_some_and(|a| !a.is_empty())
                        {
                            fm.insert("sub_views".into(), serde_json::json!([]));
                            stripped_sv = true;
                        }
                    }
                }
                if stripped_sv {
                    pruned.push("frames[].sub_views".to_string());
                }
            }
        }
    }
    for secondary_arr in [
        "paper_layouts_summary",
        "xref_status",
        "rich_other_layouts",
        "xrefs",
    ] {
        if cur_len(obj) <= max_bytes {
            break;
        }
        if obj
            .get(secondary_arr)
            .and_then(Value::as_array)
            .is_some_and(|a| !a.is_empty())
        {
            obj.shift_remove(secondary_arr);
            pruned.push(secondary_arr.to_string());
        }
    }

    // Step 4: If still over max_bytes, compact zero-information boilerplate / empty secondary containers
    // while strictly preserving core agent invariants:
    // (`ok`, `doc_id`, `active_layout`, `bbox`, `sheet_bbox`, `extents_bbox`, `title_block`,
    //  `degraded`, `degraded_reasons`, `degraded_hints`, `needs_oda_fallback`, `calibrated_scale`,
    //  `other_layouts`, `frames`, `design_notes`, `budget_tokens`, `budget_pruned`, `retrieval_hints`).
    const PROTECTED_KEYS: &[&str] = &[
        "ok",
        "doc_id",
        "multi_layout",
        "layout_count",
        "layouts_inspected",
        "active_layout",
        "bbox",
        "sheet_bbox",
        "extents_bbox",
        "title_block",
        "degraded",
        "degraded_reasons",
        "degraded_hints",
        "needs_oda_fallback",
        "calibrated_scale",
        "other_layouts",
        "frames",
        "design_notes",
        "design_notes_total",
        "design_notes_truncated",
        "budget_tokens",
        "budget_pruned",
        "retrieval_hints",
    ];
    if cur_len(obj) > max_bytes {
        // 4a. Drop redundant boilerplate / duplicate diagnostics
        for drop_k in ["hint", "warning_samples", "warning_counts", "layouts"] {
            if cur_len(obj) <= max_bytes {
                break;
            }
            if obj.shift_remove(drop_k).is_some() {
                pruned.push(drop_k.to_string());
            }
        }
    }
    if cur_len(obj) > max_bytes {
        // 4b. Drop empty arrays/objects/nulls on non-protected secondary fields
        let empty_keys: Vec<String> = obj
            .iter()
            .filter(|(k, v)| {
                !PROTECTED_KEYS.contains(&k.as_str())
                    && (v.is_null()
                        || v.as_array().is_some_and(|a| a.is_empty())
                        || v.as_object().is_some_and(|m| m.is_empty()))
            })
            .map(|(k, _)| k.clone())
            .collect();
        for k in empty_keys {
            if cur_len(obj) <= max_bytes {
                break;
            }
            obj.shift_remove(&k);
        }
    }
    if cur_len(obj) > max_bytes {
        // 4c. Drop redundant zero/false auxiliary flags on non-protected fields
        let zero_keys: Vec<String> = obj
            .iter()
            .filter(|(k, v)| {
                !PROTECTED_KEYS.contains(&k.as_str())
                    && (v.as_bool() == Some(false) || v.as_u64() == Some(0))
            })
            .map(|(k, _)| k.clone())
            .collect();
        for k in zero_keys {
            if cur_len(obj) <= max_bytes {
                break;
            }
            obj.shift_remove(&k);
        }
    }
    if cur_len(obj) > max_bytes {
        // 4d. Compact verbose `probe` sub-object to non-zero diagnostics + version/size
        if let Some(probe_obj) = obj.get_mut("probe").and_then(|v| v.as_object_mut()) {
            probe_obj.retain(|k, v| {
                matches!(k.as_str(), "version_code" | "file_size_bytes")
                    || v.as_bool() == Some(true)
                    || v.as_u64().is_some_and(|n| n > 0)
                    || v.as_array().is_some_and(|a| !a.is_empty())
            });
        }
    }

    if !pruned.is_empty() {
        obj.insert("budget_tokens".into(), serde_json::json!(budget_tokens));
        obj.insert("budget_pruned".into(), serde_json::json!(pruned));
        if !hints.is_empty() {
            // Keep lossless retrieval hints compact so metadata itself never blows the budget
            let hints_val = serde_json::json!(hints);
            let hints_bytes = json_byte_len(&hints_val)
                .saturating_add(r#","retrieval_hints":"#.len());
            let with_hints = cur_len(obj).saturating_add(hints_bytes);
            if with_hints <= max_bytes
                || (hints.contains_key("texts")
                    && make_room_for_text_recovery(obj, &mut pruned, with_hints.saturating_sub(max_bytes)))
            {
                obj.insert("retrieval_hints".into(), hints_val);
            } else {
                let short_file = Path::new(file_hint)
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or(file_hint);
                let fields_csv: Vec<&str> = hints
                    .keys()
                    .map(String::as_str)
                    .filter(|k| !k.contains('['))
                    .collect();
                let mut compact_hints = BTreeMap::new();
                if !fields_csv.is_empty() {
                    compact_hints.insert(
                        "reload".to_string(),
                        format!(
                            "inspect \"{short_file}\" --fields {} --full --json{layout_arg}",
                            fields_csv.join(",")
                        ),
                    );
                } else if let Some((k, v)) = hints.into_iter().next() {
                    compact_hints.insert(k, v);
                }
                obj.insert("retrieval_hints".into(), serde_json::json!(compact_hints));
            }
        }
    }
}

/// Keep `frames[].design_note_indices` inside the first `target` sheet-wide notes and
/// flag each frame that lost one, so a frame read on its own still shows the cut.
fn trim_frame_note_indices(obj: &mut Map<String, Value>, target: usize) {
    let Some(farr) = obj
        .get_mut("frames")
        .and_then(|v| v.get_mut("frames"))
        .and_then(Value::as_array_mut)
    else {
        return;
    };
    for fm in farr.iter_mut().filter_map(Value::as_object_mut) {
        let cut = fm
            .get_mut("design_note_indices")
            .and_then(Value::as_array_mut)
            .is_some_and(|idxs| {
                let before = idxs.len();
                idxs.retain(|v| v.as_u64().is_some_and(|idx| (idx as usize) < target));
                idxs.len() < before
            });
        if cut {
            fm.insert("design_note_indices_truncated".into(), Value::Bool(true));
        }
    }
}

/// Prefer the layout-specific recovery command over redundant text advice.
/// Keep the advice when it also explains how to recover truncated notes.
fn make_room_for_text_recovery(
    obj: &mut Map<String, Value>,
    pruned: &mut Vec<String>,
    excess: usize,
) -> bool {
    if obj.get("design_notes_truncated").and_then(Value::as_bool) == Some(true) {
        return false;
    }
    let Some(hint) = obj.get("hint") else {
        return false;
    };
    // Count the whole `,"hint":<value>` member against what recording the drop costs:
    // either `,"hint"` appended to an existing `budget_pruned`, or a fresh
    // `,"budget_pruned":["hint"]` member when no pruning was recorded yet.
    let freed = r#","hint":"#.len() + json_byte_len(hint);
    let mut next_pruned = pruned.clone();
    next_pruned.push("hint".to_string());
    let next_pruned_val = serde_json::json!(next_pruned);
    let next_pruned_len = json_byte_len(&next_pruned_val);
    let recorded = match obj.get("budget_pruned") {
        Some(prev) => next_pruned_len.saturating_sub(json_byte_len(prev)),
        None => r#","budget_pruned":"#.len() + next_pruned_len,
    };
    if freed < excess.saturating_add(recorded) {
        return false;
    }
    obj.shift_remove("hint");
    *pruned = next_pruned;
    obj.insert("budget_pruned".into(), next_pruned_val);
    true
}

/// Apply a single total `--budget-tokens` budget across a `--layout all` inspect envelope
/// (`layouts_inspected` + top-level document enrichments such as `custom_object_enablers`,
/// `underlays_and_gis`, `layer_states`, `evaluated_fields`, `dynamic_blocks`, `upstream_metadata`)
/// so CLI and MCP stay structurally identical and bounded.
pub fn apply_multi_layout_token_budget_map(
    root_inspect: &mut Map<String, Value>,
    budget_tokens: usize,
    file_hint: &str,
) {
    if budget_tokens == 0 {
        return;
    }
    let max_bytes = budget_tokens.saturating_mul(4).max(1024);
    if json_byte_len(root_inspect) <= max_bytes {
        return;
    }
    // 1. Prune top-level bulky enrichments first so layouts keep as much room as possible.
    apply_inspect_token_budget_map(root_inspect, budget_tokens, file_hint);
    if json_byte_len(root_inspect) <= max_bytes {
        return;
    }
    // 2. Fairly split remaining budget across each inspected layout without a 512-token floor.
    if let Some(arr) = root_inspect
        .get_mut("layouts_inspected")
        .and_then(|v| v.as_array_mut())
    {
        let n = arr.len().max(1);
        let per = (budget_tokens / n).max(64);
        for item in arr.iter_mut() {
            if let Some(m) = item.as_object_mut() {
                apply_inspect_token_budget_map(m, per, file_hint);
            }
        }
    }
    // 3. Final pass on root to ensure top-level `budget_tokens` reflects the overall constraint.
    if json_byte_len(root_inspect) > max_bytes {
        apply_inspect_token_budget_map(root_inspect, budget_tokens, file_hint);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn budget_tokens_2000_prunes_enablers_underlays_layer_states_and_sub_views() {
        let mut enabler_samples = Vec::new();
        for i in 0..80 {
            enabler_samples.push(json!({
                "handle": format!("{i:04X}"),
                "class_name": format!("CUSTOM_ENTITY_{i:02}"),
                "layer": "A-WALL",
                "summary": "padding_payload_describing_decoded_custom_object_attributes_0123456789abcdef"
            }));
        }
        let mut sub_views = Vec::new();
        for i in 0..60 {
            sub_views.push(json!({
                "index": i,
                "label": format!("DETAIL_{i:02}"),
                "bbox": [i as f64 * 100.0, 0.0, (i + 1) as f64 * 100.0, 100.0],
                "text_count": 12
            }));
        }
        let mut layer_states = Vec::new();
        for i in 0..40 {
            layer_states.push(json!({
                "name": format!("STATE_{i:02}"),
                "description": "saved_layer_state_snapshot_with_detailed_overrides",
                "layer_count": 32
            }));
        }
        let mut object_data_records = Vec::new();
        for i in 0..40 {
            object_data_records.push(json!({
                "entity_handle": format!("{i:04X}"),
                "table_name": "PARCEL_INFO",
                "values": {
                    "code": format!("P-{i:04}"),
                    "note": "geographic_attribute_payload_padding_for_gis_budget_test"
                }
            }));
        }

        let mut val = json!({
            "ok": true,
            "doc_id": "0123456789abcdef0123456789abcdef-4096",
            "active_layout": "Model",
            "bbox": {"xmin": 0.0, "ymin": 0.0, "xmax": 1000.0, "ymax": 800.0, "width": 1000.0, "height": 800.0},
            "title_block": {"drawing_title": "FLOOR PLAN", "grid": []},
            "texts": [],
            "texts_total": 0,
            "texts_truncated": false,
            "dims": [],
            "dims_total": 0,
            "dims_truncated": false,
            "degraded": false,
            "needs_oda_fallback": false,
            "sub_views": sub_views,
            "custom_object_enablers": {
                "matched_total": 80,
                "unmatched_total": 0,
                "samples": enabler_samples,
            },
            "underlays_and_gis": {
                "underlays": [],
                "geodata": [],
                "object_data_tables": [],
                "object_data_records": object_data_records,
            },
            "layer_states": layer_states,
        });

        let before = json_byte_len(&val);
        assert!(
            before > 25_000,
            "fixture must exceed 2000-token budget by >3x, got {before} bytes"
        );

        apply_token_budget(&mut val, 2000, "sample_plan.dwg", false);

        let after = json_byte_len(&val);
        assert!(
            after <= 2000 * 4,
            "payload must stay within 2000-token (8000-byte) budget, got {after} bytes"
        );
        assert_eq!(val["ok"], true);
        assert_eq!(val["doc_id"], "0123456789abcdef0123456789abcdef-4096");
        assert_eq!(val["title_block"]["drawing_title"], "FLOOR PLAN");
        assert_eq!(val["budget_tokens"], 2000);
        let pruned: Vec<&str> = val["budget_pruned"]
            .as_array()
            .expect("budget_pruned array")
            .iter()
            .filter_map(Value::as_str)
            .collect();
        assert!(pruned.contains(&"sub_views"), "pruned={pruned:?}");
        assert!(
            pruned.contains(&"custom_object_enablers"),
            "pruned={pruned:?}"
        );
        assert!(val.get("custom_object_enablers").is_none());
        assert!(val.get("underlays_and_gis").is_none() || after <= 8000);
        assert!(val.get("layer_states").is_none() || after <= 8000);
    }

    #[test]
    fn project_fields_retains_mandatory_and_degraded_pair() {
        let mut val = json!({
            "ok": true,
            "doc_id": "abc-1",
            "active_layout": "Model",
            "texts": [{"text": "A"}],
            "texts_total": 1,
            "texts_truncated": false,
            "degraded_reasons": ["missing_xrefs(1)"],
            "degraded_hints": [{"reason_code": "missing_xrefs"}],
            "layers_counts": {"0": 10},
        });
        project_fields(&mut val, "degraded_reasons");
        let obj = val.as_object().unwrap();
        assert!(obj.contains_key("ok"));
        assert!(obj.contains_key("doc_id"));
        assert!(obj.contains_key("texts_total"));
        assert!(obj.contains_key("texts_truncated"));
        assert!(obj.contains_key("degraded_reasons"));
        assert!(obj.contains_key("degraded_hints"));
        assert!(!obj.contains_key("layers_counts"));
        assert!(!obj.contains_key("active_layout"));
    }

    #[test]
    fn note_counts_do_not_displace_layout_specific_text_recovery() {
        let texts: Vec<Value> = (0..20).map(|_| json!({"text": "x".repeat(100)})).collect();
        let mut val = json!({
            "layout_selection_reason": "explicit_arg",
            "active_layout": "Model",
            "texts": texts,
            "texts_total": 20,
            "design_notes_total": 0,
            "design_notes_truncated": false,
            "hint": "x".repeat(400),
            "probe": {"detail": "p".repeat(500)},
        });
        apply_token_budget(&mut val, 300, "drawing.dxf", false);
        let recovery = val["retrieval_hints"]["texts"].as_str().unwrap();
        assert!(recovery.contains("--type ANY_TEXT"));
        assert!(recovery.contains("--layout \"Model\""));
        assert_eq!(val["design_notes_total"], 0);
        assert!(json_byte_len(&val) <= 1200);
    }

    #[test]
    fn text_recovery_counts_new_budget_pruned_member_against_excess() {
        // `excess` is exactly what dropping the hint member frees; inserting a fresh
        // `"budget_pruned":["hint"]` member would push the payload back over budget.
        let base = json!({"active_layout": "Model", "hint": "h".repeat(64)});
        let freed = r#","hint":"#.len() + json_byte_len(&base["hint"]);
        let mut obj = base.as_object().unwrap().clone();
        let mut pruned = Vec::new();
        assert!(!make_room_for_text_recovery(&mut obj, &mut pruned, freed));
        assert_eq!(obj, *base.as_object().unwrap());
        assert!(pruned.is_empty());

        // With room for the new member too, the hint goes and the payload shrinks by >= excess.
        let excess = freed - r#","budget_pruned":["hint"]"#.len();
        let before = json_byte_len(&obj);
        assert!(make_room_for_text_recovery(&mut obj, &mut pruned, excess));
        assert!(obj.get("hint").is_none());
        assert_eq!(obj["budget_pruned"], json!(["hint"]));
        assert_eq!(pruned, vec!["hint".to_string()]);
        assert!(before - json_byte_len(&obj) >= excess);
    }

    #[test]
    fn text_recovery_appends_to_existing_budget_pruned_within_excess() {
        let base = json!({
            "active_layout": "Model",
            "hint": "h".repeat(64),
            "budget_pruned": ["probe"],
        });
        let freed = r#","hint":"#.len() + json_byte_len(&base["hint"]);
        let appended = r#","hint""#.len();
        let mut obj = base.as_object().unwrap().clone();
        let mut pruned = vec!["probe".to_string()];
        assert!(!make_room_for_text_recovery(&mut obj, &mut pruned, freed - appended + 1));
        assert_eq!(obj, *base.as_object().unwrap());

        let excess = freed - appended;
        let before = json_byte_len(&obj);
        assert!(make_room_for_text_recovery(&mut obj, &mut pruned, excess));
        assert_eq!(obj["budget_pruned"], json!(["probe", "hint"]));
        assert_eq!(before - json_byte_len(&obj), excess);
    }

    #[test]
    fn text_recovery_keeps_hint_that_explains_truncated_notes() {
        let base = json!({"design_notes_truncated": true, "hint": "h".repeat(64)});
        let mut obj = base.as_object().unwrap().clone();
        let mut pruned = Vec::new();
        assert!(!make_room_for_text_recovery(&mut obj, &mut pruned, 1));
        assert_eq!(obj, *base.as_object().unwrap());
    }

    #[test]
    fn budget_trims_flag_each_frame_that_loses_notes_or_indices() {
        let note = |i: usize| json!({"text": format!("NOTE-{i:03} {}", "n".repeat(200))});
        let frame = |notes: std::ops::Range<usize>| {
            let total = notes.len();
            json!({
                "design_notes": notes.clone().map(note).collect::<Vec<_>>(),
                "design_notes_total": total,
                "design_note_indices": notes.collect::<Vec<_>>(),
                "design_note_indices_total": total,
            })
        };
        let mut val = json!({
            "design_notes": (0..12).map(note).collect::<Vec<_>>(),
            "design_notes_total": 12,
            "design_notes_truncated": false,
            "frames": {"frames": [frame(0..6), frame(6..12), {"index": 3}]},
        });
        apply_token_budget(&mut val, 300, "drawing.dxf", false);
        let kept = val["design_notes"].as_array().unwrap().len();
        assert!(kept < 6, "kept {kept}");
        assert_eq!(val["design_notes_truncated"], true);
        let frames = val["frames"]["frames"].as_array().unwrap();
        for frame in &frames[..2] {
            assert!(frame.get("design_notes").is_none(), "{frame}");
            assert_eq!(frame["design_notes_total"], 6, "{frame}");
            assert_eq!(frame["design_notes_truncated"], true, "{frame}");
            assert_eq!(frame["design_note_indices_total"], 6, "{frame}");
            assert_eq!(frame["design_note_indices_truncated"], true, "{frame}");
            let indices = frame["design_note_indices"].as_array().unwrap();
            assert!(indices.iter().all(|i| i.as_u64().unwrap() < kept as u64));
        }
        // A frame that never held notes gains no flags.
        assert!(frames[2].get("design_notes_truncated").is_none());
        assert!(frames[2].get("design_note_indices_truncated").is_none());
    }

    #[test]
    fn budget_leaves_frame_flags_alone_when_notes_fit() {
        let mut val = json!({
            "design_notes": [{"text": "A"}],
            "frames": {"frames": [{
                "design_notes": [{"text": "A"}],
                "design_notes_total": 1,
                "design_note_indices": [0],
                "design_note_indices_total": 1,
            }]},
        });
        let before = val.clone();
        apply_token_budget(&mut val, 300, "drawing.dxf", false);
        assert_eq!(val, before);
    }

    #[test]
    fn linetype_counts_takes_no_budget_from_other_fields() {
        for entries in [35, 40, 45, 60] {
            let texts: Vec<Value> = (0..entries).map(|i| json!({"text": format!("T{i:030}")})).collect();
            let older = json!({"texts": texts, "layers_counts": {"0": entries}, "entity_types": {"TEXT": entries}});
            let mut newer = older.clone();
            newer["linetype_counts"] = json!({"Continuous": entries});
            let pruned = |mut v: Value| {
                apply_inspect_token_budget_map(v.as_object_mut().unwrap(), 400, "a.dxf");
                v
            };
            let (older, newer) = (pruned(older), pruned(newer));
            for field in ["texts", "layers_counts", "entity_types"] {
                assert_eq!(newer[field], older[field], "{field}, {entries} texts");
            }
            let hint = |v: &Value| v["retrieval_hints"]["texts"].clone();
            assert_eq!(hint(&newer), hint(&older), "{entries} texts");
        }
    }

    #[test]
    fn multi_layout_budget_tokens_caps_total_envelope() {
        let make_layout = |name: &str| {
            let texts: Vec<Value> = (0..100)
                .map(|i| json!({"text": format!("{name}_TEXT_{i:03}_PADDING_PAYLOAD_TEXT")}))
                .collect();
            json!({
                "ok": true,
                "doc_id": "abc-2",
                "active_layout": name,
                "title_block": {"drawing_title": name},
                "texts": texts,
                "texts_total": 100,
                "texts_truncated": false,
                "degraded": false,
                "needs_oda_fallback": false,
            })
        };
        let mut val = json!({
            "ok": true,
            "doc_id": "abc-2",
            "multi_layout": true,
            "active_layout": "all",
            "layout_count": 2,
            "layouts_inspected": [make_layout("Model"), make_layout("Layout1")],
            "custom_object_enablers": {
                "matched_total": 50,
                "padding": "x".repeat(6000),
            },
        });
        apply_token_budget(&mut val, 2000, "multi.dwg", true);
        let after = json_byte_len(&val);
        assert!(
            after <= 2000 * 4,
            "multi-layout payload must stay within 8000 bytes, got {after}"
        );
        assert!(val.get("custom_object_enablers").is_none());
        assert_eq!(val["layout_count"], 2);
    }
}
