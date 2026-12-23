#![cfg(feature = "cli")]

use serde_json::{json, Value};
use std::io::Write;
use std::path::Path;
use std::process::{Command, Output, Stdio};

const DRAWING: &str = concat!(
    "0\nSECTION\n2\nHEADER\n9\n$ACADVER\n1\nAC1015\n0\nENDSEC\n",
    "0\nSECTION\n2\nENTITIES\n",
    "0\nTEXT\n8\n0\n67\n0\n410\nModel\n10\n10\n20\n10\n40\n2\n1\nONLY_MODEL_TOKEN\n",
    "0\nTEXT\n8\n0\n67\n1\n410\nLayout1\n10\n10\n20\n10\n40\n2\n1\nONLY_PAPER_TOKEN\n",
    "0\nENDSEC\n0\nEOF\n"
);

fn clean_command() -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_maiyulao-cad"));
    for (key, _) in std::env::vars_os() {
        let name = key.to_string_lossy();
        if name.starts_with("CADPEEK_") || name.starts_with("MAIYULAO_") {
            cmd.env_remove(key);
        }
    }
    cmd
}

fn cli(args: &[&str]) -> (Output, Value) {
    let out = clean_command().args(args).output().unwrap();
    let value = serde_json::from_slice(&out.stdout)
        .unwrap_or_else(|e| panic!("invalid CLI JSON ({e}): {out:?}"));
    (out, value)
}

fn mcp_query(file: &Path, layout: &str) -> (bool, Value) {
    mcp_query_with_protocol(file, layout, "2024-11-05")
}

fn mcp_query_with_protocol(file: &Path, layout: &str, protocol: &str) -> (bool, Value) {
    let args = json!({"file": file, "layout": layout, "text": "ONLY",
                      "offset": 1, "limit": 1});
    mcp_query_args(args, protocol)
}

fn mcp_query_args(args: Value, protocol: &str) -> (bool, Value) {
    let init = json!({
        "jsonrpc": "2.0", "id": 0, "method": "initialize",
        "params": {"protocolVersion": protocol, "capabilities": {},
                   "clientInfo": {"name": "catalog-layout-test", "version": "0"}}
    });
    let call = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
                      "params": {"name": "cad_query", "arguments": args}});
    let mut child = clean_command()
        .arg("mcp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    writeln!(child.stdin.take().unwrap(), "{init}\n{call}").unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "{out:?}");
    let reply = String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .find(|response| response["id"] == 1)
        .expect("MCP reply");
    let result = &reply["result"];
    let err = result["isError"].as_bool().unwrap_or(false);
    let value = serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap();
    if protocol == "2025-06-18" && !err {
        assert_eq!(result.get("structuredContent"), Some(&value));
    } else {
        assert!(result.get("structuredContent").is_none());
    }
    (err, value)
}

#[test]
fn directory_layout_search_does_not_use_catalog_built_for_another_layout() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::create_dir(root.join(".git")).unwrap();
    for filename in ["a.dxf", "b.dxf"] {
        std::fs::write(root.join(filename), DRAWING).unwrap();
    }
    let root_arg = root.to_str().unwrap();
    let query = |path, layout| {
        cli(&[
            "query", path, "--layout", layout, "--text", "ONLY",
            "--offset", "1", "--limit", "1", "--json",
        ])
    };

    let (out, before_index) = query(root_arg, "Model");
    assert!(out.status.success(), "{out:?}");
    assert_eq!(before_index["results"][0]["matched_snippet"], "ONLY_MODEL_TOKEN");
    assert_eq!(before_index["results"][0]["rel_path"], "b.dxf");
    assert_eq!(before_index["total_hits"], 2);
    assert_eq!(before_index["matched_drawings"], 2);
    assert_eq!(before_index["offset"], 1);
    assert_eq!(before_index["truncated"], false);
    assert_eq!(before_index.get("doc_id"), Some(&Value::Null));

    let (out, _) = cli(&["inspect", root_arg, "--layout", "Layout1", "--json"]);
    assert!(out.status.success(), "{out:?}");
    let standalone = root.join(".cadpeek_catalog");
    assert!(standalone.join("catalog_search.jsonl").is_file());

    for layout in ["Model", "mOdEl"] {
        let (out, value) = query(root_arg, layout);
        assert!(out.status.success(), "{out:?}");
        assert_eq!(value, before_index);
        assert_eq!(mcp_query(root, layout), (false, before_index.clone()));
    }
    assert_eq!(
        mcp_query_with_protocol(root, "Model", "2025-06-18"),
        (false, before_index.clone()),
    );

    let (out, paper) = query(root_arg, "Layout1");
    assert!(out.status.success(), "{out:?}");
    assert_eq!(paper["results"][0]["matched_snippet"], "ONLY_PAPER_TOKEN");
    assert_eq!(mcp_query(root, "Layout1"), (false, paper));

    let (out, default) = cli(&["query", root_arg, "--text", "ONLY", "--offset", "1", "--limit", "1", "--json"]);
    assert!(out.status.success(), "{out:?}");
    assert_eq!(default["results"][0]["matched_snippet"], "ONLY_PAPER_TOKEN");
    assert_eq!(default["catalog_dir"], standalone.to_str().unwrap());
    assert_eq!(default["total_hits"], 2);
    for layout in ["auto", "AuTo", ""] {
        let (out, value) = query(root_arg, layout);
        assert!(out.status.success(), "{out:?}");
        assert_eq!(value, default);
        assert_eq!(mcp_query(root, layout), (false, default.clone()));
    }
    let (out, standalone_auto) = query(standalone.to_str().unwrap(), "auto");
    assert!(out.status.success(), "{out:?}");
    assert_eq!(standalone_auto, default);

    for (path, layout, hint) in [
        (standalone.as_path(), "Model", "standalone catalog"),
        (standalone.as_path(), "all", "requires one layout"),
        (root, "all", "requires one layout"),
    ] {
        let (out, bad_layout) = query(path.to_str().unwrap(), layout);
        assert!(!out.status.success(), "{bad_layout}");
        assert_eq!(bad_layout["error_code"], "INVALID_ARGS", "{bad_layout}");
        assert!(bad_layout["message"].as_str().unwrap().contains(hint));
        let (is_error, mcp_error) = mcp_query(path, layout);
        assert!(is_error, "{mcp_error}");
        assert_eq!(mcp_error["error_code"], "INVALID_ARGS", "{mcp_error}");
    }

    // A real drawing directory can also contain a catalog at its root.
    let (out, _) = cli(&[
        "inspect", root_arg, "-o", root_arg, "--layout", "Layout1", "--json",
    ]);
    assert!(out.status.success(), "{out:?}");
    assert!(root.join("catalog_search.jsonl").is_file());
    let (out, colocated) = query(root_arg, "Model");
    assert!(out.status.success(), "{out:?}");
    assert_eq!(colocated, before_index);
    assert_eq!(mcp_query(root, "Model"), (false, before_index));
    let (out, colocated_auto) = query(root_arg, "auto");
    assert!(out.status.success(), "{out:?}");
    assert_eq!(colocated_auto["catalog_dir"], root_arg);
    assert_eq!(colocated_auto["results"][0]["matched_snippet"], "ONLY_PAPER_TOKEN");
    assert_eq!(mcp_query(root, "auto"), (false, colocated_auto));

    let first_drawing = root.join("a.dxf");
    let (out, both) = cli(&["query", first_drawing.to_str().unwrap(), "--layout", "all", "--text", "ONLY", "--json"]);
    assert!(out.status.success(), "{out:?}");
    let both = both.to_string();
    assert!(both.contains("ONLY_MODEL_TOKEN") && both.contains("ONLY_PAPER_TOKEN"), "{both}");
}

#[test]
fn catalog_search_reports_drawings_that_failed_to_index() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::create_dir(root.join(".git")).unwrap();
    for name in ["good_a.dxf", "good_b.dxf"] {
        std::fs::write(root.join(name), DRAWING).unwrap();
    }
    for name in ["bad_z.dxf", "bad_a.dxf"] {
        std::fs::write(root.join(name), "not a dxf drawing\n").unwrap();
    }

    let root_arg = root.to_str().unwrap();
    let query = |path, text, regex| {
        let mut args = vec![
            "query", path, "--text", text, "--offset", "1", "--limit", "1", "--json",
        ];
        if regex {
            args.push("--regex");
        }
        let (out, value) = cli(&args);
        assert!(out.status.success(), "{out:?}");
        value
    };
    let check_failures = |value: &Value| {
        assert_eq!(value["total_drawings_searched"], 2, "{value}");
        assert_eq!(value["failed_drawings"], 2, "{value}");
        assert_eq!(value["degraded"], true, "{value}");
        assert_eq!(value["degraded_reasons"], json!(["search_failed_files(2)"]));
        let files = value["failed_files"].as_array().unwrap();
        assert_eq!(files.len(), 2);
        for (row, name) in files.iter().zip(["bad_a.dxf", "bad_z.dxf"]) {
            assert_eq!(row["rel_path"], name);
            assert!(!row["error"].as_str().unwrap().is_empty());
        }
    };

    let live = query(root_arg, "ONLY", false);
    check_failures(&live);
    assert_eq!(live["matched_drawings"], 2);
    assert_eq!(live["results"][0]["rel_path"], "good_b.dxf");
    assert_eq!(mcp_query(root, "auto"), (false, live));

    let (out, built) = cli(&["inspect", root_arg, "--json"]);
    assert!(out.status.success(), "{out:?}");
    assert_eq!(built["succeeded"], 2, "{built}");
    assert_eq!(built["failed"], 2, "{built}");

    let indexed = query(root_arg, "ONLY", false);
    check_failures(&indexed);
    assert_eq!(indexed["matched_drawings"], 2);
    assert_eq!(indexed["results"][0]["rel_path"], "good_b.dxf");
    assert_eq!(mcp_query(root, "auto"), (false, indexed.clone()));
    assert_eq!(
        mcp_query_with_protocol(root, "auto", "2025-06-18"),
        (false, indexed)
    );

    let standalone = root.join(".cadpeek_catalog");
    assert!(standalone.join("catalog_search.jsonl").is_file());
    let no_match = query(standalone.to_str().unwrap(), "^NEVER_MATCHES$", true);
    assert_eq!(no_match["catalog_dir"], standalone.to_str().unwrap());
    check_failures(&no_match);
    assert_eq!(no_match["matched_drawings"], 0);
    assert_eq!(no_match["results"], json!([]));
}

#[test]
fn capped_index_keeps_coverage_warning_separate_from_search_pagination() {
    use acadrust::entities::{EntityType, Text};
    use acadrust::types::Vector3;
    use acadrust::CadDocument;
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    std::fs::create_dir(dir.join(".git")).unwrap();
    for (name, label) in [("a.dxf", "ALPHA"), ("b.dxf", "ALPHA"), ("c.dxf", "BETA")] {
        let mut doc = CadDocument::new();
        doc.add_entity(EntityType::Text(
            Text::with_value(label.to_string(), Vector3::new(0.0, 0.0, 0.0)).with_height(5.0),
        )).unwrap();
        acadrust::DxfWriter::new(&doc).write_to_file(&dir.join(name)).unwrap();
    }
    let search = |path: &Path, text: &str| {
        let (out, value) = cli(&["query", path.to_str().unwrap(), "--text", text, "--limit", "1", "--json"]);
        assert!(out.status.success(), "{out:?}");
        let args = json!({"file": path, "text": text, "limit": 1});
        for protocol in ["2024-11-05", "2025-06-18"] {
            assert_eq!(mcp_query_args(args.clone(), protocol), (false, value.clone()));
        }
        value
    };
    let live = search(dir, "BETA");
    assert_eq!(live["matched_drawings"], 1);
    assert_eq!(live["degraded"], false);
    let root = dir.to_str().unwrap();
    let (built, _) = cli(&["inspect", root, "--max-files", "2", "--json"]);
    assert!(built.status.success(), "{built:?}");
    let catalog = dir.join(".cadpeek_catalog");
    for path in [dir, catalog.as_path()] {
        for (text, matched, truncated) in [("BETA", 0, false), ("ALPHA", 2, true)] {
            let result = search(path, text);
            assert_eq!(result["total_drawings_searched"], 2);
            assert_eq!(result["matched_drawings"], matched);
            assert_eq!(result["truncated"], truncated);
            assert_eq!(result["degraded"], true);
            assert_eq!(result["degraded_reasons"], json!(["max_files_truncated(limit=2,total=3)"]));
        }
    }
    // Optional legacy metadata is best-effort; a valid manifest and index still work.
    let header_path = catalog.join("catalog.json");
    let original = std::fs::read_to_string(&header_path).unwrap();
    for (invalid, degraded) in [
        (json!(null), false),
        (json!("legacy"), false),
        (json!({}), false),
        (json!(true), false),
        (json!(42), false),
        (json!([42, "max_files_truncated(limit=2,total=3)"]), true),
    ] {
        let mut header: Value = serde_json::from_str(&original).unwrap();
        header["degraded_reasons"] = invalid;
        std::fs::write(&header_path, serde_json::to_vec(&header).unwrap()).unwrap();
        let result = search(dir, "ALPHA");
        assert_eq!(result["matched_drawings"], 2);
        assert_eq!(result["truncated"], true);
        assert_eq!(result["degraded"], degraded);
    }
    std::fs::write(&header_path, original).unwrap();

    // Historical standalone JSONL has no build metadata; never guess coverage.
    let legacy = tmp.path().join("legacy");
    std::fs::create_dir(&legacy).unwrap();
    std::fs::copy(catalog.join("catalog_search.jsonl"), legacy.join("catalog_search.jsonl")).unwrap();
    let historical = search(&legacy, "BETA");
    assert_eq!(historical["matched_drawings"], 0);
    assert_eq!(historical["degraded"], false);
    let (rebuilt, _) = cli(&["inspect", root, "--json"]);
    assert!(rebuilt.status.success(), "{rebuilt:?}");
    let complete = search(dir, "BETA");
    assert_eq!(complete["matched_drawings"], 1);
    assert_eq!(complete["degraded"], false);
}
