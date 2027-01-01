#![cfg(feature = "cli")]
//! #1452：顶层块在可见层、定义内部的 INSERT 在关闭（OFF）层时，inspect 与自动取景必须按
//! AutoCAD 规则保留孙级显式可见层上的几何，同时排除继承关闭层的 0 层几何；内层改为冻结
//! （FROZEN）时整棵子树都不参与取景。
use serde_json::Value;
use std::path::{Path, PathBuf};

pub mod support;
use support::{hermetic_cmd, hermetic_tempdir, path_str};

fn run_json(args: &[&str]) -> Value {
    let out = hermetic_cmd().args(args).output().expect("spawn maiyulao-cad");
    assert!(
        out.status.success(),
        "maiyulao-cad {args:?} failed with {:?}: {}",
        out.status.code(),
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).unwrap_or_else(|e| panic!("stdout of {args:?} is not JSON: {e}"))
}

fn line(layer: &str, x0: f64, y0: f64, x1: f64, y1: f64) -> String {
    format!("0\nLINE\n8\n{layer}\n10\n{x0}\n20\n{y0}\n30\n0\n11\n{x1}\n21\n{y1}\n31\n0\n")
}

fn insert(name: &str, layer: &str, x: f64) -> String {
    format!("0\nINSERT\n8\n{layer}\n2\n{name}\n10\n{x}\n20\n0\n30\n0\n")
}

fn block(name: &str, body: &str) -> String {
    format!("0\nBLOCK\n8\n0\n2\n{name}\n70\n0\n10\n0\n20\n0\n30\n0\n3\n{name}\n{body}0\nENDBLK\n8\n0\n")
}

/// 模型空间只有 ON 层的 PARENT；PARENT 内（可选）一条 ON 线和一个 INNER 层上的 MARK；
/// MARK 内一条远处的 0 层线（继承 INNER）和一条 ON 线（显式可见）。
fn write_fixture(dir: &Path, name: &str, parent_line: bool, inner_frozen: bool) -> PathBuf {
    let (flags, color) = if inner_frozen { (1, 7) } else { (0, -7) };
    let layers = format!(
        "0\nLAYER\n2\n0\n70\n0\n62\n7\n6\nCONTINUOUS\n\
         0\nLAYER\n2\nON\n70\n0\n62\n7\n6\nCONTINUOUS\n\
         0\nLAYER\n2\nINNER\n70\n{flags}\n62\n{color}\n6\nCONTINUOUS\n"
    );
    let mark = block("MARK", &(line("0", -50_000.0, 0.0, -50_000.0, 100.0) + &line("ON", 0.0, 0.0, 900.0, 300.0)));
    let mut parent_body = String::new();
    if parent_line {
        parent_body.push_str(&line("ON", 0.0, 0.0, 1000.0, 1000.0));
    }
    parent_body.push_str(&insert("MARK", "INNER", 2000.0));
    let parent = block("PARENT", &parent_body);
    let dxf = format!(
        "0\nSECTION\n2\nHEADER\n9\n$INSUNITS\n70\n4\n0\nENDSEC\n\
         0\nSECTION\n2\nTABLES\n0\nTABLE\n2\nLAYER\n70\n3\n{layers}0\nENDTAB\n0\nENDSEC\n\
         0\nSECTION\n2\nBLOCKS\n{mark}{parent}0\nENDSEC\n\
         0\nSECTION\n2\nENTITIES\n{}0\nENDSEC\n0\nEOF\n",
        insert("PARENT", "ON", 0.0)
    );
    let p = dir.join(name);
    std::fs::write(&p, dxf).expect("write synthetic dxf");
    p
}

fn bbox_obj(v: &Value) -> [f64; 4] {
    ["xmin", "ymin", "xmax", "ymax"]
        .map(|k| v[k].as_f64().unwrap_or_else(|| panic!("bbox `{k}` missing: {v}")))
}

fn bbox_arr(v: &Value) -> [f64; 4] {
    let a = v.as_array().unwrap_or_else(|| panic!("bbox is not an array: {v}"));
    assert_eq!(a.len(), 4, "bbox must have 4 components: {v}");
    [0, 1, 2, 3].map(|i| a[i].as_f64().unwrap_or_else(|| panic!("bbox[{i}]: {v}")))
}

fn assert_close(tag: &str, what: &str, got: [f64; 4], want: [f64; 4]) {
    let ok = got.iter().zip(want).all(|(g, w)| (g - w).abs() <= 1e-6 * w.abs().max(1.0));
    assert!(ok, "{tag}: {what} {got:?} != {want:?}");
}

#[test]
fn visible_grandchildren_of_off_inner_inserts_frame_inspect_and_render_1452() {
    let tmp = hermetic_tempdir();
    let cases = [
        ("off-with-parent-line", true, false, [0.0, 0.0, 2900.0, 1000.0]),
        // 去掉 PARENT 自己的线后，孙级 ON 线是唯一可见几何，不能报 EMPTY_DRAWING。
        ("off-only-grandchild", false, false, [2000.0, 0.0, 2900.0, 300.0]),
        // 反例：内层冻结时整棵 MARK 子树不可见，只剩 x<=1000 的第一条线。
        ("frozen-inner", true, true, [0.0, 0.0, 1000.0, 1000.0]),
    ];
    for (tag, parent_line, inner_frozen, want) in cases {
        let src = write_fixture(tmp.path(), &format!("{tag}.dxf"), parent_line, inner_frozen);
        let s = path_str(&src);
        let common = ["--layout", "Model", "--no-rotate", "--json"];

        let mut args = vec!["inspect", s, "--full"];
        args.extend(common);
        let ins = run_json(&args);
        assert_close(tag, "inspect.bbox", bbox_obj(&ins["inspect"]["bbox"]), want);
        assert_close(tag, "inspect.extents_bbox", bbox_obj(&ins["inspect"]["extents_bbox"]), want);

        let png = tmp.path().join(format!("{tag}.png"));
        let mut args = vec!["render", s, "-o", path_str(&png), "--max-px", "500"];
        args.extend(common);
        let ren = run_json(&args);
        assert_close(tag, "render.bbox", bbox_arr(&ren["bbox"]), want);

        let svg = tmp.path().join(format!("{tag}.svg"));
        let mut args = vec!["render", s, "-o", path_str(&svg)];
        args.extend(common);
        let ren = run_json(&args);
        assert_close(tag, "svg.bbox", bbox_arr(&ren["bbox"]), want);
        // 曾因块包围盒缺失把整个 PARENT 剔除，导出空白 SVG。
        assert!(ren["elements_written"].as_u64().is_some_and(|n| n > 0), "{tag}: empty svg {ren}");
    }
}
