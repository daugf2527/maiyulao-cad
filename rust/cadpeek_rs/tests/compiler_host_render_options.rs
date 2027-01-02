#![cfg(all(feature = "cli", feature = "agent-compiler"))]
//! `cad.render` and `doc.render` draw with the options they are given. The skill renders with
//! `{ grid: true }` and the review prompt renders a finding with `{ source: sourceRef }`.

use _rust_core::compiler_host::{eval_cad_script, CompilerEvalOpts};
use _rust_core::scene_ir::source::{run, Action};
use serde_json::{json, Value};
use std::path::Path;

/// `plan.dxf` has one wall and one axis line, each on a layer of its own.
fn drawing() -> tempfile::TempDir {
    let ws = tempfile::TempDir::new().expect("tempdir");
    std::fs::create_dir(ws.path().join(".git")).expect("create .git boundary");
    eval(
        ws.path(),
        r#"
const d = new cad.Drawing({ units: "mm" });
d.layer("WALL", { color: 1 }).layer("AXIS", { color: 3 });
d.line(0, 0, 100, 0, { layer: "WALL" });
d.line(0, 80, 100, 80, { layer: "AXIS" });
return d.save("plan.dxf").ok;
"#,
    );
    ws
}

fn eval(ws: &Path, script: &str) -> Value {
    let opts = CompilerEvalOpts {
        workspace: Some(ws.to_path_buf()),
        filename: "render_options.js".to_owned(),
        ..CompilerEvalOpts::default()
    };
    let out = eval_cad_script(script, &opts).unwrap_or_else(|e| panic!("script failed: {e}"));
    out["result"].clone()
}

fn bytes(ws: &Path, name: &str) -> Vec<u8> {
    std::fs::read(ws.join(name)).unwrap_or_else(|e| panic!("read {name}: {e}"))
}

#[test]
fn grid_layer_and_norm_change_the_picture() {
    let ws = drawing();
    let got = eval(
        ws.path(),
        r#"
const width = (r) => r.bbox[2] - r.bbox[0];
const full = cad.render("plan.dxf", "full.png");
cad.render("plan.dxf", "again.png");
cad.render("plan.dxf", "grid.png", { grid: true });
cad.open("plan.dxf").render("doc_grid.png", { grid: true });
const wall = cad.render("plan.dxf", "wall.png", { layer: "WALL", bbox: full.bbox });
const both = cad.render("plan.dxf", "both.png", { bbox: full.bbox });
const corner = cad.render("plan.dxf", "corner.png", { norm: [0, 0, 0.5, 0.5] });
return {
  one_layer_is_less: wall.drawn_primitives < both.drawn_primitives,
  norm_is_a_part: width(corner) < 0.8 * width(full),
};
"#,
    );
    assert_eq!(got, json!({ "one_layer_is_less": true, "norm_is_a_part": true }));
    let full = bytes(ws.path(), "full.png");
    assert_eq!(full, bytes(ws.path(), "again.png"));
    assert_ne!(full, bytes(ws.path(), "grid.png"));
    assert_eq!(bytes(ws.path(), "grid.png"), bytes(ws.path(), "doc_grid.png"));
}

#[test]
fn source_draws_that_item_alone() {
    let ws = drawing();
    let handle = eval(
        ws.path(),
        r#"return cad.query("plan.dxf", { layer: "WALL" }).entities[0].handle_hex;"#,
    );
    let file = ws.path().join("plan.dxf");
    let rows = run(
        file.to_str().expect("utf-8 path"),
        "auto",
        true,
        handle.as_str().expect("hex handle"),
        Action::Query { offset: 0, limit: 1 },
    )
    .expect("find the wall");
    let source = rows["entities"][0]["source_ref"].as_str().expect("source_ref");
    let got = eval(
        ws.path(),
        &format!(
            r#"
const attempt = (opts) => {{
  try {{ cad.render("plan.dxf", "refused.png", opts); return "rendered"; }} catch (e) {{ return String(e.message || e); }}
}};
return {{
  by_path: cad.render("plan.dxf", "item.png", {{ source: "{source}" }}).entity.source_ref,
  by_doc: cad.open("plan.dxf").render("doc_item.png", {{ source: "{source}" }}).entity.layer,
  with_grid: attempt({{ source: "{source}", grid: true }}),
  with_size: attempt({{ source: "{source}", max_kb: 50 }}),
  not_a_ref: attempt({{ source: 7 }}),
}};
"#
        ),
    );
    assert_eq!(got["by_path"], source);
    assert_eq!(got["by_doc"], "WALL");
    assert_eq!(bytes(ws.path(), "item.png"), bytes(ws.path(), "doc_item.png"));
    assert!(got["with_size"].as_str().is_some_and(|m| m.contains("max_kb")), "{got}");
    for refused in ["with_grid", "with_size", "not_a_ref"] {
        assert!(
            got[refused].as_str().is_some_and(|m| m.contains("source")),
            "{refused}: {got}"
        );
    }
    assert!(!ws.path().join("refused.png").exists());
}

#[test]
fn an_option_that_would_be_ignored_is_refused() {
    let ws = drawing();
    let got = eval(
        ws.path(),
        r#"
const attempt = (out, opts) => {
  try { cad.render("plan.dxf", out, opts); return "rendered"; } catch (e) { return String(e.message || e); }
};
return {
  plot: attempt("plot.pdf", { plot: true }),
  ctb: attempt("ctb.png", { ctb: "office.ctb" }),
  labels_json: attempt("labels.png", { labels_json: "labels.json" }),
  grid: attempt("grid.svg", { grid: true }),
  max_kb: attempt("size.svg", { max_kb: 100 }),
  pdf: attempt("size.pdf", { max_kb: 50 }),
  png: attempt("size.PNG", { max_kb: 100 }),
  text: attempt("text.jpg", { max_kb: "50" }),
  negative: attempt("negative.jpg", { max_kb: -1 }),
  off: attempt("off.jpg", { plot: false, tiles: null, grid: false, max_kb: 1 }),
  unset: attempt("unset.png", { max_kb: null }),
};
"#,
    );
    for name in ["plot", "ctb", "labels_json", "grid", "max_kb"] {
        assert!(got[name].as_str().is_some_and(|m| m.contains(name)), "{name}: {got}");
    }
    for name in ["pdf", "png", "text", "negative"] {
        assert!(got[name].as_str().is_some_and(|m| m.contains("max_kb")), "{name}: {got}");
    }
    assert_eq!(got["off"], "rendered");
    assert_eq!(got["unset"], "rendered");
    assert!(bytes(ws.path(), "off.jpg").starts_with(&[0xFF, 0xD8]), "max_kb output is JPEG");
    for name in [
        "plot.pdf", "ctb.png", "labels.png", "grid.svg", "size.svg", "size.pdf", "size.PNG",
        "text.jpg", "negative.jpg",
    ] {
        assert!(!ws.path().join(name).exists(), "{name} was written");
    }
}

/// Width and height from a PNG's IHDR chunk.
fn png_size(png: &[u8]) -> (u32, u32) {
    assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"), "not a PNG");
    let be = |at: usize| u32::from_be_bytes(png[at..at + 4].try_into().unwrap());
    (be(16), be(20))
}

/// #1736: `max_px` is checked like `max_kb`, never wrapped into a `u32` or dropped, and the
/// `render` options a script cannot honor are refused.
#[test]
fn max_px_is_checked_and_unused_render_options_are_refused() {
    let ws = drawing();
    let got = eval(
        ws.path(),
        r#"
const attempt = (out, opts, doc) => {
  try {
    if (doc) cad.open("plan.dxf").render(out, opts); else cad.render("plan.dxf", out, opts);
    return "rendered";
  } catch (e) { return String(e.message || e); }
};
return {
  wrap_zero: attempt("w0.jpg", { max_px: 4294967296 }),
  wrap_ten: attempt("w10.jpg", { max_px: 4294967306 }),
  doc_wrap: attempt("doc_w0.jpg", { max_px: 4294967296 }, true),
  negative: attempt("neg.jpg", { max_px: -5 }),
  text: attempt("str.jpg", { max_px: "bad" }),
  fraction: attempt("frac.png", { max_px: 1.5 }),
  svg_wrap: attempt("w0.svg", { max_px: 4294967296 }),
  pdf: attempt("sized.pdf", { max_px: 500 }),
  format: attempt("fmt.png", { format: "jpg" }),
  same_format: attempt("same_fmt.png", { format: "png" }),
  renderer: attempt("rend.jpg", { renderer: "invalid_backend" }),
  doc_renderer: attempt("doc_rend.jpg", { renderer: "tiny-skia" }, true),
  small: attempt("small.png", { max_px: 64.0 }),
  pdf_default: attempt("plain.pdf", { max_px: null, format: null, renderer: false }),
};
"#,
    );
    for name in ["wrap_zero", "wrap_ten", "doc_wrap", "negative", "text", "fraction", "svg_wrap"] {
        assert!(
            got[name].as_str().is_some_and(|m| m.contains("max_px must be an integer from 0 to 4294967295")),
            "{name}: {got}"
        );
    }
    assert!(got["pdf"].as_str().is_some_and(|m| m.contains("max_px") && m.contains(".pdf")), "{got}");
    // Refused even when the value matches what the script gets; the message says what decides it.
    for (name, option, why) in [
        ("format", "'format'", "extension"),
        ("same_format", "'format'", "extension"),
        ("renderer", "'renderer'", "built-in raster backend"),
        ("doc_renderer", "'renderer'", "built-in raster backend"),
    ] {
        assert!(got[name].as_str().is_some_and(|m| m.contains(option) && m.contains(why)), "{name}: {got}");
    }
    assert_eq!(got["small"], "rendered", "{got}");
    assert_eq!(got["pdf_default"], "rendered", "{got}");
    let (w, h) = png_size(&bytes(ws.path(), "small.png"));
    assert_eq!(w.max(h), 64, "max_px bounds the long edge: {w}x{h}");
    assert!(bytes(ws.path(), "plain.pdf").starts_with(b"%PDF"));
    for name in [
        "w0.jpg", "w10.jpg", "doc_w0.jpg", "neg.jpg", "str.jpg", "frac.png", "w0.svg", "sized.pdf",
        "fmt.png", "same_fmt.png", "rend.jpg", "doc_rend.jpg",
    ] {
        assert!(!ws.path().join(name).exists(), "{name} was written");
    }
}

#[test]
fn inspect_refuses_max_kb_in_scripts() {
    let ws = drawing();
    let got = eval(
        ws.path(),
        r#"
const attempt = (fn) => {
  try { fn(); return "ok"; } catch (e) { return String(e.message || e); }
};
const doc = cad.open("plan.dxf");
return {
  zero: attempt(() => cad.inspect("plan.dxf", { max_kb: 0 })),
  doc_zero: attempt(() => doc.inspect({ max_kb: 0 })),
  dir_zero: attempt(() => cad.inspect(".", { max_kb: 0 })),
  unset: attempt(() => cad.inspect("plan.dxf", { max_kb: null })),
};
"#,
    );
    for name in ["zero", "doc_zero", "dir_zero"] {
        assert!(got[name].as_str().is_some_and(|m| m.contains("max_kb")), "{name}: {got}");
    }
    assert_eq!(got["unset"], "ok", "{got}");
}
