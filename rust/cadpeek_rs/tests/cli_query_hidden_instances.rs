#![cfg(feature = "cli")]
//! `query --instances --include-hidden` must count the same INSERTs with and without `--json`.

use serde_json::Value;
use std::path::Path;

pub mod support;
use support::{hermetic_cmd, hermetic_tempdir, path_str};

const DXF: &str = concat!(
    "0\nSECTION\n2\nHEADER\n9\n$ACADVER\n1\nAC1009\n0\nENDSEC\n",
    "0\nSECTION\n2\nTABLES\n0\nTABLE\n2\nLAYER\n70\n2\n",
    "0\nLAYER\n2\n0\n70\n0\n62\n7\n6\nCONTINUOUS\n",
    "0\nLAYER\n2\nFROZEN\n70\n1\n62\n7\n6\nCONTINUOUS\n",
    "0\nENDTAB\n0\nENDSEC\n",
    "0\nSECTION\n2\nBLOCKS\n0\nBLOCK\n8\n0\n2\nSYMBOL\n70\n0\n10\n0\n20\n0\n",
    "3\nSYMBOL\n0\nCIRCLE\n8\n0\n10\n0\n20\n0\n40\n1\n0\nENDBLK\n8\n0\n0\nENDSEC\n",
    "0\nSECTION\n2\nENTITIES\n",
    "0\nINSERT\n8\n0\n2\nSYMBOL\n10\n0\n20\n0\n",
    "0\nINSERT\n8\nFROZEN\n2\nSYMBOL\n10\n50\n20\n0\n",
    "0\nENDSEC\n0\nEOF\n"
);

fn query(file: &Path, extra: &[&str]) -> String {
    let out = hermetic_cmd()
        .args(["query", path_str(file), "--layout", "Model", "--instances"])
        .args(extra)
        .output()
        .expect("run CLI");
    assert!(out.status.success(), "{extra:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8(out.stdout).expect("UTF-8 CLI output")
}

#[test]
fn text_and_json_count_the_same_hidden_instances() {
    let dir = hermetic_tempdir();
    let file = dir.path().join("blocks.dxf");
    std::fs::write(&file, DXF).expect("write fixture");

    for (flags, total) in [(vec![], 1), (vec!["--include-hidden"], 2)] {
        let json = query(&file, &[flags.as_slice(), &["--json"]].concat());
        let page: Value = serde_json::from_str(&json).expect("pure JSON");
        assert_eq!(page["total"], total, "{flags:?}: {json}");

        let text = query(&file, &flags);
        assert!(
            text.lines().next().is_some_and(|line| line.contains(&format!("| Instances: {total} ("))),
            "{flags:?}: {text}"
        );
        assert_eq!(text.contains("| FROZEN |"), total == 2, "{flags:?}: {text}");
    }
}

#[test]
fn instances_with_an_entity_type_are_refused_as_a_usage_error() {
    let dir = hermetic_tempdir();
    let file = dir.path().join("blocks.dxf");
    std::fs::write(&file, DXF).expect("write fixture");

    for flags in [
        &["--type", "LINE", "--instances"][..],
        &["--type", "INSERT,LINE"],
    ] {
        let out = hermetic_cmd()
            .args(["query", path_str(&file), "--json"])
            .args(flags)
            .output()
            .expect("run CLI");
        assert_eq!(out.status.code(), Some(2), "{flags:?}");
        let body: Value = serde_json::from_slice(&out.stdout).expect("pure JSON");
        assert_eq!(body["error_code"], "INVALID_ARGS", "{flags:?}: {body}");
        assert_eq!(
            body["message"],
            "InvalidArgs: query INSERT instances separately from expanded entity types",
            "{flags:?}"
        );
    }
}
