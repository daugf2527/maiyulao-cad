#![cfg(feature = "cli")]
//! measure --loops 的闭环去重 —— CLI 黑盒测试
//! 去重按几何判定重复闭环。本文件锁定两种现行行为：
//! 1. 两个完全重合、分属图层 A 与 B 的闭合 LWPOLYLINE 矩形被合并为一行（行上只保留图层 A，
//!    measurement.source_records == 2）；
//! 2. 两个关于原点 x2 位似（形状相同、包围盒不同）的同层矩形不被当作重复，两行都保留。
//! 夹具用 acadrust CadDocument + DxfWriter 写入带空 .git 目录的 TempDir；二进制以绝对路径调用，子进程清除所有
//! CADPEEK_* / MAIYULAO_* 变量，不传 --context / --save-context，不断言含临时目录路径的字段。
use acadrust::{entities::LwPolyline, types::Vector2, CadDocument, DxfWriter, EntityType};
use serde_json::Value;
use std::path::{Path, PathBuf};

#[path = "support/bounded_cli.rs"]
mod bounded_cli;
use bounded_cli::{hermetic_tempdir, path_str, run_json};

/// 闭合 LWPOLYLINE 矩形 [x0, y0, x1, y1]
fn rect(doc: &mut CadDocument, layer: &str, [x0, y0, x1, y1]: [f64; 4]) {
    let mut p = LwPolyline::from_points(vec![
        Vector2::new(x0, y0),
        Vector2::new(x1, y0),
        Vector2::new(x1, y1),
        Vector2::new(x0, y1),
    ]);
    p.close();
    p.common.layer = layer.to_string();
    doc.add_entity(EntityType::LwPolyline(p)).expect("add LWPOLYLINE");
}

/// 按 (图层, 矩形) 写入 name，返回路径
fn write_rects(tmp: &Path, name: &str, rects: &[(&str, [f64; 4])]) -> PathBuf {
    let mut doc = CadDocument::new();
    for &(layer, r) in rects {
        rect(&mut doc, layer, r);
    }
    let file = tmp.join(name);
    DxfWriter::new(&doc).write_to_file(&file).expect("write DXF");
    file
}

/// measure --loops --json 的 loops 数组
fn measure_loops(tmp: &Path, file: &Path, tag: &str) -> Vec<Value> {
    let v = run_json(&["measure", path_str(file), "--loops", "--json"], tmp, tag);
    assert_eq!(v["ok"], true, "{tag}: ok");
    v["loops"].as_array().unwrap_or_else(|| panic!("{tag}: loops missing: {v}")).clone()
}

fn area(lp: &Value, tag: &str) -> f64 {
    lp["area"].as_f64().unwrap_or_else(|| panic!("{tag}: loop area missing: {lp}"))
}

/// 锁定现行行为：图层 A 与 B 上完全重合的两个闭合矩形（100 x 50，左下角 (1000, 500)）被合并为一行，行的
/// layer 为 "A"，measurement.source_records == 2（图层 B 的来源只体现在计数中）。
/// 这锁定的是现行行为而不是期望行为；改变该行为（例如按图层分别保留两行）时必须同步更新本测试与 CHANGELOG。
#[test]
fn coincident_loops_on_two_layers_merge_into_one_row() {
    let tmp = hermetic_tempdir();
    let r = [1000.0, 500.0, 1100.0, 550.0];
    let file = write_rects(tmp.path(), "coincident.dxf", &[("A", r), ("B", r)]);
    let tag = "coincident loops on layers A and B";
    let loops = measure_loops(tmp.path(), &file, tag);
    assert_eq!(loops.len(), 1, "{tag}: rows {loops:?}");
    let lp = &loops[0];
    assert_eq!(lp["layer"], "A", "{tag}: layer of the merged row");
    assert_eq!(lp["measurement"]["source_records"], 2, "{tag}: source_records of the merged row");
    let a = area(lp, tag);
    assert!((a - 5000.0).abs() <= 5000.0 * 1e-9, "{tag}: area {a}");
}

/// 关于原点 x2 位似的两个同层闭合矩形 (10,10)-(60,110) 与 (20,20)-(120,220) 形状相同但不重合，两行都保留，
/// 面积之和 5000 + 20000 = 25000
#[test]
fn homothetic_loops_about_origin_are_both_kept() {
    let tmp = hermetic_tempdir();
    let rects = [("A", [10.0, 10.0, 60.0, 110.0]), ("A", [20.0, 20.0, 120.0, 220.0])];
    let file = write_rects(tmp.path(), "homothetic.dxf", &rects);
    let tag = "homothetic loops about the origin";
    let loops = measure_loops(tmp.path(), &file, tag);
    assert_eq!(loops.len(), 2, "{tag}: rows {loops:?}");
    let total: f64 = loops.iter().map(|lp| area(lp, tag)).sum();
    assert!((total - 25_000.0).abs() <= 25_000.0 * 1e-6, "{tag}: total loop area {total}");
}
