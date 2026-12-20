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
use crate::scene_ir::{
    list_block_instances_with_opts, point_in_polygon, BlockInstanceQueryOpts, BlockInstanceRow,
};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};

/// Lightweight block placement view used by [`reconcile_rooms_with_tables`].
#[derive(Debug, Clone, Copy)]
pub struct PlanBlockPoint<'a> {
    pub block_name: &'a str,
    pub canonical_block: Option<&'a str>,
    pub x: f64,
    pub y: f64,
}

impl<'a> From<&'a BlockInstanceRow> for PlanBlockPoint<'a> {
    fn from(r: &'a BlockInstanceRow) -> Self {
        Self {
            block_name: r.block_name.as_str(),
            canonical_block: r.canonical_block.as_deref(),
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
// Schedule table parsing (EN / CN / European decimal comma)
// ---------------------------------------------------------------------------

fn is_room_col_header(cell: &str) -> bool {
    let t = cell.trim();
    if t.is_empty() {
        return false;
    }
    let lo = t.to_ascii_lowercase();
    lo == "room"
        || lo == "rooms"
        || lo == "no"
        || lo == "no."
        || lo == "num"
        || lo == "room no"
        || lo == "room no."
        || lo == "room id"
        || lo == "space"
        || lo == "code"
        || lo.contains("room")
        || lo.contains("explication")
        || t.contains("房间")
        || t.contains("室号")
        || t.contains("房号")
        || t.contains("编号")
        || t.contains("空间")
        || t.contains("功能")
}

fn is_name_col_header(cell: &str) -> bool {
    let t = cell.trim();
    if t.is_empty() {
        return false;
    }
    let lo = t.to_ascii_lowercase();
    lo.contains("name")
        || lo.contains("desc")
        || lo.contains("title")
        || lo.contains("use")
        || lo.contains("function")
        || t.contains("名称")
        || t.contains("用途")
        || t.contains("说明")
}

fn is_area_col_header(cell: &str) -> bool {
    let t = cell.trim();
    if t.is_empty() {
        return false;
    }
    let lo = t.to_ascii_lowercase();
    lo.contains("area")
        || lo.contains("m²")
        || lo.contains("m2")
        || lo.contains("sqm")
        || lo.contains("sq.m")
        || t.contains('㎡')
        || t.contains("面积")
}

fn is_seats_col_header(cell: &str) -> bool {
    let t = cell.trim();
    if t.is_empty() {
        return false;
    }
    let lo = t.to_ascii_lowercase();
    lo.contains("seat")
        || lo.contains("person")
        || lo.contains("occupan")
        || lo.contains("capacity")
        || lo.contains("chair")
        || t.contains("座位")
        || t.contains("座数")
        || t.contains("人数")
        || t.contains("定员")
        || t.contains("容量")
}

fn is_summary_row_label(s: &str) -> bool {
    let t = s.trim();
    if t.is_empty() {
        return true;
    }
    let lo = t.to_ascii_lowercase();
    lo == "total"
        || lo.starts_with("total ")
        || lo.starts_with("total:")
        || lo == "subtotal"
        || lo == "sum"
        || t.contains("合计")
        || t.contains("总计")
        || t.contains("小计")
        || t.contains("汇总")
}

/// Parse an area value in m² supporting standard decimal dot (`48.0`, `12.5m2`, `9.84 m²`)
/// and European decimal comma (`5,5m²`, `396,0m²`, `17,50`).
pub fn parse_area_m2_cell(raw: &str) -> Option<f64> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    // Extract first numeric token containing digits, '.' or ','
    let bytes = s.as_bytes();
    let mut start = None;
    let mut end = 0usize;
    for (i, &b) in bytes.iter().enumerate() {
        if b.is_ascii_digit() {
            if start.is_none() {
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
    let normalized = if tok.contains(',') && !tok.contains('.') {
        // Check if trailing comma group has 1..=3 digits (European decimal comma like `5,5` or `17,50`)
        // vs thousands grouping (`1,200` when single comma + 3 digits and area could be 1.2 or 1200;
        // in room schedules `m²` suffix or 1-2 decimal digits overwhelmingly indicates decimal comma).
        let parts: Vec<&str> = tok.split(',').collect();
        if parts.len() == 2 && parts[1].len() <= 2 {
            format!("{}.{}", parts[0], parts[1])
        } else if parts.len() == 2 && parts[1].len() == 3 && (s.contains('m') || s.contains('M') || s.contains('㎡')) {
            format!("{}.{}", parts[0], parts[1])
        } else {
            tok.replace(',', "")
        }
    } else if tok.contains(',') && tok.contains('.') {
        tok.replace(',', "")
    } else {
        tok.to_string()
    };
    let val: f64 = normalized.parse().ok()?;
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

/// Extract an inline capacity declaration from a room description string, such as:
/// - `"Dining area for 208 persons"` -> `Some(208)`
/// - `"Auditorium (120 seats)"` -> `Some(120)`
/// - `"大会议室 40人"` / `"餐厅 208座"` -> `Some(40)` / `Some(208)`
pub fn extract_inline_seats(text: &str) -> Option<usize> {
    let t = text.trim();
    if t.is_empty() {
        return None;
    }
    let lo = t.to_ascii_lowercase();
    // 1. Scan ASCII digit spans and check immediate suffix / prefix keywords.
    let bytes = lo.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i].is_ascii_digit() {
            let start = i;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
            }
            let num_str = &lo[start..i];
            // Skip decimals like "12.5" or "5,5"
            let prev_is_dec = start > 0 && matches!(bytes[start - 1], b'.' | b',');
            let next_is_dec = i < bytes.len() && matches!(bytes[i], b'.' | b',');
            if !prev_is_dec && !next_is_dec {
                if let Ok(n) = num_str.parse::<usize>() {
                    if n > 0 && n <= 100_000 {
                        let after = t[i..].trim_start();
                        let after_lo = after.to_ascii_lowercase();
                        let en_suffix = after_lo.starts_with("person")
                            || after_lo.starts_with("people")
                            || after_lo.starts_with("seat")
                            || after_lo.starts_with("chair")
                            || after_lo.starts_with("pax")
                            || after_lo.starts_with("guest")
                            || after_lo.starts_with("diner");
                        let cn_suffix = after.starts_with('座')
                            || after.starts_with("个座")
                            || after.starts_with('人')
                            || after.starts_with("位座")
                            || after.starts_with("席");
                        let before = t[..start].trim_end();
                        let cn_prefix = before.ends_with("定员")
                            || before.ends_with("座位数")
                            || before.ends_with("座位数:")
                            || before.ends_with("座位数：")
                            || before.ends_with("容纳")
                            || before.ends_with("人数")
                            || before.ends_with("人数:")
                            || before.ends_with("人数：");
                        if en_suffix || cn_suffix || cn_prefix {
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
fn split_room_code_and_name(raw_code: &str, raw_name: Option<&str>) -> Option<(String, Option<String>)> {
    let c = raw_code.trim();
    let n = raw_name.map(str::trim).filter(|s| !s.is_empty());
    if c.is_empty() {
        return n.map(|ns| (ns.to_string(), Some(ns.to_string())));
    }
    if is_summary_row_label(c) || n.is_some_and(is_summary_row_label) {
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

/// Parse room-area / seat-capacity rows from a single table grid (`Vec<Vec<String>>`).
pub fn parse_room_schedule_grid(
    grid: &[Vec<String>],
    bbox: [f64; 4],
) -> Vec<ScheduledRoomRow> {
    if grid.len() < 2 {
        return Vec::new();
    }
    // Locate header row in the first 3 rows
    let mut header_info: Option<(usize, usize, Option<usize>, Option<usize>, Option<usize>)> = None;
    for (r_idx, row) in grid.iter().enumerate().take(3) {
        if row.len() < 2 {
            continue;
        }
        let mut code_col: Option<usize> = None;
        let mut name_col: Option<usize> = None;
        let mut area_col: Option<usize> = None;
        let mut seats_col: Option<usize> = None;
        for (c_idx, cell) in row.iter().enumerate() {
            if area_col.is_none() && is_area_col_header(cell) {
                area_col = Some(c_idx);
            } else if seats_col.is_none() && is_seats_col_header(cell) {
                seats_col = Some(c_idx);
            } else if code_col.is_none() && is_room_col_header(cell) {
                code_col = Some(c_idx);
            } else if name_col.is_none() && is_name_col_header(cell) {
                name_col = Some(c_idx);
            }
        }
        if let Some(cc) = code_col {
            if area_col.is_some() || seats_col.is_some() {
                // Handle merged-header schedules like `Room | (blank) | Area, m²` (canteen.dwg)
                if name_col.is_none() {
                    for (c_idx, cell) in row.iter().enumerate() {
                        if Some(c_idx) != Some(cc)
                            && Some(c_idx) != area_col
                            && Some(c_idx) != seats_col
                            && cell.trim().is_empty()
                        {
                            // Confirm data rows populate this column with non-numeric text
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
                header_info = Some((r_idx, cc, name_col, area_col, seats_col));
                break;
            }
        }
    }

    let Some((hdr_row, code_col, name_col, area_col, seats_col)) = header_info else {
        return Vec::new();
    };

    let mut out = Vec::new();
    for row in grid.iter().skip(hdr_row + 1) {
        let raw_code = row.get(code_col).map(String::as_str).unwrap_or("");
        let raw_name = name_col.and_then(|nc| row.get(nc).map(String::as_str));
        let Some((code, name)) = split_room_code_and_name(raw_code, raw_name) else {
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
                .and_then(extract_inline_seats)
                .or_else(|| extract_inline_seats(&code));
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

fn is_seat_block_name(name: &str) -> bool {
    let t = name.trim();
    if t.is_empty() {
        return false;
    }
    let lo = t.to_ascii_lowercase();
    if lo.contains("wheelchair")
        || t.contains("插座")
        || t.contains("底座")
        || t.contains("支座")
        || t.contains("基座")
        || t.contains("井座")
        || t.contains("管座")
    {
        return false;
    }
    lo.contains("chair")
        || lo.contains("stool")
        || lo.contains("seat")
        || lo.contains("bench")
        || t.contains('椅')
        || t.contains("座位")
}

fn point_in_bbox_padded(x: f64, y: f64, bb: [f64; 4], frac: f64) -> bool {
    let pad = (bb[2] - bb[0]).abs().max((bb[3] - bb[1]).abs()) * frac;
    x >= bb[0] - pad && x <= bb[2] + pad && y >= bb[1] - pad && y <= bb[3] + pad
}

fn point_in_virtual_room(x: f64, y: f64, room: &VirtualRoom) -> bool {
    if x < room.bbox[0] || x > room.bbox[2] || y < room.bbox[1] || y > room.bbox[3] {
        return false;
    }
    if !point_in_polygon(x, y, &room.vertices) {
        return false;
    }
    !room.holes.iter().any(|h| point_in_polygon(x, y, h))
}

// ---------------------------------------------------------------------------
// Public reconciliation engine
// ---------------------------------------------------------------------------

/// Reconcile extracted [`VirtualRoom`]s and floor-plan block placements against
/// room-area and capacity schedule tables (`native_tables` + `grid_tables`).
pub fn reconcile_rooms_with_tables(
    rooms: &[VirtualRoom],
    native_tables: &[NativeTableItem],
    grid_tables: &[GridTableItem],
    block_instances: &[PlanBlockPoint<'_>],
) -> RoomScheduleReconciliation {
    let mut schedule_tables_found = 0usize;
    let mut schedule_bboxes: Vec<[f64; 4]> = Vec::new();
    let mut sched_rows: Vec<ScheduledRoomRow> = Vec::new();

    for nt in native_tables {
        let rows = parse_room_schedule_grid(&nt.grid, nt.bbox);
        if !rows.is_empty() {
            schedule_tables_found += 1;
            schedule_bboxes.push(nt.bbox);
            sched_rows.extend(rows);
        }
    }
    for gt in grid_tables {
        let rows = parse_room_schedule_grid(&gt.grid, gt.bbox);
        if !rows.is_empty() {
            schedule_tables_found += 1;
            schedule_bboxes.push(gt.bbox);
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

    // Deduplicate scheduled rows by normalized code (first occurrence wins)
    let mut seen_codes: HashSet<String> = HashSet::new();
    sched_rows.retain(|r| seen_codes.insert(r.code.to_ascii_uppercase()));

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
            let status = if err_pct <= 5.0 { "ok" } else { "mismatch" };
            if err_pct <= 2.0 {
                rooms_within_2_pct += area_s.len();
                if match_kind == "one_to_one" {
                    standalone_within_2_pct += 1;
                }
            }
            if err_pct <= 5.0 {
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

    // Seat / capacity audit against chair/seat block instances outside schedule table bboxes
    let seat_instances: Vec<&PlanBlockPoint<'_>> = block_instances
        .iter()
        .filter(|bi| {
            let eff_name = bi.canonical_block.unwrap_or(bi.block_name);
            (is_seat_block_name(eff_name) || is_seat_block_name(bi.block_name))
                && !schedule_bboxes
                    .iter()
                    .any(|&tb| point_in_bbox_padded(bi.x, bi.y, tb, 0.02))
        })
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

/// High-level helper: load schedule tables (from cached `inspect_impl`) and, only if a room
/// schedule declares seat/person capacities, expand floor-plan block instances, then run
/// [`reconcile_rooms_with_tables`].
pub fn reconcile_rooms_for_file(
    file: &str,
    layout: &str,
    auto_rotate: bool,
    rooms: &[VirtualRoom],
) -> RoomScheduleReconciliation {
    let Ok(inspect) = crate::inspect_impl(file, layout, auto_rotate) else {
        return reconcile_rooms_with_tables(rooms, &[], &[], &[]);
    };
    let has_capacity_schedule = inspect
        .native_tables
        .iter()
        .flat_map(|t| parse_room_schedule_grid(&t.grid, t.bbox))
        .chain(
            inspect
                .grid_tables
                .iter()
                .flat_map(|t| parse_room_schedule_grid(&t.grid, t.bbox)),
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
    reconcile_rooms_with_tables(
        rooms,
        &inspect.native_tables,
        &inspect.grid_tables,
        &block_pts,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_vroom(id: usize, name: Option<&str>, labels: &[&str], area_m2: f64, bb: [f64; 4]) -> VirtualRoom {
        VirtualRoom {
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
            virtual_bridges_used: 0,
            subtracted_islands: 0,
            axis_location: None,
        }
    }

    fn make_chair<'a>(block_name: &'a str, x: f64, y: f64) -> PlanBlockPoint<'a> {
        PlanBlockPoint {
            block_name,
            canonical_block: None,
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
    fn test_parse_european_decimal_and_inline_capacity() {
        assert!((parse_area_m2_cell("5,5m²").unwrap() - 5.5).abs() < 1e-6);
        assert!((parse_area_m2_cell("396,0m²").unwrap() - 396.0).abs() < 1e-6);
        assert!((parse_area_m2_cell("48.0").unwrap() - 48.0).abs() < 1e-6);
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
}
