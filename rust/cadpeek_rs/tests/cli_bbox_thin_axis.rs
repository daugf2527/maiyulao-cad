#![cfg(feature = "cli")]
//! #889：inspect / render / pdf 公布的 bbox 必须逐轴保留精度并向外取整，回填给
//! `measure --bbox` 时不得裁掉任何可见几何（长短轴互换、平移后的窄椭圆与窄矩形）。
use serde_json::Value;
use std::f64::consts::PI;
use std::path::{Path, PathBuf};

pub mod support;
use support::{hermetic_cmd, hermetic_tempdir, path_str};

fn run_json(args: &[&str]) -> Value {
    let out = hermetic_cmd()
        .args(args)
        .output()
        .expect("spawn maiyulao-cad");
    assert!(
        out.status.success(),
        "maiyulao-cad {args:?} failed with {:?}: {}",
        out.status.code(),
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout)
        .unwrap_or_else(|e| panic!("stdout of {args:?} is not JSON: {e}"))
}

const DXF_HEAD: &str = "0\nSECTION\n2\nHEADER\n9\n$INSUNITS\n70\n4\n0\nENDSEC\n\
0\nSECTION\n2\nTABLES\n0\nTABLE\n2\nLAYER\n70\n1\n0\nLAYER\n2\n0\n70\n0\n62\n7\n6\nCONTINUOUS\n0\nENDTAB\n0\nENDSEC\n\
0\nSECTION\n2\nENTITIES\n";
const DXF_TAIL: &str = "0\nENDSEC\n0\nEOF\n";

fn write_dxf(dir: &Path, name: &str, entities: &str) -> PathBuf {
    let p = dir.join(name);
    std::fs::write(&p, format!("{DXF_HEAD}{entities}{DXF_TAIL}")).expect("write synthetic dxf");
    p
}

/// 闭合整椭圆：圆心 (cx, cy)、长轴端点相对向量 (mx, my)、短长轴比 ratio
fn ellipse(cx: f64, cy: f64, mx: f64, my: f64, ratio: f64) -> String {
    format!(
        "0\nELLIPSE\n8\n0\n10\n{cx}\n20\n{cy}\n30\n0\n11\n{mx}\n21\n{my}\n31\n0\n\
         40\n{ratio}\n41\n0\n42\n{}\n",
        2.0 * PI
    )
}

fn rectangle(x0: f64, y0: f64, x1: f64, y1: f64) -> String {
    format!(
        "0\nLWPOLYLINE\n8\n0\n90\n4\n70\n1\n10\n{x0}\n20\n{y0}\n10\n{x1}\n20\n{y0}\n\
         10\n{x1}\n20\n{y1}\n10\n{x0}\n20\n{y1}\n"
    )
}

fn num(v: &Value, key: &str) -> f64 {
    v[key]
        .as_f64()
        .unwrap_or_else(|| panic!("`{key}` missing or not a number: {v}"))
}

fn bbox4(v: &Value) -> [f64; 4] {
    let a = v.as_array().unwrap_or_else(|| panic!("bbox is not an array: {v}"));
    assert_eq!(a.len(), 4, "bbox must have 4 components: {v}");
    [0, 1, 2, 3].map(|i| a[i].as_f64().unwrap_or_else(|| panic!("bbox[{i}]: {v}")))
}

/// measure 结果中所有顶层数值型 `total_*` 字段（长度、净/毛面积等）
fn totals(v: &Value) -> Vec<(String, f64)> {
    let obj = v.as_object().unwrap_or_else(|| panic!("measure is not an object: {v}"));
    let mut out: Vec<(String, f64)> = obj
        .iter()
        .filter(|(k, _)| k.starts_with("total_"))
        .filter_map(|(k, x)| x.as_f64().map(|f| (k.clone(), f)))
        .collect();
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

fn measure(src: &str, bbox: Option<[f64; 4]>) -> Value {
    let mut args = vec!["measure", src, "--layout", "Model", "--json"];
    let flag = bbox.map(|b| format!("--bbox={},{},{},{}", b[0], b[1], b[2], b[3]));
    if let Some(f) = flag.as_deref() {
        args.push(f);
    }
    run_json(&args)
}

/// 公布的 bbox 回填 measure，与不裁剪的结果逐项一致；三条出口 bbox 一致且包含精确几何。
fn assert_backfill_is_lossless(tmp: &Path, tag: &str, src: &Path, exact: [f64; 4], area: f64) {
    let s = path_str(src);
    let ins = run_json(&["inspect", s, "--layout", "Model", "--json"]);
    let b = &ins["inspect"]["bbox"];
    let ib = ["xmin", "ymin", "xmax", "ymax"].map(|k| num(b, k));
    // 精确极值来自解析式；仅容许 f64 表示噪声（远小于 #889 塌缩的 1e-3 量级）。
    let noise = |v: f64| f64::EPSILON * 16.0 * v.abs().max(1.0);
    assert!(
        ib[0] <= exact[0] + noise(exact[0])
            && ib[1] <= exact[1] + noise(exact[1])
            && ib[2] >= exact[2] - noise(exact[2])
            && ib[3] >= exact[3] - noise(exact[3]),
        "{tag}: inspect.bbox {ib:?} must contain the exact extents {exact:?}"
    );
    for (ext, lo, hi) in [("width", ib[0], ib[2]), ("height", ib[1], ib[3])] {
        let got = num(b, ext);
        assert!(got > 0.0, "{tag}: collapsed {ext}: {b}");
        assert!((got - (hi - lo)).abs() <= noise(hi) + noise(lo), "{tag}: {ext} from bounds: {b}");
    }

    let jpg = tmp.join(format!("{tag}.jpg"));
    let pdf = tmp.join(format!("{tag}.pdf"));
    let ren = run_json(&["render", s, "--layout", "Model", "-o", path_str(&jpg), "--json"]);
    let doc = run_json(&["render", s, "--layout", "Model", "-o", path_str(&pdf), "--json"]);
    for (what, got) in [("render", bbox4(&ren["bbox"])), ("pdf", bbox4(&doc["pages"][0]["bbox"]))] {
        let same = got.iter().zip(ib).all(|(g, i)| (g - i).abs() <= noise(i));
        assert!(same, "{tag}: {what}.bbox {got:?} vs inspect.bbox {ib:?}");
    }

    let whole = measure(s, None);
    let back = measure(s, Some(ib));
    let net = num(&whole, "total_net_area");
    assert!((net - area).abs() <= 1e-6 * area, "{tag}: net area {net} vs exact {area}");
    let (tw, tb) = (totals(&whole), totals(&back));
    assert!(!tw.is_empty(), "{tag}: measure exposes totals: {whole}");
    let keys = |t: &[(String, f64)]| t.iter().map(|(k, _)| k.clone()).collect::<Vec<_>>();
    assert_eq!(keys(&tb), keys(&tw), "{tag}: measure totals keys");
    for ((k, w), (_, v)) in tw.iter().zip(&tb) {
        assert!(
            (w - v).abs() <= 1e-9 * w.abs().max(1.0),
            "{tag}: backfilled bbox changed `{k}`: {v} vs unclipped {w}"
        );
    }
}

#[test]
fn adjacent_float_boundary_preserves_every_edge_889() {
    let tmp = hermetic_tempdir();
    for (step, perimeter) in [(0.1, 4.0), (0.001, 0.04), (1e-5, 0.0004)] {
        let (x, y) = (13.0 * step, 7.0 * step);
        let src = write_dxf(tmp.path(), &format!("rect-{step}.dxf"), &rectangle(0.0, 0.0, x, y));
        let s = path_str(&src);
        let ins = run_json(&["inspect", s, "--layout", "Model", "--json"]);
        let bounds = ["xmin", "ymin", "xmax", "ymax"].map(|k| num(&ins["inspect"]["bbox"], k));
        assert!(bounds[2] >= x && bounds[3] >= y, "{bounds:?} cuts ({x}, {y})");
        let whole = measure(s, None);
        let cropped = measure(s, Some(bounds));
        assert_eq!(num(&whole, "total_linear_length"), perimeter);
        assert_eq!(totals(&cropped), totals(&whole), "step {step}, bounds {bounds:?}");
    }
}

#[test]
fn published_bbox_backfills_measure_without_loss_889() {
    let tmp = hermetic_tempdir();
    let (a, b) = (100.0, 0.001);
    let ratio = b / a;
    let cases = [
        ("thin-x", ellipse(0.0, 0.0, a, 0.0, ratio), [-a, -b, a, b], PI * a * b),
        ("thin-y", ellipse(0.0, 0.0, 0.0, a, ratio), [-b, -a, b, a], PI * a * b),
        (
            "thin-shifted",
            ellipse(5000.0, -3000.0, a, 0.0, ratio),
            [5000.0 - a, -3000.0 - b, 5000.0 + a, -3000.0 + b],
            PI * a * b,
        ),
        (
            "rect-shifted",
            rectangle(1000.0, 2000.0, 1300.0, 2000.0004),
            [1000.0, 2000.0, 1300.0, 2000.0004],
            300.0 * 0.0004,
        ),
    ];
    for (tag, entity, exact, area) in cases {
        let src = write_dxf(tmp.path(), &format!("{tag}.dxf"), &entity);
        assert_backfill_is_lossless(tmp.path(), tag, &src, exact, area);
    }
}

/// 对照组：#889 修复前公布的塌缩 bbox（短轴舍入为 0）确实会把椭圆面积裁成 0，
/// 证明上面的无损断言对该缺陷敏感。
#[test]
fn collapsed_bbox_control_loses_the_ellipse_889() {
    let tmp = hermetic_tempdir();
    let src = write_dxf(tmp.path(), "thin.dxf", &ellipse(0.0, 0.0, 100.0, 0.0, 1e-5));
    let s = path_str(&src);
    let whole = measure(s, None);
    let collapsed = measure(s, Some([-100.0, 0.0, 100.0, 0.0]));
    assert!(num(&whole, "total_net_area") > 0.0, "{whole}");
    assert_eq!(num(&collapsed, "total_net_area"), 0.0, "{collapsed}");
}
