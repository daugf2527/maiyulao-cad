#![cfg(feature = "cli")]
//! A viewer drops a space at the start or end of an SVG `<text>`, but `textLength` includes it.

use serde_json::json;

pub mod support;
use support::{hermetic_cmd, hermetic_tempdir, path_str};

#[test]
fn a_space_beside_a_formatting_code_stays_in_the_svg() {
    let dir = hermetic_tempdir();
    let (input, cad, svg) = (dir.path().join("in.json"), dir.path().join("out.dxf"), dir.path().join("out.svg"));
    let entity = json!({"type": "mtext", "at": [0, 0], "height": 10, "width": 400, "value": "Red QQQQ plain QQQQ end"});
    std::fs::write(&input, json!({"units": "mm", "entities": [entity]}).to_string()).unwrap();
    let run = |args: &[&str]| {
        let out = hermetic_cmd().args(args).output().expect("run CLI");
        assert!(out.status.success(), "{args:?}: {}", String::from_utf8_lossy(&out.stderr));
    };
    run(&["annotate", "--create", path_str(&input), "-o", path_str(&cad)]);
    // `annotate` writes no formatting codes.
    let file = std::fs::read_to_string(&cad).unwrap();
    assert_eq!(file.matches("Red QQQQ plain QQQQ end").count(), 1);
    std::fs::write(&cad, file.replace("Red QQQQ plain QQQQ end", r"Red {\C1;S275} plain{\C1; end}")).unwrap();
    run(&["render", path_str(&cad), "-o", path_str(&svg)]);

    let picture = std::fs::read_to_string(&svg).unwrap();
    let texts = regex::Regex::new("<text([^>]*)>([^<]*)</text>").unwrap();
    let texts: Vec<(String, bool)> = texts
        .captures_iter(&picture)
        .map(|c| (c[2].to_owned(), c[1].contains("xml:space=\"preserve\"")))
        .collect();
    let expected = [("Red ", true), ("S275", false), (" plain", true), (" end", true)];
    assert_eq!(texts, expected.map(|(text, kept)| (text.to_owned(), kept)));
}
