#![cfg(all(feature = "cli", feature = "agent-compiler"))]
//! MIRRTEXT=0 keeps reflected text readable, so its start and end swap and it
//! moves by its advance. An ATTRIB must move by the advance `query` reports for
//! its own value, exactly as a TEXT of the same value does, and never by a
//! per-character estimate or a width shared by the ATTRIBs of one INSERT (#1331).
use _rust_core::compiler_host::{eval_cad_script, CompilerEvalOpts};
use serde_json::Value;

fn eval(code: &str) -> Value {
    let ws = tempfile::tempdir().unwrap();
    std::fs::create_dir(ws.path().join(".git")).unwrap();
    let opts = CompilerEvalOpts {
        workspace: Some(ws.path().to_path_buf()),
        ..CompilerEvalOpts::default()
    };
    eval_cad_script(code, &opts).unwrap_or_else(|err| panic!("{err}\n{code}"))["result"].clone()
}

fn bbox(v: &Value) -> [f64; 4] {
    let b = v.as_array().unwrap_or_else(|| panic!("no bbox in {v}"));
    [0, 1, 2, 3].map(|i| b[i].as_f64().unwrap())
}

/// An absolute tolerance from the smallest glyph height here (80): far above the
/// rounding of these coordinates (up to 1e4) and far below the 24..99 the
/// per-character estimate missed by, never scaled by the coordinates themselves.
const TOL: f64 = 80. * 1e-9;

fn same(actual: [f64; 4], expected: [f64; 4], case: &str) {
    for (a, e) in actual.into_iter().zip(expected) {
        assert!((a - e).abs() <= TOL, "{case}: {actual:?} != {expected:?}");
    }
}

/// Before and after boxes of every text, keyed `TYPE:value`, around one
/// `d.mirror` of every INSERT and TEXT the setup adds.
fn mirrored(setup: &str, axis: &str) -> Vec<(String, [f64; 4], [f64; 4])> {
    let script = format!(
        r#"
const d = new cad.Drawing({{ units: "mm" }});
const ids = [];
{setup}
d.save("before.dwg");
d.mirror(ids, {axis}, {{ keep_source: false }});
d.save("after.dwg");
const pick = f => {{
  const r = {{}};
  for (const t of cad.open(f).texts({{ include_hidden: true }})) r[t.type + ":" + t.text] = t.bbox;
  return r;
}};
return [pick("before.dwg"), pick("after.dwg")];
"#
    );
    let out = eval(&script);
    let (before, after) = (out[0].as_object().unwrap(), out[1].as_object().unwrap());
    assert_eq!(before.len(), after.len(), "{out}");
    before
        .iter()
        .map(|(k, b)| (k.clone(), bbox(b), bbox(&after[k])))
        .collect()
}

const VALUES: [&str; 6] = ["A-101", "主卧 15.2m²", "WC", "M1021", "1500x2100", "iiii WWWW"];

/// The labels of the report: one ATTRIB in a 1200 x 300 tag, and the same value
/// as a TEXT beside it, reflected across the Y axis.
#[test]
fn a_mirrored_tag_attribute_lands_where_the_same_text_does() {
    let mut setup = String::from(
        r#"d.block("TAG", b => { b.rect(0, 0, 1200, 300); b.attdef("NO", 60, 100, { height: 120, default: "X" }); });"#,
    );
    for (i, v) in VALUES.iter().enumerate() {
        let y = i as f64 * 2000.;
        setup += &format!(
            "\nids.push(d.addInsert(\"TAG\", 1000, {y}, {{ attrs: {{ NO: {v:?} }} }}));\nids.push(d.addText(1060, {}, {v:?}, {{ height: 120 }}));",
            y + 1100.
        );
    }
    let rows = mirrored(&setup, "[[0, 0], [0, 1]]");
    assert_eq!(rows.len(), 2 * VALUES.len(), "{rows:?}");
    for (key, before, after) in rows {
        same(after, [-before[2], before[1], -before[0], before[3]], &key);
    }
}

/// A style whose SHX font decodes rebar codes (`%%130` draws "Φ(Ⅰ)") is the font
/// `query` measures with, so a TEXT and an ATTRIB of that style move by the
/// styled advance, never by the narrower advance the same code has without it.
#[test]
fn styled_rebar_labels_move_by_the_advance_query_reports() {
    let mut setup = String::from(
        r#"d.textStyle("REBAR", { font_file: "tssdeng.shx" });
d.block("BAR", b => { b.attdef("NO", 0, 0, { height: 120, default: "X", style: "REBAR" }); });"#,
    );
    let values = ["%%13012@150", "2%%13225", "%%13416@200(4)"];
    for (i, v) in values.iter().enumerate() {
        let y = i as f64 * 1000.;
        setup += &format!(
            "\nids.push(d.addInsert(\"BAR\", 100, {y}, {{ attrs: {{ NO: {v:?} }} }}));\nids.push(d.addText(100, {}, {v:?}, {{ height: 120, style: \"REBAR\" }}));",
            y + 400.
        );
    }
    let rows = mirrored(&setup, "[[0, 0], [0, 1]]");
    assert_eq!(rows.len(), 2 * values.len(), "{rows:?}");
    for (key, before, after) in rows {
        assert!(key.contains('Φ'), "{key} must decode with the rebar font");
        same(after, [-before[2], before[1], -before[0], before[3]], &key);
    }
}

/// INSERTs whose ATTRIBs differ in width, one turned 90°, reflected across the
/// normal of the labels' baseline: each ATTRIB moves by its own advance. The
/// hidden ATTRIBs report no box; they only have to mirror without error.
#[test]
fn every_attribute_of_one_insert_moves_by_its_own_advance() {
    let setup = r#"
d.block("ROOM", b => {
  b.rect(0, 0, 3000, 600);
  b.attdef("NAME", 50, 400, { height: 150, default: "x" });
  b.attdef("AREA", 50, 150, { height: 100, default: "x" });
  b.attdef("CODE", 1500, 150, { height: 80, default: "x" });
  b.attdef("NOTE", 1500, 400, { height: 80, default: "x", invisible: true });
});
ids.push(d.addInsert("ROOM", 500, 700, { attrs: { NAME: "主卧", AREA: "15.2m²", CODE: "WWWWWWWW", NOTE: "iiiiiiii" } }));
ids.push(d.addInsert("ROOM", -4000, 900, { rotation_deg: 90, attrs: { NAME: "WC", AREA: "3.6m²", CODE: "M1021", NOTE: "1500x2100" } }));
"#;
    let rows = mirrored(setup, "[[0, 0], [0, 1]]");
    let attribs: Vec<_> = rows.iter().filter(|r| r.0.starts_with("ATTRIB:")).collect();
    assert_eq!(attribs.len(), 6, "{rows:?}");
    for (key, before, after) in attribs {
        same(*after, [-before[2], before[1], -before[0], before[3]], key);
    }
    // Reflected across the baseline of the horizontal labels instead.
    for (key, before, after) in mirrored(setup, "[[0, 0], [1, 0]]") {
        same(after, [before[0], -before[3], before[2], -before[1]], &key);
    }
}

/// A reflected INSERT replays from its values alone, so decompile must derive
/// each ATTRIB at the same measured place `d.mirror` left it (#1013).
#[test]
fn mirrored_attributes_of_several_widths_replay_in_place() {
    let dec = eval(
        r#"
const d = new cad.Drawing({ units: "mm" });
d.block("ROOM", b => {
  b.line(0, 0, 3000, 0);
  b.attdef("NAME", 50, 400, { height: 150, default: "x" });
  b.attdef("CODE", 1500, 150, { height: 80, default: "x" });
});
d.addInsert("ROOM", 500, 700, { attrs: { NAME: "主卧 15.2m²", CODE: "WWWWWWWW" }, id: "r" });
d.mirror("r", [[0, 0], [0, 1]], { keep_source: false });
d.save("source.dxf");
return cad.open("source.dxf").decompile({ include_hidden: true });
"#,
    );
    let report = &dec["loss_report"];
    assert!(report["skipped_by_type"].get("Insert(attribute_placement)").is_none(), "{report}");
    assert_eq!(report["replayable"], true, "{report}");
}
