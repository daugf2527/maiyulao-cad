#![cfg(all(feature = "cli", feature = "agent-compiler"))]
//! `new cad.Path(...)` arcs must keep their direction and end point in `stroke()` and `hatch()`.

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

/// A 10 x 10 square whose right side holds a half circle of radius 3, bulging out or cut in.
const SCRIPT: &str = r#"
const base = () => new cad.Path([0, 0]).lineTo([10, 0]).lineTo([10, 2]);
const finish = (p) => p.lineTo([10, 10]).lineTo([0, 10]).close();
const paths = {
  arc_out: finish(base().arcTo([10, 5], 3, 270, 90)),
  arc_in: finish(base().arcTo([10, 5], 3, 270, 90, false)),
  bulge_out: finish(base().bulgeTo([10, 8], 1)),
  bulge_in: finish(base().bulgeTo([10, 8], -1)),
};
const box = (e) => e.bbox.map((v) => Math.round(v) + 0);
const out = {};
for (const name of Object.keys(paths)) {
  const d = new cad.Drawing({ units: "mm" });
  d.hatch(paths[name], { pattern: "SOLID" });
  if (name.startsWith("arc")) d.stroke(paths[name]);
  d.save(name + ".dxf");
  const doc = cad.open(name + ".dxf");
  out[name] = {
    hatch: doc.entities({ type: "HATCH" }).map(box),
    arcs: doc.entities({ type: "ARC" }).map(box),
    lines: doc.entities({ type: "LINE" }).length,
  };
}
return out;
"#;

#[test]
fn path_arcs_keep_direction_and_end_point() {
    let got = eval(SCRIPT).expect("path script");
    assert_eq!(
        got,
        json!({
            "arc_out": { "hatch": [[0, 0, 13, 10]], "arcs": [[10, 2, 13, 8]], "lines": 5 },
            "arc_in": { "hatch": [[0, 0, 10, 10]], "arcs": [[7, 2, 10, 8]], "lines": 5 },
            "bulge_out": { "hatch": [[0, 0, 13, 10]], "arcs": [], "lines": 0 },
            "bulge_in": { "hatch": [[0, 0, 10, 10]], "arcs": [], "lines": 0 },
        })
    );
}
