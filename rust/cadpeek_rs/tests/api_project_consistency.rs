//! 项目级一致性校核（domains::project_consistency）的进程内 API 测试。
//! 放置理由：被测对象是 domain 层纯函数（无 I/O、无环境变量），按测试约定放在 rust/cadpeek_rs/tests
//! 下走快速内环；不启动子进程、不读写文件、不依赖任何环境变量。
//! 输入全部为内存中的合成事实，图号、项目名与单位名均为虚构；CJK 只出现在本测试文件中（非英语标准示例），
//! 被测模块本身零词汇。

use _rust_core::domains::project_consistency::{
    check, check_with_thresholds, drawing_no_key, e1_sheet_field, e3_fraction, numbering_family,
    CatalogThresholds, Evidence, MemberMentions, ProjectConsistency, ProjectFacts, RefCandidate,
    SheetKey, SheetTitleFacts, TableFacts, UnparsedField,
};
use serde_json::{json, Value};

fn key(file: &str, layout: &str, frame_index: Option<usize>) -> SheetKey {
    SheetKey { file: file.into(), layout: layout.into(), frame_index }
}

fn opt(s: &str) -> Option<String> {
    Some(s.to_owned())
}

fn sheet(file: &str, no: &str, title: &str, project: &str, company: &str) -> SheetTitleFacts {
    SheetTitleFacts {
        key: key(file, "Model", None),
        drawing_no: opt(no),
        drawing_title: opt(title),
        project: opt(project),
        company: opt(company),
    }
}

fn numbered(file: &str, no: &str) -> SheetTitleFacts {
    SheetTitleFacts {
        key: key(file, "Model", None),
        drawing_no: opt(no),
        drawing_title: None,
        project: None,
        company: None,
    }
}

fn table(file: &str, handle: &str, rows: &[&[&str]]) -> TableFacts {
    TableFacts {
        file: file.into(),
        layout: "Model".into(),
        handle: opt(handle),
        grid: rows.iter().map(|r| r.iter().map(|c| c.to_string()).collect()).collect(),
    }
}

fn reference(file: &str, handle: &str, evidence: Evidence, values: &[&str], raw: &str) -> RefCandidate {
    RefCandidate {
        file: file.into(),
        layout: "Model".into(),
        handle: opt(handle),
        evidence,
        values: values.iter().map(|v| v.to_string()).collect(),
        raw_text: raw.into(),
    }
}

/// E3 候选：值取自 e3_fraction 的 token。
fn e3(file: &str, handle: &str, raw: &str) -> RefCandidate {
    let (_, token) = e3_fraction(raw).expect("fixture text is an E3 fraction");
    reference(file, handle, Evidence::E3, &[token.as_str()], raw)
}

const CENTER: &str = "Lakeview Civic Center";
const FIRM: &str = "Northwind Design Studio";

fn positive_sheets() -> Vec<SheetTitleFacts> {
    vec![
        sheet("g001.dxf", "G-001", "DRAWING INDEX", CENTER, FIRM),
        sheet("a101.dxf", "A-101", "SITE PLAN", CENTER, FIRM),
        sheet("a102.dxf", "A-102", "LEVEL 1 PLAN", CENTER, FIRM),
        sheet("a103.dxf", "A-103", "LEVEL 2 PLAN", "Lakeview Civic Centre", FIRM),
        sheet("a201.dxf", "A-201", "ELEVATIONS", CENTER, FIRM),
    ]
}

fn positive_catalog() -> TableFacts {
    table(
        "g001.dxf",
        "1F0",
        &[
            &["NO.", "TITLE"],
            &["G-001", "DRAWING INDEX"],
            &["A-101", "SITE PLAN"],
            &["A-102", "FIRST FLOOR PLAN"],
            &["A-103", "LEVEL 2 PLAN"],
            &["A-104", "LEVEL 3 PLAN"],
        ],
    )
}

fn positive_facts() -> ProjectFacts {
    ProjectFacts {
        sheets: positive_sheets(),
        tables: vec![positive_catalog()],
        references: vec![
            e3("a101.dxf", "2A1", "5/A-301"),
            e3("a101.dxf", "2A2", "2/A-104"),
            reference("a101.dxf", "2A3", Evidence::E2, &["7", "A-309"], "7 A-309"),
            reference("a101.dxf", "2A4", Evidence::E1, &["A-102"], "A-102"),
        ],
        mentions: vec![MemberMentions::from_texts("a101.dxf", [" A-102 ", "A-101", "LEVEL 1"])],
        unparsed_fields: Vec::new(),
    }
}

fn negative_catalogs() -> Vec<(&'static str, TableFacts)> {
    vec![
        ("room numbers", table("g001.dxf", "3B0", &[&["ROOM"], &["101"], &["102"], &["103"], &["104"]])),
        ("basement levels", table("g001.dxf", "3B1", &[&["LEVEL"], &["B1"], &["B2"], &["B3"], &["B4"]])),
        (
            "one key in five cells",
            table("g001.dxf", "3B2", &[&["A-101"], &["NOTE"], &["SEE DETAIL"], &["TYP."], &["N.T.S."]]),
        ),
    ]
}

fn to_json(out: &ProjectConsistency) -> Value {
    serde_json::to_value(out).expect("serializable")
}

/// (code, 各 sheet 的 file, detail) 便于整体比较。
fn finding_rows(out: &ProjectConsistency) -> Vec<(String, Vec<String>, Value)> {
    out.findings
        .iter()
        .map(|f| {
            (
                f.code.to_owned(),
                f.sheets.iter().map(|s| s.file.clone()).collect(),
                Value::Object(f.detail.clone()),
            )
        })
        .collect()
}

fn finding_codes(out: &ProjectConsistency) -> Vec<&'static str> {
    out.findings.iter().map(|f| f.code).collect()
}

fn dangling_rows(out: &ProjectConsistency) -> Vec<(String, Evidence, &'static str)> {
    out.dangling_refs.iter().map(|d| (d.token.clone(), d.evidence_level, d.class)).collect()
}

#[test]
fn drawing_no_key_folds_fullwidth_dashes_case_and_spaces() {
    assert_eq!(drawing_no_key("ａ－１０１"), "A-101");
    assert_eq!(drawing_no_key(" a \u{2013} 101 "), "A-101");
    for dash in ['\u{2010}', '\u{2011}', '\u{2012}', '\u{2013}', '\u{2014}', '\u{2212}', '\u{FF0D}'] {
        assert_eq!(drawing_no_key(&format!("A{dash}101")), "A-101", "dash U+{:04X}", dash as u32);
    }
    assert_eq!(drawing_no_key("A\u{3000}101"), "A101");
    assert_eq!(drawing_no_key("a-101a"), "A-101A");
    // 前导零、点号与后缀字母都保留。
    assert_ne!(drawing_no_key("A-0101"), drawing_no_key("A-101"));
    assert_ne!(drawing_no_key("A.101"), drawing_no_key("A-101"));
    assert_ne!(drawing_no_key("A-101A"), drawing_no_key("A-101"));
}

#[test]
fn numbering_family_requires_a_prefix() {
    assert_eq!(numbering_family("A-101").as_deref(), Some("A-"));
    assert_eq!(numbering_family("A-101A").as_deref(), Some("A-"));
    assert_eq!(numbering_family("B1").as_deref(), Some("B"));
    assert_eq!(numbering_family("建施-01").as_deref(), Some("建施-"));
    assert_eq!(numbering_family("101"), None);
    assert_eq!(numbering_family("12"), None);
    assert_eq!(numbering_family("NOTE"), None);
    assert_eq!(numbering_family(""), None);
}

#[test]
fn catalog_positive_reports_listed_unprovided_and_unindexed_sheets() {
    let out = check(&positive_facts());
    let catalog = json!({ "file": "g001.dxf", "layout": "Model", "handle": "1F0" });
    assert_eq!(
        finding_rows(&out),
        vec![
            (
                "index_listed_not_provided".into(),
                vec![],
                json!({ "drawing_no": "A-104", "catalog": catalog }),
            ),
            (
                "index_title_mismatch".into(),
                vec!["a102.dxf".into()],
                json!({ "drawing_no": "A-102", "index_title": "FIRST FLOOR PLAN", "title_block_title": "LEVEL 1 PLAN" }),
            ),
            ("provided_not_indexed".into(), vec!["a201.dxf".into()], json!({ "drawing_no": "A-201" })),
            (
                "titleblock_field_values_differ".into(),
                vec!["a101.dxf".into(), "a102.dxf".into(), "a103.dxf".into(), "a201.dxf".into(), "g001.dxf".into()],
                json!({ "field": "project" }),
            ),
        ]
    );
    assert_eq!(
        dangling_rows(&out),
        vec![
            ("A-104".into(), Evidence::E3, "dangling_indexed_not_provided"),
            ("A-301".into(), Evidence::E3, "dangling_not_indexed"),
            ("A-309".into(), Evidence::E2, "dangling_not_indexed"),
        ]
    );
    let v = to_json(&out);
    assert_eq!(v["scope"], "provided_inputs");
    assert_eq!(
        v["dangling_refs"][1],
        json!({
            "source": { "file": "a101.dxf", "layout": "Model" },
            "handle": "2A1",
            "token": "A-301",
            "evidence_level": "E3",
            "class": "dangling_not_indexed",
            "raw_text": "5/A-301",
        })
    );
    assert_eq!(
        v["coverage"],
        json!({
            "sheets_total": 5,
            "sheets_with_drawing_no": 5,
            "index_found": true,
            "families": ["A-"],
            "references_total": 5,
            "mentions_count": 1,
        })
    );
    assert_eq!(v["not_evaluated"], json!([]));
    let keys: Vec<&str> = v.as_object().unwrap().keys().map(String::as_str).collect();
    assert_eq!(
        keys,
        ["scope", "sheets", "findings", "dangling_refs", "field_groups", "not_evaluated", "coverage"]
    );

    // 非英语标准示例：GB 风格图号，全角目录单元按编号族命中。
    let gb = ProjectFacts {
        sheets: vec![numbered("js01.dwg", "建施-01"), numbered("js02.dwg", "建施-02")],
        tables: vec![table("js01.dwg", "5C0", &[&["图号"], &["建施-01"], &["建施-02"], &["建施－０３"]])],
        ..ProjectFacts::default()
    };
    let out = check(&gb);
    assert!(out.coverage.index_found);
    assert_eq!(out.coverage.families, vec!["建施-".to_owned()]);
    assert_eq!(
        finding_rows(&out),
        vec![(
            "index_listed_not_provided".into(),
            vec![],
            json!({
                "drawing_no": "建施－０３",
                "catalog": { "file": "js01.dwg", "layout": "Model", "handle": "5C0" },
            }),
        )]
    );
}

#[test]
fn catalog_negatives_are_not_detected_as_index() {
    for (name, negative) in negative_catalogs() {
        let facts = ProjectFacts { sheets: positive_sheets(), tables: vec![negative], ..ProjectFacts::default() };
        let out = check(&facts);
        assert!(!out.coverage.index_found, "{name}: detected as index");
        assert_eq!(finding_codes(&out), vec!["titleblock_field_values_differ"], "{name}");
        let catalog_entries: Vec<Value> = to_json(&out)["not_evaluated"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| e["check"] == "catalog")
            .cloned()
            .collect();
        assert_eq!(
            catalog_entries,
            vec![json!({ "check": "catalog", "reason": "index_not_found", "sheet": null, "field": null })],
            "{name}"
        );
    }
}

#[test]
fn catalog_thresholds_sweep_keeps_conclusions() {
    let mut cases: Vec<(&str, ProjectFacts)> = vec![("positive", positive_facts())];
    for (name, negative) in negative_catalogs() {
        cases.push((name, ProjectFacts { sheets: positive_sheets(), tables: vec![negative], ..ProjectFacts::default() }));
    }
    for (name, facts) in &cases {
        let base = check(facts);
        let mut base_codes = finding_codes(&base);
        base_codes.sort();
        for min_ratio in [0.42, 0.6, 0.78] {
            for min_hits in [2, 3, 4] {
                let out = check_with_thresholds(facts, CatalogThresholds { min_ratio, min_hits });
                let mut codes = finding_codes(&out);
                codes.sort();
                assert_eq!(out.coverage.index_found, base.coverage.index_found, "{name} @ {min_ratio}/{min_hits}");
                assert_eq!(codes, base_codes, "{name} @ {min_ratio}/{min_hits}");
            }
        }
    }
}

#[test]
fn dangling_refs_need_structural_evidence_and_family() {
    // E3 文法与 E1 字段码的正反例。
    assert_eq!(e3_fraction(" 5 / A-301 "), Some(("5".into(), "A-301".into())));
    assert_eq!(e3_fraction("12345/A-1"), None);
    assert_eq!(e3_fraction("SEE 5/A-301"), None);
    assert_eq!(e3_fraction("5/A 301"), None);
    assert_eq!(e3_fraction("5/"), None);
    let sheet_no = "%<\\AcSm Database.SheetSet.Sheet.Number \\f \"%tc1\">%";
    assert_eq!(e1_sheet_field(sheet_no, " A-102 "), Some(Ok("A-102".into())));
    assert_eq!(e1_sheet_field(sheet_no, "  "), Some(Err(())));
    assert_eq!(e1_sheet_field("%<\\AcSm SheetView.Number>%", "A-301"), Some(Ok("A-301".into())));
    assert_eq!(e1_sheet_field("%<\\AcVar Date \\f \"M/d/yyyy\">%", "A-102"), None);

    // 纯数字图号：'1/100' 的 token 无编号族，不会悬空。
    let numeric = ProjectFacts {
        sheets: vec![numbered("n1.dxf", "1"), numbered("n2.dxf", "2"), numbered("n3.dxf", "3")],
        references: vec![e3("n1.dxf", "4D0", "1/100")],
        ..ProjectFacts::default()
    };
    let out = check(&numeric);
    assert!(out.dangling_refs.is_empty());
    assert!(out.coverage.families.is_empty());
    assert_eq!(out.coverage.references_total, 1);

    // 'G-' 族只有 1 个成员；E2 的 '7'、'SEE NOTE' 无编号族；对自身图号的引用；E4 裸文字只计提及。
    let facts = ProjectFacts {
        sheets: positive_sheets(),
        references: vec![
            e3("a101.dxf", "4D1", "3/G-009"),
            reference("a102.dxf", "4D2", Evidence::E2, &["7", "SEE NOTE"], "7 SEE NOTE"),
            e3("a101.dxf", "4D3", "3/A-101"),
            e3("a102.dxf", "4D4", "6/A-301"),
        ],
        mentions: vec![MemberMentions::from_texts("a102.dxf", ["A-999", "A-101"])],
        unparsed_fields: vec![
            UnparsedField { file: "a103.dxf".into(), layout: "Layout1".into(), handle: opt("4D5") },
            UnparsedField { file: "a103.dxf".into(), layout: "Layout1".into(), handle: opt("4D6") },
        ],
        ..ProjectFacts::default()
    };
    let out = check(&facts);
    assert_eq!(dangling_rows(&out), vec![("A-301".into(), Evidence::E3, "dangling_not_indexed")]);
    assert_eq!(out.coverage.references_total, 5);
    assert_eq!(out.coverage.mentions_count, 1);
    let unparsed: Vec<Value> = to_json(&out)["not_evaluated"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["check"] == "references")
        .cloned()
        .collect();
    assert_eq!(
        unparsed,
        vec![json!({
            "check": "references",
            "reason": "field_code_unparsed",
            "sheet": { "file": "a103.dxf", "layout": "Layout1", "frame_index": null },
            "field": null,
        })]
    );
}

#[test]
fn mentions_count_counts_each_occurrence_held_by_another_file() {
    let facts = ProjectFacts {
        sheets: vec![numbered("a101.dxf", "A-101"), numbered("a102.dxf", "A-102")],
        mentions: vec![MemberMentions::from_texts("a101.dxf", ["A-102", " A-102", "A-101", "A-999"])],
        ..ProjectFacts::default()
    };
    assert_eq!(check(&facts).coverage.mentions_count, 2);
}

#[test]
fn field_values_are_grouped_without_majority_vote() {
    let facts = ProjectFacts {
        sheets: vec![
            sheet("p1.dxf", "S-101", "PLAN", CENTER, FIRM),
            sheet("p2.dxf", "S-102", "PLAN", "  LAKEVIEW   civic  center ", FIRM),
            sheet("p3.dxf", "S-103", "PLAN", "Ｌａｋｅｖｉｅｗ Civic Center", FIRM),
            sheet("p4.dxf", "S-104", "PLAN", "Lakeview Civic Centre", FIRM),
            SheetTitleFacts { company: None, ..sheet("p5.dxf", "S-105", "PLAN", "Lakeview Civic Centre", FIRM) },
        ],
        ..ProjectFacts::default()
    };
    let out = check(&facts);
    let v = to_json(&out);
    assert_eq!(
        v["field_groups"],
        json!([
            {
                "field": "project",
                "values": {
                    "LAKEVIEW CIVIC CENTER": [
                        { "file": "p1.dxf", "layout": "Model", "frame_index": null },
                        { "file": "p2.dxf", "layout": "Model", "frame_index": null },
                        { "file": "p3.dxf", "layout": "Model", "frame_index": null },
                    ],
                    "LAKEVIEW CIVIC CENTRE": [
                        { "file": "p4.dxf", "layout": "Model", "frame_index": null },
                        { "file": "p5.dxf", "layout": "Model", "frame_index": null },
                    ],
                },
            },
            {
                "field": "company",
                "values": {
                    "NORTHWIND DESIGN STUDIO": [
                        { "file": "p1.dxf", "layout": "Model", "frame_index": null },
                        { "file": "p2.dxf", "layout": "Model", "frame_index": null },
                        { "file": "p3.dxf", "layout": "Model", "frame_index": null },
                        { "file": "p4.dxf", "layout": "Model", "frame_index": null },
                    ],
                },
            },
        ])
    );
    // 只报“取值不同”，不标记哪个值正确；同值的 company 不报。
    assert_eq!(
        finding_rows(&out),
        vec![(
            "titleblock_field_values_differ".into(),
            vec!["p1.dxf".into(), "p2.dxf".into(), "p3.dxf".into(), "p4.dxf".into(), "p5.dxf".into()],
            json!({ "field": "project" }),
        )]
    );

    // 只有 1 张图有值时不评估。
    let single = ProjectFacts {
        sheets: vec![
            sheet("q1.dxf", "S-201", "PLAN", CENTER, FIRM),
            SheetTitleFacts { project: None, company: None, ..sheet("q2.dxf", "S-202", "PLAN", CENTER, FIRM) },
        ],
        ..ProjectFacts::default()
    };
    let out = check(&single);
    assert!(out.field_groups.is_empty());
    assert!(out.findings.is_empty());
    let fields: Vec<Value> = to_json(&out)["not_evaluated"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["check"] == "fields")
        .map(|e| e["field"].clone())
        .collect();
    assert_eq!(fields, vec![json!("company"), json!("project")]);
}

#[test]
fn duplicate_drawing_no_is_reported_once_per_key() {
    let frame = |file: &str, frame_index: Option<usize>, no: &str| SheetTitleFacts {
        key: key(file, "Model", frame_index),
        ..numbered(file, no)
    };
    let facts = ProjectFacts {
        sheets: vec![
            frame("a.dxf", None, "A-101"),
            frame("a.dxf", Some(0), "A-101"),
            frame("b.dxf", None, "a\u{2010}101"),
            frame("c.dxf", None, "A-201"),
            frame("c.dxf", Some(0), "A-201"),
        ],
        ..ProjectFacts::default()
    };
    let out = check(&facts);
    let dups: Vec<_> = out.findings.iter().filter(|f| f.code == "duplicate_drawing_no").collect();
    assert_eq!(dups.len(), 1);
    assert_eq!(
        dups[0].sheets,
        vec![key("a.dxf", "Model", None), key("a.dxf", "Model", Some(0)), key("b.dxf", "Model", None)]
    );
    assert_eq!(Value::Object(dups[0].detail.clone()), json!({ "drawing_no_key": "A-101" }));

    // 同一文件的两个 SheetKey 同号视为同一张图，不报重复。
    let same_file = ProjectFacts {
        sheets: vec![frame("c.dxf", None, "A-201"), frame("c.dxf", Some(0), "A-201")],
        ..ProjectFacts::default()
    };
    assert!(check(&same_file).findings.iter().all(|f| f.code != "duplicate_drawing_no"));
}

#[test]
fn output_is_independent_of_input_order() {
    let mut facts = positive_facts();
    facts.extend(ProjectFacts {
        sheets: vec![numbered("a101b.dxf", "A-101"), numbered("g001.dxf", "G-001")],
        tables: vec![table("a201.dxf", "6E0", &[&["A-101"], &["A-102"], &["A-101"], &["A-201"]])],
        references: vec![reference("a102.dxf", "6E1", Evidence::E2, &["A-401", "A-402"], "A-401 A-402")],
        mentions: vec![MemberMentions::from_texts("a102.dxf", ["A-201"])],
        unparsed_fields: vec![UnparsedField { file: "a102.dxf".into(), layout: "Model".into(), handle: None }],
    });
    let forward = serde_json::to_string(&check(&facts)).unwrap();

    let mut reversed = facts.clone();
    reversed.sheets.reverse();
    reversed.tables.reverse();
    reversed.references.reverse();
    for r in &mut reversed.references {
        r.values.reverse();
    }
    reversed.mentions.reverse();
    reversed.unparsed_fields.reverse();
    assert_eq!(serde_json::to_string(&check(&reversed)).unwrap(), forward);
    assert!(forward.contains("index_duplicate_row"));
    assert!(forward.contains("duplicate_drawing_no"));
}

#[test]
fn placeholder_sheet_without_title_block_is_counted_and_not_evaluated() {
    let placeholder = key("blank.dxf", "Layout1", None);
    let facts = ProjectFacts {
        sheets: vec![SheetTitleFacts {
            key: placeholder.clone(),
            drawing_no: None,
            drawing_title: None,
            project: None,
            company: None,
        }],
        ..ProjectFacts::default()
    };
    let out = check(&facts);
    let v = to_json(&out);
    assert_eq!(out.coverage.sheets_total, 1);
    assert_eq!(out.coverage.sheets_with_drawing_no, 0);
    assert!(out.findings.is_empty());
    assert!(out.field_groups.is_empty());
    assert_eq!(
        v["sheets"],
        json!([{ "key": { "file": "blank.dxf", "layout": "Layout1", "frame_index": null }, "drawing_no": null, "drawing_no_key": null }])
    );
    assert_eq!(
        v["not_evaluated"],
        json!([
            { "check": "catalog", "reason": "index_not_found", "sheet": null, "field": null },
            { "check": "drawing_no", "reason": "drawing_no_missing", "sheet": placeholder, "field": null },
            { "check": "fields", "reason": "insufficient_sheets", "sheet": null, "field": "company" },
            { "check": "fields", "reason": "insufficient_sheets", "sheet": null, "field": "project" },
        ])
    );
}
