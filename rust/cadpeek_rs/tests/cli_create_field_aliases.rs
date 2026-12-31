#![cfg(feature = "cli")]
//! `start`/`end` and `text` are accepted for `from`/`to` and `value` (#243).

use acadrust::{CadDocument, DwgReader, DxfReader, EntityType};
use serde_json::{json, Value};
use std::path::Path;

pub mod support;
use support::{hermetic_cmd, hermetic_tempdir, path_str};

fn read_native(path: &Path) -> CadDocument {
    if path.extension().unwrap() == "dwg" {
        DwgReader::from_file(path).unwrap().read().unwrap()
    } else {
        DxfReader::from_file(path).unwrap().read().unwrap()
    }
}

/// Run `annotate` with `spec` as its JSON input. Ok is the result, Err the error message.
fn annotate(source: Option<&Path>, spec: &Value, out: &Path) -> Result<Value, String> {
    let input = out.with_extension("json");
    std::fs::write(&input, spec.to_string()).expect("write spec");
    let mut cmd = hermetic_cmd();
    cmd.arg("annotate");
    match source {
        Some(file) => cmd.args([path_str(file), "--edit"]),
        None => cmd.arg("--create"),
    };
    let run = cmd
        .args([path_str(&input), "-o", path_str(out), "--json"])
        .output()
        .expect("run CLI");
    let reply: Value = serde_json::from_slice(&run.stdout).expect("CLI JSON");
    if run.status.success() {
        Ok(reply)
    } else {
        Err(reply["message"].as_str().expect("error message").to_owned())
    }
}

/// Lines, outlines, texts and dimensions of every block, including the generated dimension graphics.
fn geometry(path: &Path) -> Vec<String> {
    let doc = read_native(path);
    let mut rows: Vec<_> = doc
        .entities()
        .filter_map(|e| match e {
            EntityType::Line(l) => Some(format!("line {:?} {:?}", l.start, l.end)),
            EntityType::LwPolyline(p) => Some(format!("polyline {:?}", p.vertices)),
            EntityType::Text(t) => Some(format!("text {:?} {}", t.insertion_point, t.value)),
            EntityType::MText(m) => Some(format!("mtext {:?} {}", m.insertion_point, m.value)),
            EntityType::Dimension(d) => Some(format!("dimension {}", d.measurement())),
            _ => None,
        })
        .collect();
    rows.sort();
    let height = doc.dim_styles.get("Standard").expect("Standard").dimtxt;
    rows.insert(0, format!("dimtxt {height}"));
    rows
}

/// One drawing that reaches every reader of these fields: typed block entities, references by id,
/// snap points, a dimension chain and the dimension height inferred from the shortest span.
fn drawing(from: &str, to: &str, value: &str) -> Value {
    json!({
        "units": "mm",
        "blocks": [{"name": "MARK", "entities": [
            {"type": "line", from: [0, 0], to: [40, 0]},
            {"type": "text", "at": [0, 10], value: "块内", "height": 5},
        ]}],
        "entities": [
            {"type": "line", "id": "base", from: [0, 0], to: [2400, 0]},
            {"type": "line", from: {"snap": "midpoint", "of": "base"}, to: [1200, 900]},
            {"type": "rect", from: [0, 0], to: [2400, 1800]},
            {"type": "text", "at": [100, 100], value: "客厅", "height": 50},
            {"type": "mtext", "at": [100, 400], value: "NOTE", "height": 50, "width": 600},
            {"type": "insert", "block": "MARK", "at": [300, 300]},
            {"type": "dimension", "axis": "x", from: [0, 0], to: [1200, 0], "offset": -200},
            {"type": "dimension", "axis": "x", "chain": true, to: [2400, 0]},
        ],
        "operations": [{"op": "add", "type": "line", from: [0, 1800], to: [2400, 0]}],
    })
}

#[test]
fn aliases_draw_the_same_geometry_in_both_formats() {
    let dir = hermetic_tempdir();
    for ext in ["dxf", "dwg"] {
        let canonical = dir.path().join(format!("canonical.{ext}"));
        let aliased = dir.path().join(format!("aliased.{ext}"));
        annotate(None, &drawing("from", "to", "value"), &canonical).expect("canonical fields");
        annotate(None, &drawing("start", "end", "text"), &aliased).expect("aliased fields");

        let expected = geometry(&canonical);
        // Both dimensions span 1200, so the inferred height is 1200 / 24.
        assert_eq!(expected[0], "dimtxt 50");
        assert_eq!(expected.iter().filter(|row| row.starts_with("dimension ")).count(), 2);
        assert_eq!(geometry(&aliased), expected, "{ext}");
    }
}

#[test]
fn set_accepts_aliases() {
    let dir = hermetic_tempdir();
    let source = dir.path().join("source.dxf");
    let spec = json!({"units": "mm", "entities": [
        {"type": "line", "from": [0, 0], "to": [100, 0]},
        {"type": "text", "at": [0, 20], "value": "A", "height": 5},
    ]});
    let created = annotate(None, &spec, &source).expect("create");
    let handle = |i: usize| created["entities"][i]["handle_hex"].clone();
    let edit = json!({"snapshot_version": created["snapshot_version"], "operations": [
        {"op": "set", "handle_hex": handle(0), "start": [10, 0], "end": [100, 50]},
        {"op": "set", "handle_hex": handle(1), "text": "B", "expected_old": {"value": "A"}},
    ]});
    let edited = dir.path().join("edited.dxf");
    annotate(Some(&source), &edit, &edited).expect("edit");

    let (mut line, mut text) = (None, None);
    for e in read_native(&edited).entities() {
        match e {
            EntityType::Line(l) => line = Some([l.start.x, l.start.y, l.end.x, l.end.y]),
            EntityType::Text(t) => text = Some(t.value.clone()),
            _ => {}
        }
    }
    assert_eq!(line, Some([10., 0., 100., 50.]));
    assert_eq!(text.as_deref(), Some("B"));
}

#[test]
fn a_field_and_its_alias_together_are_refused() {
    let dir = hermetic_tempdir();
    let line = json!({"type": "line", "from": [0, 0], "start": [5, 5], "to": [10, 0]});
    let text = json!({"type": "text", "at": [0, 0], "value": "A", "text": "B", "height": 5});
    let good = json!({"type": "line", "from": [0, 0], "to": [10, 0]});
    for (name, spec, message) in [
        (
            "entity",
            json!({"units": "mm", "entities": [good, line]}),
            "entities[1]: unknown field `start`",
        ),
        (
            "block",
            json!({"units": "mm", "entities": [good],
                   "blocks": [{"name": "MARK", "entities": [text]}]}),
            "blocks[0]: unknown field `text`",
        ),
    ] {
        let out = dir.path().join(format!("{name}.dxf"));
        let error = annotate(None, &spec, &out).expect_err("both spellings");
        assert!(error.contains(message), "{name}: {error}");
        assert!(!out.exists());
    }
}
