//! Single legal post-serialization JSON projection point (`--fields` & `--budget-tokens`).
//!
//! All default CAD read paths serialize strongly-typed structs directly via
//! `ResponseEnvelope` (in `maiyulao-cad`) without constructing intermediate
//! `serde_json::Value` DOM trees. Only when the caller explicitly requests arbitrary
//! `--fields` filtering or a `--budget-tokens N` cap does a response pass through this module.

use std::collections::{BTreeMap, HashSet};

use serde_json::{Map, Value};

/// Immutable request metadata captured before `--fields` projection or budget pruning.
#[derive(Debug, Clone, Copy, Default)]
pub struct InspectRecoveryContext<'a> {
    pub file_hint: &'a str,
    /// Raw DXF layout name resolved before projection (e.g. `res.raw_layout`).
    pub raw_layout: Option<&'a str>,
    /// Selection provenance (`"explicit_arg"`, `"tilemode_1_model"`, etc.).
    pub layout_selection_reason: Option<&'a str>,
    /// Whether `--include-occluded` was requested for the original `inspect`.
    pub include_occluded: bool,
}

impl<'a> InspectRecoveryContext<'a> {
    pub fn from_file(file_hint: &'a str) -> Self {
        Self {
            file_hint,
            raw_layout: None,
            layout_selection_reason: None,
            include_occluded: false,
        }
    }
}

struct BudgetState<'a> {
    ctx: InspectRecoveryContext<'a>,
    layout_arg: String,
    occluded_arg: &'static str,
    max_bytes: usize,
    pruned: Vec<String>,
    hints: BTreeMap<String, String>,
}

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

const ENUMERATE_LAYOUTS: &str = " --layout all";

// Recovery hints are copyable across shells. Only print conventional layout
// names literally; uncommon names need the user's shell-specific quoting.
fn inspect_recovery_layout_arg(layout: &str) -> String {
    // Quoting a selector cannot make it address a literal tab (#1753).
    if layout.eq_ignore_ascii_case("auto") || layout.eq_ignore_ascii_case("all") {
        return ENUMERATE_LAYOUTS.to_owned();
    }
    if !layout.starts_with('-')
        && layout.chars().all(|c| {
            c.is_alphanumeric() || matches!(c, ' ' | '_' | '-' | '.' | '(' | ')' | '\'')
        })
    {
        format!(" --layout \"{layout}\"")
    } else if layout.starts_with('-') {
        // Attach via `=` so Clap treats a flag-like name (e.g. `-A`) as the value of
        // `--layout` rather than parsing it as an unexpected option (#1582).
        " --layout=\"REPLACE WITH EXACT LAYOUT NAME\"".to_string()
    } else {
        " --layout \"REPLACE WITH EXACT LAYOUT NAME\"".to_string()
    }
}

fn recovery_args_for(
    obj: &Map<String, Value>,
    ctx: InspectRecoveryContext<'_>,
) -> (String, &'static str) {
    // Prefer the immutable request snapshot captured before `--fields` removed
    // `layout_selection_reason` / `active_layout` (#1536). Leave auto recovery alone:
    // auto Model may also collect certain paper-layout fields.
    let explicit_layout = ctx
        .layout_selection_reason
        .or_else(|| obj.get("layout_selection_reason").and_then(Value::as_str))
        == Some("explicit_arg");
    let layout = ctx
        .raw_layout
        .or_else(|| obj.get("raw_layout").and_then(Value::as_str))
        .or_else(|| obj.get("active_layout").and_then(Value::as_str));
    let layout_arg = layout
        .filter(|_| explicit_layout)
        .filter(|l| !l.is_empty())
        .map_or_else(String::new, inspect_recovery_layout_arg);
    let occluded_arg = if ctx.include_occluded {
        " --include-occluded"
    } else {
        ""
    };
    (layout_arg, occluded_arg)
}

/// Apply an explicit `--budget-tokens N` cap to a serialized `inspect` JSON value
/// (single-layout when `multi_layout == false`, or `--layout all` envelope when `true`).
pub fn apply_token_budget(
    val: &mut Value,
    budget_tokens: usize,
    file_hint: &str,
    multi_layout: bool,
) {
    apply_token_budget_with_context(
        val,
        budget_tokens,
        InspectRecoveryContext::from_file(file_hint),
        multi_layout,
    );
}

/// Context-preserving variant of [`apply_token_budget`] so recovery hints keep the
/// original path, explicit layout, and `--include-occluded` flag even after `--fields`
/// filtering (#1536, #1550, #1573, #1582).
pub fn apply_token_budget_with_context(
    val: &mut Value,
    budget_tokens: usize,
    ctx: InspectRecoveryContext<'_>,
    multi_layout: bool,
) {
    let per_layout: &[InspectRecoveryContext<'_>] = &[];
    if multi_layout {
        apply_multi_layout_value_with_contexts(val, budget_tokens, ctx, per_layout);
    } else if let Some(obj) = val.as_object_mut().filter(|_| budget_tokens > 0) {
        apply_inspect_token_budget_map_with_context(obj, budget_tokens, ctx);
    }
}

/// Apply a multi-layout token budget to a serialized `inspect --layout all` JSON value,
/// forwarding pre-projection metadata for each layout entry.
pub fn apply_multi_layout_value_with_contexts(
    val: &mut Value,
    budget_tokens: usize,
    ctx: InspectRecoveryContext<'_>,
    per_layout: &[InspectRecoveryContext<'_>],
) {
    if budget_tokens == 0 {
        return;
    }
    if let Some(obj) = val.as_object_mut() {
        apply_multi_layout_token_budget_with_contexts(obj, budget_tokens, ctx, per_layout);
    }
}

/// Apply an explicit `--budget-tokens N` cap to a serialized `inspect` JSON object map without
/// altering default JSON field types when `--budget-tokens` is omitted.
pub fn apply_inspect_token_budget_map(
    obj: &mut Map<String, Value>,
    budget_tokens: usize,
    file_hint: &str,
) {
    apply_inspect_token_budget_map_with_context(
        obj,
        budget_tokens,
        InspectRecoveryContext::from_file(file_hint),
    );
}

/// Context-preserving variant of [`apply_inspect_token_budget_map`].
pub fn apply_inspect_token_budget_map_with_context(
    obj: &mut Map<String, Value>,
    budget_tokens: usize,
    ctx: InspectRecoveryContext<'_>,
) {
    if budget_tokens == 0 {
        return;
    }
    let max_bytes = budget_tokens.saturating_mul(4).max(1024);
    if json_byte_len(obj) <= max_bytes {
        return;
    }
    let (layout_arg, occluded_arg) = recovery_args_for(obj, ctx);
    let mut st = BudgetState {
        ctx,
        layout_arg,
        occluded_arg,
        max_bytes,
        pruned: Vec::new(),
        hints: BTreeMap::new(),
    };
    strip_redundant_frame_notes(obj, &mut st);
    prune_bulky_arrays(obj, &mut st);
    prune_optional_enrichments(obj, &mut st);
    compact_boilerplate_and_probe(obj, &mut st);
    attach_budget_hints(obj, budget_tokens, &mut st);
}

fn strip_redundant_frame_notes(obj: &mut Map<String, Value>, st: &mut BudgetState<'_>) {
    // First, so that every older field keeps the space it had under the same budget.
    if obj.shift_remove("linetype_counts").is_some() {
        st.pruned.push("linetype_counts".to_string());
    }
    // Drop redundant copies inside frames[] (preserving design_note_indices & compact frame meta)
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
                st.pruned.push("frames[].design_notes".to_string());
                let has_top_notes = obj
                    .get("design_notes")
                    .and_then(Value::as_array)
                    .is_some_and(|a| !a.is_empty());
                // Avoid pointing callers at a top-level `design_notes` key already stripped by
                // `--fields` projection (#1607).
                let hint = if has_top_notes {
                    "Use top-level design_notes indexed by frames[].design_note_indices"
                        .to_string()
                } else {
                    format!(
                        "maiyulao-cad inspect \"{}\" --fields frames --full --json{}{}",
                        st.ctx.file_hint, st.layout_arg, st.occluded_arg
                    )
                };
                st.hints.insert("frames[].design_notes".to_string(), hint);
            }
        }
    }
    if json_byte_len(obj) > st.max_bytes
        && obj
            .get("dynamic_fields")
            .and_then(|v| v.as_array())
            .is_some_and(|a| !a.is_empty())
    {
        obj.insert("dynamic_fields".into(), serde_json::json!([]));
        st.pruned.push("dynamic_fields".to_string());
    }
}

fn sync_frame_table_indices(
    obj: &mut Map<String, Value>,
    field: &str,
    prev_native_len: usize,
    cur_native_len: usize,
    target: usize,
) {
    let Some(farr) = obj
        .get_mut("frames")
        .and_then(|v| v.get_mut("frames"))
        .and_then(Value::as_array_mut)
    else {
        return;
    };
    for fm in farr.iter_mut().filter_map(Value::as_object_mut) {
        let Some(idxs) = fm.get_mut("table_indices").and_then(Value::as_array_mut) else {
            continue;
        };
        if field == "native_tables" {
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
                        remapped.push(serde_json::json!(target + grid_idx));
                    }
                }
            }
            *idxs = remapped;
        } else if field == "grid_tables" {
            idxs.retain(|v| {
                v.as_u64().is_some_and(|idx_u64| {
                    let idx = idx_u64 as usize;
                    idx < cur_native_len || (idx - cur_native_len) < target
                })
            });
        }
    }
}

/// Layout whose own query scope yields a native table row.
///
/// The active-layout walk leaves `space` empty for tables it owns directly (Model or the
/// active PaperSpace layout) and tags Model tables seen through one of its viewports as
/// `"<layout>:VP<id>"`; hybrid auto Model tags merged paper tables with the layout name.
/// Only a table owned by another layout requires widening recovery to `--layout all`.
///
/// Known ambiguity: a layout whose own name ends in `:VP<digits>` (e.g. `Foo:VP3`) is
/// indistinguishable from a viewport tag, so its merged tables in hybrid auto Model are
/// attributed to `Foo`. Such names are vanishingly rare, and the only effect is which
/// owner set is compared; Model still sees a foreign owner and widens recovery either way.
fn native_table_owner<'a>(space: &'a str, active: &'a str) -> &'a str {
    if space.is_empty() {
        return if active.is_empty() { "Model" } else { active };
    }
    match space.rsplit_once(":VP") {
        Some((layout, id))
            if !layout.is_empty()
                && !id.is_empty()
                && id.strip_prefix('-').unwrap_or(id).bytes().all(|b| b.is_ascii_digit()) =>
        {
            layout
        }
        _ => space,
    }
}

fn native_tables_need_all_layouts(obj: &Map<String, Value>, active: &str) -> bool {
    obj.get("native_tables")
        .and_then(Value::as_array)
        .is_some_and(|tables| {
            let mut owners = HashSet::new();
            for t in tables {
                let sp = t.get("space").and_then(Value::as_str).unwrap_or("");
                let owner = native_table_owner(sp, active);
                if !active.is_empty() && !owner.eq_ignore_ascii_case(active) {
                    return true;
                }
                owners.insert(owner.to_ascii_lowercase());
            }
            owners.len() > 1
        })
}

fn prune_bulky_arrays(obj: &mut Map<String, Value>, st: &mut BudgetState<'_>) {
    let active = st
        .ctx
        .raw_layout
        .or_else(|| obj.get("active_layout").and_then(Value::as_str))
        .unwrap_or("");
    // Explicit layouts retain their own scope, including visible projections. So does an
    // auto-selected PaperSpace layout: its inventory is its own tables plus its viewport
    // copies, and `--layout all` would add Model originals and other sheets' copies.
    let native_tables_all = st.layout_arg.is_empty() && native_tables_need_all_layouts(obj, active);
    // Whenever recovery widens to `--layout all`, replay direct cells only: every table is
    // then counted once in its owning layout. Auto Model collects paper tables directly,
    // and the defensive PaperSpace/unknown-layout widen (a foreign owner in the inventory)
    // would otherwise also replay the Model originals' projections on every sheet, far
    // exceeding the inventory it recovers.
    let table_hint = if native_tables_all {
        r#"query "{file}" --type ACAD_TABLE_CELL_DIRECT --offset 0 --limit 200 --json"#
    } else {
        r#"query "{file}" --type ACAD_TABLE_CELL --offset 0 --limit 200 --json"#
    };
    // Progressively prune bulky arrays (including top-level sub_views and ole_tables) -> design_notes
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
        ("native_tables", "", Some(table_hint)),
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
    // `0..native_len` followed by `native_len + grid_idx`) stays synchronized (#7.3).
    let mut cur_native_len = obj
        .get("native_tables")
        .and_then(|v| v.as_array())
        .map_or(0, Vec::len);

    for &(field, trunc_flag, hint_tpl) in steps {
        if json_byte_len(obj) <= st.max_bytes {
            break;
        }
        let cur_n = obj
            .get(field)
            .and_then(|v| v.as_array())
            .map_or(0, Vec::len);
        if cur_n == 0 {
            continue;
        }
        // First try shrinking to a small preview (min 5), then empty if still over budget.
        for &target in &[cur_n / 3, 5usize, 0usize] {
            if json_byte_len(obj) <= st.max_bytes {
                break;
            }
            if target >= cur_n {
                continue;
            }
            if let Some(arr) = obj.get_mut(field).and_then(|v| v.as_array_mut()) {
                arr.truncate(target);
            }
            if field == "native_tables" {
                let prev_native_len = cur_native_len;
                cur_native_len = target;
                sync_frame_table_indices(obj, field, prev_native_len, cur_native_len, target);
            } else if field == "grid_tables" {
                sync_frame_table_indices(obj, field, cur_native_len, cur_native_len, target);
            } else if field == "design_notes" {
                trim_frame_note_indices(obj, target);
                if target == 0 {
                    st.hints.insert(
                        "frames[].design_notes".to_string(),
                        format!(
                            "maiyulao-cad inspect \"{}\" --fields design_notes --full --json{}{}",
                            st.ctx.file_hint, st.layout_arg, st.occluded_arg
                        ),
                    );
                }
            }
            if !trunc_flag.is_empty() {
                obj.insert(trunc_flag.into(), Value::Bool(true));
            }
            if !st.pruned.iter().any(|p| p == field) {
                st.pruned.push(field.to_string());
            }
            if let Some(tpl) = hint_tpl {
                let scope_arg = if field == "native_tables" && native_tables_all {
                    " --layout all"
                } else {
                    st.layout_arg.as_str()
                };
                // Native tables retain their cells under WIPEOUT even when
                // ordinary text and query rows are hidden (#1646).
                let occluded_arg = if field == "native_tables" {
                    " --include-occluded"
                } else {
                    st.occluded_arg
                };
                st.hints.insert(
                    field.to_string(),
                    format!(
                        "maiyulao-cad {}{}{}",
                        tpl.replace("{file}", st.ctx.file_hint),
                        scope_arg,
                        occluded_arg
                    ),
                );
            }
        }
    }
}

fn prune_optional_enrichments(obj: &mut Map<String, Value>, st: &mut BudgetState<'_>) {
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
        if json_byte_len(obj) <= st.max_bytes {
            break;
        }
        if obj.shift_remove(opt_field).is_some() {
            st.pruned.push(opt_field.to_string());
        }
    }
    // Never silently drop `"elicitation"` under tight token budgets; compact it instead.
    if json_byte_len(obj) > st.max_bytes {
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
            st.pruned.push("elicitation_details".to_string());
        }
    }
    for map_field in ["layers_counts", "aci_counts", "entity_types"] {
        if json_byte_len(obj) <= st.max_bytes {
            break;
        }
        if obj
            .get(map_field)
            .and_then(|v| v.as_object())
            .is_some_and(|m| !m.is_empty())
        {
            obj.insert(map_field.into(), serde_json::json!({}));
            st.pruned.push(map_field.to_string());
        }
    }
    for sub in ["raw_rows", "title_block_raw_cells", "grid"] {
        if json_byte_len(obj) <= st.max_bytes {
            break;
        }
        if let Some(tb_obj) = obj.get_mut("title_block").and_then(|v| v.as_object_mut()) {
            if tb_obj
                .get(sub)
                .and_then(|v| v.as_array())
                .is_some_and(|a| !a.is_empty())
            {
                tb_obj.insert(sub.into(), serde_json::json!([]));
                st.pruned.push(format!("title_block.{sub}"));
            }
        }
    }
    if json_byte_len(obj) > st.max_bytes {
        if let Some(farr) = obj
            .get_mut("frames")
            .and_then(|v| v.get_mut("frames"))
            .and_then(Value::as_array_mut)
        {
            let mut stripped_sv = false;
            for fm in farr.iter_mut().filter_map(Value::as_object_mut) {
                if fm
                    .get("sub_views")
                    .and_then(|v| v.as_array())
                    .is_some_and(|a| !a.is_empty())
                {
                    fm.insert("sub_views".into(), serde_json::json!([]));
                    stripped_sv = true;
                }
            }
            if stripped_sv {
                st.pruned.push("frames[].sub_views".to_string());
            }
        }
    }
    for secondary_arr in [
        "paper_layouts_summary",
        "xref_status",
        "rich_other_layouts",
        "xrefs",
    ] {
        if json_byte_len(obj) <= st.max_bytes {
            break;
        }
        if obj
            .get(secondary_arr)
            .and_then(Value::as_array)
            .is_some_and(|a| !a.is_empty())
        {
            obj.shift_remove(secondary_arr);
            st.pruned.push(secondary_arr.to_string());
        }
    }
}

fn compact_boilerplate_and_probe(obj: &mut Map<String, Value>, st: &mut BudgetState<'_>) {
    if json_byte_len(obj) > st.max_bytes {
        for drop_k in ["hint", "warning_samples", "warning_counts", "layouts"] {
            if json_byte_len(obj) <= st.max_bytes {
                break;
            }
            if obj.shift_remove(drop_k).is_some() {
                st.pruned.push(drop_k.to_string());
            }
        }
    }
    if json_byte_len(obj) > st.max_bytes {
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
            if json_byte_len(obj) <= st.max_bytes {
                break;
            }
            obj.shift_remove(&k);
        }
    }
    if json_byte_len(obj) > st.max_bytes {
        let zero_keys: Vec<String> = obj
            .iter()
            .filter(|(k, v)| {
                !PROTECTED_KEYS.contains(&k.as_str())
                    && (v.as_bool() == Some(false) || v.as_u64() == Some(0))
            })
            .map(|(k, _)| k.clone())
            .collect();
        for k in zero_keys {
            if json_byte_len(obj) <= st.max_bytes {
                break;
            }
            obj.shift_remove(&k);
        }
    }
    if json_byte_len(obj) > st.max_bytes {
        if let Some(probe_obj) = obj.get_mut("probe").and_then(|v| v.as_object_mut()) {
            probe_obj.retain(|k, v| {
                matches!(k.as_str(), "version_code" | "file_size_bytes")
                    || v.as_bool() == Some(true)
                    || v.as_u64().is_some_and(|n| n > 0)
                    || v.as_array().is_some_and(|a| !a.is_empty())
            });
        }
    }
}

fn recovery_field(key: &str) -> &str {
    match key {
        "frames[].design_notes" | "sub_views" => "frames",
        _ => key,
    }
}

fn attach_budget_hints(
    obj: &mut Map<String, Value>,
    budget_tokens: usize,
    st: &mut BudgetState<'_>,
) {
    if st.pruned.is_empty() {
        return;
    }
    obj.insert("budget_tokens".into(), serde_json::json!(budget_tokens));
    obj.insert("budget_pruned".into(), serde_json::json!(st.pruned));
    if st.hints.is_empty() {
        return;
    }
    let enumerate = st.layout_arg == ENUMERATE_LAYOUTS;
    if enumerate {
        // A query page can contain only Model rows. Recover the field per layout
        // and include raw names so decoded aliases cannot obscure the target tab.
        for (key, hint) in &mut st.hints {
            let field = recovery_field(key);
            *hint = format!(
                "maiyulao-cad inspect \"{}\" --fields raw_layout,{field} --full --json{}{}",
                st.ctx.file_hint, st.layout_arg, st.occluded_arg
            );
        }
    }
    // Keep lossless retrieval hints compact so metadata itself never blows the budget.
    let hints_val = serde_json::json!(st.hints);
    let hints_bytes = json_byte_len(&hints_val).saturating_add(r#","retrieval_hints":"#.len());
    let with_hints = json_byte_len(obj).saturating_add(hints_bytes);
    if with_hints <= st.max_bytes
        || (st.hints.contains_key("texts")
            && make_room_for_text_recovery(
                obj,
                &mut st.pruned,
                with_hints.saturating_sub(st.max_bytes),
            ))
    {
        obj.insert("retrieval_hints".into(), hints_val);
        return;
    }
    // Preserve the full input path so compact `reload` never opens a sibling file with
    // the same basename in cwd (#1550).
    let mut fields_csv = Vec::new();
    if enumerate {
        fields_csv.push("raw_layout");
    }
    for key in st.hints.keys() {
        if enumerate {
            let field = recovery_field(key);
            if !fields_csv.contains(&field) {
                fields_csv.push(field);
            }
        } else if !key.contains('[') {
            fields_csv.push(key.as_str());
        }
    }
    let mut compact_hints = BTreeMap::new();
    if !fields_csv.is_empty() {
        compact_hints.insert(
            "reload".to_string(),
            format!(
                "inspect \"{}\" --fields {} --full --json{}{}",
                st.ctx.file_hint,
                fields_csv.join(","),
                st.layout_arg,
                st.occluded_arg
            ),
        );
    } else if let Some((k, v)) = st.hints.iter().next() {
        compact_hints.insert(k.clone(), v.clone());
    }
    obj.insert("retrieval_hints".into(), serde_json::json!(compact_hints));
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
    if obj.get("design_notes_truncated").and_then(Value::as_bool) == Some(true)
        || !obj.get("hint").is_some_and(|hint| json_byte_len(hint) >= excess)
    {
        return false;
    }
    // Dropping the hint key also pays for its name in budget_pruned.
    obj.shift_remove("hint");
    pruned.push("hint".to_string());
    obj.insert("budget_pruned".into(), serde_json::json!(pruned));
    true
}

/// Layout name a `layouts_inspected` entry was inspected under, read the same way
/// `recovery_args_for` reads it (`raw_layout`, then `active_layout`).
fn inspected_entry_layout(entry: &Map<String, Value>) -> Option<String> {
    // A raw tab named "all" is distinct from the multi-layout envelope marker.
    entry.get("raw_layout")
        .and_then(Value::as_str)
        .filter(|l| !l.is_empty())
        .or_else(|| {
            entry.get("active_layout")
                .and_then(Value::as_str)
                .filter(|l| !l.is_empty() && !l.eq_ignore_ascii_case("all"))
        })
        .map(str::to_owned)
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
    apply_multi_layout_token_budget_with_contexts(
        root_inspect,
        budget_tokens,
        InspectRecoveryContext::from_file(file_hint),
        &[],
    );
}

/// Context-preserving variant of [`apply_multi_layout_token_budget_map`] that forwards
/// each inspected layout's pre-projection metadata plus `--include-occluded`.
pub fn apply_multi_layout_token_budget_with_contexts(
    root_inspect: &mut Map<String, Value>,
    budget_tokens: usize,
    ctx: InspectRecoveryContext<'_>,
    per_layout: &[InspectRecoveryContext<'_>],
) {
    if budget_tokens == 0 {
        return;
    }
    let max_bytes = budget_tokens.saturating_mul(4).max(1024);
    if json_byte_len(root_inspect) <= max_bytes {
        return;
    }
    let root_ctx = InspectRecoveryContext {
        file_hint: ctx.file_hint,
        raw_layout: None,
        layout_selection_reason: None,
        include_occluded: ctx.include_occluded,
    };
    // 1. Prune top-level bulky enrichments first so layouts keep as much room as possible.
    apply_inspect_token_budget_map_with_context(root_inspect, budget_tokens, root_ctx);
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
        for (i, item) in arr.iter_mut().enumerate() {
            if let Some(m) = item.as_object_mut() {
                if let Some(&item_ctx) = per_layout.get(i) {
                    apply_inspect_token_budget_map_with_context(m, per, item_ctx);
                } else {
                    // Callers without per-layout metadata (`apply_multi_layout_token_budget_map`,
                    // `apply_token_budget(.., true)`): each entry is still one layout inspected
                    // by name, so scope its hints to that layout rather than letting replay land
                    // on whichever layout auto selection picks.
                    let own = inspected_entry_layout(m);
                    let item_ctx = InspectRecoveryContext {
                        raw_layout: own.as_deref(),
                        layout_selection_reason: own.as_ref().map(|_| "explicit_arg"),
                        ..root_ctx
                    };
                    apply_inspect_token_budget_map_with_context(m, per, item_ctx);
                }
            }
        }
    }
    // 3. Final pass on root to ensure top-level `budget_tokens` reflects the overall constraint.
    if json_byte_len(root_inspect) > max_bytes {
        apply_inspect_token_budget_map_with_context(root_inspect, budget_tokens, root_ctx);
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

    #[test]
    fn multi_layout_budget_without_per_layout_context_scopes_table_hints_to_each_layout() {
        // Legacy callers (`apply_multi_layout_token_budget_map`, `apply_token_budget(.., true)`)
        // pass no per-layout contexts, and `--fields` may have stripped
        // `layout_selection_reason`. Each entry was still inspected by name, so its table hint
        // must carry that layout instead of replaying on the auto-selected one.
        let make_layout = |name: &str, raw_key: &str, spaces: [Value; 2]| {
            let tables: Vec<Value> = (0..6)
                .map(|i| {
                    json!({
                        "source": "acad_table",
                        "space": spaces[i % 2].clone(),
                        "rows": [format!("{name}_ROW_{i}_{}", "x".repeat(240))],
                    })
                })
                .collect();
            let mut entry = json!({ "native_tables": tables });
            entry[raw_key] = json!(name);
            entry
        };
        let mut val = json!({
            "multi_layout": true,
            "active_layout": "all",
            "layout_count": 2,
            "layouts_inspected": [
                make_layout("PaperA", "active_layout", [Value::Null, json!("PaperA:VP2")]),
                make_layout("Model", "raw_layout", [Value::Null, json!("PaperB")]),
            ],
        });
        apply_multi_layout_token_budget_map(val.as_object_mut().unwrap(), 300, "a.dxf");
        for (i, name) in ["PaperA", "Model"].into_iter().enumerate() {
            let hint = val["layouts_inspected"][i]["retrieval_hints"]["native_tables"]
                .as_str()
                .unwrap_or_else(|| panic!("missing {name} hint: {val}"));
            assert!(hint.contains(&format!("--layout \"{name}\"")), "{hint}");
            assert!(hint.contains("--type ACAD_TABLE_CELL "), "{hint}");
            assert!(!hint.contains("--layout all"), "{hint}");
        }
        // Unnamed entries keep the old auto behaviour rather than inventing a layout.
        let mut entry = Map::new();
        entry.insert("active_layout".into(), json!("all"));
        assert_eq!(inspected_entry_layout(&entry), None);
        entry.insert("raw_layout".into(), json!(""));
        assert_eq!(inspected_entry_layout(&entry), None);
        entry.insert("raw_layout".into(), json!("ALL"));
        assert_eq!(inspected_entry_layout(&entry).as_deref(), Some("ALL"));
        entry.insert("raw_layout".into(), json!("Sheet 1"));
        assert_eq!(inspected_entry_layout(&entry).as_deref(), Some("Sheet 1"));
    }

    #[test]
    fn recovery_context_preserves_layout_path_occluded_and_dash_prefix() {
        let texts: Vec<Value> = (0..60).map(|i| json!({"text": format!("T_{i:03} {}", "p".repeat(60))})).collect();
        let mut projected = json!({
            "ok": true,
            "doc_id": "abc-3",
            "texts": texts,
            "texts_total": 60,
            "texts_truncated": false,
        });
        project_fields(&mut projected, "texts");
        let ctx = InspectRecoveryContext {
            file_hint: "sub/plan.dxf",
            raw_layout: Some("Model"),
            layout_selection_reason: Some("explicit_arg"),
            include_occluded: true,
        };
        apply_token_budget_with_context(&mut projected, 300, ctx, false);
        let hint = projected["retrieval_hints"]["texts"]
            .as_str()
            .or_else(|| projected["retrieval_hints"]["reload"].as_str())
            .expect("recovery hint");
        assert!(hint.contains("\"sub/plan.dxf\""), "{hint}");
        assert!(hint.contains("--layout \"Model\""), "{hint}");
        assert!(hint.contains("--include-occluded"), "{hint}");

        let mut dash = json!({
            "ok": true,
            "doc_id": "abc-4",
            "texts": (0..60).map(|i| json!({"text": format!("P_{i:03} {}", "q".repeat(60))})).collect::<Vec<_>>(),
            "texts_total": 60,
            "texts_truncated": false,
        });
        let dash_ctx = InspectRecoveryContext {
            file_hint: "sub/sheet.dxf",
            raw_layout: Some("-A"),
            layout_selection_reason: Some("explicit_arg"),
            include_occluded: false,
        };
        apply_token_budget_with_context(&mut dash, 300, dash_ctx, false);
        let dash_hint = dash["retrieval_hints"]["texts"]
            .as_str()
            .or_else(|| dash["retrieval_hints"]["reload"].as_str())
            .expect("dash recovery hint");
        assert!(dash_hint.contains("\"sub/sheet.dxf\""), "{dash_hint}");
        assert!(
            dash_hint.contains("--layout=\"REPLACE WITH EXACT LAYOUT NAME\""),
            "{dash_hint}"
        );
        assert!(!dash_hint.contains("--include-occluded"), "{dash_hint}");
    }

    #[test]
    fn auto_hybrid_native_tables_hint_uses_all_layouts_only_when_not_explicit() {
        let make_tables = || {
            (0..6)
                .map(|i| {
                    let space = if i < 3 { Value::Null } else { json!("PaperA") };
                    json!({
                        "source": "acad_table",
                        "space": space,
                        "rows": [format!("ROW_{i}_{}", "x".repeat(240))],
                    })
                })
                .collect::<Vec<_>>()
        };
        let mut auto_val = json!({
            "active_layout": "Model",
            "layout_selection_reason": "tilemode_1_model",
            "native_tables": make_tables(),
        });
        apply_token_budget_with_context(
            &mut auto_val,
            300,
            InspectRecoveryContext {
                file_hint: "a.dxf",
                raw_layout: Some("Model"),
                layout_selection_reason: Some("tilemode_1_model"),
                include_occluded: false,
            },
            false,
        );
        let auto_hint = auto_val["retrieval_hints"]["native_tables"]
            .as_str()
            .expect("auto native_tables hint");
        assert!(auto_hint.contains("--type ACAD_TABLE_CELL_DIRECT "), "{auto_hint}");
        assert!(auto_hint.contains("--layout all"), "{auto_hint}");

        let mut explicit_val = json!({
            "active_layout": "Model",
            "layout_selection_reason": "explicit_arg",
            "native_tables": make_tables(),
        });
        apply_token_budget_with_context(
            &mut explicit_val,
            300,
            InspectRecoveryContext {
                file_hint: "a.dxf",
                raw_layout: Some("Model"),
                layout_selection_reason: Some("explicit_arg"),
                include_occluded: false,
            },
            false,
        );
        let explicit_hint = explicit_val["retrieval_hints"]["native_tables"]
            .as_str()
            .expect("explicit native_tables hint");
        assert!(explicit_hint.contains("--layout \"Model\""), "{explicit_hint}");
        assert!(explicit_hint.contains("--type ACAD_TABLE_CELL "), "{explicit_hint}");
        assert!(!explicit_hint.contains("--layout all"), "{explicit_hint}");
    }

    #[test]
    fn auto_paperspace_native_tables_hint_stays_on_active_layout() {
        // TILEMODE=0 auto selection: paper-local tables carry no `space`, Model tables
        // seen through viewports are tagged `<layout>:VP<id>`. Both belong to the active
        // sheet, so replay must not widen to `--layout all` (which would add the Model
        // originals and other sheets' projections).
        for reason in ["tilemode_0_active_paperspace", "tilemode_0_fallback_paperspace"] {
            let tables: Vec<Value> = (0..6)
                .map(|i| {
                    let space = match i % 3 {
                        0 => Value::Null,
                        1 => json!("PaperA:VP2"),
                        _ => json!("papera:VP3"),
                    };
                    json!({
                        "source": "acad_table",
                        "space": space,
                        "rows": [format!("ROW_{i}_{}", "x".repeat(240))],
                    })
                })
                .collect();
            let mut val = json!({
                "active_layout": "PaperA",
                "layout_selection_reason": reason,
                "native_tables": tables,
            });
            apply_token_budget_with_context(
                &mut val,
                300,
                InspectRecoveryContext {
                    file_hint: "a.dxf",
                    raw_layout: Some("PaperA"),
                    layout_selection_reason: Some(reason),
                    include_occluded: false,
                },
                false,
            );
            let hint = val["retrieval_hints"]["native_tables"]
                .as_str()
                .expect("paper native_tables hint");
            assert!(hint.contains("--type ACAD_TABLE_CELL "), "{hint}");
            assert!(!hint.contains("ACAD_TABLE_CELL_DIRECT"), "{hint}");
            assert!(!hint.contains("--layout all"), "{hint}");
        }
    }

    #[test]
    fn widened_native_tables_hint_replays_direct_cells_only() {
        // Defensive widen from an auto PaperSpace sheet (foreign owner) and from an unknown
        // active layout must not replay every viewport projection under `--layout all`.
        for (active, raw, reason, foreign) in [
            ("PaperA", Some("PaperA"), "tilemode_0_active_paperspace", json!("PaperB:VP2")),
            ("PaperA", Some("PaperA"), "tilemode_0_fallback_paperspace", json!("PaperB")),
            ("", None, "tilemode_0_fallback_paperspace", json!("PaperA:VP2")),
        ] {
            let tables: Vec<Value> = (0..6)
                .map(|i| {
                    let space = if i % 2 == 0 { Value::Null } else { foreign.clone() };
                    json!({
                        "source": "acad_table",
                        "space": space,
                        "rows": [format!("ROW_{i}_{}", "x".repeat(240))],
                    })
                })
                .collect();
            let mut val = json!({
                "active_layout": active,
                "layout_selection_reason": reason,
                "native_tables": tables,
            });
            apply_token_budget_with_context(
                &mut val,
                300,
                InspectRecoveryContext {
                    file_hint: "a.dxf",
                    raw_layout: raw,
                    layout_selection_reason: Some(reason),
                    include_occluded: false,
                },
                false,
            );
            let hint = val["retrieval_hints"]["native_tables"]
                .as_str()
                .expect("widened native_tables hint");
            assert!(hint.contains("--type ACAD_TABLE_CELL_DIRECT "), "{hint}");
            assert!(hint.contains("--layout all"), "{hint}");
        }
    }

    #[test]
    fn native_table_owner_maps_viewport_tags_to_their_layout() {
        assert_eq!(native_table_owner("", "PaperA"), "PaperA");
        assert_eq!(native_table_owner("", ""), "Model");
        assert_eq!(native_table_owner("PaperA:VP2", "PaperA"), "PaperA");
        assert_eq!(native_table_owner("Sheet 1:VP-3", "Model"), "Sheet 1");
        // Not a viewport tag: keep the raw space so unknown owners stay foreign.
        assert_eq!(native_table_owner("PaperA:VP", "PaperA"), "PaperA:VP");
        assert_eq!(native_table_owner("PaperA:VPx", "PaperA"), "PaperA:VPx");
        assert_eq!(native_table_owner(":VP2", "Model"), ":VP2");
        assert_eq!(native_table_owner("PaperB", "Model"), "PaperB");

        let mixed = |spaces: &[Value], active: &str| {
            let obj = json!({ "native_tables": spaces
                .iter()
                .map(|s| json!({ "space": s }))
                .collect::<Vec<_>>() });
            native_tables_need_all_layouts(obj.as_object().unwrap(), active)
        };
        // Paper sheet: own + its viewport copies stay scoped.
        assert!(!mixed(&[Value::Null, json!("PaperA:VP2")], "PaperA"));
        // Paper sheet with another sheet's projection (defensive) widens.
        assert!(mixed(&[Value::Null, json!("PaperB:VP2")], "PaperA"));
        // Hybrid Model with merged paper tables widens; Model alone does not.
        assert!(mixed(&[Value::Null, json!("PaperA")], "Model"));
        assert!(!mixed(&[Value::Null, Value::Null], "Model"));
        // A layout literally named `Foo:VP3` is read as Foo's viewport tag (documented).
        assert_eq!(native_table_owner("Foo:VP3", "Model"), "Foo");
        assert!(mixed(&[Value::Null, json!("Foo:VP3")], "Model"));
        // Unknown active layout: widen only when owners differ.
        assert!(!mixed(&[Value::Null], ""));
        assert!(mixed(&[Value::Null, json!("PaperA:VP2")], ""));
        assert!(!mixed(&[], "PaperA"));
    }

    #[test]
    fn frames_only_budget_avoids_dangling_top_level_design_notes_hint() {
        let notes: Vec<Value> = (0..8)
            .map(|i| json!({"header": format!("Note {i}"), "lines": ["a".repeat(180)]}))
            .collect();
        let mut val = json!({
            "design_notes": notes,
            "frames": {"frames": [{
                "design_notes": notes,
                "design_notes_total": 8,
                "design_note_indices": [0, 1, 2, 3, 4, 5, 6, 7],
            }]},
        });
        project_fields(&mut val, "frames");
        let ctx = InspectRecoveryContext {
            file_hint: "sub/unit.dxf",
            raw_layout: Some("Model"),
            layout_selection_reason: Some("explicit_arg"),
            include_occluded: true,
        };
        apply_token_budget_with_context(&mut val, 300, ctx, false);
        assert!(val.get("design_notes").is_none());
        assert!(val["frames"]["frames"][0].get("design_notes").is_none());
        let hint = val["retrieval_hints"]["frames[].design_notes"]
            .as_str()
            .expect("frames[].design_notes recovery hint");
        assert_ne!(
            hint,
            "Use top-level design_notes indexed by frames[].design_note_indices"
        );
        assert!(
            hint.contains("inspect \"sub/unit.dxf\" --fields frames --full --json --layout \"Model\" --include-occluded"),
            "{hint}"
        );
    }
}
