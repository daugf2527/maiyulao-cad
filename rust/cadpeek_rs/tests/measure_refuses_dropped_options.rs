#![cfg(all(feature = "cli", feature = "agent-compiler"))]
//! `measure` refuses an option its route would drop instead of answering without it (#1725):
//! `loops` with `instances`, `block` outside `instances`, the loop filters and the offset with
//! `rooms`, and the command-only modes in `cad.measure`.

use _rust_core::compiler_host::{eval_cad_script, CompilerEvalOpts};
use acadrust::{
    entities::{Insert, Line},
    tables::BlockRecord,
    CadDocument, DxfWriter, EntityType, Vector3,
};
use serde_json::Value;
use std::path::Path;

pub mod support;

/// `plan.dxf`: one wall line and one `DOOR` placement in Model.
fn drawing() -> tempfile::TempDir {
    let ws = support::hermetic_tempdir();
    let mut doc = CadDocument::new();
    let mut door = BlockRecord::new("DOOR");
    door.handle = doc.allocate_handle();
    let mut leaf = Line::from_coords(0., 0., 0., 900., 0., 0.);
    leaf.common.owner_handle = door.handle;
    doc.block_records.add(door).unwrap();
    doc.add_entity(EntityType::Line(leaf)).unwrap();
    let wall = Line::from_coords(0., 0., 0., 10000., 0., 0.);
    doc.add_entity(EntityType::Line(wall)).unwrap();
    let placed = Insert::new("DOOR", Vector3::new(1000., 0., 0.));
    doc.add_entity(EntityType::Insert(Box::new(placed))).unwrap();
    DxfWriter::new(&doc).write_to_file(ws.path().join("plan.dxf")).unwrap();
    ws
}

fn cli(ws: &Path, args: &[&str]) -> (Option<i32>, Value) {
    let out = support::hermetic_cmd()
        .current_dir(ws)
        .args(["measure", "plan.dxf", "--no-rotate", "--json"])
        .args(args)
        .output()
        .unwrap();
    let body = serde_json::from_slice(&out.stdout).unwrap_or(Value::Null);
    (out.status.code(), body)
}

#[test]
fn cli_refuses_options_its_route_would_drop() {
    let ws = drawing();
    let refused: [&[&str]; 6] = [
        &["--loops", "--instances"],
        &["--loops", "--instances", "--layout", "all"],
        &["--block", "NO_SUCH_BLOCK"],
        &["--block", "DOOR", "--layout", "all"],
        &["--loops", "--block", "DOOR"],
        &["--loops", "--block", "DOOR", "--layout", "all"],
    ];
    for args in refused {
        let (code, body) = cli(ws.path(), args);
        assert_eq!(code, Some(2), "{args:?}: {body}");
        assert_eq!(body["error_code"], "INVALID_ARGS", "{args:?}: {body}");
    }
    // Room detection reads none of these, so clap refuses each one as a conflict (exit 2).
    let room_filters: [&[&str]; 5] = [
        &["--min-area", "9e12"],
        &["--offset", "99"],
        &["--gap-tol", "5.0"],
        &["--include-occluded"],
        &["--include-nonplot-layers"],
    ];
    for extra in room_filters {
        let (code, _) = cli(ws.path(), &[&["--rooms"][..], extra].concat());
        assert_eq!(code, Some(2), "--rooms {extra:?}");
    }
    // `block` still filters `instances`, on one layout and on all.
    for layout in ["auto", "all"] {
        let (code, body) = cli(ws.path(), &["--instances", "--block", "DOOR", "--layout", layout]);
        assert_eq!(code, Some(0), "{layout}: {body}");
        assert_eq!(body["total"], 1, "{layout}: {body}");
    }
}

#[test]
fn script_measure_refuses_what_it_would_drop() {
    let ws = drawing();
    let opts = CompilerEvalOpts {
        workspace: Some(ws.path().to_path_buf()),
        filename: "measure_options.js".to_owned(),
        ..CompilerEvalOpts::default()
    };
    let script = r#"
const attempt = (opts) => {
  try { cad.measure("plan.dxf", opts); return "measured"; } catch (e) { return String(e.message || e); }
};
const doc = cad.open("plan.dxf");
const viaDoc = (opts) => {
  try { doc.measure(opts); return "measured"; } catch (e) { return String(e.message || e); }
};
return {
  loops_instances: attempt({ loops: true, instances: true }),
  loops_instances_all: attempt({ layout: "all", loops: true, instances: true }),
  doc_loops_instances: viaDoc({ loops: true, instances: true }),
  stats_block: attempt({ block: "NO_SUCH_BLOCK" }),
  loops_block: attempt({ loops: true, block: "DOOR" }),
  all_block_filter: attempt({ layout: "all", block_filter: "DOOR" }),
  only: attempt({ only: "lengths" }),
  symbols: attempt({ symbols: true }),
  line_faces: attempt({ line_faces: true }),
  mixed_faces: attempt({ mixed_faces: true }),
  doc_symbols: viaDoc({ symbols: true }),
  door_count: cad.measure("plan.dxf", { instances: true, block: "DOOR" }).total,
  plain: attempt({ only: null, symbols: false, line_faces: false, mixed_faces: false }),
  loops: attempt({ loops: true }),
};
"#;
    let out = eval_cad_script(script, &opts).unwrap_or_else(|e| panic!("script failed: {e}"));
    let got = &out["result"];
    let says = |key: &str, words: &str| {
        assert!(got[key].as_str().is_some_and(|m| m.contains(words)), "{key}: {got}");
    };
    for key in ["loops_instances", "loops_instances_all", "doc_loops_instances"] {
        says(key, "loops and instances are separate measurement modes");
    }
    for key in ["stats_block", "loops_block", "all_block_filter"] {
        says(key, "block filters instances only");
    }
    for key in ["only", "symbols", "line_faces", "mixed_faces"] {
        says(key, &format!("does not support '{key}'"));
    }
    says("doc_symbols", "does not support 'symbols'");
    assert_eq!(got["door_count"], 1, "{got}");
    assert_eq!(got["plain"], "measured", "{got}");
    assert_eq!(got["loops"], "measured", "{got}");
}
