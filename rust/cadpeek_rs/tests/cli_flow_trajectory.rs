#![cfg(feature = "cli")]
//! Integration tests verifying project-wide execution-step trajectory (`flow.trajectory`),
//! per-node rate limiting, payload compression, and `identity.summary` contract compatibility
//! across CLI and MCP transports when `CADPEEK_TRACE_JSONL` is enabled.

use serde_json::Value;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const BIN: &str = env!("CARGO_BIN_EXE_maiyulao-cad");

const IDENTITY_SUMMARY_FIELDS: [&str; 12] = [
    "verb",
    "transport",
    "identity_computes",
    "identity_cold_paths",
    "host_hashes",
    "child_hashes",
    "hashed_bytes",
    "stats",
    "xref_replays",
    "child_parses",
    "identity_us",
    "total_us",
];

fn hermetic_cmd() -> Command {
    let mut cmd = Command::new(BIN);
    for (key, _) in std::env::vars_os() {
        let k = key.to_string_lossy();
        if k.starts_with("CADPEEK_") || k.starts_with("MAIYULAO_") {
            cmd.env_remove(&key);
        }
    }
    cmd
}

fn temp_ws() -> tempfile::TempDir {
    let tmp = match tempfile::TempDir::new() {
        Ok(d) => d,
        Err(err) => panic!("tempdir failed: {err}"),
    };
    if let Err(err) = std::fs::create_dir(tmp.path().join(".git")) {
        panic!("create .git boundary failed: {err}");
    }
    tmp
}

fn write_sample_dxf(dir: &Path) -> PathBuf {
    let mut out = String::from(
        "0\nSECTION\n2\nHEADER\n9\n$ACADVER\n1\nAC1009\n9\n$INSUNITS\n70\n4\n0\nENDSEC\n\
         0\nSECTION\n2\nENTITIES\n",
    );
    // Closed room (4 walls) + 20 extra lines to exercise hot-loop `render.visit` rate limiting.
    let segments = [
        (0, 0, 200, 0),
        (200, 0, 200, 150),
        (200, 150, 0, 150),
        (0, 150, 0, 0),
    ];
    for (x1, y1, x2, y2) in segments {
        out.push_str(&format!(
            "0\nLINE\n8\nWALL\n10\n{x1}\n20\n{y1}\n30\n0\n11\n{x2}\n21\n{y2}\n31\n0\n"
        ));
    }
    for i in 0..20 {
        let y = 10 + i * 5;
        out.push_str(&format!(
            "0\nLINE\n8\nGRID\n10\n0\n20\n{y}\n30\n0\n11\n200\n21\n{y}\n31\n0\n"
        ));
    }
    out.push_str("0\nTEXT\n8\nNOTE\n10\n50\n20\n50\n30\n0\n40\n10\n1\nROOM_A\n");
    out.push_str("0\nENDSEC\n0\nEOF\n");
    let path = dir.join("sample.dxf");
    if let Err(err) = std::fs::write(&path, out) {
        panic!("write sample.dxf failed: {err}");
    }
    path
}

fn read_trace_records(path: &Path) -> Vec<Value> {
    let text = match std::fs::read_to_string(path) {
        Ok(s) => s,
        Err(err) => panic!("read trace {} failed: {err}", path.display()),
    };
    text.lines()
        .filter(|l| !l.trim().is_empty())
        .map(|line| {
            let rec: Value = match serde_json::from_str(line) {
                Ok(v) => v,
                Err(err) => panic!("invalid trace jsonl ({err}): {line}"),
            };
            assert!(
                rec.get("data").is_some_and(Value::is_object),
                "trace record data must be JSON object: {rec}"
            );
            rec
        })
        .collect()
}

fn nodes_of(records: &[Value], node: &str) -> Vec<Value> {
    records
        .iter()
        .filter(|r| r["node"].as_str() == Some(node))
        .map(|r| r["data"].clone())
        .collect()
}

fn assert_identity_summary_contract(records: &[Value], verb: &str, transport: &str) {
    let summaries = nodes_of(records, "identity.summary");
    assert_eq!(summaries.len(), 1, "expected 1 identity.summary for {transport}/{verb}");
    let Some(obj) = summaries[0].as_object() else {
        panic!("identity.summary data is not object");
    };
    let keys: Vec<&str> = obj.keys().map(String::as_str).collect();
    assert_eq!(keys, IDENTITY_SUMMARY_FIELDS);
    assert_eq!(obj["verb"], verb);
    assert_eq!(obj["transport"], transport);
}

fn step_list(traj: &Value) -> Vec<&str> {
    let Some(arr) = traj["steps"].as_array() else {
        panic!("flow.trajectory missing steps array: {traj}");
    };
    arr.iter().filter_map(Value::as_str).collect()
}

#[test]
fn cli_flow_trajectory_tracks_pipeline_steps_and_rate_limits_hot_nodes() {
    let ws = temp_ws();
    let dxf = write_sample_dxf(ws.path());
    let dxf_str = dxf.to_string_lossy().into_owned();
    let out_jpg = ws.path().join("out.jpg");
    let out_jpg_str = out_jpg.to_string_lossy().into_owned();

    let cases: [(&str, Vec<&str>, &[&str]); 4] = [
        ("inspect", vec!["inspect", &dxf_str, "--json"], &["doc.load", "inspect.run"]),
        ("query", vec!["query", &dxf_str, "--limit", "5", "--json"], &["doc.load", "scene.build", "query.filter"]),
        ("measure", vec!["measure", &dxf_str, "--json"], &["doc.load", "scene.build", "measure.compute"]),
        ("render", vec!["render", &dxf_str, "-o", &out_jpg_str, "--json"], &["render.out"]),
    ];

    for (verb, args, expected_stages) in cases {
        let trace = ws.path().join(format!("trace-{verb}.jsonl"));
        let out = match hermetic_cmd()
            .args(&args)
            .env("CADPEEK_TRACE_JSONL", &trace)
            .output()
        {
            Ok(o) => o,
            Err(err) => panic!("spawn cli {verb} failed: {err}"),
        };
        assert!(
            out.status.success(),
            "cli {verb} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let records = read_trace_records(&trace);
        assert_identity_summary_contract(&records, verb, "cli");

        let trajs = nodes_of(&records, "flow.trajectory");
        assert_eq!(trajs.len(), 1, "expected 1 flow.trajectory for cli {verb}");
        let traj = &trajs[0];
        assert_eq!(traj["verb"], verb);
        assert_eq!(traj["transport"], "cli");
        assert_eq!(traj["ok"], true);
        let steps = step_list(traj);
        assert!(steps.len() <= 16, "steps.len()={} > 16 for {verb}", steps.len());
        assert!(
            steps.iter().all(|s| s.chars().count() <= 96 && s.contains(" -> ")),
            "malformed step in {steps:?}"
        );
        for stage in expected_stages {
            assert!(
                steps.iter().any(|s| s.contains(stage)),
                "expected stage '{stage}' in cli {verb} trajectory: {steps:?}"
            );
        }

        if verb == "render" {
            let visits = nodes_of(&records, "render.visit");
            assert!(
                visits.len() <= 4,
                "hot-loop render.visit was not rate-limited: {} emissions",
                visits.len()
            );
            let suppressed = traj["suppressed_events"].as_u64().unwrap_or(0);
            assert!(
                suppressed >= 16,
                "expected suppressed render.visit events >= 16, got {suppressed} (traj={traj})"
            );
        }
    }
}

#[test]
fn mcp_flow_trajectory_tracks_tool_calls_and_preserves_identity_summary() {
    let ws = temp_ws();
    let dxf = write_sample_dxf(ws.path());
    let trace = ws.path().join("trace-mcp.jsonl");
    let ws_str = ws.path().to_string_lossy().into_owned();
    let file_json = match serde_json::to_string(&dxf.to_string_lossy()) {
        Ok(s) => s,
        Err(err) => panic!("serialize path failed: {err}"),
    };
    let reqs = format!(
        "{}\n{{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/call\",\"params\":{{\"name\":\"cad_query\",\"arguments\":{{\"file\":{file_json},\"limit\":5}}}}}}\n",
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"test","version":"1"}}}"#,
    );

    let mut mcp = match hermetic_cmd()
        .args(["mcp", "--profile", "core", "--workspace", &ws_str])
        .env("CADPEEK_TRACE_JSONL", &trace)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
    {
        Ok(c) => c,
        Err(err) => panic!("spawn mcp failed: {err}"),
    };
    if let Some(mut stdin) = mcp.stdin.take() {
        if let Err(err) = stdin.write_all(reqs.as_bytes()) {
            panic!("write mcp stdin failed: {err}");
        }
    }
    let out = match mcp.wait_with_output() {
        Ok(o) => o,
        Err(err) => panic!("wait mcp failed: {err}"),
    };
    assert!(out.status.success(), "mcp failed: {}", String::from_utf8_lossy(&out.stderr));

    let records = read_trace_records(&trace);
    assert_identity_summary_contract(&records, "query", "mcp");
    let trajs = nodes_of(&records, "flow.trajectory");
    assert_eq!(trajs.len(), 1, "expected 1 flow.trajectory for mcp cad_query");
    let traj = &trajs[0];
    assert_eq!(traj["verb"], "query");
    assert_eq!(traj["transport"], "mcp");
    assert_eq!(traj["ok"], true);
    let steps = step_list(traj);
    for stage in ["doc.load", "scene.build", "query.filter", "mcp.reply"] {
        assert!(
            steps.iter().any(|s| s.contains(stage)),
            "expected stage '{stage}' in mcp trajectory: {steps:?}"
        );
    }
}
