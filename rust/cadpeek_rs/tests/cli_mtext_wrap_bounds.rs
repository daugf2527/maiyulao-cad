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
