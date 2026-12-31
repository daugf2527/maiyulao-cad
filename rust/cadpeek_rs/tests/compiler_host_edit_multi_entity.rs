#![cfg(all(feature = "cli", feature = "agent-compiler"))]
//! `beginEdit()` helpers that draw several entities must add all of them, like `cad.Drawing` does.

use _rust_core::compiler_host::{eval_cad_script, CompilerEvalOpts};
use serde_json::{json, Value};

fn eval(script: &str) -> Result<Value, String> {
    let ws = tempfile::TempDir::new().expect("tempdir");
    std::fs::create_dir(ws.path().join(".git")).expect("create .git boundary");
    let opts = CompilerEvalOpts {
        workspace: Some(ws.path().to_path_buf()),
        filename: "test.js".to_owned(),
        ..CompilerEvalOpts::default()
    };
    eval_cad_script(script, &opts)
        .map(|out| out["result"].clone())
        .map_err(|e| e.to_string())
}

#[test]
fn edit_adds_every_entity_of_a_stroke_and_a_split_hatch() {
    let got = eval(
        r#"
const outline = new cad.Path([0, 0]).lineTo([100, 0]).cubicTo([150, 0], [150, 50], [100, 50]).lineTo([0, 50]);
const rect = [[0, 100], [100, 100], [100, 110], [0, 110]];
const cut = [[40, 90], [60, 90], [60, 120], [40, 120]];
const split = cad.booleanPolygons("difference", rect, cut);
const draw = (target) => target
  .stroke(outline, { layer: "SHAPE" })
  .hatch(split, { layer: "SHAPE", pattern: "SOLID" })
  .circle(500, 500, 5, { layer: "SHAPE" });
const count = (file) => {
  const out = {};
  for (const e of cad.open(file).entities({ layer: "SHAPE" })) out[e.type] = (out[e.type] || 0) + 1;
  return out;
};

const fresh = new cad.Drawing({ units: "mm" });
draw(fresh.layer("SHAPE", { color: 3 }));
fresh.save("fresh.dxf");

const base = new cad.Drawing({ units: "mm" });
base.line(0, 0, 1, 0);
base.save("base.dxf");
const edit = cad.open("base.dxf").beginEdit().layer("SHAPE", { color: 3 });
draw(edit).commit("edited.dxf");

return { polygons: split.polygons.length, fresh: count("fresh.dxf"), edited: count("edited.dxf") };
"#,
    )
    .expect("edit script");
    let want = json!({ "LINE": 2, "SPLINE": 1, "HATCH": 2, "CIRCLE": 1 });
    assert_eq!(got["polygons"], 2);
    assert_eq!(got["fresh"], want);
    assert_eq!(got["edited"], want);
}

#[test]
fn edit_still_rejects_a_helper_that_draws_nothing() {
    let err = eval(
        r#"
const base = new cad.Drawing({ units: "mm" });
base.line(0, 0, 1, 0);
base.save("base.dxf");
cad.open("base.dxf").beginEdit().hatch({ polygons: [] }, { layer: "0" });
return "accepted";
"#,
    )
    .expect_err("an empty hatch must not be accepted");
    assert!(err.contains("COACH_INVALID_ENTITY"), "{err}");
}
