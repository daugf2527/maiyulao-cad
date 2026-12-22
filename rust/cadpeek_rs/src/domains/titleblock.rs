//! Bilingual (ZH + EN) title-block label & boilerplate exclusion helpers.
//!
//! Kept outside the zero-lexicon core kernel (`AGENTS.md` §1) so core title-candidate
//! scoring relies primarily on table/layout structure (`rowspan`/`colspan`, text height
//! rank, band position) and consults this module strictly as a read-only exclusion filter.
//! Contains ZERO industry/drawing-title keywords (e.g. no plan/section/diagram lexicon).

const LABEL_ZH: &[&str] = &[
    "核定", "审定", "审查", "校核", "校对", "设计", "制图", "绘图", "描图", "批准", "复核",
    "专业负责", "项目负责", "设总", "工代", "图号", "图名", "图纸名称", "比例", "日期", "阶段", "设计阶段",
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
    const CANON_ZH: &[&str] = &[
        "工程名称", "项目名称", "设计单位", "建设单位", "施工单位", "监理单位", "业主单位",
        "合同编号", "招标编号", "核定", "审定", "审定人", "审查", "校核", "设计", "制图",
        "比例", "日期", "图号", "图名", "图纸名称", "阶段", "专业",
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

/// Whole-cell aliases for a selected linework title block (#55). Let
/// canonical labels and custom rule packs win before trying these aliases.
pub(crate) fn match_grid_tb_label(raw: &str) -> Option<(&'static str, bool)> {
    match_canonical_tb_label(raw).or_else(|| match norm_unicode_upper(raw).as_str() {
        "REVISION NO" => Some(("REVISION", false)),
        "SHEET SIZE" => Some(("SIZE", false)),
        _ => None,
    })
}

/// True when `raw` is a pure title-block field/sign-off label cell (GB / ANSI / DIN / JIS / KS).
pub fn is_titleblock_label(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return false;
    }
    if match_canonical_tb_label(trimmed).is_some() {
        crate::rule_telemetry::record_hit("titleblock.label_canonical");
        return true;
    }
    let zh = compact_zh(trimmed);
    if LABEL_ZH.contains(&zh.as_str()) {
        crate::rule_telemetry::record_hit("titleblock.label_zh");
        return true;
    }
    let en = norm_en(trimmed).replace('.', "");
    let hit = LABEL_EN.contains(&en.as_str());
    if hit {
        crate::rule_telemetry::record_hit("titleblock.label_en");
    }
    hit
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

/// Classify title-block boilerplate into a specific rejection reason code (`#4.11`, `#4.20`):
/// - `"empty"`
/// - `"sheet_count_boilerplate"` (`共 2 张 第 1 张`, `SHEET 1 OF 3`, etc.)
/// - `"phase_stamp"` (design phase / drawing status stamps)
/// - `"placeholder"` (unfilled template placeholders)
/// - `"org_name"` (organization / company names — ZH requires suffix at end of string, never substring)
/// - `"meta_prefix"` (prefixed metadata codes like `合同编号: ...`)
/// - `"disclaimer"` (copyright / do-not-scale disclaimers)
pub fn titleblock_boilerplate_reason(raw: &str) -> Option<&'static str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Some("empty");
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
        return Some("sheet_count_boilerplate");
    }

    // 2. Design phase / drawing status stamps (ZH & EN)
    if PHASE_OR_STATUS_ZH.contains(&zh_inner) || PHASE_OR_STATUS_EN.contains(&en_inner) {
        return Some("phase_stamp");
    }

    // 3. Unfilled template placeholders (exact whole-cell or unambiguous multi-word phrase ONLY)
    if PLACEHOLDER_EXACT_EN.contains(&en_inner)
        || PLACEHOLDER_PHRASE_EN.iter().any(|&p| en_inner.contains(p))
    {
        return Some("placeholder");
    }

    // 4. Organization / company names — ZH must END with org suffix (never substring `.contains`,
    //    so real drawing titles like "某某设计研究院科研楼一层平面图" are preserved, #4.11).
    if ORG_SUFFIX_ZH.iter().any(|&suf| zh_inner.ends_with(suf))
        || ORG_SUFFIX_EN.iter().any(|&suf| has_en_token_phrase(&en, suf))
    {
        return Some("org_name");
    }

    // 5. Prefixed metadata cells ("合同编号: ...", "CONTRACT NO: ...")
    if META_PREFIX_ZH.iter().any(|&pre| zh_inner.starts_with(pre))
        || META_PREFIX_EN.iter().any(|&pre| {
            en_inner == pre
                || en_inner.starts_with(&format!("{pre} "))
                || en_inner.starts_with(&format!("{pre}:"))
        })
    {
        return Some("meta_prefix");
    }

    // 6. Standard copyright / do-not-scale disclaimers
    if en_inner.contains("DO NOT SCALE")
        || en_inner.contains("ALL DIMENSIONS")
        || en_inner.contains("COPYRIGHT")
        || en_inner.contains("CONFIDENTIAL")
    {
        return Some("disclaimer");
    }

    None
}

/// True when `raw` is a sheet-count boilerplate (`共 2 张 第 1 张`, `SHEET 1 OF 3`, etc.),
/// design-phase label, organization name, template placeholder, or prefixed metadata code.
pub fn is_titleblock_boilerplate(raw: &str) -> bool {
    titleblock_boilerplate_reason(raw).is_some()
}

/// Domain-layer ATTRIB/ATTDEF tag & prompt lexicon classifier (GB ZH / ANSI-ISO EN / DIN DE / JIS JA / KS KO).
/// Strictly gated behind `lexicon_ablation_enabled()` (`MAIYULAO_DISABLE_DOMAIN_LEXICONS=1`) (`P1-11`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttribLexiconSlot {
    DrawingTitle,
    DrawingNo,
    Project,
    Company,
    Scale,
    Date,
    Revision,
    AuthorRole,
    AddressOrContact,
    RevisionLog,
    Other,
}

fn tokenize_schema_key_upper(s: &str) -> Vec<String> {
    s.split(|c: char| !c.is_alphanumeric())
        .filter(|tok| !tok.is_empty())
        .map(|tok| tok.to_uppercase())
        .collect()
}

pub fn classify_attrib_slot_lexicon(tag: &str, prompt: &str) -> AttribLexiconSlot {
    let tag_toks = tokenize_schema_key_upper(tag);
    let prompt_toks = tokenize_schema_key_upper(prompt);
    let all_toks: Vec<&str> = tag_toks
        .iter()
        .chain(prompt_toks.iter())
        .map(String::as_str)
        .collect();
    let tag_up = tag.trim().to_uppercase();
    let prompt_up = prompt.trim().to_uppercase();
    let has_tok = |want: &str| all_toks.contains(&want);
    let has_tok_prefix = |pre: &str| all_toks.iter().any(|t| t.starts_with(pre));
    let ck_tag = compact_zh(tag);
    let ck_prompt = compact_zh(prompt);

    // 1. Address / contact metadata -> NEVER DrawingTitle
    if has_tok("CITY")
        || has_tok("STATE")
        || has_tok("PROV")
        || has_tok("PROVINCE")
        || has_tok("ZIP")
        || has_tok("POSTAL")
        || has_tok("STREET")
        || has_tok("ADDR")
        || has_tok("ADDRESS")
        || has_tok("ADRESSE")
        || has_tok("STRASSE")
        || has_tok("PHONE")
        || has_tok("TEL")
        || has_tok("FAX")
        || has_tok("EMAIL")
        || has_tok("WEB")
        || has_tok("URL")
        || has_tok("COUNTRY")
        || tag.contains("地址")
        || prompt.contains("地址")
        || tag.contains("住所")
        || tag.contains("주소")
    {
        return AttribLexiconSlot::AddressOrContact;
    }

    // 2. Revision table log entries (e.g. REV1_DESC, REV_DATE_1)
    let is_rev_log = (has_tok_prefix("REV") || has_tok("ISSUE"))
        && (has_tok("DESC")
            || has_tok("DESCRIPTION")
            || has_tok("REMARK")
            || has_tok("REMARKS")
            || has_tok("BY")
            || has_tok("DATE"));
    if is_rev_log {
        return AttribLexiconSlot::RevisionLog;
    }

    // 3. Project name (GB / EN / DIN / JIS / KS) — exact token match; explicitly exclude PROJECTION/PROJECTOR (#4.18)
    let is_projection_tag = has_tok("PROJECTION") || has_tok("PROJECTOR");
    if !is_projection_tag
        && (has_tok("PROJECT")
            || has_tok("PROJ")
            || has_tok("PRJ")
            || has_tok("PROJNAME")
            || has_tok("PROJECTNAME")
            || has_tok("JOB")
            || has_tok("PROJEKT")
            || has_tok("BAUVORHABEN")
            || ck_tag.contains("工程名称")
            || ck_tag.contains("项目名称")
            || ck_prompt.contains("工程名称")
            || ck_prompt.contains("项目名称")
            || ck_tag.contains("工事名")
            || ck_prompt.contains("工事名")
            || ck_tag.contains("공사명")
            || ck_tag.contains("사업명")
            || ck_prompt.contains("공사명"))
    {
        if has_tok("NO") || has_tok("NUM") || has_tok("NUMBER") || has_tok("NR") || tag_up.ends_with("NO") {
            return AttribLexiconSlot::Other;
        }
        return AttribLexiconSlot::Project;
    }

    // 4. Company / Client / Firm
    if has_tok("COMPANY")
        || has_tok("FIRM")
        || has_tok("FIRMA")
        || has_tok("CLIENT")
        || has_tok("OWNER")
        || has_tok("ARCHITECT")
        || has_tok("DESIGNER")
        || ck_tag.contains("设计单位")
        || ck_tag.contains("建设单位")
        || ck_prompt.contains("设计单位")
        || ck_tag.contains("会社名")
        || ck_tag.contains("회사명")
    {
        return AttribLexiconSlot::Company;
    }

    // 5. Drawing number / Sheet number (GB / EN / DIN / JIS / KS)
    if ((has_tok("DWG") || has_tok("DRAWING") || has_tok("SHEET") || has_tok("DOC") || has_tok("DOCUMENT"))
        && (has_tok("NO") || has_tok("NUM") || has_tok("NUMBER")))
        || matches!(
            tag_up.as_str(),
            "DWGNO"
                | "DWG_NO"
                | "DRAWINGNO"
                | "DRAWING_NO"
                | "SHEETNO"
                | "SHEET_NO"
                | "SH_NO"
                | "DOCNO"
                | "DOC_NO"
                | "ZEICHNUNGSNR"
                | "ZEICHNUNGS_NR"
                | "ZEICHNUNGSNUMMER"
                | "BLATTNR"
                | "DOKUMENTNR"
        )
        || has_tok("ZEICHNUNGSNR")
        || has_tok("ZEICHNUNGSNUMMER")
        || ck_tag.contains("图号")
        || ck_prompt.contains("图号")
        || ck_tag.contains("図番")
        || ck_tag.contains("図面番号")
        || ck_prompt.contains("図番")
        || ck_tag.contains("도면번호")
        || ck_tag.contains("도번")
        || ck_prompt.contains("도면번호")
    {
        return AttribLexiconSlot::DrawingNo;
    }

    // 6. Drawing Title / Sheet Content (GB / EN / DIN / JIS / KS)
    if tag_up.starts_with("SHEET_CONTENT")
        || tag_up.starts_with("SHEETCONTENT")
        || tag_up.starts_with("DWG_TITLE")
        || tag_up.starts_with("DRAWING_TITLE")
        || tag_up.starts_with("SHEET_TITLE")
        || tag_up.starts_with("TITLE")
        || tag_up == "CONTENT"
        || tag_up == "CONTENT1"
        || tag_up == "CONTENT2"
        || has_tok("BENENNUNG")
        || has_tok("ZEICHNUNGSTITEL")
        || has_tok("BEZEICHNUNG")
        || has_tok("TITEL")
        || (has_tok("SHEET") && (has_tok("CONTENT") || has_tok("TITLE")))
        || (has_tok("DRAWING") && (has_tok("TITLE") || has_tok("NAME")))
        || (has_tok("DWG") && (has_tok("TITLE") || has_tok("NAME")))
        || prompt_up.starts_with("SHEET CONTENT")
        || prompt_up.starts_with("DRAWING TITLE")
        || prompt_up.starts_with("SHEET TITLE")
        || ck_tag.contains("图名")
        || ck_tag.contains("图纸名称")
        || ck_prompt.contains("图名")
        || ck_tag.contains("図名")
        || ck_tag.contains("図面名称")
        || ck_tag.contains("図面名")
        || ck_prompt.contains("図面名")
        || ck_tag.contains("도면명")
        || ck_tag.contains("도면제목")
        || ck_prompt.contains("도면명")
    {
        return AttribLexiconSlot::DrawingTitle;
    }

    // 7. Scale (GB / EN / DIN / JIS / KS)
    if has_tok("SCALE")
        || has_tok("MASSSTAB")
        || has_tok("MASSTAB")
        || tag_up.contains("SCALE")
        || ck_tag.contains("比例")
        || ck_prompt.contains("比例")
        || ck_tag.contains("縮尺")
        || ck_tag.contains("尺度")
        || ck_prompt.contains("縮尺")
        || ck_tag.contains("축척")
        || ck_prompt.contains("축척")
    {
        return AttribLexiconSlot::Scale;
    }

    // 8. Date (GB / EN / DIN / JIS / KS)
    if has_tok("DATE")
        || has_tok("DATUM")
        || tag_up.ends_with("DATE")
        || ck_tag.contains("日期")
        || ck_prompt.contains("日期")
        || ck_tag.contains("日付")
        || ck_tag.contains("作成日")
        || ck_prompt.contains("日付")
        || ck_tag.contains("날짜")
        || ck_tag.contains("일자")
        || ck_tag.contains("작성일")
        || ck_prompt.contains("날짜")
    {
        return AttribLexiconSlot::Date;
    }

    // 9. Revision
    if has_tok("REV")
        || has_tok("REVISION")
        || has_tok("ÄNDERUNG")
        || has_tok("AENDERUNG")
        || ck_tag.contains("版本")
        || ck_tag.contains("版次")
    {
        return AttribLexiconSlot::Revision;
    }

    // 10. Sign-off / author roles
    if has_tok("DRAWN")
        || has_tok("CHECKED")
        || has_tok("APPROVED")
        || has_tok("DESIGNED")
        || has_tok("REVIEWED")
        || has_tok("AUTHOR")
        || has_tok("GEZEICHNET")
        || has_tok("GEPRÜFT")
        || has_tok("GEPRUEFT")
        || has_tok("FREIGEGEBEN")
        || ck_tag.contains("设计")
        || ck_tag.contains("制图")
        || ck_tag.contains("校核")
        || ck_tag.contains("审查")
        || ck_tag.contains("核定")
        || ck_tag.contains("製図")
        || ck_tag.contains("照査")
        || ck_tag.contains("承認")
        || ck_tag.contains("설계")
        || ck_tag.contains("작도")
        || ck_tag.contains("승인")
    {
        return AttribLexiconSlot::AuthorRole;
    }

    AttribLexiconSlot::Other
}

/// Match an inline label+value cell without delimiter (e.g. `"图号EL-101"`, `"SCALE 1:100"`,
/// `"MASSSTAB 1:50"`). Strictly gated behind `lexicon_ablation_enabled()` (`P1-11`).
pub fn match_inline_tb_prefix(cell_txt: &str) -> Option<(&'static str, bool, String)> {
    let ck = compact_zh(cell_txt);
    const INLINE_ZH: &[(&str, &str, bool)] = &[
        ("图号", "图号", false),
        ("比例", "比例", false),
        ("日期", "日期", true),
        ("合同编号", "合同编号", false),
        ("招标编号", "招标编号", false),
        ("図番", "DRAWING NO", false),
        ("縮尺", "SCALE", false),
        ("日付", "DATE", true),
        ("도면번호", "DRAWING NO", false),
        ("축척", "SCALE", false),
        ("날짜", "DATE", true),
    ];
    for &(prefix, canon, is_dt) in INLINE_ZH {
        if ck.starts_with(prefix) {
            let (i, last) = cell_txt.char_indices()
                .filter(|(_, c)| !c.is_whitespace() && !matches!(c, ':' | '：' | ';' | '；' | '.' | '·' | '-'))
                .nth(prefix.chars().count() - 1)?;
            let rest = cell_txt[i + last.len_utf8()..].trim_start_matches(|c: char|
                c.is_whitespace() || matches!(c, ':' | '：' | ';' | '；')).trim_end();
            let starts_code = rest
                .chars()
                .next()
                .is_some_and(|ch| ch.is_ascii_alphanumeric());
            if !rest.is_empty() && starts_code {
                return Some((canon, is_dt, rest.to_string()));
            }
        }
    }
    let en = norm_unicode_upper(cell_txt).replace('.', "");
    const INLINE_EN_DE: &[(&str, &str, bool)] = &[
        ("DRAWING TITLE", "DRAWING TITLE", false),
        ("DOCUMENT NO", "DOCUMENT NO", false),
        ("DRAWING NO", "DRAWING NO", false),
        ("PROJECT NAME", "PROJECT NAME", false),
        ("DESIGNED BY", "DESIGNED BY", false),
        ("APPROVED BY", "APPROVED BY", false),
        ("CHECKED BY", "CHECKED BY", false),
        ("DRAWN BY", "DRAWN BY", false),
        ("DWG NO", "DWG NO", false),
        ("DOC NO", "DOC NO", false),
        ("SHEET NO", "SHEET NO", false),
        ("REVISION", "REVISION", false),
        ("DESIGNED", "DESIGNED", false),
        ("APPROVED", "APPROVED", false),
        ("CHECKED", "CHECKED", false),
        ("PROJECT", "PROJECT", false),
        ("TITLE", "TITLE", false),
        ("SCALE", "SCALE", false),
        ("DRAWN", "DRAWN", false),
        ("SHEET", "SHEET", false),
        ("DATE", "DATE", true),
        ("SIZE", "SIZE", false),
        ("REV", "REV", false),
        ("MASSSTAB", "SCALE", false),
        ("MASSTAB", "SCALE", false),
        ("DATUM", "DATE", true),
        ("ZEICHNUNGSNR", "DRAWING NO", false),
    ];
    for &(prefix, canon, is_dt) in INLINE_EN_DE {
        if let Some(rest) = en.strip_prefix(prefix) {
            if rest.starts_with(|ch: char| ch.is_whitespace() || matches!(ch, ':' | ';')) {
                // Locate the end of the normalized label on original character boundaries.
                let end = cell_txt.char_indices().map(|(i,c)| i + c.len_utf8())
                    .find(|&i| norm_unicode_upper(&cell_txt[..i]).replace('.', "") == prefix)?;
                let value = cell_txt[end..].trim_start_matches('.')
                    .trim_start_matches(|c: char| c.is_whitespace() || matches!(c, ':' | ';' | '：' | '；'))
                    .trim_end();
                if !value.is_empty() {
                    return Some((canon, is_dt, value.to_string()));
                }
            }
        }
    }
    None
}

/// Count canonical title-block label hits inside a grid/text blob; returns 0 under lexicon ablation.
pub fn count_tb_label_hits_in_cells<'a>(cells: impl IntoIterator<Item = &'a str>) -> usize {
    let mut hits = 0usize;
    for raw in cells {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        if match_canonical_tb_label(trimmed).is_some()
            || is_titleblock_label(trimmed)
            || match_inline_tb_prefix(trimmed).is_some()
        {
            hits += 1;
        } else if let Some((lhs, _)) = trimmed.split_once([':', '：', ';', '；']) {
            if match_canonical_tb_label(lhs).is_some() || is_titleblock_label(lhs) {
                hits += 1;
            }
        }
    }
    hits
}

/// Domain hook for localized CJK linetype fallback names when `LTYPE` lacks dash elements.
/// Match AutoCAD standard (`acad.lin` / `acadiso.lin` / `jis`) linetype name families
/// by exact/prefix family name (never loose substrings like `chain` in `FENCE_CHAINLINK`)
/// plus CJK linetype fallbacks, gated by `lexicon_ablation_enabled()`.
pub fn cjk_linetype_fallback(base_lower: &str) -> Option<Option<Vec<f32>>> {
    if base_lower.contains("实线") {
        crate::rule_telemetry::record_hit("titleblock.cjk_linetype_solid");
        return Some(None);
    }
    if base_lower.contains("点画") || base_lower.contains("点划") {
        crate::rule_telemetry::record_hit("titleblock.cjk_linetype_center");
        return Some(Some(vec![12.0, 3.2, 2.4, 3.2]));
    }
    if base_lower.contains("点线") {
        crate::rule_telemetry::record_hit("titleblock.cjk_linetype_dotted");
        return Some(Some(vec![1.5, 3.6]));
    }
    if base_lower.contains("虚线") {
        crate::rule_telemetry::record_hit("titleblock.cjk_linetype_dashed");
        return Some(Some(vec![7.0, 4.0]));
    }
    // Standard AutoCAD linetype family matcher (exact family name or standard scale suffix
    // `2` / `x2` / `_` / `-`, or `acad_isoNN*` / `isoNN*` / `jis_*`).
    let matches_family = |prefix: &str| -> bool {
        if base_lower == prefix {
            return true;
        }
        if let Some(rest) = base_lower.strip_prefix(prefix) {
            matches!(rest, "2" | "x2" | "0.5" | "_2" | "_x2")
                || rest.starts_with('_')
                || rest.starts_with('-')
                || rest.chars().all(|c| c.is_ascii_digit())
        } else {
            false
        }
    };
    let iso_code = base_lower
        .strip_prefix("acad_")
        .unwrap_or(base_lower);
    if iso_code.starts_with("iso01") {
        return Some(None);
    }
    if matches_family("phantom")
        || matches_family("divide")
        || iso_code.starts_with("iso05")
        || iso_code.starts_with("iso09")
    {
        return Some(Some(vec![11.0, 3.0, 2.0, 3.0, 2.0, 3.0]));
    }
    if matches_family("center")
        || matches_family("centre")
        || matches_family("axis")
        || matches_family("axes")
        || iso_code.starts_with("iso04")
        || iso_code.starts_with("iso08")
    {
        return Some(Some(vec![12.0, 3.2, 2.4, 3.2]));
    }
    if matches_family("dashdot")
        || matches_family("border")
        || iso_code.starts_with("iso10")
    {
        return Some(Some(vec![9.0, 3.2, 1.6, 3.2]));
    }
    if matches_family("dot") || matches_family("dotted") || iso_code.starts_with("iso07") {
        return Some(Some(vec![1.5, 3.6]));
    }
    if matches_family("dashed")
        || matches_family("dash")
        || matches_family("hidden")
        || iso_code.starts_with("iso02")
        || iso_code.starts_with("iso03")
        || base_lower.starts_with("jis_")
    {
        return Some(Some(vec![7.0, 4.0]));
    }
    None
}

/// Domain hook for Chinese border/frame block & layer naming hints (`batch_frames`).
pub fn is_cjk_border_name_hint(name_lower: &str) -> bool {
    let hit = name_lower.contains("图框") || name_lower.contains("标准框")
        || name_lower.split(|c: char| !c.is_alphanumeric())
            .any(|s| matches!(s, "border" | "frame" | "sheet" | "title" | "tk"));
    if hit {
        crate::rule_telemetry::record_hit("titleblock.cjk_border_name_hint");
    }
    hit
}

/// Domain table-title keyword predicate (`lib.rs` grid-table caption ranking).
pub fn is_table_title_keyword(s: &str) -> bool {
    let su = s.to_ascii_uppercase();
    let hit = s.ends_with('表')
        || s.contains("一览表")
        || s.contains("特性表")
        || s.contains("参数表")
        || s.contains("汇总表")
        || s.contains("工程量表")
        || s.contains("材料表")
        || s.contains("设备表")
        || s.contains("图例")
        || su.contains("TABLE")
        || su.contains("SCHEDULE")
        || su == "BOM"
        || su.contains("BOM ")
        || su.contains(" BOM")
        || su.contains("BILL OF MATERIALS")
        || su.contains("LEGEND")
        || su.contains("LIST")
        || su.contains("SUMMARY");
    if hit {
        crate::rule_telemetry::record_hit("titleblock.table_title_keyword");
    }
    hit
}

/// Domain design-note heading predicate (`lib.rs` short note clustering).
pub fn is_plain_note_heading_domain(s: &str) -> bool {
    let t = s.trim();
    let up = t.to_ascii_uppercase();
    let hit = t.ends_with(':')
        || t.ends_with('：')
        || matches!(
            t,
            "技术要求" | "设计说明" | "施工说明" | "说明" | "总说明" | "附注" | "注"
        )
        || matches!(
            up.as_str(),
            "NOTES" | "NOTE" | "GENERAL NOTES" | "SPECIFICATIONS"
        );
    if hit {
        crate::rule_telemetry::record_hit("titleblock.design_note_heading");
    }
    hit
}

/// Lookup canonical title-block slot value from `fields: BTreeMap<String, String>`.
pub fn lookup_canonical_tb_field(
    fields: &std::collections::BTreeMap<String, String>,
    slot: crate::cad_protocol::CanonicalTbSlot,
) -> Option<String> {
    let keys: &[&str] = match slot {
        crate::cad_protocol::CanonicalTbSlot::Company => {
            &["设计单位", "建设单位", "COMPANY", "FIRM", "CLIENT"]
        }
        crate::cad_protocol::CanonicalTbSlot::Project => {
            &["工程名称", "项目名称", "PROJECT NAME", "PROJECT", "工程"]
        }
        crate::cad_protocol::CanonicalTbSlot::DrawingTitle => {
            &["图名", "图纸名称", "DRAWING TITLE", "TITLE"]
        }
        crate::cad_protocol::CanonicalTbSlot::DrawingNo => {
            &["图号", "DRAWING NO", "DWG NO", "DOC NO", "DOCUMENT NO", "SHEET NO"]
        }
        crate::cad_protocol::CanonicalTbSlot::Scale => &["比例", "SCALE"],
        crate::cad_protocol::CanonicalTbSlot::Date => &["日期", "DATE"],
        crate::cad_protocol::CanonicalTbSlot::Author => &[
            "设计",
            "设计人",
            "制图",
            "绘图",
            "绘图人",
            "DRAWN BY",
            "DRAWN",
            "DESIGNED BY",
            "DESIGNED",
            "DESIGNER",
            "AUTHOR",
        ],
    };
    for &k in keys {
        if let Some(v) = fields.get(k) {
            let tv = v.trim();
            if !tv.is_empty() {
                return Some(tv.to_string());
            }
        }
    }
    if matches!(slot, crate::cad_protocol::CanonicalTbSlot::Author) {
        for &k in keys {
            let kn = k
                .replace(['_', '-', '.'], " ")
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .to_ascii_uppercase();
            for (fk, fv) in fields {
                let fnm = fk
                    .trim()
                    .replace(['_', '-', '.'], " ")
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
                    .to_ascii_uppercase();
                if fnm == kn && !fv.trim().is_empty() {
                    return Some(fv.trim().to_string());
                }
            }
        }
    }
    None
}

pub fn is_canonical_title_key(k: &str) -> bool {
    matches!(k, "图名" | "图纸名称" | "DRAWING TITLE" | "TITLE")
}

/// Extract frame/catalog metadata roles from `TitleBlockInfo` for CSV export (`batch_frames`).
/// Uses exact normalized key matching (never `.contains()`), excludes `"专业"` from project and
/// `"设计单位"` from designer (`#4.10`).
pub fn extract_frame_tb_csv_roles(
    tb: Option<&crate::TitleBlockInfo>,
) -> [String; 8] {
    let norm_key = |raw: &str| -> String {
        let mut s = raw
            .trim()
            .replace(['_', '-', '.', ':', '：'], " ")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .to_ascii_uppercase();
        if s.chars().any(|c| !c.is_ascii()) {
            s = s.chars().filter(|c| !c.is_whitespace()).collect();
        }
        s
    };
    let get_field_exact = |keys: &[&str]| -> String {
        if let Some(t) = tb {
            for want in keys {
                let wn = norm_key(want);
                for (fk, fv) in &t.fields {
                    if !fv.trim().is_empty() && norm_key(fk) == wn {
                        return fv.trim().to_string();
                    }
                }
            }
        }
        String::new()
    };
    let drawing_no = tb
        .and_then(|t| t.drawing_no.clone())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            get_field_exact(&[
                "DWG NO",
                "DWGNO",
                "DRAWING NO",
                "DRAWINGNO",
                "DOC NO",
                "DOCUMENT NO",
                "SHEET NO",
                "图号",
                "图纸编号",
            ])
        });
    let drawing_title = tb
        .and_then(|t| t.drawing_title.clone())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| get_field_exact(&["DRAWING TITLE", "TITLE", "图名", "图纸名称"]));
    let project = tb
        .and_then(|t| t.project.clone())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| get_field_exact(&["PROJECT", "PROJECT NAME", "项目名称", "工程名称", "工程"]));
    let designer = tb
        .and_then(|t| t.author.clone())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            get_field_exact(&[
                "DRAWN BY",
                "DRAWN",
                "DESIGNED BY",
                "DESIGNED",
                "DESIGNER",
                "AUTHOR",
                "设计",
                "设计人",
                "制图",
                "绘图",
                "绘图人",
            ])
        });
    let checker = get_field_exact(&["CHECKED BY", "CHECKED", "CHECKER", "校核", "校对"]);
    let reviewer = get_field_exact(&[
        "APPROVED BY",
        "APPROVED",
        "REVIEWED BY",
        "REVIEWED",
        "REVIEWER",
        "审查",
        "审核",
        "核定",
    ]);
    let date = tb
        .and_then(|t| t.date.clone())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| get_field_exact(&["DATE", "DRAWING DATE", "日期", "出图日期", "制图日期"]));
    let scale = tb
        .and_then(|t| t.scale.clone())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| get_field_exact(&["SCALE", "比例"]));
    [drawing_no, drawing_title, project, designer, checker, reviewer, date, scale]
}

fn strip_scale_prefix_zh(body: &str) -> Option<&str> {
    for pre in ["比例：", "比例:", "比例 "] {
        if let Some(rest) = body.strip_prefix(pre) {
            let r = rest.trim();
            if !r.is_empty() {
                return Some(r);
            }
        }
    }
    let upper = body.to_ascii_uppercase();
    for pre in ["SCALE:", "SCALE：", "SCALE "] {
        if upper.starts_with(pre) {
            let r = body[pre.len()..].trim();
            if !r.is_empty()
                && (pre != "SCALE "
                    || r.as_bytes()[0].is_ascii_digit()
                    || r.eq_ignore_ascii_case("NTS")
                    || r.eq_ignore_ascii_case("N.T.S")
                    || r.eq_ignore_ascii_case("N.T.S.")
                    || is_non_numeric_scale_zh(&compact_zh(r)))
            {
                return Some(r);
            }
        }
    }
    None
}

fn strip_title_prefix_domain(body: &str) -> Option<&str> {
    let upper = body.to_ascii_uppercase();
    // Explicit colon prefixes (ASCII or full-width) unambiguously separate label from value.
    for prefix in ["DRAWING TITLE:", "DRAWING TITLE：", "TITLE:", "TITLE："] {
        if upper.starts_with(prefix) && body.len() > prefix.len() {
            let rest = body[prefix.len()..].trim();
            if !rest.is_empty() {
                return Some(rest);
            }
        }
    }
    // Colon-less `"DRAWING TITLE <CJK...>"` occurs on bilingual headers; never strip plain
    // English noun phrases such as `"TITLE SHEET"` or `"Title Page"`.
    if upper.starts_with("DRAWING TITLE ") && body.len() > "DRAWING TITLE ".len() {
        let rest = body["DRAWING TITLE ".len()..].trim();
        if rest.chars().next().is_some_and(|c| !c.is_ascii()) {
            return Some(rest);
        }
    }
    None
}

fn is_non_numeric_scale_zh(compact_cjk: &str) -> bool {
    matches!(
        compact_cjk,
        "不按比例"
            | "示意"
            | "示意图"
            | "无比例"
            | "无"
            | "见图"
            | "见各图"
            | "见标注"
            | "按图示"
            | "详图"
            | "见详图"
            | "见各详图"
            | "如图所示"
            | "见表"
    )
}

fn is_zh_date_token(t: &str) -> bool {
    // Normalize fullwidth digits (`０`..`９`) to ASCII and strip whitespace (#4.12),
    // then require strict `^\d{4}年(\d{1,2}月(\d{1,2}[日号]?)?)?$` syntax.
    let norm: String = t
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '\u{3000}')
        .map(|c| {
            if ('\u{FF10}'..='\u{FF19}').contains(&c) {
                char::from(b'0' + ((c as u32 - 0xFF10) as u8))
            } else {
                c
            }
        })
        .collect();
    let Some((y_str, rest)) = norm.split_once('年') else {
        return false;
    };
    if y_str.len() != 4 || !y_str.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    let Ok(y) = y_str.parse::<u32>() else {
        return false;
    };
    if !(1900..=2100).contains(&y) {
        return false;
    }
    if rest.is_empty() {
        return true;
    }
    let Some((m_str, day_rest)) = rest.split_once('月') else {
        return false;
    };
    if !(1..=2).contains(&m_str.len()) || !m_str.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    let Ok(m) = m_str.parse::<u32>() else {
        return false;
    };
    if !(1..=12).contains(&m) {
        return false;
    }
    if day_rest.is_empty() {
        return true;
    }
    let d_str = day_rest
        .strip_suffix('日')
        .or_else(|| day_rest.strip_suffix('号'))
        .unwrap_or(day_rest);
    if !(1..=2).contains(&d_str.len()) || !d_str.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    let Ok(d) = d_str.parse::<u32>() else {
        return false;
    };
    (1..=31).contains(&d)
}

fn classify_attrib_slot_bridge(tag: &str, prompt: &str) -> crate::cad_protocol::AttribSlot {
    match classify_attrib_slot_lexicon(tag, prompt) {
        AttribLexiconSlot::DrawingTitle => crate::cad_protocol::AttribSlot::DrawingTitle,
        AttribLexiconSlot::DrawingNo => crate::cad_protocol::AttribSlot::DrawingNo,
        AttribLexiconSlot::Project => crate::cad_protocol::AttribSlot::Project,
        AttribLexiconSlot::Company => crate::cad_protocol::AttribSlot::Company,
        AttribLexiconSlot::Scale => crate::cad_protocol::AttribSlot::Scale,
        AttribLexiconSlot::Date => crate::cad_protocol::AttribSlot::Date,
        AttribLexiconSlot::Revision => crate::cad_protocol::AttribSlot::Revision,
        AttribLexiconSlot::AuthorRole => crate::cad_protocol::AttribSlot::AuthorRole,
        AttribLexiconSlot::AddressOrContact => crate::cad_protocol::AttribSlot::AddressOrContact,
        AttribLexiconSlot::RevisionLog => crate::cad_protocol::AttribSlot::RevisionLog,
        AttribLexiconSlot::Other => crate::cad_protocol::AttribSlot::Other,
    }
}

/// Build the full `TitleBlockDomainHooks` bundle registered into pure-kernel `cad_protocol.rs`.
pub fn titleblock_domain_hooks() -> crate::cad_protocol::TitleBlockDomainHooks {
    crate::cad_protocol::TitleBlockDomainHooks {
        classify_attrib_slot: classify_attrib_slot_bridge,
        is_label: is_titleblock_label,
        is_explicit_title_label,
        boilerplate_reason: titleblock_boilerplate_reason,
        match_canonical_label: match_canonical_tb_label,
        match_inline_prefix: match_inline_tb_prefix,
        strip_scale_prefix: strip_scale_prefix_zh,
        strip_title_prefix: strip_title_prefix_domain,
        is_non_numeric_scale_token: is_non_numeric_scale_zh,
        is_localized_date: is_zh_date_token,
        lookup_canonical_field: lookup_canonical_tb_field,
        is_title_key: is_canonical_title_key,
        is_table_title_keyword,
        is_plain_note_heading: is_plain_note_heading_domain,
        is_seismic_grade_note: crate::domains::aec::is_seismic_grade_note,
    }
}

/// Read-only `DomainAnalyzer` plugin for title-block / multi-frame sheet semantics.
#[derive(Debug, Default, Clone, Copy)]
pub struct TitleblockAnalyzer;

impl TitleblockAnalyzer {
    fn detect_evidence(
        &self,
        scene: &cad_plugin_api::SceneSummaryView,
    ) -> cad_plugin_api::TieredDetection {
        use cad_plugin_api::EvidenceTier;
        cad_plugin_api::TieredDetection::from_signals(&[
            (
                EvidenceTier::StrongStructural,
                "titleblock.detected_frame",
                scene.detected_frame_count >= 1,
            ),
            (
                EvidenceTier::GeometricAnnotation,
                "titleblock.headerless_grid_cells",
                !scene.headerless_titleblock_cells.is_empty(),
            ),
            (
                EvidenceTier::AuxiliaryMetadata,
                "titleblock.text_density",
                scene.text_count >= 6,
            ),
        ])
    }
}

impl cad_plugin_api::DomainAnalyzer for TitleblockAnalyzer {
    fn domain_id(&self) -> &'static str {
        "titleblock"
    }

    fn auto_detect_score(&self, scene: &cad_plugin_api::SceneSummaryView) -> f32 {
        self.detect_evidence(scene).confidence()
    }

    fn analyze(
        &self,
        scene: &cad_plugin_api::SceneSummaryView,
        pack: &cad_plugin_api::RulePack,
        _elicit: &mut cad_plugin_api::ElicitationCollector,
    ) -> cad_plugin_api::DomainAnalysisReport {
        crate::rule_telemetry::record_hit("titleblock.domain_analyzer");
        let evidence = self.detect_evidence(scene);
        cad_plugin_api::DomainAnalysisReport::Titleblock(
            cad_plugin_api::TitleblockAnalysisReport {
                detected_frame_count: scene.detected_frame_count,
                headerless_cells_count: scene.headerless_titleblock_cells.len(),
                custom_alias_slots: pack.titleblock_aliases.keys().cloned().collect(),
                lexicon_ablation_enabled: cad_kernel::domain_lexicons_disabled(),
                matched_signals: evidence.signal_names(),
            },
        )
    }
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

    #[test]
    fn test_bilingual_title_and_scale_prefix_stripping() {
        assert_eq!(strip_scale_prefix_zh("SCALE 1:20"), Some("1:20"));
        assert_eq!(strip_scale_prefix_zh("scale: 1:200"), Some("1:200"));
        assert_eq!(strip_scale_prefix_zh("SCALE NTS"), Some("NTS"));
        assert_eq!(strip_scale_prefix_zh("比例 1:100"), Some("1:100"));
        // Negative cases: ordinary prose starting with "Scale " must NOT be stripped
        assert_eq!(strip_scale_prefix_zh("Scale Model House"), None);
        assert_eq!(strip_scale_prefix_zh("SCALE"), None);

        assert_eq!(
            strip_title_prefix_domain("DRAWING TITLE 仿木纹水泥防护栏杆详图"),
            Some("仿木纹水泥防护栏杆详图")
        );
        assert_eq!(
            strip_title_prefix_domain("Drawing Title 墓穴总平面图"),
            Some("墓穴总平面图")
        );
        assert_eq!(strip_title_prefix_domain("DRAWING TITLE"), None);
        assert_eq!(strip_title_prefix_domain("TITLE: Floor Plan"), Some("Floor Plan"));
        assert_eq!(strip_title_prefix_domain("TITLE：一层平面图"), Some("一层平面图"));
        assert_eq!(strip_title_prefix_domain("DRAWING TITLE：总图"), Some("总图"));
        assert_eq!(strip_title_prefix_domain("TITLE SHEET"), None);
        assert_eq!(strip_title_prefix_domain("Title Page"), None);
        assert_eq!(strip_title_prefix_domain("Title & General Notes"), None);
        assert_eq!(strip_title_prefix_domain("DRAWING TITLE SHEET"), None);
    }

    #[test]
    fn test_canonical_tb_label_includes_drawing_title_and_avoids_bom_name_collision() {
        assert_eq!(
            match_canonical_tb_label("图   纸   名   称"),
            Some(("图纸名称", false))
        );
        assert!(is_titleblock_label("图纸名称"));
        assert!(is_canonical_title_key("图纸名称"));
        assert_eq!(
            match_canonical_tb_label("名称"),
            None,
            "generic BOM column header must not map to DRAWING TITLE"
        );
    }
}
