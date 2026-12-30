#![cfg(all(feature = "cli", feature = "agent-compiler"))]
//! `d.insert(..., { attrs })` carries attribute values only, so replay
//! re-derives every ATTRIB from its ATTDEF and the INSERT transform. An ATTRIB
//! the source placed anywhere else must show up in the loss report (#1013).
use _rust_core::compiler_host::{eval_cad_script, CompilerEvalOpts};
use serde_json::Value;
use std::path::Path;

const LOSS: &str = "Insert(attribute_placement)";

fn workspace() -> tempfile::TempDir {
    let ws = tempfile::tempdir().unwrap();
    std::fs::create_dir(ws.path().join(".git")).unwrap();
    ws
}

fn eval(ws: &Path, code: &str) -> Value {
    let opts = CompilerEvalOpts {
        workspace: Some(ws.to_path_buf()),
        ..CompilerEvalOpts::default()
    };
    eval_cad_script(code, &opts).unwrap_or_else(|err| panic!("{err}\n{code}"))["result"].clone()
}

fn decompile(ws: &Path) -> Value {
    eval(ws, r#"return cad.open("source.dxf").decompile({ include_hidden: true });"#)
}

/// Every ATTRIB as `[value, x, y, rotation, height]`, sorted by value.
fn attribs(ws: &Path, path: &str) -> Vec<(String, [f64; 4])> {
    let script = format!(
        r#"return cad.open({path:?}).texts({{ include_hidden: true }})
            .filter(t => t.type === "ATTRIB").map(t => [t.text, t.x, t.y, t.rotation, t.height]);"#
    );
    let mut out: Vec<(String, [f64; 4])> = eval(ws, &script)
        .as_array()
        .unwrap()
        .iter()
        .map(|row| {
            let n = |i: usize| row[i].as_f64().unwrap();
            (row[0].as_str().unwrap().to_owned(), [n(1), n(2), n(3), n(4)])
        })
        .collect();
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

fn replay(ws: &Path, dec: &Value) {
    let code = format!("{}\nd.save(\"copy.dxf\");", dec["code"].as_str().unwrap());
    eval(ws, &code);
}

/// Rewrites the ATTRIB whose value is `value` in a DXF text, one group code at
/// a time, the way a grip edit in another CAD program changes only that ATTRIB.
fn edit_attrib(ws: &Path, value: &str, edit: impl Fn(&str, f64) -> f64) {
    rewrite_attrib(ws, value, |code, text| {
        let v = text.parse::<f64>().ok()?;
        let next = edit(code, v);
        (next != v).then(|| format!("{next:?}"))
    });
}

/// Retypes the value of the ATTRIB whose value is `value` and leaves every
/// placement group code alone, the way editing only the text in another CAD
/// program does.
fn retype_attrib(ws: &Path, value: &str, next: &str) {
    rewrite_attrib(ws, value, |code, text| (code == "1" && text == value).then(|| next.to_owned()));
}

fn rewrite_attrib(ws: &Path, value: &str, edit: impl Fn(&str, &str) -> Option<String>) {
    let path = ws.join("source.dxf");
    let text = std::fs::read_to_string(&path).unwrap();
    let mut lines: Vec<String> = text.lines().map(str::to_owned).collect();
    let mut start = 0;
    let mut hit = 0;
    while start + 1 < lines.len() {
        let mut end = start + 2;
        while end + 1 < lines.len() && lines[end].trim() != "0" {
            end += 2;
        }
        let is_target = lines[start + 1].trim() == "ATTRIB"
            && (start..end)
                .step_by(2)
                .any(|i| lines[i].trim() == "1" && lines[i + 1].trim() == value);
        if is_target {
            hit += 1;
            for i in (start..end).step_by(2) {
                let code = lines[i].trim().to_owned();
                if let Some(next) = edit(&code, lines[i + 1].trim()) {
                    lines[i + 1] = next;
                }
            }
        }
        start = end;
    }
    assert_eq!(hit, 1, "ATTRIB {value} not found exactly once");
    std::fs::write(&path, lines.join("\n") + "\n").unwrap();
}

const SOURCE: &str = r#"
const d = new cad.Drawing({ units: "mm" });
d.block("B", (b) => {
  b.line(2, 3, 12, 3);
  b.attdef("T", 5, 4, { height: 2.5, default: "x", rotation_deg: 15 });
  b.attdef("U", -1, -2, { height: 1 });
}, { base_point: [2, 3] });
d.block("OUTER", (b) => {
  b.line(0, 0, 1, 1);
  b.insert("B", 7, 9, { rotation_deg: 40, scale: 2, attrs: { T: "nested", U: "n2" } });
});
d.insert("B", 0, 0, { attrs: { T: "plain", U: "p" } });
d.insert("B", 100, 100, { rotation_deg: 30, attrs: { T: "rot", U: "r" } });
d.insert("B", 5000, -7000, { rotation_deg: 123.4, scale: 1e-3, attrs: { T: "tiny", U: "t" } });
d.insert("B", 1e6, 1e6, { rotation_deg: 315, scale: 1e4, attrs: { T: "huge", U: "h" } });
d.insert("B", -30, 20, { scale_x: 2, scale_y: 0.5, attrs: { T: "aniso", U: "a" } });
d.insert("OUTER", 300, -50, { rotation_deg: -20 });
d.save("source.dxf");
"#;

#[test]
fn derived_attributes_replay_without_loss_at_every_scale_and_depth() {
    let ws = workspace();
    eval(ws.path(), SOURCE);
    let dec = decompile(ws.path());
    let report = &dec["loss_report"];
    assert_eq!(report["lossy"], false, "{report}");
    assert!(report["skipped_by_type"].get(LOSS).is_none(), "{report}");
    replay(ws.path(), &dec);
    let (src, copy) = (attribs(ws.path(), "source.dxf"), attribs(ws.path(), "copy.dxf"));
    assert_eq!(src.len(), 12);
    assert_eq!(src, copy);
}

#[test]
fn attributes_placed_apart_from_their_definition_are_reported_lossy() {
    let ws = workspace();
    eval(ws.path(), SOURCE);
    // A grip move far below the text height, scaled with each insert, so the
    // tolerance is checked at the smallest and largest coordinates.
    edit_attrib(ws.path(), "plain", |c, v| if c == "10" { v + 20. } else if c == "20" { v + 7. } else { v });
    edit_attrib(ws.path(), "t", |c, v| if c == "10" { v + 1e-4 } else { v });
    edit_attrib(ws.path(), "h", |c, v| if c == "20" { v - 1e-2 } else { v });
    edit_attrib(ws.path(), "r", |c, v| if c == "50" { v + 5. } else { v });
    edit_attrib(ws.path(), "a", |c, v| if c == "40" { v * 1.5 } else { v });
    edit_attrib(ws.path(), "n2", |c, v| if c == "10" { v + 0.5 } else { v });
    let dec = decompile(ws.path());
    let report = &dec["loss_report"];
    assert_eq!(report["lossy"], true, "{report}");
    // One per INSERT whose ATTRIBs replay cannot restore: plain, tiny, huge,
    // rot, aniso at top level and the nested one inside OUTER.
    assert_eq!(report["skipped_by_type"][LOSS], 6, "{report}");
    assert_eq!(report["replayable"], true, "{report}");
    let code = dec["code"].as_str().unwrap();
    // The values still replay; only their placement is lost.
    for value in ["\"U\":\"p\"", "\"U\":\"t\"", "\"U\":\"h\"", "\"U\":\"r\"", "\"U\":\"a\"", "\"U\":\"n2\""] {
        assert!(code.contains(value), "missing {value} in {code}");
    }
}

/// `d.mirror` keeps each ATTRIB readable under MIRRTEXT=0. Replay derives the
/// ATTRIBs of the reflected INSERT it emits the same way, so a reflection
/// across the block's Y axis (i2: the start moves back one advance of the
/// value) comes back in place and is not reported. Mirroring the rotated i1
/// across its baseline keeps its text at -30°, while the emitted transform
/// (rotation 150°, X scale -1) derives it a half turn away, so only that
/// INSERT is reported, and replay really does move it.
#[test]
fn mirrored_readable_attributes_are_reported_only_where_replay_moves_them() {
    let ws = workspace();
    eval(
        ws.path(),
        r#"
        const d = new cad.Drawing({ units: "mm" });
        d.block("B", (b) => { b.line(0, 0, 10, 0); b.attdef("T", 3, 1, { height: 2.5, default: "x" }); });
        d.addInsert("B", 100, 100, { rotation_deg: 30, attrs: { T: "rot" }, id: "i1" });
        d.mirror("i1", [[0, 0], [1, 0]], { keep_source: false });
        d.addInsert("B", 200, 0, { attrs: { T: "plain" }, id: "i2" });
        d.mirror("i2", [[300, 0], [300, 1]], { keep_source: false });
        d.addInsert("B", 0, 0, { attrs: { T: "kept" } });
        d.save("source.dxf");
        "#,
    );
    let dec = decompile(ws.path());
    let report = &dec["loss_report"];
    assert_eq!(report["lossy"], true, "{report}");
    assert_eq!(report["skipped_by_type"][LOSS], 1, "{report}");
    assert_eq!(report["replayable"], true, "{report}");
    let code = dec["code"].as_str().unwrap();
    for value in ["\"T\":\"rot\"", "\"T\":\"plain\"", "\"T\":\"kept\""] {
        assert!(code.contains(value), "missing {value} in {code}");
    }
    replay(ws.path(), &dec);
    let (src, copy) = (attribs(ws.path(), "source.dxf"), attribs(ws.path(), "copy.dxf"));
    assert_eq!(src.len(), 3, "{src:?}");
    let pick = |rows: &[(String, [f64; 4])], value: &str| -> Vec<(String, [f64; 4])> {
        rows.iter().filter(|r| r.0 == value).cloned().collect()
    };
    for value in ["kept", "plain", "rot"] {
        assert_eq!(pick(&src, value).len(), 1, "{value} in {src:?}");
    }
    // The untouched INSERT and the Y-axis reflection replay in place...
    assert_eq!(pick(&src, "kept"), pick(&copy, "kept"));
    same_rows(&pick(&src, "plain"), &pick(&copy, "plain"));
    // ...while the reported one comes back elsewhere, so the report is no
    // false alarm.
    let (rot_src, rot_copy) = (pick(&src, "rot"), pick(&copy, "rot"));
    assert_eq!(rot_copy.len(), 1, "{copy:?}");
    assert!(!same_placement(&rot_src[0].1, &rot_copy[0].1), "{rot_src:?} replayed in place yet was reported");
}

/// INSERTs reflected by negative scales, one axis or both, down to 1e-2 and up
/// to 1e3 at 1e5 coordinates. `attach` reflects each ATTRIB in the block frame
/// under MIRRTEXT, so replay derives them the same way.
const MIRRORED_SOURCE: &str = r#"
const d = new cad.Drawing({ units: "mm" });
d.block("B", (b) => {
  b.line(2, 3, 12, 3);
  b.attdef("T", 5, 4, { height: 2.5, default: "x", rotation_deg: 15 });
  b.attdef("U", -1, -2, { height: 1 });
}, { base_point: [2, 3] });
d.insert("B", 40, 40, { scale_x: -1.5, scale_y: 0.75, rotation_deg: 20, attrs: { T: "mx", U: "m" } });
d.insert("B", -40, 40, { scale_x: 1, scale_y: -2, attrs: { T: "my", U: "n" } });
d.insert("B", 60, -40, { scale_x: -1, scale_y: -1, rotation_deg: 33, attrs: { T: "mxy", U: "o" } });
d.insert("B", 2e5, -3e5, { scale_x: -1e3, scale_y: 1e-2, rotation_deg: 271, attrs: { T: "mext", U: "e" } });
d.save("source.dxf");
"#;

/// Equal up to the round trip through DXF text and degrees, with angles
/// compared on the circle.
fn same_rows(src: &[(String, [f64; 4])], copy: &[(String, [f64; 4])]) {
    assert_eq!(src.len(), copy.len(), "{src:?} != {copy:?}");
    for (a, b) in src.iter().zip(copy) {
        assert_eq!(a.0, b.0);
        assert!(same_placement(&a.1, &b.1), "{a:?} != {b:?}");
    }
}

/// `[x, y, rotation, height]` of two ATTRIBs equal up to the round trip
/// through DXF text and degrees, with the rotation compared on the circle.
fn same_placement(a: &[f64; 4], b: &[f64; 4]) -> bool {
    (0..4).all(|i| {
        let (p, q) = (a[i], b[i]);
        let d = if i == 2 { ((p - q).rem_euclid(360.)).min((q - p).rem_euclid(360.)) } else { (p - q).abs() };
        d <= 1e-9 * p.abs().max(q.abs()).max(1.)
    })
}

#[test]
fn negative_scale_attributes_replay_without_loss() {
    let ws = workspace();
    eval(ws.path(), MIRRORED_SOURCE);
    let dec = decompile(ws.path());
    let report = &dec["loss_report"];
    assert_eq!(report["lossy"], false, "{report}");
    assert!(report["skipped_by_type"].get(LOSS).is_none(), "{report}");
    assert!(report["skipped_by_type"].get("Insert(attributes)").is_none(), "{report}");
    replay(ws.path(), &dec);
    let (src, copy) = (attribs(ws.path(), "source.dxf"), attribs(ws.path(), "copy.dxf"));
    assert_eq!(src.len(), 8);
    same_rows(&src, &copy);
}

#[test]
fn negative_scale_attributes_placed_apart_are_reported_lossy() {
    let ws = workspace();
    eval(ws.path(), MIRRORED_SOURCE);
    // A 1e-3 grip move near the origin and at 1e5 coordinates, and a half turn
    // that reads the reflected text the other way up.
    edit_attrib(ws.path(), "m", |c, v| if c == "10" { v + 1e-3 } else { v });
    edit_attrib(ws.path(), "e", |c, v| if c == "20" { v + 1e-3 } else { v });
    edit_attrib(ws.path(), "o", |c, v| if c == "50" { v + 180. } else { v });
    let dec = decompile(ws.path());
    let report = &dec["loss_report"];
    assert_eq!(report["lossy"], true, "{report}");
    assert_eq!(report["skipped_by_type"][LOSS], 3, "{report}");
    assert_eq!(report["replayable"], true, "{report}");
    let code = dec["code"].as_str().unwrap();
    for value in ["\"U\":\"m\"", "\"U\":\"e\"", "\"U\":\"o\"", "\"U\":\"n\""] {
        assert!(code.contains(value), "missing {value} in {code}");
    }
    replay(ws.path(), &dec);
    let (src, copy) = (attribs(ws.path(), "source.dxf"), attribs(ws.path(), "copy.dxf"));
    // The untouched reflected INSERT still replays in place.
    let untouched = |rows: &[(String, [f64; 4])]| -> Vec<(String, [f64; 4])> {
        rows.iter().filter(|r| r.0 == "my" || r.0 == "n").cloned().collect()
    };
    assert_eq!(untouched(&src).len(), 2);
    same_rows(&untouched(&src), &untouched(&copy));
}

/// Readable text reflected across its baseline (MIRRTEXT=0, negative X scale)
/// starts one advance back, so its placement depends on the value replay
/// passes: empty, CJK, 255 characters, a tag left to its default, down to 1e-3
/// and up to 1e4 at 1e6 coordinates.
const VALUE_SOURCE: &str = r#"
const d = new cad.Drawing({ units: "mm" });
d.block("B", (b) => {
  b.line(2, 3, 12, 3);
  b.attdef("T", 5, 4, { height: 2.5, default: "x", rotation_deg: 15 });
  b.attdef("U", -1, -2, { height: 1, default: "dflt" });
}, { base_point: [2, 3] });
d.insert("B", 10, 10, { scale_x: -1, scale_y: 1, attrs: { T: "", U: "short" } });
d.insert("B", 20, -10, { scale_x: -2, scale_y: 3, rotation_deg: 90, attrs: { T: "图号A", U: "b" } });
d.insert("B", 1e6, -1e6, { scale_x: -1e4, scale_y: 1e4, rotation_deg: 181, attrs: { T: "W".repeat(255), U: "c" } });
d.insert("B", -5, 5, { scale_x: -1e-3, scale_y: 1e-3, attrs: { T: "tiny" } });
d.save("source.dxf");
"#;

#[test]
fn reflected_readable_attributes_replay_with_their_own_values() {
    let ws = workspace();
    eval(ws.path(), VALUE_SOURCE);
    let dec = decompile(ws.path());
    let report = &dec["loss_report"];
    assert_eq!(report["lossy"], false, "{report}");
    assert!(report["skipped_by_type"].get(LOSS).is_none(), "{report}");
    assert!(report["skipped_by_type"].get("Insert(attributes)").is_none(), "{report}");
    replay(ws.path(), &dec);
    let (src, copy) = (attribs(ws.path(), "source.dxf"), attribs(ws.path(), "copy.dxf"));
    // Eight ATTRIBs; the empty one has no text to list.
    assert_eq!(src.len(), 7);
    // The tag the source left to its default replays as that default.
    assert!(src.iter().any(|r| r.0 == "dflt"));
    same_rows(&src, &copy);
}

#[test]
fn reflected_readable_attributes_retyped_in_place_are_reported_by_advance() {
    let ws = workspace();
    eval(ws.path(), VALUE_SOURCE);
    // Retyped without moving: replay starts the new value one advance of its
    // own back, so only a value of another advance comes back elsewhere.
    retype_attrib(ws.path(), "c", "");
    retype_attrib(ws.path(), "short", "longer text");
    retype_attrib(ws.path(), "b", "c");
    let dec = decompile(ws.path());
    let report = &dec["loss_report"];
    assert_eq!(report["lossy"], true, "{report}");
    assert_eq!(report["skipped_by_type"][LOSS], 2, "{report}");
    assert_eq!(report["replayable"], true, "{report}");
    let code = dec["code"].as_str().unwrap();
    for value in ["\"U\":\"c\"", "\"U\":\"longer text\"", "\"U\":\"\""] {
        assert!(code.contains(value), "missing {value} in {code}");
    }
}

#[test]
fn small_attrib_shift_at_geodetic_coordinates_is_still_reported_lossy() {
    let ws = workspace();
    eval(
        ws.path(),
        r#"
        const d = new cad.Drawing({ units: "mm" });
        d.block("B", (b) => { b.line(0, 0, 10, 0); b.attdef("T", 1, 2, { height: 2.5, default: "x" }); });
        d.insert("B", 1e7, 1e7, { attrs: { T: "geo" } });
        d.save("source.dxf");
        "#,
    );
    // 0.005 is < 1e-9 * 1e7 (0.01), so the old 1e-9 * span tolerance silently swallowed it.
    edit_attrib(ws.path(), "geo", |c, v| if c == "10" { v + 0.005 } else { v });
    let dec = decompile(ws.path());
    let report = &dec["loss_report"];
    assert_eq!(report["lossy"], true, "{report}");
    assert_eq!(report["skipped_by_type"][LOSS], 1, "{report}");
}
