#![cfg(all(feature = "cli", feature = "agent-compiler"))]
//! `cad.open(path, { layout, auto_rotate, include_hidden })` selects the view of a `DrawingDoc`.
//! Every method must read that view, including the ones that dispatch by path (`inspect`, `query`,
//! `measure`, `audit`, `render`, `note`), unless the call passes its own option. Of those six only
//! `query` has a hidden-layer option.

use _rust_core::compiler_host::{eval_cad_script, CompilerEvalOpts};
use acadrust::{
    entities::{LwPolyline, Text, Wipeout},
    tables::Layer,
    types::Vector2,
    CadDocument, DxfWriter, EntityType, Vector3,
};
use serde_json::{json, Value};
use std::path::Path;

#[path = "support/bounded_cli.rs"]
mod bounded_cli;

fn temp_ws() -> tempfile::TempDir {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    std::fs::create_dir(tmp.path().join(".git")).expect("create .git boundary");
    tmp
}

fn write_dxf(doc: &CadDocument, dir: &Path, name: &str) {
    DxfWriter::new(doc)
        .write_to_file(dir.join(name))
        .expect("write fixture dxf");
}

fn eval(dir: &Path, script: &str) -> Value {
    let opts = CompilerEvalOpts {
        workspace: Some(dir.to_path_buf()),
        filename: "open_options.js".to_owned(),
        ..CompilerEvalOpts::default()
    };
    match eval_cad_script(script, &opts) {
        Ok(out) => out["result"].clone(),
        Err(err) => panic!("script failed: {err}"),
    }
}

fn closed_rect(w: f64, h: f64) -> EntityType {
    let mut rect = LwPolyline::from_points(vec![
        Vector2::new(0.0, 0.0),
        Vector2::new(w, 0.0),
        Vector2::new(w, h),
        Vector2::new(0.0, h),
    ]);
    rect.close();
    EntityType::LwPolyline(rect)
}

fn text(value: &str, x: f64, y: f64, rotation_deg: f64, layer: &str) -> EntityType {
    let mut t = Text::new();
    t.value = value.to_owned();
    t.height = 2.5;
    t.rotation = rotation_deg.to_radians();
    t.insertion_point = Vector3::new(x, y, 0.0);
    t.common.layer = layer.to_owned();
    EntityType::Text(Box::new(t))
}

/// Model holds a 100 x 100 rectangle and `Layout1` a 40 x 30 one. `$TILEMODE` is 1, so `auto`
/// always resolves to Model.
fn write_two_space_drawing(dir: &Path) {
    let mut doc = CadDocument::new();
    doc.add_entity(closed_rect(100.0, 100.0)).expect("model rect");
    doc.add_entity_to_layout(closed_rect(40.0, 30.0), "Layout1")
        .expect("paper rect");
    write_dxf(&doc, dir, "spaces.dxf");
}

/// Two-page PDF: a text-only cover, then a page with one closed rectangle.
fn write_two_page_pdf(dir: &Path, name: &str) {
    let page = |content: usize| {
        format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 200] /Resources << /Font << /F1 3 0 R >> >> /Contents {content} 0 R >>")
    };
    let stream = |body: &str| format!("<< /Length {} >>\nstream\n{body}\nendstream", body.len());
    let objects = [
        "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
        "<< /Type /Pages /Kids [4 0 R 6 0 R] /Count 2 >>".to_owned(),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_owned(),
        page(5),
        stream("BT /F1 10 Tf 20 20 Td (COVER PAGE) Tj ET"),
        page(7),
        stream("0 0 0 RG 1 w 30 30 80 50 re S\nBT /F1 9 Tf 35 45 Td (PAGE2_OK) Tj ET"),
    ];
    let mut pdf = String::from("%PDF-1.4\n");
    let mut xref = format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1);
    for (i, body) in objects.iter().enumerate() {
        xref.push_str(&format!("{:010} 00000 n \n", pdf.len()));
        pdf.push_str(&format!("{} 0 obj\n{body}\nendobj\n", i + 1));
    }
    let start = pdf.len();
    pdf.push_str(&format!(
        "{xref}trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{start}\n%%EOF",
        objects.len() + 1
    ));
    std::fs::write(dir.join(name), pdf).expect("write fixture pdf");
}

#[test]
fn path_dispatched_methods_decode_the_pdf_page_passed_to_open() {
    let ws = temp_ws();
    // One file per method: a scene cached by an earlier call would hide a wrong page.
    for name in ["loops.pdf", "stats.pdf", "inspect.pdf", "render.pdf"] {
        write_two_page_pdf(ws.path(), name);
    }
    let got = eval(
        ws.path(),
        r#"
        const page2 = name => cad.open(name, { layout: "Page 2" });
        const stats = page2("stats.pdf").measure();
        return {
            measure_loops: page2("loops.pdf").measure({ loops: true }).loops.length,
            measure_layout: stats.active_layout,
            measure_has_area: stats.total_net_area > 0,
            inspect_texts: page2("inspect.pdf").inspect().texts.map(t => t.text),
            render_layout: page2("render.pdf").render("page2.png").layout,
        };
        "#,
    );
    assert_eq!(
        got,
        json!({
            "measure_loops": 1,
            "measure_layout": "Page 2",
            "measure_has_area": true,
            "inspect_texts": ["PAGE2_OK"],
            "render_layout": "Page 2",
        })
    );
}

#[test]
fn path_dispatched_methods_read_the_layout_passed_to_open() {
    let ws = temp_ws();
    write_two_space_drawing(ws.path());
    let got = eval(
        ws.path(),
        r#"
        const doc = cad.open("spaces.dxf", { layout: "Layout1" });
        const stats = doc.measure();
        const loops = doc.measure({ loops: true });
        return {
            loops_method: doc.loops().map(l => Math.round(l.area)),
            measure_area: Math.round(stats.total_net_area),
            measure_loops: loops.loops.map(l => Math.round(l.area)),
            layouts: {
                measure: stats.active_layout,
                measure_loops: loops.active_layout,
                inspect: doc.inspect().active_layout,
                query: doc.query({ count_only: true }).active_layout,
                audit: doc.audit().audit.active_layout,
                render: doc.render("paper.png").layout,
                note: doc.annotate("noted.dxf", [{ x: 10, y: 10, message: "CHECK" }]).target_layout,
            },
        };
        "#,
    );
    assert_eq!(
        got["layouts"],
        json!({
            "measure": "Layout1",
            "measure_loops": "Layout1",
            "inspect": "Layout1",
            "query": "Layout1",
            "audit": "Layout1",
            "render": "Layout1",
            "note": "Layout1",
        })
    );
    assert_eq!(got["loops_method"], json!([1200]));
    assert_eq!(got["measure_loops"], got["loops_method"]);
    assert_eq!(got["measure_area"], json!(1200));
}

#[test]
fn method_options_override_open_and_auto_layout_is_unchanged() {
    let ws = temp_ws();
    write_two_space_drawing(ws.path());
    let got = eval(
        ws.path(),
        r#"
        const paper = cad.open("spaces.dxf", { layout: "Layout1" });
        const auto = cad.open("spaces.dxf");
        return {
            override_measure: Math.round(paper.measure({ layout: "Model" }).total_net_area),
            override_query: paper.query({ layout: "Model", count_only: true }).active_layout,
            null_is_unset: paper.measure({ layout: null }).active_layout,
            auto_measure: auto.measure().layout_selection_reason,
            module_measure: cad.measure("spaces.dxf").active_layout,
        };
        "#,
    );
    assert_eq!(
        got,
        json!({
            "override_measure": 10000,
            "override_query": "Model",
            "null_is_unset": "Layout1",
            "auto_measure": "measure_defaults_to_model_space",
            "module_measure": "Model",
        })
    );
}

#[test]
fn path_dispatched_methods_honour_auto_rotate_from_open() {
    let ws = temp_ws();
    let mut doc = CadDocument::new();
    let (sin, cos) = 30.0_f64.to_radians().sin_cos();
    doc.header.model_space_ucs_x_axis = Vector3::new(cos, sin, 0.0);
    for i in 0..4 {
        let x = f64::from(i) * 12.0;
        doc.add_entity(text(&format!("T{i}"), x, 0.0, 30.0, "0"))
            .expect("rotated text");
    }
    write_dxf(&doc, ws.path(), "ucs.dxf");
    let got = eval(
        ws.path(),
        r#"
        const deg = (doc, opts) => [
            doc.measure(opts).ucs_deg, doc.inspect(opts).ucs_deg, doc.audit(opts).audit.ucs_deg,
        ].map(n => Math.round(n));
        const fixed = cad.open("ucs.dxf", { auto_rotate: false });
        return {
            default_open: deg(cad.open("ucs.dxf")),
            open_auto_rotate_off: deg(fixed),
            method_override: deg(fixed, { no_rotate: false }),
        };
        "#,
    );
    assert_eq!(
        got,
        json!({
            "default_open": [30, 30, 30],
            "open_auto_rotate_off": [0, 0, 0],
            "method_override": [30, 30, 30],
        })
    );
}

#[test]
fn query_honours_include_hidden_from_open() {
    let ws = temp_ws();
    let mut doc = CadDocument::new();
    let mut frozen = Layer::new("FROZEN_NOTES");
    frozen.flags.frozen = true;
    doc.layers.add(frozen).expect("add frozen layer");
    doc.add_entity(text("VISIBLE", 0.0, 0.0, 0.0, "0"))
        .expect("visible text");
    doc.add_entity(text("HIDDEN", 50.0, 0.0, 0.0, "FROZEN_NOTES"))
        .expect("frozen text");
    write_dxf(&doc, ws.path(), "hidden.dxf");
    let got = eval(
        ws.path(),
        r#"
        const all = cad.open("hidden.dxf", { include_hidden: true });
        return {
            texts: all.texts().length,
            query: all.query({ count_only: true }).total,
            override: all.query({ count_only: true, include_hidden: false }).total,
            override_alias: all.query({ count_only: true, include_hidden_layers: false }).total,
            alias_beside_null: cad.open("hidden.dxf")
                .query({ count_only: true, include_hidden: null, include_hidden_layers: true }).total,
            default_open: cad.open("hidden.dxf").query({ count_only: true }).total,
        };
        "#,
    );
    assert_eq!(
        got,
        json!({
            "texts": 2,
            "query": 2,
            "override": 1,
            "override_alias": 1,
            "alias_beside_null": 2,
            "default_open": 1,
        })
    );
}

#[test]
fn all_layout_queries_include_hidden_rows_and_entirely_hidden_sheets_on_request() {
    let ws = bounded_cli::hermetic_tempdir();
    let mut doc = CadDocument::new();
    let mut frozen = Layer::new("FROZEN");
    frozen.flags.frozen = true;
    doc.layers.add(frozen).unwrap();
    let mut off = Layer::new("OFF");
    off.flags.off = true;
    doc.layers.add(off).unwrap();
    doc.add_entity(text("VISIBLE", 0., 100., 0., "0")).unwrap();
    doc.add_entity(text("FROZEN NOTE", 10., 50., 0., "FROZEN"))
        .unwrap();
    // There is no visible entity on this sheet to trigger a normal layout walk.
    doc.add_entity_to_layout(text("PAPER NOTE", 100., 10., 0., "OFF"), "Layout1")
        .unwrap();
    let mut invisible = text("NEVER", 100., 20., 0., "0");
    invisible.common_mut().invisible = true;
    doc.add_entity_to_layout(invisible, "Layout1").unwrap();
    write_dxf(&doc, ws.path(), "sheets.dxf");

    let got = eval(
        ws.path(),
        r#"
        const path = "sheets.dxf";
        const opts = { layout: "all", type: "TEXT", limit: 0 };
        const doc = cad.open(path, { include_hidden: true });
        const rows = q => q.entities.map(e => [e.layout, e.text, !!e.layer_hidden, !!e.layer_frozen]);
        const page = doc.query({ ...opts, offset: 1, limit: 1 });
        return {
            visible: rows(cad.query(path, opts)),
            overridden: rows(doc.query({ ...opts, include_hidden: false })),
            all: rows(doc.query(opts)),
            explicit: rows(cad.query(path, { ...opts, include_hidden_layers: true })),
            page: [page.total, page.next_offset, rows(page)],
            next: rows(doc.query({ ...opts, offset: page.next_offset })),
            bounds: rows(doc.query({ ...opts, bbox: [90, 0, 150, 30] })),
        };
        "#,
    );
    let visible = json!(["Model", "VISIBLE", false, false]);
    let frozen = json!(["Model", "FROZEN NOTE", true, true]);
    let paper = json!(["Layout1", "PAPER NOTE", true, false]);
    assert_eq!(got["visible"], json!([visible]));
    assert_eq!(got["overridden"], got["visible"]);
    assert_eq!(got["all"], json!([visible, frozen, paper]));
    assert_eq!(got["explicit"], got["all"]);
    assert_eq!(got["page"], json!([3, 2, [frozen]]));
    assert_eq!(got["next"], json!([paper]));
    assert_eq!(got["bounds"], got["next"]);

    let path = ws.path().join("sheets.dxf");
    let cli = bounded_cli::run_json(
        &[
            "query",
            bounded_cli::path_str(&path),
            "--layout",
            "all",
            "--type",
            "TEXT",
            "--include-hidden",
            "--json",
        ],
        ws.path(),
        "hidden-sheets",
    );
    assert_eq!(cli["total"], 3);
    assert_eq!(cli["layout_count"], 2);
    assert_eq!(cli["entities"][2]["layout"], "Layout1");
    assert_eq!(cli["entities"][2]["text"], "PAPER NOTE");
    assert_eq!(cli["entities"][2]["layer_hidden"], true);
}

#[test]
fn all_layout_queries_honour_hidden_layers_for_block_instances() {
    use acadrust::{entities::Insert, tables::BlockRecord};

    let ws = temp_ws();
    let mut doc = CadDocument::new();
    let mut frozen = Layer::new("FROZEN");
    frozen.flags.frozen = true;
    doc.layers.add(frozen).unwrap();
    let mut block = BlockRecord::new("TAG");
    block.handle = doc.allocate_handle();
    block.block_entity_handle = doc.allocate_handle();
    block.block_end_handle = doc.allocate_handle();
    let mut label = text("LABEL", 0., 0., 0., "0");
    label.common_mut().owner_handle = block.handle;
    doc.block_records.add(block).unwrap();
    doc.add_entity(label).unwrap();
    for (layer, x) in [("0", 10.), ("FROZEN", 50.)] {
        let mut insert = Insert::new("TAG", Vector3::new(x, 0., 0.));
        insert.common.layer = layer.to_owned();
        doc.add_entity(EntityType::Insert(Box::new(insert))).unwrap();
    }
    write_dxf(&doc, ws.path(), "blocks.dxf");
    let got = eval(
        ws.path(),
        r#"
        const doc = cad.open("blocks.dxf");
        const opts = { layout: "all", instances: true, block: "TAG" };
        return [
            doc.query(opts).total,
            doc.query({ ...opts, include_hidden: true }).total,
            doc.query({ ...opts, include_hidden_layers: true, layer: "FROZEN" }).total,
        ];
        "#,
    );
    assert_eq!(got, json!([1, 2, 1]));
}

#[test]
fn document_cursors_preserve_filtered_scene_and_raw_order() {
    let ws = temp_ws();
    let mut doc = CadDocument::new();
    doc.layers.add(Layer::new("NOTES")).expect("notes layer");
    // Deliberately write C first, then B before A on the same baseline.
    for (label, x, y, layer) in [
        ("TAG-OTHER", 10.0, 200.0, "0"),
        ("TAG-C", 10.0, 0.0, "NOTES"),
        ("TAG-B", 100.0, 100.0, "NOTES"),
        ("NOTE", 10.0, 80.0, "NOTES"),
        ("TAG-A", 10.0, 100.0, "NOTES"),
    ] {
        doc.add_entity(text(label, x, y, 0.0, layer))
            .expect("label");
    }
    write_dxf(&doc, ws.path(), "pages.dxf");
    let got = eval(
        ws.path(),
        r#"
        const doc = cad.open("pages.dxf");
        const labels = rows => rows.map(row => row.text);
        const pages = read => ({
            all: labels(read({})),
            joined: labels(read({ limit: 1 })).concat(labels(read({ offset: 1, limit: 3 }))),
            tail: labels(read({ offset: 1, limit: 0 })),
            past: read({ offset: 99, limit: 0 }).length,
        });
        const opts = { layer: "NOTES", type: "ANY_TEXT" };
        return {
            texts: pages(p => doc.texts({ layer: "NOTES", regex: "^TAG-", ...p })),
            entities: pages(p => doc.entities({ ...opts, text: "^TAG-", regex: true, ...p })),
            raw: pages(p => doc.rawEntities({ ...opts, ...p })),
            unexpanded: pages(p => doc.entities({ ...opts, expand_blocks: false, ...p })),
        };
        "#,
    );
    assert_eq!(
        got["texts"],
        json!({
            "all": ["TAG-A", "TAG-B", "TAG-C"],
            "joined": ["TAG-A", "TAG-B", "TAG-C"],
            "tail": ["TAG-B", "TAG-C"],
            "past": 0,
        })
    );
    assert_eq!(got["entities"], got["texts"]);
    assert_eq!(
        got["raw"],
        json!({
            "all": ["TAG-C", "TAG-B", "NOTE", "TAG-A"],
            "joined": ["TAG-C", "TAG-B", "NOTE", "TAG-A"],
            "tail": ["TAG-B", "NOTE", "TAG-A"],
            "past": 0,
        })
    );
    assert_eq!(got["unexpanded"], got["raw"]);
}

#[test]
fn text_pages_apply_bounds_and_wipeout_visibility_before_offset() {
    let ws = temp_ws();
    let mut doc = CadDocument::new();
    for (label, x) in [("OUTSIDE", 0.0), ("MASKED", 100.0), ("VISIBLE", 200.0)] {
        doc.add_entity(text(label, x, 0.0, 0.0, "0"))
            .expect("label");
    }
    let boundary = [
        Vector2::new(80.0, -20.0),
        Vector2::new(150.0, -20.0),
        Vector2::new(150.0, 20.0),
        Vector2::new(80.0, 20.0),
    ];
    doc.add_entity(EntityType::Wipeout(Box::new(Wipeout::polygonal(&boundary, 0.0))))
        .expect("wipeout");
    write_dxf(&doc, ws.path(), "masked.dxf");
    let got = eval(
        ws.path(),
        r#"
        const doc = cad.open("masked.dxf");
        const bbox = [70, -30, 250, 30];
        const page = opts => doc.texts({ bbox, limit: 1, ...opts }).map(row => row.text);
        return [
            page({}), page({ offset: 1 }),
            page({ include_occluded: true, bbox: "70,-30,250,30" }),
            page({ include_occluded: true, offset: 1 }),
        ];
        "#,
    );
    assert_eq!(got, json!([["VISIBLE"], [], ["MASKED"], ["VISIBLE"]]));
}

/// `$TILEMODE` is 0, so `auto` resolves to `Sheet`. Model holds two identical 400-long `BAND`
/// lines, a 100 x 100 `ROOM` square at (0, 200)-(100, 300), and inside it the room label `R1`
/// and a `TAG` insert, both at (50, 250). `Sheet` shows all of it through two viewports, at
/// 100/480 and 100/960, so each model entity is projected twice at two scales (#1333).
fn write_tilemode0_sheet(dir: &Path) {
    use acadrust::entities::{Insert, Line, Viewport};
    use acadrust::tables::BlockRecord;
    let mut doc = CadDocument::new();
    doc.header.show_model_space = false;
    for _ in 0..2 {
        let mut band = Line::from_coords(0.0, 0.0, 0.0, 400.0, 0.0, 0.0);
        band.common.layer = "BAND".to_owned();
        doc.add_entity(EntityType::Line(band)).expect("band");
    }
    let mut room = LwPolyline::from_points(vec![
        Vector2::new(0.0, 200.0),
        Vector2::new(100.0, 200.0),
        Vector2::new(100.0, 300.0),
        Vector2::new(0.0, 300.0),
    ]);
    room.close();
    room.common.layer = "ROOM".to_owned();
    doc.add_entity(EntityType::LwPolyline(room)).expect("room");
    doc.add_entity(text("R1", 50.0, 250.0, 0.0, "LABEL"))
        .expect("room label");
    let mut tag = BlockRecord::new("TAG");
    tag.handle = doc.allocate_handle();
    tag.block_entity_handle = doc.allocate_handle();
    tag.block_end_handle = doc.allocate_handle();
    let tag_handle = tag.handle;
    doc.block_records.add(tag).expect("TAG block");
    let mut mark = Line::from_coords(0.0, 0.0, 0.0, 1.0, 0.0, 0.0);
    mark.common.owner_handle = tag_handle;
    doc.add_entity(EntityType::Line(mark)).expect("TAG geometry");
    let mut tag_ref = Insert::new("TAG", Vector3::new(50.0, 250.0, 0.0));
    tag_ref.common.layer = "LABEL".to_owned();
    doc.add_entity(EntityType::Insert(Box::new(tag_ref))).expect("TAG insert");
    doc.add_layout("Sheet").expect("add Sheet");
    doc.add_entity_to_layout(text("SHEET", 10.0, 150.0, 0.0, "0"), "Sheet")
        .expect("sheet title");
    for (id, cx, view_height) in [(2_i16, 60.0, 480.0), (3, 200.0, 960.0)] {
        let mut vp = Viewport::new();
        vp.id = id;
        vp.dxf_status = Some(1);
        vp.center = Vector3::new(cx, 60.0, 0.0);
        vp.width = 100.0;
        vp.height = 100.0;
        vp.view_center = Vector3::ZERO;
        vp.view_target = Vector3::new(200.0, 150.0, 0.0);
        vp.view_direction = Vector3::UNIT_Z;
        vp.view_height = view_height;
        doc.add_entity_to_layout(EntityType::Viewport(Box::new(vp)), "Sheet")
            .expect("viewport");
    }
    write_dxf(&doc, dir, "tilemode0.dxf");
}

fn rel_row(got: &Value, key: &str) -> (f64, u64, Value, Value, Value) {
    let r = &got[key];
    (
        r["raw_len"].as_f64().unwrap_or_else(|| panic!("{key}: {r}")),
        r["raw_count"].as_u64().unwrap_or_else(|| panic!("{key}: {r}")),
        r["active_layout"].clone(),
        r["layout_selection_reason"].clone(),
        r["space"].clone(),
    )
}

#[test]
fn length_and_area_methods_pick_the_measure_layout_and_honour_method_layout() {
    let ws = temp_ws();
    write_tilemode0_sheet(ws.path());
    let got = eval(
        ws.path(),
        r#"
        const auto = cad.open("tilemode0.dxf");
        const paper = cad.open("tilemode0.dxf", { layout: "Sheet" });
        const rel = (d, o) => d.segmentRelations({ layer: "BAND", ...(o || {}) });
        const areas = (d, o) => d.loops({ layer: "ROOM", ...(o || {}) })
            .map(l => [Math.round(l.area), l.active_layout, l.space]);
        const m = auto.measure();
        const ml = auto.measure({ loops: true });
        return {
            open_layout: auto.summary().layout,
            measure: [m.active_layout, m.layout_selection_reason],
            measure_loops: [ml.active_layout, ml.loops.map(l => Math.round(l.area))],
            auto: rel(auto), auto_sheet: rel(auto, { layout: "Sheet" }),
            paper: rel(paper), paper_model: rel(paper, { layout: "Model" }),
            paper_null: rel(paper, { layout: null }),
            segs: [auto.segments({ layer: "BAND" }).length,
                   paper.segments({ layer: "BAND" }).length,
                   paper.segments({ layer: "BAND", layout: "Model" }).length],
            dups: [auto.duplicateSegments({ layer: "BAND" }).length,
                   paper.duplicateSegments({ layer: "BAND", layout: "Model" }).length],
            loops: [areas(auto), areas(auto, { layout: "Model" }), areas(paper, { layout: "Model" })],
            inside: [auto.pointInLoop(50, 250, { layer: "ROOM" }).inside,
                     auto.pointInLoop(50, 250, { layer: "ROOM", layout: "Model" }).inside,
                     paper.pointInLoop(50, 250, { layer: "ROOM", layout: "Model" }).inside],
        };
        "#,
    );
    assert_eq!(got["open_layout"], json!("Sheet"), "{got}");
    assert_eq!(got["measure"], json!(["Model", "measure_defaults_to_model_space"]));
    assert_eq!(got["measure_loops"], json!(["Model", [10000]]));
    // `auto` measures Model like `measure`: each model line once, at its true length.
    let model = (800.0, 2, json!("Model"), json!("measure_defaults_to_model_space"), json!("model"));
    let auto = rel_row(&got, "auto");
    assert!((auto.0 - model.0).abs() < 1e-9, "{got}");
    assert_eq!((auto.1, auto.2, auto.3, auto.4), (model.1, model.2, model.3, model.4));
    assert_eq!(got["auto"]["active_layout_per_tilemode"], json!("Sheet"));
    // A sheet asked for by name is measured and labelled as paper: 2 x (400 x 100/480 + 400 x 100/960).
    for key in ["auto_sheet", "paper", "paper_null"] {
        let row = rel_row(&got, key);
        assert!((row.0 - 250.0).abs() < 1e-6, "{key}: {got}");
        assert_eq!((row.1, row.2, row.3, row.4), (4, json!("Sheet"), json!("explicit_arg"), json!("paper")), "{key}");
    }
    let over = rel_row(&got, "paper_model");
    assert!((over.0 - 800.0).abs() < 1e-9, "{got}");
    assert_eq!((over.1, over.2, over.3, over.4), (2, json!("Model"), json!("explicit_arg"), json!("model")));
    assert_eq!(got["segs"], json!([2, 4, 2]));
    assert_eq!(got["dups"], json!([1, 1]));
    // `loops` and `pointInLoop` read the frame of `texts` on the handle, unlike `measure({ loops: true })`
    // above: Sheet shows the room once per viewport, each at its model area, and says so on every row;
    // (50, 250) is a Model point, so on Sheet it is outside until the call asks for Model by name.
    assert_eq!(
        got["loops"],
        json!([
            [[10000, "Sheet", "paper"], [10000, "Sheet", "paper"]],
            [[10000, "Model", "model"]],
            [[10000, "Model", "model"]]
        ])
    );
    assert_eq!(got["inside"], json!([false, true, true]));
}

/// A point read off `texts` or `inserts` must be tested by `pointInLoop`, and a `bbox` read by
/// `loops`, in the frame that method returned it in, and the result must say which frame that is.
/// Negative cases pin the other direction: a point from one frame tested in another misses.
#[test]
fn point_in_loop_and_loops_share_the_frame_of_texts_and_inserts() {
    let ws = temp_ws();
    write_tilemode0_sheet(ws.path());
    let got = eval(
        ws.path(),
        r#"
        const auto = cad.open("tilemode0.dxf");
        const paper = cad.open("tilemode0.dxf", { layout: "Sheet" });
        const model = cad.open("tilemode0.dxf", { layout: "Model" });
        const probe = (d, pts, o) => pts.map(([x, y]) => {
            const opts = { layer: "ROOM", ...(o || {}) };
            const r = d.pointInLoop(x, y, opts);
            const lp = r.loop_index === null ? null : d.loops(opts)[r.loop_index];
            const in_box = lp !== null
                && x >= lp.bbox[0] && x <= lp.bbox[2] && y >= lp.bbox[1] && y <= lp.bbox[3];
            return [r.inside, in_box, r.active_layout, r.space, r.active_layout_per_tilemode,
                    lp && lp.active_layout, lp && lp.space];
        });
        const centre = b => [(b[0] + b[2]) / 2, (b[1] + b[3]) / 2];
        const sheetTexts = auto.texts({ regex: "^R1$" }).map(t => [t.x, t.y]);
        const sheetInserts = auto.inserts({ block: "TAG" });
        const modelTexts = model.texts({ regex: "^R1$" }).map(t => [t.x, t.y]);
        const r = auto.pointInLoop(sheetTexts[0][0], sheetTexts[0][1], { layer: "ROOM" });
        return {
            summary_layout: auto.summary().layout,
            sheet_texts: sheetTexts.length,
            sheet_insert_rows: sheetInserts.map(i => [i.active_layout, i.space, typeof i.viewport_space]),
            sheet_insert_viewports: sheetInserts.map(i => i.viewport_space),
            view_reason: r.layout_selection_reason,
            loop_rows: auto.loops({ layer: "ROOM" }).map(l => [l.active_layout, l.space]),
            from_texts: probe(auto, sheetTexts),
            from_texts_sheet_handle: probe(paper, sheetTexts),
            texts_against_model: probe(auto, sheetTexts, { layout: "Model" }),
            from_insert_bbox: probe(auto, sheetInserts.map(i => centre(i.bbox))),
            insert_bbox_against_model: probe(auto, sheetInserts.map(i => centre(i.bbox)), { layout: "Model" }),
            insert_xy_on_sheet: probe(auto, sheetInserts.map(i => [i.x, i.y])),
            insert_xy_as_model: probe(auto, sheetInserts.map(i => [i.x, i.y]), { layout: "Model" }),
            model_texts_on_sheet: probe(auto, modelTexts),
            model_point_on_sheet: probe(auto, [[50, 250]]),
            from_inserts: probe(model, model.inserts({ block: "TAG" }).map(i => [i.x, i.y])),
            from_model_texts: probe(model, modelTexts),
            bbox_hits: [auto.loops({ layer: "ROOM", bbox: [150, 0, 260, 120] }).length,
                        auto.loops({ layer: "ROOM", bbox: [-10, 190, 110, 310] }).length,
                        auto.loops({ layer: "ROOM", bbox: [-10, 190, 110, 310], layout: "Model" }).length,
                        auto.loops({ layer: "ROOM", bbox: [150, 0, 260, 120], layout: "Model" }).length,
                        model.loops({ layer: "ROOM", bbox: [-10, 190, 110, 310] }).length,
                        model.loops({ layer: "ROOM", bbox: [150, 0, 260, 120], layout: "Sheet" }).length],
        };
        "#,
    );
    assert_eq!(got["summary_layout"], json!("Sheet"), "{got}");
    // One label, projected once per viewport.
    assert_eq!(got["sheet_texts"], json!(2), "{got}");
    // The sheet lists the model insert once per viewport that shows it (#1334), each row a paper
    // placement naming its own viewport.
    assert_eq!(
        got["sheet_insert_rows"],
        json!([["Sheet", "paper", "string"], ["Sheet", "paper", "string"]]),
        "{got}"
    );
    let vps: Vec<&str> = got["sheet_insert_viewports"]
        .as_array()
        .unwrap_or_else(|| panic!("{got}"))
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert_eq!(vps.len(), 2, "{got}");
    assert_ne!(vps[0], vps[1], "{got}");
    assert!(vps.iter().all(|v| v.contains(":VP")), "{got}");
    let reason = got["view_reason"].as_str().unwrap_or_else(|| panic!("{got}"));
    assert!(reason.starts_with("tilemode_0_"), "{reason}");
    // Every row names the handle's view, so a caller never reads sheet vertices as model ones.
    assert_eq!(got["loop_rows"], json!([["Sheet", "paper"], ["Sheet", "paper"]]), "{got}");
    let hit = |layout: &str, space: &str, per_tilemode: &str| {
        json!([true, true, layout, space, per_tilemode, layout, space])
    };
    let miss = |layout: &str, space: &str| json!([false, false, layout, space, "Sheet", null, null]);
    let sheet_hit = || hit("Sheet", "paper", "Sheet");
    let model_hit = || hit("Model", "model", "Sheet");
    assert_eq!(got["from_texts"], json!([sheet_hit(), sheet_hit()]));
    assert_eq!(got["from_texts_sheet_handle"], json!([sheet_hit(), sheet_hit()]));
    // The same sheet points read against Model by name miss: Model has no room there.
    assert_eq!(got["texts_against_model"], json!([miss("Model", "model"), miss("Model", "model")]));
    // An insert row's bbox is in the handle's view, so each viewport row's centre lands in the room
    // that viewport projects ...
    assert_eq!(got["from_insert_bbox"], json!([sheet_hit(), sheet_hit()]));
    assert_eq!(
        got["insert_bbox_against_model"],
        json!([miss("Model", "model"), miss("Model", "model")])
    );
    // ... while its `x`/`y` is the stored insertion point: a Model point, outside every sheet room,
    // inside the room once the call names Model.
    assert_eq!(
        got["insert_xy_on_sheet"],
        json!([miss("Sheet", "paper"), miss("Sheet", "paper")])
    );
    assert_eq!(got["insert_xy_as_model"], json!([model_hit(), model_hit()]));
    // Model points (from a Model handle or typed in) are sheet points on the Sheet handle and miss.
    assert_eq!(got["model_texts_on_sheet"], json!([miss("Sheet", "paper")]));
    assert_eq!(got["model_point_on_sheet"], json!([miss("Sheet", "paper")]));
    assert_eq!(got["from_inserts"], json!([model_hit()]));
    assert_eq!(got["from_model_texts"], json!([model_hit()]));
    // A sheet bbox around the second viewport's projection finds it on the sheet only; the model
    // extent finds nothing on the sheet and the room on Model, on either handle.
    assert_eq!(got["bbox_hits"], json!([1, 0, 1, 0, 1, 1]));
}

#[test]
fn length_methods_keep_a_paper_only_sheet_and_reject_an_unknown_layout() {
    let ws = temp_ws();
    let mut doc = CadDocument::new();
    doc.header.show_model_space = false;
    let mut line = acadrust::entities::Line::from_coords(0.0, 0.0, 0.0, 50.0, 0.0, 0.0);
    line.common.layer = "BAND".to_owned();
    doc.add_entity_to_layout(EntityType::Line(line), "Layout1")
        .expect("paper line");
    write_dxf(&doc, ws.path(), "paper_only.dxf");
    write_two_space_drawing(ws.path());
    let got = eval(
        ws.path(),
        r#"
        const r = cad.open("paper_only.dxf").segmentRelations({});
        // One handle for every call: a script may hold at most 16 open DrawingDoc handles.
        const spaces = cad.open("spaces.dxf");
        const tile1 = spaces.segmentRelations({});
        const fails = f => { try { f(); return null; } catch (e) { return String(e); } };
        const methods = ["segments", "duplicateSegments", "segmentRelations", "loops"];
        const badLayouts = [];
        for (const v of [123, true, [], {}]) {
            for (const m of methods) {
                badLayouts.push(fails(() => spaces[m]({ layout: v })));
            }
            badLayouts.push(fails(() => spaces.pointInLoop(1, 1, { layout: v })));
        }
        const nullOk = spaces.segmentRelations({ layout: null });
        const nullPil = spaces.pointInLoop(50, 50, { layout: null });
        const nullLoops = spaces.loops({ layout: null }).map(l => [Math.round(l.area), l.active_layout, l.space]);
        return {
            paper_only_len: r.raw_len,
            paper_only: [r.active_layout, r.layout_selection_reason, r.space],
            tile1: [tile1.active_layout, tile1.layout_selection_reason, tile1.space],
            null_ok: [nullOk.active_layout, nullOk.space],
            null_pil: [nullPil.inside, nullPil.active_layout, nullPil.space],
            null_loops: nullLoops,
            bad_layouts: badLayouts,
            unknown: methods.map(m => fails(() => spaces[m]({ layout: "NOPE" }))),
            unknown_pil: fails(() => spaces.pointInLoop(1, 1, { layout: "NOPE" })),
            // A rejected call leaves the handle usable.
            after: spaces.loops({}).length,
        };
        "#,
    );
    // Model is empty, so `auto` stays on the sheet as `measure` does, and says so.
    assert!((got["paper_only_len"].as_f64().unwrap() - 50.0).abs() < 1e-9, "{got}");
    assert_eq!(got["paper_only"], json!(["Layout1", "measure_fallback_empty_model", "paper"]), "{got}");
    assert_eq!(got["tile1"], json!(["Model", "measure_defaults_to_model_space", "model"]));
    assert_eq!(got["null_ok"], json!(["Model", "model"]));
    assert_eq!(got["null_pil"], json!([true, "Model", "model"]));
    assert_eq!(got["null_loops"], json!([[10000, "Model", "model"]]));
    assert_eq!(got["after"], json!(1));
    assert_eq!(got["bad_layouts"].as_array().map(Vec::len), Some(20), "{got}");
    for err in got["bad_layouts"].as_array().unwrap() {
        let msg = err.as_str().unwrap_or_else(|| panic!("non-string layout accepted: {got}"));
        assert!(msg.contains("InvalidArgs"), "{msg}");
    }
    for err in got["unknown"].as_array().unwrap().iter().chain([&got["unknown_pil"]]) {
        let msg = err.as_str().unwrap_or_else(|| panic!("unknown layout accepted: {got}"));
        assert!(msg.contains("NOPE"), "{msg}");
    }
}
