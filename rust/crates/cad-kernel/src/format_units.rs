//! Format-standard dimensional unit parsers (`DIMPOST` & whole-drawing unit-note voting).
//!
//! Isolated from `lib.rs` as the single audited kernel module permitted to carry
//! bilingual engineering length-unit format tokens (`mm`/`毫米`, `cm`/`厘米`, `m`/`米`,
//! `in`/`ft`, and standard GB/ISO scope clauses such as elevation/station exemptions).


/// Tri-state whole-drawing declared-unit vote (`P1-6`):
/// Distinguishes "no unit note found", "single unambiguous declared unit", and
/// "conflicting unit declarations" (fail-closed -> `m2 = null`).
#[derive(Debug, Clone, PartialEq)]
pub enum DeclaredUnitVote {
    Unspecified,
    Verified {
        code: i16,
        name: &'static str,
        len_to_m: f64,
        area_to_m2: f64,
        evidence: String,
    },
    Conflicting(&'static str),
}

impl DeclaredUnitVote {
    pub fn verified_len_to_m(&self) -> Option<f64> {
        match self {
            Self::Verified { len_to_m, .. } => Some(*len_to_m),
            _ => None,
        }
    }

    pub fn conflict_reason(&self) -> Option<&'static str> {
        match self {
            Self::Conflicting(r) => Some(*r),
            _ => None,
        }
    }
}


const UNIT_MM_ZH: &str = "毫米";
const UNIT_CM_ZH: &str = "厘米";
const UNIT_M_ZH: &str = "米";
const UNIT_IMPERIAL_ZH: &str = "英寸|英尺";

/// Match `token` case-insensitively where adjacent ASCII bytes (if any) are not alphabetic,
/// preventing substring false positives like `"ALUMINUM"` matching `"MIN"`.
pub fn contains_ascii_alpha_token(haystack: &str, token: &str) -> bool {
    contains_ascii_token(haystack, token, false, true)
}

fn contains_ascii_token(
    haystack: &str,
    token: &str,
    non_alnum_left: bool,
    non_alpha_right: bool,
) -> bool {
    let hb = haystack.as_bytes();
    let tb = token.as_bytes();
    if tb.is_empty() || !tb.is_ascii() || hb.len() < tb.len() {
        return false;
    }
    for i in 0..=hb.len() - tb.len() {
        if !hb[i..i + tb.len()].eq_ignore_ascii_case(tb) {
            continue;
        }
        let left_ok = i == 0
            || if non_alnum_left {
                !hb[i - 1].is_ascii_alphanumeric()
            } else {
                !hb[i - 1].is_ascii_alphabetic()
            };
        let end = i + tb.len();
        let right_ok = !non_alpha_right || end == hb.len() || !hb[end].is_ascii_alphabetic();
        if left_ok && right_ok {
            return true;
        }
    }
    false
}

fn has_non_planar_ascii_subject(core: &str) -> bool {
    ["EL.", "ELEV", "COORD", "STATION", "SLOPE"]
        .iter()
        .any(|tok| contains_ascii_token(core, tok, true, false))
}

/// Parse an explicit length-unit suffix from AutoCAD `DIMPOST` (e.g. `"<>mm"`, `"<> cm"`, `"<>米"`).
pub fn parse_dimpost_unit_to_m(dimpost: &str) -> Option<f64> {
    let raw = dimpost.trim();
    if raw.is_empty() || raw == "." {
        return None;
    }
    // AutoCAD DIMPOST protocol: when `<>` is present, text before `<>` is a prefix and ONLY text
    // strictly after the last `<>` is the unit suffix; when `<>` is absent, the whole string is a suffix.
    let suffix = if let Some((_, after)) = raw.rsplit_once("<>") {
        after
    } else {
        raw
    };
    let cleaned = suffix
        .trim()
        .trim_matches(|c: char| matches!(c, '.' | ' ' | '\t'))
        .to_ascii_lowercase();
    match cleaned.as_str() {
        "mm" | UNIT_MM_ZH => Some(0.001),
        "cm" | UNIT_CM_ZH => Some(0.01),
        "dm" | "分米" => Some(0.1),
        "m" | UNIT_M_ZH => Some(1.0),
        "km" | "千米" | "公里" => Some(1000.0),
        "in" | "inch" | "inches" | "\"" => Some(0.0254),
        "ft" | "feet" | "'" => Some(0.3048),
        _ => None,
    }
}

/// Parse an explicit `--unit` override (`auto|mm|cm|m|in|ft` and standard long/CJK names)
/// into meters per drawing unit (`Ok(None)` for `None`, empty, or `"auto"`).
pub fn parse_explicit_unit_to_meters(unit: Option<&str>) -> Result<Option<f64>, String> {
    let Some(raw) = unit else {
        return Ok(None);
    };
    let u = raw.trim().to_ascii_lowercase();
    match u.as_str() {
        "" | "auto" => Ok(None),
        "mm" | "millimeter" | "millimeters" | "millimetre" | "millimetres" | UNIT_MM_ZH => {
            Ok(Some(0.001))
        }
        "cm" | "centimeter" | "centimeters" | "centimetre" | "centimetres" | UNIT_CM_ZH => {
            Ok(Some(0.01))
        }
        "m" | "meter" | "meters" | "metre" | "metres" | UNIT_M_ZH => Ok(Some(1.0)),
        "in" | "inch" | "inches" => Ok(Some(0.0254)),
        "ft" | "foot" | "feet" => Ok(Some(0.3048)),
        other => {
            if let Some((in_zh, ft_zh)) = UNIT_IMPERIAL_ZH.split_once('|') {
                if other == in_zh {
                    return Ok(Some(0.0254));
                }
                if other == ft_zh {
                    return Ok(Some(0.3048));
                }
            }
            Err(format!(
                "InvalidUnit: unsupported --unit '{}', expected auto|mm|cm|m|in|ft",
                raw
            ))
        }
    }
}

const CONTRAST_CUES: &[&str] = &["其余", "其它", "其他"];
const NOTE_HEADER_CUES: &[&str] = &["总说明", "设计说明", "施工说明", "本图", "全图"];
const STRONG_GLOBAL_EXTRA: &[&str] = &["除标高", "除高程", "除注明", "未注"];
const PLANAR_SUBJECT_CUES: &[&str] = &["平面", "结构", "建筑", "几何", "未注"];
const LOCAL_SCOPE_CUES: &[&str] = &["大样", "详图", "节点", "局部", "剖面", "放大"];
const NON_PLANAR_SUBJECTS: &[&str] = &[
    "标高",
    "高程",
    "桩号",
    "里程",
    "坐标",
    "坡度",
    "钢筋直径",
    "管径",
    "口径",
];
const SUBJECT_STRIP_TOKENS: &str = "技术要求|说明|附注|注|图中|图示|图内|图纸|标注|尺寸|单位|除|的|中|内";

/// Detect explicit drawing-unit declarations in design notes / text annotations
/// (e.g. "图中高程以m计，其余尺寸均以cm计" or "ALL DIMENSIONS IN CM") via tri-state
/// whole-drawing voting (`Unspecified | Verified | Conflicting`).
pub fn detect_declared_unit_vote_from_texts<'a>(
    texts: impl IntoIterator<Item = &'a str>,
    has_bbox_filter: bool,
) -> DeclaredUnitVote {
    let ablated = crate::domain_lexicons_disabled();
    let has_strong_global_cue = |s: &str| -> bool {
        let up = s.to_ascii_uppercase();
        if ablated {
            return up.contains("ALL DIMENSION");
        }
        NOTE_HEADER_CUES.iter().any(|k| s.contains(k))
            || CONTRAST_CUES.iter().any(|k| s.contains(k))
            || STRONG_GLOBAL_EXTRA.iter().any(|k| s.contains(k))
            || up.contains("GENERAL NOTE")
            || up.contains("ALL DIMENSION")
    };
    let has_global_cue = |s: &str| -> bool {
        if ablated {
            return has_strong_global_cue(s);
        }
        has_strong_global_cue(s)
            || s.contains("图中")
            || (s.contains("尺寸") && PLANAR_SUBJECT_CUES.iter().any(|k| s.contains(k)))
    };
    let has_local_cue = |s: &str| -> bool {
        if ablated {
            return false;
        }
        let up = s.to_ascii_uppercase();
        LOCAL_SCOPE_CUES.iter().any(|k| s.contains(k))
            || up.contains("DETAIL ")
            || up.contains("SECTION ")
    };
    let is_elevation_only_clause = |cl: &str| -> bool {
        if ablated {
            return false;
        }
        let subj_raw = unit_note::predicate_start(cl)
            .map(|start| cl[..start].trim())
            .unwrap_or_else(|| cl.trim());
        if subj_raw.contains('除') && subj_raw.contains('外') {
            return false;
        }
        let mut core = subj_raw;
        loop {
            let trimmed = core.trim_start_matches(|c: char| {
                c.is_whitespace()
                    || c.is_ascii_digit()
                    || matches!(
                        c,
                        '.' | '、' | '(' | ')' | '（' | '）' | ':' | '：' | '-' | '·' | '①'..='⑩'
                    )
            });
            let mut stripped = trimmed;
            let mut matched_prefix = false;
            for prefix in NOTE_HEADER_CUES
                .iter()
                .copied()
                .chain(SUBJECT_STRIP_TOKENS.split('|'))
            {
                if let Some(rest) = stripped.strip_prefix(prefix) {
                    stripped = rest;
                    matched_prefix = true;
                    break;
                }
            }
            if !matched_prefix || stripped.len() == core.len() {
                core = stripped;
                break;
            }
            core = stripped;
        }
        let up = core.to_ascii_uppercase();
        let has_non_planar = NON_PLANAR_SUBJECTS.iter().any(|k| core.contains(k))
            || has_non_planar_ascii_subject(core);
        if !has_non_planar {
            return false;
        }
        let has_dim_subject = CONTRAST_CUES.iter().any(|k| core.contains(k))
            || PLANAR_SUBJECT_CUES.iter().any(|k| core.contains(k))
            || core.contains("尺寸")
            || up.contains("ALL DIMENSION");
        !has_dim_subject
    };

    type UnitTuple = (i16, &'static str, f64, f64);
    let match_clause_unit = |cl: &str| -> Option<UnitTuple> {
        if unit_note::declares(cl, &unit_note::MM) {
            return Some((4, "millimeters", 1e-3, 1e-6));
        }
        if unit_note::declares(cl, &unit_note::CM) {
            return Some((5, "centimeters", 1e-2, 1e-4));
        }
        if unit_note::declares(cl, &unit_note::DM) {
            return Some((14, "decimeters", 1e-1, 1e-2));
        }
        if unit_note::declares(cl, &unit_note::IN) {
            return Some((1, "inches", 0.0254, 0.0254 * 0.0254));
        }
        if unit_note::declares(cl, &unit_note::FT) {
            return Some((2, "feet", 0.3048, 0.3048 * 0.3048));
        }
        if unit_note::declares(cl, &unit_note::M) {
            return Some((6, "meters", 1.0, 1.0));
        }
        None
    };

    let mut global_votes: Vec<(UnitTuple, String)> = Vec::new();
    let mut local_votes: Vec<UnitTuple> = Vec::new();
    for raw in texts {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let block_is_local_only = has_local_cue(trimmed) && !has_strong_global_cue(trimmed);
        let normalized = trimmed.replace("\\P", "\n").replace("\\p", "\n");
        for sentence in normalized.split(['。', '；', ';', '\n', '\r']) {
            let sent = sentence.trim();
            if sent.is_empty() {
                continue;
            }
            let mut sentence_local_scope = block_is_local_only;
            for raw_clause in sent.split(['，', ',']) {
                let raw_cl = raw_clause.trim();
                if raw_cl.is_empty() {
                    continue;
                }
                let mut sub_clauses: Vec<&str> = Vec::with_capacity(2);
                let split_at = CONTRAST_CUES
                    .iter()
                    .filter_map(|kw| raw_cl.find(kw))
                    .filter(|&pos| {
                        pos > 0 && unit_note::predicate_start(&raw_cl[..pos]).is_some()
                    })
                    .min();
                if let Some(pos) = split_at {
                    sub_clauses.push(raw_cl[..pos].trim());
                    sub_clauses.push(raw_cl[pos..].trim());
                } else {
                    sub_clauses.push(raw_cl);
                }
                for cl in sub_clauses {
                    if cl.is_empty() {
                        continue;
                    }
                    if has_local_cue(cl) && !has_strong_global_cue(cl) {
                        sentence_local_scope = true;
                    } else if has_strong_global_cue(cl) {
                        sentence_local_scope = false;
                    }
                    if is_elevation_only_clause(cl) {
                        continue;
                    }
                    let Some(u) = match_clause_unit(cl) else {
                        continue;
                    };
                    let is_local =
                        sentence_local_scope || (has_local_cue(cl) && !has_global_cue(cl));
                    if is_local {
                        local_votes.push(u);
                    } else {
                        let ev: String = cl.chars().take(120).collect();
                        global_votes.push((u, ev));
                    }
                }
            }
        }
    }

    if global_votes.is_empty() {
        return DeclaredUnitVote::Unspecified;
    }
    let first = global_votes[0].0;
    if global_votes.iter().any(|(u, _)| u.0 != first.0) {
        return DeclaredUnitVote::Conflicting("conflicting_unit_notes");
    }
    if local_votes.iter().any(|u| u.0 != first.0) {
        return DeclaredUnitVote::Conflicting(if has_bbox_filter {
            "mixed_local_and_global_units_in_bbox"
        } else {
            "mixed_local_and_global_units"
        });
    }
    DeclaredUnitVote::Verified {
        code: first.0,
        name: first.1,
        len_to_m: first.2,
        area_to_m2: first.3,
        evidence: global_votes[0].1.clone(),
    }
}

/// Standard bilingual area-claim label prefixes (ISO/GB drafting conventions).
pub const CLAIMED_AREA_LABEL_PREFIXES: &[&str] = &["面积", "S", "A"];

/// Parse an explicit claimed area value in square meters from a CAD annotation
/// (e.g. `"1,200.50 m²"`, `"1.200,5 m²"`, `"S: 0,500 ㎡"`, `"面积=12.5 m2"`).
pub fn parse_claimed_area_m2(s: &str) -> Option<f64> {
    let (_, raw, _) = unit_note::find_claimed_area(s)?;
    normalize_grouped_decimal(raw)
}

/// Parse a claimed area only when the whole annotation is that one claim (`"面积：24㎡"`,
/// `"S = 1,200.5 m²"`), never a claim found inside a longer note (`"约24㎡"`, `"12m2)。"`).
pub fn parse_exact_claimed_area_m2(s: &str) -> Option<f64> {
    let s = s.trim();
    match unit_note::find_claimed_area(s)? {
        (0, raw, end) if end == s.len() => normalize_grouped_decimal(raw),
        _ => None,
    }
}

/// Parse one whole plain decimal token (`24`, `12,5`, `1,234.5`, `1.234,5`, `1.200.000`) with
/// the same grouping rules as [`parse_claimed_area_m2`]; signs, exponents and stray text fail.
pub fn parse_grouped_decimal(raw: &str) -> Option<f64> {
    if unit_note::number_end(raw, 0) != Some(raw.len()) {
        return None;
    }
    normalize_grouped_decimal(raw)
}

/// `lead(sep ddd)+` with a 1-3 digit lead that has no leading zero.
fn is_thousands_grouped(raw: &str, sep: char) -> bool {
    let parts: Vec<&str> = raw.split(sep).collect();
    parts.len() >= 2
        && (1..=3).contains(&parts[0].len())
        && !parts[0].starts_with('0')
        && parts[0].bytes().all(|b| b.is_ascii_digit())
        && parts[1..].iter().all(|g| g.len() == 3 && g.bytes().all(|b| b.is_ascii_digit()))
}

/// Normalize a lexed `\d+(?:[.,]\d+)*` token: with both marks the last one is the decimal mark and
/// the integer part must be thousands-grouped by the other (`1,234.5`, `1.234,5`); a lone comma
/// groups thousands only in `1,234` form; repeated dots group thousands only in `1.234.567` form
/// (a single dot stays a decimal mark).
fn normalize_grouped_decimal(raw: &str) -> Option<f64> {
    let normalized = match (raw.rfind(','), raw.rfind('.')) {
        (Some(c_pos), Some(d_pos)) => {
            // The last mark is the decimal mark; everything before it must be grouped by the other.
            let (group, mark_at) = if c_pos > d_pos { ('.', c_pos) } else { (',', d_pos) };
            let int = &raw[..mark_at];
            if !is_thousands_grouped(int, group) {
                return None;
            }
            format!("{}.{}", int.replace(group, ""), &raw[mark_at + 1..])
        }
        (Some(_), None) => {
            if is_thousands_grouped(raw, ',') {
                raw.replace(',', "")
            } else {
                raw.replace(',', ".")
            }
        }
        (None, Some(d_pos)) if raw.find('.') != Some(d_pos) && is_thousands_grouped(raw, '.') => {
            raw.replace('.', "")
        }
        _ => raw.to_string(),
    };
    normalized.parse::<f64>().ok()
}

/// Returns `true` if `tok` (already uppercased and stripped of trailing `.`) is a standard
/// non-numeric ISO/ASME/GB dimension annotation token (e.g. `EQ`, `TYP`, `REF`, `均分`).
pub fn is_standard_dim_annotation_token(tok: &str) -> bool {
    matches!(
        tok,
        "EQ"
            | "EQUAL"
            | "TYP"
            | "TYPICAL"
            | "REF"
            | "MIN"
            | "MAX"
            | "NTS"
            | "N.T.S"
            | "VARIES"
            | "VAR"
            | "SIM"
            | "MATCH"
            | "VIF"
            | "VERIFY"
            | "HOLD"
            | "TBD"
            | "UNO"
            | "CLR"
            | "CL"
            | "均分"
            | "等分"
            | "对称"
            | "参考"
            | "见详图"
            | "待定"
    )
}

/// Deterministic, allocation-free matchers for the unit-declaration note grammar and the
/// claimed-area annotation grammar (#279 phase 1: `cad-kernel` carries no `regex` engine).
///
/// Each matcher is a small backtracking recognizer written in continuation-passing style over
/// UTF-8 byte offsets: a step consumes its token and hands every possible end offset to the
/// next step. ASCII keywords compare case-insensitively; whitespace is Unicode `White_Space`.
mod unit_note {
    use super::{UNIT_CM_ZH, UNIT_MM_ZH, UNIT_M_ZH};

    /// Optional subject that may precede the unit verb ("其余尺寸均以…", "图中尺寸按…").
    const SUBJECT_PREFIXES: &str =
        "其余|其它|其他|平面尺寸|结构尺寸|建筑尺寸|图中尺寸|本图尺寸|全图尺寸|尺寸|均|皆|都|按|采用";
    /// Unit verbs: "以 cm 计", "按 mm", "为 m", "采用 mm".
    const UNIT_VERBS: &str = "以|按|为|采用";
    /// Explicit suffixes that make a bare `m` / `米` a unit declaration ("以m计", "以米为单位").
    const METER_TAILS: &str = "计|为单位|作单位|标注";
    const UNIT_LABEL: &str = "单位";
    const UNIT_DM_ZH: &str = "分米";
    /// Clause delimiters the optional subject span may not cross.
    const SUBJECT_SPAN_STOPS: [char; 6] = ['\n', '。', '；', ';', '，', ','];
    const SUBJECT_SPAN_MAX_CHARS: usize = 16;

    type Next<'a> = &'a dyn Fn(usize) -> bool;

    /// One declarable length unit.
    pub(super) struct UnitSpec {
        /// Short symbol and CJK name accepted after a verb or `单位：` (`None` for imperial units).
        short: Option<(&'static str, &'static str)>,
        /// Names accepted after "all dimensions (are) in".
        english: &'static [&'static str],
        /// Names accepted after "unit(s) :" / "unit(s) =" (empty when not declarable that way).
        units_field: &'static [&'static str],
        /// `m` alone is too ambiguous after a bare verb: require an explicit tail or a subject.
        meter_rules: bool,
    }

    pub(super) const MM: UnitSpec = UnitSpec {
        short: Some(("mm", UNIT_MM_ZH)),
        english: &["mm", "millimeter", "millimeters"],
        units_field: &["mm", "millimeter", "millimeters"],
        meter_rules: false,
    };
    pub(super) const CM: UnitSpec = UnitSpec {
        short: Some(("cm", UNIT_CM_ZH)),
        english: &["cm", "centimeter", "centimeters"],
        units_field: &["cm", "centimeter", "centimeters"],
        meter_rules: false,
    };
    pub(super) const DM: UnitSpec = UnitSpec {
        short: Some(("dm", UNIT_DM_ZH)),
        english: &["dm", "decimeter", "decimeters"],
        units_field: &[],
        meter_rules: false,
    };
    pub(super) const M: UnitSpec = UnitSpec {
        short: Some(("m", UNIT_M_ZH)),
        english: &["m", "meter", "meters"],
        units_field: &["m", "meter", "meters"],
        meter_rules: true,
    };
    pub(super) const IN: UnitSpec = UnitSpec {
        short: None,
        english: &["in", "in.", "inch", "inches"],
        units_field: &["inch", "inches"],
        meter_rules: false,
    };
    pub(super) const FT: UnitSpec = UnitSpec {
        short: None,
        english: &["ft", "ft.", "feet"],
        units_field: &["feet"],
        meter_rules: false,
    };

    fn next_char(s: &str, i: usize) -> Option<char> {
        s.get(i..).and_then(|rest| rest.chars().next())
    }

    /// Literal token at `i`, ASCII case-insensitive; returns its end offset.
    fn token(s: &str, i: usize, tok: &str) -> Option<usize> {
        let end = i.checked_add(tok.len())?;
        let bytes = s.as_bytes().get(i..end)?;
        bytes.eq_ignore_ascii_case(tok.as_bytes()).then_some(end)
    }

    fn any_token<'t>(s: &str, i: usize, toks: impl IntoIterator<Item = &'t str>, k: Next) -> bool {
        toks.into_iter().any(|t| token(s, i, t).is_some_and(k))
    }

    fn piped(s: &str, i: usize, toks: &str, k: Next) -> bool {
        any_token(s, i, toks.split('|'), k)
    }

    fn opt_token(s: &str, i: usize, tok: &str, k: Next) -> bool {
        k(i) || token(s, i, tok).is_some_and(k)
    }

    /// `\s*`
    fn spaces(s: &str, i: usize, k: Next) -> bool {
        let mut j = i;
        loop {
            if k(j) {
                return true;
            }
            match next_char(s, j) {
                Some(c) if c.is_whitespace() => j += c.len_utf8(),
                _ => return false,
            }
        }
    }

    /// `\s+`
    fn spaces1(s: &str, i: usize, k: Next) -> bool {
        match next_char(s, i) {
            Some(c) if c.is_whitespace() => spaces(s, i + c.len_utf8(), k),
            _ => false,
        }
    }

    fn one_of(s: &str, i: usize, set: &[char], k: Next) -> bool {
        next_char(s, i).is_some_and(|c| set.contains(&c) && k(i + c.len_utf8()))
    }

    /// `(?:[^A-Za-z]|$)`: the unit is not glued to a following ASCII letter.
    fn word_end(s: &str, i: usize, k: Next) -> bool {
        match next_char(s, i) {
            None => k(i),
            Some(c) => !c.is_ascii_alphabetic() && k(i + c.len_utf8()),
        }
    }

    /// Up to 16 characters that stay inside one clause.
    fn subject_span(s: &str, i: usize, k: Next) -> bool {
        let mut j = i;
        for _ in 0..=SUBJECT_SPAN_MAX_CHARS {
            if k(j) {
                return true;
            }
            match next_char(s, j) {
                Some(c) if !SUBJECT_SPAN_STOPS.contains(&c) => j += c.len_utf8(),
                _ => return false,
            }
        }
        false
    }

    /// `(?:以|按|为|采用)\s*`
    fn verb(s: &str, i: usize, k: Next) -> bool {
        piped(s, i, UNIT_VERBS, &|j| spaces(s, j, k))
    }

    /// `单位\s*[：:为]\s*`
    fn unit_label(s: &str, i: usize, k: Next) -> bool {
        token(s, i, UNIT_LABEL).is_some_and(|j| {
            spaces(s, j, &|j| one_of(s, j, &['：', ':', '为'], &|j| spaces(s, j, k)))
        })
    }

    /// `all\s+dimensions?\s+(?:are\s+)?in\s+`
    fn all_dimensions_in(s: &str, i: usize, k: Next) -> bool {
        let after_are = |j: usize| token(s, j, "in").is_some_and(|j| spaces1(s, j, k));
        token(s, i, "all").is_some_and(|j| {
            spaces1(s, j, &|j| {
                token(s, j, "dimension").is_some_and(|j| {
                    opt_token(s, j, "s", &|j| {
                        spaces1(s, j, &|j| {
                            after_are(j)
                                || token(s, j, "are").is_some_and(|j| spaces1(s, j, &after_are))
                        })
                    })
                })
            })
        })
    }

    /// `units?\s*[:=]\s*`
    fn units_field(s: &str, i: usize, k: Next) -> bool {
        token(s, i, "unit").is_some_and(|j| {
            opt_token(s, j, "s", &|j| {
                spaces(s, j, &|j| one_of(s, j, &[':', '='], &|j| spaces(s, j, k)))
            })
        })
    }

    fn declares_at(s: &str, i: usize, u: &UnitSpec) -> bool {
        let end = |j: usize| word_end(s, j, &|_| true);
        if let Some((sym, zh)) = u.short {
            let short = |j: usize, k: Next| any_token(s, j, [sym, zh], k);
            let after_verb = if u.meter_rules {
                // "以m计" / "以米为单位": a bare meter needs an explicit tail ...
                verb(s, i, &|j| short(j, &|j| spaces(s, j, &|j| piped(s, j, METER_TAILS, &|_| true))))
                    // ... or a leading subject such as "其余尺寸均以m".
                    || piped(s, i, SUBJECT_PREFIXES, &|j| {
                        subject_span(s, j, &|j| verb(s, j, &|j| short(j, &end)))
                    })
            } else {
                verb(s, i, &|j| short(j, &end))
            };
            if after_verb || unit_label(s, i, &|j| short(j, &end)) {
                return true;
            }
        }
        all_dimensions_in(s, i, &|j| any_token(s, j, u.english.iter().copied(), &end))
            || (!u.units_field.is_empty()
                && units_field(s, i, &|j| any_token(s, j, u.units_field.iter().copied(), &end)))
    }

    /// Whether `clause` declares unit `u` anywhere.
    pub(super) fn declares(clause: &str, u: &UnitSpec) -> bool {
        clause.char_indices().any(|(i, _)| declares_at(clause, i, u))
    }

    fn any_metric_unit(s: &str, i: usize, k: Next) -> bool {
        any_token(s, i, ["mm", "cm", "dm", "m", UNIT_MM_ZH, UNIT_CM_ZH, UNIT_DM_ZH, UNIT_M_ZH], k)
    }

    /// Byte offset where the first unit predicate ("以cm", "单位：mm", "all dimensions in",
    /// "units:") starts; the text before it is the clause subject.
    pub(super) fn predicate_start(clause: &str) -> Option<usize> {
        let end = |j: usize| word_end(clause, j, &|_| true);
        clause.char_indices().map(|(i, _)| i).find(|&i| {
            unit_label(clause, i, &|j| any_metric_unit(clause, j, &end))
                || verb(clause, i, &|j| any_metric_unit(clause, j, &end))
                || all_dimensions_in(clause, i, &|_| true)
                || units_field(clause, i, &|_| true)
        })
    }

    /// `\d+(?:[.,]\d+)*` starting at `i` (ASCII digits); returns its end offset.
    pub(super) fn number_end(s: &str, i: usize) -> Option<usize> {
        let b = s.as_bytes();
        let digits = |from: usize| from + b.get(from..).map_or(0, |r| r.iter().take_while(|c| c.is_ascii_digit()).count());
        let mut j = digits(i);
        if j == i {
            return None;
        }
        while matches!(b.get(j), Some(b'.' | b',')) && b.get(j + 1).is_some_and(u8::is_ascii_digit) {
            j = digits(j + 1);
        }
        Some(j)
    }

    fn skip_spaces(s: &str, mut i: usize) -> usize {
        while let Some(c) = next_char(s, i).filter(|c| c.is_whitespace()) {
            i += c.len_utf8();
        }
        i
    }

    fn prev_char(s: &str, i: usize) -> Option<char> {
        s.get(..i).and_then(|head| head.chars().next_back())
    }

    fn is_area_unit_boundary(s: &str, after: usize) -> bool {
        match next_char(s, after) {
            None => true,
            Some(c) => !c.is_ascii_alphanumeric() && c != '/',
        }
    }

    /// `<number>\s*(?:m2|m²|㎡)` at `i` with strict left/right token boundaries;
    /// returns `Ok((number_slice, unit_end))` on match or `Err(number_end)` to advance past the
    /// digits in O(N).
    fn area_number(s: &str, i: usize, check_left: bool) -> Result<(&str, usize), Option<usize>> {
        if check_left
            && prev_char(s, i).is_some_and(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.'))
        {
            return Err(None);
        }
        let Some(end) = number_end(s, i) else {
            return Err(None);
        };
        let unit_at = skip_spaces(s, end);
        for u in ["m2", "m²", "㎡"] {
            if let Some(after) = token(s, unit_at, u) {
                if u != "m2" || is_area_unit_boundary(s, after) {
                    return Ok((&s[i..end], after));
                }
            }
        }
        Err(Some(end))
    }

    /// Linear-time claimed-area scan: supports optional label (`面积`, `S`, `A`) with `=`/`:`
    /// and rejects glued identifiers such as `"12 m23"`, `"4 M20"`, `"12 m2/h"`, and `"A12 m²"`.
    /// Returns the claim's start (its label, if any), the number slice and the unit's end.
    pub(super) fn find_claimed_area(s: &str) -> Option<(usize, &str, usize)> {
        let mut i = 0usize;
        while i < s.len() {
            let labelled = prev_char(s, i)
                .is_none_or(|c| !c.is_ascii_alphanumeric())
                .then(|| {
                    super::CLAIMED_AREA_LABEL_PREFIXES.iter().find_map(|label| {
                        let after_label = token(s, i, label)?;
                        let mut j = skip_spaces(s, after_label);
                        let has_space = j > after_label;
                        let has_sep = if let Some(c) =
                            next_char(s, j).filter(|c| matches!(c, '=' | '：' | ':'))
                        {
                            j = skip_spaces(s, j + c.len_utf8());
                            true
                        } else {
                            false
                        };
                        // ASCII labels (`A`, `S`) require a separator or space so identifiers like
                        // `"A12 m²"` are never misread as label `A` + area `12`.
                        if label.is_ascii() && !has_space && !has_sep {
                            return None;
                        }
                        area_number(s, j, false).ok()
                    })
                })
                .flatten();
            if let Some((raw, end)) = labelled {
                return Some((i, raw, end));
            }
            match area_number(s, i, true) {
                Ok((raw, end)) => return Some((i, raw, end)),
                Err(Some(num_end)) if num_end > i => i = num_end,
                Err(_) => {
                    let step = next_char(s, i).map_or(1, char::len_utf8);
                    i += step;
                }
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claimed_area_parser_handles_prefixes_and_separators() {
        assert_eq!(parse_claimed_area_m2("1,200 m²"), Some(1200.0));
        assert_eq!(parse_claimed_area_m2("1,200.50 m²"), Some(1200.5));
        assert_eq!(parse_claimed_area_m2("1.200,5 m²"), Some(1200.5));
        assert_eq!(parse_claimed_area_m2("面积=12,345,678 m2"), Some(12_345_678.0));
        assert_eq!(parse_claimed_area_m2("S: 0,500 ㎡"), Some(0.5));
        assert_eq!(parse_claimed_area_m2("plain text"), None);
        // Negative cases: thread callouts, rates, glued suffixes/prefixes & exponents.
        assert_eq!(parse_claimed_area_m2("4 M20"), None);
        assert_eq!(parse_claimed_area_m2("螺栓 8 M20"), None);
        assert_eq!(parse_claimed_area_m2("12 m23"), None);
        assert_eq!(parse_claimed_area_m2("12 m2x"), None);
        assert_eq!(parse_claimed_area_m2("12 m2/h"), None);
        assert_eq!(parse_claimed_area_m2("2^16"), None);
        assert_eq!(parse_claimed_area_m2("10^12"), None);
        assert_eq!(parse_claimed_area_m2("A-1"), None);
        assert_eq!(parse_claimed_area_m2("M-20"), None);
        assert_eq!(parse_claimed_area_m2("AS 10 m²"), Some(10.0));
        assert_eq!(parse_claimed_area_m2("A12 m²"), None);
        assert_eq!(parse_claimed_area_m2("-12 m²"), None);
        assert_eq!(parse_claimed_area_m2("12m2)。"), Some(12.0));
        assert_eq!(parse_claimed_area_m2("1.200.000 m²"), Some(1_200_000.0));
        assert_eq!(parse_claimed_area_m2("1.200 m²"), Some(1.2));
        // Both marks: the integer part must be grouped, so malformed tokens claim nothing.
        assert_eq!(parse_claimed_area_m2("1234,567.8 m²"), None);
        assert_eq!(parse_claimed_area_m2("01,234.5 m²"), None);
        assert_eq!(parse_claimed_area_m2("1,234.5.6 m²"), None);
        // Linear O(N) guard on a long digit run without a trailing unit.
        let long_digits = "1".repeat(50_000);
        let t0 = std::time::Instant::now();
        assert_eq!(parse_claimed_area_m2(&long_digits), None);
        assert!(t0.elapsed().as_millis() < 200);
    }

    #[test]
    fn exact_claimed_area_and_grouped_decimal_take_whole_tokens() {
        for (s, v) in [
            ("24㎡", 24.0),
            (" 面积：24㎡ ", 24.0),
            ("面积 = 24.5 M²", 24.5),
            ("S=12,345,678 m2", 12_345_678.0),
            ("A: 1.234,5 ㎡", 1234.5),
        ] {
            assert_eq!(parse_exact_claimed_area_m2(s), Some(v), "{s}");
        }
        for s in [
            "约24㎡", "面积::24㎡", "12m2)。", "24㎡ 主卧", "H=24㎡", "A12 m²", "-12 m²",
            "1,234,5㎡", "1.2.3 m2", "12 m2/h", "", "面积",
        ] {
            assert_eq!(parse_exact_claimed_area_m2(s), None, "{s}");
        }
        for (s, v) in [
            ("2700", 2700.0),
            ("2,7", 2.7),
            ("3,000", 3000.0),
            ("1,234.5", 1234.5),
            ("1.234,5", 1234.5),
            ("1.200.000", 1_200_000.0),
            ("3.0", 3.0),
        ] {
            assert_eq!(parse_grouped_decimal(s), Some(v), "{s}");
        }
        for s in ["", "+3", "-3", "1e3", "inf", "NaN", " 3", "3 ", "3.", ".5", "1.2.3", "1,234,5", "1,23,456"] {
            assert_eq!(parse_grouped_decimal(s), None, "{s}");
        }
    }

    #[test]
    fn unit_note_lexer_matches_declaration_grammar() {
        use unit_note::{declares, predicate_start, CM, DM, FT, IN, M, MM};
        assert!(declares("其余尺寸均以cm计", &CM));
        assert!(declares("单位：mm", &MM));
        assert!(declares("All Dimensions are in Millimeters", &MM));
        assert!(declares("UNITS = cm", &CM));
        assert!(declares("尺寸以分米计", &DM));
        assert!(!declares("units: dm", &DM));
        assert!(declares("ALL DIMENSIONS IN IN.", &IN));
        assert!(declares("units: feet", &FT));
        // A bare meter needs an explicit tail or a leading subject.
        assert!(declares("高程以m计", &M));
        assert!(declares("其余尺寸均以m", &M));
        assert!(!declares("以m", &M));
        assert!(!declares("以mm计", &M));
        assert!(!declares("以mmx", &MM));
        assert_eq!(predicate_start("图中高程以m计"), Some("图中高程".len()));
        assert_eq!(predicate_start("ELEV units: m"), Some("ELEV ".len()));
        assert_eq!(predicate_start("plain text"), None);
    }

    #[test]
    fn standard_dim_annotation_tokens_match_iso_and_gb() {
        for tok in ["EQ", "TYP", "REF", "N.T.S", "均分", "等分", "对称", "参考", "见详图", "待定"] {
            assert!(is_standard_dim_annotation_token(tok), "expected token {tok}");
        }
        assert!(!is_standard_dim_annotation_token("1200"));
        assert!(!is_standard_dim_annotation_token("CUSTOM"));
    }

    #[test]
    fn explicit_unit_parser_handles_ascii_and_cjk() {
        assert_eq!(parse_explicit_unit_to_meters(None), Ok(None));
        assert_eq!(parse_explicit_unit_to_meters(Some("auto")), Ok(None));
        assert_eq!(parse_explicit_unit_to_meters(Some("mm")), Ok(Some(0.001)));
        assert_eq!(parse_explicit_unit_to_meters(Some("cm")), Ok(Some(0.01)));
        assert_eq!(parse_explicit_unit_to_meters(Some("m")), Ok(Some(1.0)));
        assert_eq!(parse_explicit_unit_to_meters(Some("in")), Ok(Some(0.0254)));
        assert_eq!(parse_explicit_unit_to_meters(Some("ft")), Ok(Some(0.3048)));
        assert_eq!(parse_explicit_unit_to_meters(Some("毫米")), Ok(Some(0.001)));
        assert_eq!(parse_explicit_unit_to_meters(Some("英寸")), Ok(Some(0.0254)));
        assert_eq!(parse_explicit_unit_to_meters(Some("英尺")), Ok(Some(0.3048)));
        assert!(parse_explicit_unit_to_meters(Some("lightyear")).is_err());
    }

    #[test]
    fn non_planar_ascii_subject_tokens_reject_glued_words() {
        for pos in [
            "ELEV. UNITS: M",
            "ELEVATION UNITS: M",
            "EL. UNITS: M",
            "COORDINATES UNITS: M",
            "STATION UNITS: M",
            "SLOPES UNITS: M",
        ] {
            assert_eq!(
                detect_declared_unit_vote_from_texts([pos], false),
                DeclaredUnitVote::Unspecified,
                "non-planar subject must be excluded from planar vote: {pos:?}"
            );
        }
        // Glued identifiers containing "ELEV", "EL.", "COORD", "STATION", or "SLOPE"
        // must NOT falsely suppress valid global unit declarations.
        for neg in [
            "WORKSTATION: ALL DIMENSIONS IN MM",
            "RELEVANT PANEL. ALL DIMENSIONS IN MM",
            "SUBCOORD ALL DIMENSIONS IN MM",
            "UPSLOPE ALL DIMENSIONS IN MM",
        ] {
            assert!(
                matches!(
                    detect_declared_unit_vote_from_texts([neg], false),
                    DeclaredUnitVote::Verified { code: 4, .. }
                ),
                "glued token must not trigger non-planar exclusion: {neg:?}"
            );
        }
    }
}
