//! Format-standard dimensional unit parsers (`DIMPOST` & whole-drawing unit-note voting).
//!
//! Isolated from `lib.rs` as the single audited kernel module permitted to carry
//! bilingual engineering length-unit format tokens (`mm`/`毫米`, `cm`/`厘米`, `m`/`米`,
//! `in`/`ft`, and standard GB/ISO scope clauses such as elevation/station exemptions).

use regex::Regex;
use std::sync::OnceLock;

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
    static CM_RE: OnceLock<Option<Regex>> = OnceLock::new();
    static MM_RE: OnceLock<Option<Regex>> = OnceLock::new();
    static DM_RE: OnceLock<Option<Regex>> = OnceLock::new();
    static M_RE: OnceLock<Option<Regex>> = OnceLock::new();
    static IN_RE: OnceLock<Option<Regex>> = OnceLock::new();
    static FT_RE: OnceLock<Option<Regex>> = OnceLock::new();
    static PRED_RE: OnceLock<Option<Regex>> = OnceLock::new();

    // Order matters: match mm / cm / dm before single-letter `m`, with explicit boundary checks.
    let mm_re = MM_RE.get_or_init(|| {
        Regex::new(r"(?i)(?:(?:(?:其余|其它|其他|平面尺寸|结构尺寸|建筑尺寸|图中尺寸|本图尺寸|全图尺寸|尺寸|均|皆|都|按|采用)[^\n。；;，,]{0,16})?(?:以|按|为|采用)\s*(?:mm|毫米)\s*(?:计|为单位|作单位|标注|[^A-Za-z]|$)|单位\s*[：:为]\s*(?:mm|毫米)(?:[^A-Za-z]|$)|all\s+dimensions?\s+(?:are\s+)?in\s+(?:mm|millimeters?)(?:[^A-Za-z]|$)|units?\s*[:=]\s*(?:mm|millimeters?)(?:[^A-Za-z]|$))").ok()
    });
    let cm_re = CM_RE.get_or_init(|| {
        Regex::new(r"(?i)(?:(?:(?:其余|其它|其他|平面尺寸|结构尺寸|建筑尺寸|图中尺寸|本图尺寸|全图尺寸|尺寸|均|皆|都|按|采用)[^\n。；;，,]{0,16})?(?:以|按|为|采用)\s*(?:cm|厘米)\s*(?:计|为单位|作单位|标注|[^A-Za-z]|$)|单位\s*[：:为]\s*(?:cm|厘米)(?:[^A-Za-z]|$)|all\s+dimensions?\s+(?:are\s+)?in\s+(?:cm|centimeters?)(?:[^A-Za-z]|$)|units?\s*[:=]\s*(?:cm|centimeters?)(?:[^A-Za-z]|$))").ok()
    });
    let dm_re = DM_RE.get_or_init(|| {
        Regex::new(r"(?i)(?:(?:(?:其余|其它|其他|平面尺寸|结构尺寸|建筑尺寸|图中尺寸|本图尺寸|全图尺寸|尺寸|均|皆|都|按|采用)[^\n。；;，,]{0,16})?(?:以|按|为|采用)\s*(?:dm|分米)\s*(?:计|为单位|作单位|标注|[^A-Za-z]|$)|单位\s*[：:为]\s*(?:dm|分米)(?:[^A-Za-z]|$)|all\s+dimensions?\s+(?:are\s+)?in\s+(?:dm|decimeters?)(?:[^A-Za-z]|$))").ok()
    });
    let m_re = M_RE.get_or_init(|| {
        Regex::new(r"(?i)(?:(?:(?:其余|其它|其他|平面尺寸|结构尺寸|建筑尺寸|图中尺寸|本图尺寸|全图尺寸|尺寸|均|皆|都|按|采用)[^\n。；;，,]{0,16})?(?:以|按|为|采用)\s*(?:m|米)\s*(?:计|为单位|作单位|标注)|(?:其余|其它|其他|平面尺寸|结构尺寸|建筑尺寸|图中尺寸|本图尺寸|全图尺寸|尺寸|均|皆|都|按|采用)[^\n。；;，,]{0,16}(?:以|按|为|采用)\s*(?:m|米)(?:[^A-Za-z]|$)|单位\s*[：:为]\s*(?:m|米)(?:[^A-Za-z]|$)|all\s+dimensions?\s+(?:are\s+)?in\s+(?:m|meters?)(?:[^A-Za-z]|$)|units?\s*[:=]\s*(?:m|meters?)(?:[^A-Za-z]|$))").ok()
    });
    let in_re = IN_RE.get_or_init(|| {
        Regex::new(r"(?i)(?:all\s+dimensions?\s+(?:are\s+)?in\s+(?:in\.?|inch(?:es)?)(?:[^A-Za-z]|$)|units?\s*[:=]\s*inch(?:es)?(?:[^A-Za-z]|$))").ok()
    });
    let ft_re = FT_RE.get_or_init(|| {
        Regex::new(r"(?i)(?:all\s+dimensions?\s+(?:are\s+)?in\s+(?:ft\.?|feet)(?:[^A-Za-z]|$)|units?\s*[:=]\s*feet(?:[^A-Za-z]|$))").ok()
    });
    let pred_re = PRED_RE.get_or_init(|| {
        Regex::new(r"(?i)(?:单位\s*[：:为]\s*(?:mm|cm|dm|m|毫米|厘米|分米|米)(?:[^A-Za-z]|$)|(?:以|按|为|采用)\s*(?:mm|cm|dm|m|毫米|厘米|分米|米)(?:[^A-Za-z]|$)|all\s+dimensions?\s+(?:are\s+)?in\s+|units?\s*[:=]\s*)").ok()
    });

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
        let subj_raw = pred_re
            .as_ref()
            .and_then(|r| r.find(cl))
            .map(|m| cl[..m.start()].trim())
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
            || up.contains("ELEV")
            || up.contains("EL.")
            || up.contains("COORD")
            || up.contains("STATION")
            || up.contains("SLOPE");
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
        if mm_re.as_ref().is_some_and(|r| r.is_match(cl)) {
            return Some((4, "millimeters", 1e-3, 1e-6));
        }
        if cm_re.as_ref().is_some_and(|r| r.is_match(cl)) {
            return Some((5, "centimeters", 1e-2, 1e-4));
        }
        if dm_re.as_ref().is_some_and(|r| r.is_match(cl)) {
            return Some((14, "decimeters", 1e-1, 1e-2));
        }
        if in_re.as_ref().is_some_and(|r| r.is_match(cl)) {
            return Some((1, "inches", 0.0254, 0.0254 * 0.0254));
        }
        if ft_re.as_ref().is_some_and(|r| r.is_match(cl)) {
            return Some((2, "feet", 0.3048, 0.3048 * 0.3048));
        }
        if m_re.as_ref().is_some_and(|r| r.is_match(cl)) {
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
                        pos > 0
                            && pred_re
                                .as_ref()
                                .is_some_and(|r| r.is_match(&raw_cl[..pos]))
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
    static AREA_RE: OnceLock<Option<Regex>> = OnceLock::new();
    let re = AREA_RE
        .get_or_init(|| {
            let pat = format!(
                r"(?i)(?:{})\s*[=：:]?\s*(\d+(?:[.,]\d+)*)\s*(?:m2|m²|㎡)|(\d+(?:[.,]\d+)*)\s*(?:m2|m²|㎡)",
                CLAIMED_AREA_LABEL_PREFIXES.join("|")
            );
            Regex::new(&pat).ok()
        })
        .as_ref()?;
    let caps = re.captures(s)?;
    let raw = caps.get(1).or_else(|| caps.get(2))?.as_str();
    let normalized = match (raw.rfind(','), raw.rfind('.')) {
        (Some(c_pos), Some(d_pos)) => {
            if c_pos > d_pos {
                raw.replace('.', "").replace(',', ".")
            } else {
                raw.replace(',', "")
            }
        }
        (Some(_), None) => {
            let parts: Vec<&str> = raw.split(',').collect();
            let is_thousands = parts.len() >= 2
                && (1..=3).contains(&parts[0].len())
                && !parts[0].starts_with('0')
                && parts[0].bytes().all(|b| b.is_ascii_digit())
                && parts[1..]
                    .iter()
                    .all(|g| g.len() == 3 && g.bytes().all(|b| b.is_ascii_digit()));
            if is_thousands {
                raw.replace(',', "")
            } else {
                raw.replace(',', ".")
            }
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
}
