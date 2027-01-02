//! #1324：*T 块内合计格 MTEXT 的 `AcExpr Sum` 公式字段，AutoCAD 存下的缓存（`$3024.00` /
//! `$8028.00`）必须原样绘出，不能被实时重算（货币格式单元格读作空格、求和得 `$0.00`）覆盖；
//! 绘出的合计须与 `inspect` 的 `native_tables` 单元格口径一致，逐行金额保持不变。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::Value;

const FIXTURE: &str = "blocks_and_tables_-_metric.dwg";
const LAYOUT: &str = "ISO A1";
/// 门窗明细表合计格 MTEXT 句柄（*T 块内），以及 AutoCAD 保存的合计缓存。
const TOTALS: [(&str, &str); 2] = [("4187A", "$3024.00"), ("41772", "$8028.00")];
/// 合计上方的逐行金额格：本就是普通文字，修复前后都不应变化。
const LINE_ITEMS: [(&str, &str); 3] =
    [("4183F", "$378.00"), ("4184A", "$1323.00"), ("41737", "$3780.00")];

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/public_dwgs")
        .join(FIXTURE)
}

fn run(args: &[&str]) -> String {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_maiyulao-cad"));
    cmd.args(args);
    for (k, _) in std::env::vars() {
        if k.starts_with("CADPEEK_") || k.starts_with("MAIYULAO_") {
            cmd.env_remove(k);
        }
    }
    let out = cmd.output().expect("spawn maiyulao-cad");
    assert!(
        out.status.success(),
        "maiyulao-cad {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn drawn_labels(src: &Path) -> HashMap<String, String> {
    let td = tempfile::tempdir().expect("tempdir");
    let png = td.path().join("sheet.png");
    let labels = td.path().join("labels.json");
    run(&[
        "render",
        src.to_str().unwrap(),
        "-o",
        png.to_str().unwrap(),
        "--layout",
        LAYOUT,
        "--labels-json",
        labels.to_str().unwrap(),
        "--json",
    ]);
    let v: Value = serde_json::from_slice(&std::fs::read(&labels).expect("labels json"))
        .expect("parse labels json");
    let rows = v
        .as_array()
        .or_else(|| v["labels"].as_array())
        .expect("labels array");
    rows.iter()
        .filter_map(|l| Some((l["handle"].as_str()?.to_string(), l["text"].as_str()?.to_string())))
        .collect()
}

fn inspect_totals(src: &Path) -> Vec<String> {
    let v: Value = serde_json::from_str(&run(&[
        "inspect",
        src.to_str().unwrap(),
        "--layout",
        LAYOUT,
        "--json",
    ]))
    .expect("parse inspect json");
    let tables = v["inspect"]["native_tables"].as_array().expect("native_tables");
    let mut out = Vec::new();
    for t in tables {
        for row in t["grid"].as_array().into_iter().flatten() {
            let cells = row.as_array().expect("grid row");
            let first = cells.first().and_then(Value::as_str).unwrap_or_default();
            if first.starts_with("ESTIMATED COST") {
                out.push(cells.last().and_then(Value::as_str).unwrap_or_default().to_string());
            }
        }
    }
    out
}

#[test]
fn table_formula_totals_draw_their_saved_cache_not_a_zero_live_sum() {
    let src = fixture();
    assert!(src.is_file(), "missing fixture {src:?}");
    let drawn = drawn_labels(&src);

    for (handle, want) in TOTALS {
        assert_eq!(
            drawn.get(handle).map(String::as_str),
            Some(want),
            "total cell MTEXT {handle} must draw AutoCAD's cached formula value"
        );
    }
    assert!(
        !drawn.values().any(|t| t.trim() == "$0.00"),
        "no table formula may draw a live `$0.00` over its cache"
    );
    for (handle, want) in LINE_ITEMS {
        assert_eq!(
            drawn.get(handle).map(String::as_str),
            Some(want),
            "line-item cell {handle} is plain text and must not change"
        );
    }

    let mut from_inspect = inspect_totals(&src);
    from_inspect.sort();
    let mut from_render: Vec<String> = TOTALS.iter().map(|(h, _)| drawn[*h].clone()).collect();
    from_render.sort();
    assert_eq!(from_render, from_inspect, "render totals must match inspect native_tables");
}
