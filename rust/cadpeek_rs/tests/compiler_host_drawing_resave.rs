#![cfg(all(feature = "cli", feature = "agent-compiler"))]
//! One `cad.Drawing` can be saved many times. Each save writes the whole drawing, and a failed
//! save can be repeated.

use _rust_core::compiler_host::{eval_cad_script, CompilerEvalOpts};
use acadrust::{CadDocument, DwgReader, DxfReader};
use serde_json::{json, Value};
use std::path::Path;

/// `err(f)` is the code and message of the error that `f` throws, or "". `kinds(path)` counts the
/// objects of a saved file by type.
const HELPERS: &str = r#"
const err = (f) => { try { f(); return ""; } catch (e) { return (e.code || "") + " " + e.message; } };
const kinds = (path) => {
  const doc = cad.open(path);
  const found = {};
  doc.rawEntities().forEach((e) => { found[e.type] = (found[e.type] || 0) + 1; });
  doc.close();
  return found;
};
"#;

fn workspace() -> tempfile::TempDir {
    let ws = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir(ws.path().join(".git")).expect("create .git boundary");
    ws
}

fn eval(ws: &Path, body: &str) -> Result<Value, String> {
    let opts = CompilerEvalOpts {
        workspace: Some(ws.to_path_buf()),
        max_instructions: 50_000_000,
        filename: "resave.js".to_owned(),
        ..Default::default()
    };
    eval_cad_script(&format!("{HELPERS}\n{body}"), &opts)
        .map(|out| out["result"].clone())
        .map_err(|e| e.to_string())
}

fn run(ws: &Path, body: &str) -> Value {
    eval(ws, body).unwrap_or_else(|e| panic!("script failed: {e}"))
}

fn assert_has(got: &Value, needle: &str) {
    let text = got.as_str().unwrap_or_else(|| panic!("expected an error text, got {got}"));
    assert!(text.contains(needle), "expected '{needle}' in '{text}'");
}

// ---- Save again ----

#[test]
fn a_second_save_writes_the_same_objects() {
    for (first, second) in [("a.dxf", "b.dxf"), ("a.dwg", "b.dwg"), ("a.dxf", "b.dwg"), ("a.dwg", "b.dxf")] {
        let ws = workspace();
        let got = run(
            ws.path(),
            &format!(
                r#"const d = new cad.Drawing({{ units: "mm" }});
                d.line(0, 0, 10, 0).circle(5, 5, 2);
                d.save("{first}");
                d.save("{second}");
                return [kinds("{first}"), kinds("{second}")];"#
            ),
        );
        assert_eq!(got, json!([{"LINE": 1, "CIRCLE": 1}, {"LINE": 1, "CIRCLE": 1}]), "{first} {second}");
    }
}

#[test]
fn objects_drawn_after_a_save_are_added_to_the_earlier_ones() {
    let ws = workspace();
    let got = run(
        ws.path(),
        r#"const d = new cad.Drawing({ units: "mm" });
        d.line(0, 0, 10, 0);
        d.save("a.dxf");
        d.circle(5, 5, 2);
        d.save("b.dxf");
        return [kinds("a.dxf"), kinds("b.dxf")];"#,
    );
    assert_eq!(got, json!([{"LINE": 1}, {"LINE": 1, "CIRCLE": 1}]));
}

#[test]
fn a_drawing_above_the_chunk_size_can_be_saved_twice() {
    let ws = workspace();
    let got = run(
        ws.path(),
        r#"const d = new cad.Drawing({ units: "mm" });
        for (let i = 0; i < 2100; i++) d.line(0, i, 10, i);
        const receipts = [d.save("a.dxf"), d.save("b.dwg")];
        d.circle(5, 5, 2);
        d.save("c.dxf");
        return [receipts.map((r) => r.entities_created), kinds("a.dxf"), kinds("b.dwg"), kinds("c.dxf")];"#,
    );
    assert_eq!(
        got,
        json!([[2100, 2100], {"LINE": 2100}, {"LINE": 2100}, {"LINE": 2100, "CIRCLE": 1}])
    );
}

#[test]
fn a_version_option_applies_to_one_save_only() {
    let ws = workspace();
    let got = run(
        ws.path(),
        r#"const d = new cad.Drawing({ units: "mm", version: "AC1027" });
        d.line(0, 0, 10, 0);
        return [d.save("a.dwg", { version: "AC1032" }).version, d.save("b.dwg").version];"#,
    );
    assert_eq!(got, json!(["AC1032", "AC1027"]));
}

const RICH: &str = r#"
const build = () => {
  const d = new cad.Drawing({ units: "mm" });
  d.linetype("LONG", [10, -5]);
  d.layer("OUTLINE", { color: 3, linetype: "LONG" });
  d.dimStyle("BIG", { text_height: 8 });
  d.textStyle("NARROW", { width_factor: 0.7 });
  d.layout("A3", [420, 297], [{ center: [210, 148], size: [380, 260], view_center: [50, 50], view_height: 300 }]);
  d.block("MARK", (b) => { b.circle(0, 0, 2); b.linearDim([0, 0], [4, 0], { offset: 3 }); });
  const edge = d.addRect(0, 0, 100, 100, { layer: "OUTLINE" });
  d.hatch(edge, { pattern: "SOLID" });
  d.insert("MARK", 20, 20).text(5, 5, "note", { style: "NARROW" });
  d.linearDim([0, 0], [100, 0], { offset: 15, style: "BIG" });
  d.linearDim([0, 0], [0, 100], { offset: 15, axis: "y" });
  d.offset(d.addCircle(50, 50, 10), 2, "outside");
  return d;
};
"#;

/// Tables, layouts and all objects with their handles.
fn dump(path: &Path) -> Vec<String> {
    let doc: CadDocument = if path.extension().is_some_and(|e| e == "dwg") {
        DwgReader::from_file(path).expect("open").read().expect("read")
    } else {
        DxfReader::from_file(path).expect("open").read().expect("read")
    };
    let mut out: Vec<String> = doc.entities().map(|e| format!("{e:?}")).collect();
    out.extend(doc.layers.iter().map(|l| format!("{l:?}")));
    out.extend(doc.line_types.iter().map(|l| format!("{l:?}")));
    out.extend(doc.text_styles.iter().map(|s| format!("{s:?}")));
    out.extend(doc.dim_styles.iter().map(|s| format!("{s:?}")));
    out.extend(doc.block_records.iter().map(|b| format!("{b:?}")));
    out.sort();
    out
}

#[test]
fn a_second_save_equals_a_drawing_that_is_saved_once() {
    for (first, second, once) in [("a.dxf", "b.dwg", "once.dwg"), ("a.dwg", "b.dxf", "once.dxf")] {
        let ws = workspace();
        run(
            ws.path(),
            &format!(
                r#"{RICH}
                const d = build();
                d.save("{first}");
                d.save("{second}");
                build().save("{once}");"#
            ),
        );
        let (again, single) = (dump(&ws.path().join(second)), dump(&ws.path().join(once)));
        assert!(single.len() > 20, "{once} has only {} records", single.len());
        assert_eq!(again, single, "{second}");
    }
}

#[test]
fn an_entity_ref_works_after_a_save() {
    let ws = workspace();
    let got = run(
        ws.path(),
        r#"const d = new cad.Drawing({ units: "mm" });
        const ring = d.addCircle(0, 0, 10);
        d.save("a.dxf");
        d.offset(ring, 2, "outside");
        d.save("b.dxf");
        return kinds("b.dxf");"#,
    );
    assert_eq!(got, json!({"CIRCLE": 2}));
}

#[test]
fn a_spec_taken_before_a_save_keeps_its_objects() {
    let ws = workspace();
    let got = run(
        ws.path(),
        r#"const d = new cad.Drawing({ units: "mm" });
        d.layer("A").line(0, 0, 10, 0, { layer: "A" });
        const spec = d.toSpec();
        d.save("a.dxf");
        return [spec.entities.length, spec.layers.length];"#,
    );
    assert_eq!(got, json!([1, 1]));
}

// ---- Retry after a failed save ----

#[test]
fn a_save_can_be_repeated_after_the_path_was_occupied() {
    let ws = workspace();
    std::fs::write(ws.path().join("taken.dxf"), b"keep me").expect("write");
    for count in [1, 2100] {
        let got = run(
            ws.path(),
            &format!(
                r#"const d = new cad.Drawing({{ units: "mm" }});
                for (let i = 0; i < {count}; i++) d.line(0, i, 10, i);
                const failed = err(() => d.save("taken.dxf"));
                d.circle(5, 5, 2);
                d.save("free-{count}.dxf");
                return [failed, kinds("free-{count}.dxf")];"#
            ),
        );
        assert_has(&got[0], "output already exists");
        assert_eq!(got[1], json!({"LINE": count, "CIRCLE": 1}));
    }
    assert_eq!(std::fs::read(ws.path().join("taken.dxf")).expect("read"), b"keep me");
}

/// Save each drawing after a change, more of them than can be open without a save.
fn assert_each_can_be_saved_again(count: usize, objects: usize, first_save: &str, change: &str) {
    let ws = workspace();
    std::fs::write(ws.path().join("taken.dxf"), b"keep me").expect("write");
    let got = run(
        ws.path(),
        &format!(
            r#"const all = [];
            for (let i = 0; i < {count}; i++) {{
              const d = new cad.Drawing({{ units: "mm" }});
              for (let k = 0; k < {objects}; k++) d.line(0, k, 10, k);
              {first_save}
              {change}
              all.push(d);
            }}
            return all.map((d, i) => {{ d.save("again" + i + ".dxf"); return kinds("again" + i + ".dxf"); }});"#
        ),
    );
    assert_eq!(got, json!(vec![json!({"LINE": objects}); count]));
    assert_eq!(std::fs::read(ws.path().join("taken.dxf")).expect("read"), b"keep me");
}

#[test]
fn many_small_drawings_can_be_saved_again_after_a_failed_save() {
    assert_each_can_be_saved_again(20, 1, r#"err(() => d.save("taken.dxf"));"#, "");
}

#[test]
fn many_large_drawings_can_be_saved_again_after_a_failed_save() {
    assert_each_can_be_saved_again(10, 2100, r#"err(() => d.save("taken.dxf"));"#, "");
}

#[test]
fn many_drawings_can_be_saved_after_their_content_was_rejected() {
    assert_each_can_be_saved_again(
        20,
        1,
        r#"d.layer("A", { linetype: "LONG" }); err(() => d.save("first" + i + ".dxf"));"#,
        r#"d.linetype("LONG", [10, -5]);"#,
    );
}

#[test]
fn many_drawings_can_be_changed_after_their_save() {
    assert_each_can_be_saved_again(20, 1, r#"d.save("first" + i + ".dxf");"#, r#"d.layer("NEXT");"#);
}

#[test]
fn a_save_can_be_repeated_after_a_wrong_version() {
    let ws = workspace();
    let got = run(
        ws.path(),
        r#"const d = new cad.Drawing({ units: "mm" });
        d.line(0, 0, 10, 0);
        const failed = err(() => d.save("a.dwg", { version: "AC9999" }));
        d.save("a.dwg", { version: "AC1027" });
        return [failed, kinds("a.dwg")];"#,
    );
    assert_has(&got[0], "AC9999");
    assert_eq!(got[1], json!({"LINE": 1}));
}

#[test]
fn a_missing_block_can_be_defined_after_a_failed_save() {
    let ws = workspace();
    let got = run(
        ws.path(),
        r#"const d = new cad.Drawing({ units: "mm" });
        d.line(0, 0, 10, 0).insert("MARK", 5, 5);
        const failed = err(() => d.save("a.dxf"));
        d.block("MARK", (b) => b.circle(0, 0, 2));
        d.save("a.dxf");
        return [failed, kinds("a.dxf")];"#,
    );
    assert_has(&got[0], "MARK");
    assert_eq!(got[1], json!({"LINE": 1, "INSERT": 1}));
}

#[test]
fn a_missing_operation_target_can_be_drawn_after_a_failed_save() {
    let ws = workspace();
    let got = run(
        ws.path(),
        r#"const d = new cad.Drawing({ units: "mm" });
        d.line(0, 0, 10, 0).offset("ring", 2, "outside");
        const failed = err(() => d.save("a.dxf"));
        d.circle(0, 0, 10, { id: "ring" });
        d.save("a.dxf");
        return [failed, kinds("a.dxf")];"#,
    );
    assert_has(&got[0], "ring");
    assert_eq!(got[1], json!({"LINE": 1, "CIRCLE": 2}));
}

#[test]
fn objects_accepted_before_a_failure_are_not_drawn_twice() {
    let ws = workspace();
    let got = run(
        ws.path(),
        r#"const d = new cad.Drawing({ units: "mm" });
        d.line(0, 0, 10, 0).circle(5, 5, 2).line(0, 9, 10, 9, { linetype: "LONG" });
        const failed = [err(() => d.save("a.dxf")), err(() => d.save("a.dxf"))];
        d.linetype("LONG", [10, -5]);
        d.save("a.dxf");
        return [failed[0], failed[0] === failed[1], kinds("a.dxf")];"#,
    );
    assert_has(&got[0], "LONG");
    assert_eq!((&got[1], &got[2]), (&json!(true), &json!({"LINE": 2, "CIRCLE": 1})));
}

#[test]
fn a_rejected_block_leaves_nothing_behind() {
    let ws = workspace();
    let got = run(
        ws.path(),
        r#"const d = new cad.Drawing({ units: "mm" });
        d.block("MARK", (b) => {
          b.linearDim([0, 0], [4, 0], { offset: 3 });
          b.line(0, 0, 4, 0, { linetype: "LONG" });
        });
        d.insert("MARK", 5, 5);
        const failed = err(() => d.save("a.dxf"));
        d.linetype("LONG", [10, -5]);
        d.save("a.dxf");
        return [failed, kinds("a.dxf")];"#,
    );
    assert_has(&got[0], "LONG");
    assert_eq!(got[1], json!({"INSERT": 1}));
    let doc = DxfReader::from_file(ws.path().join("a.dxf")).expect("open").read().expect("read");
    let graphics = doc.block_records.iter().filter(|b| b.name.starts_with("*D")).count();
    assert_eq!(graphics, 1, "one dimension owns one graphics block");
}

#[test]
fn a_failed_style_gives_the_same_error_each_time() {
    let ws = workspace();
    let got = run(
        ws.path(),
        r#"const d = new cad.Drawing({ units: "mm" });
        d.linetype("LONG", [10, -5]).textStyle("bad|name").line(0, 0, 10, 0);
        return [err(() => d.save("a.dxf")), err(() => d.save("a.dxf"))];"#,
    );
    assert_has(&got[0], "bad|name");
    assert_eq!(got[0], got[1]);
    assert!(!ws.path().join("a.dxf").exists());
}

/// The documentation says what a retry can repair, and what it cannot.
#[test]
fn an_invalid_object_cannot_be_repaired_but_a_missing_one_can() {
    let ws = workspace();
    let got = run(
        ws.path(),
        r#"const retry = (draw, repair) => {
          const d = new cad.Drawing({ units: "mm" });
          d.circle(0, 0, 5, { id: "c" });
          draw(d);
          const first = err(() => d.save("never.dxf"));
          repair(d);
          const name = "r" + Math.random() + ".dxf";
          const second = err(() => d.save(name));
          return [first !== "", second === "", first === second];
        };
        return {
          linetype: retry((d) => d.line(0, 0, 1, 1, { linetype: "L" }), (d) => d.linetype("L", [1, -1])),
          text_style: retry((d) => d.text(0, 0, "x", { style: "T" }), (d) => d.textStyle("T")),
          dim_style: retry((d) => d.linearDim([0, 0], [9, 0], { style: "S" }), (d) => d.dimStyle("S", { text_height: 1 })),
          insert: retry((d) => d.insert("B", 0, 0), (d) => d.block("B", (b) => b.line(0, 0, 1, 1))),
          operand: retry((d) => d.offset("x", 1, "outside"), (d) => d.circle(0, 0, 3, { id: "x" })),
          bad_operation: retry((d) => d.offset("c", 50, "inside"), (d) => d.offset("c", 1, "inside")),
          bad_object: retry((d) => d.raw({ type: "circle", center: [0, 0], radius: -1 }), (d) => d.circle(0, 0, 1)),
          bad_block: retry((d) => d.block("M", [{ type: "circle", center: [0, 0], radius: -1 }]), (d) => d.block("M", (b) => b.line(0, 0, 1, 1))),
          nested_block: retry((d) => d.block("P", (b) => b.insert("Q", 0, 0)), (d) => d.block("Q", (b) => b.line(0, 0, 1, 1))),
          base_style: retry((d) => d.dimStyle("X", { based_on: "Y" }), (d) => d.dimStyle("Y", { text_height: 1 })),
        };"#,
    );
    for repaired in ["linetype", "text_style", "dim_style", "insert", "operand"] {
        assert_eq!(got[repaired], json!([true, true, false]), "{repaired}: {got}");
    }
    for stuck in ["bad_operation", "bad_object", "bad_block", "nested_block", "base_style"] {
        assert_eq!(got[stuck], json!([true, false, true]), "{stuck}: {got}");
    }
}

// ---- Closed and released drawings ----

/// Every kind of change, then the two ways to read the drawing.
const REJECTED: &str = r#"
const ref = { id: "e_1" };
const uses = (d) => ({
  layer: () => d.layer("A"), linetype: () => d.linetype("L", [1, -1]),
  dimStyle: () => d.dimStyle("S", { text_height: 1 }), textStyle: () => d.textStyle("T"),
  layout: () => d.layout("P", [420, 297], []),
  line: () => d.line(0, 0, 1, 1), linePoints: () => d.line([0, 0], [1, 1]),
  circle: () => d.circle(0, 0, 1), arc: () => d.arc(0, 0, 1, 0, 90), rect: () => d.rect(0, 0, 1, 1),
  polyline: () => d.polyline([[0, 0], [1, 1]]), text: () => d.text(0, 0, "x"),
  linearDim: () => d.linearDim([0, 0], [1, 0]), hatch: () => d.hatch([[0, 0], [1, 0], [1, 1]]),
  offsetPolygon: () => d.offsetPolygon([[0, 0], [9, 0], [9, 9], [0, 9]], 1),
  labels: () => d.autoLayoutLabels([{ id: "a", anchor: [0, 0], width: 4, height: 2 }]),
  block: () => d.block("B", (b) => b.line(0, 0, 1, 1)), insert: () => d.insert("B", 0, 0),
  add: () => d.add({ type: "line", from: [0, 0], to: [1, 1] }), addLine: () => d.addLine(0, 0, 1, 1),
  raw: () => d.raw({ type: "line", from: [0, 0], to: [1, 1] }),
  fillet: () => d.fillet(ref, ref, 1), offset: () => d.offset(ref, 1, "outside"),
  mirror: () => d.mirror([ref], [[0, 0], [1, 0]]), array: () => d.array(ref, 1, 2, [5, 5]),
  save: () => d.save("late.dxf"), toSpec: () => d.toSpec(),
});
const accepted = (d, code) => {
  const all = uses(d);
  return Object.keys(all).filter((name) => err(all[name]).indexOf(code + " ") !== 0);
};
"#;

#[test]
fn a_closed_drawing_accepts_nothing() {
    let ws = workspace();
    let got = run(
        ws.path(),
        &format!(
            r#"{REJECTED}
            const fresh = new cad.Drawing(), small = new cad.Drawing(), large = new cad.Drawing();
            small.line(0, 0, 1, 1);
            for (let i = 0; i < 2100; i++) large.line(0, i, 1, i);
            const receipts = [fresh.close(), small.close(), large.close(), large.close(), small.dispose()];
            return [receipts, [fresh, small, large].map((d) => accepted(d, "COACH_DRAWING_CLOSED"))];"#
        ),
    );
    let closed: Vec<_> = got[0].as_array().expect("receipts").iter().map(|r| r["closed"].clone()).collect();
    assert_eq!(closed, [false, false, true, false, false]);
    assert_eq!(got[1], json!([[], [], []]));
    assert!(!ws.path().join("late.dxf").exists());
}

#[test]
fn many_drawings_can_be_created_and_saved_in_a_row() {
    let ws = workspace();
    let got = run(
        ws.path(),
        r#"for (let i = 0; i < 20; i++) {
          const d = new cad.Drawing({ units: "mm" });
          d.line(0, 0, 10, i);
          d.save("d" + i + ".dxf");
        }
        return kinds("d19.dxf");"#,
    );
    assert_eq!(got, json!({"LINE": 1}));
}

#[test]
fn the_ninth_drawing_releases_the_oldest_saved_one() {
    let ws = workspace();
    let got = run(
        ws.path(),
        &format!(
            r#"{REJECTED}
            const all = [];
            for (let i = 0; i < 8; i++) {{
              all.push(new cad.Drawing({{ units: "mm" }}));
              all[i].line(0, 0, 10, i);
              all[i].save("d" + i + ".dxf");
            }}
            const ninth = new cad.Drawing({{ units: "mm" }});
            ninth.circle(0, 0, 1);
            ninth.save("ninth.dxf");
            const open = accepted(all[0], "COACH_DRAWING_RELEASED");
            all[1].circle(5, 5, 2);
            all[1].save("again.dxf");
            return [open, kinds("d0.dxf"), kinds("ninth.dxf"), kinds("again.dxf"), all[0].close().closed];"#
        ),
    );
    assert_eq!(
        got,
        json!([[], {"LINE": 1}, {"CIRCLE": 1}, {"LINE": 1, "CIRCLE": 1}, false])
    );
    assert!(!ws.path().join("late.dxf").exists());
}

/// A wrong or occupied path is refused before a session is opened, so it releases no saved drawing.
/// The same drawing saved under a free path afterwards does release the oldest one (control).
#[test]
fn a_refused_path_releases_no_saved_drawing() {
    let ws = workspace();
    let got = run(
        ws.path(),
        r#"const all = [];
        for (let i = 0; i < 8; i++) {
          all.push(new cad.Drawing({ units: "mm" }));
          all[i].line(0, 0, 10, i);
          all[i].save("d" + i + ".dxf");
        }
        const code = (d) => err(() => d.toSpec()).split(" ")[0];
        const ninth = new cad.Drawing({ units: "mm" });
        ninth.circle(0, 0, 1);
        const refused = [
          err(() => ninth.save("ninth.txt")), err(() => ninth.save("d3.dxf")), err(() => ninth.save()),
        ];
        const kept = all.map(code);
        const draft = ninth.toSpec().entities.length;
        ninth.save("ninth.dxf");
        return [refused, kept, draft, all.map(code), kinds("ninth.dxf"), kinds("d3.dxf")];"#,
    );
    assert_has(&got[0][0], ".dwg or .dxf");
    assert_has(&got[0][1], "already exists");
    assert_has(&got[0][2], "requires output path");
    assert_eq!(got[1], json!(vec!["COACH_SPEC_SAVED"; 8]));
    assert_eq!(got[2], json!(1));
    let mut after = vec!["COACH_SPEC_SAVED"; 8];
    after[0] = "COACH_DRAWING_RELEASED";
    assert_eq!(got[3], json!(after));
    assert_eq!(got[4], json!({"CIRCLE": 1}));
    assert_eq!(got[5], json!({"LINE": 1}), "an occupied path is never overwritten");
    assert!(!ws.path().join("ninth.txt").exists());
}

#[test]
fn a_drawing_changed_after_its_save_is_not_released() {
    let ws = workspace();
    let got = run(
        ws.path(),
        r#"const all = [];
        for (let i = 0; i < 8; i++) {
          all.push(new cad.Drawing({ units: "mm" }));
          all[i].line(0, 0, 10, i);
          all[i].save("d" + i + ".dxf");
        }
        // The first change stays in the script, the second one is already in the native session.
        all[0].circle(5, 5, 2);
        for (let i = 0; i < 2048; i++) all[1].circle(i, 5, 2);
        const ninth = new cad.Drawing({ units: "mm" });
        ninth.line(0, 0, 1, 1);
        ninth.save("ninth.dxf");
        all[0].save("again0.dxf");
        all[1].save("again1.dxf");
        return [kinds("again0.dxf"), kinds("again1.dxf"), err(() => all[2].line(0, 0, 1, 1))];"#,
    );
    assert_eq!(got[0], json!({"LINE": 1, "CIRCLE": 1}));
    assert_eq!(got[1], json!({"LINE": 1, "CIRCLE": 2048}));
    assert_has(&got[2], "COACH_DRAWING_RELEASED");
}

#[test]
fn unsaved_drawings_are_never_released() {
    let ws = workspace();
    let failed = eval(
        ws.path(),
        r#"for (let i = 0; i < 9; i++) {
          const d = new cad.Drawing({ units: "mm" });
          for (let k = 0; k < 2048; k++) d.line(0, k, 10, k);
        }"#,
    )
    .expect_err("nine unsaved drawings");
    assert!(failed.contains("HEAP_LIMIT_EXCEEDED"), "{failed}");
    assert!(failed.contains("save()") && failed.contains("close()"), "{failed}");
}

#[test]
fn never_saved_drawings_reach_the_limit_also_when_others_failed_to_save() {
    let ws = workspace();
    let script = |streamed: usize| {
        format!(
            r#"for (let i = 0; i < 5; i++) {{
              const d = new cad.Drawing({{ units: "mm" }});
              d.line(0, 0, 10, i);
              err(() => d.save("bad.dxf", {{ version: "AC9999" }}));
            }}
            for (let i = 0; i < {streamed}; i++) {{
              const d = new cad.Drawing({{ units: "mm" }});
              for (let k = 0; k < 2048; k++) d.line(0, k, 10, k);
            }}
            return "done";"#
        )
    };
    assert_eq!(run(ws.path(), &script(8)), json!("done"));
    let failed = eval(ws.path(), &script(9)).expect_err("nine drawings without a save");
    assert!(failed.contains("HEAP_LIMIT_EXCEEDED"), "{failed}");
}

/// The limit of 500000 objects, with real drawings: most objects are in blocks.
#[test]
fn unsaved_objects_over_the_budget_are_an_error_after_all_saved_drawings_are_released() {
    let ws = workspace();
    let failed = eval(
        ws.path(),
        r#"const part = [];
        for (let i = 0; i < 2000; i++) part.push({ type: "point", at: [i, 0] });
        const drawing = (blocks) => {
          const d = new cad.Drawing({ units: "mm", max_entities: 500000 });
          for (let i = 0; i < blocks; i++) d.block("B" + i, part);
          return d.line(0, 0, 1, 1);
        };
        const code = (d) => err(() => d.toSpec()).split(" ")[0];
        const unsaved = drawing(249);
        err(() => unsaved.save("bad.dxf", { version: "AC9999" }));
        const first = drawing(1), second = drawing(1), third = drawing(1);
        first.save("first.dxf");
        const alone = code(first);
        second.save("second.dxf");
        const after = [code(first), code(second)];
        third.save("third.dxf");
        const next = new cad.Drawing({ units: "mm" });
        next.line(0, 0, 1, 1).save("next.dxf");
        const text = [alone].concat(after, code(second), code(third), code(unsaved)).join(" ");
        new cad.Drawing({ units: "mm" }).text(0, 0, text).save("codes.dxf");
        const more = drawing(1);
        err(() => more.save("bad.dxf", { version: "AC9999" }));
        new cad.Drawing({ units: "mm" }).line(0, 0, 1, 1).save("last.dxf");"#,
    )
    .expect_err("more than 500000 unsaved objects");
    assert!(failed.contains("HEAP_LIMIT_EXCEEDED"), "{failed}");
    assert!(failed.contains("500000 objects") && failed.contains("close()"), "{failed}");
    assert!(ws.path().join("next.dxf").exists() && !ws.path().join("last.dxf").exists());
    let codes = dump(&ws.path().join("codes.dxf")).into_iter().find(|e| e.contains("COACH_")).expect("codes");
    let (saved, released) = ("COACH_SPEC_SAVED", "COACH_DRAWING_RELEASED");
    let expected = [saved, released, saved, released, released, "COACH_SPEC_STREAMED"].join(" ");
    assert!(codes.contains(&expected), "{codes}");
}

// ---- toSpec() ----

#[test]
fn to_spec_works_below_the_chunk_size_only() {
    let ws = workspace();
    let got = run(
        ws.path(),
        r#"const spec = (n) => {
          const d = new cad.Drawing({ units: "mm" });
          for (let i = 0; i < n; i++) d.line(0, i, 10, i);
          try { return d.toSpec().entities.length; } catch (e) { return [e.code, e.message, e.detail.chunk_size]; }
        };
        return [spec(2047), spec(2048), spec(2049)];"#,
    );
    assert_eq!(got[0], 2047);
    for streamed in [&got[1], &got[2]] {
        assert_eq!((&streamed[0], &streamed[2]), (&json!("COACH_SPEC_STREAMED"), &json!(2048)));
        assert_has(&streamed[1], "2048");
        assert!(!streamed[1].as_str().unwrap().contains(">2048"), "{streamed}");
    }
}

#[test]
fn to_spec_names_auto_layout_labels_as_a_reason() {
    let ws = workspace();
    let got = run(
        ws.path(),
        r#"const d = new cad.Drawing({ units: "mm" });
        d.line(0, 0, 10, 0);
        d.autoLayoutLabels([{ id: "a", anchor: [0, 0], width: 4, height: 2 }]);
        return err(() => d.toSpec());"#,
    );
    assert_has(&got, "COACH_SPEC_STREAMED");
    assert_has(&got, "autoLayoutLabels()");
}

#[test]
fn to_spec_still_works_after_the_path_of_a_small_drawing_was_occupied() {
    let ws = workspace();
    std::fs::write(ws.path().join("taken.dxf"), b"keep me").expect("write");
    let got = run(
        ws.path(),
        r#"const d = new cad.Drawing({ units: "mm" });
        d.layer("A").line(0, 0, 10, 0, { layer: "A" });
        const failed = [err(() => d.save("taken.dxf")), err(() => d.save("a.png")), err(() => d.save())];
        const spec = d.toSpec();
        d.save("free.dxf");
        return [failed, spec.entities.length, spec.layers.length, err(() => d.toSpec()), kinds("free.dxf")];"#,
    );
    for (n, text) in ["output already exists", ".dwg or .dxf", "requires output path"].iter().enumerate() {
        assert_has(&got[0][n], text);
    }
    assert_eq!((&got[1], &got[2]), (&json!(1), &json!(1)));
    assert_has(&got[3], "COACH_SPEC_SAVED");
    assert_eq!(got[4], json!({"LINE": 1}));
}

#[test]
fn to_spec_reports_a_save_only_after_a_file_was_written() {
    let ws = workspace();
    let got = run(
        ws.path(),
        r#"const d = new cad.Drawing({ units: "mm" });
        d.line(0, 0, 10, 0);
        const failed = err(() => d.save("free.dxf", { version: "AC9999" }));
        const before = err(() => d.toSpec());
        d.save("free.dxf");
        return [failed, before, err(() => d.toSpec()), kinds("free.dxf")];"#,
    );
    assert_has(&got[0], "AC9999");
    assert_has(&got[1], "COACH_SPEC_STREAMED");
    assert_has(&got[1], "save()");
    assert_has(&got[2], "COACH_SPEC_SAVED");
    assert_eq!(got[3], json!({"LINE": 1}));
}

#[test]
fn to_spec_never_returns_a_part_of_a_saved_drawing() {
    let ws = workspace();
    std::fs::write(ws.path().join("taken.dxf"), b"keep me").expect("write");
    let got = run(
        ws.path(),
        r#"const seen = [];
        for (const count of [1, 2100]) {
          const d = new cad.Drawing({ units: "mm" });
          for (let i = 0; i < count; i++) d.line(0, i, 10, i);
          d.save("a" + count + ".dxf");
          seen.push(err(() => d.toSpec()));
          d.circle(5, 5, 2);
          seen.push(err(() => d.toSpec()));
          for (let i = 0; i < 2048; i++) d.circle(i, 5, 2);
          seen.push(err(() => d.toSpec()));
          err(() => d.save("taken.dxf"));
          seen.push(err(() => d.toSpec()));
        }
        return seen;"#,
    );
    let seen = got.as_array().expect("codes");
    assert_eq!(seen.len(), 8);
    for text in seen {
        assert_has(text, "COACH_SPEC_SAVED");
    }
}

// ---- Interplay with main: nested block definitions (#795) and polyline widths (#817) ----

/// For each name, how many block records of a DXF file have it, and how many objects the first
/// of them owns.
fn block_sizes(path: &Path, names: &[&str]) -> Vec<(usize, usize)> {
    let doc = DxfReader::from_file(path).expect("open").read().expect("read");
    names
        .iter()
        .map(|name| {
            let found: Vec<_> = doc.block_records.iter().filter(|b| b.name.eq_ignore_ascii_case(name)).collect();
            (found.len(), found.first().map_or(0, |b| b.entity_handles.len()))
        })
        .collect()
}

#[test]
fn a_nested_block_definition_is_written_once_by_every_save() {
    let ws = workspace();
    let got = run(
        ws.path(),
        r#"const d = new cad.Drawing({ units: "mm" });
        d.block("PANEL", (b) => {
          b.block("KNOB", (k) => k.circle(0, 0, 1));
          b.insert("KNOB", 2, 2).line(0, 0, 9, 0);
        });
        d.insert("PANEL", 10, 10).insert("PANEL", 40, 10);
        d.save("a.dxf");
        d.line(0, 0, 5, 5);
        d.save("b.dxf");
        return [kinds("a.dxf"), kinds("b.dxf")];"#,
    );
    assert_eq!(got, json!([{"INSERT": 2}, {"INSERT": 2, "LINE": 1}]));
    for file in ["a.dxf", "b.dxf"] {
        let sizes = block_sizes(&ws.path().join(file), &["PANEL", "KNOB"]);
        assert_eq!(sizes, [(1, 2), (1, 1)], "{file}");
    }
}

#[test]
fn a_rejected_nested_block_can_be_repaired_and_saved_again() {
    let ws = workspace();
    let got = run(
        ws.path(),
        r#"const d = new cad.Drawing({ units: "mm" });
        d.block("PANEL", (b) => {
          b.block("KNOB", (k) => k.line(0, 0, 4, 0, { linetype: "LONG" }));
          b.insert("KNOB", 1, 1).circle(0, 0, 5);
        });
        d.insert("PANEL", 10, 10);
        const failed = [err(() => d.save("a.dxf")), err(() => d.save("a.dxf"))];
        d.linetype("LONG", [10, -5]);
        d.save("a.dxf");
        d.save("b.dwg");
        return [failed[0], failed[0] === failed[1], kinds("a.dxf"), kinds("b.dwg")];"#,
    );
    assert_has(&got[0], "LONG");
    assert_eq!(got[1], json!(true), "a retry reports the same error");
    assert_eq!((&got[2], &got[3]), (&json!({"INSERT": 1}), &json!({"INSERT": 1})));
    let sizes = block_sizes(&ws.path().join("a.dxf"), &["PANEL", "KNOB"]);
    assert_eq!(sizes, [(1, 2), (1, 1)], "the failed child left nothing behind");
}

/// Control group: a name collision between two nested definitions is invalid content, which a
/// retry cannot repair, and nothing is written.
#[test]
fn nested_blocks_with_the_same_name_stay_rejected() {
    let ws = workspace();
    let got = run(
        ws.path(),
        r#"const d = new cad.Drawing({ units: "mm" });
        d.block("P1", (b) => { b.block("Q", (q) => q.circle(0, 0, 1)); b.insert("Q", 0, 0); });
        d.block("P2", (b) => { b.block("Q", (q) => q.circle(0, 0, 2)); b.insert("Q", 0, 0); });
        d.insert("P1", 0, 0);
        const failed = [err(() => d.save("dup.dxf")), err(() => d.save("dup.dxf"))];
        return [failed[0], failed[0] === failed[1], err(() => d.toSpec())];"#,
    );
    assert_has(&got[0], "duplicate block Q");
    assert_eq!(got[1], json!(true));
    assert_has(&got[2], "COACH_SPEC_STREAMED");
    assert!(!ws.path().join("dup.dxf").exists());
}

#[test]
fn a_closed_drawing_refuses_a_block_before_its_builder_runs() {
    let ws = workspace();
    let got = run(
        ws.path(),
        r#"const d = new cad.Drawing({ units: "mm" });
        d.close();
        let ran = false;
        const refused = err(() => d.block("B", (b) => { ran = true; b.line(0, 0, 1, 1); }));
        const open = new cad.Drawing({ units: "mm" });
        return [refused, ran, err(() => d.block("")), err(() => open.block("")), err(() => open.block("X", 42))];"#,
    );
    assert_has(&got[0], "COACH_DRAWING_CLOSED");
    assert_eq!(got[1], json!(false), "the builder must not run");
    assert_has(&got[2], "COACH_DRAWING_CLOSED");
    // An open drawing still checks the name and the builder.
    assert_has(&got[3], "COACH_INVALID_BLOCK");
    assert_has(&got[4], "COACH_INVALID_BLOCK");
}

#[test]
fn polyline_widths_are_kept_by_every_save() {
    let ws = workspace();
    run(
        ws.path(),
        r#"const d = new cad.Drawing({ units: "mm" });
        d.polyline([[0, 0], [40, 0], [40, 30]], { width: 2.5 });
        d.polyline([[0, 50], [40, 50], [60, 80]], { widths: [[0, 4], [4, 0], [0, 0]] });
        d.save("a.dxf");
        d.circle(5, 5, 2);
        d.save("b.dxf");"#,
    );
    for file in ["a.dxf", "b.dxf"] {
        let doc = DxfReader::from_file(ws.path().join(file)).expect("open").read().expect("read");
        let polys: Vec<_> = doc
            .entities()
            .filter_map(|e| match e {
                acadrust::EntityType::LwPolyline(lp) => Some(lp),
                _ => None,
            })
            .collect();
        assert_eq!(polys.len(), 2, "{file}");
        assert_eq!(polys[0].constant_width, 2.5, "{file}");
        let pairs: Vec<_> = polys[1].vertices.iter().map(|v| [v.start_width, v.end_width]).collect();
        assert_eq!(pairs, [[0.0, 4.0], [4.0, 0.0], [0.0, 0.0]], "{file}");
    }
}

#[test]
fn dimension_references_use_input_indices_even_after_an_immediate_line() {
    use acadrust::entities::{Dimension, EntityType};
    let ws = workspace();
    let receipt = run(ws.path(), r#"
        const d = new cad.Drawing();
        d.raw({type:"dimension", axis:"x", from:[0,0], to:[100,0], offset:20});
        d.raw({type:"dimension", axis:"x", from:[200,0], to:[300,0], offset:30});
        d.line(0,0,400,0);
        d.raw({type:"dimension", continue_from:1, to:[500,0]});
        d.raw({type:"dimension", baseline_from:0, to:[600,0], offset:60});
        d.save("chain.dxf", {include_entities:true}).entities.map(e => [e.index, e.type]);
    "#);
    assert_eq!(receipt, json!([[0,"dimension"],[1,"dimension"],[2,"line"],[3,"dimension"],[4,"dimension"]]));
    let path = ws.path().join("chain.dxf");
    let doc = DxfReader::from_file(path).unwrap().read().unwrap();
    let dims: Vec<_> = doc.entities().filter_map(|e| {
        let EntityType::Dimension(dim) = e else { return None };
        let Dimension::Linear(d) = dim.as_ref() else { return None };
        Some((d.first_point.x, d.second_point.x, d.definition_point.y))
    }).collect();
    assert!(dims.contains(&(300., 500., 30.)), "{dims:?}");
    assert!(dims.contains(&(0., 600., 60.)), "{dims:?}");
}

/// Across chunks, a deferred dimension still continues the dimension at its input index. A
/// reference to a non-dimension, to itself or to a later dimension is rejected with the input
/// index of the referencing entity, and no file is written.
#[test]
fn dimension_references_keep_input_indices_across_chunks_and_errors() {
    use acadrust::entities::{Dimension, EntityType};
    let ws = workspace();
    let got = run(ws.path(), r#"
        const first = {type: "dimension", axis: "x", from: [0, 0], to: [100, 0], offset: 20};
        const d = new cad.Drawing();
        d.raw(first);
        for (let i = 0; i < 2050; i++) d.line(0, i + 100, 1, i + 100);
        d.raw({type: "dimension", continue_from: 0, to: [250, 0]});
        const rows = d.save("chunks.dxf", {include_entities: true}).entities;
        const bad = (draw) => { const b = new cad.Drawing(); draw(b); return err(() => b.save("bad.dxf")); };
        return [
          [rows.length, rows.every((e, i) => e.index === i)],
          rows.filter((e) => e.type === "dimension").map((e) => e.index),
          bad((b) => b.raw(first).line(0, 0, 1, 1).raw({type: "dimension", continue_from: 1, to: [250, 0]})),
          bad((b) => b.raw(first).raw({type: "dimension", continue_from: 1, to: [250, 0]})),
          bad((b) => b.line(0, 0, 1, 1).raw({type: "dimension", axis: "x", continue_from: 2, to: [250, 0]}).raw(first)),
        ];"#);
    assert_eq!(got[0], json!([2052, true]));
    assert_eq!(got[1], json!([0, 2051]));
    assert_has(&got[2], "entities[2]: no preceding dimension to continue");
    assert_has(&got[3], "entities[1]: no preceding dimension to continue");
    assert_has(&got[4], "entities[1]: no preceding dimension to continue");
    assert!(!ws.path().join("bad.dxf").exists());
    let doc = DxfReader::from_file(ws.path().join("chunks.dxf")).unwrap().read().unwrap();
    let dims: Vec<_> = doc.entities().filter_map(|e| {
        let EntityType::Dimension(dim) = e else { return None };
        let Dimension::Linear(d) = dim.as_ref() else { return None };
        Some((d.first_point.x, d.second_point.x, d.definition_point.y))
    }).collect();
    assert_eq!(dims, [(0., 100., 20.), (100., 250., 20.)]);
}
