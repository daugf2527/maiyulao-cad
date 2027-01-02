//! Pure-Rust floor-plan vs. room/capacity schedule reconciliation (Issue #203).
//!
//! Consumes extracted [`VirtualRoom`]s, schedule tables (`grid_tables` + `native_tables`),
//! and floor-plan block instances to:
//! 1. Parse bilingual (EN / CN / European decimal comma) room-area & seat-capacity schedules.
//! 2. Reconcile room areas across 1-to-1 rooms, many-to-1 open zones (e.g. Dining + Food line,
//!    Baking + Hot kitchen), and 1-to-many split chambers (e.g. dual-chamber Cold kitchen).
//! 3. Audit declared seat / person capacity against real floor-plan chair/seat block instances
//!    outside schedule table bboxes.

use crate::dimensions_scale::{GridTableItem, NativeTableItem};
use crate::domains::aec_rooms::VirtualRoom;
use crate::domains::takeoff_defaults::{
    effective_counting_rules, effective_room_closure_rules, effective_schedule_schemas,
};
use crate::scene_ir::{
    list_block_instances_with_opts, BlockInstanceQueryOpts, BlockInstanceRow,
};
use cad_plugin_api::{CountingRule, RulePack, ScheduleSchemaRule};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};

/// Lightweight block placement view used by [`reconcile_rooms_with_tables`].
#[derive(Debug, Clone, Copy)]
pub struct PlanBlockPoint<'a> {
    pub block_name: &'a str,
    pub canonical_block: Option<&'a str>,
    pub layer: &'a str,
    pub x: f64,
    pub y: f64,
}

impl<'a> From<&'a BlockInstanceRow> for PlanBlockPoint<'a> {
    fn from(r: &'a BlockInstanceRow) -> Self {
        Self {
            block_name: r.block_name.as_str(),
            canonical_block: r.canonical_block.as_deref(),
            layer: r.layer.as_str(),
            x: r.x,
            y: r.y,
        }
    }
}

#[inline]
fn r2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

#[inline]
fn r3(v: f64) -> f64 {
    (v * 1000.0).round() / 1000.0
}

/// A single parsed row from a room-area or seat-capacity schedule table.
#[derive(Debug, Clone, Serialize)]
pub struct ScheduledRoomRow {
    /// Canonical room code/number (e.g. `"101"`, `"A-102"`, or room name if unnumbered).
    pub code: String,
    /// Optional descriptive name (e.g. `"Office"`, `"Dining area for 208 persons"`, `"会议室"`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Scheduled net area in m², if present.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scheduled_area_m2: Option<f64>,
    /// Declared seat / person capacity, if present in a column or inline room description.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub declared_seats: Option<usize>,
    /// Bounding box `[xmin, ymin, xmax, ymax]` of the source schedule table.
    pub table_bbox: [f64; 4],
}

/// One reconciled room or open-zone area check comparing plan geometry against schedule truth.
#[derive(Debug, Clone, Serialize)]
pub struct RoomAreaCheckItem {
    /// `"one_to_one"` | `"many_to_one_open_zone"` | `"one_to_many_split"` | `"many_to_many_zone"` | `"unmatched_schedule"`
    pub match_kind: &'static str,
    pub room_codes: Vec<String>,
    pub room_names: Vec<String>,
    pub virtual_room_ids: Vec<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub measured_area_m2: Option<f64>,
    pub scheduled_area_m2: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub diff_m2: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rel_err_pct: Option<f64>,
    /// `"ok"` (rel_err <= 5%) | `"mismatch"` (rel_err > 5%) | `"unmatched"` | `"uncalibrated"`
    pub status: &'static str,
}

/// Seat / person capacity audit comparing schedule declaration against floor-plan seat blocks.
#[derive(Debug, Clone, Serialize)]
pub struct CapacityCheckItem {
    pub room_code: String,
    pub room_label: String,
    pub declared_seats: usize,
    pub actual_blocks: usize,
    pub diff: i64,
    pub block_names: Vec<String>,
    /// `"room_polygon"` (counted strictly inside matched room polygon) or `"floor_plan"` (plan-wide fallback).
    pub count_scope: &'static str,
    /// `"ok"` (`diff == 0`) | `"plan_short"` (`diff < 0`) | `"plan_extra"` (`diff > 0`)
    pub status: &'static str,
}

/// Complete room-area & capacity reconciliation report between floor-plan [`VirtualRoom`]s
/// and extracted schedule tables.
#[derive(Debug, Clone, Serialize)]
pub struct RoomScheduleReconciliation {
    pub schedule_tables_found: usize,
    pub scheduled_rooms_total: usize,
    pub rooms_matched: usize,
    pub rooms_within_2_pct: usize,
    pub rooms_within_5_pct: usize,
    pub rooms_mismatched: usize,
    pub rooms_unmatched: usize,
    pub standalone_one_to_one_matched: usize,
    pub standalone_within_2_pct: usize,
    pub standalone_within_5_pct: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total_scheduled_area_m2: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total_matched_measured_area_m2: Option<f64>,
    pub area_checks: Vec<RoomAreaCheckItem>,
    pub capacity_checks: Vec<CapacityCheckItem>,
}

// ---------------------------------------------------------------------------
// Declarative RulePack-driven schedule parser + pure-structural SI fallback
// (ZERO hardcoded language keywords in this module — all lexicons live in
// `RulePack.takeoff.schedule_schemas` / ablatable `takeoff_defaults.rs`).
// ---------------------------------------------------------------------------

fn cell_matches_header_token(cell: &str, tok: &str, strict_short: bool) -> bool {
    let t = cell.trim();
    let k = tok.trim();
    if t.is_empty() || k.is_empty() {
        return false;
    }
    let t_lo = t.to_ascii_lowercase();
    let k_lo = k.to_ascii_lowercase();
    if t_lo == k_lo {
        return true;
    }
    let k_is_short_ascii = strict_short && k.is_ascii() && k.len() <= 3;
    if k_is_short_ascii {
        return false;
    }
    t_lo.contains(&k_lo) || t.contains(k)
}

fn cell_matches_any_header(cell: &str, tokens: &[String], strict_short: bool) -> bool {
    tokens
        .iter()
        .any(|tok| cell_matches_header_token(cell, tok, strict_short))
}

fn is_summary_row_with_schema(cell: &str, summary_tokens: &[String]) -> bool {
    let t = cell.trim();
    if t.is_empty() {
        return true;
    }
    let lo = t.to_ascii_lowercase();
    summary_tokens.iter().any(|tok| {
        let k = tok.trim();
        if k.is_empty() {
            return false;
        }
        if k.is_ascii() {
            let kl = k.to_ascii_lowercase();
            lo == kl
                || lo.starts_with(&format!("{kl} "))
                || lo.starts_with(&format!("{kl}:"))
        } else {
            t.contains(k)
        }
    })
}

/// Pure SI physical-unit indicator (ISO 80000 area symbols: `m²`, `m2`, `㎡`, `sq.m`) —
/// language-independent structural signal used ONLY as fallback when schemas are ablated.
fn has_si_area_unit_symbol(cell: &str) -> bool {
    let lo = cell.trim().to_ascii_lowercase();
    lo.contains("m²") || lo.contains("m2") || lo.contains("sq.m") || cell.contains('㎡')
}

/// Parse the first area in a schedule cell using the same grouping and decimal
/// rules as area labels, regardless of the unit suffix (`1,200 m²`, `1.200,50`).
pub fn parse_area_m2_cell(raw: &str) -> Option<f64> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    // Extract first standalone numeric token containing digits, '.' or ','
    // (never treat the exponent '2' in unit symbols like `m2` / `M2` as an area value).
    let bytes = s.as_bytes();
    let mut start = None;
    let mut end = 0usize;
    for (i, &b) in bytes.iter().enumerate() {
        if b.is_ascii_digit() {
            if start.is_none() {
                if i > 0 && bytes[i - 1].is_ascii_alphabetic() {
                    continue;
                }
                start = Some(i);
            }
            end = i + 1;
        } else if start.is_some() && (b == b'.' || b == b',') {
            // Only keep separator if followed by an ASCII digit
            if i + 1 < bytes.len() && bytes[i + 1].is_ascii_digit() {
                end = i + 1;
            } else {
                break;
            }
        } else if start.is_some() {
            break;
        }
    }
    let st = start?;
    let tok = &s[st..end];
    let Some(val) = cad_kernel::format_units::parse_grouped_decimal(tok) else {
        // A numeric span the shared grouping rules reject (`1,23,456`, `12,34.50`) leaves the
        // cell unparsed; count it so audits can see schedule rows dropped for ambiguous grouping.
        crate::rule_telemetry::record_hit("room_reconcile.area_cell_grouping_rejected");
        return None;
    };
    if val.is_finite() && val > 0.05 && val < 1.0e7 {
        Some(val)
    } else {
        None
    }
}

/// Extract a declared seat/person count from an explicit numeric cell (e.g. `"12"`, `"208人"`).
fn parse_seats_cell(raw: &str) -> Option<usize> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    let digits: String = s
        .chars()
        .skip_while(|c| !c.is_ascii_digit())
        .take_while(|c| c.is_ascii_digit())
        .collect();
    if digits.is_empty() {
        return None;
    }
    let n: usize = digits.parse().ok()?;
    (n > 0 && n <= 100_000).then_some(n)
}

/// Extract an inline capacity declaration from a room description string using the
/// declarative prefix/suffix tokens from `schemas` (`RulePack.takeoff.schedule_schemas`).
pub fn extract_inline_seats_with_schemas(
    text: &str,
    schemas: &[ScheduleSchemaRule],
) -> Option<usize> {
    let t = text.trim();
    if t.is_empty() || schemas.is_empty() {
        return None;
    }
    let lo = t.to_ascii_lowercase();
    let bytes = lo.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i].is_ascii_digit() {
            let start = i;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
            }
            let num_str = &lo[start..i];
            let prev_is_dec = start > 0 && matches!(bytes[start - 1], b'.' | b',');
            let next_is_dec = i < bytes.len() && matches!(bytes[i], b'.' | b',');
            if !prev_is_dec && !next_is_dec {
                if let Ok(n) = num_str.parse::<usize>() {
                    if n > 0 && n <= 100_000 {
                        let after = t[i..].trim_start();
                        let after_lo = after.to_ascii_lowercase();
                        let before = t[..start].trim_end();
                        let before_lo = before.to_ascii_lowercase();
                        let matched = schemas.iter().any(|sc| {
                            let suf = sc.inline_capacity_suffixes.iter().any(|tok| {
                                !tok.is_empty()
                                    && (after_lo.starts_with(&tok.to_ascii_lowercase())
                                        || after.starts_with(tok.as_str()))
                            });
                            let pre = sc.inline_capacity_prefixes.iter().any(|tok| {
                                !tok.is_empty()
                                    && (before_lo.ends_with(&tok.to_ascii_lowercase())
                                        || before.ends_with(tok.as_str()))
                            });
                            suf || pre
                        });
                        if matched {
                            return Some(n);
                        }
                    }
                }
            }
        } else {
            i += 1;
        }
    }
    None
}

/// Extract an inline capacity declaration using the default (ablatable) schedule schemas.
pub fn extract_inline_seats(text: &str) -> Option<usize> {
    let schemas = effective_schedule_schemas(None);
    extract_inline_seats_with_schemas(text, &schemas)
}

fn looks_like_room_code_token(tok: &str) -> bool {
    let t = tok.trim();
    if t.is_empty() || t.len() > 10 {
        return false;
    }
    let has_digit = t.chars().any(|c| c.is_ascii_digit());
    let all_code_chars = t
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '/'));
    has_digit && all_code_chars
}

/// Split a combined room cell like `"101 会议室"` into `(code="101", name=Some("会议室"))`,
/// or preserve unnumbered labels like `"主卧"` as `(code="主卧", name=Some("主卧"))`.
fn split_room_code_and_name(
    raw_code: &str,
    raw_name: Option<&str>,
    summary_tokens: &[String],
) -> Option<(String, Option<String>)> {
    let c = raw_code.trim();
    let n = raw_name.map(str::trim).filter(|s| !s.is_empty());
    if c.is_empty() {
        return n.map(|ns| (ns.to_string(), Some(ns.to_string())));
    }
    if is_summary_row_with_schema(c, summary_tokens)
        || n.is_some_and(|ns| is_summary_row_with_schema(ns, summary_tokens))
    {
        return None;
    }
    if let Some(name_str) = n {
        return Some((c.to_string(), Some(name_str.to_string())));
    }
    // Single combined column: check for `"<code_token> <rest>"`
    if let Some((first, rest)) = c.split_once(char::is_whitespace) {
        let rest_t = rest.trim();
        if !rest_t.is_empty() && looks_like_room_code_token(first) {
            return Some((first.to_string(), Some(rest_t.to_string())));
        }
    }
    Some((c.to_string(), Some(c.to_string())))
}

/// Parse a strictly positive integer token with no decimals, signs, or units (`"12"` -> `Some(12)`).
fn parse_pure_pos_int(raw: &str) -> Option<usize> {
    let s = raw.trim();
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let n: usize = s.parse().ok()?;
    (1..=10_000).contains(&n).then_some(n)
}

/// Pure-numeric / SI-area label check for split-chamber explicit area-tag corroboration
/// (e.g. `"3.88"`, `"3,88"`, `"3.88m²"` — never matches descriptive text containing incidental digits).
fn room_has_explicit_area_label(room: &VirtualRoom, target_m2: f64, rel_tol: f64) -> bool {
    if !(target_m2.is_finite() && target_m2 > 0.05) {
        return false;
    }
    room.labels.iter().any(|lbl| {
        let t = lbl.trim();
        if t.is_empty() || t.len() > 16 {
            return false;
        }
        let only_num_or_si = t.chars().all(|c| {
            c.is_ascii_digit()
                || matches!(c, '.' | ',' | ' ' | 'm' | 'M' | 's' | 'q' | '²' | '㎡')
        });
        if !only_num_or_si {
            return false;
        }
        parse_area_m2_cell(t)
            .is_some_and(|v| (v - target_m2).abs() / target_m2.max(1e-6) <= rel_tol)
    })
}

/// Scale-invariant physical adjacency check across a single interior partition wall
/// (`bbox` separation `<= max_wall_cad` along one axis and overlap `>= min_overlap_cad` along the other).
fn rooms_adjacent_across_partition(
    a: &VirtualRoom,
    b: &VirtualRoom,
    wall_max_mm: f64,
) -> bool {
    let Some(a_m2) = a.area_m2.filter(|v| *v > 1e-6 && a.area_cad > 1e-6) else {
        return false;
    };
    let cad_per_m = (a.area_cad / a_m2).sqrt();
    if !cad_per_m.is_finite() || cad_per_m <= 0.0 {
        return false;
    }
    let max_wall_cad = (wall_max_mm / 1000.0) * cad_per_m * 1.2;
    let min_overlap_cad = 0.30 * cad_per_m;
    let dx = (a.bbox[0] - b.bbox[2]).max(b.bbox[0] - a.bbox[2]);
    let dy = (a.bbox[1] - b.bbox[3]).max(b.bbox[1] - a.bbox[3]);
    let ov_x = a.bbox[2].min(b.bbox[2]) - a.bbox[0].max(b.bbox[0]);
    let ov_y = a.bbox[3].min(b.bbox[3]) - a.bbox[1].max(b.bbox[1]);
    (dx >= -max_wall_cad * 0.25 && dx <= max_wall_cad && ov_y >= min_overlap_cad)
        || (dy >= -max_wall_cad * 0.25 && dy <= max_wall_cad && ov_x >= min_overlap_cad)
}

/// Pure-structural (zero-lexicon) room schedule detector used ONLY as fallback when
/// `schemas` is empty (e.g. `MAIYULAO_DISABLE_DOMAIN_LEXICONS=1` without a RulePack):
/// requires an explicit SI physical area unit symbol (`m²`, `m2`, `㎡`, `sq.m`) in a header
/// or >= 2 data rows, paired with a column of short alphanumeric room-code tokens.
fn parse_room_schedule_structural(
    grid: &[Vec<String>],
    bbox: [f64; 4],
) -> Vec<ScheduledRoomRow> {
    if grid.len() < 2 {
        return Vec::new();
    }
    let max_cols = grid.iter().map(Vec::len).max().unwrap_or(0);
    if max_cols < 2 {
        return Vec::new();
    }
    // Find header row & SI area column
    let mut header_row: Option<usize> = None;
    let mut area_col: Option<usize> = None;
    for (r_idx, row) in grid.iter().enumerate().take(3) {
        for (c_idx, cell) in row.iter().enumerate() {
            if has_si_area_unit_symbol(cell) && parse_area_m2_cell(cell).is_none() {
                header_row = Some(r_idx);
                area_col = Some(c_idx);
                break;
            }
        }
        if area_col.is_some() {
            break;
        }
    }
    let hdr_row = header_row.unwrap_or(0);
    if area_col.is_none() {
        // Fallback: look for a column with >= 2 data rows containing explicit SI area unit + number
        for c_idx in 0..max_cols {
            let si_area_hits = grid
                .iter()
                .skip(hdr_row + 1)
                .filter(|row| {
                    row.get(c_idx).is_some_and(|s| {
                        has_si_area_unit_symbol(s) && parse_area_m2_cell(s).is_some()
                    })
                })
                .count();
            if si_area_hits >= 2 {
                area_col = Some(c_idx);
                break;
            }
        }
    }
    let Some(ac) = area_col else {
        return Vec::new();
    };
    let min_code_hits = if header_row.is_some() { 1 } else { 2 };
    // Find leftmost column (`!= ac`) whose data rows begin with short alphanumeric room codes
    let mut code_col: Option<usize> = None;
    for c_idx in 0..max_cols {
        if c_idx == ac {
            continue;
        }
        let code_hits = grid
            .iter()
            .skip(hdr_row + 1)
            .filter(|row| {
                row.get(c_idx).is_some_and(|s| {
                    let first = s.split_whitespace().next().unwrap_or("");
                    looks_like_room_code_token(first)
                })
            })
            .count();
        if code_hits >= min_code_hits {
            code_col = Some(c_idx);
            break;
        }
    }
    let Some(cc) = code_col else {
        return Vec::new();
    };
    // Optional name column: non-numeric descriptive column between/besides code & area
    let mut name_col: Option<usize> = None;
    for c_idx in 0..max_cols {
        if c_idx == cc || c_idx == ac {
            continue;
        }
        let desc_hits = grid
            .iter()
            .skip(hdr_row + 1)
            .take(10)
            .filter(|row| {
                row.get(c_idx).is_some_and(|s| {
                    let t = s.trim();
                    !t.is_empty() && parse_area_m2_cell(t).is_none() && parse_seats_cell(t).is_none()
                })
            })
            .count();
        if desc_hits >= min_code_hits {
            name_col = Some(c_idx);
            break;
        }
    }
    // Optional pure-integer count/capacity column (ZERO lexicons): sits right of `code_col`,
    // carries a non-numeric header, and has pure positive integers across valid room rows
    // (excluding 1..N serial-number columns and constant-1 floor-level columns).
    let valid_row_indices: Vec<usize> = grid
        .iter()
        .enumerate()
        .skip(hdr_row + 1)
        .filter_map(|(ri, row)| {
            let raw_code = row.get(cc).map(String::as_str).unwrap_or("");
            let first_tok = raw_code.split_whitespace().next().unwrap_or("");
            let has_code = looks_like_room_code_token(first_tok);
            let has_area = row.get(ac).and_then(|s| parse_area_m2_cell(s)).is_some();
            (has_code && has_area).then_some(ri)
        })
        .collect();

    let mut seats_col: Option<usize> = None;
    for c_idx in (cc + 1)..max_cols {
        if c_idx == ac || Some(c_idx) == name_col {
            continue;
        }
        let hdr_cell = grid
            .get(hdr_row)
            .and_then(|r| r.get(c_idx))
            .map(String::as_str)
            .unwrap_or("")
            .trim();
        if hdr_cell.is_empty()
            || has_si_area_unit_symbol(hdr_cell)
            || parse_area_m2_cell(hdr_cell).is_some()
            || parse_pure_pos_int(hdr_cell).is_some()
        {
            continue;
        }
        let mut vals: Vec<usize> = Vec::new();
        let mut all_valid = true;
        for &ri in &valid_row_indices {
            let raw = grid[ri].get(c_idx).map(String::as_str).unwrap_or("").trim();
            if raw.is_empty() {
                continue;
            }
            if let Some(n) = parse_pure_pos_int(raw) {
                vals.push(n);
            } else {
                all_valid = false;
                break;
            }
        }
        if !all_valid || vals.is_empty() {
            continue;
        }
        let is_serial = vals.len() >= 2 && vals.iter().enumerate().all(|(i, &v)| v == i + 1);
        let is_const_one = vals.iter().all(|&v| v == 1);
        let single_row_ok = vals.len() > 1 || (c_idx > ac && vals[0] >= 2);
        if !is_serial && !is_const_one && single_row_ok {
            seats_col = Some(c_idx);
            break;
        }
    }

    let mut out = Vec::new();
    for row in grid.iter().skip(hdr_row + 1) {
        let raw_code = row.get(cc).map(String::as_str).unwrap_or("");
        let first_tok = raw_code.split_whitespace().next().unwrap_or("");
        if !looks_like_room_code_token(first_tok) {
            continue;
        }
        let raw_name = name_col.and_then(|nc| row.get(nc).map(String::as_str));
        let Some((code, name)) = split_room_code_and_name(raw_code, raw_name, &[]) else {
            continue;
        };
        let Some(area) = row.get(ac).and_then(|s| parse_area_m2_cell(s)) else {
            continue;
        };
        let declared_seats = seats_col
            .and_then(|sc| row.get(sc))
            .and_then(|s| parse_pure_pos_int(s));
        out.push(ScheduledRoomRow {
            code,
            name,
            scheduled_area_m2: Some(area),
            declared_seats,
            table_bbox: bbox,
        });
    }
    out
}

/// Parse room-area / seat-capacity rows from a single table grid using explicit
/// `RulePack.takeoff.schedule_schemas` (with zero-lexicon SI structural fallback when empty).
pub fn parse_room_schedule_with_schemas(
    grid: &[Vec<String>],
    bbox: [f64; 4],
    schemas: &[ScheduleSchemaRule],
) -> Vec<ScheduledRoomRow> {
    if grid.len() < 2 {
        return Vec::new();
    }
    if schemas.is_empty() {
        return parse_room_schedule_structural(grid, bbox);
    }

    // Locate first matching schema + header row in the first 3 rows
    let mut header_info: Option<(
        usize,
        usize,
        usize,
        Option<usize>,
        Option<usize>,
        Option<usize>,
    )> = None;
    'schema_search: for (s_idx, schema) in schemas.iter().enumerate() {
        for (r_idx, row) in grid.iter().enumerate().take(3) {
            if row.len() < 2 {
                continue;
            }
            let mut code_col: Option<usize> = None;
            let mut name_col: Option<usize> = None;
            let mut area_col: Option<usize> = None;
            let mut seats_col: Option<usize> = None;
            for (c_idx, cell) in row.iter().enumerate() {
                if area_col.is_none()
                    && cell_matches_any_header(cell, &schema.area_headers, false)
                {
                    area_col = Some(c_idx);
                } else if seats_col.is_none()
                    && cell_matches_any_header(cell, &schema.capacity_headers, false)
                {
                    seats_col = Some(c_idx);
                } else if code_col.is_none()
                    && cell_matches_any_header(cell, &schema.code_headers, true)
                {
                    code_col = Some(c_idx);
                } else if name_col.is_none()
                    && cell_matches_any_header(cell, &schema.name_headers, false)
                {
                    name_col = Some(c_idx);
                }
            }
            if let Some(cc) = code_col {
                if area_col.is_some() || seats_col.is_some() {
                    // Handle merged-header schedules like `Room | (blank) | Area, m²`
                    if name_col.is_none() {
                        for (c_idx, cell) in row.iter().enumerate() {
                            if Some(c_idx) != Some(cc)
                                && Some(c_idx) != area_col
                                && Some(c_idx) != seats_col
                                && cell.trim().is_empty()
                            {
                                let non_empty_data = grid
                                    .iter()
                                    .skip(r_idx + 1)
                                    .take(8)
                                    .filter(|dr| {
                                        dr.get(c_idx)
                                            .map(|s| !s.trim().is_empty())
                                            .unwrap_or(false)
                                    })
                                    .count();
                                if non_empty_data > 0 {
                                    name_col = Some(c_idx);
                                    break;
                                }
                            }
                        }
                    }
                    crate::rule_telemetry::record_hit("room_reconcile.schedule_schema_matched");
                    header_info = Some((s_idx, r_idx, cc, name_col, area_col, seats_col));
                    break 'schema_search;
                }
            }
        }
    }

    let Some((s_idx, hdr_row, code_col, name_col, area_col, seats_col)) = header_info else {
        return Vec::new();
    };
    let schema = &schemas[s_idx];

    let mut out = Vec::new();
    for row in grid.iter().skip(hdr_row + 1) {
        let raw_code = row.get(code_col).map(String::as_str).unwrap_or("");
        let raw_name = name_col.and_then(|nc| row.get(nc).map(String::as_str));
        let Some((code, name)) =
            split_room_code_and_name(raw_code, raw_name, &schema.summary_row_tokens)
        else {
            continue;
        };
        let scheduled_area_m2 = area_col
            .and_then(|ac| row.get(ac))
            .and_then(|s| parse_area_m2_cell(s));
        let mut declared_seats = seats_col
            .and_then(|sc| row.get(sc))
            .and_then(|s| parse_seats_cell(s));
        if declared_seats.is_none() {
            declared_seats = name
                .as_deref()
                .and_then(|nm| extract_inline_seats_with_schemas(nm, schemas))
                .or_else(|| extract_inline_seats_with_schemas(&code, schemas));
        }
        if scheduled_area_m2.is_none() && declared_seats.is_none() {
            continue;
        }
        out.push(ScheduledRoomRow {
            code,
            name,
            scheduled_area_m2,
            declared_seats,
            table_bbox: bbox,
        });
    }
    out
}

/// Parse room-area / seat-capacity rows from a single table grid using default (ablatable) schemas.
pub fn parse_room_schedule_grid(
    grid: &[Vec<String>],
    bbox: [f64; 4],
) -> Vec<ScheduledRoomRow> {
    let schemas = effective_schedule_schemas(None);
    parse_room_schedule_with_schemas(grid, bbox, &schemas)
}

fn has_parenthesized_si_unit(cell: &str) -> bool {
    let lo = cell.trim().to_ascii_lowercase();
    const SI_UNITS: &[&str] = &[
        "mm", "cm", "m", "m2", "m²", "㎡", "m3", "m³", "kg", "kn", "kw", "pa", "kpa", "mpa",
        "°c", "℃", "%", "db", "l/s", "m3/h", "m³/h", "w/m", "w/m2", "w/m²",
    ];
    for (open, close) in [('(', ')'), ('（', '）')] {
        let mut rest = lo.as_str();
        while let Some(s) = rest.find(open) {
            let after = &rest[s + open.len_utf8()..];
            let Some(e) = after.find(close) else {
                break;
            };
            let inner = after[..e].trim();
            if SI_UNITS.contains(&inner) {
                return true;
            }
            rest = &after[e + close.len_utf8()..];
        }
    }
    false
}

fn is_numeric_table_cell(raw: &str) -> bool {
    let s = raw.trim().trim_end_matches('%').replace(',', "");
    !s.is_empty() && s.parse::<f64>().is_ok_and(f64::is_finite)
}

fn is_parameter_grid_table(gt: &GridTableItem) -> bool {
    // Require actual parenthesized SI-unit column headers + numeric data rows even for
    // `three_line_open`, because real floor-plan sheets and dining-hall layouts can be
    // heuristically grouped as `three_line_open` tables.
    if gt.row_count < 2 || gt.col_count < 2 {
        return false;
    }
    for (r_idx, row) in gt.grid.iter().enumerate().take(2) {
        for (c_idx, cell) in row.iter().enumerate() {
            if !has_parenthesized_si_unit(cell) {
                continue;
            }
            let has_numeric_data = gt
                .grid
                .iter()
                .skip(r_idx + 1)
                .filter_map(|dr| dr.get(c_idx))
                .any(|v| is_numeric_table_cell(v));
            if has_numeric_data {
                return true;
            }
        }
    }
    false
}

/// Collect bounding boxes of verified schedule/native tables (`native_tables` + schedule-verified
/// or parameter-unit-header `grid_tables`) so room topology extraction excludes table frames
/// purely geometrically without excluding real floor-plan rooms.
pub fn collect_excluded_table_bboxes(
    native_tables: &[NativeTableItem],
    grid_tables: &[GridTableItem],
    pack: Option<&RulePack>,
) -> Vec<[f64; 4]> {
    let schemas = effective_schedule_schemas(pack);
    let mut bboxes = Vec::new();
    for nt in native_tables {
        if nt.bbox[2] > nt.bbox[0] && nt.bbox[3] > nt.bbox[1] {
            bboxes.push(nt.bbox);
        }
    }
    for gt in grid_tables {
        if gt.bbox[2] <= gt.bbox[0] || gt.bbox[3] <= gt.bbox[1] {
            continue;
        }
        let is_sched = !parse_room_schedule_with_schemas(&gt.grid, gt.bbox, &schemas).is_empty()
            || !parse_room_schedule_structural(&gt.grid, gt.bbox).is_empty()
            || is_parameter_grid_table(gt);
        if is_sched {
            bboxes.push(gt.bbox);
        }
    }
    bboxes
}

// ---------------------------------------------------------------------------
// Matching helpers
// ---------------------------------------------------------------------------

fn text_contains_exact_code_token(haystack: &str, code: &str) -> bool {
    let h = haystack.trim();
    let c = code.trim();
    if h.is_empty() || c.is_empty() {
        return false;
    }
    if looks_like_room_code_token(c) {
        let hu = h.to_ascii_uppercase();
        let cu = c.to_ascii_uppercase();
        let hb = hu.as_bytes();
        let cb = cu.as_bytes();
        let mut pos = 0usize;
        while let Some(rel) = hu[pos..].find(&cu) {
            let start = pos + rel;
            let end = start + cb.len();
            let left_ok = start == 0
                || (!hb[start - 1].is_ascii_alphanumeric()
                    && !matches!(hb[start - 1], b'.' | b',' | b'-' | b'_'));
            let right_ok = end == hb.len()
                || (!hb[end].is_ascii_alphanumeric()
                    && !matches!(hb[end], b'.' | b',' | b'-' | b'_' | b'%'));
            if left_ok && right_ok {
                return true;
            }
            pos = start + 1;
        }
        false
    } else {
        h.to_ascii_lowercase().contains(&c.to_ascii_lowercase())
    }
}

fn room_matches_scheduled(room: &VirtualRoom, sched: &ScheduledRoomRow) -> bool {
    if let Some(ref rn) = room.name {
        if text_contains_exact_code_token(rn, &sched.code) {
            return true;
        }
    }
    for lbl in &room.labels {
        if text_contains_exact_code_token(lbl, &sched.code) {
            return true;
        }
    }
    // For unnumbered descriptive rooms (no numeric code), also check `sched.name`
    if !looks_like_room_code_token(&sched.code) {
        if let Some(ref sn) = sched.name {
            if let Some(ref rn) = room.name {
                if rn.to_ascii_lowercase().contains(&sn.to_ascii_lowercase()) {
                    return true;
                }
            }
            if room
                .labels
                .iter()
                .any(|l| l.to_ascii_lowercase().contains(&sn.to_ascii_lowercase()))
            {
                return true;
            }
        }
    }
    false
}

fn matches_any_counting_rule(bi: &PlanBlockPoint<'_>, rules: &[CountingRule]) -> bool {
    rules
        .iter()
        .any(|r| r.matches(bi.block_name, bi.canonical_block, bi.layer))
}

fn point_in_bbox_padded(x: f64, y: f64, bb: [f64; 4], frac: f64) -> bool {
    let pad = (bb[2] - bb[0]).abs().max((bb[3] - bb[1]).abs()) * frac;
    x >= bb[0] - pad && x <= bb[2] + pad && y >= bb[1] - pad && y <= bb[3] + pad
}

fn point_in_virtual_room(x: f64, y: f64, room: &VirtualRoom) -> bool {
    if x < room.bbox[0] || x > room.bbox[2] || y < room.bbox[1] || y > room.bbox[3] {
        return false;
    }
    room.contains([x, y])
}

/// An unnumbered descriptive row (e.g. `"卧室"`), whose name [`split_room_code_and_name`]
/// also stored as its code. Several such rows in one table are distinct rooms.
fn is_unnumbered_schedule_row(row: &ScheduledRoomRow) -> bool {
    row.name.as_deref() == Some(row.code.as_str()) && !looks_like_room_code_token(&row.code)
}

/// Drop scheduled rows that repeat a code already listed by an *earlier* extracted table
/// (the same schedule read both as a native table and as a line-grid fallback), plus repeated
/// numbered codes within one table. Same-name unnumbered rows of one table (two `"卧室"` rows
/// of 12 m² and 16 m²) are separate rooms and are all kept, so the schedule total is
/// conserved and does not depend on row order (#1769).
fn dedup_scheduled_rows(
    rows: Vec<ScheduledRoomRow>,
    src: Vec<usize>,
) -> (Vec<ScheduledRoomRow>, Vec<usize>) {
    let mut code_owner: HashMap<String, usize> = HashMap::new();
    let mut seen_in_table: HashSet<(usize, String)> = HashSet::new();
    rows.into_iter()
        .zip(src)
        .filter(|(row, table)| {
            let key = row.code.to_ascii_uppercase();
            let owner = *code_owner.entry(key.clone()).or_insert(*table);
            let first_in_table = seen_in_table.insert((*table, key));
            owner == *table && (first_in_table || is_unnumbered_schedule_row(row))
        })
        .unzip()
}

/// Same-name unnumbered rows of one table (#1769): when `k` such rows all match exactly the
/// same `k` plan rooms and no other row competes for those rooms, pair rows and rooms by
/// ascending area (the assignment minimising total |scheduled - measured|, independent of
/// row order) so each room is checked one-to-one instead of through one merged zone.
/// Anything less clear-cut keeps its edges and is reconciled as a merged component.
fn pair_same_name_unnumbered_rows(
    sched_rows: &[ScheduledRoomRow],
    sched_src: &[usize],
    plan_rooms: &[&VirtualRoom],
    s_to_r: &mut [Vec<usize>],
    r_to_s: &mut [Vec<usize>],
) {
    let mut groups: BTreeMap<(usize, String), Vec<usize>> = BTreeMap::new();
    for (si, row) in sched_rows.iter().enumerate() {
        if is_unnumbered_schedule_row(row) {
            let key = (sched_src[si], row.code.to_ascii_uppercase());
            groups.entry(key).or_default().push(si);
        }
    }
    let sorted = |v: &[usize]| {
        let mut v = v.to_vec();
        v.sort_unstable();
        v
    };
    for group in groups.into_values().filter(|g| g.len() >= 2) {
        let rooms = sorted(&s_to_r[group[0]]);
        let clear_cut = rooms.len() == group.len()
            && group.iter().all(|&si| sorted(&s_to_r[si]) == rooms)
            && rooms.iter().all(|&ri| sorted(&r_to_s[ri]) == group)
            && group.iter().all(|&si| sched_rows[si].scheduled_area_m2.is_some())
            && rooms.iter().all(|&ri| plan_rooms[ri].area_m2.is_some());
        if !clear_cut {
            continue;
        }
        let mut rows_by_area = group.clone();
        rows_by_area.sort_by(|&a, &b| {
            let (aa, ab) = (sched_rows[a].scheduled_area_m2, sched_rows[b].scheduled_area_m2);
            aa.unwrap_or(0.0).total_cmp(&ab.unwrap_or(0.0)).then(a.cmp(&b))
        });
        let mut rooms_by_area = rooms.clone();
        rooms_by_area.sort_by(|&a, &b| {
            let (aa, ab) = (plan_rooms[a].area_m2, plan_rooms[b].area_m2);
            aa.unwrap_or(0.0)
                .total_cmp(&ab.unwrap_or(0.0))
                .then(plan_rooms[a].id.cmp(&plan_rooms[b].id))
        });
        for &si in &group {
            s_to_r[si].clear();
        }
        for &ri in &rooms {
            r_to_s[ri].clear();
        }
        for (&si, &ri) in rows_by_area.iter().zip(&rooms_by_area) {
            s_to_r[si].push(ri);
            r_to_s[ri].push(si);
        }
    }
}

// ---------------------------------------------------------------------------
// Public reconciliation engine (pure graph theory + RulePack-driven rules)
// ---------------------------------------------------------------------------

/// Reconcile extracted [`VirtualRoom`]s and floor-plan block placements against
/// room-area and capacity schedule tables (`native_tables` + `grid_tables`) using
/// declarative rules from `pack` (`takeoff.{room_closure, schedule_schemas, counting_rules}`).
pub fn reconcile_rooms_with_pack(
    rooms: &[VirtualRoom],
    native_tables: &[NativeTableItem],
    grid_tables: &[GridTableItem],
    block_instances: &[PlanBlockPoint<'_>],
    pack: Option<&RulePack>,
) -> RoomScheduleReconciliation {
    let schemas = effective_schedule_schemas(pack);
    let closure_rules = effective_room_closure_rules(pack);
    let tight_tol_pct = closure_rules.area_tight_tol_pct;
    let pass_tol_pct = closure_rules.area_pass_tol_pct;
    let seat_rules = effective_counting_rules(pack, "seat");

    let mut schedule_tables_found = 0usize;
    let mut schedule_bboxes: Vec<[f64; 4]> = Vec::new();
    let mut sched_rows: Vec<ScheduledRoomRow> = Vec::new();
    // Source schedule table (index into `schedule_bboxes`) of each entry in `sched_rows`.
    let mut sched_src: Vec<usize> = Vec::new();

    for (grid, bbox) in native_tables
        .iter()
        .map(|nt| (&nt.grid, nt.bbox))
        .chain(grid_tables.iter().map(|gt| (&gt.grid, gt.bbox)))
    {
        let rows = parse_room_schedule_with_schemas(grid, bbox, &schemas);
        if !rows.is_empty() {
            sched_src.resize(sched_src.len() + rows.len(), schedule_tables_found);
            schedule_tables_found += 1;
            schedule_bboxes.push(bbox);
            sched_rows.extend(rows);
        }
    }

    if sched_rows.is_empty() {
        return RoomScheduleReconciliation {
            schedule_tables_found: 0,
            scheduled_rooms_total: 0,
            rooms_matched: 0,
            rooms_within_2_pct: 0,
            rooms_within_5_pct: 0,
            rooms_mismatched: 0,
            rooms_unmatched: 0,
            standalone_one_to_one_matched: 0,
            standalone_within_2_pct: 0,
            standalone_within_5_pct: 0,
            total_scheduled_area_m2: None,
            total_matched_measured_area_m2: None,
            area_checks: Vec::new(),
            capacity_checks: Vec::new(),
        };
    }

    let (sched_rows, sched_src) = dedup_scheduled_rows(sched_rows, sched_src);

    // Exclude any virtual room whose centroid falls inside a detected schedule table bbox
    let plan_rooms: Vec<&VirtualRoom> = rooms
        .iter()
        .filter(|r| {
            !schedule_bboxes
                .iter()
                .any(|&tb| point_in_bbox_padded(r.centroid[0], r.centroid[1], tb, 0.02))
        })
        .collect();

    let ns = sched_rows.len();
    let nr = plan_rooms.len();

    // Build initial bipartite graph between scheduled rows (0..ns) and plan rooms (0..nr)
    let mut s_to_r: Vec<Vec<usize>> = vec![Vec::new(); ns];
    let mut r_to_s: Vec<Vec<usize>> = vec![Vec::new(); nr];
    for (si, srow) in sched_rows.iter().enumerate() {
        for (ri, room) in plan_rooms.iter().enumerate() {
            if room_matches_scheduled(room, srow) {
                s_to_r[si].push(ri);
                r_to_s[ri].push(si);
            }
        }
    }

    // Ownership priority rule: if a scheduled code `si` has at least one dedicated VirtualRoom
    // (where `si` is the ONLY scheduled room matched), prune stray edges to shared multi-code rooms.
    let mut clean_s_to_r: Vec<Vec<usize>> = vec![Vec::new(); ns];
    let mut clean_r_to_s: Vec<Vec<usize>> = vec![Vec::new(); nr];
    for si in 0..ns {
        let has_dedicated = s_to_r[si].iter().any(|&ri| r_to_s[ri].len() == 1);
        for &ri in &s_to_r[si] {
            if has_dedicated && r_to_s[ri].len() > 1 {
                continue;
            }
            clean_s_to_r[si].push(ri);
            clean_r_to_s[ri].push(si);
        }
    }
    pair_same_name_unnumbered_rows(
        &sched_rows,
        &sched_src,
        &plan_rooms,
        &mut clean_s_to_r,
        &mut clean_r_to_s,
    );

    // Pure-structural split-chamber association (ZERO lexicons):
    // When an architect places a room's code (e.g. "126") in one sub-chamber of a divided suite/bath
    // and prints the combined scheduled area (e.g. "3.88") in the adjacent unmatched vestibule,
    // bind the adjacent unmatched chamber iff:
    //  1) `ru` has zero scheduled room codes of its own,
    //  2) `ru` carries a pure numeric area tag matching `si.scheduled_area_m2` within 1%,
    //  3) none of `si`'s currently matched rooms already carries that area tag,
    //  4) `ru` is physically adjacent to one of `si`'s rooms across a single partition wall, AND
    //  5) adding `ru`'s area strictly improves the match against `si.scheduled_area_m2` uniquely.
    for ru in 0..nr {
        if !clean_r_to_s[ru].is_empty() {
            continue;
        }
        let Some(ru_area) = plan_rooms[ru].area_m2.filter(|v| *v > 0.05) else {
            continue;
        };
        let mut candidate_si: Option<usize> = None;
        let mut ambiguous = false;
        for si in 0..ns {
            let Some(a_sched) = sched_rows[si].scheduled_area_m2 else {
                continue;
            };
            if clean_s_to_r[si].is_empty() {
                continue;
            }
            if !room_has_explicit_area_label(plan_rooms[ru], a_sched, 0.01) {
                continue;
            }
            let already_has_tag = clean_s_to_r[si]
                .iter()
                .any(|&ri| room_has_explicit_area_label(plan_rooms[ri], a_sched, 0.01));
            if already_has_tag {
                continue;
            }
            let adjacent = clean_s_to_r[si].iter().any(|&ri| {
                rooms_adjacent_across_partition(
                    plan_rooms[ri],
                    plan_rooms[ru],
                    closure_rules.wall_max_mm,
                )
            });
            if !adjacent {
                continue;
            }
            let cur_area: f64 = clean_s_to_r[si]
                .iter()
                .filter_map(|&ri| plan_rooms[ri].area_m2)
                .sum();
            if cur_area <= 0.0 || (cur_area + ru_area - a_sched).abs() >= (cur_area - a_sched).abs()
            {
                continue;
            }
            if candidate_si.is_some() {
                ambiguous = true;
                break;
            }
            candidate_si = Some(si);
        }
        if !ambiguous {
            if let Some(si) = candidate_si {
                clean_s_to_r[si].push(ru);
                clean_r_to_s[ru].push(si);
            }
        }
    }

    // Decompose into connected components for area reconciliation
    let mut s_visited = vec![false; ns];
    let mut r_visited = vec![false; nr];
    let mut area_checks: Vec<RoomAreaCheckItem> = Vec::new();
    let mut rooms_matched = 0usize;
    let mut rooms_within_2_pct = 0usize;
    let mut rooms_within_5_pct = 0usize;
    let mut rooms_mismatched = 0usize;
    let mut rooms_unmatched = 0usize;
    let mut standalone_one_to_one_matched = 0usize;
    let mut standalone_within_2_pct = 0usize;
    let mut standalone_within_5_pct = 0usize;
    let mut total_scheduled_area = 0.0_f64;
    let mut has_any_scheduled_area = false;
    let mut total_matched_measured = 0.0_f64;
    let mut has_any_measured = false;
    // Map each scheduled row index to the plan room indices in its component (for seat attribution)
    let mut sched_component_rooms: HashMap<usize, Vec<usize>> = HashMap::new();

    for start_s in 0..ns {
        if s_visited[start_s] {
            continue;
        }
        let mut s_comp: Vec<usize> = Vec::new();
        let mut r_comp: Vec<usize> = Vec::new();
        let mut q: VecDeque<(bool, usize)> = VecDeque::new();
        s_visited[start_s] = true;
        q.push_back((true, start_s));
        while let Some((is_s, idx)) = q.pop_front() {
            if is_s {
                s_comp.push(idx);
                for &ri in &clean_s_to_r[idx] {
                    if !r_visited[ri] {
                        r_visited[ri] = true;
                        q.push_back((false, ri));
                    }
                }
            } else {
                r_comp.push(idx);
                for &si in &clean_r_to_s[idx] {
                    if !s_visited[si] {
                        s_visited[si] = true;
                        q.push_back((true, si));
                    }
                }
            }
        }
        s_comp.sort_unstable();
        r_comp.sort_unstable();
        for &si in &s_comp {
            sched_component_rooms.insert(si, r_comp.clone());
        }

        // Only rows with scheduled areas participate in area checks
        let area_s: Vec<usize> = s_comp
            .iter()
            .copied()
            .filter(|&si| sched_rows[si].scheduled_area_m2.is_some())
            .collect();
        if area_s.is_empty() {
            continue;
        }
        let scheduled_sum: f64 = area_s
            .iter()
            .filter_map(|&si| sched_rows[si].scheduled_area_m2)
            .sum();
        has_any_scheduled_area = true;
        total_scheduled_area += scheduled_sum;

        let room_codes: Vec<String> = area_s.iter().map(|&si| sched_rows[si].code.clone()).collect();
        let room_names: Vec<String> = area_s
            .iter()
            .map(|&si| {
                sched_rows[si]
                    .name
                    .clone()
                    .unwrap_or_else(|| sched_rows[si].code.clone())
            })
            .collect();
        let virtual_room_ids: Vec<usize> = r_comp.iter().map(|&ri| plan_rooms[ri].id).collect();

        if r_comp.is_empty() {
            rooms_unmatched += area_s.len();
            area_checks.push(RoomAreaCheckItem {
                match_kind: "unmatched_schedule",
                room_codes,
                room_names,
                virtual_room_ids,
                measured_area_m2: None,
                scheduled_area_m2: r3(scheduled_sum),
                diff_m2: None,
                rel_err_pct: None,
                status: "unmatched",
            });
            continue;
        }

        let match_kind = match (area_s.len(), r_comp.len()) {
            (1, 1) => "one_to_one",
            (_, 1) => "many_to_one_open_zone",
            (1, _) => "one_to_many_split",
            _ => "many_to_many_zone",
        };
        let all_calibrated = r_comp.iter().all(|&ri| plan_rooms[ri].area_m2.is_some());
        let measured_sum = all_calibrated.then(|| {
            r_comp
                .iter()
                .filter_map(|&ri| plan_rooms[ri].area_m2)
                .sum::<f64>()
        });

        rooms_matched += area_s.len();
        if match_kind == "one_to_one" {
            standalone_one_to_one_matched += 1;
        }

        if let Some(meas) = measured_sum {
            has_any_measured = true;
            total_matched_measured += meas;
            let diff = meas - scheduled_sum;
            let err_pct = (diff.abs() / scheduled_sum.max(1e-9)) * 100.0;
            let status = if err_pct <= pass_tol_pct {
                "ok"
            } else {
                "mismatch"
            };
            if err_pct <= tight_tol_pct {
                rooms_within_2_pct += area_s.len();
                if match_kind == "one_to_one" {
                    standalone_within_2_pct += 1;
                }
            }
            if err_pct <= pass_tol_pct {
                rooms_within_5_pct += area_s.len();
                if match_kind == "one_to_one" {
                    standalone_within_5_pct += 1;
                }
            } else {
                rooms_mismatched += area_s.len();
            }
            area_checks.push(RoomAreaCheckItem {
                match_kind,
                room_codes,
                room_names,
                virtual_room_ids,
                measured_area_m2: Some(r3(meas)),
                scheduled_area_m2: r3(scheduled_sum),
                diff_m2: Some(r3(diff)),
                rel_err_pct: Some(r2(err_pct)),
                status,
            });
        } else {
            area_checks.push(RoomAreaCheckItem {
                match_kind,
                room_codes,
                room_names,
                virtual_room_ids,
                measured_area_m2: None,
                scheduled_area_m2: r3(scheduled_sum),
                diff_m2: None,
                rel_err_pct: None,
                status: "uncalibrated",
            });
        }
    }

    // Seat / capacity audit against counting-rule-matched block instances outside schedule bboxes
    let non_schedule_blocks: Vec<&PlanBlockPoint<'_>> = block_instances
        .iter()
        .filter(|bi| {
            !schedule_bboxes
                .iter()
                .any(|&tb| point_in_bbox_padded(bi.x, bi.y, tb, 0.02))
        })
        .collect();
    let seat_instances: Vec<&PlanBlockPoint<'_>> = non_schedule_blocks
        .iter()
        .copied()
        .filter(|bi| matches_any_counting_rule(bi, &seat_rules))
        .collect();

    let cap_rows: Vec<usize> = (0..ns)
        .filter(|&si| sched_rows[si].declared_seats.is_some())
        .collect();
    let single_capacity_room = cap_rows.len() == 1;

    let mut capacity_checks: Vec<CapacityCheckItem> = Vec::new();
    for &si in &cap_rows {
        let srow = &sched_rows[si];
        let Some(declared) = srow.declared_seats else {
            continue;
        };
        let comp_rooms = sched_component_rooms.get(&si).map(Vec::as_slice).unwrap_or(&[]);
        let mut in_room_names: BTreeMap<String, usize> = BTreeMap::new();
        let mut in_room_count = 0usize;
        if !comp_rooms.is_empty() {
            if !seat_rules.is_empty() {
                for bi in &seat_instances {
                    if comp_rooms
                        .iter()
                        .any(|&ri| point_in_virtual_room(bi.x, bi.y, plan_rooms[ri]))
                    {
                        in_room_count += 1;
                        let nm = bi
                            .canonical_block
                            .unwrap_or(bi.block_name)
                            .to_string();
                        *in_room_names.entry(nm).or_insert(0) += 1;
                    }
                }
            } else {
                // Zero-lexicon structural fallback (used ONLY when no counting rules are active):
                // find the dominant repeated interior block group (>= 2 instances within 0.25x..4x
                // of the declared room capacity) inside the matched room polygon.
                let mut by_name: BTreeMap<String, usize> = BTreeMap::new();
                for bi in &non_schedule_blocks {
                    if comp_rooms
                        .iter()
                        .any(|&ri| point_in_virtual_room(bi.x, bi.y, plan_rooms[ri]))
                    {
                        let nm = bi
                            .canonical_block
                            .unwrap_or(bi.block_name)
                            .to_string();
                        *by_name.entry(nm).or_insert(0) += 1;
                    }
                }
                if let Some((best_nm, best_cnt)) = by_name
                    .into_iter()
                    .filter(|(_, cnt)| {
                        *cnt >= 2
                            && cnt.saturating_mul(4) >= declared
                            && *cnt <= declared.saturating_mul(4)
                    })
                    .min_by(|(na, ca), (nb, cb)| {
                        let da = (*ca as i64 - declared as i64).abs();
                        let db = (*cb as i64 - declared as i64).abs();
                        da.cmp(&db).then_with(|| cb.cmp(ca)).then_with(|| na.cmp(nb))
                    })
                {
                    in_room_count = best_cnt;
                    in_room_names.insert(best_nm, best_cnt);
                }
            }
        }

        let (actual_blocks, block_names, count_scope) = if in_room_count > 0 {
            let names: Vec<String> = in_room_names.keys().cloned().collect();
            (in_room_count, names, "room_polygon")
        } else if single_capacity_room && !seat_instances.is_empty() {
            let mut names_set: BTreeSet<String> = BTreeSet::new();
            for bi in &seat_instances {
                names_set.insert(
                    bi.canonical_block
                        .unwrap_or(bi.block_name)
                        .to_string(),
                );
            }
            (
                seat_instances.len(),
                names_set.into_iter().collect(),
                "floor_plan",
            )
        } else {
            (0, Vec::new(), "room_polygon")
        };

        let diff = actual_blocks as i64 - declared as i64;
        let status = if diff == 0 {
            "ok"
        } else if diff < 0 {
            "plan_short"
        } else {
            "plan_extra"
        };
        let room_label = match srow.name.as_deref() {
            Some(nm) if nm != srow.code => format!("{} {}", srow.code, nm),
            _ => srow.code.clone(),
        };
        capacity_checks.push(CapacityCheckItem {
            room_code: srow.code.clone(),
            room_label,
            declared_seats: declared,
            actual_blocks,
            diff,
            block_names,
            count_scope,
            status,
        });
    }

    let scheduled_rooms_total = sched_rows
        .iter()
        .filter(|r| r.scheduled_area_m2.is_some())
        .count();

    RoomScheduleReconciliation {
        schedule_tables_found,
        scheduled_rooms_total,
        rooms_matched,
        rooms_within_2_pct,
        rooms_within_5_pct,
        rooms_mismatched,
        rooms_unmatched,
        standalone_one_to_one_matched,
        standalone_within_2_pct,
        standalone_within_5_pct,
        total_scheduled_area_m2: has_any_scheduled_area.then(|| r3(total_scheduled_area)),
        total_matched_measured_area_m2: has_any_measured.then(|| r3(total_matched_measured)),
        area_checks,
        capacity_checks,
    }
}

/// Default-RulePack convenience wrapper over [`reconcile_rooms_with_pack`].
pub fn reconcile_rooms_with_tables(
    rooms: &[VirtualRoom],
    native_tables: &[NativeTableItem],
    grid_tables: &[GridTableItem],
    block_instances: &[PlanBlockPoint<'_>],
) -> RoomScheduleReconciliation {
    reconcile_rooms_with_pack(rooms, native_tables, grid_tables, block_instances, None)
}

/// High-level helper: load schedule tables (from cached `inspect_impl`) and, only if a room
/// schedule declares seat/person capacities, expand floor-plan block instances, then run
/// [`reconcile_rooms_with_pack`].
pub fn reconcile_rooms_for_file(
    file: &str,
    layout: &str,
    auto_rotate: bool,
    rooms: &[VirtualRoom],
    pack: Option<&RulePack>,
) -> RoomScheduleReconciliation {
    let Ok(inspect) = crate::inspect_impl(file, layout, auto_rotate) else {
        return reconcile_rooms_with_pack(rooms, &[], &[], &[], pack);
    };
    let schemas = effective_schedule_schemas(pack);
    let has_capacity_schedule = inspect
        .native_tables
        .iter()
        .flat_map(|t| parse_room_schedule_with_schemas(&t.grid, t.bbox, &schemas))
        .chain(
            inspect
                .grid_tables
                .iter()
                .flat_map(|t| parse_room_schedule_with_schemas(&t.grid, t.bbox, &schemas)),
        )
        .any(|r| r.declared_seats.is_some());

    let instances: Vec<BlockInstanceRow> = if has_capacity_schedule {
        list_block_instances_with_opts(
            file,
            layout,
            &BlockInstanceQueryOpts {
                auto_rotate,
                ..BlockInstanceQueryOpts::default()
            },
        )
        .map(|res| res.instances)
        .unwrap_or_default()
    } else {
        Vec::new()
    };

    let block_pts: Vec<PlanBlockPoint<'_>> = instances.iter().map(PlanBlockPoint::from).collect();
    reconcile_rooms_with_pack(
        rooms,
        &inspect.native_tables,
        &inspect.grid_tables,
        &block_pts,
        pack,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_vroom(id: usize, name: Option<&str>, labels: &[&str], area_m2: f64, bb: [f64; 4]) -> VirtualRoom {
        VirtualRoom {
            space: None,
            id,
            name: name.map(str::to_string),
            labels: labels.iter().map(|s| s.to_string()).collect(),
            area_cad: area_m2 * 1e6,
            gross_area_cad: area_m2 * 1e6,
            area_m2: Some(area_m2),
            perimeter_cad: 10000.0,
            centroid: [0.5 * (bb[0] + bb[2]), 0.5 * (bb[1] + bb[3])],
            bbox: bb,
            vertices: vec![[bb[0], bb[1]], [bb[2], bb[1]], [bb[2], bb[3]], [bb[0], bb[3]]],
            holes: Vec::new(),
            net_polygons: Vec::new(),
            geometry: Some(cad_kernel::CanonicalGeometry::Polygons {
                polygons: vec![cad_kernel::CanonicalPolygon {
                    exterior: vec![
                        [bb[0], bb[1]],
                        [bb[2], bb[1]],
                        [bb[2], bb[3]],
                        [bb[0], bb[3]],
                    ],
                    holes: Vec::new(),
                }],
            }),
            area_evidence: None,
            virtual_bridges_used: 0,
            subtracted_islands: 0,
            axis_location: None,
            source_handles: Vec::new(),
            source_layers: Vec::new(),
        }
    }

    fn make_chair<'a>(block_name: &'a str, x: f64, y: f64) -> PlanBlockPoint<'a> {
        PlanBlockPoint {
            block_name,
            canonical_block: None,
            layer: "FURN",
            x,
            y,
        }
    }

    fn make_grid_table(grid: Vec<Vec<&str>>, bbox: [f64; 4]) -> GridTableItem {
        let g: Vec<Vec<String>> = grid
            .into_iter()
            .map(|r| r.into_iter().map(str::to_string).collect())
            .collect();
        GridTableItem {
            source: "line_grid",
            table_title: None,
            bbox,
            row_count: g.len(),
            col_count: g.first().map(|r| r.len()).unwrap_or(0),
            cell_count: g.iter().map(|r| r.len()).sum(),
            rows: g.iter().map(|r| r.join(" | ")).collect(),
            grid: g,
            cells: Vec::new(),
            handle: None,
            space: None,
            angle_deg: None,
            table_style: None,
        }
    }

    #[test]
    fn schedule_area_uses_claimed_area_grouping_with_or_without_units() {
        for (number, area) in [
            ("1,200", 1200.0),
            ("12,345", 12345.0),
            ("1.200,00", 1200.0),
            ("1,200.50", 1200.5),
            ("1.200,50", 1200.5),
            ("17,50", 17.5),
            ("0,125", 0.125),
            ("1.200", 1.2),
        ] {
            for unit in ["", " m²", "m2", "㎡"] {
                let cell = format!("{number}{unit}");
                assert_eq!(parse_area_m2_cell(&cell), Some(area), "{cell}");
            }
        }
        for cell in ["12,34.50 m²", "1,23,456 m²", "0,05 m²", "10,000,000 m²"] {
            assert_eq!(parse_area_m2_cell(cell), None, "{cell}");
        }
    }

    #[test]
    fn test_parse_european_decimal_and_inline_capacity() {
        assert!((parse_area_m2_cell("5,5m²").unwrap() - 5.5).abs() < 1e-6);
        assert!((parse_area_m2_cell("396,0m²").unwrap() - 396.0).abs() < 1e-6);
        assert!((parse_area_m2_cell("48.0").unwrap() - 48.0).abs() < 1e-6);
        assert_eq!(parse_area_m2_cell("面积(m2)"), None);
        assert_eq!(parse_area_m2_cell("Area (m2)"), None);
        assert_eq!(extract_inline_seats("Dining area for 208 persons"), Some(208));
        assert_eq!(extract_inline_seats("大会议室 40人"), Some(40));
        assert_eq!(extract_inline_seats("餐厅 12座"), Some(12));
        assert_eq!(extract_inline_seats("Office 5.5m²"), None);
    }

    #[test]
    fn test_reconcile_chinese_schedule_and_seat_deficit() {
        let rooms = vec![make_vroom(
            1,
            Some("101 会议室"),
            &["101 会议室"],
            48.0,
            [0.0, 0.0, 8000.0, 6000.0],
        )];
        let tbl = make_grid_table(
            vec![
                vec!["房间", "面积(m2)", "座位数"],
                vec!["101 会议室", "48.0", "12"],
            ],
            [10000.0, 3000.0, 15000.0, 6000.0],
        );
        let chairs: Vec<PlanBlockPoint<'_>> = (0..10)
            .map(|i| make_chair("CHAIR_STD", 1000.0 + (i as f64) * 500.0, 2000.0))
            .collect();

        let rec = reconcile_rooms_with_tables(&rooms, &[], &[tbl], &chairs);
        assert_eq!(rec.schedule_tables_found, 1);
        assert_eq!(rec.scheduled_rooms_total, 1);
        assert_eq!(rec.rooms_within_2_pct, 1);
        assert_eq!(rec.area_checks.len(), 1);
        assert_eq!(rec.area_checks[0].match_kind, "one_to_one");
        assert_eq!(rec.area_checks[0].status, "ok");

        assert_eq!(rec.capacity_checks.len(), 1);
        let cap = &rec.capacity_checks[0];
        assert_eq!(cap.declared_seats, 12);
        assert_eq!(cap.actual_blocks, 10);
        assert_eq!(cap.diff, -2);
        assert_eq!(cap.status, "plan_short");
        assert_eq!(cap.count_scope, "room_polygon");
    }

    #[test]
    fn test_reconcile_canteen_style_many_to_one_split_and_stray_label() {
        let rooms = vec![
            // Open zone 109 + 110 (with stray label "113" that must yield to dedicated 113 rooms!)
            make_vroom(1, None, &["109", "110", "113"], 474.5, [0.0, 0.0, 40000.0, 15000.0]),
            // Split room 113 across 2 dedicated chambers: 12.51 + 11.52 = 24.03 vs 24.00
            make_vroom(2, None, &["113", "24.00"], 12.51, [40500.0, 16000.0, 43500.0, 20000.0]),
            make_vroom(3, None, &["113"], 11.52, [40500.0, 21000.0, 43500.0, 23500.0]),
            // 1-to-1 office 101
            make_vroom(4, None, &["101", "5.5"], 5.51, [6000.0, 12000.0, 9000.0, 14000.0]),
        ];
        // False floor-plan grid table must be ignored
        let fake_tbl = make_grid_table(
            vec![vec!["1", "", "2"], vec!["101", "", "5.5"]],
            [0.0, 0.0, 50000.0, 20000.0],
        );
        let real_tbl = make_grid_table(
            vec![
                vec!["Room", "", "Area, m²"],
                vec!["101", "Office", "5,5m²"],
                vec!["109", "Dining area for 208 persons", "396,0m²"],
                vec!["110", "Food distribution line", "79,15m²"],
                vec!["113", "Cold kitchen", "24,0m²"],
            ],
            [67000.0, 3000.0, 78500.0, 22600.0],
        );
        let chairs: Vec<PlanBlockPoint<'_>> = (0..202)
            .map(|i| make_chair("chair Neo", 1000.0 + ((i % 20) as f64) * 1500.0, 2000.0 + ((i / 20) as f64) * 1000.0))
            .collect();

        let rec = reconcile_rooms_with_tables(&rooms, &[], &[fake_tbl, real_tbl], &chairs);
        assert_eq!(rec.schedule_tables_found, 1);
        assert_eq!(rec.scheduled_rooms_total, 4);
        assert_eq!(rec.rooms_within_2_pct, 4, "checks={:?}", rec.area_checks);
        assert_eq!(rec.standalone_one_to_one_matched, 1);

        let split_113 = rec
            .area_checks
            .iter()
            .find(|c| c.room_codes == vec!["113".to_string()])
            .expect("113 split check");
        assert_eq!(split_113.match_kind, "one_to_many_split");
        assert_eq!(split_113.virtual_room_ids, vec![2, 3]);
        assert!((split_113.measured_area_m2.unwrap() - 24.03).abs() < 0.01);

        let open_109_110 = rec
            .area_checks
            .iter()
            .find(|c| c.match_kind == "many_to_one_open_zone")
            .expect("109+110 open zone");
        assert_eq!(open_109_110.room_codes, vec!["109", "110"]);

        assert_eq!(rec.capacity_checks.len(), 1);
        assert_eq!(rec.capacity_checks[0].declared_seats, 208);
        assert_eq!(rec.capacity_checks[0].actual_blocks, 202);
        assert_eq!(rec.capacity_checks[0].diff, -6);
        assert_eq!(rec.capacity_checks[0].status, "plan_short");
    }

    #[test]
    fn test_custom_rule_pack_german_schedule_and_counting_override() {
        let toml_str = r#"
[takeoff.room_closure]
area_tight_tol_pct = 1.5
area_pass_tol_pct = 4.0

[[takeoff.schedule_schemas]]
id = "de_din_room_schedule"
code_headers = ["raum", "raum-nr"]
name_headers = ["bezeichnung"]
area_headers = ["fläche", "flaeche"]
capacity_headers = ["stühle", "stuehle"]
summary_row_tokens = ["summe", "gesamt"]

[[takeoff.counting_rules]]
category = "seat"
include_block_tokens = ["stuhl", "hocker"]
exclude_block_tokens = ["rollstuhl"]
"#;
        let pack = cad_plugin_api::RulePack::from_toml_str(toml_str).expect("valid pack");
        let rooms = vec![make_vroom(
            1,
            Some("R-01 Konferenz"),
            &["R-01", "Konferenz"],
            32.0,
            [0.0, 0.0, 8000.0, 4000.0],
        )];
        let de_tbl = make_grid_table(
            vec![
                vec!["Raum-Nr", "Bezeichnung", "Fläche", "Stühle"],
                vec!["R-01", "Konferenz", "32,0m²", "8"],
                vec!["Gesamt", "", "32,0m²", "8"],
            ],
            [12000.0, 0.0, 18000.0, 4000.0],
        );
        let blocks = vec![
            PlanBlockPoint { block_name: "STUHL_A", canonical_block: None, layer: "MOEBEL", x: 1000.0, y: 1000.0 },
            PlanBlockPoint { block_name: "STUHL_A", canonical_block: None, layer: "MOEBEL", x: 2000.0, y: 1000.0 },
            PlanBlockPoint { block_name: "STUHL_A", canonical_block: None, layer: "MOEBEL", x: 3000.0, y: 1000.0 },
            PlanBlockPoint { block_name: "STUHL_A", canonical_block: None, layer: "MOEBEL", x: 4000.0, y: 1000.0 },
            PlanBlockPoint { block_name: "STUHL_A", canonical_block: None, layer: "MOEBEL", x: 5000.0, y: 1000.0 },
            PlanBlockPoint { block_name: "STUHL_A", canonical_block: None, layer: "MOEBEL", x: 6000.0, y: 1000.0 },
            // Wheelchair symbol must be excluded by exclude_block_tokens
            PlanBlockPoint { block_name: "ROLLSTUHL_WC", canonical_block: None, layer: "MOEBEL", x: 7000.0, y: 1000.0 },
        ];
        let rec = reconcile_rooms_with_pack(&rooms, &[], &[de_tbl], &blocks, Some(&pack));
        assert_eq!(rec.schedule_tables_found, 1);
        assert_eq!(rec.scheduled_rooms_total, 1);
        assert_eq!(rec.rooms_within_2_pct, 1);
        assert_eq!(rec.capacity_checks.len(), 1);
        assert_eq!(rec.capacity_checks[0].declared_seats, 8);
        assert_eq!(rec.capacity_checks[0].actual_blocks, 6);
        assert_eq!(rec.capacity_checks[0].diff, -2);
        assert_eq!(rec.capacity_checks[0].status, "plan_short");
    }

    #[test]
    fn test_schedule_parser_one_positive_three_negative_and_structural_fallback() {
        // Structural zero-lexicon fallback (empty schema list): SI area unit + short room codes
        let si_grid = vec![
            vec!["No.".into(), "Desc".into(), "Val".into()],
            vec!["101".into(), "Room A".into(), "12,5m²".into()],
            vec!["102".into(), "Room B".into(), "24,0m²".into()],
        ];
        let si_rows = parse_room_schedule_with_schemas(&si_grid, [0.0, 0.0, 100.0, 100.0], &[]);
        assert_eq!(si_rows.len(), 2, "structural SI fallback must parse 2 rows");

        // Negative 1: Door schedule (mm dimensions, no area column)
        let door_grid = vec![
            vec!["Door No".into(), "Width (mm)".into(), "Qty".into()],
            vec!["M0921".into(), "900".into(), "4".into()],
            vec!["M1021".into(), "1000".into(), "2".into()],
        ];
        assert!(parse_room_schedule_grid(&door_grid, [0.0; 4]).is_empty());
        assert!(parse_room_schedule_with_schemas(&door_grid, [0.0; 4], &[]).is_empty());

        // Negative 2: Material weight schedule
        let mat_grid = vec![
            vec!["Item".into(), "Spec".into(), "Weight (kg)".into()],
            vec!["1".into(), "DN50 Steel Pipe".into(), "125.0".into()],
            vec!["2".into(), "DN80 Steel Pipe".into(), "210.5".into()],
        ];
        assert!(parse_room_schedule_grid(&mat_grid, [0.0; 4]).is_empty());
        assert!(parse_room_schedule_with_schemas(&mat_grid, [0.0; 4], &[]).is_empty());

        // Negative 3: Summary-only table (no real room rows)
        let sum_grid = vec![
            vec!["Room".into(), "Area, m²".into()],
            vec!["Total".into(), "450.0".into()],
            vec!["合计".into(), "450.0".into()],
        ];
        assert!(parse_room_schedule_grid(&sum_grid, [0.0; 4]).is_empty());
    }

    #[test]
    fn test_split_chamber_area_tag_and_structural_capacity_one_pos_three_neg() {
        // 1. Split-chamber explicit area-tag association (1 positive + 3 negative guards):
        //    Positive: room "126" (2.055 m²) adjacent across 80mm wall to unmatched vestibule
        //    bearing explicit area tag "3.88" (1.700 m²) -> merges into 3.755 vs 3.88 (3.22%).
        let rooms = vec![
            make_vroom(1, None, &["126"], 2.055, [47202.0, 13295.0, 48532.0, 14840.0]),
            make_vroom(2, None, &["3.88"], 1.700, [48612.0, 13295.0, 49712.0, 14840.0]),
            // Negative A: far-away unmatched room bearing "9.00" (> wall_max) must NOT bind to 101
            make_vroom(3, None, &["101"], 5.000, [0.0, 0.0, 2500.0, 2000.0]),
            make_vroom(4, None, &["9.00"], 4.000, [10000.0, 0.0, 12000.0, 2000.0]),
            // Negative B: room "102" ALREADY carries its own "6.00" tag -> must NOT steal neighbor
            make_vroom(5, None, &["102", "6.00"], 4.000, [20000.0, 0.0, 22000.0, 2000.0]),
            make_vroom(6, None, &["6.00"], 2.000, [22080.0, 0.0, 23080.0, 2000.0]),
            // Negative C: adjacent unmatched room whose area tag mismatches schedule ("7.50" != 5.00)
            make_vroom(7, None, &["103"], 3.000, [30000.0, 0.0, 31500.0, 2000.0]),
            make_vroom(8, None, &["7.50"], 2.000, [31580.0, 0.0, 32580.0, 2000.0]),
        ];
        let tbl = make_grid_table(
            vec![
                vec!["Room", "Area, m²"],
                vec!["126", "3,88m²"],
                vec!["101", "9,00m²"],
                vec!["102", "6,00m²"],
                vec!["103", "5,00m²"],
            ],
            [60000.0, 0.0, 70000.0, 5000.0],
        );
        let rec = reconcile_rooms_with_tables(&rooms, &[], &[tbl], &[]);
        let c126 = rec.area_checks.iter().find(|c| c.room_codes == vec!["126"]).expect("126");
        assert_eq!(c126.match_kind, "one_to_many_split");
        assert_eq!(c126.virtual_room_ids, vec![1, 2]);
        assert!((c126.measured_area_m2.unwrap() - 3.755).abs() < 0.01);
        assert_eq!(c126.status, "ok");

        for (code, expected_ids) in [("101", vec![3]), ("102", vec![5]), ("103", vec![7])] {
            let chk = rec.area_checks.iter().find(|c| c.room_codes == vec![code]).expect(code);
            assert_eq!(chk.virtual_room_ids, expected_ids, "negative guard failed for {code}");
        }

        // 2. Zero-lexicon structural capacity column + dominant repeated interior block audit:
        //    Positive: single room row with SI area + right-side integer count ("12") and 10 blocks.
        let pos_grid = vec![
            vec!["ID".into(), "Val (m2)".into(), "Count".into()],
            vec!["101 Hall".into(), "48.0".into(), "12".into()],
        ];
        let pos_rows = parse_room_schedule_with_schemas(&pos_grid, [10000.0, 0.0, 15000.0, 3000.0], &[]);
        assert_eq!(pos_rows.len(), 1);
        assert_eq!(pos_rows[0].declared_seats, Some(12));

        //    Negative 1: sequential 1, 2, 3 serial-number column must NOT be parsed as capacity.
        let serial_grid = vec![
            vec!["Code".into(), "Val (m2)".into(), "Seq".into()],
            vec!["101".into(), "20.0".into(), "1".into()],
            vec!["102".into(), "30.0".into(), "2".into()],
            vec!["103".into(), "40.0".into(), "3".into()],
        ];
        let serial_rows = parse_room_schedule_with_schemas(&serial_grid, [0.0; 4], &[]);
        assert!(serial_rows.iter().all(|r| r.declared_seats.is_none()));

        //    Negative 2: constant-1 floor-level column must NOT be parsed as capacity.
        let floor_grid = vec![
            vec!["Code".into(), "Val (m2)".into(), "Lvl".into()],
            vec!["101".into(), "20.0".into(), "1".into()],
            vec!["102".into(), "30.0".into(), "1".into()],
        ];
        let floor_rows = parse_room_schedule_with_schemas(&floor_grid, [0.0; 4], &[]);
        assert!(floor_rows.iter().all(|r| r.declared_seats.is_none()));

        //    Negative 3: single-row value == 1 must NOT be parsed as capacity.
        let one_grid = vec![
            vec!["Code".into(), "Val (m2)".into(), "Lvl".into()],
            vec!["101".into(), "20.0".into(), "1".into()],
        ];
        let one_rows = parse_room_schedule_with_schemas(&one_grid, [0.0; 4], &[]);
        assert!(one_rows.iter().all(|r| r.declared_seats.is_none()));
    }

    #[test]
    fn test_collect_excluded_table_bboxes_parameter_tables_and_floorplan_guard() {
        let mut three_line_no_unit = make_grid_table(
            vec![vec!["Parameter", "Value"], vec!["1", "2"]],
            [100.0, 100.0, 500.0, 400.0],
        );
        three_line_no_unit.source = "three_line_open";
        let mut three_line_with_unit = make_grid_table(
            vec![vec!["Parameter", "Height (m)"], vec!["H1", "3.2"]],
            [100.0, 500.0, 500.0, 800.0],
        );
        three_line_with_unit.source = "three_line_open";
        let param_tbl = make_grid_table(
            vec![
                vec!["Zone", "Net Volume (m³)", "Temp (℃)"],
                vec!["Z1", "120.5", "22"],
            ],
            [600.0, 100.0, 1200.0, 400.0],
        );
        let floor_plan_2x2 = make_grid_table(
            vec![vec!["主卧", "客厅"], vec!["厨房", "卫生间"]],
            [2000.0, 0.0, 10000.0, 8000.0],
        );
        let boxes = collect_excluded_table_bboxes(
            &[],
            &[three_line_no_unit, three_line_with_unit, param_tbl, floor_plan_2x2],
            None,
        );
        assert_eq!(boxes.len(), 2);
        assert!(boxes.contains(&[100.0, 500.0, 500.0, 800.0]));
        assert!(boxes.contains(&[600.0, 100.0, 1200.0, 400.0]));
        assert!(!boxes.contains(&[100.0, 100.0, 500.0, 400.0]));
        assert!(!boxes.contains(&[2000.0, 0.0, 10000.0, 8000.0]));
    }

    fn same_name_rooms() -> Vec<VirtualRoom> {
        vec![
            make_vroom(1, Some("卧室"), &["卧室"], 12.0, [0.0, 0.0, 3000.0, 4000.0]),
            make_vroom(2, Some("卧室"), &["卧室"], 16.0, [4000.0, 0.0, 8000.0, 4000.0]),
            make_vroom(3, Some("客厅"), &["客厅"], 30.0, [9000.0, 0.0, 15000.0, 5000.0]),
        ]
    }

    fn same_name_table(rows: &[(&'static str, &'static str)]) -> GridTableItem {
        let mut grid = vec![vec!["房间名称", "面积(m2)"]];
        grid.extend(rows.iter().map(|&(n, a)| vec![n, a]));
        make_grid_table(grid, [20000.0, 0.0, 26000.0, 4000.0])
    }

    #[test]
    fn test_same_name_unnumbered_rows_are_kept_and_order_independent_1769() {
        let rooms = same_name_rooms();
        let orders = [
            [("卧室", "12.0"), ("卧室", "16.0"), ("客厅", "30.0")],
            [("卧室", "16.0"), ("卧室", "12.0"), ("客厅", "30.0")],
        ];
        for order in orders {
            let rec = reconcile_rooms_with_tables(&rooms, &[], &[same_name_table(&order)], &[]);
            assert_eq!(rec.scheduled_rooms_total, 3, "order={order:?}");
            assert_eq!(rec.total_scheduled_area_m2, Some(58.0), "order={order:?}");
            assert_eq!(rec.total_matched_measured_area_m2, Some(58.0), "order={order:?}");
            assert_eq!(rec.rooms_mismatched, 0, "checks={:?}", rec.area_checks);
            assert_eq!(rec.rooms_within_2_pct, 3, "checks={:?}", rec.area_checks);
            assert_eq!(rec.standalone_one_to_one_matched, 3, "checks={:?}", rec.area_checks);
            let mut bedrooms: Vec<(f64, Vec<usize>)> = rec
                .area_checks
                .iter()
                .filter(|c| c.room_codes == vec!["卧室".to_string()])
                .map(|c| (c.scheduled_area_m2, c.virtual_room_ids.clone()))
                .collect();
            bedrooms.sort_by(|a, b| a.0.total_cmp(&b.0));
            assert_eq!(bedrooms, vec![(12.0, vec![1]), (16.0, vec![2])], "order={order:?}");
        }
    }

    #[test]
    fn test_same_schedule_extracted_twice_is_still_deduplicated_1769() {
        let rooms = same_name_rooms();
        let rows = [("卧室", "12.0"), ("卧室", "16.0"), ("客厅", "30.0")];
        // The same schedule read by two extractors (e.g. native table + line-grid fallback).
        let rec = reconcile_rooms_with_tables(
            &rooms,
            &[],
            &[same_name_table(&rows), same_name_table(&rows)],
            &[],
        );
        assert_eq!(rec.scheduled_rooms_total, 3);
        assert_eq!(rec.total_scheduled_area_m2, Some(58.0));
        assert_eq!(rec.rooms_mismatched, 0, "checks={:?}", rec.area_checks);
    }

    #[test]
    fn test_same_name_rows_without_clear_pairing_merge_into_one_zone_1769() {
        let mut rooms = same_name_rooms();
        rooms.push(make_vroom(4, Some("卧室"), &["卧室"], 10.0, [0.0, 5000.0, 3000.0, 8000.0]));
        let rows = [("卧室", "22.0"), ("卧室", "16.0"), ("客厅", "30.0")];
        let rec = reconcile_rooms_with_tables(&rooms, &[], &[same_name_table(&rows)], &[]);
        assert_eq!(rec.scheduled_rooms_total, 3);
        assert_eq!(rec.total_scheduled_area_m2, Some(68.0));
        let zone = rec
            .area_checks
            .iter()
            .find(|c| c.match_kind == "many_to_many_zone")
            .expect("merged bedroom zone");
        assert_eq!(zone.virtual_room_ids, vec![1, 2, 4]);
        assert_eq!(zone.scheduled_area_m2, 38.0);
        assert_eq!(zone.measured_area_m2, Some(38.0));
        assert_eq!(zone.status, "ok");
    }
}
