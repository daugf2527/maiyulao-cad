#![cfg(feature = "cli")]
//! #1302: `decompile()` keeps the effective width of a classic 2D `POLYLINE`
//! (the renderer's wide view: default 40/41 inherited when a vertex sets none,
//! per-vertex `[start, end]` widths otherwise) in both the generated script and
//! the `entities` record, and counts a width it cannot write as `POLYLINE_WIDTH`,
//! in model space and inside blocks alike.

use acadrust::entities::polyline::Vertex2D;
use acadrust::entities::{Insert, LwPolyline, LwVertex, Polyline2D, VertexFlags};
use acadrust::tables::BlockRecord;
use acadrust::types::{Vector2, Vector3};
use acadrust::{CadDocument, DwgWriter, DxfReader, EntityType};
use serde_json::{json, Value};
use std::path::Path;
use std::process::Command;

fn eval(workspace: &Path, code: &str) -> Value {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_maiyulao-cad"));
    for (key, _) in std::env::vars_os() {
        let name = key.to_string_lossy();
        if name.starts_with("CADPEEK_") || name.starts_with("MAIYULAO_") {
            cmd.env_remove(key);
        }
    }
    cmd.args(["eval", "--workspace"])
        .arg(workspace)
        .args(["--code", code]);
    let output = cmd.output().expect("run CLI");
    assert!(
        output.status.success(),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let mut out: Value = serde_json::from_slice(&output.stdout).expect("JSON output");
    out["result"].take()
}

fn classic(defaults: (f64, f64), vertices: &[(f64, f64, f64, f64)]) -> Polyline2D {
    let mut p = Polyline2D::new();
    (p.start_width, p.end_width) = defaults;
    for &(x, y, sw, ew) in vertices {
        let mut v = Vertex2D::new(Vector3::new(x, y, 0.));
        (v.start_width, v.end_width) = (sw, ew);
        p.vertices.push(v);
    }
    p
}

fn lwpolyline(constant_width: f64, pts: &[(f64, f64)]) -> LwPolyline {
    let mut lp = LwPolyline::new();
    lp.constant_width = constant_width;
    for &(x, y) in pts {
        lp.vertices.push(LwVertex::new(Vector2::new(x, y)));
    }
    lp
}

/// Frame corners (`SPLINE_CONTROL`) then two fitted vertices (`SPLINE_VERTEX`): only the
/// fitted vertices are the curve, and the default width must follow them.
fn spline_framed() -> Polyline2D {
    let mut p = Polyline2D::new();
    (p.start_width, p.end_width) = (30., 30.);
    for (corner, flags) in [
        ((0., 500.), VertexFlags::SPLINE_CONTROL),
        ((30., 600.), VertexFlags::SPLINE_CONTROL),
        ((70., 600.), VertexFlags::SPLINE_CONTROL),
        ((100., 500.), VertexFlags::SPLINE_CONTROL),
        ((0., 500.), VertexFlags::SPLINE_VERTEX),
        ((50., 560.), VertexFlags::SPLINE_VERTEX),
        ((100., 500.), VertexFlags::SPLINE_VERTEX),
    ] {
        let mut v = Vertex2D::new(Vector3::new(corner.0, corner.1, 0.));
        v.flags = flags;
        (v.start_width, v.end_width) = (30., 30.);
        p.vertices.push(v);
    }
    p
}

#[test]
fn decompile_keeps_classic_polyline2d_widths_and_replays_them() {
    let td = tempfile::tempdir().unwrap();
    let ws = td.path();
    let mut doc = CadDocument::new();
    // Order is the emission order; every polyline sits on layer 0. Classic POLYLINEs follow
    // the reader's model: each vertex carries its effective width, the parent its default.
    doc.add_entity(EntityType::Polyline2D(Box::new(classic(
        (50., 50.),
        &[(0., 0., 50., 50.), (40., 0., 50., 50.), (40., 30., 50., 50.)],
    ))))
    .unwrap();
    doc.add_entity(EntityType::Polyline2D(Box::new(classic(
        (0., 0.),
        &[(0., 100., 20., 120.), (40., 100., 120., 0.), (40., 130., 0., 0.)],
    ))))
    .unwrap();
    doc.add_entity(EntityType::Polyline2D(Box::new(classic(
        (0., 0.),
        &[(0., 200., 25., 25.), (40., 200., 25., 25.), (40., 230., 25., 25.)],
    ))))
    .unwrap();
    doc.add_entity(EntityType::Polyline2D(Box::new(classic(
        (0., 0.),
        &[(0., 300., 0., 0.), (40., 300., 0., 0.), (40., 330., 0., 0.)],
    ))))
    .unwrap();
    doc.add_entity(EntityType::LwPolyline(lwpolyline(
        50.,
        &[(0., 400.), (40., 400.), (40., 430.)],
    )))
    .unwrap();
    doc.add_entity(EntityType::Polyline2D(Box::new(spline_framed()))).unwrap();
    // Consecutive duplicate vertices `polyline` merges: the widths no longer line up.
    doc.add_entity(EntityType::Polyline2D(Box::new(classic(
        (0., 0.),
        &[
            (0., 700., 10., 20.),
            (0., 700., 30., 40.),
            (40., 700., 0., 0.),
            (40., 730., 5., 5.),
        ],
    ))))
    .unwrap();
    let source = ws.join("source.dwg");
    DwgWriter::write_to_file(&source, &doc).expect("write fixture");

    let dec = eval(
        ws,
        r#"const dec = cad.open("source.dwg").decompile({ include_code: true });
return { code: dec.code, loss: dec.loss_report, entities: dec.entities };"#,
    );
    let code = dec["code"].as_str().expect("code");
    let lines: Vec<&str> = code.lines().filter(|l| l.starts_with("d.polyline(")).collect();
    assert_eq!(lines.len(), 7, "code={code}");
    assert!(lines[0].contains("width: 50 }"), "default 40/41 inherited: {}", lines[0]);
    assert!(
        lines[1].contains("widths: [[20, 120], [120, 0], [0, 0]]"),
        "vertex widths kept in order: {}",
        lines[1]
    );
    assert!(lines[2].contains("width: 25 }"), "uniform vertex widths: {}", lines[2]);
    assert!(!lines[3].contains("width"), "thin polyline keeps no width: {}", lines[3]);
    assert!(lines[4].contains("width: 50 }"), "LWPOLYLINE control: {}", lines[4]);
    assert!(
        lines[5].contains("width: 30 }") && lines[5].starts_with("d.polyline([[0, 500], [50, 560], [100, 500]]"),
        "hidden spline frame dropped before widths: {}",
        lines[5]
    );
    assert!(
        !lines[6].contains("width"),
        "widths that cannot align with the written vertices are left out: {}",
        lines[6]
    );

    let ents = dec["entities"].as_array().expect("entities");
    let polys: Vec<&Value> = ents.iter().filter(|e| e["type"] == "polyline").collect();
    assert_eq!(polys.len(), 7, "entities={}", dec["entities"]);
    assert_eq!(polys[0]["width"], json!(50));
    assert_eq!(polys[1]["widths"], json!([[20, 120], [120, 0], [0, 0]]));
    assert_eq!(polys[2]["width"], json!(25));
    assert!(polys[3].get("width").is_none() && polys[3].get("widths").is_none());
    assert_eq!(polys[4]["width"], json!(50));
    assert_eq!(polys[5]["width"], json!(30));
    assert!(polys[6].get("width").is_none() && polys[6].get("widths").is_none());

    // Only the misaligned width of the last polyline is a loss.
    assert_eq!(dec["loss"]["lossy"], json!(true), "loss={}", dec["loss"]);
    assert_eq!(dec["loss"]["skipped_by_type"]["POLYLINE_WIDTH"], json!(1), "loss={}", dec["loss"]);
    assert_eq!(dec["loss"]["skipped_count"], json!(1), "loss={}", dec["loss"]);

    let replay = format!("{code}\nd.save(\"replayed.dxf\");\nreturn true;");
    eval(ws, &replay);
    let saved = DxfReader::from_file(ws.join("replayed.dxf")).unwrap().read().unwrap();
    let saved_polys: Vec<&LwPolyline> = saved
        .entities()
        .filter_map(|e| match e {
            EntityType::LwPolyline(lp) => Some(lp),
            _ => None,
        })
        .collect();
    assert_eq!(saved_polys.len(), 7);

    let pairs = |lp: &LwPolyline| -> Vec<[f64; 2]> {
        lp.vertices.iter().map(|v| [v.start_width, v.end_width]).collect()
    };
    assert_eq!(saved_polys[0].constant_width, 50.0);
    assert_eq!(pairs(saved_polys[1]), [[20., 120.], [120., 0.], [0., 0.]]);
    assert_eq!(saved_polys[2].constant_width, 25.0);
    assert_eq!(saved_polys[3].constant_width, 0.0);
    assert_eq!(saved_polys[4].constant_width, 50.0);
    assert_eq!(saved_polys[5].constant_width, 30.0);
    assert_eq!(saved_polys[5].vertices.len(), 3, "only the fitted vertices are written");
    assert_eq!(saved_polys[6].constant_width, 0.0);
    assert!(saved_polys[6].vertices.iter().all(|v| v.start_width == 0. && v.end_width == 0.));
}

/// A wide polyline that `cad.Drawing` cannot rebuild (a tilted plane) is counted once, under
/// its own refusal, even when its widths could not be written either: no extra
/// `POLYLINE_WIDTH`, as a refused text is counted once by `emit_text_js`.
#[test]
fn decompile_counts_a_refused_wide_polyline_once() {
    let td = tempfile::tempdir().unwrap();
    let ws = td.path();
    let mut doc = CadDocument::new();
    // Repeated vertices would make the widths a loss on their own.
    let misaligned = [(0., 0., 10., 20.), (0., 0., 30., 40.), (40., 0., 5., 5.)];
    let mut tilted = classic((0., 0.), &misaligned);
    tilted.normal = Vector3::new(1., 0., 0.);
    doc.add_entity(EntityType::Polyline2D(Box::new(tilted))).unwrap();
    let mut lw = lwpolyline(0., &[(0., 0.), (0., 0.), (40., 0.)]);
    for v in &mut lw.vertices {
        (v.start_width, v.end_width) = (5., 5.);
    }
    lw.normal = Vector3::new(0., 1., 0.);
    doc.add_entity(EntityType::LwPolyline(lw)).unwrap();
    let source = ws.join("source.dwg");
    DwgWriter::write_to_file(&source, &doc).expect("write fixture");

    let dec = eval(
        ws,
        r#"const dec = cad.open("source.dwg").decompile({ include_code: true });
return { code: dec.code, loss: dec.loss_report };"#,
    );
    let loss = &dec["loss"];
    assert_eq!(
        loss["skipped_by_type"],
        json!({ "Polyline2D(tilted_ocs)": 1, "LwPolyline(tilted_ocs)": 1 }),
        "loss={loss}"
    );
    assert_eq!(loss["skipped_count"], json!(2), "loss={loss}");
    let code = dec["code"].as_str().expect("code");
    assert!(!code.contains("d.polyline("), "code={code}");
}

/// The block path (`emit_block_member`) writes and counts widths the same way as the
/// model-space path: an inherited default 40/41 and tapered vertex widths reach the
/// block body and replay, a misaligned width is one `POLYLINE_WIDTH`, and a refused
/// wide polyline is counted once under its own reason.
#[test]
fn decompile_keeps_polyline2d_widths_inside_blocks() {
    let td = tempfile::tempdir().unwrap();
    let ws = td.path();
    let mut doc = CadDocument::new();
    let mut block = BlockRecord::new("WIDE");
    block.handle = doc.allocate_handle();
    block.block_entity_handle = doc.allocate_handle();
    block.block_end_handle = doc.allocate_handle();
    let owner = block.handle;
    doc.block_records.add(block).unwrap();
    let mut tilted = classic((0., 0.), &[(0., 400., 10., 20.), (0., 400., 30., 40.), (40., 400., 5., 5.)]);
    tilted.normal = Vector3::new(1., 0., 0.);
    let members = [
        // Default 40/41 as the reader models it: each vertex carries its effective width.
        EntityType::Polyline2D(Box::new(classic((50., 50.), &[(0., 0., 50., 50.), (40., 0., 50., 50.), (40., 30., 50., 50.)]))),
        EntityType::Polyline2D(Box::new(classic(
            (0., 0.),
            &[(0., 100., 20., 120.), (40., 100., 120., 0.), (40., 130., 0., 0.)],
        ))),
        // Consecutive duplicate vertices `polyline` merges: the widths no longer line up.
        EntityType::Polyline2D(Box::new(classic(
            (0., 0.),
            &[(0., 200., 10., 20.), (0., 200., 30., 40.), (40., 200., 0., 0.), (40., 230., 5., 5.)],
        ))),
        EntityType::LwPolyline(lwpolyline(50., &[(0., 300.), (40., 300.), (40., 330.)])),
        // Refused for its plane; its misaligned widths add no second count.
        EntityType::Polyline2D(Box::new(tilted)),
    ];
    for mut member in members {
        member.common_mut().owner_handle = owner;
        doc.add_entity(member).unwrap();
    }
    doc.add_entity(EntityType::Insert(Box::new(Insert::new("WIDE", Vector3::new(1000., 0., 0.))))).unwrap();
    let source = ws.join("source.dwg");
    DwgWriter::write_to_file(&source, &doc).expect("write fixture");

    let dec = eval(
        ws,
        r#"const dec = cad.open("source.dwg").decompile({ include_code: true });
return { code: dec.code, loss: dec.loss_report };"#,
    );
    let code = dec["code"].as_str().expect("code");
    assert!(code.contains("d.block(\"WIDE\""), "code={code}");
    assert!(!code.contains("d.polyline("), "block members stay in the block: {code}");
    let lines: Vec<&str> = code.lines().map(str::trim_start).filter(|l| l.starts_with("b.polyline(")).collect();
    assert_eq!(lines.len(), 4, "code={code}");
    assert!(lines[0].contains("width: 50 }"), "default 40/41 inherited: {}", lines[0]);
    assert!(
        lines[1].contains("widths: [[20, 120], [120, 0], [0, 0]]"),
        "vertex widths kept in order: {}",
        lines[1]
    );
    assert!(!lines[2].contains("width"), "misaligned widths are left out: {}", lines[2]);
    assert!(lines[3].contains("width: 50 }"), "LWPOLYLINE control: {}", lines[3]);

    let loss = &dec["loss"];
    assert_eq!(loss["lossy"], json!(true), "loss={loss}");
    assert_eq!(
        loss["skipped_by_type"],
        json!({ "POLYLINE_WIDTH": 1, "Polyline2D(tilted_ocs)": 1 }),
        "loss={loss}"
    );
    assert_eq!(loss["skipped_count"], json!(2), "loss={loss}");

    let replay = format!("{code}\nd.save(\"replayed.dxf\");\nreturn true;");
    eval(ws, &replay);
    let saved = DxfReader::from_file(ws.join("replayed.dxf")).unwrap().read().unwrap();
    let wide = saved.block_records.get("WIDE").expect("replayed block");
    let polys: Vec<&LwPolyline> = wide
        .entity_handles
        .iter()
        .filter_map(|&h| match saved.get_entity(h) {
            Some(EntityType::LwPolyline(lp)) => Some(lp),
            _ => None,
        })
        .collect();
    assert_eq!(polys.len(), 4);
    let pairs = |lp: &LwPolyline| -> Vec<[f64; 2]> {
        lp.vertices.iter().map(|v| [v.start_width, v.end_width]).collect()
    };
    assert_eq!(polys[0].constant_width, 50.0);
    assert_eq!(pairs(polys[1]), [[20., 120.], [120., 0.], [0., 0.]]);
    assert_eq!(polys[2].constant_width, 0.0);
    assert!(polys[2].vertices.iter().all(|v| v.start_width == 0. && v.end_width == 0.));
    assert_eq!(polys[3].constant_width, 50.0);
}

/// `spline_framed` with an undefined hidden frame vertex: the renderer skips the whole
/// polyline (`checked_polyline2d_curve`), so decompile refuses it too.
fn corrupt_framed(width: f64) -> Polyline2D {
    let mut p = spline_framed();
    (p.start_width, p.end_width) = (width, width);
    for v in &mut p.vertices {
        (v.start_width, v.end_width) = (width, width);
    }
    p.vertices[1].location.y = f64::NAN;
    p
}

/// A 2D POLYLINE whose hidden spline frame is corrupt is refused once, as
/// `Polyline2D(corrupt_frame)`, through the CLI, in model space and inside a block alike:
/// no `POLYLINE_WIDTH` on top, no code line, and its `entities` record writes no width.
#[test]
fn decompile_refuses_a_corrupt_spline_frame_once() {
    let td = tempfile::tempdir().unwrap();
    let ws = td.path();

    // Model space: the corrupt polyline is wide, beside a written control.
    let mut doc = CadDocument::new();
    doc.add_entity(EntityType::Polyline2D(Box::new(corrupt_framed(30.)))).unwrap();
    doc.add_entity(EntityType::Polyline2D(Box::new(classic(
        (0., 0.),
        &[(0., 0., 25., 25.), (40., 0., 25., 25.), (40., 30., 25., 25.)],
    ))))
    .unwrap();
    DwgWriter::write_to_file(&ws.join("model.dwg"), &doc).expect("write fixture");
    let dec = eval(
        ws,
        r#"const dec = cad.open("model.dwg").decompile({ include_code: true });
return { code: dec.code, loss: dec.loss_report, entities: dec.entities };"#,
    );
    let loss = &dec["loss"];
    assert_eq!(loss["lossy"], json!(true), "loss={loss}");
    assert_eq!(loss["skipped_by_type"], json!({ "Polyline2D(corrupt_frame)": 1 }), "loss={loss}");
    assert_eq!(loss["skipped_count"], json!(1), "loss={loss}");
    let code = dec["code"].as_str().expect("code");
    let lines: Vec<&str> = code.lines().filter(|l| l.starts_with("d.polyline(")).collect();
    assert_eq!(lines.len(), 1, "only the control is written: {code}");
    assert!(lines[0].contains("width: 25 }"), "control keeps its width: {}", lines[0]);
    let polys: Vec<&Value> =
        dec["entities"].as_array().expect("entities").iter().filter(|e| e["type"] == "polyline").collect();
    assert_eq!(polys.len(), 2, "entities={}", dec["entities"]);
    assert!(
        polys[0].get("width").is_none() && polys[0].get("widths").is_none(),
        "the refused polyline's record writes no width: {}",
        polys[0]
    );
    assert_eq!(polys[1]["width"], json!(25));

    // Block path (`emit_block_member`): a thin corrupt member, beside a written control.
    let mut doc = CadDocument::new();
    let mut block = BlockRecord::new("FRAMED");
    block.handle = doc.allocate_handle();
    block.block_entity_handle = doc.allocate_handle();
    block.block_end_handle = doc.allocate_handle();
    let owner = block.handle;
    doc.block_records.add(block).unwrap();
    let members = [
        EntityType::Polyline2D(Box::new(corrupt_framed(0.))),
        EntityType::Polyline2D(Box::new(classic((0., 0.), &[(0., 0., 0., 0.), (40., 0., 0., 0.), (40., 30., 0., 0.)]))),
    ];
    for mut member in members {
        member.common_mut().owner_handle = owner;
        doc.add_entity(member).unwrap();
    }
    doc.add_entity(EntityType::Insert(Box::new(Insert::new("FRAMED", Vector3::new(1000., 0., 0.))))).unwrap();
    DwgWriter::write_to_file(&ws.join("block.dwg"), &doc).expect("write fixture");
    let dec = eval(
        ws,
        r#"const dec = cad.open("block.dwg").decompile({ include_code: true });
return { code: dec.code, loss: dec.loss_report };"#,
    );
    let loss = &dec["loss"];
    assert_eq!(loss["skipped_by_type"], json!({ "Polyline2D(corrupt_frame)": 1 }), "loss={loss}");
    assert_eq!(loss["skipped_count"], json!(1), "loss={loss}");
    let code = dec["code"].as_str().expect("code");
    let lines: Vec<&str> = code.lines().map(str::trim_start).filter(|l| l.starts_with("b.polyline(")).collect();
    assert_eq!(lines.len(), 1, "only the control is written: {code}");
}
