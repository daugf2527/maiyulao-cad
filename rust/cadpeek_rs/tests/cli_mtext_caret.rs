#![cfg(feature = "cli")]
//! `^J` and `^I` in the text of an MTEXT are characters. Only a DXF file writes control
//! characters in this way.

use serde_json::{json, Value};
use std::path::Path;

pub mod support;
use support::{hermetic_cmd, hermetic_tempdir, path_str};

fn run(args: &[&str]) -> Vec<u8> {
    let out = hermetic_cmd().args(args).output().expect("run CLI");
    assert!(out.status.success(), "{args:?}: {}", String::from_utf8_lossy(&out.stderr));
    out.stdout
}

fn query(cad: &Path) -> String {
    let found: Value =
        serde_json::from_slice(&run(&["query", path_str(cad), "--type", "MTEXT", "--json"])).unwrap();
    found["entities"][0]["text"].as_str().unwrap().to_owned()
}

/// The pieces of text in the picture. A line without formatting is one piece.
fn picture(cad: &Path, svg: &Path) -> Vec<String> {
    run(&["render", path_str(cad), "-o", path_str(svg)]);
    let texts = regex::Regex::new("<text[^>]*>([^<]*)</text>").unwrap();
    let picture = std::fs::read_to_string(svg).unwrap();
    texts.captures_iter(&picture).map(|c| c[1].to_owned()).collect()
}

#[test]
fn typed_carets_stay_text() {
    for text in ["Caret A^JB C^ID", "E^MF ^J", "Power 2^16 and 10^12"] {
        for ext in ["dwg", "dxf"] {
            let dir = hermetic_tempdir();
            let (input, cad) = (dir.path().join("in.json"), dir.path().join(format!("out.{ext}")));
            let entity = json!({"type": "mtext", "at": [0, 0], "height": 10, "width": 300, "value": text});
            std::fs::write(&input, json!({"units": "mm", "entities": [entity]}).to_string()).unwrap();
            run(&["annotate", "--create", path_str(&input), "-o", path_str(&cad)]);
            assert_eq!(query(&cad), text, "{ext}");
            assert_eq!(picture(&cad, &dir.path().join("out.svg")), [text], "{ext}");
        }
    }
}

#[test]
fn control_characters_of_a_dxf_file_still_count() {
    let dir = hermetic_tempdir();
    let (input, cad) = (dir.path().join("in.json"), dir.path().join("out.dxf"));
    let entity = json!({"type": "mtext", "at": [0, 0], "height": 10, "width": 300, "value": "A^JB C^ID"});
    std::fs::write(&input, json!({"units": "mm", "entities": [entity]}).to_string()).unwrap();
    run(&["annotate", "--create", path_str(&input), "-o", path_str(&cad)]);
    // The file writes a typed caret as `^ `. Without that space the pair is a control character.
    let file = std::fs::read_to_string(&cad).unwrap();
    assert_eq!(file.matches("A^ JB C^ ID").count(), 1);
    let controls = dir.path().join("controls.dxf");
    std::fs::write(&controls, file.replace("A^ JB C^ ID", "A^JB C^ID")).unwrap();
    assert_eq!(query(&controls), "A\nB C D");
    assert_eq!(picture(&controls, &dir.path().join("out.svg")), ["A", "B C D"]);
}
