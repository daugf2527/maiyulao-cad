//! Project-level consistency checks over per-sheet facts (pure, zero lexicon, no I/O).
//!
//! The caller collects plain values from public inspect outputs and passes them in as
//! [`ProjectFacts`]; this module never reads files or the environment. Three check classes:
//! - drawing index (catalog) vs provided sheets: a table column qualifies as an index when at
//!   least `min_ratio` of its non-empty cells (and at least `min_hits` cells) are drawing
//!   numbers of the provided sheets or members of one of their numbering families;
//! - dangling references, accepted only with structural evidence (E1 sheet-set field cache,
//!   E2 attribute value of a short attributed INSERT, E3 whole-text `label/TOKEN` fraction) and
//!   only inside a numbering family with at least two provided members; bare text is counted
//!   in `mentions_count` and never reported;
//! - title-block `project` / `company` grouped by value, without any majority vote; revision,
//!   date and scale are not inputs and are never compared across sheets.
//!
//! Evidence levels serialize as `E1` / `E2` / `E3`, one to one with [`Evidence`].
//!
//! Every result describes the provided inputs only (`scope = "provided_inputs"`). Output order
//! is fully sorted, so the result is byte-identical for any input order.

use std::collections::{BTreeMap, BTreeSet};

use serde::Serialize;
use serde_json::{json, Map, Value};

pub use crate::project_audit::SheetKey;

/// Minimum share of a column's non-empty cells that must be drawing-number hits.
pub const CATALOG_MIN_RATIO: f64 = 0.6;
/// Minimum number of drawing-number hits in a column.
pub const CATALOG_MIN_HITS: usize = 3;

/// Index (catalog) column detection thresholds.
#[derive(Clone, Copy, Debug)]
pub struct CatalogThresholds {
    pub min_ratio: f64,
    pub min_hits: usize,
}

impl Default for CatalogThresholds {
    fn default() -> Self {
        Self { min_ratio: CATALOG_MIN_RATIO, min_hits: CATALOG_MIN_HITS }
    }
}

/// Title-block values read at one [`SheetKey`]. All four fields `None` is a valid placeholder
/// for a drawing without any title block.
#[derive(Clone, Debug)]
pub struct SheetTitleFacts {
    pub key: SheetKey,
    pub drawing_no: Option<String>,
    pub drawing_title: Option<String>,
    pub project: Option<String>,
    pub company: Option<String>,
}

/// A table found in a layout; `grid[row][col]` holds the cell text.
#[derive(Clone, Debug)]
pub struct TableFacts {
    pub file: String,
    pub layout: String,
    pub handle: Option<String>,
    pub grid: Vec<Vec<String>>,
}

/// Structural evidence level of a reference candidate.
#[derive(Serialize, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum Evidence {
    /// Cached value of a sheet-set sheet-number field code.
    E1,
    /// Attribute value of an INSERT carrying exactly 2..3 attributes.
    E2,
    /// A single text whose whole string is a `label/TOKEN` fraction.
    E3,
}

/// Referenced drawing-number values found at one source entity.
#[derive(Clone, Debug)]
pub struct RefCandidate {
    pub file: String,
    pub layout: String,
    pub handle: Option<String>,
    pub evidence: Evidence,
    pub values: Vec<String>,
    pub raw_text: String,
}

/// Texts of one member without structural evidence, kept only as occurrence counts per
/// drawing-number key for `coverage.mentions_count`; empty keys are not counted.
#[derive(Clone, Debug)]
pub struct MemberMentions {
    pub file: String,
    pub keys: BTreeMap<String, usize>,
}

impl MemberMentions {
    pub fn from_texts<'a>(file: &str, texts: impl IntoIterator<Item = &'a str>) -> Self {
        let mut keys: BTreeMap<String, usize> = BTreeMap::new();
        for text in texts {
            let key = drawing_no_key(text.trim());
            if !key.is_empty() {
                *keys.entry(key).or_default() += 1;
            }
        }
        Self { file: file.to_owned(), keys }
    }
}

/// A sheet-set field whose cached value is empty, so the reference cannot be evaluated.
#[derive(Clone, Debug)]
pub struct UnparsedField {
    pub file: String,
    pub layout: String,
    pub handle: Option<String>,
}

/// All facts of one project, gathered member by member.
#[derive(Clone, Debug, Default)]
pub struct ProjectFacts {
    pub sheets: Vec<SheetTitleFacts>,
    pub tables: Vec<TableFacts>,
    pub references: Vec<RefCandidate>,
    pub mentions: Vec<MemberMentions>,
    pub unparsed_fields: Vec<UnparsedField>,
}

impl ProjectFacts {
    pub fn extend(&mut self, other: ProjectFacts) {
        self.sheets.extend(other.sheets);
        self.tables.extend(other.tables);
        self.references.extend(other.references);
        self.mentions.extend(other.mentions);
        self.unparsed_fields.extend(other.unparsed_fields);
    }
}

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct SheetEntry {
    pub key: SheetKey,
    pub drawing_no: Option<String>,
    pub drawing_no_key: Option<String>,
}

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Finding {
    pub code: &'static str,
    pub sheets: Vec<SheetKey>,
    pub detail: Map<String, Value>,
}

#[derive(Serialize, Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct RefSource {
    pub file: String,
    pub layout: String,
}

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct DanglingRef {
    pub source: RefSource,
    pub handle: Option<String>,
    pub token: String,
    pub evidence_level: Evidence,
    pub class: &'static str,
    pub raw_text: String,
}

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct FieldGroup {
    pub field: &'static str,
    pub values: BTreeMap<String, Vec<SheetKey>>,
}

#[derive(Serialize, Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct NotEvaluated {
    pub check: &'static str,
    pub reason: &'static str,
    pub sheet: Option<SheetKey>,
    pub field: Option<&'static str>,
}

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Coverage {
    pub sheets_total: usize,
    pub sheets_with_drawing_no: usize,
    pub index_found: bool,
    pub families: Vec<String>,
    pub references_total: usize,
    pub mentions_count: usize,
}

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct ProjectConsistency {
    pub scope: &'static str,
    pub sheets: Vec<SheetEntry>,
    pub findings: Vec<Finding>,
    pub dangling_refs: Vec<DanglingRef>,
    pub field_groups: Vec<FieldGroup>,
    pub not_evaluated: Vec<NotEvaluated>,
    pub coverage: Coverage,
}

/// Fullwidth folding: U+FF01..U+FF5E -> U+0021..U+007E and U+3000 -> ' '. This is the only
/// NFKC subset applied by this module.
fn fold_fullwidth(c: char) -> char {
    match c {
        '\u{FF01}'..='\u{FF5E}' => char::from_u32(c as u32 - 0xFEE0).unwrap_or(c),
        '\u{3000}' => ' ',
        _ => c,
    }
}

/// Normalised drawing-number key: fullwidth folding, dash variants to `-`, ASCII uppercase,
/// all whitespace removed. Leading zeros, dots and suffix letters are kept.
pub fn drawing_no_key(raw: &str) -> String {
    raw.chars()
        .map(fold_fullwidth)
        .map(|c| match c {
            '\u{2010}' | '\u{2011}' | '\u{2012}' | '\u{2013}' | '\u{2014}' | '\u{2212}' => '-',
            _ => c,
        })
        .filter(|c| !c.is_whitespace())
        .map(|c| c.to_ascii_uppercase())
        .collect()
}

/// Numbering family of a key: the non-empty prefix before its trailing digit run (an optional
/// single trailing ASCII letter is ignored). Keys without a prefix have no family.
pub fn numbering_family(key: &str) -> Option<String> {
    let base = match key.chars().last() {
        Some(c) if c.is_ascii_alphabetic() => &key[..key.len() - 1],
        _ => key,
    };
    let prefix = base.trim_end_matches(|c: char| c.is_ascii_digit());
    if prefix.len() == base.len() || prefix.is_empty() {
        return None;
    }
    Some(prefix.to_owned())
}

/// Split a whole text of the form `<label>/<token>` (label 1..4 ASCII alphanumerics, token
/// 1..32 non-whitespace characters, optional spaces around `/`).
pub fn e3_fraction(text: &str) -> Option<(String, String)> {
    let (label, token) = text.trim().split_once('/')?;
    let label = label.trim_end();
    let token = token.trim_start();
    let label_ok = (1..=4).contains(&label.len()) && label.chars().all(|c| c.is_ascii_alphanumeric());
    let token_len = token.chars().count();
    let token_ok = (1..=32).contains(&token_len) && !token.chars().any(char::is_whitespace);
    (label_ok && token_ok).then(|| (label.to_owned(), token.to_owned()))
}

/// Classify a field code: `None` when it is not a sheet-set sheet-number field,
/// `Some(Ok(value))` for a non-empty cached value, `Some(Err(()))` when the cache is empty.
pub fn e1_sheet_field(code: &str, cached_value: &str) -> Option<Result<String, ()>> {
    if !code.contains("AcSm") || !(code.contains("SheetView") || code.contains("Sheet.Number")) {
        return None;
    }
    let value = cached_value.trim();
    Some(if value.is_empty() { Err(()) } else { Ok(value.to_owned()) })
}

/// Text comparison form: fullwidth folding, whitespace runs folded, trimmed, ASCII uppercase.
fn fold_text(s: &str) -> String {
    let folded: String = s.chars().map(fold_fullwidth).collect();
    folded.split_whitespace().collect::<Vec<_>>().join(" ").to_ascii_uppercase()
}

fn trimmed(value: &Option<String>) -> Option<&str> {
    value.as_deref().map(str::trim).filter(|s| !s.is_empty())
}

fn bbox_contains([xmin, ymin, xmax, ymax]: [f64; 4], x: f64, y: f64) -> bool {
    x >= xmin && x <= xmax && y >= ymin && y <= ymax
}

/// Tables of one member, each attributed to its own layout (`space`, or the active layout when
/// unset or when `space` is a viewport of the active layout, `"{active_layout}:VP<id>"`), plus
/// the table areas whose texts are cell contents of the active layout. Tables of paper layouts
/// merged into a model-space inspect never exclude model-space texts. A stitched table belongs
/// to the layout of the table whose bbox equals its first part's bbox.
fn member_tables<'a>(
    rel_path: &str,
    active_layout: &'a str,
    native: &'a [crate::NativeTableItem],
    grid: &'a [crate::GridTableItem],
    stitched: &[crate::advanced_tables::StitchedTableItem],
) -> (Vec<TableFacts>, Vec<[f64; 4]>) {
    let viewport_prefix = format!("{active_layout}:VP");
    let owner = |space: Option<&'a str>| match space {
        Some(s) if !s.starts_with(&viewport_prefix) => s,
        _ => active_layout,
    };
    let parts: Vec<(&Option<String>, &Vec<Vec<String>>, [f64; 4], &str)> = native
        .iter()
        .map(|t| (&t.handle, &t.grid, t.bbox, owner(t.space.as_deref())))
        .chain(grid.iter().map(|t| (&t.handle, &t.grid, t.bbox, owner(t.space.as_deref()))))
        .collect();
    let table = |layout: &str, handle: &Option<String>, grid: &Vec<Vec<String>>| TableFacts {
        file: rel_path.to_owned(),
        layout: layout.to_owned(),
        handle: handle.clone(),
        grid: grid.clone(),
    };
    let mut tables = Vec::new();
    let mut excluded = Vec::new();
    for &(handle, cells, bbox, layout) in &parts {
        tables.push(table(layout, handle, cells));
        if layout == active_layout {
            excluded.push(bbox);
        }
    }
    for t in stitched {
        let layout = t
            .part_bboxes
            .first()
            .and_then(|first| parts.iter().find(|p| p.2 == *first))
            .map_or(active_layout, |p| p.3);
        tables.push(table(layout, &None, &t.grid));
        if layout == active_layout {
            excluded.extend(t.part_bboxes.iter().copied());
        }
    }
    (tables, excluded)
}

/// Gather the facts of one loaded member from its public inspect output, its title-block
/// candidates and the INSERT attributes of every layout (model space and paper layouts).
/// Tables come from the active layout and, for a hybrid model-space inspect, the paper
/// layouts merged into it, each attributed to its own layout; field codes and texts come from
/// the active layout. A member without any title-block candidate still yields one all-`None`
/// sheet, so it stays visible in `sheets`, `coverage` and `not_evaluated`.
pub(crate) fn collect_member_facts(
    rel_path: &str,
    doc: &acadrust::CadDocument,
    inspect: &crate::InspectOutput,
    candidates: &[crate::project_audit::SheetTitleCandidate],
) -> ProjectFacts {
    let layout = &inspect.active_layout;
    let mut facts = ProjectFacts::default();

    facts.sheets = candidates
        .iter()
        .map(|c| SheetTitleFacts {
            key: c.key.clone(),
            drawing_no: c.drawing_no.clone(),
            drawing_title: c.drawing_title.clone(),
            project: c.project.clone(),
            company: c.company.clone(),
        })
        .collect();
    if candidates.is_empty() {
        facts.sheets.push(SheetTitleFacts {
            key: SheetKey { file: rel_path.to_owned(), layout: layout.clone(), frame_index: None },
            drawing_no: None,
            drawing_title: None,
            project: None,
            company: None,
        });
    }

    let (tables, table_areas) = member_tables(
        rel_path,
        layout,
        &inspect.native_tables,
        &inspect.grid_tables,
        &inspect.stitched_tables,
    );
    facts.tables = tables;

    // Texts inside the title block or an active-layout table are cell contents, not references.
    let mut excluded: Vec<[f64; 4]> = inspect.title_block.iter().map(|tb| tb.text_bbox()).collect();
    excluded.extend(table_areas);
    let mut plain_texts: Vec<&str> = Vec::new();
    for t in &inspect.texts {
        if excluded.iter().any(|b| bbox_contains(*b, t.x, t.y)) {
            continue;
        }
        match e3_fraction(&t.text) {
            Some((_, token)) => facts.references.push(RefCandidate {
                file: rel_path.to_owned(),
                layout: layout.clone(),
                handle: t.handle.clone(),
                evidence: Evidence::E3,
                values: vec![token],
                raw_text: t.text.clone(),
            }),
            None => plain_texts.push(&t.text),
        }
    }
    let mentions = MemberMentions::from_texts(rel_path, plain_texts);
    if !mentions.keys.is_empty() {
        facts.mentions.push(mentions);
    }

    for f in &inspect.dynamic_fields {
        let handle = Some(f.owner_handle.clone().unwrap_or_else(|| f.handle.clone()));
        match e1_sheet_field(&f.code, &f.value) {
            Some(Ok(value)) => facts.references.push(RefCandidate {
                file: rel_path.to_owned(),
                layout: layout.clone(),
                handle,
                evidence: Evidence::E1,
                values: vec![value],
                raw_text: f.value.clone(),
            }),
            Some(Err(())) => facts.unparsed_fields.push(UnparsedField {
                file: rel_path.to_owned(),
                layout: layout.clone(),
                handle,
            }),
            None => {}
        }
    }

    for (name, block) in crate::collect_layouts(doc) {
        for ins in crate::layout_entities(doc, block).into_iter().filter_map(cad_kernel::as_insert) {
            let values: Vec<String> = ins
                .attributes
                .iter()
                .map(|a| a.value.trim())
                .filter(|v| !v.is_empty())
                .map(str::to_owned)
                .collect();
            if (2..=3).contains(&values.len()) {
                facts.references.push(RefCandidate {
                    file: rel_path.to_owned(),
                    layout: name.clone(),
                    handle: Some(format!("{:X}", ins.common.handle.value())),
                    evidence: Evidence::E2,
                    raw_text: values.join(" "),
                    values,
                });
            }
        }
    }
    facts
}

/// Run all checks with the default catalog thresholds.
pub fn check(facts: &ProjectFacts) -> ProjectConsistency {
    check_with_thresholds(facts, CatalogThresholds::default())
}

/// Provided sheet numbers: key -> sheets holding it, and the families with >= 2 member keys.
struct KeyIndex<'a> {
    by_key: BTreeMap<String, Vec<&'a SheetTitleFacts>>,
    families: BTreeSet<String>,
}

impl KeyIndex<'_> {
    fn is_hit(&self, key: &str) -> bool {
        self.by_key.contains_key(key) || self.in_family(key)
    }

    fn in_family(&self, key: &str) -> bool {
        numbering_family(key).is_some_and(|f| self.families.contains(&f))
    }
}

/// One detected drawing index: listed keys with their first raw cell, title and rows.
struct Catalog<'a> {
    table: &'a TableFacts,
    rows: BTreeMap<String, CatalogRow>,
}

struct CatalogRow {
    drawing_no: String,
    title: Option<String>,
    rows: Vec<usize>,
}

fn cell(table: &TableFacts, row: usize, col: usize) -> &str {
    table.grid[row].get(col).map(|s| s.trim()).unwrap_or("")
}

fn detect_catalog<'a>(table: &'a TableFacts, idx: &KeyIndex, t: CatalogThresholds) -> Option<Catalog<'a>> {
    let n_cols = table.grid.iter().map(Vec::len).max().unwrap_or(0);
    let n_rows = table.grid.len();
    let column_counts = |col: usize| -> (usize, usize) {
        let mut non_empty = 0;
        let mut hits = 0;
        for row in 0..n_rows {
            let text = cell(table, row, col);
            if text.is_empty() {
                continue;
            }
            non_empty += 1;
            if idx.is_hit(&drawing_no_key(text)) {
                hits += 1;
            }
        }
        (non_empty, hits)
    };
    let mut best: Option<(usize, usize)> = None;
    for col in 0..n_cols {
        let (non_empty, hits) = column_counts(col);
        let qualifies = hits >= t.min_hits && non_empty > 0 && hits as f64 / non_empty as f64 >= t.min_ratio;
        if qualifies && best.map_or(true, |(_, h)| hits > h) {
            best = Some((col, hits));
        }
    }
    let (col, _) = best?;
    let mut title_col: Option<(usize, usize)> = None;
    for cand in [col.checked_add(1).filter(|c| *c < n_cols), col.checked_sub(1)].into_iter().flatten() {
        let (non_empty, hits) = column_counts(cand);
        let non_key = non_empty - hits;
        if title_col.map_or(true, |(_, n)| non_key > n) {
            title_col = Some((cand, non_key));
        }
    }
    let mut rows: BTreeMap<String, CatalogRow> = BTreeMap::new();
    for row in 0..n_rows {
        let text = cell(table, row, col);
        let key = drawing_no_key(text);
        if text.is_empty() || !idx.is_hit(&key) {
            continue;
        }
        let entry = rows.entry(key).or_insert_with(|| CatalogRow {
            drawing_no: text.to_owned(),
            title: title_col.map(|(c, _)| cell(table, row, c)).filter(|s| !s.is_empty()).map(str::to_owned),
            rows: Vec::new(),
        });
        entry.rows.push(row);
    }
    Some(Catalog { table, rows })
}

fn catalog_ref(table: &TableFacts) -> Value {
    json!({ "file": table.file, "layout": table.layout, "handle": table.handle })
}

fn finding(code: &'static str, sheets: Vec<SheetKey>, detail: Value) -> Finding {
    let detail = match detail {
        Value::Object(map) => map,
        _ => Map::new(),
    };
    Finding { code, sheets, detail }
}

/// Run all checks; the output depends only on the facts and `t`, never on input order.
pub fn check_with_thresholds(facts: &ProjectFacts, t: CatalogThresholds) -> ProjectConsistency {
    check_with_coverage(facts, t, false)
}

/// A member cap leaves the unscanned sheets and their catalogs unknown. Keep positive
/// observations from loaded facts but do not infer absences across the truncated project.
pub(crate) fn check_truncated_members(facts: &ProjectFacts) -> ProjectConsistency {
    check_with_coverage(facts, CatalogThresholds::default(), true)
}

fn check_with_coverage(
    facts: &ProjectFacts,
    t: CatalogThresholds,
    members_truncated: bool,
) -> ProjectConsistency {
    let mut findings: Vec<Finding> = Vec::new();
    let mut not_evaluated: Vec<NotEvaluated> = Vec::new();
    if members_truncated {
        for check in ["catalog_membership", "dangling_references"] {
            not_evaluated.push(NotEvaluated { check, reason: "member_scan_truncated", sheet: None, field: None });
        }
    }

    // Sheets and the provided key set.
    let mut sheets: Vec<SheetEntry> = facts
        .sheets
        .iter()
        .map(|s| {
            let raw = trimmed(&s.drawing_no);
            SheetEntry {
                key: s.key.clone(),
                drawing_no: raw.map(str::to_owned),
                drawing_no_key: raw.map(drawing_no_key),
            }
        })
        .collect();
    sheets.sort_by(|a, b| (&a.key, &a.drawing_no).cmp(&(&b.key, &b.drawing_no)));
    let mut by_key: BTreeMap<String, Vec<&SheetTitleFacts>> = BTreeMap::new();
    for s in &facts.sheets {
        match trimmed(&s.drawing_no) {
            Some(raw) => by_key.entry(drawing_no_key(raw)).or_default().push(s),
            None => not_evaluated.push(NotEvaluated {
                check: "drawing_no",
                reason: "drawing_no_missing",
                sheet: Some(s.key.clone()),
                field: None,
            }),
        }
    }
    for holders in by_key.values_mut() {
        holders.sort_by(|a, b| {
            (&a.key, &a.drawing_no, &a.drawing_title).cmp(&(&b.key, &b.drawing_no, &b.drawing_title))
        });
    }
    let mut family_members: BTreeMap<String, usize> = BTreeMap::new();
    for key in by_key.keys() {
        if let Some(f) = numbering_family(key) {
            *family_members.entry(f).or_default() += 1;
        }
    }
    let families: BTreeSet<String> =
        family_members.into_iter().filter(|(_, n)| *n >= 2).map(|(f, _)| f).collect();
    let idx = KeyIndex { by_key, families };

    // Drawing index (catalog) vs provided sheets.
    let mut tables: Vec<&TableFacts> = facts.tables.iter().collect();
    tables.sort_by(|a, b| (&a.file, &a.layout, &a.handle, &a.grid).cmp(&(&b.file, &b.layout, &b.handle, &b.grid)));
    let catalogs: Vec<Catalog> = tables.into_iter().filter_map(|tb| detect_catalog(tb, &idx, t)).collect();
    let listed: BTreeSet<&str> = catalogs.iter().flat_map(|c| c.rows.keys().map(String::as_str)).collect();
    for cat in &catalogs {
        for (key, row) in &cat.rows {
            if row.rows.len() >= 2 {
                findings.push(finding(
                    "index_duplicate_row",
                    Vec::new(),
                    json!({ "drawing_no": row.drawing_no, "catalog": catalog_ref(cat.table), "rows": row.rows }),
                ));
            }
            match idx.by_key.get(key) {
                None if !members_truncated => findings.push(finding(
                    "index_listed_not_provided",
                    Vec::new(),
                    json!({ "drawing_no": row.drawing_no, "catalog": catalog_ref(cat.table) }),
                )),
                None => (),
                Some(holders) => {
                    let Some(index_title) = row.title.as_deref() else { continue };
                    for s in holders {
                        let Some(tb_title) = trimmed(&s.drawing_title) else { continue };
                        if fold_text(index_title) != fold_text(tb_title) {
                            findings.push(finding(
                                "index_title_mismatch",
                                vec![s.key.clone()],
                                json!({
                                    "drawing_no": trimmed(&s.drawing_no),
                                    "index_title": index_title,
                                    "title_block_title": tb_title,
                                }),
                            ));
                        }
                    }
                }
            }
        }
    }
    if catalogs.is_empty() {
        not_evaluated.push(NotEvaluated { check: "catalog", reason: "index_not_found", sheet: None, field: None });
    } else if !members_truncated {
        let catalog_layouts: BTreeSet<(&str, &str)> =
            catalogs.iter().map(|c| (c.table.file.as_str(), c.table.layout.as_str())).collect();
        for (key, holders) in &idx.by_key {
            if listed.contains(key.as_str()) {
                continue;
            }
            let unindexed: Vec<&&SheetTitleFacts> = holders
                .iter()
                .filter(|s| !catalog_layouts.contains(&(s.key.file.as_str(), s.key.layout.as_str())))
                .collect();
            if let Some(first) = unindexed.first() {
                findings.push(finding(
                    "provided_not_indexed",
                    unindexed.iter().map(|s| s.key.clone()).collect(),
                    json!({ "drawing_no": trimmed(&first.drawing_no) }),
                ));
            }
        }
    }

    // References with structural evidence.
    let mut dangling_refs: Vec<DanglingRef> = Vec::new();
    let mut references_total = 0;
    for r in &facts.references {
        for value in &r.values {
            references_total += 1;
            let key = drawing_no_key(value);
            // Provided keys (including the referencing file's own number) resolve; only keys of a
            // known numbering family that no provided sheet holds dangle.
            if members_truncated || idx.by_key.contains_key(&key) || !idx.in_family(&key) {
                continue;
            }
            dangling_refs.push(DanglingRef {
                source: RefSource { file: r.file.clone(), layout: r.layout.clone() },
                handle: r.handle.clone(),
                token: value.clone(),
                evidence_level: r.evidence,
                class: if listed.contains(key.as_str()) {
                    "dangling_indexed_not_provided"
                } else {
                    "dangling_not_indexed"
                },
                raw_text: r.raw_text.clone(),
            });
        }
    }
    dangling_refs.sort_by(|a, b| {
        (&a.source, &a.token, a.evidence_level, &a.handle, a.class, &a.raw_text)
            .cmp(&(&b.source, &b.token, b.evidence_level, &b.handle, b.class, &b.raw_text))
    });
    for u in &facts.unparsed_fields {
        not_evaluated.push(NotEvaluated {
            check: "references",
            reason: "field_code_unparsed",
            sheet: Some(SheetKey { file: u.file.clone(), layout: u.layout.clone(), frame_index: None }),
            field: None,
        });
    }
    let mentions_count: usize = facts
        .mentions
        .iter()
        .flat_map(|m| m.keys.iter().map(move |(key, n)| (m.file.as_str(), key, *n)))
        .filter(|(file, key, _)| {
            idx.by_key.get(*key).is_some_and(|holders| holders.iter().any(|s| s.key.file != *file))
        })
        .map(|(_, _, n)| n)
        .sum();

    // Title-block fields grouped by value.
    let mut field_groups: Vec<FieldGroup> = Vec::new();
    let fields: [(&'static str, fn(&SheetTitleFacts) -> &Option<String>); 2] =
        [("project", |s| &s.project), ("company", |s| &s.company)];
    for (field, get) in fields {
        let mut values: BTreeMap<String, Vec<SheetKey>> = BTreeMap::new();
        for s in &facts.sheets {
            if let Some(v) = trimmed(get(s)) {
                values.entry(fold_text(v)).or_default().push(s.key.clone());
            }
        }
        let valued: usize = values.values().map(Vec::len).sum();
        if valued < 2 {
            not_evaluated.push(NotEvaluated { check: "fields", reason: "insufficient_sheets", sheet: None, field: Some(field) });
            continue;
        }
        for keys in values.values_mut() {
            keys.sort();
        }
        if values.len() >= 2 {
            let mut involved: Vec<SheetKey> = values.values().flatten().cloned().collect();
            involved.sort();
            findings.push(finding("titleblock_field_values_differ", involved, json!({ "field": field })));
        }
        field_groups.push(FieldGroup { field, values });
    }

    // The same drawing number held by sheets of different files.
    for (key, holders) in &idx.by_key {
        let files: BTreeSet<&str> = holders.iter().map(|s| s.key.file.as_str()).collect();
        if files.len() >= 2 {
            findings.push(finding(
                "duplicate_drawing_no",
                holders.iter().map(|s| s.key.clone()).collect(),
                json!({ "drawing_no_key": key }),
            ));
        }
    }

    let mut keyed: Vec<(String, Finding)> = findings
        .into_iter()
        .map(|f| (serde_json::to_string(&f.detail).unwrap_or_default(), f))
        .collect();
    keyed.sort_by(|(da, a), (db, b)| (a.code, &a.sheets, da).cmp(&(b.code, &b.sheets, db)));
    keyed.dedup_by(|(da, a), (db, b)| a.code == b.code && a.sheets == b.sheets && da == db);
    let findings = keyed.into_iter().map(|(_, f)| f).collect();
    not_evaluated.sort();
    not_evaluated.dedup();

    ProjectConsistency {
        scope: "provided_inputs",
        coverage: Coverage {
            sheets_total: sheets.len(),
            sheets_with_drawing_no: sheets.iter().filter(|s| s.drawing_no.is_some()).count(),
            index_found: !catalogs.is_empty(),
            families: idx.families.iter().cloned().collect(),
            references_total,
            mentions_count,
        },
        sheets,
        findings,
        dangling_refs,
        field_groups,
        not_evaluated,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::advanced_tables::StitchedTableItem;
    use crate::{GridTableItem, NativeTableItem};

    fn native(bbox: [f64; 4], space: Option<&str>) -> NativeTableItem {
        NativeTableItem {
            source: "native",
            layer: "0".into(),
            table_title: None,
            bbox,
            row_count: 1,
            col_count: 1,
            cell_count: 1,
            rows: Vec::new(),
            grid: vec![vec!["A-101".into()]],
            cells: Vec::new(),
            handle: Some("1A".into()),
            space: space.map(str::to_owned),
        }
    }

    fn grid(bbox: [f64; 4], space: Option<&str>) -> GridTableItem {
        GridTableItem {
            source: "grid",
            table_title: None,
            bbox,
            row_count: 1,
            col_count: 1,
            cell_count: 1,
            rows: Vec::new(),
            grid: vec![vec!["A-102".into()]],
            cells: Vec::new(),
            handle: None,
            space: space.map(str::to_owned),
            angle_deg: None,
            table_style: None,
        }
    }

    fn stitched(part_bboxes: Vec<[f64; 4]>) -> StitchedTableItem {
        StitchedTableItem {
            table_title: None,
            part_count: part_bboxes.len(),
            part_bboxes,
            col_count: 1,
            row_count: 1,
            grid: vec![vec!["A-103".into()]],
        }
    }

    const PAPER: [f64; 4] = [0.0, 0.0, 10.0, 10.0];
    const PAPER_PART: [f64; 4] = [20.0, 0.0, 30.0, 10.0];
    const MODEL: [f64; 4] = [100.0, 100.0, 110.0, 110.0];
    const NAMED_MODEL: [f64; 4] = [200.0, 200.0, 210.0, 210.0];

    #[test]
    fn paper_table_keeps_its_layout_and_never_excludes_model_texts() {
        let (tables, excluded) =
            member_tables("a.dwg", "Model", &[native(PAPER, Some("Index"))], &[grid(MODEL, None)], &[]);
        let layouts: Vec<&str> = tables.iter().map(|t| t.layout.as_str()).collect();
        assert_eq!(layouts, ["Index", "Model"]);
        assert_eq!(excluded, vec![MODEL]);
    }

    #[test]
    fn unset_or_active_space_tables_belong_to_the_active_layout() {
        let (tables, excluded) = member_tables(
            "a.dwg",
            "Model",
            &[native(MODEL, None)],
            &[grid(NAMED_MODEL, Some("Model"))],
            &[],
        );
        assert!(tables.iter().all(|t| t.layout == "Model"));
        assert_eq!(excluded, vec![MODEL, NAMED_MODEL]);
    }

    #[test]
    fn viewport_projected_model_table_belongs_to_the_active_paper_layout() {
        let (tables, excluded) = member_tables(
            "a.dwg",
            "A1",
            &[native(PAPER, Some("A1:VP2"))],
            &[grid(PAPER_PART, Some("Index"))],
            &[stitched(vec![PAPER])],
        );
        let layouts: Vec<&str> = tables.iter().map(|t| t.layout.as_str()).collect();
        assert_eq!(layouts, ["A1", "Index", "A1"]);
        assert_eq!(excluded, vec![PAPER, PAPER]);
    }

    #[test]
    fn stitched_table_follows_its_first_part() {
        let (tables, excluded) = member_tables(
            "a.dwg",
            "Model",
            &[native(PAPER, Some("Index"))],
            &[grid(PAPER_PART, Some("Index")), grid(MODEL, None)],
            &[stitched(vec![PAPER, PAPER_PART]), stitched(vec![MODEL])],
        );
        assert_eq!(tables[3].layout, "Index");
        assert_eq!(tables[4].layout, "Model");
        assert_eq!(excluded, vec![MODEL, MODEL]);
    }

    #[test]
    fn mentions_count_occurrences_per_key() {
        let m = MemberMentions::from_texts("a.dwg", [" A-102 ", "A-102", "LEVEL 1", ""]);
        let expected: BTreeMap<String, usize> = [("A-102".to_owned(), 2), ("LEVEL1".to_owned(), 1)].into();
        assert_eq!(m.keys, expected);
        assert_eq!(m.file, "a.dwg");
    }
}
