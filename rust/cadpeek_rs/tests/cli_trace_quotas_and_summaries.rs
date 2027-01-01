#![cfg(all(feature = "cli", feature = "agent-compiler"))]
mod support;

use serde_json::Value;
use std::path::Path;
use support::{hermetic_cmd, hermetic_tempdir, path_str};

fn read_jsonl(path: &Path) -> Vec<Value> {
    let text = std::fs::read_to_string(path).expect("read trace jsonl");
    text.lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str::<Value>(l).expect("valid trace json line"))
        .collect()
}

#[test]
fn trace_entity_is_capped_per_stage_and_emits_draw_and_render_summaries() {
    let ws = hermetic_tempdir();
    let draw_log = ws.path().join("draw.jsonl");
    let render_log = ws.path().join("render.jsonl");

    let script = r#"
const d = new cad.Drawing({ units: "mm" });
d.layer("WALL", { color: 1 });
for (let i = 0; i < 300; i++) {
  d.line([i * 10, 0], [i * 10, 100], { layer: "WALL" });
}
return d.save("many.dxf");
"#;
    let out = hermetic_cmd()
        .current_dir(ws.path())
        .env("CADPEEK_TRACE_JSONL", &draw_log)
        .args([
            "eval",
            "--workspace",
            path_str(ws.path()),
            "--code",
            script,
            "--json",
        ])
        .output()
        .expect("spawn eval");
    assert!(
        out.status.success(),
        "eval failed: {} {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );

    let draw_events = read_jsonl(&draw_log);
    let saved_events: Vec<&Value> = draw_events
        .iter()
        .filter(|e| e["node"] == "trace.entity" && e["data"]["stage"] == "draw.saved")
        .collect();
    assert_eq!(saved_events.len(), 256, "draw.saved must be capped at 256");
    let first_detail = &saved_events[0]["data"]["detail"];
    assert_eq!(first_detail["etype"], "LINE", "expected etype: {first_detail}");
    assert_eq!(first_detail["layer"], "WALL", "expected layer: {first_detail}");

    let draw_summary = draw_events
        .iter()
        .find(|e| e["node"] == "draw.summary")
        .expect("expected draw.summary");
    assert_eq!(draw_summary["data"]["model_entities"], 300, "{draw_summary}");
    assert_eq!(draw_summary["data"]["by_etype"]["LINE"], 300, "{draw_summary}");
    assert_eq!(draw_summary["data"]["published"], true, "{draw_summary}");

    let trace_begin = draw_events
        .iter()
        .find(|e| e["node"] == "trace.begin")
        .expect("expected trace.begin");
    assert_eq!(trace_begin["data"]["entity_limit"], 256, "{trace_begin}");
    let trace_end = draw_events
        .iter()
        .find(|e| e["node"] == "trace.end")
        .expect("expected trace.end");
    assert_eq!(trace_end["data"]["trace_entity_suppressed"], 44, "{trace_end}");
    assert_eq!(
        trace_end["data"]["trace_entity_suppressed_by_stage"]["draw.saved"],
        44,
        "{trace_end}"
    );

    let render_out = hermetic_cmd()
        .current_dir(ws.path())
        .env("CADPEEK_TRACE_JSONL", &render_log)
        .args([
            "render",
            path_str(&ws.path().join("many.dxf")),
            "-o",
            path_str(&ws.path().join("many.png")),
            "--json",
        ])
        .output()
        .expect("spawn render");
    assert!(
        render_out.status.success(),
        "render failed: {} {}",
        String::from_utf8_lossy(&render_out.stdout),
        String::from_utf8_lossy(&render_out.stderr)
    );

    let render_events = read_jsonl(&render_log);
    let render_summary = render_events
        .iter()
        .find(|e| e["node"] == "render.summary")
        .expect("expected render.summary");
    assert!(render_summary["data"]["backend"].is_string(), "{render_summary}");
    assert_eq!(render_summary["data"]["visible_entities"], 300, "{render_summary}");
    assert!(
        render_summary["data"]["drawn_primitives"].as_u64().unwrap_or(0) >= 300,
        "{render_summary}"
    );
    assert!(render_summary["data"]["elapsed_ms"].is_u64(), "{render_summary}");
}

/// #877: an audit asks for every entity event explicitly; the cap and the drops are stated.
#[test]
fn full_trace_entity_recording_keeps_every_event_for_audits() {
    let script = r#"
const d = new cad.Drawing({ units: "mm" });
for (let i = 0; i < 300; i++) d.line([0, i], [100, i]);
return d.save("full.dxf");
"#;
    let cases = [("full", 300usize, 0u64), ("300", 300, 0), ("299", 299, 1)];
    for (limit, saved, dropped) in cases {
        // `save` refuses an existing output (#807), so each run draws into its own workspace;
        // sharing one would fail every run after the first before its journal could be read.
        let ws = hermetic_tempdir();
        let log = ws.path().join(format!("limit-{limit}.jsonl"));
        let out = hermetic_cmd()
            .current_dir(ws.path())
            .env("MAIYULAO_TRACE_JSONL", &log)
            .env("MAIYULAO_TRACE_ENTITY_LIMIT", limit)
            .args([
                "eval",
                "--workspace",
                path_str(ws.path()),
                "--code",
                script,
                "--json",
            ])
            .output()
            .expect("spawn eval");
        assert!(
            out.status.success(),
            "eval failed: {} {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        let events = read_jsonl(&log);
        let kept = events
            .iter()
            .filter(|e| e["node"] == "trace.entity" && e["data"]["stage"] == "draw.saved")
            .count();
        assert_eq!(kept, saved, "{limit}");
        let begin = events
            .iter()
            .find(|e| e["node"] == "trace.begin")
            .expect("expected trace.begin");
        let expected_limit = match limit {
            "full" => Value::Null,
            n => serde_json::json!(n.parse::<u64>().expect("numeric cap")),
        };
        assert_eq!(begin["data"]["entity_limit"], expected_limit, "{begin}");
        let end = events
            .iter()
            .find(|e| e["node"] == "trace.end")
            .expect("expected trace.end");
        assert_eq!(end["data"]["ok"], true, "{end}");
        assert_eq!(end["data"]["trace_entity_suppressed"], dropped, "{end}");
        let by_stage = end["data"]["trace_entity_suppressed_by_stage"]
            .as_object()
            .expect("suppression is always reported");
        assert_eq!(
            by_stage.get("draw.saved").and_then(Value::as_u64),
            (dropped > 0).then_some(dropped),
            "{end}"
        );
    }
}

/// `draw.saved` names the spec entry or operation that drew each object (#741).
#[test]
fn draw_saved_reports_the_source_of_each_entity() {
    let ws = hermetic_tempdir();
    let log = ws.path().join("create.jsonl");
    let spec = ws.path().join("spec.json");
    let drawing = serde_json::json!({
        "units": "mm",
        "entities": [
            {"type": "circle", "center": [0, 0], "radius": 5},
            {"type": "line", "from": [0, 0], "to": [100, 0], "id": "axis"},
        ],
        "operations": [
            {"op": "offset", "ref": "axis", "distance": 10, "side": "left"},
        ],
    });
    std::fs::write(&spec, drawing.to_string()).unwrap();
    let out = hermetic_cmd()
        .env("CADPEEK_TRACE_JSONL", &log)
        .args([
            "annotate",
            "--create",
            path_str(&spec),
            "-o",
            path_str(&ws.path().join("out.dxf")),
            "--json",
        ])
        .output()
        .expect("spawn create");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );

    let sources: Vec<Value> = read_jsonl(&log)
        .iter()
        .filter(|e| e["data"]["stage"] == "draw.saved")
        .map(|e| {
            let d = &e["data"]["detail"];
            serde_json::json!([d["index"], d["type"], d["id"]])
        })
        .collect();
    assert_eq!(
        serde_json::json!(sources),
        serde_json::json!([[0, "circle", null], [1, "line", "axis"], [2, "line", null]])
    );
}

/// In a script, `line` leads to the call that drew the object, whatever its `index` (#741).
/// Each link of a member chain is its own call and keeps its own line, as V8
/// positions a method call at its property name (#1407); links on one line share it.
#[test]
fn draw_saved_reports_the_script_line_of_each_entity() {
    let ws = hermetic_tempdir();
    let log = ws.path().join("eval.jsonl");
    let script = r#"const d = new cad.Drawing({ units: "mm" });
function post(x) {
  d.line([x, 0], [x, 100]);
}
d.alignedDim([0, 0], [50, 0], { offset: 20 });
post(10);
const axis = d.addLine(0, 0, 100, 0);
d.circle(0, 0, 5)
  .rect(0, 0, 30, 40);
d.offset(axis, 10, "left");
d.circle(1, 1, 2).circle(2, 2, 2);
return d.save("sources.dxf");
"#;
    let out = hermetic_cmd()
        .current_dir(ws.path())
        .env("CADPEEK_TRACE_JSONL", &log)
        .args(["eval", "--workspace", path_str(ws.path()), "--code", script, "--json"])
        .output()
        .expect("spawn eval");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    let mut sources: Vec<(u64, String)> = read_jsonl(&log)
        .iter()
        .filter(|e| e["data"]["stage"] == "draw.saved")
        .map(|e| {
            let d = &e["data"]["detail"];
            (d["line"].as_u64().unwrap_or(0), d["type"].to_string())
        })
        .collect();
    sources.sort();
    let expected = [
        (3, "line"),
        (5, "dimension"),
        (7, "line"),
        (8, "circle"),
        (9, "polyline"), // `.rect` is the chain link on line 9, not its head on line 8
        (10, "line"),
        (11, "circle"), // two links on one line both report that line
        (11, "circle"),
    ];
    let expected: Vec<(u64, String)> =
        expected.iter().map(|(n, kind)| (*n, format!("{kind:?}"))).collect();
    assert_eq!(sources, expected);
}

/// Tracing is a property of the run, decided lazily on the first draw so the
/// stdlib bootstrap stays host-call free. A first draw with no script frame on
/// the stack (a bound method run from a promise job) has no line of its own,
/// but must not switch line attribution off for every draw after it.
#[test]
fn draw_saved_keeps_script_lines_after_a_first_draw_without_a_script_frame() {
    let ws = hermetic_tempdir();
    let log = ws.path().join("eval.jsonl");
    let script = r#"const d = new cad.Drawing({ units: "mm" });
await Promise.resolve().then(d.line.bind(d, [0, 0], [10, 0]));
d.line([0, 0], [0, 10]);
d.circle(0, 0, 5);
return d.save("deferred.dxf");
"#;
    let out = hermetic_cmd()
        .current_dir(ws.path())
        .env("CADPEEK_TRACE_JSONL", &log)
        .args(["eval", "--workspace", path_str(ws.path()), "--code", script, "--json"])
        .output()
        .expect("spawn eval");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    let sources: Vec<(u64, Option<u64>)> = read_jsonl(&log)
        .iter()
        .filter(|e| e["data"]["stage"] == "draw.saved")
        .map(|e| {
            let d = &e["data"]["detail"];
            (d["index"].as_u64().expect("index"), d["line"].as_u64())
        })
        .collect();
    assert_eq!(sources, vec![(0, None), (1, Some(3)), (2, Some(4))]);
}

/// When deferred entities are interleaved with immediate ones and operations follow, each
/// object keeps its input `index` and the script line of the call that drew it (#1227).
#[test]
fn draw_saved_pairs_index_and_line_for_interleaved_deferred_entities() {
    let ws = hermetic_tempdir();
    let log = ws.path().join("mixed.jsonl");
    let script = r#"const d = new cad.Drawing({ units: "mm" });
d.raw({type: "dimension", axis: "x", from: [0, 0], to: [100, 0], offset: 20});
d.line(0, 0, 400, 0);
const a = d.addLine(0, 100, 50, 100);
d.circle(5, 5, 2);
const b = d.addLine(60, 110, 60, 200);
d.raw({type: "dimension", continue_from: 0, to: [500, 0]});
d.fillet(a, b, 5);
return d.save("mixed.dxf");
"#;
    let out = hermetic_cmd()
        .current_dir(ws.path())
        .env("CADPEEK_TRACE_JSONL", &log)
        .args(["eval", "--workspace", path_str(ws.path()), "--code", script, "--json"])
        .output()
        .expect("spawn eval");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    let mut sources: Vec<Value> = read_jsonl(&log)
        .iter()
        .filter(|e| e["data"]["stage"] == "draw.saved")
        .map(|e| {
            let d = &e["data"]["detail"];
            serde_json::json!([d["index"], d["type"], d["line"]])
        })
        .collect();
    sources.sort_by_key(|row| row[0].as_u64());
    assert_eq!(
        serde_json::json!(sources),
        serde_json::json!([
            [0, "dimension", 2],
            [1, "line", 3],
            [2, "line", 4],
            [3, "circle", 5],
            [4, "line", 6],
            [5, "dimension", 7],
            [6, "arc", 8]
        ])
    );
}
