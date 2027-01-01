#![cfg(all(feature = "cli", feature = "agent-compiler"))]
//! End-to-end integration tests for the embedded pure-Rust CAD JS/TS compiler host
//! (`compiler_host`), `maiyulao-cad eval`, and `maiyulao-cad mcp --profile compiler`.

use _rust_core::compiler_host::{eval_cad_script, CompilerEvalOpts, COMPILER_DTS};
use acadrust::{
    entities::Text,
    tables::Layer,
    CadDocument, EntityType, Vector3,
};
use serde_json::Value;
use std::io::Write as _;
use std::path::Path;
use std::process::{Command, Stdio};

const BIN: &str = env!("CARGO_BIN_EXE_maiyulao-cad");

fn opts_in(dir: &Path) -> CompilerEvalOpts {
    CompilerEvalOpts {
        workspace: Some(dir.to_path_buf()),
        max_instructions: 5_000_000,
        filename: "test.js".to_owned(),
        ..Default::default()
    }
}

fn temp_ws() -> tempfile::TempDir {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    std::fs::create_dir(tmp.path().join(".git")).expect("create .git boundary");
    tmp
}

#[test]
fn drawing_validation_reports_the_hatch_call() {
    let ws = temp_ws();
    let code = "const d = new cad.Drawing();\nd.line(0,0,1,0);\nd.hatch([[0,0],[10,10],[0,10],[10,0]]);\nd.save('bad.dxf');";
    let err = eval_cad_script(code, &opts_in(ws.path())).unwrap_err();
    assert_eq!(err["location"]["line"], 3, "{err}");
    assert!(err["message"].as_str().unwrap().contains("invalid hatch polygon or hole:"), "{err}");
    assert!(!ws.path().join("bad.dxf").exists());
}

#[test]
fn drawing_validation_recovers_without_partial_hatches() {
    let ws = temp_ws();
    let code = r#"
        const d = new cad.Drawing({ units: "mm" });
        const box = [[0,0],[10,0],[10,10],[0,10]];
        const cross = [[0,0],[10,10],[0,10],[10,0]];
        let errors = 0;
        try { d.hatch({ polygons: [{ exterior: box }, { exterior: cross }] }); } catch (e) { errors++; }
        try { d.hatch(box, { holes: [[[20,20],[22,20],[20,22]]] }); } catch (e) { errors++; }
        try { d.hatch([[0,0],[1,0],[1,0]]); } catch (e) { errors++; }
        for (const gap of [1.99, 0.01, 0.000001]) {
            d.hatch([[0,0],[gap,0],[10,0],[10,10],[0,10]]);
        }
        return [errors, d.save("near.dxf").entities_created];
    "#;
    let out = eval_cad_script(code, &opts_in(ws.path())).unwrap();
    assert_eq!(out["result"], serde_json::json!([3, 3]), "{out}");
}

#[test]
fn drawing_validation_weights_use_writer_units() {
    let ws = temp_ws();
    let code = r#"
        const d = new cad.Drawing();
        const errors = [];
        for (const w of [0.5, 0.53, 54]) {
            try { d.line(0,0,1,0,{lineweight:w}); } catch (e) { errors.push(e.message); }
        }
        try { d.layer("BAD", {lineweight: "0.54mm"}); } catch (e) { errors.push(e.message); }
        d.layer("OK", {lineweight: "0.53mm"});
        d.line(0,0,1,0,{lineweight:53});
        d.line(0,1,1,1,{lineweight:"0.53mm"});
        d.line(0,2,1,2,{lineweight:"ByLayer"});
        return [errors, d.save("weights.dwg").entities_created];
    "#;
    let out = eval_cad_script(code, &opts_in(ws.path())).unwrap();
    let errors = out["result"][0].as_array().unwrap();
    for (i, hint) in ["pass 50", "pass 53", "0.53mm", "0.53mm"].iter().enumerate() {
        assert!(errors[i].as_str().unwrap().contains(hint), "{out}");
    }
    assert_eq!(out["result"][1], 3);
}

#[test]
fn drawing_validation_retains_source_for_late_failures() {
    let ws = temp_ws();
    for stmt in ["d.add({type:'circle',center:[0,0],radius:-1});", "d.hatch({refs:['missing']});"] {
        let code = format!("const d = new cad.Drawing();\n{stmt}\nd.save('late.dxf');");
        let err = eval_cad_script(&code, &opts_in(ws.path())).unwrap_err();
        assert!(err["message"].as_str().unwrap().contains("script line 2"), "{err}");
    }
}

/// Untraced runs record each draw's own line, so a first draw run from a promise job
/// (no script frame) neither borrows a line nor turns attribution off for later draws.
#[test]
fn drawing_validation_late_failure_lines_survive_a_frameless_first_draw() {
    let ws = temp_ws();
    let cases = [
        (
            "await Promise.resolve().then(d.line.bind(d, [0, 0], [10, 0]));\nd.add({type:'circle',center:[0,0],radius:-1});",
            Some("entities[1]: radius must be positive (script line 3)"),
        ),
        (
            "await Promise.resolve().then(d.add.bind(d, {type:'circle',center:[0,0],radius:-1}));\nd.line([0, 0], [0, 10]);",
            None,
        ),
    ];
    for (body, expected) in cases {
        let code = format!("const d = new cad.Drawing();\n{body}\nd.save('late.dxf');");
        let err = eval_cad_script(&code, &opts_in(ws.path())).unwrap_err();
        let message = err["message"].as_str().unwrap();
        match expected {
            Some(text) => assert!(message.contains(text), "{err}"),
            None => {
                assert!(message.contains("entities[0]: radius must be positive"), "{err}");
                assert!(!message.contains("script line"), "{err}");
            }
        }
        assert!(!ws.path().join("late.dxf").exists());
    }
}

/// Call-site hatch validation runs on `booleanPolygons` output, so a hole tangent to its
/// shell (OGC-valid, #1230) is accepted like the same explicit region, while a caller's
/// pinched ring that revisits a vertex is refused at its own script line with no file.
#[test]
fn drawing_validation_accepts_tangent_holes_and_refuses_pinched_rings_at_the_call() {
    let ws = temp_ws();
    let code = r#"const sq = [[0,0],[100,0],[100,100],[0,100]];
const diamond = [[50,0],[60,10],[50,20],[40,10]];
const d = new cad.Drawing({ units: "mm" });
d.hatch(cad.booleanPolygons("difference", [sq], [diamond]));
d.hatch({ points: sq, holes: [diamond] });
d.hatch({ points: [[0,100],[0,0],[50,0],[40,10],[50,20],[60,10],[50,0],[100,0],[100,100]] });
d.save("tangent.dxf");"#;
    let err = eval_cad_script(code, &opts_in(ws.path())).unwrap_err();
    assert_eq!(err["location"]["line"], 6, "{err}");
    assert!(err["message"].as_str().unwrap().contains("invalid hatch polygon or hole:"), "{err}");
    assert!(!ws.path().join("tangent.dxf").exists());

    let ok = code.replace(
        "d.hatch({ points: [[0,100],[0,0],[50,0],[40,10],[50,20],[60,10],[50,0],[100,0],[100,100]] });\n",
        "",
    );
    let out = eval_cad_script(&ok, &opts_in(ws.path())).unwrap();
    assert_eq!(out["result"]["entities_created"], 2, "{out}");
    assert!(ws.path().join("tangent.dxf").exists());
}

/// Entities read from a drawing can be added to another one without renaming their fields (#243).
#[test]
fn e2e_read_fields_can_be_drawn_again() {
    let ws = temp_ws();
    let script = r#"
        const read = (path) => {
            const doc = cad.open(path);
            const line = doc.entities({ type: "LINE" })[0];
            const text = doc.entities({ type: "TEXT" })[0];
            return { start: line.start, end: line.end, text: text.text };
        };
        const a = new cad.Drawing({ units: "mm" });
        a.line(10, 20, 120, 50);
        a.text(10, 60, "NOTE", { height: 5 });
        a.save("source.dxf");
        const source = read("source.dxf");

        const b = new cad.Drawing({ units: "mm" });
        b.add({ type: "line", start: source.start, end: source.end });
        b.add({ type: "text", at: [10, 60], text: source.text, height: 5 });
        b.save("redrawn.dxf");
        return { source: source, redrawn: read("redrawn.dxf") };
    "#;
    let out = eval_cad_script(script, &opts_in(ws.path())).expect("redraw script");
    assert_eq!(out["result"]["source"]["text"], "NOTE");
    assert_eq!(out["result"]["redrawn"], out["result"]["source"]);
}

#[test]
fn e2e_flange_polar_array_compile_and_verify() {
    let ws = temp_ws();
    let script = r#"
        const d = new cad.Drawing({ units: "mm" });
        d.circle(0, 0, 100, { layer: "OUTER" });
        d.circle(0, 0, 40, { layer: "BORE" });
        const pts = d.polarArray(8, 80, (i, x, y) => {
            d.circle(x, y, 9, { layer: "HOLES" });
        });
        d.save("flange.dxf");
        const doc = cad.open("flange.dxf");
        const circles = doc.entities({ type: "CIRCLE" });
        const holes = doc.entities({ type: "CIRCLE", layer: "HOLES" });
        cad.assert(circles.length === 10, "expected 10 circles total");
        cad.assert(holes.length === 8, "expected 8 bolt holes");
        for (const h of holes) {
            const r = Math.hypot(h.center[0], h.center[1]);
            cad.assert(Math.abs(r - 80) < 1e-4, "hole off PCD", { r });
            cad.assert(Math.abs(h.radius - 9) < 1e-4, "hole radius mismatch", { radius: h.radius });
        }
        return { total: circles.length, holes: holes.length, pts_len: pts.length };
    "#;
    let out = eval_cad_script(script, &opts_in(ws.path())).expect("flange script");
    assert_eq!(out["ok"], true);
    assert_eq!(out["result"]["total"], 10);
    assert_eq!(out["result"]["holes"], 8);
    assert_eq!(out["result"]["pts_len"], 8);
}

#[test]
fn e2e_centered_rect_axis_grid_linear_dim_and_offset_rect() {
    let ws = temp_ws();
    let script = r#"
        const d = new cad.Drawing({ units: "mm" });
        const grid = d.axisGrid({ xSpans: [3000, 4000], ySpans: [2500], overhang: 500 });
        grid.drawAxes(d, { layer: "AXIS" });
        grid.drawDimensions(d, { layer: "DIM", offset: 600 });
        for (const pt of grid.intersections) {
            d.centeredRect(pt[0], pt[1], 400, 400, { layer: "COL" });
        }
        d.offsetRect(0, 0, 3000, 2500, 200, { layer: "WALL_OUTER" });
        d.rect(0, 0, 3000, 2500, { layer: "WALL_INNER" });
        d.save("grid.dxf");

        const doc = cad.open("grid.dxf");
        const dims = doc.dimensions();
        const colLoops = doc.loops({ layer: "COL" });
        const innerLoops = doc.loops({ layer: "WALL_INNER" });
        return {
            dim_count: dims.length,
            dim_vals: dims.map(x => Math.round(x.actual_measurement)).sort((a, b) => a - b),
            col_loops: colLoops.length,
            inner_area: innerLoops[0] ? Math.round(innerLoops[0].area) : 0,
        };
    "#;
    let out = eval_cad_script(script, &opts_in(ws.path())).expect("grid script");
    assert_eq!(out["ok"], true);
    assert_eq!(out["result"]["dim_count"], 3);
    assert_eq!(out["result"]["dim_vals"], serde_json::json!([2500, 3000, 4000]));
    assert_eq!(out["result"]["col_loops"], 6);
    assert_eq!(out["result"]["inner_area"], 7_500_000);
}

#[test]
fn e2e_frozen_layer_summary_and_include_hidden_288() {
    let ws = temp_ws();
    let dxf_path = ws.path().join("frozen_text.dxf");
    let mut doc = CadDocument::new();
    let mut frozen = Layer::new("FROZEN_NOTES");
    frozen.flags.frozen = true;
    doc.layers.add(frozen).expect("add frozen layer");

    let mut t_vis = Text::new();
    t_vis.value = "VISIBLE_LABEL".to_owned();
    t_vis.height = 10.0;
    t_vis.insertion_point = Vector3::new(0.0, 0.0, 0.0);
    t_vis.common.layer = "0".to_owned();
    doc.add_entity(EntityType::Text(t_vis)).expect("add visible text");

    let mut t_hid = Text::new();
    t_hid.value = "HIDDEN_LABEL".to_owned();
    t_hid.height = 10.0;
    t_hid.insertion_point = Vector3::new(50.0, 0.0, 0.0);
    t_hid.common.layer = "FROZEN_NOTES".to_owned();
    doc.add_entity(EntityType::Text(t_hid)).expect("add frozen text");

    acadrust::DxfWriter::new(&doc)
        .write_to_file(&dxf_path)
        .expect("write fixture dxf");

    let script = r#"
        const doc = cad.open("frozen_text.dxf");
        const sum = doc.summary();
        const vis = doc.texts();
        const all = doc.texts({ include_hidden: true });
        return {
            hidden_count: sum.hidden_layer_entity_count,
            hidden_by_layer: sum.hidden_by_layer,
            vis_len: vis.length,
            all_len: all.length,
            hidden_row: all.find(t => t.text === "HIDDEN_LABEL"),
        };
    "#;
    let out = eval_cad_script(script, &opts_in(ws.path())).expect("frozen script");
    assert_eq!(out["result"]["hidden_count"], 1);
    assert_eq!(out["result"]["hidden_by_layer"]["FROZEN_NOTES"], 1);
    assert_eq!(out["result"]["vis_len"], 1);
    assert_eq!(out["result"]["all_len"], 2);
    assert_eq!(out["result"]["hidden_row"]["layer_hidden"], true);
    assert_eq!(out["result"]["hidden_row"]["layer_frozen"], true);
}

#[test]
fn e2e_summary_bbox_is_null_with_reason_when_nothing_is_visible_373() {
    let ws = temp_ws();
    let mut doc = CadDocument::new();
    let mut frozen = Layer::new("FROZEN_NOTES");
    frozen.flags.frozen = true;
    doc.layers.add(frozen).expect("add frozen layer");
    let mut hidden = Text::new();
    hidden.value = "HIDDEN_LABEL".to_owned();
    hidden.height = 10.0;
    hidden.common.layer = "FROZEN_NOTES".to_owned();
    doc.add_entity(EntityType::Text(hidden)).expect("add frozen text");
    acadrust::DxfWriter::new(&doc)
        .write_to_file(ws.path().join("all_hidden.dxf"))
        .expect("write fixture dxf");

    let script = r#"
        const d = new cad.Drawing({ units: "mm" });
        d.line(0, 0, 100, 50);
        d.save("visible.dxf");
        const pick = s => ({ bbox: s.bbox, reason: s.bbox_unavailable_reason });
        return {
            hidden: pick(cad.open("all_hidden.dxf").summary()),
            visible: pick(cad.open("visible.dxf").summary()),
        };
    "#;
    let out = eval_cad_script(script, &opts_in(ws.path())).expect("summary bbox script");
    assert_eq!(
        out["result"],
        serde_json::json!({
            "hidden": { "bbox": null, "reason": "missing visible layout extents" },
            "visible": { "bbox": [0, 0, 100, 50], "reason": null },
        })
    );
}

/// Three inserts of a block with one line on layer "0" and a shorter one on the visible layer
/// ON: on a layer that is off, nested on that layer, and on a frozen layer. `with_visible`
/// puts one more in front, on ON.
fn write_blocks_on_hidden_layers(path: &Path, with_visible: bool) {
    use acadrust::{
        entities::{Insert, Line},
        tables::BlockRecord,
        Handle,
    };
    fn add_block(doc: &mut CadDocument, name: &str) -> Handle {
        let mut block = BlockRecord::new(name);
        block.handle = doc.allocate_handle();
        block.block_entity_handle = doc.allocate_handle();
        block.block_end_handle = doc.allocate_handle();
        let handle = block.handle;
        doc.block_records.add(block).expect("add block");
        handle
    }
    fn insert(name: &str, layer: &str, x: f64, y: f64) -> Insert {
        let mut insert = Insert::new(name, Vector3::new(x, y, 0.0));
        insert.common.layer = layer.to_owned();
        insert
    }

    let mut doc = CadDocument::new();
    for name in ["ON", "OFF", "FROZEN"] {
        let mut layer = Layer::new(name);
        layer.flags.off = name == "OFF";
        layer.flags.frozen = name == "FROZEN";
        doc.layers.add(layer).expect("add layer");
    }
    let mark = add_block(&mut doc, "MARK");
    for (layer, x, y) in [("0", 1000.0, 0.0), ("ON", 10.0, 5.0)] {
        let mut line = Line::from_points(Vector3::new(0.0, 0.0, 0.0), Vector3::new(x, y, 0.0));
        line.common.layer = layer.to_owned();
        line.common.owner_handle = mark;
        doc.add_entity(EntityType::Line(line)).expect("add block line");
    }
    let nest = add_block(&mut doc, "NEST");
    let mut nested = insert("MARK", "0", 0.0, 0.0);
    nested.common.owner_handle = nest;
    doc.add_entity(EntityType::Insert(nested)).expect("add nested insert");

    let visible = with_visible.then(|| insert("MARK", "ON", 2000.0, 0.0));
    let hidden = [
        insert("MARK", "OFF", 0.0, 0.0),
        insert("NEST", "OFF", 0.0, 100.0),
        insert("MARK", "FROZEN", 5000.0, 5000.0),
    ];
    for insert in visible.into_iter().chain(hidden) {
        doc.add_entity(EntityType::Insert(insert)).expect("add insert");
    }
    acadrust::DxfWriter::new(&doc).write_to_file(path).expect("write fixture dxf");
}

/// Framing a top-level OFF reference must agree with the visible layout walk (#1441). The
/// references on OFF frame by the members they still draw but, like the frozen one, are not
/// visible entities themselves (`OffInsertFrame`): only the ON reference counts.
#[test]
fn inspect_and_render_blocks_on_off_and_frozen_layers() {
    let ws = temp_ws();
    for (mixed, expected, count) in [(false, 10., 0), (true, 3000., 1)] {
        write_blocks_on_hidden_layers(&ws.path().join("mark.dxf"), mixed);
        let run = |args: &[&str]| -> Value {
            let out = Command::new(BIN)
                .current_dir(ws.path())
                .args(args)
                .args(["--json", "--no-rotate", "--layout", "Model"])
                .output()
                .expect("run CLI");
            assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
            serde_json::from_slice(&out.stdout).expect("CLI JSON")
        };
        let info = run(&["inspect", "mark.dxf"]);
        let inspect = &info["inspect"];
        assert_eq!(inspect["visible_entities"], count);
        // The distant ON insert expands the raw extents but is an outlier for smart framing.
        assert_eq!(inspect["extents_bbox"]["xmax"].as_f64(), Some(expected));
        assert_eq!(inspect["bbox"]["xmax"].as_f64(), Some(10.));
        assert_eq!(inspect["bbox"]["ymax"].as_f64(), Some(105.));
        let render = run(&["render", "mark.dxf", "-o", "mark.svg"]);
        assert_eq!(render["bbox"], serde_json::json!([0., 0., 10., 105.]));
    }
}

/// Run `args` with framing pinned to Model space and return the CLI JSON.
fn run_framed(dir: &Path, args: &[&str]) -> Value {
    let out = Command::new(BIN)
        .current_dir(dir)
        .args(args)
        .args(["--json", "--no-rotate", "--layout", "Model"])
        .output()
        .expect("run CLI");
    assert!(out.status.success(), "{:?}: {}", args, String::from_utf8_lossy(&out.stderr));
    serde_json::from_slice(&out.stdout).expect("CLI JSON")
}

/// A block that references itself, with one line on the visible layer ON, inserted on `layer`
/// next to a short visible line.
fn write_self_referencing_block(path: &Path, layer: &str) {
    use acadrust::{
        entities::{Insert, Line},
        tables::BlockRecord,
    };
    let mut doc = CadDocument::new();
    for name in ["ON", "OFF"] {
        let mut l = Layer::new(name);
        l.flags.off = name == "OFF";
        doc.layers.add(l).expect("add layer");
    }
    let mut block = BlockRecord::new("LOOP");
    block.handle = doc.allocate_handle();
    block.block_entity_handle = doc.allocate_handle();
    block.block_end_handle = doc.allocate_handle();
    let owner = block.handle;
    doc.block_records.add(block).expect("add block");
    let mut line = Line::from_points(Vector3::new(0., 0., 0.), Vector3::new(50., 20., 0.));
    line.common.layer = "ON".to_owned();
    line.common.owner_handle = owner;
    doc.add_entity(EntityType::Line(line)).expect("add block line");
    let mut again = Insert::new("LOOP", Vector3::new(1., 1., 0.));
    again.common.layer = "ON".to_owned();
    again.common.owner_handle = owner;
    doc.add_entity(EntityType::Insert(again)).expect("add nested self insert");

    let mut short = Line::from_points(Vector3::new(0., 0., 0.), Vector3::new(10., 10., 0.));
    short.common.layer = "ON".to_owned();
    doc.add_entity(EntityType::Line(short)).expect("add line");
    let mut top = Insert::new("LOOP", Vector3::new(0., 0., 0.));
    top.common.layer = layer.to_owned();
    doc.add_entity(EntityType::Insert(top)).expect("add insert");
    acadrust::DxfWriter::new(&doc).write_to_file(path).expect("write fixture dxf");
}

/// A self-referencing block on an OFF layer frames like the same reference on a visible layer:
/// the cycle is cut and its visible line still frames the drawing (#1444). Only the reference on
/// ON counts as a visible entity.
#[test]
fn inspect_and_render_self_referencing_block_on_off_layer() {
    let ws = temp_ws();
    for (name, layer, count) in [("loop_off.dxf", "OFF", 1), ("loop_on.dxf", "ON", 2)] {
        write_self_referencing_block(&ws.path().join(name), layer);
        let inspect = run_framed(ws.path(), &["inspect", name])["inspect"].clone();
        assert_eq!(inspect["visible_entities"], count, "{name}");
        assert_eq!(inspect["bbox"]["xmax"].as_f64(), Some(50.), "{name}");
        assert_eq!(inspect["bbox"]["ymax"].as_f64(), Some(20.), "{name}");
        let render = run_framed(ws.path(), &["render", name, "-o", "loop.svg"]);
        assert_eq!(render["bbox"], serde_json::json!([0., 0., 50., 20.]), "{name}");
    }
}

/// A block CLUSTER of fourteen short lines and one far line, all on the visible layer ON. It is
/// referenced from Model on the layer `top`, or with `nested` from a block OUTER, in which it
/// sits on the layer `nested` and OUTER on `top`. With `with_line`, a short visible line joins it
/// in Model. Layers OFF and FROZEN are off and frozen.
fn write_sparse_cluster(path: &Path, top: &str, nested: Option<&str>, with_line: bool) {
    use acadrust::{
        entities::{Insert, Line},
        tables::BlockRecord,
        Handle,
    };
    fn add_block(doc: &mut CadDocument, name: &str) -> Handle {
        let mut block = BlockRecord::new(name);
        block.handle = doc.allocate_handle();
        block.block_entity_handle = doc.allocate_handle();
        block.block_end_handle = doc.allocate_handle();
        let handle = block.handle;
        doc.block_records.add(block).expect("add block");
        handle
    }
    let mut doc = CadDocument::new();
    for name in ["ON", "OFF", "FROZEN"] {
        let mut layer = Layer::new(name);
        layer.flags.off = name == "OFF";
        layer.flags.frozen = name == "FROZEN";
        doc.layers.add(layer).expect("add layer");
    }
    let cluster = add_block(&mut doc, "CLUSTER");
    let near = (0..14).map(|i| (2. * f64::from(i), 0.));
    for (x, y) in near.chain([(10_000., 10_000.)]) {
        let mut line = Line::from_points(Vector3::new(x, y, 0.), Vector3::new(x + 1., y + 1., 0.));
        line.common.layer = "ON".to_owned();
        line.common.owner_handle = cluster;
        doc.add_entity(EntityType::Line(line)).expect("add cluster line");
    }
    let mut top_insert = Insert::new("CLUSTER", Vector3::new(0., 0., 0.));
    if let Some(layer) = nested {
        let outer = add_block(&mut doc, "OUTER");
        let mut inner = Insert::new("CLUSTER", Vector3::new(0., 0., 0.));
        inner.common.layer = layer.to_owned();
        inner.common.owner_handle = outer;
        doc.add_entity(EntityType::Insert(inner)).expect("add nested insert");
        top_insert = Insert::new("OUTER", Vector3::new(0., 0., 0.));
    }
    top_insert.common.layer = top.to_owned();
    doc.add_entity(EntityType::Insert(top_insert)).expect("add insert");
    if with_line {
        doc.add_entity(origin_line((10., 10.), "ON")).expect("add line");
    }
    acadrust::DxfWriter::new(&doc).write_to_file(path).expect("write fixture dxf");
}

/// A drawing of one block reference is framed by the leaves of the block, so the far line is an
/// outlier. That holds the same when the reference, or a reference nested in it, is on a layer
/// that is off but still draws the lines on ON: its `OffInsertFrame` is replaced by the leaves,
/// the frame never stretches to the far line, and inspect and render agree. A top-level
/// reference on OFF is not a visible entity. Only a frozen nested reference draws nothing.
#[test]
fn sparse_reference_frames_by_its_leaves_on_off_layers() {
    let ws = temp_ws();
    let cases = [
        ("on", "ON", None, 1),
        ("off", "OFF", None, 0),
        ("nest_on", "ON", Some("ON"), 1),
        ("nest_off", "ON", Some("OFF"), 1),
        ("off_nest_off", "OFF", Some("OFF"), 0),
    ];
    for (name, top, nested, visible) in cases {
        let file = format!("{name}.dxf");
        write_sparse_cluster(&ws.path().join(&file), top, nested, false);
        let (count, frame, _) = framed_strokes(ws.path(), &file);
        assert_eq!(count, visible, "{name}");
        assert_eq!(frame, [0., 0., 27., 1.], "{name}");
        let extents = &run_framed(ws.path(), &["inspect", &file])["inspect"]["extents_bbox"];
        assert_eq!(extents["xmax"].as_f64(), Some(10_001.), "{name}: the far line is still drawn");
    }
    write_sparse_cluster(&ws.path().join("nest_frozen.dxf"), "ON", Some("FROZEN"), true);
    let (_, frame, strokes) = framed_strokes(ws.path(), "nest_frozen.dxf");
    assert_eq!(frame, [0., 0., 10., 10.]);
    assert_eq!(strokes.len(), 1, "{strokes:?}");
}

/// A reference on ON to a block OUTER that holds a short line on ON and, on the layer `nested`,
/// a reference to INNER, which holds a line on ON and a long layer-0 line that inherits `nested`.
/// With `flat`, OUTER holds INNER's ON line itself instead. `extra` short lines on ON join it in
/// Model.
fn write_nested_reference(path: &Path, nested: &str, extra: usize, flat: bool) {
    use acadrust::{entities::Insert, tables::BlockRecord, Handle};
    fn add_block(doc: &mut CadDocument, name: &str) -> Handle {
        let mut block = BlockRecord::new(name);
        block.handle = doc.allocate_handle();
        block.block_entity_handle = doc.allocate_handle();
        block.block_end_handle = doc.allocate_handle();
        let handle = block.handle;
        doc.block_records.add(block).expect("add block");
        handle
    }
    fn add_owned(doc: &mut CadDocument, mut e: EntityType, owner: Handle) {
        e.common_mut().owner_handle = owner;
        doc.add_entity(e).expect("add block entity");
    }
    let mut doc = CadDocument::new();
    for name in ["ON", "OFF"] {
        let mut layer = Layer::new(name);
        layer.flags.off = name == "OFF";
        doc.layers.add(layer).expect("add layer");
    }
    let outer = add_block(&mut doc, "OUTER");
    add_owned(&mut doc, origin_line((20., 30.), "ON"), outer);
    if flat {
        add_owned(&mut doc, origin_line((300., 50.), "ON"), outer);
    } else {
        let inner = add_block(&mut doc, "INNER");
        add_owned(&mut doc, origin_line((300., 50.), "ON"), inner);
        add_owned(&mut doc, origin_line((5000., 0.), "0"), inner);
        let mut ins = Insert::new("INNER", Vector3::new(0., 0., 0.));
        ins.common.layer = nested.to_owned();
        add_owned(&mut doc, EntityType::Insert(ins), outer);
    }
    let mut top = Insert::new("OUTER", Vector3::new(0., 0., 0.));
    top.common.layer = "ON".to_owned();
    doc.add_entity(EntityType::Insert(top)).expect("add insert");
    for i in 1..=extra {
        doc.add_entity(origin_line((5. * i as f64, 10.), "ON")).expect("add line");
    }
    acadrust::DxfWriter::new(&doc).write_to_file(path).expect("write fixture dxf");
}

/// Inside a visible reference, a nested reference on an OFF layer still draws its line on ON while
/// its layer-0 line inherits OFF. inspect counts and frames it as render draws it, the same as the
/// drawing with that line placed in the outer block, both with at most four entities (framed by
/// the sparse split) and with more (framed by the box of each block).
#[test]
fn nested_off_reference_frames_by_its_visible_leaves_at_any_entity_count() {
    let ws = temp_ws();
    for extra in [0usize, 5] {
        let flat = format!("flat_{extra}.dxf");
        let nested = format!("nested_off_{extra}.dxf");
        write_nested_reference(&ws.path().join(&flat), "OFF", extra, true);
        write_nested_reference(&ws.path().join(&nested), "OFF", extra, false);
        let (flat_count, flat_frame, flat_strokes) = framed_strokes(ws.path(), &flat);
        assert_eq!(flat_count, 1 + extra as u64, "{flat}");
        assert_eq!(flat_frame, [0., 0., 300., 50.], "{flat}");
        assert_eq!(flat_strokes.len(), 2 + extra, "{flat}: {flat_strokes:?}");
        let (count, frame, strokes) = framed_strokes(ws.path(), &nested);
        assert_eq!(count, flat_count, "{nested}");
        assert_eq!(frame, flat_frame, "{nested}");
        assert_eq!(strokes, flat_strokes, "{nested}");
    }
}

/// A line from the origin to `to` on `layer`.
fn origin_line(to: (f64, f64), layer: &str) -> EntityType {
    let mut l = acadrust::entities::Line::from_points(Vector3::new(0., 0., 0.), Vector3::new(to.0, to.1, 0.));
    l.common.layer = layer.to_owned();
    EntityType::Line(l)
}

/// An external drawing `child` with a short line on its own layer WALLS and, with `zero_line`, a
/// long line on layer "0". With `shadow_off`, it also has a layer of its own named OFF that is
/// off, which its layer-0 content inherits under a host layer of that name.
fn write_xref_child(dir: &Path, child: &str, zero_line: bool, shadow_off: bool) {
    let mut doc = CadDocument::new();
    doc.layers.add(Layer::new("WALLS")).expect("add child layer");
    if shadow_off {
        let mut l = Layer::new("OFF");
        l.flags.off = true;
        doc.layers.add(l).expect("add child OFF layer");
    }
    if zero_line {
        doc.add_entity(origin_line((5000., 0.), "0")).expect("add child layer-0 line");
    }
    doc.add_entity(origin_line((20., 30.), "WALLS")).expect("add child own-layer line");
    acadrust::DxfWriter::new(&doc).write_to_file(dir.join(format!("{child}.dxf"))).expect("write child dxf");
}

/// An external reference to `child` on the host layer `layer` at x=100, next to two short
/// visible host lines.
fn write_xref_host(dir: &Path, name: &str, layer: &str, child: &str) {
    use acadrust::{entities::Insert, tables::BlockRecord};
    let mut host = CadDocument::new();
    for n in ["ON", "OFF"] {
        let mut l = Layer::new(n);
        l.flags.off = n == "OFF";
        host.layers.add(l).expect("add layer");
    }
    let block_name = child.to_ascii_uppercase();
    let mut block = BlockRecord::new(&block_name);
    block.flags.is_xref = true;
    block.xref_path = format!("{child}.dxf").into();
    host.block_records.add(block).expect("add xref block");
    host.add_entity(origin_line((10., 10.), "ON")).expect("add host line");
    host.add_entity(origin_line((4., 8.), "ON")).expect("add host line");
    let mut ins = Insert::new(&block_name, Vector3::new(100., 0., 0.));
    ins.common.layer = layer.to_owned();
    host.add_entity(EntityType::Insert(ins)).expect("add xref insert");
    acadrust::DxfWriter::new(&host).write_to_file(dir.join(name)).expect("write host dxf");
}

/// Inspect and render `name`, returning the count and frame inspect reports and the strokes of
/// the SVG render, after checking that render frames as inspect does.
fn framed_strokes(dir: &Path, name: &str) -> (Value, [f64; 4], Vec<String>) {
    let inspect = run_framed(dir, &["inspect", name])["inspect"].clone();
    let bbox = &inspect["bbox"];
    let inspected = ["xmin", "ymin", "xmax", "ymax"].map(|k| bbox[k].as_f64().expect("bbox field"));
    let svg_name = name.replace(".dxf", ".svg");
    let render = run_framed(dir, &["render", name, "-o", &svg_name]);
    assert_eq!(render["bbox"], serde_json::json!(inspected), "{name}: render frames as inspect does");
    let svg = std::fs::read_to_string(dir.join(&svg_name)).expect("read svg");
    (inspect["visible_entities"].clone(), inspected, svg_strokes(&svg))
}

/// The strokes an SVG draws, one per subpath, sorted: two renders compare by what they draw
/// and where, not by how the renderer groups strokes into elements.
fn svg_strokes(svg: &str) -> Vec<String> {
    let mut strokes: Vec<String> = svg
        .split(" d=\"")
        .skip(1)
        .filter_map(|rest| rest.split('"').next())
        .flat_map(|d| d.split('M').map(str::trim).filter(|p| !p.is_empty()).map(|p| format!("M{p}")))
        .collect();
    strokes.sort();
    strokes
}

/// An XREF on an OFF layer is entered by the scene walker like one on a visible layer: the
/// content on its own layers is drawn, and so is its layer-0 content, which takes the host layer
/// OFF as looked up in the external drawing's own layer table, where it does not exist (#1444).
/// inspect and render frame exactly what the SVG draws: the same strokes and frame as the
/// reference on a visible layer, while the reference on OFF is not itself a visible entity. When
/// the external drawing has its own OFF layer that is off, the layer-0 line is hidden, and the
/// frame and strokes equal those of a drawing without it.
#[test]
fn inspect_and_render_agree_on_xref_on_off_layer() {
    let ws = temp_ws();
    let dir = ws.path();
    let case = |name: &str, layer: &str, child: &str| {
        write_xref_host(dir, name, layer, child);
        framed_strokes(dir, name)
    };

    // Two host lines, the WALLS line and the long layer-0 line.
    write_xref_child(dir, "child", true, false);
    let (on_count, on_frame, on_strokes) = case("xref_on.dxf", "ON", "child");
    assert_eq!(on_count, 3);
    assert_eq!(on_frame, [0., 0., 5100., 30.]);
    assert_eq!(on_strokes.len(), 4, "{on_strokes:?}");
    let (off_count, off_frame, off_strokes) = case("xref_off.dxf", "OFF", "child");
    assert_eq!(off_count, 2, "only the two host lines count");
    assert_eq!(off_frame, on_frame);
    assert_eq!(off_strokes, on_strokes);

    // The external drawing hides its layer-0 line on its own OFF layer: only the WALLS line
    // stays, so neither the frame nor the strokes reach x=5100.
    write_xref_child(dir, "bare", false, false);
    let (bare_count, bare_frame, bare_strokes) = case("xref_bare.dxf", "ON", "bare");
    assert_eq!(bare_count, 3);
    assert_eq!(bare_frame, [0., 0., 120., 30.]);
    assert_eq!(bare_strokes.len(), 3, "{bare_strokes:?}");
    write_xref_child(dir, "shadow", true, true);
    let (shadow_count, shadow_frame, shadow_strokes) = case("xref_shadow.dxf", "OFF", "shadow");
    assert_eq!(shadow_count, 2, "only the two host lines count");
    assert_eq!(shadow_frame, bare_frame);
    assert_eq!(shadow_strokes, bare_strokes);
}

/// Inside an external drawing, a block reference on an OFF layer of that drawing still draws
/// its contents on their own visible layers, while its layer-0 content inherits OFF. Framing
/// counts exactly those: the same frame and strokes as the visible line placed directly.
#[test]
fn xref_frames_visible_children_of_its_own_off_layer_inserts() {
    use acadrust::{entities::Insert, tables::BlockRecord};
    let ws = temp_ws();
    let dir = ws.path();

    let mut nested = CadDocument::new();
    nested.layers.add(Layer::new("WALLS")).expect("add layer");
    let mut hid = Layer::new("HID");
    hid.flags.off = true;
    nested.layers.add(hid).expect("add OFF layer");
    let mut block = BlockRecord::new("B");
    block.handle = nested.allocate_handle();
    block.block_entity_handle = nested.allocate_handle();
    block.block_end_handle = nested.allocate_handle();
    let owner = block.handle;
    nested.block_records.add(block).expect("add block");
    for (to, layer) in [((300., 50.), "WALLS"), ((5000., 0.), "0")] {
        let mut line = origin_line(to, layer);
        line.common_mut().owner_handle = owner;
        nested.add_entity(line).expect("add block line");
    }
    nested.add_entity(origin_line((20., 30.), "WALLS")).expect("add line");
    let mut ins = Insert::new("B", Vector3::new(0., 0., 0.));
    ins.common.layer = "HID".to_owned();
    nested.add_entity(EntityType::Insert(ins)).expect("add OFF insert");
    acadrust::DxfWriter::new(&nested).write_to_file(dir.join("nested.dxf")).expect("write nested dxf");
    write_xref_host(dir, "xref_nested.dxf", "ON", "nested");

    let mut flat = CadDocument::new();
    flat.layers.add(Layer::new("WALLS")).expect("add layer");
    flat.add_entity(origin_line((300., 50.), "WALLS")).expect("add line");
    flat.add_entity(origin_line((20., 30.), "WALLS")).expect("add line");
    acadrust::DxfWriter::new(&flat).write_to_file(dir.join("flat.dxf")).expect("write flat dxf");
    write_xref_host(dir, "xref_flat.dxf", "ON", "flat");

    let (flat_count, flat_frame, flat_strokes) = framed_strokes(dir, "xref_flat.dxf");
    assert_eq!(flat_count, 3);
    assert_eq!(flat_frame, [0., 0., 400., 50.]);
    assert_eq!(flat_strokes.len(), 4, "{flat_strokes:?}");
    let (nested_count, nested_frame, nested_strokes) = framed_strokes(dir, "xref_nested.dxf");
    assert_eq!(nested_count, flat_count);
    assert_eq!(nested_frame, flat_frame);
    assert_eq!(nested_strokes, flat_strokes);
}

/// `summary()` follows the same layer rules for blocks as `entities()`: a layer that is off
/// hides what is drawn on it and the layer "0" content that inherits it, not the whole block.
#[test]
fn e2e_summary_of_blocks_on_off_and_frozen_layers_373() {
    let ws = temp_ws();
    write_blocks_on_hidden_layers(&ws.path().join("hidden.dxf"), false);
    write_blocks_on_hidden_layers(&ws.path().join("mixed.dxf"), true);
    let script = r#"
        const check = path => {
            const doc = cad.open(path);
            const s = doc.summary();
            return {
                bbox: s.bbox,
                visible: s.visible_entity_count,
                listed: doc.entities({ type: "LINE" }).length,
                hidden: s.hidden_by_layer,
            };
        };
        return { hidden: check("hidden.dxf"), mixed: check("mixed.dxf") };
    "#;
    let out = eval_cad_script(script, &opts_in(ws.path())).expect("summary script");
    let hidden_by_layer = serde_json::json!({ "FROZEN": 1, "OFF": 2, "ON": 1 });
    assert_eq!(
        out["result"],
        serde_json::json!({
            "hidden": {
                "bbox": [0, 0, 10, 105], "visible": 2, "listed": 2, "hidden": hidden_by_layer,
            },
            "mixed": {
                "bbox": [0, 0, 3000, 105], "visible": 4, "listed": 4, "hidden": hidden_by_layer,
            },
        })
    );
}

#[test]
fn e2e_audit_fake_dim_duplicate_segments_and_open_room_point_in_loop() {
    let ws = temp_ws();
    let script = r#"
        const d = new cad.Drawing({ units: "mm" });
        // Closed room A centered around (1500, 1500)
        d.rect(0, 0, 3000, 3000, { layer: "WALL" });
        // Double wall parallel 200mm away (must NOT trigger duplicateSegments)
        d.line(0, -200, 3000, -200, { layer: "WALL" });
        // Exact reversed duplicate segment on DUP layer
        d.line(0, 4000, 2000, 4000, { layer: "DUP" });
        d.line(2000, 4000, 0, 4000, { layer: "DUP" });
        // Open room B (3 walls only, gap on right side) centered around (6500, 1500)
        d.line(5000, 0, 8000, 0, { layer: "WALL" });
        d.line(5000, 0, 5000, 3000, { layer: "WALL" });
        d.line(5000, 3000, 8000, 3000, { layer: "WALL" });
        // Fake dimension override (actual 3000, text says 3500)
        d.linearDim([0, 0], [3000, 0], { layer: "DIM", axis: "x", offset: -500, text: "3500" });
        d.save("audit_case.dxf");

        const doc = cad.open("audit_case.dxf");
        const dims = doc.dimensions();
        const dups = doc.duplicateSegments();
        const inClosed = doc.pointInLoop(1500, 1500, { layer: "WALL" });
        const inOpen = doc.pointInLoop(6500, 1500, { layer: "WALL" });
        return {
            fake_delta: dims[0].mismatch_delta,
            is_overridden: dims[0].is_overridden,
            dup_count: dups.length,
            dup_layer: dups[0] ? dups[0].layer : null,
            in_closed: inClosed.inside,
            in_open: inOpen.inside,
        };
    "#;
    let out = eval_cad_script(script, &opts_in(ws.path())).expect("audit script");
    assert_eq!(out["result"]["is_overridden"], true);
    assert!((out["result"]["fake_delta"].as_f64().unwrap_or(0.0) - 500.0).abs() < 1e-3);
    assert_eq!(out["result"]["dup_count"], 1);
    assert_eq!(out["result"]["dup_layer"], "DUP");
    assert_eq!(out["result"]["in_closed"], true);
    assert_eq!(out["result"]["in_open"], false);
}

#[test]
fn e2e_inserts_attrs_protected_edit_and_decompile_roundtrip() {
    let ws = temp_ws();
    let script = r#"
        const d = new cad.Drawing({ units: "mm" });
        d.block("DOOR", (b) => {
            b.line(0, 0, 900, 0, { layer: "0" });
            b.raw({ type: "attdef", tag: "NUMBER", at: [450, 100], height: 120, default: "D-00" });
        });
        d.block("DESK", (b) => {
            b.rect(0, 0, 1200, 600, { layer: "0" });
        });
        d.insert("DOOR", 1000, 0, { layer: "DOORS", attrs: { NUMBER: "D-04" } });
        d.insert("DESK", 2000, 500, { layer: "FURNITURE" });
        d.rect(0, 0, 5000, 4000, { layer: "PROTECTED" });
        d.save("base.dxf");

        const doc = cad.open("base.dxf");
        const doors = doc.inserts({ block: "DOOR" });
        const desks = doc.inserts({ block: "DESK" });
        cad.assert(doors.length === 1 && doors[0].attrs.NUMBER === "D-04", "missing DOOR attr D-04");
        cad.assert(desks.length === 1, "missing static DESK insert");

        // Legal edit: move static DESK insert by (+500, 0) while protecting PROTECTED and DOORS layers
        doc.beginEdit()
            .move(desks[0], 500, 0)
            .protect({ layers: ["PROTECTED", "DOORS"] })
            .commit("moved.dxf");

        const movedDoc = cad.open("moved.dxf");
        const movedDesks = movedDoc.inserts({ block: "DESK" });
        const movedDoors = movedDoc.inserts({ block: "DOOR" });
        const decomp = movedDoc.decompile();

        // Illegal edit: moving entity on PROTECTED layer must fail with COACH_PROTECTED_GEOMETRY_MODIFIED
        let protectedErr = null;
        try {
            const protEnts = doc.entities({ layer: "PROTECTED" });
            doc.beginEdit()
                .move(protEnts[0], 100, 0)
                .protect({ layers: ["PROTECTED"] })
                .commit("should_fail.dxf");
        } catch (e) {
            protectedErr = e.code || e.message;
        }
        return {
            moved_x: movedDesks[0].x,
            attr_after: movedDoors[0].attrs.NUMBER,
            has_decompile_code: typeof decomp.code === "string" && decomp.code.includes("new cad.Drawing"),
            protected_err: protectedErr,
        };
    "#;
    let out = eval_cad_script(script, &opts_in(ws.path())).expect("edit+decompile script");
    assert!((out["result"]["moved_x"].as_f64().unwrap_or(0.0) - 2500.0).abs() < 1e-4);
    assert_eq!(out["result"]["attr_after"], "D-04");
    assert_eq!(out["result"]["has_decompile_code"], true);
    let err_str = out["result"]["protected_err"].as_str().unwrap_or("");
    assert!(
        err_str.contains("COACH_PROTECTED_GEOMETRY_MODIFIED"),
        "expected protected geometry error, got {err_str:?}"
    );
}

#[test]
fn e2e_cli_eval_and_mcp_compiler_profile() {
    let ws = temp_ws();
    // 1. CLI `eval --dts`
    let dts_out = Command::new(BIN)
        .args(["eval", "--dts"])
        .output()
        .expect("run eval --dts");
    assert!(dts_out.status.success());
    let dts_str = String::from_utf8(dts_out.stdout).expect("utf8 dts");
    assert_eq!(dts_str, COMPILER_DTS);
    assert!(dts_str.contains("class Drawing"));

    // 2. CLI `eval --code ... --json` and stdin `-`
    let code_out = Command::new(BIN)
        .args(["eval", "--code", "return cad.polarPoints(4, 10).length;", "--json"])
        .output()
        .expect("run eval --code");
    assert!(code_out.status.success());
    let code_json: Value = serde_json::from_slice(&code_out.stdout).expect("json");
    assert_eq!(code_json["ok"], true);
    assert_eq!(code_json["result"], 4);

    let mut child = Command::new(BIN)
        .args(["eval", "-", "--workspace", ws.path().to_str().expect("utf8"), "--json"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("spawn eval -");
    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(b"const d = new cad.Drawing(); d.line(0,0,10,0); return d.save('stdin.dxf').entities_created;")
            .expect("write stdin");
    }
    let stdin_res = child.wait_with_output().expect("wait eval -");
    assert!(stdin_res.status.success());
    let stdin_json: Value = serde_json::from_slice(&stdin_res.stdout).expect("stdin json");
    assert_eq!(stdin_json["ok"], true);
    assert_eq!(stdin_json["result"], 1);

    // 3. Default `mcp` exposes strictly 1 tool (`cad_eval`),
    //    includes self-contained instructions & API description, supports `cad.dts()`/`cad.help()`, and attaches
    //    inline MCP image content blocks when returning a raster render result.
    let reqs = concat!(
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"test","version":"1"}}}"#,
        "\n",
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}"#,
        "\n",
        r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"cad_eval","arguments":{"code":"const h = cad.help(); return { ans: 6 * 7, helpLen: h.length, helpHasModules: ['view','draw','pdf','qa'].every(k => h.includes(k)), sliceHasImport: cad.help('importPdf').includes('function importPdf('), hasOpen: cad.dts().includes('function open('), dtsLarger: cad.dts().length > h.length * 10 };"}}}"#,
        "\n",
        r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"cad_eval","arguments":{"code":"const w = new cad.Drawing({ units: 'mm' }); w.rect(0, 0, 100, 60, { layer: 'WALL' }); w.save('preview.dxf'); return cad.open('preview.dxf').render('preview.jpg', { max_px: 320, max_kb: 80 });"}}}"#,
        "\n",
    );
    {
        let mcp_ws = temp_ws();
        let ws_str = mcp_ws.path().to_str().expect("utf8");
        let mcp_args = vec!["mcp", "--workspace", ws_str];
        let mut mcp = Command::new(BIN)
            .args(&mcp_args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .expect("spawn mcp compiler");
        if let Some(mut stdin) = mcp.stdin.take() {
            stdin.write_all(reqs.as_bytes()).expect("write mcp");
        }
        let mcp_out = mcp.wait_with_output().expect("wait mcp");
        assert!(mcp_out.status.success(), "mcp failed for {mcp_args:?}");
        let lines: Vec<Value> = String::from_utf8(mcp_out.stdout)
            .expect("utf8 mcp")
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| serde_json::from_str(l).expect("jsonrpc line"))
            .collect();
        assert_eq!(lines.len(), 4, "{mcp_args:?}");
        let by_id = |id: u64| {
            lines
                .iter()
                .find(|l| l["id"] == id)
                .unwrap_or_else(|| panic!("missing response id={id} for {mcp_args:?}"))
        };
        let init_instructions = by_id(1)["result"]["instructions"]
            .as_str()
            .expect("compiler initialize instructions");
        assert!(init_instructions.contains("cad_eval"), "{mcp_args:?}");
        assert!(init_instructions.contains("cad.help()"), "{mcp_args:?}");
        assert!(init_instructions.contains("cad.dts()"), "{mcp_args:?}");

        let tools = by_id(2)["result"]["tools"].as_array().expect("tools array");
        assert_eq!(tools.len(), 1, "{mcp_args:?}");
        assert_eq!(tools[0]["name"], "cad_eval", "{mcp_args:?}");
        let desc = tools[0]["description"].as_str().expect("cad_eval description");
        assert!(desc.contains("cad.open(") && desc.contains("new cad.Drawing(") && desc.contains("cad.dts()"));

        let call_text = by_id(3)["result"]["content"][0]["text"]
            .as_str()
            .expect("call content text");
        let call_val: Value = serde_json::from_str(call_text).expect("call result json");
        assert_eq!(call_val["ok"], true, "{mcp_args:?}");
        assert_eq!(call_val["result"]["ans"], 42, "{mcp_args:?}");
        assert!(call_val["result"]["helpLen"].as_u64().unwrap() <= 2048, "{call_val}");
        assert_eq!(call_val["result"]["helpHasModules"], true, "{mcp_args:?}");
        assert_eq!(call_val["result"]["sliceHasImport"], true, "{mcp_args:?}");
        assert_eq!(call_val["result"]["hasOpen"], true, "{mcp_args:?}");
        assert_eq!(call_val["result"]["dtsLarger"], true, "{mcp_args:?}");

        let render_content = by_id(4)["result"]["content"]
            .as_array()
            .expect("render content array");
        assert_eq!(by_id(4)["result"]["isError"], false, "{mcp_args:?}");
        assert_eq!(render_content.len(), 2, "expected text + inline image block for {mcp_args:?}");
        assert_eq!(render_content[1]["type"], "image", "{mcp_args:?}");
        assert_eq!(render_content[1]["mimeType"], "image/jpeg", "{mcp_args:?}");
        assert!(
            render_content[1]["data"].as_str().is_some_and(|s| s.len() > 100),
            "inline image base64 missing for {mcp_args:?}"
        );
    }
}

#[test]
fn e2e_raw_entities_unexploded_count_and_insunits_code() {
    let ws = temp_ws();
    let script = r#"
        const d = new cad.Drawing({ units: "mm" });
        d.block("SYM", (b) => {
            b.line(0, 0, 100, 0, { layer: "0" });
            b.line(100, 0, 100, 100, { layer: "0" });
            b.line(100, 100, 0, 100, { layer: "0" });
            b.line(0, 100, 0, 0, { layer: "0" });
        });
        d.block("TAGGED", (b) => {
            b.line(0, 0, 50, 0, { layer: "0" });
            b.raw({ type: "attdef", tag: "ID", at: [10, 10], height: 10, default: "T0" });
        });
        d.insert("SYM", 0, 0, { layer: "EQUIP" });
        d.line(200, 0, 400, 0, { layer: "EQUIP" });
        d.line(200, 100, 400, 100, { layer: "EQUIP" });
        d.insert("TAGGED", 500, 0, { layer: "TAG_LAYER", attrs: { ID: "T9" } });
        d.save("raw_count.dxf");

        const doc = cad.open("raw_count.dxf");
        const sum = doc.summary();
        const equipLayer = sum.layers.find(l => l.name === "EQUIP");
        const rawEquip = doc.rawEntities({ layer: "EQUIP" });
        const noExpandEquip = doc.entities({ layer: "EQUIP", expand_blocks: false });
        const expandedEquip = doc.entities({ layer: "EQUIP" });
        const rawInserts = doc.rawEntities({ layer: "EQUIP", type: "INSERT" });
        const rawTagged = doc.rawEntities({ layer: "TAG_LAYER" });
        return {
            insunits_code: sum.insunits_code,
            raw_total: sum.raw_top_level_entity_count,
            equip_summary_raw: equipLayer ? equipLayer.raw_top_level_count : -1,
            equip_summary_vis: equipLayer ? equipLayer.visible_count : -1,
            raw_equip_len: rawEquip.length,
            no_expand_equip_len: noExpandEquip.length,
            expanded_equip_len: expandedEquip.length,
            insert_block_name: rawInserts[0] ? rawInserts[0].block_name : null,
            raw_tagged_len: rawTagged.length,
            raw_tagged_type: rawTagged[0] ? rawTagged[0].type : null,
        };
    "#;
    let out = eval_cad_script(script, &opts_in(ws.path())).expect("raw entities script");
    assert_eq!(out["ok"], true);
    assert_eq!(out["result"]["insunits_code"], 4);
    assert_eq!(out["result"]["raw_total"], 4);
    assert_eq!(out["result"]["equip_summary_raw"], 3);
    assert_eq!(out["result"]["equip_summary_vis"], 6);
    assert_eq!(out["result"]["raw_equip_len"], 3);
    assert_eq!(out["result"]["no_expand_equip_len"], 3);
    assert_eq!(out["result"]["expanded_equip_len"], 6);
    assert_eq!(out["result"]["insert_block_name"], "SYM");
    assert_eq!(out["result"]["raw_tagged_len"], 1);
    assert_eq!(out["result"]["raw_tagged_type"], "INSERT");
}

#[test]
fn e2e_audit_and_inspect_project_directory() {
    let ws = temp_ws();
    let project_dir = ws.path().join("project_set");
    std::fs::create_dir_all(&project_dir).expect("create project_set dir");

    let script = r#"
        function saveSheet(outPath, attrs, calloutText) {
            const d = new cad.Drawing({ units: "mm" });
            d.rect(0, 0, 841, 594, { layer: "BORDER" });
            d.block("TB", (b) => {
                b.rect(0, 0, 180, 40, { layer: "0" });
                b.line(45, 0, 45, 40, { layer: "0" });
                b.line(0, 10, 180, 10, { layer: "0" });
                b.line(0, 20, 180, 20, { layer: "0" });
                b.line(0, 30, 180, 30, { layer: "0" });
                b.text(2, 33, "COMPANY", { height: 2.5, layer: "0" });
                b.text(2, 23, "PROJECT", { height: 2.5, layer: "0" });
                b.text(2, 13, "DRAWING TITLE", { height: 2.5, layer: "0" });
                b.text(2, 3, "DRAWING NO.", { height: 2.5, layer: "0" });
                b.raw({ type: "attdef", tag: "COMPANY", prompt: "COMPANY", at: [47, 33], height: 3.5, default: "" });
                b.raw({ type: "attdef", tag: "PROJECT", prompt: "PROJECT", at: [47, 23], height: 3.5, default: "" });
                b.raw({ type: "attdef", tag: "TITLE", prompt: "DRAWING TITLE", at: [47, 13], height: 3.5, default: "" });
                b.raw({ type: "attdef", tag: "DRAWING_NO", prompt: "DRAWING NO.", at: [47, 3], height: 3.5, default: "" });
            });
            d.insert("TB", 651, 10, { layer: "TITLEBLOCK", attrs: attrs });
            if (calloutText) {
                d.text(200, 300, calloutText, { height: 3.5, layer: "ANNOT" });
            }
            d.save(outPath);
        }

        saveSheet("project_set/A-101.dxf", {
            COMPANY: "Example Studio",
            PROJECT: "Alpha Tower",
            TITLE: "Floor Plan",
            DRAWING_NO: "A-101",
        }, "3/A-999");
        saveSheet("project_set/A-102.dxf", {
            COMPANY: "Example Studio",
            PROJECT: "Beta Tower",
            TITLE: "Roof Plan",
            DRAWING_NO: "A-102",
        }, null);

        const dirInfo = cad.inspect("project_set");
        const report = cad.audit("project_set");
        const pc = report.project_consistency || {};
        return {
            inspect_mode: dirInfo.mode,
            inspect_count: dirInfo.files_count,
            audit_ok: report.ok,
            audit_mode: report.mode,
            sheets_count: report.sheets_count,
            members_checked: report.members_checked,
            pc_scope: pc.scope,
            finding_codes: (pc.findings || []).map(f => f.code),
            dangling_tokens: (pc.dangling_refs || []).map(r => r.token),
        };
    "#;
    let out = eval_cad_script(script, &opts_in(ws.path())).expect("project dir audit script");
    assert_eq!(out["ok"], true);
    assert_eq!(out["result"]["inspect_mode"], "directory");
    assert_eq!(out["result"]["inspect_count"], 2);
    assert!(
        !project_dir.join(".cadpeek_catalog").exists(),
        "cad.inspect(dir) must stay read-only without writing .cadpeek_catalog"
    );
    assert_eq!(out["result"]["audit_ok"], true);
    assert_eq!(out["result"]["audit_mode"], "project_graph");
    assert_eq!(out["result"]["sheets_count"], 2);
    assert_eq!(out["result"]["members_checked"], 2);
    assert_eq!(out["result"]["pc_scope"], "provided_inputs");
    let finding_codes: Vec<&str> = out["result"]["finding_codes"]
        .as_array()
        .expect("finding_codes array")
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(
        finding_codes.contains(&"titleblock_field_values_differ"),
        "expected titleblock_field_values_differ finding, got {finding_codes:?}"
    );
    let dangling_tokens: Vec<&str> = out["result"]["dangling_tokens"]
        .as_array()
        .expect("dangling_tokens array")
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(
        dangling_tokens.contains(&"A-999"),
        "expected dangling ref A-999, got {dangling_tokens:?}"
    );
}

#[test]
fn e2e_audit_project_fraction_callout_clean_and_dangling() {
    let ws = temp_ws();
    for dir_name in ["clean_set", "dangling_set"] {
        if let Err(err) = std::fs::create_dir_all(ws.path().join(dir_name)) {
            panic!("create {dir_name} dir failed: {err}");
        }
    }

    let script = r#"
        function saveSheet(outPath, attrs, callouts) {
            const d = new cad.Drawing({ units: "mm" });
            d.rect(0, 0, 841, 594, { layer: "BORDER" });
            d.block("TB", (b) => {
                b.rect(0, 0, 180, 40, { layer: "0" });
                b.line(45, 0, 45, 40, { layer: "0" });
                b.line(0, 10, 180, 10, { layer: "0" });
                b.line(0, 20, 180, 20, { layer: "0" });
                b.line(0, 30, 180, 30, { layer: "0" });
                b.text(2, 33, "COMPANY", { height: 2.5, layer: "0" });
                b.text(2, 23, "PROJECT", { height: 2.5, layer: "0" });
                b.text(2, 13, "DRAWING TITLE", { height: 2.5, layer: "0" });
                b.text(2, 3, "DRAWING NO.", { height: 2.5, layer: "0" });
                b.raw({ type: "attdef", tag: "COMPANY", prompt: "COMPANY", at: [47, 33], height: 3.5, default: "" });
                b.raw({ type: "attdef", tag: "PROJECT", prompt: "PROJECT", at: [47, 23], height: 3.5, default: "" });
                b.raw({ type: "attdef", tag: "TITLE", prompt: "DRAWING TITLE", at: [47, 13], height: 3.5, default: "" });
                b.raw({ type: "attdef", tag: "DRAWING_NO", prompt: "DRAWING NO.", at: [47, 3], height: 3.5, default: "" });
            });
            d.insert("TB", 651, 10, { layer: "TITLEBLOCK", attrs: attrs });
            for (let i = 0; i < callouts.length; i++) {
                d.text(200 + i * 100, 400, callouts[i], { height: 3.5, layer: "ANNOT" });
            }
            d.save(outPath);
        }

        saveSheet("clean_set/10_a101.dxf", {
            COMPANY: "Example Studio",
            PROJECT: "Lakeview Civic Center",
            TITLE: "GROUND FLOOR PLAN",
            DRAWING_NO: "A-101",
        }, ["3/A-102"]);
        saveSheet("clean_set/11_a102.dxf", {
            COMPANY: "Example Studio",
            PROJECT: "Lakeview Civic Center",
            TITLE: "LEVEL 1 PLAN",
            DRAWING_NO: "A-102",
        }, []);

        saveSheet("dangling_set/10_a101.dxf", {
            COMPANY: "Example Studio",
            PROJECT: "Lakeview Civic Center",
            TITLE: "GROUND FLOOR PLAN",
            DRAWING_NO: "A-101",
        }, ["3/A-102", "3/A-999"]);
        saveSheet("dangling_set/11_a102.dxf", {
            COMPANY: "Example Studio",
            PROJECT: "Lakeview Civic Center",
            TITLE: "LEVEL 1 PLAN",
            DRAWING_NO: "A-102",
        }, []);

        const cleanReport = cad.audit("clean_set");
        const cleanPg = cleanReport.project_graph || {};
        const cleanPc = cleanReport.project_consistency || {};
        const cleanLinks = cleanPg.detail_callout_links || [];

        const danglingReport = cad.audit("dangling_set");
        const danglingPg = danglingReport.project_graph || {};
        const danglingPc = danglingReport.project_consistency || {};
        const danglingRefs = danglingPg.dangling_callout_refs || [];

        return {
            clean_ok: cleanReport.ok,
            clean_dangling_callouts_count: cleanReport.dangling_callouts_count,
            clean_pg_dangling_len: (cleanPg.dangling_callout_refs || []).length,
            clean_links_len: cleanLinks.length,
            clean_link_resolved: cleanLinks[0] ? cleanLinks[0].resolved : false,
            clean_link_target: cleanLinks[0] ? cleanLinks[0].target_drawing_no : null,
            clean_pc_findings_len: (cleanPc.findings || []).length,
            clean_pc_dangling_len: (cleanPc.dangling_refs || []).length,
            dangling_ok: danglingReport.ok,
            dangling_callouts_count: danglingReport.dangling_callouts_count,
            dangling_pg_target: danglingRefs[0] ? danglingRefs[0].target_drawing_no : null,
            dangling_pg_reason: danglingRefs[0] ? danglingRefs[0].reason : null,
            dangling_pc_tokens: (danglingPc.dangling_refs || []).map(r => r.token),
        };
    "#;
    let out = match eval_cad_script(script, &opts_in(ws.path())) {
        Ok(val) => val,
        Err(err) => panic!("fraction callout audit script failed: {err}"),
    };
    assert_eq!(out["ok"], true);
    assert_eq!(out["result"]["clean_ok"], true);
    assert_eq!(out["result"]["clean_dangling_callouts_count"], 0);
    assert_eq!(out["result"]["clean_pg_dangling_len"], 0);
    assert_eq!(out["result"]["clean_links_len"], 1);
    assert_eq!(out["result"]["clean_link_resolved"], true);
    assert_eq!(out["result"]["clean_link_target"], "A-102");
    assert_eq!(out["result"]["clean_pc_findings_len"], 0);
    assert_eq!(out["result"]["clean_pc_dangling_len"], 0);
    assert_eq!(out["result"]["dangling_ok"], true);
    assert_eq!(out["result"]["dangling_callouts_count"], 1);
    assert_eq!(out["result"]["dangling_pg_target"], "A-999");
    assert_eq!(out["result"]["dangling_pg_reason"], "missing_target_sheet");
    let Some(tokens) = out["result"]["dangling_pc_tokens"].as_array() else {
        panic!("expected dangling_pc_tokens array, got {}", out["result"]);
    };
    let pc_tokens: Vec<&str> = tokens.iter().filter_map(Value::as_str).collect();
    assert_eq!(pc_tokens, vec!["A-999"]);
}

fn eval_ok_or_panic(label: &str, script: &str, opts: &CompilerEvalOpts) -> Value {
    match eval_cad_script(script, opts) {
        Ok(val) => val,
        Err(err) => panic!("{label} failed: {err}"),
    }
}

fn as_str_list<'a>(val: &'a Value, label: &str) -> Vec<&'a str> {
    let Some(arr) = val.as_array() else {
        panic!("expected {label} array, got {val}");
    };
    arr.iter().filter_map(Value::as_str).collect()
}

#[test]
fn e2e_long_log_lines_fold_only_on_exact_raw_repeat() {
    // #887: distinct long lines whose difference sits in the elided middle must
    // not be folded into one `[x2]` entry; only byte-identical records may be.
    let ws = temp_ws();
    let opts = opts_in(ws.path());
    let script = |ids: &str| {
        format!(
            r#"for (const id of [{ids}]) console.log("x".repeat(180) + id + "y".repeat(120)); return 1;"#
        )
    };

    let distinct = eval_ok_or_panic("distinct long logs", &script(r#""A","B""#), &opts);
    let distinct_logs = as_str_list(&distinct["logs"], "distinct long logs");
    assert_eq!(distinct_logs.len(), 2, "logs={distinct_logs:?}");
    assert!(distinct_logs.iter().all(|l| l.contains("...(+91 chars)...") && !l.contains("[x")));
    assert_eq!(distinct["stats"]["logs_total"], 2);
    assert_eq!(distinct["stats"]["logs_omitted"], 0);

    let repeated = eval_ok_or_panic("repeated long logs", &script(r#""A","A""#), &opts);
    let repeated_logs = as_str_list(&repeated["logs"], "repeated long logs");
    assert_eq!(repeated_logs.len(), 1, "logs={repeated_logs:?}");
    assert!(repeated_logs[0].ends_with(" [x2]"), "line={}", repeated_logs[0]);
    assert_ne!(distinct["logs"], repeated["logs"]);
}

#[test]
fn e2e_log_compression_and_checkpoint_rate_limiting() {
    let ws = temp_ws();
    let opts = opts_in(ws.path());

    // 1. Loop logging 500 identical lines folds into 1 line "step [x500]"
    let loop_out = eval_ok_or_panic(
        "loop log script",
        r#"for (let i = 0; i < 500; i++) { console.log("step"); } return 1;"#,
        &opts,
    );
    assert_eq!(as_str_list(&loop_out["logs"], "loop logs"), vec!["step [x500]"]);
    assert_eq!(loop_out["stats"]["logs_total"], 500);

    // 2. 100 distinct lines + 2,100-char multi-byte CJK/ASCII payload -> compressed & bounded
    let burst_out = eval_ok_or_panic(
        "burst log script",
        r#"
            console.log("\u4E2D\u6587Wall_".repeat(300));
            for (let i = 0; i < 100; i++) { console.log("line-" + i); }
            return true;
        "#,
        &opts,
    );
    let burst_logs = as_str_list(&burst_out["logs"], "burst logs");
    assert!(burst_logs.len() <= 16, "logs.len()={} > 16", burst_logs.len());
    let serialized_logs = serde_json::to_string(&burst_out["logs"]).unwrap_or_default();
    assert!(serialized_logs.len() < 2500, "serialized logs={}", serialized_logs.len());
    assert!(burst_logs[0].chars().count() <= 260, "first line={}", burst_logs[0].chars().count());
    assert!(burst_logs[0].contains("...(+") && burst_logs[0].contains("chars)..."));
    assert!(burst_logs[0].starts_with("\u{4E2D}\u{6587}Wall_"));
    assert_eq!(burst_out["stats"]["logs_total"], 101);

    // 3. Execution-step trajectory (#seq input -> output) + 200x pointInLoop folding & caps
    let cp_out = eval_ok_or_panic(
        "checkpoint script",
        r#"
            const d = new cad.Drawing({ units: "mm" });
            d.rect(0, 0, 100, 100, { layer: "WALL" });
            d.save("guard_case.dxf");
            const doc = cad.open("guard_case.dxf");
            const walls = doc.entities({ layer: "WALL" });
            let hits = 0;
            for (let i = 0; i < 200; i++) {
                if (doc.pointInLoop(i < 120 ? 10 : 500, 10).inside) hits++;
            }
            return { hits, walls: walls.length };
        "#,
        &opts,
    );
    assert_eq!(cp_out["result"]["hits"], 120);
    assert_eq!(cp_out["result"]["walls"], 1);
    let cp_strs = as_str_list(&cp_out["stats"]["checkpoints"], "stats.checkpoints");
    assert!(cp_strs.len() <= 12, "checkpoints.len()={} > 12", cp_strs.len());
    let serialized_cps = serde_json::to_string(&cp_out["stats"]["checkpoints"]).unwrap_or_default();
    assert!(serialized_cps.len() <= 900, "serialized checkpoints={}", serialized_cps.len());
    assert!(cp_strs.iter().all(|s| s.chars().count() <= 96), "step > 96 chars: {cp_strs:?}");
    assert!(cp_strs.iter().any(|s| s.starts_with("#1 create(guard_case.dxf") && s.ends_with("-> ok")));
    assert!(cp_strs.iter().any(|s| s.starts_with("#2 open(guard_case.dxf)") && s.contains("vis=")));
    assert!(cp_strs.iter().any(|s| s.contains("entities(layer=WALL)") && s.contains("-> 1 rows")));
    assert!(cp_strs.iter().any(|s| s.contains("pointInLoop [x200]") && s.contains("-> inside=120")));
    assert_eq!(cp_out["stats"]["host_calls"], 203);

    // 4. Mid-script error preserves prior #seq data-flow trajectory, failing ERR step, and partial logs
    let err_out = match eval_cad_script(
        r#"
            const doc = cad.open("guard_case.dxf");
            doc.summary();
            console.log("before_crash");
            throw new Error("midway_boom");
        "#,
        &opts,
    ) {
        Ok(val) => panic!("expected error, got Ok({val})"),
        Err(err) => err,
    };
    assert_eq!(err_out["ok"], false);
    let err_cps = as_str_list(&err_out["checkpoints"], "error checkpoints");
    assert!(err_cps.iter().any(|s| s.starts_with("#1 open(guard_case.dxf)") && s.contains("vis=")));
    assert!(err_cps.iter().any(|s| s.starts_with("#2 summary()") && s.contains("vis=")));
    assert!(err_cps.last().is_some_and(|s| s.contains("-> ERR:") && s.contains("midway_boom")));
    assert_eq!(as_str_list(&err_out["logs"], "error logs"), vec!["before_crash"]);
}

#[test]
fn e2e_p0_preflight_telemetry_and_hot_lines() {
    let ws = temp_ws();
    let opts = opts_in(ws.path());

    // 1. Unknown `cad.opne(...)` fails fast in SWC preflight with `cad.open` suggestion & `vm.preflight` checkpoint
    let preflight_err = match eval_cad_script(r#"const d = cad.opne("plan.dxf"); return d;"#, &opts) {
        Ok(val) => panic!("expected PREFLIGHT_ERROR, got Ok({val})"),
        Err(err) => err,
    };
    assert_eq!(preflight_err["ok"], false);
    assert_eq!(preflight_err["error_code"], "PREFLIGHT_ERROR");
    let msg = preflight_err["message"].as_str().unwrap_or("");
    assert!(msg.contains("cad.open"), "expected cad.open suggestion in message, got {msg:?}");
    let diags = preflight_err["diagnostics"]
        .as_array()
        .expect("diagnostics array on PREFLIGHT_ERROR");
    assert!(!diags.is_empty());
    assert!(diags[0]["suggestion"]
        .as_str()
        .is_some_and(|s| s.contains("cad.open")));
    let pf_cps = as_str_list(&preflight_err["checkpoints"], "preflight checkpoints");
    assert!(
        pf_cps.iter().any(|s| s.starts_with("vm.preflight(") && s.contains("ERR:PREFLIGHT_ERROR")),
        "expected vm.preflight checkpoint, got {pf_cps:?}"
    );

    // 2. Pure-JS script emits `vm.compile` + `vm.exec` in `checkpoints` & `stats.telemetry`
    let pure_out = eval_ok_or_panic("pure js telemetry", "return 21 * 2;", &opts);
    assert_eq!(pure_out["result"], 42);
    let pure_cps = as_str_list(&pure_out["stats"]["checkpoints"], "pure checkpoints");
    assert!(
        pure_cps.iter().any(|s| s.starts_with("vm.compile(") && s.contains("-> ok")),
        "expected vm.compile checkpoint, got {pure_cps:?}"
    );
    assert!(
        pure_cps.iter().any(|s| s.starts_with("vm.exec(") && s.contains("-> ok")),
        "expected vm.exec checkpoint, got {pure_cps:?}"
    );
    let tel = &pure_out["stats"]["telemetry"];
    assert!(tel["compile_us"].is_u64());
    assert!(tel["exec_us"].is_u64());
    assert!(tel["gc_runs"].is_u64());
    assert!(tel["compiled_instructions"].as_u64().unwrap_or(0) > 0);

    // 3. Tight loop fuel exhaustion surfaces `hot_lines` in error payload and `hot=[L...]` in checkpoints
    let tight_opts = CompilerEvalOpts {
        workspace: Some(ws.path().to_path_buf()),
        max_instructions: 10_000,
        filename: "tight.js".to_owned(),
        ..Default::default()
    };
    let fuel_err = match eval_cad_script(
        "let acc = 0;\nfor (let i = 0; i < 100000; i++) {\n  acc += i;\n}\nreturn acc;\n",
        &tight_opts,
    ) {
        Ok(val) => panic!("expected fuel exhaustion error, got Ok({val})"),
        Err(err) => err,
    };
    assert_eq!(fuel_err["ok"], false);
    let hot_lines = fuel_err["hot_lines"]
        .as_array()
        .expect("hot_lines array on fuel exhaustion");
    assert!(!hot_lines.is_empty(), "expected non-empty hot_lines");
    let fuel_cps = as_str_list(&fuel_err["checkpoints"], "fuel checkpoints");
    assert!(
        fuel_cps.iter().any(|s| s.contains("vm.exec(") && s.contains("hot=[L")),
        "expected hot=[L...] in error checkpoints, got {fuel_cps:?}"
    );
}

#[test]
fn e2e_p1_sketch_solver_bracket_tangent_and_dof_diagnostics() {
    let ws = temp_ws();
    let opts = opts_in(ws.path());

    let script = r#"
        // 1. Fully constrained 3-4-5 bracket + tangent circle (radius 10 at (10,10))
        const sk = new cad.Sketch()
            .point("p0", 0, 0, { fixed: true })
            .point("p1", 28, 2)
            .point("p2", -2, 38)
            .point("pc", 12, 12)
            .line("base", "p0", "p1", { layer: "BRACKET" })
            .line("leg", "p0", "p2", { layer: "BRACKET" })
            .line("hyp", "p1", "p2", { layer: "BRACKET" })
            .circle("boss", "pc", 10, { fixedRadius: true, layer: "BOSS" })
            .horizontal("base")
            .vertical("leg")
            .distance("p0", "p1", 30)
            .distance("p0", "p2", 40)
            .tangent("base", "boss")
            .tangent("leg", "boss");

        const solved = sk.solve();
        cad.assert(solved.ok && solved.converged, "bracket sketch must converge");
        cad.assert(solved.dof.fully_constrained, "bracket sketch must be fully constrained", solved.dof);

        const d = new cad.Drawing({ units: "mm" });
        sk.emitTo(d);
        d.save("bracket.dxf");

        const doc = cad.open("bracket.dxf");
        const lines = doc.entities({ type: "LINE", layer: "BRACKET" });
        const circles = doc.entities({ type: "CIRCLE", layer: "BOSS" });
        const lineLens = lines.map(l => Math.round(l.length * 100) / 100).sort((a, b) => a - b);

        // 2. Underconstrained sketch reports exact DOF count & free variables
        const under = new cad.Sketch()
            .point("a", 0, 0, { fixed: true })
            .point("b", 10, 5)
            .line("ab", "a", "b")
            .distance("a", "b", 20)
            .solve();

        // 3. Conflicting constraints report unsatisfied constraints
        const conflict = new cad.Sketch()
            .point("a", 0, 0, { fixed: true })
            .point("b", 10, 0)
            .distance("a", "b", 10, { label: "d10" })
            .distance("a", "b", 50, { label: "d50" })
            .solve();

        return {
            fully_constrained: solved.dof.fully_constrained,
            hyp_len: solved.lines.hyp.length,
            boss_center: solved.circles.boss.center,
            boss_radius: solved.circles.boss.radius,
            reopened_lens: lineLens,
            reopened_circle_count: circles.length,
            reopened_circle_center: circles[0] ? circles[0].center : null,
            reopened_circle_radius: circles[0] ? circles[0].radius : null,
            under_fully: under.dof.fully_constrained,
            under_count: under.dof.underconstrained_count,
            conflict_ok: conflict.ok,
            conflict_unsat: conflict.dof.unsatisfied_constraints.length,
        };
    "#;
    let out = eval_ok_or_panic("p1 sketch solver script", script, &opts);
    assert_eq!(out["result"]["fully_constrained"], true);
    assert!((out["result"]["hyp_len"].as_f64().unwrap_or(0.0) - 50.0).abs() < 1e-4);
    let bc = out["result"]["boss_center"].as_array().expect("boss_center");
    assert!((bc[0].as_f64().unwrap_or(0.0).abs() - 10.0).abs() < 1e-4);
    assert!((bc[1].as_f64().unwrap_or(0.0).abs() - 10.0).abs() < 1e-4);
    assert!((out["result"]["boss_radius"].as_f64().unwrap_or(0.0) - 10.0).abs() < 1e-4);
    assert_eq!(out["result"]["reopened_lens"], serde_json::json!([30, 40, 50]));
    assert_eq!(out["result"]["reopened_circle_count"], 1);
    assert!((out["result"]["reopened_circle_radius"].as_f64().unwrap_or(0.0) - 10.0).abs() < 1e-4);
    assert_eq!(out["result"]["under_fully"], false);
    assert!(out["result"]["under_count"].as_u64().unwrap_or(0) >= 1);
    assert_eq!(out["result"]["conflict_ok"], false);
    assert!(out["result"]["conflict_unsat"].as_u64().unwrap_or(0) >= 1);
}

#[test]
fn e2e_p2_construction_ir_parametric_flange_and_decompile_roundtrip() {
    let ws = temp_ws();
    let opts = opts_in(ws.path());

    let script = r#"
        const ir = new cad.ConstructionIR({ units: "mm" })
            .params({ od: 200, id: 80, bolt_r: 70, bolt_dia: 12, bolt_count: 6 })
            .primitive("outer_rim", { type: "circle", center: [0, 0], radius: "$od / 2" }, { layer: "OUTLINE" })
            .primitive("inner_bore", { type: "circle", center: [0, 0], radius: "$id / 2" }, { layer: "BORE", protected: true })
            .primitive("bolt_seed", { type: "circle", center: [0, 0], radius: "$bolt_dia / 2" }, { layer: "SEED" })
            .polarPattern("bolts", { source_node: "bolt_seed", count: "$bolt_count", radius: "$bolt_r" }, { layer: "HOLES" })
            .assert("min_clear", { check: "min_clearance", targets: ["inner_bore", "bolts"], min: 15 });

        ir.compileTo("flange_v1.dxf");
        const doc1 = cad.open("flange_v1.dxf");
        const holesV1 = doc1.entities({ type: "CIRCLE", layer: "HOLES" });

        // 1. Incremental patch: only bolt_seed, bolts, and min_clear recompute; outer_rim & inner_bore preserved
        const patchOk = ir.patchParams({ bolt_dia: 14 });

        // 2. Protected node violation must reject and atomically roll back
        let protectedErr = null;
        try {
            ir.patchParams({ id: 90 });
        } catch (e) {
            protectedErr = e.code || e.message;
        }
        const idAfterProtectedErr = ir.inspect().params.id;

        // 3. Assertion violation (bolt_dia=40 => clearance 70 - 40 - 20 = 10 < 15) must reject & roll back
        let assertErr = null;
        try {
            ir.patchParams({ bolt_dia: 40 });
        } catch (e) {
            assertErr = e.code || e.message;
        }
        const boltDiaAfterAssertErr = ir.inspect().params.bolt_dia;

        // 4. Compile v2 and verify reopened DXF reflects bolt_dia=14 (radius=7) while bore=40, rim=100
        ir.compileTo("flange_v2.dxf");
        const doc2 = cad.open("flange_v2.dxf");
        const holesV2 = doc2.entities({ type: "CIRCLE", layer: "HOLES" });
        const boreV2 = doc2.entities({ type: "CIRCLE", layer: "BORE" });
        const rimV2 = doc2.entities({ type: "CIRCLE", layer: "OUTLINE" });

        // 5. doc.decompileIR() round-trip check
        const lifted = doc2.decompileIR();
        const liftedInfo = lifted.inspect();
        lifted.compileTo("flange_roundtrip.dxf");
        const docRt = cad.open("flange_roundtrip.dxf");
        const rtCircles = docRt.entities({ type: "CIRCLE" });

        return {
            v1_holes: holesV1.length,
            v1_hole_r: holesV1[0] ? holesV1[0].radius : 0,
            dirty_nodes: patchOk.dirty_nodes,
            preserved_nodes: patchOk.preserved_nodes,
            protected_err: protectedErr,
            id_after_protected: idAfterProtectedErr,
            assert_err: assertErr,
            bolt_dia_after_assert: boltDiaAfterAssertErr,
            v2_holes: holesV2.length,
            v2_hole_r: holesV2[0] ? holesV2[0].radius : 0,
            v2_bore_r: boreV2[0] ? boreV2[0].radius : 0,
            v2_rim_r: rimV2[0] ? rimV2[0].radius : 0,
            lifted_features: liftedInfo.feature_count,
            rt_circles: rtCircles.length,
        };
    "#;
    let out = eval_ok_or_panic("p2 construction ir script", script, &opts);
    assert_eq!(out["result"]["v1_holes"], 6);
    assert!((out["result"]["v1_hole_r"].as_f64().unwrap_or(0.0) - 6.0).abs() < 1e-4);

    let dirty = as_str_list(&out["result"]["dirty_nodes"], "dirty_nodes");
    let preserved = as_str_list(&out["result"]["preserved_nodes"], "preserved_nodes");
    assert!(dirty.contains(&"bolt_seed") && dirty.contains(&"bolts") && dirty.contains(&"min_clear"));
    assert!(preserved.contains(&"outer_rim") && preserved.contains(&"inner_bore"));
    assert!(!dirty.contains(&"outer_rim") && !dirty.contains(&"inner_bore"));

    assert_eq!(out["result"]["protected_err"], "COACH_IR_PROTECTED_VIOLATION");
    assert_eq!(out["result"]["id_after_protected"], 80.0);
    assert_eq!(out["result"]["assert_err"], "COACH_IR_ASSERT_FAILED");
    assert_eq!(out["result"]["bolt_dia_after_assert"], 14.0);

    assert_eq!(out["result"]["v2_holes"], 6);
    assert!((out["result"]["v2_hole_r"].as_f64().unwrap_or(0.0) - 7.0).abs() < 1e-4);
    assert!((out["result"]["v2_bore_r"].as_f64().unwrap_or(0.0) - 40.0).abs() < 1e-4);
    assert!((out["result"]["v2_rim_r"].as_f64().unwrap_or(0.0) - 100.0).abs() < 1e-4);

    assert_eq!(out["result"]["lifted_features"], 9);
    assert_eq!(out["result"]["rt_circles"], 9);

    let cps = as_str_list(&out["stats"]["checkpoints"], "ir checkpoints");
    assert!(
        cps.iter().any(|s| s.contains("ir.patchParams(bolt_dia=14)") && s.contains("dirty=3,kept=2")),
        "expected compact ir.patchParams trace, got {cps:?}"
    );
    assert!(
        cps.iter().any(|s| s.contains("ERR:COACH_IR_PROTECTED_VIOLATION")),
        "expected ERR:COACH_IR_PROTECTED_VIOLATION trace, got {cps:?}"
    );
}

#[test]
fn e2e_native_offset_boolean_and_two_stage_label_layout() {
    let ws = temp_ws();
    let opts = opts_in(ws.path());

    let script = r#"
        // 1. Concave L-shape offset (expand, inset, vanish) & dumbbell inset split via native i_overlay 9.4
        const lPoly = [[0, 0], [100, 0], [100, 40], [40, 40], [40, 100], [0, 100]];
        const lExp = cad.offsetPolygon(lPoly, 10, { join: "miter" });
        const lIn = cad.offsetPolygon(lPoly, -10, { join: "miter" });
        const lVanish = cad.offsetPolygon(lPoly, -25, { join: "miter" });

        const dumbbell = [
            [0, 0], [40, 0], [40, 15], [70, 15], [70, 0], [110, 0],
            [110, 40], [70, 40], [70, 25], [40, 25], [40, 40], [0, 40],
        ];
        const dbSplit = cad.offsetPolygon(dumbbell, -8, { join: "miter" });

        // 2. Boolean operations (union, difference, intersection, xor)
        const sqA = [[0, 0], [100, 0], [100, 100], [0, 100]];
        const sqB = [[50, 0], [150, 0], [150, 100], [50, 100]];
        const bUnion = cad.booleanPolygons("union", sqA, sqB);
        const bDiff = cad.booleanPolygons("difference", sqA, sqB);
        const bInter = cad.booleanPolygons("intersection", sqA, sqB);
        const bXor = cad.booleanPolygons("xor", sqA, sqB);

        // 3. Drawing.offsetPolyline + Drawing.autoLayoutLabels compile to real DXF & verify loops/texts
        const d = new cad.Drawing({ units: "mm" });
        d.offsetPolyline(lPoly, 10, { layer: "WALL_OUT", join: "miter" });
        d.offsetPolyline(lPoly, -10, { layer: "WALL_IN", join: "miter" });
        d.booleanPolygons("union", sqA, sqB, { layer: "BOOL_U", draw: true });

        // 4. Deterministic two-stage label layout (interior + boundary)
        const clusterLabels = [];
        for (let i = 0; i < 16; i++) {
            clusterLabels.push({
                id: "P" + i,
                text: "ROOM-" + i,
                anchor: [200 + (i % 4) * 18, 200 + Math.floor(i / 4) * 14],
                width: 30,
                height: 10,
                priority: 1 + (i % 3),
            });
        }
        const obstacles = [[210, 210, 235, 240]];
        const intA = cad.layoutLabels(clusterLabels, obstacles, {
            mode: "interior",
            bounds: [80, 80, 420, 380],
            margin: 2,
            seed: 42,
            max_iterations: 2000,
        });
        const intB = cad.layoutLabels(clusterLabels, obstacles, {
            mode: "interior",
            bounds: [80, 80, 420, 380],
            margin: 2,
            seed: 42,
            max_iterations: 2000,
        });
        const bnd = d.autoLayoutLabels(clusterLabels.slice(0, 8), {
            mode: "boundary",
            bounds: [150, 150, 320, 290],
            margin: 5,
            layer: "CALLOUT",
            leader_layer: "LEADERS",
        });
        d.save("geom_layout.dxf");

        const doc = cad.open("geom_layout.dxf");
        const outLoops = doc.loops({ layer: "WALL_OUT" });
        const inLoops = doc.loops({ layer: "WALL_IN" });
        const calloutTexts = doc.texts({ layer: "CALLOUT" });

        return {
            l_exp_area: Math.round(lExp.area),
            l_in_area: Math.round(lIn.area),
            l_vanish_cnt: lVanish.contours.length,
            db_split_cnt: dbSplit.contours.length,
            db_split_area: Math.round(dbSplit.area),
            union_area: Math.round(bUnion.area),
            diff_area: Math.round(bDiff.area),
            inter_area: Math.round(bInter.area),
            xor_area: Math.round(bXor.area),
            int_deterministic: JSON.stringify(intA) === JSON.stringify(intB),
            int_remaining: intA.remaining_overlaps,
            bnd_remaining: bnd.remaining_label_overlaps,
            bnd_total: bnd.total,
            dxf_out_area: outLoops[0] ? Math.round(outLoops[0].area) : 0,
            dxf_in_area: inLoops[0] ? Math.round(inLoops[0].area) : 0,
            dxf_callouts: calloutTexts.length,
            dts_has_new_apis:
                cad.dts().includes("function offsetPolygon(") &&
                cad.dts().includes("function booleanPolygons(") &&
                cad.dts().includes("function layoutLabels("),
        };
    "#;
    let out = eval_ok_or_panic("native offset/boolean/layout e2e", script, &opts);
    let r = &out["result"];
    assert_eq!(r["l_exp_area"], 10800);
    assert_eq!(r["l_in_area"], 2800);
    assert_eq!(r["l_vanish_cnt"], 0);
    assert_eq!(r["db_split_cnt"], 2);
    assert_eq!(r["db_split_area"], 1152);
    assert_eq!(r["union_area"], 15000);
    assert_eq!(r["diff_area"], 5000);
    assert_eq!(r["inter_area"], 5000);
    assert_eq!(r["xor_area"], 10000);
    assert_eq!(r["int_deterministic"], true);
    assert!(
        r["int_remaining"].as_u64().unwrap_or(99) <= 1,
        "expected <=1 interior overlaps, got {}",
        r["int_remaining"]
    );
    assert_eq!(r["bnd_remaining"], 0);
    assert_eq!(r["bnd_total"], 8);
    assert_eq!(r["dxf_out_area"], 10800);
    assert_eq!(r["dxf_in_area"], 2800);
    assert_eq!(r["dxf_callouts"], 8);
    assert_eq!(r["dts_has_new_apis"], true);
}
