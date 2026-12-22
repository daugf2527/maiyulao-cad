//! Project-graph lexicons and heuristics for multi-sheet drawing sets.
//!
//! `cad_sidecar::project_graph` only collects structural sheet facts (texts, circles, native
//! tables, insert block names) and joins reduced sheets; every keyword list, regex and
//! drafting-convention heuristic it applies lives here and is injected through
//! [`cad_sidecar::project_graph::register_project_lexicon_hooks`]:
//! - title-block metadata (`DWG NO` / `TITLE` / `SCALE` labels and their adjacent values)
//! - discipline from drawing-number prefix or title keyword
//! - sheet role (general notes / schedule / plan / detail)
//! - global design parameters (concrete, rebar, seismic grade, general tolerance)
//! - door / window / equipment schedule rows
//! - equipment tag + rating mentions
//! - detail callouts and defined detail labels
//! - plan door / window tags
//!
//! Ablation is decided once at the sidecar registry boundary
//! (`cad_kernel::domain_lexicons_disabled()`); nothing in this module reads the environment.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::OnceLock;

use cad_sidecar::project_graph::{
    normalize_sheet_no, DetailCallout, EquipmentMention, GlobalDesignParam, ProjectLexiconHooks,
    ScheduleDefinition, SheetFacts, SheetText,
};
use regex::Regex;

// Token patterns below use the ASCII boundary `(?-u:\b)`: under Unicode rules CJK ideographs are
// word characters, so `\b` never matches between them and a token (`采用C35混凝土`, `比例1:100`).

/// The hook bundle mapping each project-graph lexicon to its implementation in this module.
pub fn project_lexicon_hooks() -> cad_sidecar::project_graph::ProjectLexiconHooks {
    ProjectLexiconHooks {
        title_metadata: extract_title_metadata,
        discipline: infer_discipline,
        sheet_role: classify_sheet_role,
        global_params: extract_global_params,
        schedule_definitions: extract_schedule_definitions,
        equipment_mentions: extract_equipment_mentions,
        detail_callouts: extract_detail_callouts,
        defined_detail_labels: collect_defined_detail_labels,
        plan_door_window_tags: extract_plan_door_window_tags,
    }
}

/// Register [`project_lexicon_hooks`] with the sidecar (first registration wins).
pub fn install_hooks() {
    cad_sidecar::project_graph::register_project_lexicon_hooks(project_lexicon_hooks());
}

fn extract_title_metadata(
    texts: &[SheetText],
) -> (String, String, Option<String>) {
    static RE_DWG_NO: OnceLock<Regex> = OnceLock::new();
    static RE_TITLE: OnceLock<Regex> = OnceLock::new();
    static RE_SCALE: OnceLock<Regex> = OnceLock::new();

    let re_no = RE_DWG_NO.get_or_init(|| {
        Regex::new(r"(?i)^(?:图\s*号|DWG\.?\s*NO\.?|DRAWING\s*NO\.?|SHEET\s*NO\.?)\s*[:：=]?\s*([A-Za-z0-9\u4e00-\u9fff][A-Za-z0-9\u4e00-\u9fff._-]{0,24})")
            .expect("valid regex")
    });
    let re_title = RE_TITLE.get_or_init(|| {
        Regex::new(r"(?i)^(?:图\s*名|DRAWING\s*TITLE|SHEET\s*TITLE|TITLE)\s*[:：=]\s*(.+)")
            .expect("valid regex")
    });
    let re_scale = RE_SCALE.get_or_init(|| {
        Regex::new(r"(?i)^(?:比\s*例|SCALE)\s*[:：=]?\s*(?-u:\b)(1\s*:\s*\d+(?:\.\d+)?|\d+\s*:\s*1)(?-u:\b)")
            .expect("valid regex")
    });

    let mut drawing_no: Option<String> = None;
    let mut drawing_title: Option<String> = None;
    let mut scale: Option<String> = None;

    for (idx, item) in texts.iter().enumerate() {
        let s = item.text.trim();
        if drawing_no.is_none() {
            if let Some(cap) = re_no.captures(s) {
                let val = cap[1].trim();
                if !val.is_empty() && !is_label_keyword(val) {
                    drawing_no = Some(val.to_string());
                }
            } else if is_dwg_no_label(s) {
                if let Some(adj) = find_right_or_below_value(texts, idx) {
                    drawing_no = Some(adj);
                }
            }
        }
        if drawing_title.is_none() {
            if let Some(cap) = re_title.captures(s) {
                let val = cap[1].trim();
                if !val.is_empty() {
                    drawing_title = Some(val.to_string());
                }
            } else if is_title_label(s) {
                if let Some(adj) = find_right_or_below_value(texts, idx) {
                    drawing_title = Some(adj);
                }
            }
        }
        if scale.is_none() {
            if let Some(cap) = re_scale.captures(s) {
                scale = Some(cap[1].replace(' ', ""));
            }
        }
    }

    (drawing_no.unwrap_or_default(), drawing_title.unwrap_or_default(), scale)
}

fn is_dwg_no_label(s: &str) -> bool {
    let up = s.trim().trim_end_matches([':', '：']).to_ascii_uppercase();
    matches!(
        up.as_str(),
        "图号" | "图 号" | "DWG NO" | "DWG NO." | "DRAWING NO" | "DRAWING NO." | "SHEET NO"
    )
}

fn is_title_label(s: &str) -> bool {
    let up = s.trim().trim_end_matches([':', '：']).to_ascii_uppercase();
    matches!(
        up.as_str(),
        "图名" | "图 名" | "图纸名称" | "TITLE" | "DRAWING TITLE" | "SHEET TITLE"
    )
}

fn is_label_keyword(s: &str) -> bool {
    is_dwg_no_label(s) || is_title_label(s) || matches!(s.trim(), "比例" | "SCALE" | "日期" | "DATE")
}

fn find_right_or_below_value(texts: &[SheetText], label_idx: usize) -> Option<String> {
    let lbl = &texts[label_idx];
    let h = lbl.height;
    if !h.is_finite() || h <= 0.0 { return None; }
    // Prefer same-row text to the right, then directly below.
    let right = texts
        .iter()
        .enumerate()
        .filter(|(i, t)| {
            *i != label_idx
                && (t.y - lbl.y).abs() <= h * 1.5
                && t.x > lbl.x
                && (t.x - lbl.x) <= h * 40.0
        })
        .min_by(|a, b| a.1.x.total_cmp(&b.1.x));
    if let Some((_, t)) = right {
        return (!is_label_keyword(&t.text)).then(|| t.text.clone());
    }
    let below = texts
        .iter()
        .enumerate()
        .filter(|(i, t)| {
            *i != label_idx
                && (t.x - lbl.x).abs() <= h * 8.0
                && t.y < lbl.y
                && (lbl.y - t.y) <= h * 4.0
        })
        .max_by(|a, b| a.1.y.total_cmp(&b.1.y));
    below.filter(|(_, t)| !is_label_keyword(&t.text)).map(|(_, t)| t.text.clone())
}

fn infer_discipline(drawing_no: &str, title: &str) -> String {
    let up = drawing_no.to_ascii_uppercase();
    if up.starts_with("A-") || up.starts_with("J-") || up.starts_with("建") || title.contains("建筑")
    {
        "architecture".to_string()
    } else if up.starts_with("S-") || up.starts_with("G-") || up.starts_with("结") || title.contains("结构")
    {
        "structure".to_string()
    } else if up.starts_with("E-") || up.starts_with("电") || title.contains("电气") || title.contains("配电")
    {
        "electrical".to_string()
    } else if up.starts_with("M-") || up.starts_with("暖") || title.contains("暖通") {
        "hvac".to_string()
    } else if up.starts_with("P-") || up.starts_with("水") || title.contains("给排水") {
        "plumbing".to_string()
    } else {
        "general".to_string()
    }
}

fn classify_sheet_role(title: &str, texts: &[SheetText], has_native_table: bool) -> String {
    let title_up = title.to_ascii_uppercase();
    let mut joined = title_up.clone();
    for t in texts.iter().take(40) {
        joined.push(' ');
        joined.push_str(&t.text.to_ascii_uppercase());
    }
    let has_schedule_kw = |s: &str| {
        s.contains("门窗表")
            || s.contains("DOOR SCHEDULE")
            || s.contains("WINDOW SCHEDULE")
            || s.contains("设备表")
            || s.contains("EQUIPMENT SCHEDULE")
            || s.contains("材料表")
            || s.contains("SCHEDULE")
            || s.contains("系统图")
            || s.contains("SYSTEM DIAGRAM")
    };
    if joined.contains("设计总说明") || joined.contains("GENERAL NOTES") || joined.contains("总说明")
    {
        "general_notes".to_string()
    } else if has_schedule_kw(&title_up) {
        "schedule".to_string()
    } else if joined.contains("平面") || joined.contains("PLAN") || joined.contains("LAYOUT") {
        "plan".to_string()
    } else if joined.contains("详图") || joined.contains("大样") || joined.contains("DETAIL") {
        "detail".to_string()
    } else if has_native_table || has_schedule_kw(&joined) {
        "schedule".to_string()
    } else {
        "unknown".to_string()
    }
}

fn extract_global_params(sh: &SheetFacts<'_>) -> Vec<GlobalDesignParam> {
    let mut out = Vec::new();
    static RE_CONCRETE: OnceLock<Regex> = OnceLock::new();
    static RE_REBAR: OnceLock<Regex> = OnceLock::new();
    static RE_SEISMIC_ZH: OnceLock<Regex> = OnceLock::new();
    static RE_SEISMIC_EN: OnceLock<Regex> = OnceLock::new();
    static RE_TOL: OnceLock<Regex> = OnceLock::new();

    let re_concrete = RE_CONCRETE.get_or_init(|| {
        Regex::new(r"(?-u:\b)(C(?:15|20|25|30|35|40|45|50|55|60|65|70|75|80))(?-u:\b)").expect("valid regex")
    });
    let re_rebar = RE_REBAR.get_or_init(|| {
        Regex::new(r"(?-u:\b)(HPB300|HRB335|HRB400E?|HRB500E?|CRB550|CRB600H)(?-u:\b)").expect("valid regex")
    });
    let re_seismic_zh = RE_SEISMIC_ZH.get_or_init(|| {
        Regex::new(r"抗震等级[：:\s为]*([特一二三四]级)").expect("valid regex")
    });
    let re_seismic_en = RE_SEISMIC_EN.get_or_init(|| {
        Regex::new(r"(?i)SEISMIC\s+(?:DESIGN\s+)?(?:GRADE|CATEGORY|CLASS)\s*[:=]?\s*([A-E1-4]+)")
            .expect("valid regex")
    });
    let re_tol = RE_TOL.get_or_init(|| {
        Regex::new(r"(?i)(?-u:\b)(GB/T\s*1804-[fmcv]|ISO\s*2768-[fmcv][HKL]?)(?-u:\b)").expect("valid regex")
    });

    let is_notes_sheet = sh.role == "general_notes";
    let mut seen = BTreeSet::new();

    for item in sh.texts {
        let s = &item.text;
        let has_notes_cue = is_notes_sheet
            || s.contains("混凝土")
            || s.contains("CONCRETE")
            || s.contains("钢筋")
            || s.contains("REBAR")
            || s.contains("抗震")
            || s.contains("SEISMIC")
            || s.contains("未注公差")
            || s.contains("TOLERANCE");
        if !has_notes_cue {
            continue;
        }
        for cap in re_concrete.captures_iter(s) {
            // Avoid mistaking window tag C15xx / C20xx for concrete strength unless concrete context present.
            if is_notes_sheet || s.contains("混凝土") || s.contains("砼") || s.contains("CONCRETE") {
                let val = cap[1].to_string();
                if seen.insert(("concrete_grade".to_string(), val.clone())) {
                    out.push(GlobalDesignParam {
                        category: "concrete_grade".to_string(),
                        name: "concrete_strength".to_string(),
                        value: val,
                        source_sheet: sh.drawing_no.to_string(),
                        raw_text: s.clone(),
                    });
                }
            }
        }
        for cap in re_rebar.captures_iter(s) {
            let val = cap[1].to_string();
            if seen.insert(("rebar_grade".to_string(), val.clone())) {
                out.push(GlobalDesignParam {
                    category: "rebar_grade".to_string(),
                    name: "rebar_grade".to_string(),
                    value: val,
                    source_sheet: sh.drawing_no.to_string(),
                    raw_text: s.clone(),
                });
            }
        }
        if let Some(cap) = re_seismic_zh.captures(s) {
            let val = cap[1].to_string();
            if seen.insert(("seismic_grade".to_string(), val.clone())) {
                out.push(GlobalDesignParam {
                    category: "seismic_grade".to_string(),
                    name: "seismic_grade".to_string(),
                    value: val,
                    source_sheet: sh.drawing_no.to_string(),
                    raw_text: s.clone(),
                });
            }
        }
        if let Some(cap) = re_seismic_en.captures(s) {
            let val = cap[1].to_string();
            if seen.insert(("seismic_grade".to_string(), val.clone())) {
                out.push(GlobalDesignParam {
                    category: "seismic_grade".to_string(),
                    name: "seismic_grade".to_string(),
                    value: val,
                    source_sheet: sh.drawing_no.to_string(),
                    raw_text: s.clone(),
                });
            }
        }
        for cap in re_tol.captures_iter(s) {
            let val = cap[1].replace(' ', "");
            if seen.insert(("general_tolerance".to_string(), val.clone())) {
                out.push(GlobalDesignParam {
                    category: "general_tolerance".to_string(),
                    name: "general_tolerance".to_string(),
                    value: val,
                    source_sheet: sh.drawing_no.to_string(),
                    raw_text: s.clone(),
                });
            }
        }
    }
    out
}

fn group_texts_into_rows(texts: &[SheetText]) -> Vec<Vec<&SheetText>> {
    let mut heights: Vec<f64> = texts
        .iter()
        .map(|t| t.height)
        .filter(|h| h.is_finite() && *h > 0.0)
        .collect();
    heights.sort_by(|a, b| a.total_cmp(b));
    let median_height = if heights.is_empty() {
        2.0
    } else {
        heights[heights.len() / 2]
    };
    let max_x_gap = 25.0 * median_height;

    let mut rows: Vec<Vec<&SheetText>> = Vec::new();
    for item in texts {
        let tol = item.height.abs().max(median_height * 0.5) * 0.75;
        if let Some(row) = rows
            .iter_mut()
            .find(|r| (r[0].y - item.y).abs() <= tol)
        {
            row.push(item);
        } else {
            rows.push(vec![item]);
        }
    }

    let mut split_rows: Vec<Vec<&SheetText>> = Vec::with_capacity(rows.len());
    for mut row in rows {
        row.sort_by(|a, b| a.x.total_cmp(&b.x));
        let mut cur: Vec<&SheetText> = Vec::new();
        for item in row {
            if let Some(prev) = cur.last() {
                if item.x - prev.x > max_x_gap {
                    split_rows.push(cur);
                    cur = Vec::new();
                }
            }
            cur.push(item);
        }
        if !cur.is_empty() {
            split_rows.push(cur);
        }
    }
    split_rows
}

fn extract_schedule_definitions(sh: &SheetFacts<'_>) -> Vec<ScheduleDefinition> {
    let mut out = Vec::new();
    let mut row_strings: Vec<Vec<String>> = Vec::new();
    for tbl in sh.native_tables {
        for r in tbl {
            row_strings.push(r.clone());
        }
    }
    if sh.role == "schedule" {
        for row in group_texts_into_rows(sh.texts) {
            row_strings.push(row.iter().map(|t| t.text.clone()).collect());
        }
    }

    static RE_DOOR_WIN: OnceLock<Regex> = OnceLock::new();
    static RE_EQUIP_TAG: OnceLock<Regex> = OnceLock::new();
    static RE_DIM_PAIR: OnceLock<Regex> = OnceLock::new();
    static RE_FIRE: OnceLock<Regex> = OnceLock::new();
    static RE_RATING: OnceLock<Regex> = OnceLock::new();
    static RE_QTY_LABELED: OnceLock<Regex> = OnceLock::new();

    let re_dw = RE_DOOR_WIN.get_or_init(|| {
        Regex::new(r"^(FM|M|C|GM|LM|ML|MC|D-|W-)(\d{2,4}[A-Za-z]?)$").expect("valid regex")
    });
    let re_eq = RE_EQUIP_TAG.get_or_init(|| {
        Regex::new(r"(?-u:\b)(\d+#[A-Za-z]{1,4}|[A-Za-z]{1,4}-\d{2,4}[A-Za-z]?)(?-u:\b)").expect("valid regex")
    });
    let re_dim = RE_DIM_PAIR.get_or_init(|| {
        Regex::new(r"(?-u:\b)(\d{3,4})\s*[xX×*]\s*(\d{3,4})(?-u:\b)").expect("valid regex")
    });
    let re_fire = RE_FIRE.get_or_init(|| {
        Regex::new(r"(甲级|乙级|丙级|\d+(?:\.\d+)?\s*(?:HR|H|MIN))").expect("valid regex")
    });
    let re_rating = RE_RATING.get_or_init(|| {
        Regex::new(r"(?i)(?-u:\b)(\d+(?:\.\d+)?\s*(?:kVA|kW|MVA|MW|A|kV|V|m3/h|kPa|HP|RT|DN\d+))(?-u:\b)")
            .expect("valid regex")
    });
    let re_qty_lbl = RE_QTY_LABELED.get_or_init(|| {
        Regex::new(r"(?i)(?:数量|QTY|COUNT|TOTAL|共)\s*[:：=]?\s*(\d+)").expect("valid regex")
    });

    let mut seen_tags = BTreeSet::new();
    let mut header_qty_col: Option<usize> = None;

    for row in &row_strings {
        if row.is_empty() {
            continue;
        }
        // Detect header column index for quantity if present.
        for (cidx, cell) in row.iter().enumerate() {
            let up = cell.trim().to_ascii_uppercase();
            if up.contains("数量") || up == "QTY" || up == "QUANTITY" || up == "COUNT" || up == "TOTAL" {
                header_qty_col = Some(cidx);
            }
        }

        let joined = row.join(" ");
        // Check first cell or token for door/window schedule tag.
        let first_token = row[0].split_whitespace().next().unwrap_or("").trim();
        if let Some(cap) = re_dw.captures(first_token) {
            let tag = first_token.to_ascii_uppercase();
            let prefix = cap[1].to_ascii_uppercase();
            let digits = &cap[2];
            let kind = if prefix.starts_with('C') || prefix.starts_with("W-") {
                "window"
            } else {
                "door"
            };
            let (mut width_mm, mut height_mm) = re_dim
                .captures(&joined)
                .map(|c| (c[1].parse::<f64>().ok(), c[2].parse::<f64>().ok()))
                .unwrap_or((None, None));
            if width_mm.is_none() && height_mm.is_none() {
                // Parse standard 4-digit Chinese door/window code e.g. M1021 -> 1000 x 2100.
                let pure_digits: String = digits.chars().take_while(|c| c.is_ascii_digit()).collect();
                if pure_digits.len() == 4 {
                    if let (Ok(w), Ok(h)) = (
                        pure_digits[0..2].parse::<f64>(),
                        pure_digits[2..4].parse::<f64>(),
                    ) {
                        width_mm = Some(w * 100.0);
                        height_mm = Some(h * 100.0);
                    }
                }
            }
            // Also check separate numeric width/height cells (e.g., ["M1021", "1000", "2100", "4", "乙级"])
            let numeric_cells: Vec<(usize, f64)> = row
                .iter()
                .enumerate()
                .skip(1)
                .filter_map(|(i, c)| c.trim().parse::<f64>().ok().map(|v| (i, v)))
                .collect();
            if width_mm.is_none() && numeric_cells.len() >= 2 {
                if numeric_cells[0].1 >= 300.0 && numeric_cells[1].1 >= 300.0 {
                    width_mm = Some(numeric_cells[0].1);
                    height_mm = Some(numeric_cells[1].1);
                }
            }

            let fire_rating = re_fire.captures(&joined).map(|c| c[1].to_string());
            let mut quantity = re_qty_lbl
                .captures(&joined)
                .and_then(|c| c[1].parse::<usize>().ok());
            if quantity.is_none() {
                if let Some(qcol) = header_qty_col {
                    if let Some(cell) = row.get(qcol) {
                        quantity = cell.trim().parse::<usize>().ok();
                    }
                }
            }
            if quantity.is_none() {
                // Only infer quantity from a trailing integer cell when no explicit header column was
                // found, skipping column 0 (row index / tag) and cells already consumed as width/height.
                if let Some((col_idx, val)) = numeric_cells.last() {
                    let is_dim_val = width_mm.is_some_and(|w| (w - *val).abs() < 1e-6)
                        || height_mm.is_some_and(|h| (h - *val).abs() < 1e-6);
                    if *col_idx >= 2
                        && !is_dim_val
                        && *val >= 1.0
                        && *val < 300.0
                        && (val.fract() == 0.0)
                    {
                        quantity = Some(*val as usize);
                    }
                }
            }

            if seen_tags.insert(tag.clone()) {
                let mut attrs = BTreeMap::new();
                if let Some(fr) = &fire_rating {
                    attrs.insert("fire_rating".to_string(), fr.clone());
                }
                if let Some(q) = quantity {
                    attrs.insert("quantity".to_string(), q.to_string());
                }
                out.push(ScheduleDefinition {
                    tag,
                    kind: kind.to_string(),
                    spec: joined.clone(),
                    width_mm,
                    height_mm,
                    fire_rating,
                    quantity,
                    source_sheet: sh.drawing_no.to_string(),
                    attributes: attrs,
                });
            }
            continue;
        }

        // Equipment schedule row: contains an equipment tag and an electrical/mechanical rating.
        if let (Some(tag_cap), Some(rat_cap)) = (re_eq.captures(&joined), re_rating.captures(&joined))
        {
            let tag = tag_cap[1].to_ascii_uppercase();
            // Exclude drawing numbers like A-201 / J-05 when no equipment rating is paired properly
            if is_probable_equipment_tag(&tag) && seen_tags.insert(tag.clone()) {
                let spec = rat_cap[1].replace(' ', "");
                let quantity = re_qty_lbl
                    .captures(&joined)
                    .and_then(|c| c[1].parse::<usize>().ok());
                let mut attrs = BTreeMap::new();
                attrs.insert("rating".to_string(), spec.clone());
                out.push(ScheduleDefinition {
                    tag,
                    kind: "equipment".to_string(),
                    spec,
                    width_mm: None,
                    height_mm: None,
                    fire_rating: None,
                    quantity,
                    source_sheet: sh.drawing_no.to_string(),
                    attributes: attrs,
                });
            }
        }
    }
    out
}

fn is_probable_equipment_tag(tag: &str) -> bool {
    if tag.contains('#') {
        return true;
    }
    if let Some((prefix, _)) = tag.split_once('-') {
        matches!(
            prefix,
            "T" | "TR" | "P" | "AHU" | "FCU" | "G" | "GEN" | "CH" | "CT" | "B" | "M" | "V" | "EQ" | "UPS" | "AT" | "AL" | "AP"
        )
    } else {
        false
    }
}

fn extract_equipment_mentions(sh: &SheetFacts<'_>) -> Vec<EquipmentMention> {
    let mut out = Vec::new();
    static RE_EQ_SPEC: OnceLock<Regex> = OnceLock::new();
    let re = RE_EQ_SPEC.get_or_init(|| {
        Regex::new(r"(?i)(?-u:\b)(\d+#[A-Za-z]{1,4}|[A-Za-z]{1,4}-\d{2,4}[A-Za-z]?)(?-u:\b)[^0-9A-Za-z\n]{0,12}(\d+(?:\.\d+)?\s*(?:kVA|kW|MVA|MW|kV|A|HP|RT|m3/h|kPa))")
            .expect("valid regex")
    });
    let is_sched = sh.role == "schedule";

    let mut row_texts: Vec<String> = sh.texts.iter().map(|t| t.text.clone()).collect();
    for row in group_texts_into_rows(sh.texts) {
        if row.len() >= 2 {
            row_texts.push(row.iter().map(|t| t.text.as_str()).collect::<Vec<_>>().join(" "));
        }
    }
    for tbl in sh.native_tables {
        for r in tbl {
            row_texts.push(r.join(" "));
        }
    }

    let mut seen_on_sheet = BTreeSet::new();
    for line in row_texts {
        for cap in re.captures_iter(&line) {
            let tag = cap[1].to_ascii_uppercase();
            if !is_probable_equipment_tag(&tag) {
                continue;
            }
            let spec = cap[2].trim().to_string();
            let norm = spec.replace(' ', "").to_ascii_lowercase();
            if seen_on_sheet.insert((tag.clone(), norm.clone())) {
                out.push(EquipmentMention {
                    tag,
                    spec,
                    normalized_spec: norm,
                    sheet_no: sh.drawing_no.to_string(),
                    is_schedule_or_system: is_sched,
                });
            }
        }
    }
    out
}

fn extract_detail_callouts(sh: &SheetFacts<'_>) -> Vec<DetailCallout> {
    static RE_INLINE_DETAIL: OnceLock<Regex> = OnceLock::new();
    let re_inline = RE_INLINE_DETAIL.get_or_init(|| {
        Regex::new(r"(?i)(?:DETAIL|详图|节点|大样)\s*([A-Za-z0-9]+)\s*/\s*([A-Za-z\u4e00-\u9fff]{1,4}-\d{1,4}[A-Za-z]?)")
            .expect("valid regex")
    });
    static RE_BARE_FRAC: OnceLock<Regex> = OnceLock::new();
    let re_bare = RE_BARE_FRAC.get_or_init(|| {
        Regex::new(r"^\s*([A-Za-z0-9]{1,3})\s*/\s*([A-Za-z\u4e00-\u9fff]{1,4}-\d{1,4}[A-Za-z]?)\s*$")
            .expect("valid regex")
    });

    let mut out = Vec::new();
    let mut seen = BTreeSet::new();

    // 1. Inline callout text: "DETAIL 3 / A-201", "详图 3/J-05", "3 / J-05".
    for t in sh.texts {
        if let Some(cap) = re_inline.captures(&t.text) {
            let lbl = cap[1].trim().to_string();
            let tgt = cap[2].trim().to_string();
            let key = (lbl.to_ascii_uppercase(), normalize_sheet_no(&tgt));
            if seen.insert(key) {
                out.push((lbl, tgt, t.text.clone(), [t.x, t.y]));
            }
        } else if let Some(cap) = re_bare.captures(&t.text) {
            let lbl = cap[1].trim().to_string();
            let tgt = cap[2].trim().to_string();
            let key = (lbl.to_ascii_uppercase(), normalize_sheet_no(&tgt));
            if seen.insert(key) {
                out.push((lbl, tgt, t.text.clone(), [t.x, t.y]));
            }
        }
    }

    // 2. Graphical callout bubble: a Circle enclosing a numerator (detail label) above a denominator (sheet no).
    static RE_SHEET_NO: OnceLock<Regex> = OnceLock::new();
    let re_sheet = RE_SHEET_NO.get_or_init(|| {
        Regex::new(r"^[A-Za-z\u4e00-\u9fff]{1,4}-\d{1,4}[A-Za-z]?$").expect("valid regex")
    });
    static RE_DETAIL_NUM: OnceLock<Regex> = OnceLock::new();
    let re_num = RE_DETAIL_NUM.get_or_init(|| Regex::new(r"^[A-Za-z0-9]{1,3}$").expect("valid regex"));

    for c in sh.circles {
        let inside: Vec<&SheetText> = sh
            .texts
            .iter()
            .filter(|t| {
                let dx = t.x - c.cx;
                let dy = t.y - c.cy;
                (dx * dx + dy * dy).sqrt() <= c.r * 1.15
            })
            .collect();
        if inside.len() >= 2 {
            // Sort top-to-bottom.
            let mut sorted = inside;
            sorted.sort_by(|a, b| b.y.total_cmp(&a.y));
            let top = sorted[0].text.trim();
            let bot = sorted[sorted.len() - 1].text.trim();
            if re_num.is_match(top) && re_sheet.is_match(bot) && (sorted[0].y - sorted[sorted.len() - 1].y) > 0.0 {
                let key = (top.to_ascii_uppercase(), normalize_sheet_no(bot));
                if seen.insert(key) {
                    out.push((
                        top.to_string(),
                        bot.to_string(),
                        format!("{top} / {bot}"),
                        [c.cx, c.cy],
                    ));
                }
            }
        }
    }

    out
}

fn collect_defined_detail_labels(sh: &SheetFacts<'_>) -> BTreeSet<String> {
    static RE_DEF: OnceLock<Regex> = OnceLock::new();
    let re_def = RE_DEF.get_or_init(|| {
        Regex::new(r"(?i)(?:DETAIL|详图|节点|大样)\s*#?\s*([A-Za-z0-9]{1,3})\b|\b([A-Za-z0-9]{1,3})\s*号(?:详图|节点|大样)")
            .expect("valid regex")
    });
    let mut labels = BTreeSet::new();
    for t in sh.texts {
        for cap in re_def.captures_iter(&t.text) {
            if let Some(m) = cap.get(1).or_else(|| cap.get(2)) {
                labels.insert(m.as_str().to_ascii_uppercase());
            }
        }
    }
    // Also detect detail number inside a circle on detail sheets (where bottom text is "-" or empty).
    if sh.role == "detail" {
        for c in sh.circles {
            for t in sh.texts {
                let dx = t.x - c.cx;
                let dy = t.y - c.cy;
                if (dx * dx + dy * dy).sqrt() <= c.r * 1.1 {
                    let s = t.text.trim();
                    if !s.is_empty() && s.len() <= 3 && s.chars().all(|ch| ch.is_ascii_alphanumeric()) {
                        labels.insert(s.to_ascii_uppercase());
                    }
                }
            }
        }
    }
    labels
}

fn extract_plan_door_window_tags(sh: &SheetFacts<'_>) -> Vec<String> {
    static RE_TAG: OnceLock<Regex> = OnceLock::new();
    let re_tag = RE_TAG.get_or_init(|| {
        Regex::new(r"(?-u:\b)(FM\d{4}[A-Za-z]?|M\d{4}[A-Za-z]?|C\d{4}[A-Za-z]?|GM\d{4}[A-Za-z]?|D-\d{2,4}[A-Za-z]?|W-\d{2,4}[A-Za-z]?)(?-u:\b)")
            .expect("valid regex")
    });
    let mut tags = Vec::new();
    for t in sh.texts {
        for cap in re_tag.captures_iter(&t.text) {
            tags.push(cap[1].to_ascii_uppercase());
        }
    }
    for bname in sh.insert_block_names {
        let up = bname.trim().to_ascii_uppercase();
        if let Some(cap) = re_tag.captures(&up) {
            tags.push(cap[1].to_string());
        }
    }
    tags
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schedule_rows_follow_text_height() {
        for scale in [1.0, 0.001, 1.0 / 25.4] {
            let cells = [(0., 8.), (20., 8.), (0., 7.), (20., 7.)].map(|(x, y)| SheetText {
                text: String::new(),
                x: x * scale,
                y: y * scale,
                height: scale,
                layer: String::new(),
            });
            let rows = group_texts_into_rows(&cells);
            assert_eq!(rows.len(), 2);
            assert!(rows.iter().all(|row| row.len() == 2));
        }
    }
}
