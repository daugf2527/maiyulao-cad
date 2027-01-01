#![cfg(feature = "cli")]
//! `inserts` / `rawEntities` filter a dynamic block by its parent name (`Window`) as well as
//! by the raw anonymous definition (`*U48`), like `query --instances --block` (#1325).
mod support;

use serde_json::Value;
use std::path::Path;
use support::{hermetic_cmd, hermetic_tempdir, path_str};

fn eval_count(dir: &Path, code: &str) -> u64 {
    let out = hermetic_cmd()
        .current_dir(dir)
        .args(["eval", "--workspace", path_str(dir), "--code", code, "--json"])
        .output()
        .expect("spawn maiyulao-cad");
    let body: Value = serde_json::from_slice(&out.stdout).unwrap_or(Value::Null);
    assert!(
        out.status.success() && body["ok"] == true,
        "{code}: {body} {}",
        String::from_utf8_lossy(&out.stderr)
    );
    body["result"].as_u64().expect("count")
}

#[test]
fn doc_insert_listings_match_dynamic_parent_and_raw_names() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/public_dwgs/blocks_and_tables_-_metric.dwg");
    assert!(src.is_file(), "missing fixture {src:?}");
    let tmp = hermetic_tempdir();
    let dir = tmp.path();
    std::fs::copy(&src, dir.join("b.dwg")).expect("copy fixture");

    let inserts = |pat: &str| {
        eval_count(dir, &format!("return cad.open('b.dwg').inserts({{block:'{pat}'}}).length"))
    };
    let raw = |pat: &str| {
        eval_count(
            dir,
            &format!(
                "return cad.open('b.dwg',{{layout:'Model'}})\
                 .rawEntities({{block:'{pat}',limit:0}}).length"
            ),
        )
    };

    // 42 Window placements live in 14 anonymous `*U40`..`*U53` definitions; `*U` also covers the
    // four `Door - Bifold` placements in `*U38`/`*U39`.
    for count in [&inserts as &dyn Fn(&str) -> u64, &raw] {
        assert_eq!(count("Window"), 42);
        assert_eq!(count("wINDOW"), 42);
        assert_eq!(count("indo"), 42);
        // Raw names keep their existing substring rule.
        assert_eq!(count("*U4"), 30);
        assert_eq!(count("*U5"), 12);
        assert_eq!(count("*U"), 46);
        // Another dynamic parent stays separate, and unknown names match nothing.
        assert_eq!(count("Door - Bifold"), 4);
        assert_eq!(count("NoSuchBlock_1325"), 0);
    }
}
