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
