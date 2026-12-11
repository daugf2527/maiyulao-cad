//! Bilingual (ZH + EN) title-block label & boilerplate exclusion helpers.
//!
//! Kept outside the zero-lexicon core kernel (`AGENTS.md` §1) so core title-candidate
//! scoring relies primarily on table/layout structure (`rowspan`/`colspan`, text height
//! rank, band position) and consults this module strictly as a read-only exclusion filter.
//! Contains ZERO industry/drawing-title keywords (e.g. no plan/section/diagram lexicon).

const LABEL_ZH: &[&str] = &[
    "核定", "审定", "审查", "校核", "校对", "设计", "制图", "绘图", "描图", "批准", "复核",
    "专业负责", "项目负责", "设总", "工代", "图号", "图名", "比例", "日期", "阶段", "设计阶段",
    "专业", "工程名称", "项目名称", "设计单位", "建设单位", "施工单位", "业主单位", "监理单位",
    "合同编号", "招标编号", "工程编号", "项目编号", "图幅", "版本", "版次", "页次", "张数",
    "图别", "状态", "编号", "签字", "签名", "姓名", "单位",
];

const LABEL_EN: &[&str] = &[
    "DRAWN", "DRAWN BY", "DESIGNED", "DESIGNED BY", "CHECKED", "CHECKED BY", "APPROVED",
    "APPROVED BY", "REVIEWED", "REVIEWED BY", "VERIFIED", "SCALE", "DATE", "DWG NO",
    "DRAWING NO", "DOC NO", "DOCUMENT NO", "TITLE", "DRAWING TITLE", "PROJECT", "PROJECT NAME",
    "PROJECT NO", "SHEET", "SHEET NO", "SIZE", "DWG SIZE", "REV", "REVISION", "CLIENT", "OWNER",
    "CONTRACT", "CONTRACT NO", "FIRM", "COMPANY", "STATUS", "DISCIPLINE", "UNIT", "UNITS",
    "FILENAME", "FILE NAME", "CAD FILE", "PLOT DATE", "ISSUE", "ISSUED", "SIGN", "SIGNATURE",
    "FSCM NO", "CAGE CODE", "CAGE",
];

const PHASE_OR_STATUS_ZH: &[&str] = &[
    "施工阶段", "施工图阶段", "施工图", "施工详图", "投标阶段", "投标文件", "招标阶段",
    "招标文件", "初步设计", "初设阶段", "可行性研究", "可研阶段", "竣工图", "送审稿",
    "报批稿", "方案阶段", "技术设计",
];

const PHASE_OR_STATUS_EN: &[&str] = &[
    "FOR CONSTRUCTION", "FOR REVIEW", "FOR APPROVAL", "FOR INFORMATION", "FOR TENDER",
    "PRELIMINARY", "AS BUILT", "AS-BUILT", "ISSUED FOR CONSTRUCTION", "ISSUED FOR REVIEW",
    "TENDER STAGE", "BID STAGE", "CONSTRUCTION STAGE", "CONCEPT DESIGN", "FINAL DESIGN",
];

// Exact whole-cell template placeholders (NEVER matched via bare-word `.contains()`,
// so real drawing titles like "PUBLIC ADDRESS SYSTEM DIAGRAM", "IP ADDRESSING PLAN",
// or "NONESSENTIAL VALVE LAYOUT" are never falsely rejected).
const PLACEHOLDER_EXACT_EN: &[&str] = &[
    "FIRM NAME",
    "FIRM NAME AND ADDRESS",
    "COMPANY NAME",
    "COMPANY NAME AND ADDRESS",
    "PROJECT NAME",
    "PROJECT NAME AND ADDRESS",
    "CLIENT NAME",
    "CLIENT NAME AND ADDRESS",
    "ADDRESS",
    "INSERT TITLE",
    "INSERT TITLE HERE",
    "DRAWING TITLE",
    "DRAWING TITLE HERE",
    "ENTER TITLE",
    "ENTER TITLE HERE",
    "ENTER DRAWING TITLE",
    "TITLE HERE",
    "TBD",
    "TBA",
    "N/A",
    "NA",
    "NONE",
    "NULL",
    "XXX",
    "XXXX",
    "XXXXX",
];

// Multi-word template boilerplate phrases safe for substring check inside compound cells.
const PLACEHOLDER_PHRASE_EN: &[&str] = &[
    "FIRM NAME AND ADDRESS",
    "COMPANY NAME AND ADDRESS",
    "PROJECT NAME AND ADDRESS",
    "CLIENT NAME AND ADDRESS",
    "INSERT TITLE HERE",
    "DRAWING TITLE HERE",
    "ENTER TITLE HERE",
    "ENTER DRAWING TITLE",
    "CLICK TO EDIT",
];

const ORG_SUFFIX_ZH: &[&str] = &[
    "有限公司", "有限责任公司", "集团有限公司", "股份公司", "工程局", "设计研究院",
    "设计院", "勘测设计", "咨询公司", "监理公司", "建设集团", "建筑工程总公司",
];

const ORG_SUFFIX_EN: &[&str] = &[
    "INC.", "LTD.", "LLC", "CORP.", "CORPORATION", "ENGINEERING CO", "CONSULTING CO",
    "ARCHITECTS", "CONSULTANTS", "GMBH", "S.A.", "B.V.", "PTY LTD", "PTE LTD",
];

const META_PREFIX_ZH: &[&str] = &[
    "招标编号", "合同编号", "工程编号", "项目编号", "图号", "比例", "日期", "版本",
    "页次", "阶段", "专业", "文件名", "资质证书",
];

const META_PREFIX_EN: &[&str] = &[
    "CONTRACT NO", "TENDER NO", "DOC NO", "DOCUMENT NO", "DWG NO", "DRAWING NO",
    "PROJECT NO", "FILE NAME", "FILENAME", "SCALE", "DATE", "SHEET", "REV", "REVISION",
    "SIZE", "DWG SIZE", "FSCM NO", "CAGE CODE",
];

fn compact_zh(s: &str) -> String {
    s.chars()
        .filter(|c| !c.is_whitespace() && !matches!(c, ':' | '：' | ';' | '；' | '.' | '·' | '-'))
        .collect()
}

fn norm_en(s: &str) -> String {
    s.trim()
        .trim_end_matches([':', '：', ';', '；', '.'])
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_uppercase()
}

/// True when the titleblock lexicon ablation switch is active
/// (`MAIYULAO_DISABLE_DOMAIN_LEXICONS=1` or legacy alias `MAIYULAO_NO_TITLEBLOCK_LEXICON=1`).
pub fn lexicon_ablation_enabled() -> bool {
    for var in [
        "MAIYULAO_DISABLE_DOMAIN_LEXICONS",
        "MAIYULAO_NO_TITLEBLOCK_LEXICON",
    ] {
        if std::env::var(var)
            .map(|v| matches!(v.trim(), "1" | "true" | "TRUE" | "yes"))
            .unwrap_or(false)
        {
            return true;
        }
    }
    false
}

fn norm_unicode_upper(s: &str) -> String {
    s.trim()
        .trim_end_matches([':', '：', ';', '；', '.'])
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_uppercase()
}

/// Canonical multilingual (GB ZH / ANSI-ISO EN / DIN DE / JIS JA / KS KO) title-block field label
/// table (kept strictly in the domain layer, outside the zero-lexicon core kernel).
/// Returns `Some((canonical_key, is_date_field))` on exact whole-label match (never matches
/// `"设计"` inside `"设计单位"`). Respects `MAIYULAO_DISABLE_DOMAIN_LEXICONS=1` for ablation testing.
pub fn match_canonical_tb_label(raw: &str) -> Option<(&'static str, bool)> {
    if lexicon_ablation_enabled() {
        return None;
    }
    const CANON_ZH: &[&str] = &[
        "工程名称", "项目名称", "设计单位", "建设单位", "施工单位", "监理单位", "业主单位",
        "合同编号", "招标编号", "核定", "审定", "审定人", "审查", "校核", "设计", "制图",
        "比例", "日期", "图号", "图名", "阶段", "专业",
    ];
    const CANON_EN: &[&str] = &[
        "DRAWING TITLE",
        "DOCUMENT NO",
        "DRAWING NO",
        "REVISION",
        "DESIGNED BY",
        "DESIGNED",
        "APPROVED BY",
        "APPROVED",
        "CHECKED BY",
        "CHECKED",
        "DRAWN BY",
        "DRAWN",
        "PROJECT NAME",
        "PROJECT",
        "DWG NO",
        "DOC NO",
        "SHEET NO",
        "TITLE",
        "SCALE",
        "SHEET",
        "DATE",
        "SIZE",
        "REV",
    ];
    // DIN (German) -> canonical keys
    const CANON_DE: &[(&str, &str, bool)] = &[
        ("ZEICHNUNGS-NR", "DRAWING NO", false),
        ("ZEICHNUNGSNR", "DRAWING NO", false),
        ("ZEICHNUNGSNUMMER", "DRAWING NO", false),
        ("ZEICHN-NR", "DRAWING NO", false),
        ("ZEICHN NR", "DRAWING NO", false),
        ("BLATT-NR", "DRAWING NO", false),
        ("DOKUMENT-NR", "DRAWING NO", false),
        ("MASSSTAB", "SCALE", false),
        ("MASSTAB", "SCALE", false),
        ("DATUM", "DATE", true),
        ("ERSTELLT AM", "DATE", true),
        ("AUSGABEDATUM", "DATE", true),
        ("BENENNUNG", "DRAWING TITLE", false),
        ("ZEICHNUNGSTITEL", "DRAWING TITLE", false),
        ("BEZEICHNUNG", "DRAWING TITLE", false),
        ("TITEL", "DRAWING TITLE", false),
        ("GEZEICHNET", "DRAWN", false),
        ("BEARBEITET", "DRAWN", false),
        ("GEPRÜFT", "CHECKED", false),
        ("GEPRUEFT", "CHECKED", false),
        ("FREIGEGEBEN", "APPROVED", false),
        ("GENEHMIGT", "APPROVED", false),
        ("PROJEKT", "PROJECT", false),
        ("BAUVORHABEN", "PROJECT", false),
        ("FIRMA", "COMPANY", false),
        ("ÄNDERUNG", "REVISION", false),
        ("BLATT", "SHEET", false),
    ];
    // JIS (Japanese) & KS (Korean) -> canonical keys (matched after compacting whitespace/punctuation)
    const CANON_CJK_I18N: &[(&str, &str, bool)] = &[
        // JIS Japanese
        ("図番", "DRAWING NO", false),
        ("図面番号", "DRAWING NO", false),
        ("整理番号", "DRAWING NO", false),
        ("管理番号", "DRAWING NO", false),
        ("縮尺", "SCALE", false),
        ("尺度", "SCALE", false),
        ("日付", "DATE", true),
        ("年月日", "DATE", true),
        ("作成日", "DATE", true),
        ("作図日", "DATE", true),
        ("図名", "DRAWING TITLE", false),
        ("図面名称", "DRAWING TITLE", false),
        ("図面名", "DRAWING TITLE", false),
        ("名称", "DRAWING TITLE", false),
        ("件名", "DRAWING TITLE", false),
        ("設計", "DESIGNED", false),
        ("製図", "DRAWN", false),
        ("作図", "DRAWN", false),
        ("照査", "CHECKED", false),
        ("検図", "CHECKED", false),
        ("承認", "APPROVED", false),
        ("工事名", "PROJECT", false),
        ("工事名称", "PROJECT", false),
        // KS Korean
        ("도면번호", "DRAWING NO", false),
        ("도번", "DRAWING NO", false),
        ("축척", "SCALE", false),
        ("날짜", "DATE", true),
        ("일자", "DATE", true),
        ("작성일", "DATE", true),
        ("도면명", "DRAWING TITLE", false),
        ("도면제목", "DRAWING TITLE", false),
        ("설계", "DESIGNED", false),
        ("작도", "DRAWN", false),
        ("제도", "DRAWN", false),
        ("검토", "CHECKED", false),
        ("승인", "APPROVED", false),
        ("공사명", "PROJECT", false),
        ("사업명", "PROJECT", false),
    ];
    let ck = compact_zh(raw);
    for &kl in CANON_ZH {
        if ck == kl {
            return Some((kl, kl == "日期"));
        }
    }
    for &(lbl, canon, is_dt) in CANON_CJK_I18N {
        if ck == lbl {
            return Some((canon, is_dt));
        }
    }
    let en = norm_en(raw).replace('.', "");
    for &kl in CANON_EN {
        if en == kl {
            return Some((kl, kl == "DATE"));
        }
    }
    // Unicode uppercase converts German `ß` -> `SS` (e.g. `Maßstab` -> `MASSSTAB`)
    let de = norm_unicode_upper(raw).replace('.', "");
    for &(lbl, canon, is_dt) in CANON_DE {
        if de == lbl {
            return Some((canon, is_dt));
        }
    }
    None
}

/// True when `raw` is a pure title-block field/sign-off label cell (GB / ANSI / DIN / JIS / KS).
pub fn is_titleblock_label(raw: &str) -> bool {
    if lexicon_ablation_enabled() {
        return false;
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return false;
    }
    if match_canonical_tb_label(trimmed).is_some() {
        return true;
    }
    let zh = compact_zh(trimmed);
    if LABEL_ZH.contains(&zh.as_str()) {
        return true;
    }
    let en = norm_en(trimmed).replace('.', "");
    LABEL_EN.contains(&en.as_str())
}

/// True when `raw` is an explicit title label (`图名` / `TITLE` / `DRAWING TITLE` / `BENENNUNG` / `図面名称` / `도면명`).
pub fn is_explicit_title_label(raw: &str) -> bool {
    if match_canonical_tb_label(raw)
        .is_some_and(|(canon, _)| matches!(canon, "图名" | "DRAWING TITLE" | "TITLE"))
    {
        return true;
    }
    let zh = compact_zh(raw);
    if matches!(zh.as_str(), "图名" | "图纸名称") {
        return true;
    }
    let en = norm_en(raw).replace('.', "");
    matches!(en.as_str(), "TITLE" | "DRAWING TITLE" | "SHEET TITLE")
}

fn has_en_token_phrase(haystack: &str, phrase: &str) -> bool {
    let mut start = 0usize;
    while let Some(rel) = haystack[start..].find(phrase) {
        let idx = start + rel;
        let end = idx + phrase.len();
        let before_ok = idx == 0
            || !haystack[..idx]
                .chars()
                .next_back()
                .is_some_and(|c| c.is_ascii_alphanumeric());
        let after_ok = end == haystack.len()
            || !haystack[end..]
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_alphanumeric());
        if before_ok && after_ok {
            return true;
        }
        start = idx + 1;
    }
    false
}

/// True when `raw` is a sheet-count boilerplate (`共 2 张 第 1 张`, `SHEET 1 OF 3`, etc.),
/// design-phase label, organization name, template placeholder, or prefixed metadata code.
pub fn is_titleblock_boilerplate(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return true;
    }
    let zh = compact_zh(trimmed);
    let zh_inner = zh.trim_matches(|c| matches!(c, '(' | ')' | '（' | '）' | '[' | ']' | '【' | '】'));
    let en = norm_en(trimmed);
    let en_nodot = en.replace('.', "");
    let en_inner = en_nodot.trim_matches(|c| matches!(c, '(' | ')' | '[' | ']')).trim();

    // 1. Sheet/page counter boilerplate (ZH & EN)
    let is_zh_sheet_counter = (zh_inner.starts_with('共') || zh_inner.starts_with('第'))
        && (zh_inner.contains('张') || zh_inner.contains('页'))
        && zh_inner.chars().count() <= 16;
    let is_en_sheet_counter = (en_inner.starts_with("SHEET ") || en_inner.starts_with("PAGE "))
        && en_inner.contains(" OF ")
        && en_inner.len() <= 24;
    if is_zh_sheet_counter || is_en_sheet_counter {
        return true;
    }

    // 2. Design phase / drawing status stamps (ZH & EN)
    if PHASE_OR_STATUS_ZH.contains(&zh_inner) || PHASE_OR_STATUS_EN.contains(&en_inner) {
        return true;
    }

    // 3. Unfilled template placeholders (exact whole-cell or unambiguous multi-word phrase ONLY)
    if PLACEHOLDER_EXACT_EN.contains(&en_inner)
        || PLACEHOLDER_PHRASE_EN.iter().any(|&p| en_inner.contains(p))
    {
        return true;
    }

    // 4. Organization / company names
    if ORG_SUFFIX_ZH.iter().any(|&suf| zh_inner.ends_with(suf) || zh_inner.contains(suf))
        || ORG_SUFFIX_EN.iter().any(|&suf| has_en_token_phrase(&en, suf))
    {
        return true;
    }

    // 5. Prefixed metadata cells ("合同编号: ...", "CONTRACT NO: ...")
    if META_PREFIX_ZH.iter().any(|&pre| zh_inner.starts_with(pre))
        || META_PREFIX_EN.iter().any(|&pre| {
            en_inner == pre
                || en_inner.starts_with(&format!("{pre} "))
                || en_inner.starts_with(&format!("{pre}:"))
        })
    {
        return true;
    }

    // 6. Standard copyright / do-not-scale disclaimers
    if en_inner.contains("DO NOT SCALE")
        || en_inner.contains("ALL DIMENSIONS")
        || en_inner.contains("COPYRIGHT")
        || en_inner.contains("CONFIDENTIAL")
    {
        return true;
    }

    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_bilingual_titleblock_labels_and_boilerplate() {
        assert!(is_titleblock_label("校 核"));
        assert!(is_titleblock_label("审 查:"));
        assert!(is_titleblock_label("DRAWN BY"));
        assert!(is_titleblock_label("DWG. NO."));
        assert!(!is_titleblock_label("尾水系统一期通风平面布置图"));
        assert!(!is_titleblock_label("GROUND FLOOR ARCHITECTURAL PLAN"));

        assert!(is_titleblock_boilerplate("共 3 张 第 1 张"));
        assert!(is_titleblock_boilerplate("SHEET 1 OF 4"));
        assert!(is_titleblock_boilerplate("施 工 阶 段"));
        assert!(is_titleblock_boilerplate("Firm Name and Address"));
        assert!(is_titleblock_boilerplate("Project Name and Address"));
        assert!(is_titleblock_boilerplate("FOR CONSTRUCTION"));
        assert!(is_titleblock_boilerplate("ACME ENGINEERING CO. LTD."));
        assert!(is_titleblock_boilerplate("合同编号：0295002022010303090"));
        assert!(is_titleblock_boilerplate("NONE"));
        assert!(is_titleblock_boilerplate("N/A"));
        assert!(is_titleblock_boilerplate("TBD"));
        assert!(!is_titleblock_boilerplate("尾水主洞典型断面开挖分层示意图"));
        assert!(!is_titleblock_boilerplate("MAIN POWERHOUSE TURBINE HALL SECTION"));
        // Anti-regression: generic words inside real English drawing titles MUST NOT be rejected
        assert!(!is_titleblock_boilerplate("PUBLIC ADDRESS SYSTEM DIAGRAM"));
        assert!(!is_titleblock_boilerplate("IP ADDRESSING PLAN"));
        assert!(!is_titleblock_boilerplate("NONESSENTIAL VALVE LAYOUT"));
        assert!(!is_titleblock_boilerplate("STEEL SHEET ROOF OF WAREHOUSE"));
        assert!(!is_titleblock_boilerplate("ROOF"));
        assert!(!is_titleblock_boilerplate("SITE"));
        assert!(!is_titleblock_boilerplate("INDEX"));
    }
}
