#![cfg(all(feature = "cli", feature = "agent-compiler"))]
//! Pure-geometry QTO bridge tests for `cad_eval`:
//! - `HATCH` `boundary_loops` exposed cleanly on `doc.entities()` and directly unionable by
//!   `cad.booleanPolygons("union", hatches, [])` with exact `area` and `perimeter`;
//! - `doc.segmentRelations()` separating short caps, collinear overlaps, parallel pairs,
//!   cross-layer overlaps, and `bbox` clipping, with order-independent, gap-preserving
//!   collinear deduplication (#873);
//! - `doc.viewports({ layout: "all" })` and `doc.summary().layouts` exposing PaperSpace
//!   `clip_model_bbox` and `frozen_layers_in_vp` cleanly without full loop stitching.

use _rust_core::compiler_host::{eval_cad_script, CompilerEvalOpts};
use acadrust::{
    entities::{
        hatch::{BoundaryEdge, BoundaryPath, BoundaryPathFlags, HatchPattern, HatchStyleType, PolylineEdge},
        Hatch, Line, Viewport,
    },
    types::{Vector2, Vector3},
    CadDocument, EntityType, Layer,
};
use serde_json::Value;
use std::path::Path;

pub mod support;
use support::hermetic_tempdir;

fn eval(ws: &Path, script: &str) -> Value {
    let opts = CompilerEvalOpts {
        workspace: Some(ws.to_path_buf()),
        filename: "qto_geometry.js".to_owned(),
        ..CompilerEvalOpts::default()
    };
    eval_cad_script(script, &opts).unwrap_or_else(|e| panic!("{e}\n{script}"))["result"].clone()
}

fn rect_path(x: f64, y: f64, w: f64, h: f64) -> BoundaryPath {
    let pts = vec![
        Vector2::new(x, y),
        Vector2::new(x + w, y),
        Vector2::new(x + w, y + h),
        Vector2::new(x, y + h),
    ];
    let mut path = BoundaryPath::with_flags(BoundaryPathFlags::POLYLINE);
    path.add_edge(BoundaryEdge::Polyline(PolylineEdge::new(pts, true)));
    path
}

fn make_hatch(layer: &str, paths: Vec<BoundaryPath>) -> EntityType {
    let mut h = Hatch::new();
    h.common.layer = layer.to_owned();
    h.is_solid = true;
    h.style = HatchStyleType::Normal;
    h.pattern = HatchPattern::new("SOLID");
    for p in paths {
        h.add_path(p);
    }
    EntityType::Hatch(Box::new(h))
}

#[test]
fn hatch_entities_union_perimeter_segment_relations_and_viewports_work_end_to_end() {
    let ws = hermetic_tempdir();
    let dxf = ws.path().join("qto_fixture.dxf");
    let mut doc = CadDocument::new();

    for name in ["SLAB", "BAND", "REF_BAND", "VP_FROZEN"] {
        let mut ly = Layer::new(name);
        ly.handle = doc.allocate_handle();
        doc.layers.add(ly).expect("layer");
    }

    // Stacked hatches: 2 overlapping rectangles (200x100 shifted by x+100), each with a 20x20 hole
    // Raw area = 2*(20000 - 400) = 39200; Union rect [0..300]x[0..100] minus two holes = 30000 - 800 = 29200
    // Union perimeter: outer 2*(300+100)=800 + two 20x20 holes (80 each) = 960
    doc.add_entity(make_hatch("SLAB", vec![rect_path(0.0, 0.0, 200.0, 100.0), rect_path(20.0, 20.0, 20.0, 20.0)]))
        .expect("hatch 1");
    doc.add_entity(make_hatch("SLAB", vec![rect_path(100.0, 0.0, 200.0, 100.0), rect_path(220.0, 20.0, 20.0, 20.0)]))
        .expect("hatch 2");

    // Segment network on BAND & REF_BAND
    let add_line = |doc: &mut CadDocument, layer: &str, x1: f64, y1: f64, x2: f64, y2: f64| {
        let mut l = Line::from_coords(x1, y1, 0.0, x2, y2, 0.0);
        l.common.layer = layer.to_owned();
        doc.add_entity(EntityType::Line(l)).expect("line");
    };
    add_line(&mut doc, "BAND", 0.0, 500.0, 400.0, 500.0);
    add_line(&mut doc, "BAND", 0.0, 600.0, 400.0, 600.0);
    add_line(&mut doc, "BAND", 0.0, 600.0, 400.0, 600.0); // collinear dup
    add_line(&mut doc, "BAND", 0.0, 500.0, 0.0, 600.0); // short cap 100
    add_line(&mut doc, "BAND", 400.0, 500.0, 400.0, 600.0); // short cap 100
    add_line(&mut doc, "BAND", 0.0, 900.0, 300.0, 900.0); // unpaired single line
    add_line(&mut doc, "REF_BAND", 100.0, 495.0, 400.0, 495.0); // cross-layer parallel near 500 & 600

    // PaperSpace SheetA + Viewport viewing [0..500] x [0..1000] with VP_FROZEN frozen
    doc.add_layout("SheetA").expect("add SheetA layout");
    let frozen_h = doc.layers.get("VP_FROZEN").expect("VP_FROZEN handle").handle;
    assert!(!frozen_h.is_null(), "VP_FROZEN layer must have non-null handle");
    let mut vp = Viewport::new();
    vp.common.layer = "0".to_owned();
    vp.id = 2;
    vp.center = Vector3::new(100.0, 100.0, 0.0);
    vp.width = 100.0;
    vp.height = 200.0;
    vp.view_center = Vector3::ZERO;
    vp.view_target = Vector3::new(250.0, 500.0, 0.0);
    vp.view_direction = Vector3::UNIT_Z;
    vp.view_height = 1000.0;
    vp.dxf_status = Some(1);
    vp.frozen_layers.push(frozen_h);
    doc.add_entity_to_layout(EntityType::Viewport(Box::new(vp)), "SheetA")
        .expect("add viewport to SheetA");

    acadrust::DxfWriter::new(&doc).write_to_file(&dxf).expect("write dxf");

    let got = eval(
        ws.path(),
        r#"
        const d = cad.open("qto_fixture.dxf");
        const sum = d.summary();
        const hatches = d.entities({ type: "HATCH", layer: "SLAB" });
        const merged = cad.booleanPolygons("union", hatches, []);
        const segRel = d.segmentRelations({
          layer: "BAND",
          against_layer: "REF_BAND",
          parallel_gap: [40, 150],
          max_cap_len: 120,
          against_max_gap: 150,
          bbox: [0, 400, 400, 1000],
        });
        const vps = d.viewports({ layout: "all" });
        return { sum, hatches, merged, segRel, vps };
        "#,
    );

    assert!(got["sum"]["layouts"].as_array().unwrap().len() >= 2);
    assert_eq!(got["hatches"].as_array().unwrap().len(), 2);
    assert!(got["hatches"][0]["hatch"]["boundary_loops"].is_array());
    assert!((got["merged"]["area"].as_f64().unwrap() - 29_200.0).abs() < 1e-4, "{}", got["merged"]);
    assert!((got["merged"]["perimeter"].as_f64().unwrap() - 960.0).abs() < 1e-4, "{}", got["merged"]);

    assert!((got["segRel"]["short_cap_len"].as_f64().unwrap() - 200.0).abs() < 1e-6);
    // Both 100-long caps join the y=500 and y=600 faces: genuine closing caps.
    assert!((got["segRel"]["short_cap_bridged_len"].as_f64().unwrap() - 200.0).abs() < 1e-6);
    assert_eq!(got["segRel"]["short_cap_isolated_count"].as_u64(), Some(0));
    assert!((got["segRel"]["collinear_dup_len"].as_f64().unwrap() - 400.0).abs() < 1e-6);
    assert!((got["segRel"]["paired_centerline_approx_len"].as_f64().unwrap() - 400.0).abs() < 1e-6);
    assert!((got["segRel"]["unpaired_len"].as_f64().unwrap() - 300.0).abs() < 1e-6);
    assert!((got["segRel"]["against_matched_len"].as_f64().unwrap() - 600.0).abs() < 1e-6);

    let vps = got["vps"].as_array().unwrap();
    assert_eq!(vps.len(), 1, "{vps:?}");
    assert_eq!(vps[0]["layout"], "SheetA");
    assert_eq!(vps[0]["frozen_layers_in_vp"], serde_json::json!(["VP_FROZEN"]));
    let vp_bbox = vps[0]["clip_model_bbox"].as_array().unwrap();
    assert!((vp_bbox[0].as_f64().unwrap() - 0.0).abs() < 1e-6);
    assert!((vp_bbox[2].as_f64().unwrap() - 500.0).abs() < 1e-6);
}

/// #873 regression through the real `cad_eval` surface (`new cad.Drawing()` -> DXF -> open):
/// default `segmentRelations({})` must not depend on draw order or endpoint direction, must
/// not bridge sub-tolerance gaps, and must not chain near-parallel runs transitively.
#[test]
fn segment_relations_dedup_is_order_independent_and_never_bridges_gaps() {
    let ws = hermetic_tempdir();
    let got = eval(
        ws.path(),
        r#"
        function run(path, lines) {
          const d = new cad.Drawing();
          for (const line of lines) d.line(...line);
          d.save(path);
          d.close();
          const r = cad.open(path).segmentRelations({});
          return [r.main_len, r.unique_len, r.unique_count, r.collinear_tol];
        }
        const a = [0, 0, 1000, 0], b = [0, 0, 10, 0.0005];
        const rev = (l) => [l[2], l[3], l[0], l[1]];
        const chain = [0, 0.0009, 0.0018, 0.0027, 0.0036].map((y) => [0, y, 1000, y]);
        return {
          ab: run("ab.dxf", [a, b]),
          ba: run("ba.dxf", [b, a]),
          ba_rev: run("ba_rev.dxf", [rev(b), rev(a)]),
          gap: run("gap.dxf", [[0, 0, 500, 0], [500.0009, 0, 1000, 0]]),
          chain: run("chain.dxf", chain),
          chain_shuffled: run(
            "chain_shuffled.dxf",
            [chain[3], rev(chain[0]), chain[4], chain[1], rev(chain[2])],
          ),
          dup: run("dup.dxf", [[0, 0, 600, 0], [600, 0, 0, 0], [400, 0, 1000, 0]]),
        };
        "#,
    );
    let f = |key: &str, i: usize| got[key][i].as_f64().unwrap_or_else(|| panic!("{key}: {got}"));

    // Input permutation and endpoint reversal give identical results; the short near-collinear
    // piece is absorbed into the long one (unique 1000, never 1010.0000000125).
    assert_eq!(got["ab"], got["ba"], "{got}");
    assert_eq!(got["ab"], got["ba_rev"], "{got}");
    assert!((f("ab", 1) - 1000.0).abs() < 1e-9, "{got}");
    assert_eq!(f("ab", 2), 1.0, "{got}");

    // A 0.0009 gap (< tol ~0.001) is not filled: unique == main == 999.9991.
    assert!((f("gap", 0) - 999.9991).abs() < 1e-9, "{got}");
    assert_eq!(f("gap", 1), f("gap", 0), "{got}");
    assert_eq!(f("gap", 2), 2.0, "{got}");

    // Chained runs spanning 0.0036 (> tol) keep three representatives, not one, in any order.
    assert!(f("chain", 3) >= 0.0009 && f("chain", 3) < 0.0018, "{got}");
    assert!((f("chain", 0) - 5000.0).abs() < 1e-9, "{got}");
    assert!((f("chain", 1) - 3000.0).abs() < 1e-9, "{got}");
    assert_eq!(got["chain"], got["chain_shuffled"], "{got}");

    // Real duplicates (including a reversed copy) are still removed exactly once.
    assert!((f("dup", 0) - 1800.0).abs() < 1e-9, "{got}");
    assert!((f("dup", 1) - 1000.0).abs() < 1e-9, "{got}");
    for key in ["ab", "gap", "chain", "dup"] {
        assert!(f(key, 1) <= f(key, 0), "unique_len must not exceed main_len: {key} {got}");
    }
}

/// #880: a single long line measured through a narrow `bbox` must not turn into a short cap,
/// and zone-by-zone lengths must add up to the whole-drawing length. Contrasts: a genuine
/// closing cap stays a bridged cap, a free-standing short line is flagged isolated.
#[test]
fn segment_relations_bbox_clip_keeps_long_line_out_of_short_caps() {
    let ws = hermetic_tempdir();
    let got = eval(
        ws.path(),
        r#"
        const d = new cad.Drawing();
        d.line(0, 0, 1000, 0);
        d.save("solo.dxf");
        const doc = cad.open("solo.dxf");
        const zoneA = doc.segmentRelations({ max_cap_len: 100, bbox: [0, -1, 80, 1] });
        const zoneB = doc.segmentRelations({ max_cap_len: 100, bbox: [80, -1, 1000, 1] });
        const whole = doc.segmentRelations({ max_cap_len: 100 });

        const b = new cad.Drawing();
        b.line(0, 0, 1000, 0);
        b.line(0, 50, 1000, 50);
        b.line(0, 0, 0, 50);
        b.line(1000, 0, 1000, 50);
        b.line(0, 500, 60, 500);
        b.save("band.dxf");
        const band = cad.open("band.dxf").segmentRelations({ max_cap_len: 100 });
        return { zoneA, zoneB, whole, band };
        "#,
    );
    let num = |v: &Value, k: &str| v[k].as_f64().unwrap_or_else(|| panic!("{k} missing: {v}"));
    let za = &got["zoneA"];
    assert!((num(za, "raw_len") - 80.0).abs() < 1e-6, "{za}");
    assert!(num(za, "short_cap_len").abs() < 1e-6, "{za}");
    assert!((num(za, "unique_len") - 80.0).abs() < 1e-6, "{za}");
    assert!((num(za, "clipped_src_len") - 1000.0).abs() < 1e-6, "{za}");
    assert!((num(za, "clip_short_len") - 80.0).abs() < 1e-6, "{za}");
    let zb = &got["zoneB"];
    assert!((num(zb, "unique_len") - 920.0).abs() < 1e-6, "{zb}");
    assert!(num(zb, "clip_short_len").abs() < 1e-6, "{zb}");
    let whole = &got["whole"];
    assert!((num(whole, "unique_len") - 1000.0).abs() < 1e-6, "{whole}");
    assert_eq!(whole["clipped_count"].as_u64(), Some(0), "{whole}");
    assert!((num(za, "unique_len") + num(zb, "unique_len") - num(whole, "unique_len")).abs() < 1e-6);

    let band = &got["band"];
    assert!((num(band, "short_cap_len") - 160.0).abs() < 1e-6, "{band}");
    assert!((num(band, "short_cap_bridged_len") - 100.0).abs() < 1e-6, "{band}");
    assert!((num(band, "short_cap_isolated_len") - 60.0).abs() < 1e-6, "{band}");
    assert!((num(band, "unique_len") - 2000.0).abs() < 1e-6, "{band}");
}

#[test]
fn segment_relations_against_match_ignores_partner_distance_outside_overlap() {
    // #875: the cross-layer distance must be measured inside the actual overlap, not averaged
    // over the whole reference line (which may extend far past the measured segment).
    let ws = hermetic_tempdir();
    let got = eval(
        ws.path(),
        r#"
        function probe(file, line) {
          const d = new cad.Drawing();
          d.line(0, 0, 1000, 0, { layer: "MAIN" });
          d.line(...line, { layer: "REF" });
          d.save(file);
          d.close();
          return cad.open(file).segmentRelations({
            layer: "MAIN", against_layer: "REF", against_max_gap: 20,
          }).against_matched_len;
        }
        return [
          probe("a.dxf", [0, 1, 1000, 11]),
          probe("b.dxf", [0, 1, 10000, 101]),
          probe("c.dxf", [0, 35, 2000, 5]),
          probe("d.dxf", [0, 5, 1000, 5]),
          probe("e.dxf", [10000, 101, 0, 1]),
          probe("f.dxf", [0, 25, 1000, 25]),
        ];
        "#,
    );
    let want = [1000.0, 1000.0, 0.0, 1000.0, 1000.0, 0.0];
    let arr = got.as_array().unwrap_or_else(|| panic!("{got}"));
    assert_eq!(arr.len(), want.len(), "{got}");
    for (i, (g, w)) in arr.iter().zip(want).enumerate() {
        let g = g.as_f64().unwrap_or_else(|| panic!("probe {i}: {got}"));
        assert!((g - w).abs() < 1e-6, "probe {i}: got {g}, want {w} ({got})");
    }
}
