#![cfg(feature = "cli")]
//! A single-line TEXT keeps its leading whitespace (ASCII or the full-width `U+3000` of a CJK
//! paragraph indent): AutoCAD advances the pen over it before the first glyph, so `query`
//! reports it, its box grows by it and the render draws the line indented. Only whitespace-only
//! text is dropped, and only trailing whitespace is cut, as on the DIMENSION text path.

use serde_json::{json, Value};

pub mod support;
use support::{hermetic_cmd, hermetic_tempdir, path_str};

const H: f64 = 2.5;
const CJK_INDENTED: &str = "\u{3000}\u{3000}1.本工程设计标高±0.000";
const CJK_PLAIN: &str = "1.本工程设计标高±0.000";
const ASCII_INDENTED: &str = "    2.Concrete grade C30";
const ASCII_PLAIN: &str = "2.Concrete grade C30";
const RIGHT_INDENTED: &str = "\u{3000}\u{3000}R";
/// `annotate` refuses to author whitespace-only text (it would draw nothing), but a drawing from
/// another CAD can still carry one, so the fixture writes a placeholder and swaps the stored value.
const WHITESPACE_ONLY: &str = "\u{3000} \u{3000}";
const WHITESPACE_PLACEHOLDER: &str = "WhitespaceOnlyPlaceholder";

fn run(args: &[&str]) -> Vec<u8> {
    let out = hermetic_cmd().args(args).output().expect("run CLI");
    assert!(out.status.success(), "{args:?}: {}", String::from_utf8_lossy(&out.stderr));
    out.stdout
}

fn drawing(dir: &std::path::Path) -> std::path::PathBuf {
    let (spec, cad) = (dir.join("in.json"), dir.join("notes.dxf"));
    let text = |at: [f64; 2], value: &str| json!({"type": "text", "at": at, "value": value, "height": H});
    let right = |value: &str| json!({"type": "text", "at": [50.0, 40.0], "value": value, "height": H, "align": "right"});
    let entities = json!([
        text([0.0, 0.0], CJK_INDENTED),
        text([0.0, 10.0], CJK_PLAIN),
        text([0.0, 20.0], ASCII_INDENTED),
        text([0.0, 30.0], ASCII_PLAIN),
        right(RIGHT_INDENTED),
        right("R"),
        text([0.0, 60.0], WHITESPACE_PLACEHOLDER),
        text([0.0, 70.0], "Tail\u{3000} "),
    ]);
    std::fs::write(&spec, json!({"units": "mm", "entities": entities}).to_string()).unwrap();
    run(&["annotate", "--create", path_str(&spec), "-o", path_str(&cad)]);
    let dxf = std::fs::read_to_string(&cad).unwrap();
    // DXF lines end in CRLF as AutoCAD writes them; keep whichever ending the writer used.
    let eol = if dxf.contains("\r\n") { "\r\n" } else { "\n" };
    let stored = format!("{eol}{WHITESPACE_PLACEHOLDER}{eol}");
    assert_eq!(dxf.matches(&stored).count(), 1, "the placeholder is stored once as a TEXT value");
    std::fs::write(&cad, dxf.replace(&stored, &format!("{eol}{WHITESPACE_ONLY}{eol}"))).unwrap();
    cad
}

#[test]
fn annotate_refuses_to_author_whitespace_only_text() {
    let dir = hermetic_tempdir();
    let (spec, cad) = (dir.path().join("in.json"), dir.path().join("blank.dxf"));
    let entities = json!([{"type": "text", "at": [0.0, 0.0], "value": WHITESPACE_ONLY, "height": H}]);
    std::fs::write(&spec, json!({"units": "mm", "entities": entities}).to_string()).unwrap();
    let out = hermetic_cmd().args(["annotate", "--create", path_str(&spec), "-o", path_str(&cad)]).output().unwrap();
    assert!(!out.status.success(), "whitespace-only text is refused");
    assert!(String::from_utf8_lossy(&out.stderr).contains("text requires 1..255 printable"));
    assert!(!cad.exists());
}

fn bbox_of<'a>(entities: &'a [Value], text: &str) -> [f64; 4] {
    let e = entities
        .iter()
        .find(|e| e["text"] == text)
        .unwrap_or_else(|| panic!("query reports {text:?}: {entities:?}"));
    let b: Vec<f64> = e["bbox"].as_array().unwrap().iter().map(|v| v.as_f64().unwrap()).collect();
    [b[0], b[1], b[2], b[3]]
}

#[test]
fn query_keeps_the_leading_indent_of_single_line_text_in_its_text_and_box() {
    let dir = hermetic_tempdir();
    let cad = drawing(dir.path());
    let out: Value = serde_json::from_slice(&run(&["query", path_str(&cad), "--type", "TEXT", "--json"])).unwrap();
    let entities = out["entities"].as_array().unwrap().clone();
    let texts: Vec<&str> = entities.iter().map(|e| e["text"].as_str().unwrap()).collect();

    // Whitespace-only text draws nothing; trailing whitespace is not content.
    assert_eq!(entities.len(), 7, "{texts:?}");
    assert!(texts.contains(&"Tail"), "{texts:?}");

    // Left-aligned: same start, the indented box reaches further by the indent's advance.
    for (indented, plain, min_shift) in [(CJK_INDENTED, CJK_PLAIN, 2.0 * 0.5 * H), (ASCII_INDENTED, ASCII_PLAIN, 4.0 * 0.2 * H)] {
        let (a, b) = (bbox_of(&entities, indented), bbox_of(&entities, plain));
        assert!((a[0] - b[0]).abs() < 1e-9, "{indented:?} starts at the insertion point: {a:?} vs {b:?}");
        assert!(a[2] - b[2] >= min_shift, "{indented:?} box keeps its indent: {a:?} vs {b:?}");
    }

    // Right-aligned: the end stays on the alignment point and the indent widens to the left.
    let (a, b) = (bbox_of(&entities, RIGHT_INDENTED), bbox_of(&entities, "R"));
    assert!((a[2] - b[2]).abs() < 1e-9 && (a[2] - 50.0).abs() < 1e-9, "{a:?} vs {b:?}");
    assert!(b[0] - a[0] >= 2.0 * 0.5 * H, "right-aligned indent widens leftwards: {a:?} vs {b:?}");
}

#[test]
fn render_draws_the_leading_indent_of_single_line_text() {
    let dir = hermetic_tempdir();
    let cad = drawing(dir.path());
    let svg = dir.path().join("notes.svg");
    run(&["render", path_str(&cad), "-o", path_str(&svg)]);

    let picture = std::fs::read_to_string(&svg).unwrap();
    let re = regex::Regex::new("<text([^>]*)>([^<]*)</text>").unwrap();
    let texts: Vec<(String, String)> =
        re.captures_iter(&picture).map(|c| (c[2].to_owned(), c[1].to_owned())).collect();
    let attrs = |text: &str| {
        texts
            .iter()
            .find(|(t, _)| t == text)
            .map(|(_, a)| a.clone())
            .unwrap_or_else(|| panic!("SVG draws {text:?}: {texts:?}"))
    };
    let text_length = |text: &str| -> f64 {
        let a = attrs(text);
        let v = regex::Regex::new(r#"textLength="([-\d.]+)""#).unwrap().captures(&a).expect("textLength")[1].to_owned();
        v.parse().unwrap()
    };

    for (indented, plain) in [(CJK_INDENTED, CJK_PLAIN), (ASCII_INDENTED, ASCII_PLAIN), (RIGHT_INDENTED, "R")] {
        assert!(text_length(indented) > text_length(plain), "{indented:?} keeps its indent advance");
    }
    // A viewer collapses leading ASCII spaces unless told to keep them.
    assert!(attrs(ASCII_INDENTED).contains("xml:space=\"preserve\""));
    assert!(texts.iter().any(|(t, _)| t == "Tail"), "{texts:?}");
    assert!(!texts.iter().any(|(t, _)| t.trim().is_empty()), "whitespace-only text draws nothing: {texts:?}");
}
