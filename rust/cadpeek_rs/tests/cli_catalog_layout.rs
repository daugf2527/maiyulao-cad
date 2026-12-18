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
    let init = json!({
        "jsonrpc": "2.0", "id": 0, "method": "initialize",
        "params": {"protocolVersion": protocol, "capabilities": {},
                   "clientInfo": {"name": "catalog-layout-test", "version": "0"}}
    });
    let args = json!({"file": file, "layout": layout, "text": "ONLY",
                      "offset": 1, "limit": 1});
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
