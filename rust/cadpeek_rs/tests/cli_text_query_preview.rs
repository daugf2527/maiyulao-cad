#![cfg(feature = "cli")]

use serde_json::Value;
use std::fmt::Write as _;
use std::path::Path;
use std::process::Command;

fn run(verb: &str, file: &Path, args: &[&str], extra: &[&str]) -> String {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_maiyulao-cad"));
    for (key, _) in std::env::vars_os() {
        let name = key.to_string_lossy();
        if name.starts_with("CADPEEK_") || name.starts_with("MAIYULAO_") {
            cmd.env_remove(&key);
        }
    }
    let out = cmd
        .arg(verb)
        .arg(file)
        .args(args)
        .args(["--layout", "Model"])
        .args(extra)
        .output()
        .expect("run CLI");
    assert!(
        out.status.success(),
        "{verb} {args:?} {extra:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).expect("UTF-8 CLI output")
}

#[test]
fn text_query_preview_discloses_display_cap_without_changing_the_page() {
    let dir = tempfile::tempdir().expect("temporary drawing directory");
    std::fs::create_dir(dir.path().join(".git")).expect("bound rule-pack discovery");
    let file = dir.path().join("preview.dxf");
    let mut dxf = String::from(concat!(
        "0\nSECTION\n2\nHEADER\n9\n$ACADVER\n1\nAC1009\n0\nENDSEC\n",
        "0\nSECTION\n2\nBLOCKS\n0\nBLOCK\n8\n0\n2\nSYMBOL\n70\n0\n10\n0\n20\n0\n",
        "3\nSYMBOL\n0\nCIRCLE\n8\n0\n10\n0\n20\n0\n40\n0.2\n0\nENDBLK\n8\n0\n0\nENDSEC\n",
        "0\nSECTION\n2\nENTITIES\n"
    ));
    for i in 0..60 {
        let x = i * 3;
        write!(
            dxf,
            concat!(
                "0\nLINE\n8\n0\n10\n{}\n20\n0\n11\n{}\n21\n0\n",
                "0\nTEXT\n8\n0\n10\n{}\n20\n1\n40\n1\n1\nMATCH_{}\n",
                "0\nINSERT\n8\n0\n2\nSYMBOL\n10\n{}\n20\n3\n"
            ),
            x,
            x + 1,
            x,
            i,
            x
        )
        .unwrap();
    }
    dxf.push_str("0\nENDSEC\n0\nEOF\n");
    std::fs::write(&file, dxf).expect("write fixture");

    for (verb, args, data) in [
        ("query", &["--type", "LINE"][..], "entities"),
        ("query", &["--instances"][..], "instances"),
        ("query", &["--type", "ANY_TEXT"][..], "entities"),
    ] {
        for limit in [49, 50, 51, 60] {
            let limit_flag = limit.to_string();
            let text = run(verb, &file, args, &["--limit", &limit_flag]);
            let rows = text
                .lines()
                .filter(|line| line.trim_start().starts_with(|c: char| c.is_ascii_digit()))
                .count();
            assert_eq!(rows, limit.min(50), "{verb} {args:?}: {text}");
            assert!(
                text.lines().next().unwrap().contains(&format!(
                    "returned={limit}, truncated={}",
                    limit < 60
                )),
                "{verb} {args:?}: {text}"
            );
            if limit > 50 {
                let note = format!(
                    "Showing first 50 of {limit} rows on this page. Use --json to see all rows on this page."
                );
                assert_eq!(
                    text.lines().nth(1).map(str::trim),
                    Some(note.as_str()),
                    "{verb} {args:?}: {text}"
                );
            } else {
                assert!(!text.contains("Showing first"), "{verb} {args:?}: {text}");
            }
            let json = run(verb, &file, args, &["--limit", &limit_flag, "--json"]);
            let page: Value = serde_json::from_str(&json).expect("pure JSON");
            assert_eq!(page["returned"], limit);
            assert_eq!(page["truncated"], limit < 60);
            assert_eq!(page[data].as_array().unwrap().len(), limit);
        }
    }
}
