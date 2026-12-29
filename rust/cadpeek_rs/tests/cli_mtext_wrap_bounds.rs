#![cfg(feature = "cli")]
//! The box of a wrapped MTEXT holds every line that is drawn (#695).

use serde_json::{json, Value};
use std::path::Path;

pub mod support;
use support::{hermetic_cmd, hermetic_tempdir, path_str};

fn run(args: &[&str]) -> Vec<u8> {
    let out = hermetic_cmd().args(args).output().expect("run CLI");
    assert!(out.status.success(), "{args:?}: {}", String::from_utf8_lossy(&out.stderr));
    out.stdout
}

/// Drawn lines from top to bottom, and how many of them are outside the picture.
fn picture(cad: &Path, svg: &Path) -> (Vec<String>, usize) {
    run(&["render", path_str(cad), "-o", path_str(svg)]);
    let picture = std::fs::read_to_string(svg).unwrap();
    let view = regex::Regex::new(r#"viewBox="\S+ \S+ \S+ ([\d.]+)""#).unwrap();
    let height: f64 = view.captures(&picture).unwrap()[1].parse().unwrap();
    let text = regex::Regex::new(r#"<text[^>]*? y="([-\d.]+)"[^>]*>([^<]*)</text>"#).unwrap();
    let lines: Vec<(f64, String)> =
        text.captures_iter(&picture).map(|c| (c[1].parse().unwrap(), c[2].to_owned())).collect();
    let outside = lines.iter().filter(|(y, _)| !(0.0..=height).contains(y)).count();
    (lines.into_iter().map(|(_, text)| text).collect(), outside)
}

#[test]
fn box_holds_every_wrapped_line() {
    let long = "This is one long line without any Enter in it, and it must break by itself at the width of its box";
    let chinese = "混凝土强度等级除注明外均为填充墙砌体施工质量应符合现行规范要求";
    for (value, height, width) in [(long, 12.0, 260.0), (chinese, 10.0, 85.0), ("31-10-2026", 10.0, 30.0)] {
        let dir = hermetic_tempdir();
        let (input, cad) = (dir.path().join("in.json"), dir.path().join("out.dwg"));
        let entity = json!({"type": "mtext", "at": [0, 0], "height": height, "width": width, "value": value});
        std::fs::write(&input, json!({"units": "mm", "entities": [entity]}).to_string()).unwrap();
        run(&["annotate", "--create", path_str(&input), "-o", path_str(&cad)]);

        let (lines, outside) = picture(&cad, &dir.path().join("out.svg"));
        assert_eq!(outside, 0, "{lines:?}");
        let words: Vec<&str> = lines.iter().flat_map(|l| l.split_whitespace()).collect();
        if value.is_ascii() {
            assert_eq!(words, value.split_whitespace().collect::<Vec<_>>(), "a word was broken");
        }

        let found: Value =
            serde_json::from_slice(&run(&["query", path_str(&cad), "--type", "MTEXT", "--json"])).unwrap();
        let edge = |i: usize| found["entities"][0]["bbox"][i].as_f64().unwrap();
        let expected = height * (1.0 + (lines.len() - 1) as f64 * 5.0 / 3.0);
        assert!((edge(3) - edge(1) - expected).abs() < 0.01, "{} lines, {found}", lines.len());
    }
}

const LONG: &str =
    "This is one long line without any Enter in it, and it must break by itself at the width of its column";
/// Column width of the linked MTEXTs below, and the width of the lead and its second column.
const COLUMN: f64 = 60.0;
const TOTAL: f64 = 130.0;
/// Lines of `LONG` at height 5 in a box as wide as one column, and in one as wide as both.
const COLUMN_LINES: usize = 5;
const TOTAL_LINES: usize = 2;

fn dxf(pairs: &[(i32, &str)]) -> String {
    pairs.iter().map(|(code, value)| format!("{code}\n{value}\n")).collect()
}

fn mtext(handle: &str, x: &str, width: f64, value: &str) -> String {
    let width = width.to_string();
    dxf(&[
        (0, "MTEXT"), (5, handle), (100, "AcDbEntity"), (8, "0"), (100, "AcDbMText"), (10, x), (20, "0"),
        (30, "0"), (40, "5"), (41, &width), (71, "1"), (72, "5"), (1, value), (7, "Standard"), (73, "1"), (44, "1"),
    ])
}

/// Two static columns the way R2007 to R2013 store them: the lead A1 links the MTEXT A2, and
/// group 41 of A2 holds the width of both columns.
fn linked_columns() -> String {
    let links = dxf(&[
        (1001, "ACAD"), (1000, "ACAD_MTEXT_COLUMN_INFO_BEGIN"), (1070, "75"), (1070, "1"), (1070, "79"),
        (1070, "0"), (1070, "76"), (1070, "2"), (1070, "78"), (1070, "0"), (1070, "48"), (1040, "60"),
        (1070, "49"), (1040, "10"), (1000, "ACAD_MTEXT_COLUMN_INFO_END"), (1000, "ACAD_MTEXT_COLUMNS_BEGIN"),
        (1070, "47"), (1070, "2"), (1005, "A2"), (1000, "ACAD_MTEXT_COLUMNS_END"),
    ]);
    mtext("A1", "0", COLUMN, "Lead") + &links + &mtext("A2", "70", TOTAL, LONG)
}

/// An MTEXT with the handle and the box of the second column, but without a lead.
fn ordinary() -> String {
    mtext("A2", "70", TOTAL, LONG)
}

fn block(name: &str, xref: &str, content: &str) -> String {
    let flags = if xref.is_empty() { "0" } else { "4" };
    let head = [(0, "BLOCK"), (8, "0"), (2, name), (70, flags), (10, "0"), (20, "0"), (30, "0"), (3, name), (1, xref)];
    dxf(&head) + content + &dxf(&[(0, "ENDBLK"), (8, "0")])
}

/// Block reference at (0, -100), repeated in an array of `cells` by `cells`.
fn insert(name: &str, cells: usize) -> String {
    let cells = cells.to_string();
    dxf(&[
        (0, "INSERT"), (5, "B1"), (100, "AcDbEntity"), (8, "0"), (100, "AcDbBlockReference"), (2, name),
        (10, "0"), (20, "-100"), (30, "0"), (70, &cells), (71, &cells), (44, "300"), (45, "-300"),
    ])
}

fn save(path: &Path, blocks: &str, entities: &str) {
    let head = [
        (0, "SECTION"), (2, "HEADER"), (9, "$ACADVER"), (1, "AC1021"), (0, "ENDSEC"), (0, "SECTION"),
        (2, "TABLES"), (0, "TABLE"), (2, "STYLE"), (0, "STYLE"), (100, "AcDbSymbolTableRecord"),
        (100, "AcDbTextStyleTableRecord"), (2, "Standard"), (70, "0"), (40, "0"), (41, "1"), (3, "txt"),
        (0, "ENDTAB"), (0, "ENDSEC"), (0, "SECTION"), (2, "BLOCKS"),
    ];
    let middle = dxf(&[(0, "ENDSEC"), (0, "SECTION"), (2, "ENTITIES")]);
    let tail = dxf(&[(0, "ENDSEC"), (0, "EOF")]);
    std::fs::write(path, dxf(&head) + blocks + &middle + entities + &tail).unwrap();
}

/// `(source document, handle, box)` of every MTEXT that `query` finds.
fn queried(cad: &Path, window: &[&str]) -> Vec<(u64, String, [f64; 4])> {
    let args = [&["query", path_str(cad), "--type", "MTEXT", "--json"], window].concat();
    let found: Value = serde_json::from_slice(&run(&args)).unwrap();
    let row = |e: &Value| {
        let handle = e["handle_hex"].as_str().unwrap().to_owned();
        (e["source_document_id"].as_u64().unwrap(), handle, serde_json::from_value(e["bbox"].clone()).unwrap())
    };
    found["entities"].as_array().unwrap().iter().map(row).collect()
}

fn assert_text_box([x0, y0, x1, y1]: [f64; 4], lines: usize, width: f64, what: &str) {
    let height = 5.0 * (1.0 + (lines - 1) as f64 * 5.0 / 3.0);
    assert!((y1 - y0 - height).abs() < 0.01, "{what}: {} high, expected {lines} lines, {height}", y1 - y0);
    assert!(x1 - x0 <= width, "{what}: {} wide, expected at most {width}", x1 - x0);
}

/// `inspect` and `summary` rounded outwards to two decimals, next to the union of the queried boxes.
fn assert_same_bounds(cad: &Path, boxes: &[[f64; 4]], summary: Option<&[[f64; 4]]>, what: &str) {
    let name = cad.file_name().unwrap().to_str().unwrap();
    let code = format!(
        "const d = cad.open('{name}'), b = d.inspect({{}}).extents_bbox;
         return {{ inspect: [b.xmin, b.ymin, b.xmax, b.ymax], summary: d.summary().bbox }};"
    );
    let dir = path_str(cad.parent().unwrap());
    let out: Value = serde_json::from_slice(&run(&["eval", "--workspace", dir, "--code", &code, "--json"])).unwrap();
    let assert_box = |verb: &str, boxes: &[[f64; 4]]| {
        let union = boxes.iter().copied().reduce(|a, b| {
            [a[0].min(b[0]), a[1].min(b[1]), a[2].max(b[2]), a[3].max(b[3])]
        });
        let actual: [f64; 4] = serde_json::from_value(out["result"][verb].clone()).unwrap();
        let same = actual.iter().zip(union.unwrap()).all(|(a, e)| (a - e).abs() < 0.02);
        assert!(same, "{what}: {verb} {actual:?}, query {union:?}");
    };
    assert_box("inspect", boxes);
    if let Some(boxes) = summary {
        assert_box("summary", boxes);
    }
}

#[test]
fn linked_column_is_as_wide_as_its_lead_in_every_verb() {
    let dir = hermetic_tempdir();
    let cad = dir.path().join("drawing.dxf");
    let linked = (COLUMN_LINES, COLUMN);
    for (what, blocks, entities, (lines, width)) in [
        ("linked", String::new(), linked_columns(), linked),
        ("linked in a block", block("NOTES", "", &linked_columns()), insert("NOTES", 1), linked),
        ("ordinary", String::new(), ordinary(), (TOTAL_LINES, TOTAL)),
    ] {
        save(&cad, &blocks, &entities);
        let found = queried(&cad, &[]);
        let second = found.iter().find(|(_, handle, _)| handle == "A2").expect("second column");
        assert_text_box(second.2, lines, width, what);
        let inspected = _rust_core::inspect_impl(path_str(&cad), "auto", true).unwrap();
        let text = inspected.texts.iter().find(|t| t.handle.as_deref() == Some("A2")).expect("inspected text");
        let near = |a: &[f64], b: &[f64]| a.iter().zip(b).all(|(a, b)| (a - b).abs() < 0.02);
        let [x0, y0, x1, y1] = second.2;
        assert!(near(&text.visual_bbox.expect("text box"), &second.2), "{what}: {:?}", text.visual_bbox);
        assert!(near(&[text.cx, text.cy], &[0.5 * (x0 + x1), 0.5 * (y0 + y1)]), "{what}: center");
        let boxes: Vec<_> = found.iter().map(|(_, _, b)| *b).collect();
        assert_same_bounds(&cad, &boxes, Some(&boxes), what);
        let (drawn, outside) = picture(&cad, &dir.path().join("out.svg"));
        assert_eq!((drawn.len(), outside), (lines + found.len() - 1, 0), "{what}: {drawn:?}");
    }
}

/// Handles of a drawing and of its external reference collide, so each needs its own links.
#[test]
fn linked_columns_of_an_xref_do_not_mix_with_those_of_the_host() {
    let [linked, plain] = [(COLUMN_LINES, COLUMN), (TOTAL_LINES, TOTAL)];
    for (what, host, child, expected) in [
        ("host links", linked_columns(), ordinary(), [linked, plain]),
        ("xref links", ordinary(), linked_columns(), [plain, linked]),
    ] {
        let dir = hermetic_tempdir();
        let cad = dir.path().join("host.dxf");
        save(&dir.path().join("child.dxf"), "", &child);
        save(&cad, &block("REF", "child.dxf", ""), &(host + &insert("REF", 1)));
        let found = queried(&cad, &[]);
        for (document, (lines, width)) in (0..).zip(expected) {
            let text = found.iter().find(|(id, handle, _)| (*id, handle.as_str()) == (document, "A2"));
            assert_text_box(text.expect("MTEXT A2").2, lines, width, &format!("{what}, document {document}"));
        }
        let boxes: Vec<_> = found.iter().map(|(_, _, b)| *b).collect();
        // `summary` leaves out the content of external references.
        let own: Vec<_> = found.iter().filter(|(id, _, _)| *id == 0).map(|(_, _, b)| *b).collect();
        assert_same_bounds(&cad, &boxes, Some(&own), what);
        let (drawn, outside) = picture(&cad, &dir.path().join("out.svg"));
        assert_eq!((drawn.len(), outside), (COLUMN_LINES + TOTAL_LINES + 1, 0), "{what}: {drawn:?}");
    }
}

/// A window query on an array measures the block once and skips the cells outside.
#[test]
fn window_on_an_array_finds_the_last_lines_of_a_linked_column() {
    let dir = hermetic_tempdir();
    let cad = dir.path().join("array.dxf");
    save(&dir.path().join("child.dxf"), "", &linked_columns());
    // Lines 3 to 5 of the second column in the first cell: below two lines of text.
    let window = ["--bbox", "71,-130,80,-115"];
    for (what, xref, content) in [("block", "", linked_columns()), ("xref", "child.dxf", String::new())] {
        save(&cad, &block("CELL", xref, &content), &insert("CELL", 8));
        let found = queried(&cad, &window);
        assert_eq!(found.len(), 1, "{what}: {found:?}");
        assert_text_box(found[0].2, COLUMN_LINES, COLUMN, what);
    }
}
