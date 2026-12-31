#![cfg(all(feature = "cli", feature = "agent-compiler"))]
//! `summary()` and `inspect` give the same bounds for block references with attributes.
use serde_json::{json, Value};

#[path = "support/bounded_cli.rs"]
mod bounded_cli;
use bounded_cli::{hermetic_tempdir, path_str, run_json};

fn assert_box(actual: &Value, expected: [f64; 4], what: &str) {
    let actual: Vec<f64> = serde_json::from_value(actual.clone()).expect("four numbers");
    let close = actual.iter().zip(expected).all(|(a, e)| (a - e).abs() < 1e-3);
    assert!(actual.len() == 4 && close, "{what}: {actual:?}, expected {expected:?}");
}

#[test]
fn summary_and_saved_bounds_include_block_attributes_779() {
    let dir = hermetic_tempdir();
    let code = r#"
        const boxes = (name, place) => {
            const d = new cad.Drawing({ units: "mm" });
            d.block("ITEM", b => {
                b.line(0, 0, 10, 0);
                b.attdef("NOTE", 100, 50, { height: 5 });
            });
            place(d);
            d.save(name);
            const doc = cad.open(name);
            const box = doc.inspect({}).extents_bbox;
            return {
                summary: doc.summary().bbox,
                inspect: [box.xmin, box.ymin, box.xmax, box.ymax],
            };
        };
        const attrs = { NOTE: "FAR VALUE" };
        return {
            plain: boxes("plain.dxf", d => d.insert("ITEM", 0, 0, { attrs: attrs })),
            nested: boxes("nested.dxf", d => {
                d.block("OUTER", b => b.insert("ITEM", 0, 0, { attrs: attrs }));
                d.insert("OUTER", 200, 0, { rotation_deg: 90 });
            }),
        };"#;
    let args = ["eval", "--workspace", path_str(dir.path()), "--code", code, "--json"];
    let out = run_json(&args, dir.path(), "bounds");
    assert_eq!(out["ok"], json!(true), "{out}");
    for (name, expected) in [("plain", [0.0, 0.0, 125.5, 55.0]), ("nested", [145.0, 0.0, 200.0, 125.5])] {
        let boxes = &out["result"][name];
        assert_box(&boxes["inspect"], expected, &format!("{name} inspect"));
        assert_box(&boxes["summary"], expected, &format!("{name} summary"));
        let saved = std::fs::read_to_string(dir.path().join(format!("{name}.dxf"))).expect("read DXF");
        let corner = |variable: &str| {
            let after = saved.split(variable).nth(1).expect("header variable");
            let values: Vec<&str> = after.lines().map(str::trim).collect();
            [values[2], values[4]].map(|v| v.parse::<f64>().expect("coordinate"))
        };
        let ([x0, y0], [x1, y1]) = (corner("$EXTMIN"), corner("$EXTMAX"));
        assert_box(&json!([x0, y0, x1, y1]), expected, &format!("{name} saved"));
    }
}
