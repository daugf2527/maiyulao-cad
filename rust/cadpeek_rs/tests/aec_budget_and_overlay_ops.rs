#![cfg(feature = "cli")]
//! Integration tests for:
//! 1. `domains::aec_rooms` deterministic operation budgets & bounded degradation metadata
//!    (zero wall-clock cutoffs, bit-identical repeatability under tight budgets).
//! 2. `scene_ir::overlay_ops` Boolean difference decoupling (large-coordinate `1e9` precision
//!    and interior column/core subtraction).
//! 3. End-to-end CLI `audit --domain aec --json` virtual rooms & metadata reporting.

use _rust_core::domains::aec_rooms::{
    extract_virtual_rooms_from_doc, extract_virtual_rooms_from_doc_with_budget, AecRoomsBudget,
};
use acadrust::entities::{Arc, Line, LwPolyline, LwVertex, Text};
use acadrust::{CadDocument, EntityType, Vector2, Vector3};
use serde_json::Value;
use std::path::Path;
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_maiyulao-cad");

fn add_poly(doc: &mut CadDocument, pts: &[(f64, f64)], closed: bool, layer: &str) {
    let mut lp = LwPolyline::new();
    lp.common.layer = layer.to_string();
    lp.is_closed = closed;
    for &(x, y) in pts {
        lp.vertices.push(LwVertex::new(Vector2::new(x, y)));
    }
    doc.add_entity(EntityType::LwPolyline(lp)).unwrap();
}

/// Build a synthetic `cols x rows` grid of double-line-wall rooms (4000x3000 mm interior each,
/// 200 mm double-line walls, 900 mm open doorway with jamb caps & door swing arc, plus an
/// interior 500x500 mm column in every room), optionally translated by `(dx, dy)`.
fn build_multi_room_doc(cols: usize, rows: usize, dx: f64, dy: f64) -> CadDocument {
    let mut doc = CadDocument::new();
    doc.header.insertion_units = 4; // millimeters
    let pitch_x = 8000.0;
    let pitch_y = 7000.0;

    for r in 0..rows {
        for c in 0..cols {
            let ox = dx + c as f64 * pitch_x;
            let oy = dy + r as f64 * pitch_y;
            let sh = |x: f64, y: f64| (ox + x, oy + y);

            // Inner wall contour with 900mm doorway [1500..2400] on bottom edge
            add_poly(
                &mut doc,
                &[
                    sh(1500.0, 0.0),
                    sh(0.0, 0.0),
                    sh(0.0, 3000.0),
                    sh(4000.0, 3000.0),
                    sh(4000.0, 0.0),
                    sh(2400.0, 0.0),
                ],
                false,
                "WALL",
            );
            // Outer wall contour offset by 200mm
            add_poly(
                &mut doc,
                &[
                    sh(1500.0, -200.0),
                    sh(-200.0, -200.0),
                    sh(-200.0, 3200.0),
                    sh(4200.0, 3200.0),
                    sh(4200.0, -200.0),
                    sh(2400.0, -200.0),
                ],
                false,
                "WALL",
            );
            // Jamb caps
            for xj in [1500.0, 2400.0] {
                let (x0, y0) = sh(xj, -200.0);
                let (x1, y1) = sh(xj, 0.0);
                let mut ln = Line::from_coords(x0, y0, 0.0, x1, y1, 0.0);
                ln.common.layer = "WALL".to_string();
                doc.add_entity(EntityType::Line(ln)).unwrap();
            }
            // Door swing arc
            let mut arc = Arc::new();
            arc.common.layer = "DOOR".to_string();
            arc.center = Vector3::new(ox + 1500.0, oy, 0.0);
            arc.radius = 900.0;
            arc.start_angle = 0.0;
            arc.end_angle = std::f64::consts::FRAC_PI_2;
            doc.add_entity(EntityType::Arc(arc)).unwrap();
            // 500x500 mm interior column (0.25 m²)
            add_poly(
                &mut doc,
                &[
                    sh(600.0, 600.0),
                    sh(1100.0, 600.0),
                    sh(1100.0, 1100.0),
                    sh(600.0, 1100.0),
                ],
                true,
                "S-COLUMN",
            );
            // Room label
            doc.add_entity(EntityType::Text(
                Box::new(Text::with_value(
                    format!("OFFICE_{r}_{c}"),
                    Vector3::new(ox + 2200.0, oy + 1600.0, 0.0),
                )
                .with_height(180.0)),
            ))
            .unwrap();
        }
    }
    doc
}

fn concentric_columns(sizes: &[(f64, f64)]) -> CadDocument {
    let mut doc = CadDocument::new();
    doc.header.insertion_units = 4;
    let mut rectangle = |w: f64, h: f64, layer: &str, reverse: bool| {
        let (x, y) = (w / 2., h / 2.);
        let mut pts = [(-x, -y), (x, -y), (x, y), (-x, y)];
        if reverse {
            pts.reverse();
            pts.rotate_left(1);
        }
        add_poly(&mut doc, &pts, true, layer);
    };
    rectangle(4000., 3000., "WALL", false);
    rectangle(4400., 3400., "WALL", false);
    for (i, &(w, h)) in sizes.iter().enumerate() {
        rectangle(w, h, "S-COLUMN", i % 2 == 1);
    }
    doc
}

#[test]
fn island_identification_preserves_distinct_rings_and_all_coincident_owners() {
    let square = (500., 500.);
    let larger = (510., 510.);
    let wide = (1000., 250.);
    for (other, area) in [(larger, 11739900.), (wide, 11625000.), (square, 11750000.)] {
        for sizes in [[square, other], [other, square]] {
            let doc = concentric_columns(&sizes);
            let report =
                extract_virtual_rooms_from_doc(&doc, "boxes.dxf", "Model", false, None).unwrap();
            assert_eq!(report.virtual_rooms.len(), 1);
            let room = &report.virtual_rooms[0];
            assert_eq!(room.area_cad, area, "{sizes:?}");
            let ev = room.area_evidence.as_ref().unwrap();
            assert_eq!(ev.replay().polygons, room.net_polygons);
            let owners: std::collections::BTreeSet<_> = ev
                .island_sources
                .iter()
                .flat_map(|s| s.scene_rows.iter().copied())
                .collect();
            assert_eq!(owners.len(), 2);
            assert_eq!(ev.verify_island_inputs().unwrap(), 2);
            if other == square {
                assert_eq!(ev.islands.len(), 1);
                let mut modified = ev.clone();
                let id = *owners.last().unwrap();
                let second = modified.instances.iter_mut().find(|row| row["scene_row"] == id).unwrap();
                let tx = second["placement"][3].as_f64().unwrap();
                second["placement"][3] = serde_json::json!(tx + 1.);
                assert!(modified.verify_island_inputs().is_err());
            }
            assert!(ev.island_sources.iter().all(|s| s.edges.is_empty()));
            assert_eq!(ev.islands.len(), if other == square { 1 } else { 2 });
        }
    }
}

#[test]
fn only_identified_columns_and_shafts_reduce_floor_area() {
    for (layer, deducted) in [
        ("DUCT-AIR-TERMINAL", false), ("M-DUCT", false),
        ("COLOR", false), ("PRODUCT", false), ("COLLECTOR", false),
        ("S-COL", true), ("S-COLUMN1", true), ("DUCT-SHAFT", true),
    ] {
        let mut doc = concentric_columns(&[]);
        add_poly(&mut doc, &[(0., 0.), (300., 0.), (300., 300.), (0., 300.)], true, layer);
        let report = extract_virtual_rooms_from_doc(&doc, "role.dxf", "Model", false, None).unwrap();
        assert_eq!(report.virtual_rooms.len(), 1, "{layer}");
        let room = &report.virtual_rooms[0];
        assert_eq!(room.area_cad, if deducted { 11910000. } else { 12000000. }, "{layer}");
        assert_eq!(room.area_evidence.as_ref().unwrap().islands.len(), usize::from(deducted), "{layer}");
    }
}

#[test]
fn short_column_edges_survive_long_disconnected_linework() {
    let mut doc = concentric_columns(&[]);
    let mut add = |x, y, u, v| {
        let mut line = Line::from_coords(x, y, 0., u, v, 0.);
        line.common.layer = "S-COLUMN".into();
        doc.add_entity(EntityType::Line(line)).unwrap();
    };
    for i in 0..4000 {
        let x = 10000. + i as f64 * 100.;
        add(x, 0., x, 600.);
    }
    add(0., 0., 500., 0.);
    add(500., 0., 500., 500.);
    add(500., 500., 0., 500.);
    add(0., 500., 0., 0.);
    let report = extract_virtual_rooms_from_doc(&doc, "column.dxf", "Model", false, None).unwrap();
    assert_eq!(report.virtual_rooms.len(), 1, "{:?}", report.degradation);
    let room = &report.virtual_rooms[0];
    assert_eq!(room.area_cad, 11750000.);
    let ev = room.area_evidence.as_ref().unwrap();
    assert_eq!(ev.island_sources[0].scene_rows.len(), 4);
    assert_eq!(ev.instances.iter().filter(|r| r["layer"] == "S-COLUMN").count(), 4);
    assert_eq!(ev.replay().polygons, room.net_polygons);
}

#[test]
fn door_arcs_survive_without_an_enclosing_wall_graph() {
    let mut doc = CadDocument::new();
    doc.header.insertion_units = 4;
    let mut arc = Arc::new();
    arc.common.layer = "DOOR".into();
    arc.radius = 900.;
    arc.end_angle = std::f64::consts::FRAC_PI_2;
    doc.add_entity(EntityType::Arc(arc)).unwrap();
    let report = extract_virtual_rooms_from_doc(&doc, "door.dxf", "Model", false, None).unwrap();
    assert!(report.virtual_rooms.is_empty());
    assert_eq!(report.door_openings.len(), 1);
    assert_eq!(report.door_openings[0].clear_width_mm, 900.);
}

#[test]
fn door_window_sees_wide_opening_beyond_the_old_prefix() {
    let mut doc = build_multi_room_doc(1, 1, 0., 0.);
    for i in (1..=256).rev() {
        let mut arc = Arc::new();
        arc.common.layer = "DOOR".into();
        arc.center = Vector3::new(i as f64 * 10000., 0., 0.);
        arc.radius = if i == 256 { 1200. } else { 900. };
        arc.end_angle = std::f64::consts::FRAC_PI_2;
        doc.add_entity(EntityType::Arc(arc)).unwrap();
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    acadrust::DxfWriter::new(&doc).write_to_file(dir.join("doors.dxf")).unwrap();
    let all = area_cli(dir, &["measure", "doors.dxf", "--rooms", "--limit", "0"], true);
    let openings = all["door_openings"].as_array().unwrap();
    assert_eq!(openings.len(), 257);
    assert_eq!(all["rooms_meta"]["door_openings_truncated"], false);
    assert!(openings.windows(2).all(|w| w[0]["xy"][0].as_f64() < w[1]["xy"][0].as_f64()));
    assert_eq!(all["door_openings_returned"], 257);
    assert_eq!(all["door_openings_total"], 257);
    assert_eq!(all["door_openings_truncated"], false);

    let default_page = area_cli(dir, &["measure", "doors.dxf", "--rooms"], true);
    assert_eq!(default_page["door_openings"].as_array().unwrap(), &openings[..200]);
    assert_eq!(default_page["door_openings_total"], 257);
    assert_eq!(default_page["door_openings_returned"], 200);
    assert_eq!(default_page["door_openings_truncated"], true);
    let page = area_cli(dir, &["measure", "doors.dxf", "--rooms", "--limit", "5"], true);
    assert_eq!(page["door_openings"].as_array().unwrap(), &openings[..5]);
    assert_eq!(page["door_openings_total"], 257);
    assert_eq!(page["door_openings_returned"], 5);
    assert_eq!(page["door_openings_truncated"], true);
    assert_eq!(page["truncated"], false);
    assert_eq!(page["rooms"], all["rooms"]);
    // A page is pagination, not loss: collection metadata and degradation stay exactly
    // as for the unlimited request, and the retired truncation code is never emitted.
    for body in [&default_page, &page] {
        assert_eq!(body["rooms_meta"], all["rooms_meta"]);
        assert_eq!(body["rooms_meta"]["door_openings_truncated"], false);
        for key in ["degraded", "degraded_reasons", "degraded_hints"] {
            assert_eq!(body[key], all[key], "{key}");
        }
        for reasons in [&body["degraded_reasons"], &body["rooms_meta"]["degraded_reasons"]] {
            assert!(
                reasons
                    .as_array()
                    .unwrap()
                    .iter()
                    .all(|r| !r.as_str().unwrap().contains("door_openings_truncated")),
                "{reasons}"
            );
        }
    }

    let local = area_cli(
        dir,
        &["measure", "doors.dxf", "--rooms", "--limit", "1", "--bbox", "2559000,-1000,2561000,1000"],
        true,
    );
    assert_eq!(local["door_openings_total"], 1);
    assert_eq!(local["door_openings_returned"], 1);
    assert_eq!(local["door_openings_truncated"], false);
    assert_eq!(local["rooms_meta"]["door_openings_truncated"], false);
    assert_eq!(local["door_openings"], serde_json::json!([openings[256]]));
}

#[test]
fn rotated_exterior_columns_preserve_overlay_budget_for_the_straddling_column() {
    for offset in [0., 1e9] {
        let mut doc = CadDocument::new();
        doc.header.insertion_units = 4;
        // Rotate 45 degrees and scale by sqrt(2), keeping every coordinate exact.
        let p = |x: f64, y: f64| (offset + x - y, offset + x + y);
        for d in [0., 140.] {
            add_poly(
                &mut doc,
                &[p(-d, -d), p(30000. + d, -d), p(30000. + d, 6000. + d), p(-d, 6000. + d)],
                true,
                "WALL",
            );
        }
        let column = |doc: &mut CadDocument, x: f64, y: f64| {
            let mut ring = [
                p(x - 200., y - 200.), p(x + 200., y - 200.),
                p(x + 200., y + 200.), p(x - 200., y + 200.),
            ];
            if offset != 0. {
                ring.reverse();
            }
            add_poly(doc, &ring, true, "S-COLUMN");
        };
        let measure = |doc: &CadDocument| {
            let budget = AecRoomsBudget { max_overlay_work: 120, ..Default::default() };
            extract_virtual_rooms_from_doc_with_budget(doc, "oblique.dxf", "Model", false, budget)
                .unwrap()
        };
        // Half this column is inside. Try both an exterior and an interior first corner.
        column(&mut doc, 25000., 0.);
        let control = measure(&doc);
        assert!(!control.degradation.degraded, "{:?}", control.degradation);
        assert_eq!(control.virtual_rooms.len(), 1);
        assert_eq!(control.virtual_rooms[0].subtracted_islands, 1);
        assert_eq!(control.virtual_rooms[0].area_cad, 359840000.);
        // These columns all clear both wall lines, but their axis-aligned boxes
        // cross the inner wall. Charging an overlay for each exhausts the budget.
        for i in 0..32 {
            column(&mut doc, 1000. + 650. * f64::from(i), -360.);
        }
        let crowded = measure(&doc);
        assert!(!crowded.degradation.degraded, "{:?}", crowded.degradation);
        assert_eq!(crowded.virtual_rooms.len(), 1);
        assert_eq!(crowded.virtual_rooms[0].subtracted_islands, 1);
        assert_eq!(crowded.virtual_rooms[0].area_cad, control.virtual_rooms[0].area_cad);
    }
}

/// An L-shaped room rotated 45 degrees and scaled by sqrt(2), so every coordinate stays exact.
/// Its reflex corner is at local (12000, 6000); the notch beyond it is exterior.
fn oblique_l_room(offset: f64) -> (CadDocument, impl Fn(f64, f64) -> (f64, f64)) {
    let mut doc = CadDocument::new();
    doc.header.insertion_units = 4;
    let p = move |x: f64, y: f64| (offset + x - y, offset + x + y);
    for d in [0., 140.] {
        add_poly(
            &mut doc,
            &[
                p(-d, -d), p(30000. + d, -d), p(30000. + d, 6000. + d),
                p(12000. + d, 6000. + d), p(12000. + d, 18000. + d), p(-d, 18000. + d),
            ],
            true,
            "WALL",
        );
    }
    (doc, p)
}

fn add_local_column(doc: &mut CadDocument, p: &impl Fn(f64, f64) -> (f64, f64), x: f64, y: f64) {
    let ring = [p(x - 200., y - 200.), p(x + 200., y - 200.), p(x + 200., y + 200.), p(x - 200., y + 200.)];
    add_poly(doc, &ring, true, "S-COLUMN");
}

#[test]
fn concave_room_notch_columns_preserve_overlay_budget() {
    for offset in [0., 1e9] {
        let (mut doc, p) = oblique_l_room(offset);
        let measure = |doc: &CadDocument| {
            let budget = AecRoomsBudget { max_overlay_work: 120, ..Default::default() };
            extract_virtual_rooms_from_doc_with_budget(doc, "oblique_l.dxf", "Model", false, budget)
                .unwrap()
        };
        // Half this column is inside the room.
        add_local_column(&mut doc, &p, 25000., 0.);
        let control = measure(&doc);
        assert!(!control.degradation.degraded, "{:?}", control.degradation);
        assert_eq!(control.virtual_rooms.len(), 1);
        assert_eq!(control.virtual_rooms[0].subtracted_islands, 1);
        assert_eq!(control.virtual_rooms[0].area_cad, 647840000.);
        // Columns in the notch clear both walls. Other vertices of the concave room lie beyond
        // the notch walls, so only the wall the box crosses can prove that they are outside.
        for i in 0..26 {
            add_local_column(&mut doc, &p, 13500. + 650. * f64::from(i), 6360.);
        }
        for i in 0..15 {
            add_local_column(&mut doc, &p, 12360., 7500. + 650. * f64::from(i));
        }
        let crowded = measure(&doc);
        assert!(!crowded.degradation.degraded, "{:?}", crowded.degradation);
        assert_eq!(crowded.virtual_rooms.len(), 1);
        assert_eq!(crowded.virtual_rooms[0].subtracted_islands, 1);
        assert_eq!(crowded.virtual_rooms[0].area_cad, control.virtual_rooms[0].area_cad);
    }
}

#[test]
fn oblique_wall_rejection_keeps_straddling_corner_and_touching_columns_for_clipping() {
    for offset in [0., 1e9] {
        let (mut doc, p) = oblique_l_room(offset);
        // Straddling: half of each column is inside.
        add_local_column(&mut doc, &p, 25000., 0.);
        add_local_column(&mut doc, &p, 20000., 6000.);
        // At the reflex corner the box meets two walls; three quarters are inside.
        add_local_column(&mut doc, &p, 12000., 6000.);
        // Flush with the outside of a wall: it touches the room but removes no area.
        add_local_column(&mut doc, &p, 8000., -200.);
        let report = extract_virtual_rooms_from_doc(&doc, "oblique_l.dxf", "Model", false, None).unwrap();
        assert!(!report.degradation.degraded, "{:?}", report.degradation);
        assert_eq!(report.virtual_rooms.len(), 1);
        assert_eq!(report.virtual_rooms[0].subtracted_islands, 3);
        // 648e6 gross - 160000 - 160000 - 240000.
        assert_eq!(report.virtual_rooms[0].area_cad, 647440000.);
    }
}

#[test]
fn closed_islands_do_not_exhaust_the_linework_budget() {
    let mut doc = concentric_columns(&[(500., 500.)]);
    let corners = [[900., 0.], [1100., 0.], [1100., 200.], [900., 200.]];
    for i in 0..4 {
        let [x, y] = corners[i];
        let [u, v] = corners[(i + 1) % 4];
        let mut line = Line::from_coords(x, y, 0., u, v, 0.);
        line.common.layer = "S-COLUMN".into();
        doc.add_entity(EntityType::Line(line)).unwrap();
    }
    let budget = AecRoomsBudget {
        max_aux_segments: corners.len(),
        ..Default::default()
    };
    let report =
        extract_virtual_rooms_from_doc_with_budget(&doc, "boxes.dxf", "Model", false, budget)
            .unwrap();
    assert_eq!(report.virtual_rooms.len(), 1);
    assert!(!report.degradation.degraded);
    assert_eq!(report.virtual_rooms[0].area_cad, 11710000.);

    let limited = AecRoomsBudget { max_aux_segments: corners.len() - 1, ..Default::default() };
    let blocked =
        extract_virtual_rooms_from_doc_with_budget(&doc, "boxes.dxf", "Model", false, limited)
            .unwrap();
    assert!(blocked.virtual_rooms.is_empty());
    assert_eq!(blocked.virtual_rooms_total_area_m2, None);
    assert_eq!(blocked.area_m2_unavailable_reason, Some("incomplete_obstacle_graph"));
    assert!(blocked.degradation.degraded_reasons.iter()
        .any(|reason| reason.starts_with("virtual_rooms_column_segment_cap_applied(")));
}

#[test]
fn line_reprojection_rejects_stale_placement_and_native_input() {
    let doc = build_multi_room_doc(1, 1, 0., 0.);
    let rep = extract_virtual_rooms_from_doc(&doc, "grid.dxf", "Model", false, None).unwrap();
    let evidence = rep.virtual_rooms[0].area_evidence.as_ref().unwrap();
    assert!(evidence.verify_line_inputs().unwrap() > 0);
    let row = evidence.subject_sources.edges.iter().find_map(|edge| {
        let id = edge.scene_row?;
        evidence.instances.iter().position(|r| r["scene_row"] == id && r["etype"] == "LWPOLYLINE")
    }).unwrap();
    let mut changed = evidence.clone();
    let tx = changed.instances[row]["placement"][3].as_f64().unwrap();
    changed.instances[row]["placement"][3] = serde_json::json!(tx + 1.);
    assert!(changed.verify_line_inputs().is_err());
    assert_eq!(changed.replay().polygons, evidence.replay().polygons);
    let mut changed = evidence.clone();
    let point = &mut changed.instances[row]["native_geometry"]["xy_bulge"][1][0];
    *point = serde_json::json!(point.as_f64().unwrap() + 1.);
    assert!(changed.verify_line_inputs().is_err());
}

#[test]
fn bulged_column_replays_native_vertices_after_source_removal() {
    let mut doc = concentric_columns(&[]);
    let mut column = LwPolyline::new();
    column.common.layer = "S-COLUMN".into();
    column.is_closed = true;
    for (x, y) in [(0.,0.), (500.,0.), (500.,500.), (0.,500.)] {
        column.vertices.push(LwVertex::new(Vector2::new(x,y)));
    }
    column.vertices[3].bulge = 0.5;
    doc.add_entity(EntityType::LwPolyline(column)).unwrap();
    let report = extract_virtual_rooms_from_doc(&doc, "arc.dxf", "Model", false, None).unwrap();
    let mut ev = report.virtual_rooms[0].area_evidence.clone().unwrap();
    assert_eq!(ev.verify_island_inputs().unwrap(), 1);
    let row = ev.instances.iter_mut().find(|r| r["layer"] == "S-COLUMN").unwrap();
    assert_eq!(row["scene_sampling"], true);
    row["native_geometry"]["xy_bulge"][3][2] = serde_json::json!(-0.5);
    assert!(ev.verify_island_inputs().is_err());
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let input = dir.join("arc.dxf");
    acadrust::DxfWriter::new(&doc).write_to_file(&input).unwrap();
    area_cli(dir, &["measure", "arc.dxf", "--rooms", "--net-drawing", "net.dwg"], true);
    std::fs::remove_file(input).unwrap();
    let after = area_cli(dir, &["measure", "net.dwg", "--replay-areas"], true);
    assert_eq!(after["areas"][0]["island_owners_verified"], 1);
}

#[test]
fn overlapping_viewports_preserve_physical_area_and_separate_budgets() {
    use acadrust::{entities::Viewport, objects::{Layout, ObjectType}, tables::BlockRecord};
    let mut doc = build_multi_room_doc(1, 1, 0., 0.);
    let paper = "*Paper_Space";
    if doc.block_records.get(paper).is_none() {
        let mut block = BlockRecord::new(paper);
        block.handle = doc.allocate_handle();
        doc.block_records.add(block).unwrap();
    }
    let mut layout = Layout::new("Views");
    layout.handle = doc.allocate_handle();
    layout.block_record = doc.block_records.get(paper).unwrap().handle;
    doc.objects.insert(layout.handle, ObjectType::Layout(Box::new(layout)));
    for (id, denominator) in [(3, 100.), (2, 50.)] {
        let mut vp = Viewport::new();
        vp.id = id;
        vp.center = Vector3::new(100., 100., 0.);
        vp.width = 5000. / denominator;
        vp.height = 4000. / denominator;
        vp.view_height = 4000.;
        vp.view_target = Vector3::new(2000., 1500., 0.);
        vp.view_center = Vector3::ZERO;
        vp.view_direction = Vector3::UNIT_Z;
        vp.status.is_off = false;
        vp.off_screen = false;
        vp.dxf_status = Some(1);
        let handle = doc.add_entity(EntityType::Viewport(Box::new(vp))).unwrap();
        doc.block_records.get_mut("*Model_Space").unwrap().entity_handles.retain(|h| *h != handle);
        doc.block_records.get_mut(paper).unwrap().entity_handles.push(handle);
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    acadrust::DxfWriter::new(&doc).write_to_file(dir.join("scaled.dxf")).unwrap();
    let args = ["measure", "scaled.dxf", "--rooms", "--layout", "Views", "--unit", "mm"];
    let report = area_cli_threads(dir, &args, true, "1");
    assert_eq!(report, area_cli_threads(dir, &args, true, "8"));
    assert_eq!(report["rooms_count"], 2, "{report}");
    assert_eq!(report["rooms_meta"]["area_m2_unavailable_reason"], "multiple_room_spaces");
    assert_eq!(report["rooms_meta"]["space_unit_to_mm"]["Views:VP2"], 50.0);
    assert_eq!(report["rooms_meta"]["space_unit_to_mm"]["Views:VP3"], 100.0);
    assert!(report["rooms_total_area_m2"].is_null());
    let mut export = args.to_vec();
    export.extend(["--net-drawing", "scaled.dwg"]);
    area_cli(dir, &export, true);
    std::fs::remove_file(dir.join("scaled.dxf")).unwrap();
    let replay = area_cli(dir, &["measure", "scaled.dwg", "--replay-areas"], true);
    assert_eq!(replay["areas"].as_array().unwrap().len(), 2);
    for (i, scale) in [50., 100.].into_iter().enumerate() {
        let room = &report["rooms"][i];
        assert_eq!(room["space"], format!("Views:VP{}", i+2));
        assert_eq!(room["area_m2"], 11.75);
        let area = &replay["areas"][i];
        assert_eq!(area["area_evidence"]["unit_to_mm"], scale);
        assert_eq!(area["area_mm2"], 11750000.);
        assert!(area["viewport_paths_verified"].as_u64().unwrap() > 0);
    }
}

#[test]
fn viewport_instances_keep_model_identity_and_distinct_clips() {
    use acadrust::{entities::Viewport, objects::{Layout, ObjectType}, tables::BlockRecord};
    let mut doc = build_multi_room_doc(1, 1, 0., 0.);
    let first = doc.block_records.get("*Model_Space").unwrap().entity_handles[0];
    let EntityType::LwPolyline(inner) = doc.get_entity_mut(first).unwrap() else {
        panic!("expected the inner wall polyline");
    };
    inner.vertices.insert(0, LwVertex::from_coords(1500., -2000.));
    let paper = "*Paper_Space";
    if doc.block_records.get(paper).is_none() {
        let mut block = BlockRecord::new(paper);
        block.handle = doc.allocate_handle();
        doc.block_records.add(block).unwrap();
    }
    let mut layout = Layout::new("Views");
    layout.handle = doc.allocate_handle();
    layout.block_record = doc.block_records.get(paper).unwrap().handle;
    doc.objects.insert(layout.handle, ObjectType::Layout(Box::new(layout)));
    for id in [2,3] {
        let mut vp = Viewport::new();
        vp.id = id;
        vp.center = Vector3::new(8000. * f64::from(id), 4000., 0.);
        vp.width = 5000.;
        vp.height = 4000.;
        vp.view_height = 4000.;
        vp.view_target = Vector3::new(2000., 1500., 0.);
        vp.view_center = Vector3::ZERO;
        vp.view_direction = Vector3::UNIT_Z;
        vp.status.is_off = false;
        vp.off_screen = false;
        vp.dxf_status = Some(1);
        if id == 3 {
            let mut boundary = LwPolyline::new();
            boundary.is_closed = true;
            boundary.vertices = [(21500.,2000.), (26500.,2000.), (26500.,5800.),
                (26300.,6000.), (21500.,6000.)].into_iter()
                .map(|(x,y)| LwVertex::from_coords(x,y)).collect();
            let h = doc.add_entity(EntityType::LwPolyline(boundary)).unwrap();
            doc.block_records.get_mut("*Model_Space").unwrap().entity_handles.retain(|v| *v != h);
            doc.block_records.get_mut(paper).unwrap().entity_handles.push(h);
            vp.clip_boundary_handle = h;
            vp.status.non_rectangular_clipping = true;
        }
        let handle = doc.add_entity(EntityType::Viewport(Box::new(vp))).unwrap();
        doc.block_records.get_mut("*Model_Space").unwrap().entity_handles.retain(|h| *h != handle);
        doc.block_records.get_mut(paper).unwrap().entity_handles.push(handle);
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let input = dir.join("views.dxf");
    acadrust::DxfWriter::new(&doc).write_to_file(&input).unwrap();
    area_cli(dir, &["measure", "views.dxf", "--rooms", "--layout", "Views", "--unit", "mm",
        "--net-drawing", "net.dwg"], true);
    std::fs::remove_file(input).unwrap();
    let after = area_cli(dir, &["measure", "net.dwg", "--replay-areas"], true);
    let areas = after["areas"].as_array().unwrap();
    assert_eq!(areas.len(), 2);
    let mut paths = Vec::new();
    for area in areas {
        assert!(area["viewport_paths_verified"].as_u64().unwrap() > 0);
        let mut ev: _rust_core::area_evidence::RoomAreaEvidence =
            serde_json::from_value(area["area_evidence"].clone()).unwrap();
        let pos = ev.instances.iter().position(|r| {
            r["model"]["native_geometry"]["xy_bulge"][0][1] == -2000.0
                && r["viewport"]["visible_path"].as_array().unwrap().iter().any(|p| p[1] == 2000.)
        }).expect("the clipped wall fragment must reach the viewport boundary");
        let row = &ev.instances[pos];
        paths.push((row["model"]["source_ref"].clone(), row["source_ref"].clone(),
            row["viewport"]["masks"][0].as_array().unwrap().len()));
        let mut stale = ev.clone();
        let vp = &mut stale.instances[pos]["viewport"];
        for p in vp["masks"][0].as_array_mut().unwrap() {
            if p[1] == 2000. { p[1] = 2100.into(); }
        }
        assert!(stale.verify_viewport_inputs().is_err());
        let mut missing = ev.clone();
        missing.instances[pos]["viewport"].as_object_mut().unwrap().remove("masks");
        assert!(missing.verify_viewport_inputs().is_err());
        let row = ev.instances.iter_mut().find(|r| r["etype"] == "LWPOLYLINE").unwrap();
        row["viewport"]["model_to_paper"][3] = 0.into();
        assert!(ev.verify_viewport_inputs().is_err());
    }
    assert_eq!(paths[0].0, paths[1].0);
    assert_ne!(paths[0].1, paths[1].1);
    let mut sides = [paths[0].2, paths[1].2];
    sides.sort();
    assert_eq!(sides, [4,5]);
    area_cli(dir, &["measure", "net.dwg", "--replay-areas", "--evidence-pdf", "views.pdf"], true);
    area_cli(dir, &["import-pdf", "views.pdf", "-o", "copy.dwg"], true);
    for file in ["views.pdf", "copy.dwg"] {
        let replay = area_cli(dir, &["measure", file, "--replay-areas"], true);
        for (area, restored) in areas.iter().zip(replay["areas"].as_array().unwrap()) {
            assert_eq!(area["area_evidence"], restored["area_evidence"]);
            assert_eq!(area["viewport_paths_verified"], restored["viewport_paths_verified"]);
        }
        assert_eq!(replay["areas"].as_array().unwrap().len(), areas.len());
    }
}

#[test]
fn arc_wall_replays_native_radius() {
    let mut doc = CadDocument::new();
    doc.header.insertion_units = 4;
    for i in 0..4 {
        let mut arc = Arc::new();
        arc.common.layer = "WALL".into();
        arc.radius = 3000.;
        arc.start_angle = i as f64 * std::f64::consts::FRAC_PI_2;
        arc.end_angle = (i+1) as f64 * std::f64::consts::FRAC_PI_2;
        doc.add_entity(EntityType::Arc(arc)).unwrap();
    }
    let report = extract_virtual_rooms_from_doc(&doc, "arc.dxf", "Model", false, None).unwrap();
    assert_eq!(report.virtual_rooms.len(), 1);
    let mut ev = report.virtual_rooms[0].area_evidence.clone().unwrap();
    assert_eq!(ev.verify_edges().unwrap(), (0, ev.subject_sources.edges.len()));
    assert!(!ev.subject_sources.edges.is_empty());
    ev.instances[0]["native_geometry"]["radius"] = serde_json::json!(3100.);
    assert!(ev.verify_edges().is_err());
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let input = dir.join("wall.dxf");
    acadrust::DxfWriter::new(&doc).write_to_file(&input).unwrap();
    area_cli(dir, &["measure", "wall.dxf", "--rooms", "--net-drawing", "net.dwg"], true);
    std::fs::remove_file(input).unwrap();
    let after = area_cli(dir, &["measure", "net.dwg", "--replay-areas"], true);
    let room = &after["areas"][0];
    assert_eq!(room["sampled_edges_verified"], room["area_evidence"]["subject_sources"]["edges"].as_array().unwrap().len());
    assert_eq!(room["net_polygons"], serde_json::json!(report.virtual_rooms[0].net_polygons));
}

#[test]
fn strip_replay_requires_the_original_axis_intervals() {
    use _rust_core::area_evidence::{GeneratedBoundary, RingSources, StripGeometry};
    let doc = build_multi_room_doc(1, 1, 0., 0.);
    let rep = extract_virtual_rooms_from_doc(&doc, "grid.dxf", "Model", false, None).unwrap();
    let mut evidence = rep.virtual_rooms[0].area_evidence.clone().unwrap();
    let index = evidence.wall_strips.len();
    evidence.wall_strips.push(vec![[1.,2.], [5.,2.], [5.,4.], [1.,4.]]);
    evidence.wall_sources.push(RingSources {
        generated: Some(GeneratedBoundary::VirtualBridge),
        strip: Some(Box::new(StripGeometry {
            u: [1., 0.], n: [0., 1.], t_min: 1., t_max: 5., n_min: 2., n_max: 4.,
        })),
        ..Default::default()
    });
    assert_eq!(evidence.verify_strip_inputs().unwrap(), index + 1);
    evidence.wall_sources[index].strip.as_mut().unwrap().t_max = 6.;
    assert!(evidence.verify_strip_inputs().is_err());
    evidence.wall_sources[index].strip = None;
    assert!(evidence.verify_strip_inputs().is_err());
}

#[test]
fn default_budget_extracts_all_rooms_accurately_including_large_origin() {
    for offset in [0.0, 1e7] {
        let doc = build_multi_room_doc(2, 2, offset, offset);
        let rep = extract_virtual_rooms_from_doc(&doc, "grid.dxf", "Model", false, None)
            .expect("extract rooms");
        assert!(!rep.degradation.degraded, "unexpected degradation: {:?}", rep.degradation);
        assert_eq!(rep.virtual_rooms.len(), 4, "offset={offset} rooms={:?}", rep.virtual_rooms);
        for room in &rep.virtual_rooms {
            assert_eq!(room.subtracted_islands, 1);
            let evidence = room.area_evidence.as_ref().unwrap();
            let replay = evidence.replay();
            assert_eq!(replay.polygons, room.net_polygons);
            assert_eq!((replay.area * 100.).round() / 100., room.area_cad);
            assert_eq!(room.holes, room.net_polygons[0].holes);
            assert_eq!(room.vertices, room.net_polygons[0].exterior);
            assert!(!evidence.instances.is_empty());
            assert_eq!(evidence.children.len(), evidence.child_sources.len());
            assert_eq!(evidence.wall_strips.len(), evidence.wall_sources.len());
            assert_eq!(evidence.islands.len(), evidence.island_sources.len());
            for i in 0..evidence.subject.len() {
                assert!(evidence.subject_sources.edges.iter().any(|e| e.edge == i));
            }
            assert!(evidence.subject_sources.edges.iter().any(|e| e.virtual_bridge));
            for edge in &evidence.subject_sources.edges {
                if let Some(row) = edge.scene_row {
                    assert!(evidence.instances.iter().any(|e| e["scene_row"] == row));
                }
            }
            assert!(room.virtual_bridges_used >= 1);
            // 4m x 3m - 0.5m x 0.5m = 11.75 m²
            let area = room.area_m2.expect("area_m2");
            assert!(
                (area - 11.75).abs() < 0.05,
                "offset={offset} room={:?} expected ~11.75 m²",
                room
            );
        }
        let total = rep.virtual_rooms_total_area_m2.expect("total_m2");
        assert!((total - 47.0).abs() < 0.15, "offset={offset} total={total}");
    }
}

#[test]
fn deterministic_budgets_trigger_structured_degradation_and_are_repeatable() {
    let doc = build_multi_room_doc(3, 2, 0.0, 0.0);

    // 1. Candidate segment cap
    let b_seg = AecRoomsBudget {
        max_cand_segments: 12,
        ..Default::default()
    };
    let r_seg1 =
        extract_virtual_rooms_from_doc_with_budget(&doc, "grid.dxf", "Model", false, b_seg)
            .expect("seg cap 1");
    let r_seg2 =
        extract_virtual_rooms_from_doc_with_budget(&doc, "grid.dxf", "Model", false, b_seg)
            .expect("seg cap 2");
    assert!(r_seg1.degradation.degraded);
    assert!(
        r_seg1
            .degradation
            .degraded_reasons
            .iter()
            .any(|s| s.starts_with("virtual_rooms_segment_cap_applied(")),
        "reasons={:?}",
        r_seg1.degradation.degraded_reasons
    );
    assert_eq!(
        serde_json::to_string(&r_seg1).expect("ser1"),
        serde_json::to_string(&r_seg2).expect("ser2"),
        "budgeted output must be bit-for-bit deterministic"
    );

    // 2. Step 1 pair-check budget
    let b_s1 = AecRoomsBudget {
        max_step1_checks: 8,
        ..Default::default()
    };
    let r_s1 =
        extract_virtual_rooms_from_doc_with_budget(&doc, "grid.dxf", "Model", false, b_s1)
            .expect("step1 cap");
    assert!(r_s1.degradation.degraded);
    assert!(
        r_s1.degradation
            .degraded_reasons
            .iter()
            .any(|s| s.starts_with("virtual_rooms_step1_budget_exceeded(")),
        "reasons={:?}",
        r_s1.degradation.degraded_reasons
    );

    // 3. Step 2 operation budget
    let b_s2 = AecRoomsBudget {
        max_step2_ops: 5,
        ..Default::default()
    };
    let r_s2 =
        extract_virtual_rooms_from_doc_with_budget(&doc, "grid.dxf", "Model", false, b_s2)
            .expect("step2 cap");
    assert!(r_s2.degradation.degraded);
    assert!(
        r_s2.degradation
            .degraded_reasons
            .iter()
            .any(|s| s.starts_with("virtual_rooms_step2_budget_exceeded(")),
        "reasons={:?}",
        r_s2.degradation.degraded_reasons
    );

    // 4. Candidate face cap
    let b_faces = AecRoomsBudget {
        max_candidate_faces: 2,
        ..Default::default()
    };
    let r_faces =
        extract_virtual_rooms_from_doc_with_budget(&doc, "grid.dxf", "Model", false, b_faces)
            .expect("face cap");
    assert!(r_faces.degradation.degraded);
    assert!(
        r_faces
            .degradation
            .degraded_reasons
            .iter()
            .any(|s| s.starts_with("virtual_rooms_candidate_face_cap_applied(")),
        "reasons={:?}",
        r_faces.degradation.degraded_reasons
    );
    assert!(r_faces.virtual_rooms.len() <= 2);

    // 5. Per-face clip cap (prevents giant mega-faces from stalling FloatOverlay).
    // Exterior tangent wall strips are pruned by `has_strict_interior_overlap`, so each
    // 1-column room only needs 1 true interior clip; `max_clips_per_face: 0` verifies the cap.
    let b_clips = AecRoomsBudget {
        max_clips_per_face: 0,
        ..Default::default()
    };
    let r_clips =
        extract_virtual_rooms_from_doc_with_budget(&doc, "grid.dxf", "Model", false, b_clips)
            .expect("clip cap");
    assert!(r_clips.degradation.degraded);
    assert!(
        r_clips
            .degradation
            .degraded_reasons
            .iter()
            .any(|s| s.starts_with("virtual_rooms_face_clip_cap_skipped(")),
        "reasons={:?}",
        r_clips.degradation.degraded_reasons
    );
    // Over-clip faces are skipped cleanly rather than emitted as bogus unsubtracted rooms.
    assert!(r_clips.virtual_rooms.is_empty());

    // 6. Total overlay work budget (with exterior tangent strips pruned, each 1-column room
    // costs only ~3 work units, so a budget of 8 stops mid-way through the 6 rooms).
    let b_ov = AecRoomsBudget {
        max_overlay_work: 8,
        ..Default::default()
    };
    let r_ov =
        extract_virtual_rooms_from_doc_with_budget(&doc, "grid.dxf", "Model", false, b_ov)
            .expect("overlay cap");
    assert!(r_ov.degradation.degraded);
    assert!(
        r_ov.degradation
            .degraded_reasons
            .iter()
            .any(|s| s.starts_with("virtual_rooms_overlay_budget_exceeded(")),
        "reasons={:?}",
        r_ov.degradation.degraded_reasons
    );
    assert!(r_ov.virtual_rooms.len() < 6);
}

#[test]
fn cli_audit_domain_aec_emits_virtual_rooms_and_meta() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    std::fs::create_dir(tmp.path().join(".git")).expect("git boundary");
    let dxf_path = tmp.path().join("synthetic_room.dxf");
    let doc = build_multi_room_doc(1, 1, 0.0, 0.0);
    acadrust::DxfWriter::new(&doc)
        .write_to_file(&dxf_path)
        .expect("write dxf");

    let mut cmd = Command::new(BIN);
    for (k, _) in std::env::vars_os() {
        let ks = k.to_string_lossy();
        if ks.starts_with("CADPEEK_") || ks.starts_with("MAIYULAO_") {
            cmd.env_remove(&k);
        }
    }
    let out = cmd
        .args([
            "audit",
            Path::new(&dxf_path).to_str().expect("utf8 path"),
            "--domain",
            "aec",
            "--json",
        ])
        .output()
        .expect("run maiyulao-cad audit --domain aec");
    assert!(
        out.status.success(),
        "audit failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let json: Value = serde_json::from_slice(&out.stdout).expect("valid json");
    assert_eq!(json["ok"], true);
    let aec = &json["aec"];
    assert_eq!(aec["virtual_rooms_count"], 1, "aec={aec}");
    assert_eq!(aec["virtual_rooms_meta"]["degraded"], false, "aec={aec}");
    let total = aec["virtual_rooms_total_area_m2"]
        .as_f64()
        .expect("total area");
    assert!((total - 11.75).abs() < 0.05, "total={total}");
}

#[test]
fn cli_audit_domain_aec_marks_layer_filter_not_applied_to_cross_check() {
    // Schedule cross-check plan occurrences carry no layer, so --layer was silently ignored
    // for them; the report now says that the layer filter was not applied.
    let tmp = tempfile::TempDir::new().expect("tempdir");
    std::fs::create_dir(tmp.path().join(".git")).expect("git boundary");
    let dxf_path = tmp.path().join("synthetic_room_layer.dxf");
    let doc = build_multi_room_doc(1, 1, 0.0, 0.0);
    acadrust::DxfWriter::new(&doc)
        .write_to_file(&dxf_path)
        .expect("write dxf");
    let file = Path::new(&dxf_path).to_str().expect("utf8 path");
    let audit = |extra: &[&str]| -> Value {
        let mut cmd = Command::new(BIN);
        for (k, _) in std::env::vars_os() {
            let ks = k.to_string_lossy();
            if ks.starts_with("CADPEEK_") || ks.starts_with("MAIYULAO_") {
                cmd.env_remove(&k);
            }
        }
        let out = cmd
            .args(["audit", file, "--domain", "aec", "--json"])
            .args(extra)
            .output()
            .expect("run maiyulao-cad audit --domain aec");
        assert!(
            out.status.success(),
            "audit failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).expect("valid json")
    };
    let filtered = audit(&["--layer", "WALL"]);
    let cross_check = &filtered["aec"]["cross_check"];
    assert!(cross_check.is_object(), "aec={}", filtered["aec"]);
    assert_eq!(cross_check["filter_not_applied"], serde_json::json!(["layer"]));
    let plain = audit(&[]);
    assert!(plain["aec"]["cross_check"].get("filter_not_applied").is_none());
}

#[test]
fn cli_measure_rooms_survives_domain_lexicon_ablation() {
    // Governance invariant (`docs/heuristic_governance.md`):
    // With `MAIYULAO_DISABLE_DOMAIN_LEXICONS=1` (0 domain keywords), pure-geometry wall
    // clustering, gridline overhang exclusion, fixture-block exclusion, and SI-unit structural
    // schedule parsing must preserve T3A-04 (28.0 m²), T3A-05 (48.0 m²), and canteen.dwg
    // (>= 75% within 5%, drop <= 10pp from lexicon-enabled mode).
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("repo root");

    let run_ablated = |rel: &str| -> Value {
        let path = root.join(rel);
        let mut cmd = Command::new(BIN);
        for (k, _) in std::env::vars_os() {
            let ks = k.to_string_lossy();
            if ks.starts_with("CADPEEK_") || ks.starts_with("MAIYULAO_") {
                cmd.env_remove(&k);
            }
        }
        cmd.env("MAIYULAO_DISABLE_DOMAIN_LEXICONS", "1");
        let out = cmd
            .args([
                "measure",
                path.to_str().expect("utf8 path"),
                "--rooms",
                "--no-vertices",
                "--json",
            ])
            .output()
            .expect("run measure --rooms ablated");
        assert!(
            out.status.success(),
            "measure --rooms failed on {rel}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).expect("valid json")
    };

    // 1. T3A-04: open 900mm doorway + 45-deg chamfer + 0.50mm vs 0.13mm lineweight split
    let j04 = run_ablated("tests/fixtures/takeoff_bench/04_open_doorway_diagonal_room.dxf");
    let a04 = j04["rooms_total_area_m2"].as_f64().expect("T3A-04 area");
    assert!((a04 - 28.0).abs() < 0.05, "T3A-04 ablated={a04}, json={j04}");
    assert!(
        !j04["rooms"][0]["source_handles"]
            .as_array()
            .expect("source_handles")
            .is_empty(),
        "evidence chain source_handles must be populated"
    );

    // 2. T3A-05: Axes overhanging gridlines + CHAIR_STD repeated blocks + schedule table excluded
    //    AND zero-lexicon structural capacity audit (`12` declared vs `10` actual = `-2`)!
    let j05 = run_ablated("tests/fixtures/takeoff_bench/05_axes_seam_and_schedule.dxf");
    let a05 = j05["rooms_total_area_m2"].as_f64().expect("T3A-05 area");
    assert!((a05 - 48.0).abs() < 0.05, "T3A-05 ablated={a05}, json={j05}");
    let cap05 = &j05["room_reconciliation"]["capacity_checks"][0];
    assert_eq!(cap05["declared_seats"], 12, "T3A-05 ablated cap={cap05}");
    assert_eq!(cap05["actual_blocks"], 10, "T3A-05 ablated cap={cap05}");
    assert_eq!(cap05["diff"], -2, "T3A-05 ablated cap={cap05}");

    // 3. T3A-03: 100% Layer-0 exploded wall-touching symbols + legend exclusion with 0 lexicons
    {
        let path03 = root.join("tests/fixtures/takeoff_bench/03_layer0_exploded_symbols.dxf");
        let mut cmd = Command::new(BIN);
        for (k, _) in std::env::vars_os() {
            let ks = k.to_string_lossy();
            if ks.starts_with("CADPEEK_") || ks.starts_with("MAIYULAO_") {
                cmd.env_remove(&k);
            }
        }
        cmd.env("MAIYULAO_DISABLE_DOMAIN_LEXICONS", "1");
        let out = cmd
            .args([
                "measure",
                path03.to_str().expect("utf8 path"),
                "--symbols",
                "--json",
            ])
            .output()
            .expect("run measure --symbols ablated");
        assert!(out.status.success(), "measure --symbols failed");
        let j03: Value = serde_json::from_slice(&out.stdout).expect("valid json");
        assert_eq!(j03["legend_tables_found"], 1, "j03={j03}");
        assert_eq!(j03["total_field_instances"], 10, "j03={j03}");
        assert_eq!(j03["total_legend_excluded"], 2, "j03={j03}");
    }

    // 4. Real-world canteen.dwg: 36/36 matched & >= 31/36 (86%+) within 5% with 0 lexicons
    let canteen_rel = "tests/fixtures/public_dwgs/canteen.dwg";
    if root.join(canteen_rel).is_file() {
        let jc = run_ablated(canteen_rel);
        let rec = &jc["room_reconciliation"];
        assert_eq!(rec["scheduled_rooms_total"], 36, "rec={rec}");
        assert_eq!(rec["rooms_matched"], 36, "rec={rec}");
        let within5 = rec["rooms_within_5_pct"].as_u64().expect("within_5");
        assert!(
            within5 >= 31,
            "canteen.dwg ablated within_5_pct={within5}/36 fell below 86% zero-drop regression bar"
        );
    }
}

#[test]
fn hatch_instances_retain_their_object_plane_and_placement() {
    use _rust_core::scene_ir::{build_normalized_scene_with_opts, source::instance_evidence};
    use acadrust::entities::{BoundaryEdge, BoundaryPath, Hatch, LineEdge};
    let mut doc = CadDocument::new();
    let mut hatch = Hatch::solid().with_elevation(17.);
    let mut path = BoundaryPath::external();
    for points in [(0.,0.), (9.,0.), (9.,6.), (0.,6.), (0.,0.)].windows(2) {
        path.add_edge(BoundaryEdge::Line(LineEdge {
            start: Vector2::new(points[0].0, points[0].1),
            end: Vector2::new(points[1].0, points[1].1),
        }));
    }
    hatch.add_path(path);
    doc.add_entity(EntityType::Hatch(hatch.into())).unwrap();
    let scene = build_normalized_scene_with_opts(&doc, None, "Model", false, &[]).unwrap();
    let row = instance_evidence(&scene, 0).unwrap();
    assert_eq!(row["etype"], "HATCH");
    assert_eq!(row["hatch_plane"]["elevation"], 17.);
    assert_eq!(row["hatch_plane"]["normal"], serde_json::json!([0.,0.,1.]));
    assert_eq!(row["placement"].as_array().unwrap().len(), 16);
    let mut row = row;
    let handle = acadrust::Handle::new(scene.entities[0].handle);
    row["hatch_boundary"] =
        _rust_core::scene_ir::source::hatch_boundary(doc.get_entity(handle).unwrap()).unwrap();
    let rooms = build_multi_room_doc(1, 1, 0., 0.);
    let report = extract_virtual_rooms_from_doc(&rooms, "grid.dxf", "Model", false, None).unwrap();
    let mut evidence = report.virtual_rooms[0].area_evidence.clone().unwrap();
    evidence.instances = vec![row];
    evidence.child_sources.clear();
    evidence.island_sources.clear();
    evidence.wall_sources.clear();
    evidence.subject_sources.scene_rows = [0].into_iter().collect();
    evidence.subject_sources.edges.truncate(1);
    let edge = &mut evidence.subject_sources.edges[0];
    edge.scene_row = Some(0);
    edge.input = [[9., 0.], [0., 0.]];
    assert_eq!(evidence.verify_line_inputs().unwrap(), 1);
    evidence.instances[0]["hatch_boundary"]["paths"][0]["edges"][0]["end"][0] = 10.into();
    assert!(evidence.verify_line_inputs().is_err());
}

#[test]
fn split_room_with_overlapping_deductions_round_trips_every_component() {
    use _rust_core::scene_ir::polygon_difference_components;
    let rect = |a, b, c, d| [[a, b], [c, b], [c, d], [a, d]];
    let outer = rect(0., 0., 20., 10.);
    let wall = rect(8., -1., 10., 11.);
    let column = rect(1., 1., 4., 4.);
    let overlap = rect(2., 2., 5., 5.);
    let net = polygon_difference_components(&outer, &[&wall, &column, &overlap], [0., 0.]);
    assert_eq!(net.polygons.len(), 2);
    assert_eq!(net.polygons.iter().map(|p| p.holes.len()).sum::<usize>(), 1);
    // 200 minus a strip of 20 and a union of 9 + 9 - 4.
    assert_eq!((net.area * 100.).round(), 16600.);
    let entities: Vec<_> = net.polygons.iter().map(|p| {
        let mut hatch = serde_json::to_value(p).unwrap();
        hatch["type"] = "hatch".into();
        hatch["layer"] = "0".into();
        hatch["pattern"] = "SOLID".into();
        hatch
    }).collect();
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("net.dwg");
    let file = path.to_str().unwrap();
    let spec = serde_json::json!({"units": "mm", "entities": entities});
    _rust_core::drawing::create(&spec, file).unwrap();
    let saved = _rust_core::stats_impl(file, "Model", false, None, None).unwrap();
    assert_eq!((saved.hatch_area * 100.).round(), (net.area * 100.).round());
    let out = Command::new(BIN).args(["diff", file, file, "--json"]).output().unwrap();
    assert!(out.status.success());
    let diff: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(diff["unchanged"], 2);
    assert_eq!(diff["total_changes"], 0);
}

#[test]
fn room_hatches_bind_components_to_verified_output_handles() {
    let doc = build_multi_room_doc(1, 1, 0., 0.);
    let rep = extract_virtual_rooms_from_doc(&doc, "grid.dxf", "Model", false, None).unwrap();
    let room = &rep.virtual_rooms[0];
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("room.dwg");
    let spec = serde_json::json!({"units":"mm", "entities":room.hatch_entities("0")});
    let result = _rust_core::drawing::create(&spec, path.to_str().unwrap()).unwrap();
    assert_eq!(result["readback_verified"], true);
    assert!(result["snapshot_version"].is_string());
    let entities = result["entities"].as_array().unwrap();
    assert_eq!(entities.len(), room.net_polygons.len());
    for (i, entity) in entities.iter().enumerate() {
        assert_eq!(entity["id"], format!("room_{}_part_{i}", room.id));
        assert!(entity["handle_hex"].is_string());
    }
}

#[test]
fn noded_edges_keep_original_indices_and_coincident_sources() {
    let segments = [
        ([0., 0.], [0., 0.], false),
        ([0., 0.], [8., 0.], false),
        ([8., 0.], [8., 4.], false),
        ([8., 4.], [0., 4.], false),
        ([0., 4.], [0., 0.], false),
        ([4., 0.], [4., 4.], true),
        ([8., 0.], [0., 0.], false),
    ];
    let (faces, abort) = _rust_core::scene_ir::extract_tagged_faces_with_sources(&segments, 0., 0.);
    assert_eq!(abort, None);
    assert_eq!(faces.len(), 2);
    for f in faces {
        assert_eq!(f.tagged_edge_count, 1);
        let input = |id| f.contributors.iter().find(|c| c.1 == id).unwrap();
        assert_eq!(input(1).0, input(6).0);
        assert!((input(1).2[1] - input(1).2[0] - 0.5).abs() <= f64::EPSILON);
        assert!((input(6).2[1] - input(6).2[0] + 0.5).abs() <= f64::EPSILON);
    }
}

#[test]
fn window_around_room_sample_does_not_count_the_whole_room() {
    let doc = build_multi_room_doc(1, 1, 0., 0.);
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("rooms.dxf");
    acadrust::DxfWriter::new(&doc).write_to_file(&path).unwrap();
    let measure = |bbox: &str| {
        let out = Command::new(BIN).arg("measure").arg(&path)
            .args(["--rooms", "--bbox", bbox, "--json"]).output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        serde_json::from_slice::<Value>(&out.stdout).unwrap()
    };
    let full = measure("-1000,-1000,5000,4000");
    let center = &full["rooms"][0]["centroid"];
    let (x, y) = (center[0].as_f64().unwrap(), center[1].as_f64().unwrap());
    let selected = measure(&format!("{},{},{},{}", x-1., y-1., x+1., y+1.));
    assert_eq!(selected["rooms"], serde_json::json!([]));
    assert!(selected["rooms_total_area_m2"].is_null());
}

fn area_cli(dir: &Path, args: &[&str], success: bool) -> Value {
    area_cli_threads(dir, args, success, "2")
}

fn area_cli_threads(dir: &Path, args: &[&str], success: bool, threads: &str) -> Value {
    let out = Command::new(BIN)
        .current_dir(dir)
        .env("RAYON_NUM_THREADS", threads)
        .args(args)
        .arg("--json")
        .output()
        .unwrap();
    assert_eq!(
        out.status.success(),
        success,
        "{args:?}: {} {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).unwrap()
}

#[test]
fn sparse_columns_exceed_legacy_count_and_replay_as_holes() {
    let mut doc = CadDocument::new();
    doc.header.insertion_units = 4;
    for d in [0., 200.] {
        let (x, y) = (16000. + d, 11000. + d);
        add_poly(&mut doc, &[(-d, -d), (x, -d), (x, y), (-d, y)], true, "WALL");
    }
    for i in 1..=15 {
        for j in 1..=10 {
            let (x, y) = (1000. * i as f64, 1000. * j as f64);
            add_poly(
                &mut doc,
                &[(x, y), (x + 500., y), (x + 500., y + 500.), (x, y + 500.)],
                true,
                "S-COLUMN",
            );
        }
    }
    let report = extract_virtual_rooms_from_doc(&doc, "hall.dxf", "Model", false, None).unwrap();
    assert!(!report.degradation.degraded, "{:?}", report.degradation);
    assert_eq!(report.virtual_rooms.len(), 1);
    let room = &report.virtual_rooms[0];
    assert_eq!(room.area_m2, Some(176. - 150. * 0.25));
    assert_eq!(room.net_polygons[0].holes.len(), 150);
    let evidence = room.area_evidence.as_ref().unwrap();
    assert_eq!(evidence.island_sources.len(), 150);
    assert_eq!(evidence.replay().polygons, room.net_polygons);
    let budget = AecRoomsBudget { max_overlay_work: 300, ..Default::default() };
    let limited = extract_virtual_rooms_from_doc_with_budget(&doc, "hall.dxf", "Model", false, budget).unwrap();
    assert!(limited.degradation.degraded);
    assert!(limited.virtual_rooms.is_empty());
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    acadrust::DxfWriter::new(&doc).write_to_file(dir.join("hall.dxf")).unwrap();
    let measure = ["measure", "hall.dxf", "--rooms"];
    let one = area_cli_threads(dir, &measure, true, "1");
    assert_eq!(one, area_cli_threads(dir, &measure, true, "8"));
    assert_self_diff(dir, "hall.dxf");
    area_cli(dir, &["measure", "hall.dxf", "--rooms", "--net-drawing", "hall.dwg"], true);
    assert_self_diff(dir, "hall.dwg");
    let replay = area_cli(dir, &["measure", "hall.dwg", "--replay-areas"], true);
    assert_eq!(replay["areas"][0]["net_polygons"], serde_json::json!(room.net_polygons));
    assert_eq!(replay["areas"][0]["area_mm2"].as_f64(), Some(138_500_000.0));
    assert_eq!(replay["areas"][0]["island_owners_verified"], 150);
    area_cli(dir, &["measure", "hall.dwg", "--replay-areas", "--evidence-pdf", "hall.pdf"], true);
    area_cli(dir, &["import-pdf", "hall.pdf", "-o", "copy.dwg"], true);
    for file in ["hall.pdf", "copy.dwg"] {
        let result = area_cli_threads(dir, &["measure", file, "--replay-areas"], true, "8");
        assert_eq!(result["components_verified"], 1);
        for key in ["area_mm2", "net_polygons", "area_evidence"] {
            assert_eq!(result["areas"][0][key], replay["areas"][0][key], "{file} {key}");
        }
    }
    assert_self_diff(dir, "copy.dwg");
}

fn assert_self_diff(dir: &Path, file: &str) {
    let result = area_cli(dir, &["diff", file, file], true);
    for field in ["total_changes", "added", "removed", "modified"] {
        assert_eq!(result[field], 0, "{file} {field}");
    }
    assert_eq!(result["changes"], serde_json::json!([]));
}

#[test]
fn pdf_net_evidence_roundtrip_and_stale_page() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let input = dir.join("rooms.dxf");
    let doc = build_multi_room_doc(2, 1, 1e7, 1e7);
    acadrust::DxfWriter::new(&doc).write_to_file(&input).unwrap();
    area_cli(dir, &["measure", "rooms.dxf", "--rooms", "--net-drawing", "net.dwg"], true);
    let before = area_cli(dir, &["measure", "net.dwg", "--replay-areas"], true);
    area_cli(dir, &["measure", "net.dwg", "--replay-areas", "--evidence-pdf", "net.pdf"], true);
    std::fs::remove_file(input).unwrap();
    std::fs::remove_file(dir.join("net.dwg")).unwrap();
    let imported = area_cli(dir, &["import-pdf", "net.pdf", "-o", "copy.dwg"], true);
    assert_eq!(imported["net_area_components_restored"], 2);
    for file in ["net.pdf", "copy.dwg"] {
        let after = area_cli(dir, &["measure", file, "--replay-areas"], true);
        assert_eq!(after, area_cli(dir, &["measure", file, "--replay-areas"], true));
        assert_eq!(after["components_verified"], 2);
        assert_eq!(after["source_doc_id"], before["source_doc_id"]);
        for i in 0..2 {
            let area = &after["areas"][i];
            assert!(area["line_edges_verified"].as_u64().unwrap() > 0);
            assert_eq!(area["strips_verified"], area["area_evidence"]["wall_strips"].as_array().unwrap().len());
            for key in ["net_polygons", "area_mm2", "area_evidence"] {
                assert_eq!(area[key], before["areas"][i][key]);
            }
            assert_eq!(after["pdf_history"][0]["instances"][i],
                       before["areas"][i]["components"][0]["lineage_id"]);
            assert_eq!(area["components"][0]["pdf_instance"],
                       before["areas"][i]["components"][0]["lineage_id"]);
        }
    }
    let mut pdf = lopdf::Document::load(dir.join("net.pdf")).unwrap();
    let page = pdf.get_pages()[&1];
    pdf.get_dictionary_mut(page).unwrap().set("UserUnit", 2);
    pdf.save(dir.join("scaled.pdf")).unwrap();
    let scaled = area_cli(dir, &["measure", "scaled.pdf", "--replay-areas"], false);
    assert_eq!(scaled["error_code"], "STALE_SOURCE");
    pdf.get_dictionary_mut(page).unwrap().remove(b"UserUnit");
    let mut altered = b"1 0 0 1 10 10 cm\n".to_vec();
    altered.extend(pdf.get_page_content(page));
    pdf.change_page_content(page, altered).unwrap();
    pdf.save(dir.join("changed.pdf")).unwrap();
    area_cli(dir, &["measure", "changed.pdf", "--replay-areas"], false);
    area_cli(dir, &["import-pdf", "changed.pdf", "-o", "bad.dwg"], false);
    assert!(!dir.join("bad.dwg").exists());
}

#[test]
fn replay_area_after_removing_inputs_and_reject_changed_output() {
    for output in ["net.dwg", "net.dxf"] {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let input = dir.join("rooms.dxf");
        let doc = build_multi_room_doc(2, 1, 1e7, 1e7);
        acadrust::DxfWriter::new(&doc)
            .write_to_file(&input)
            .unwrap();
        area_cli(
            dir,
            &[
                "measure",
                "rooms.dxf",
                "--rooms",
                "--limit",
                "1",
                "--net-drawing",
                output,
            ],
            false,
        );
        assert!(!dir.join(output).exists());
        let no_record = area_cli(dir, &["measure", "rooms.dxf", "--replay-areas"], false);
        assert_eq!(no_record["error_code"], "INVALID_ARGS");
        let before = area_cli(dir, &["measure", "rooms.dxf", "--rooms"], true);
        let written = area_cli(
            dir,
            &["measure", "rooms.dxf", "--rooms", "--net-drawing", output],
            true,
        );
        assert_eq!(written["readback_verified"], true);
        assert_eq!(written["source_doc_id"], before["doc_id"]);
        std::fs::remove_file(input).unwrap();
        let isolated = tempfile::tempdir().unwrap();
        let copied = isolated.path();
        std::fs::copy(dir.join(output), copied.join(output)).unwrap();
        let after = area_cli(copied, &["measure", output, "--replay-areas"], true);
        assert_eq!(after["source_doc_id"], before["doc_id"]);
        assert_eq!(after["components_verified"], 2);
        for i in 0..2 {
            let area = &after["areas"][i];
            assert_eq!(area["net_polygons"], before["rooms"][i]["net_polygons"]);
            assert_eq!(area["area_evidence"], before["rooms"][i]["area_evidence"]);
            assert_eq!(
                area["components"][0]["lineage_id"],
                written["areas"][i]["lineage_ids"][0]
            );
            assert_eq!(
                area["components"][0]["handle_hex"],
                written["entities"][i]["handle_hex"]
            );
            assert_eq!(area["area_mm2"].as_f64().unwrap().round(), 11750000.);
        }
        let diff = area_cli(copied, &["diff", output, output], true);
        assert_eq!(diff["total_changes"], 0);
        assert_eq!(diff["unchanged"], 2);
        for (op, delta) in [("move", Some([0,25])), ("delete", None)] {
            let mut operation = serde_json::json!({
                "op":op,"etype":"HATCH","handle_hex":written["entities"][0]["handle_hex"]
            });
            if let Some(d) = delta { operation["delta"] = serde_json::json!(d); }
            let change = serde_json::json!({
                "snapshot_version":written["snapshot_version"], "operations":[operation]
            });
            std::fs::write(copied.join("op.json"), change.to_string()).unwrap();
            let modified = output.replace("net", op);
            area_cli(copied, &["annotate", output, "--edit", "op.json", "-o", &modified], true);
            let stale = area_cli(copied, &["measure", &modified, "--replay-areas"], false);
            assert_eq!(stale["error_code"], "STALE_SOURCE");
        }
    }
}
