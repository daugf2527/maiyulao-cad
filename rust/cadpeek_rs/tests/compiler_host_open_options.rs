#![cfg(all(feature = "cli", feature = "agent-compiler"))]
//! `cad.open(path, { layout, auto_rotate, include_hidden })` selects the view of a `DrawingDoc`.
//! Every method must read that view, including the ones that dispatch by path (`inspect`, `query`,
//! `measure`, `audit`, `render`, `note`), unless the call passes its own option. Of those six only
//! `query` has a hidden-layer option.

use _rust_core::compiler_host::{eval_cad_script, CompilerEvalOpts};
use acadrust::{
    entities::{LwPolyline, Text},
    tables::Layer,
    types::Vector2,
    CadDocument, DxfWriter, EntityType, Vector3,
};
use serde_json::{json, Value};
use std::path::Path;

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
    EntityType::Text(t)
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
                note: doc.note("noted.dxf", [{ x: 10, y: 10, message: "CHECK" }]).target_layout,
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
