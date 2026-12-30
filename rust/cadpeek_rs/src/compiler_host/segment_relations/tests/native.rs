use super::*;
use acadrust::entities::{Arc, LwPolyline};
use acadrust::types::Vector2;
use acadrust::{CadDocument, EntityType};
use std::f64::consts::{PI, TAU};

#[cfg(test)]
fn report(doc: &CadDocument, opts: Value) -> Value {
    let scene =
        crate::scene_ir::build_normalized_scene_with_opts(doc, None, "Model", false, &[]).unwrap();
    eval_segment_relations(&scene, opts.as_object()).unwrap()
}

#[cfg(test)]
fn add_path(doc: &mut CadDocument, layer: &str, pts: &[[f64; 2]], bulge: f64) {
    let mut path = LwPolyline::from_points(pts.iter().map(|p| Vector2::new(p[0], p[1])).collect());
    path.common.layer = layer.to_owned();
    path.vertices[0].bulge = bulge;
    doc.add_entity(EntityType::LwPolyline(path)).unwrap();
}

#[test]
fn native_semicircle_is_one_segment_in_both_encodings() {
    let mut doc = CadDocument::new();
    add_path(&mut doc, "W", &[[0., 0.], [2000., 0.]], 1.);
    add_path(&mut doc, "S", &[[0., 3000.], [1000. * PI, 3000.]], 0.);
    let mut arc = Arc::from_coords(1000., 0., 0., 1000., PI, TAU);
    arc.common.layer = "A".into();
    doc.add_entity(EntityType::Arc(arc)).unwrap();

    let r = report(&doc, json!({"layer": ["W", "S", "A"], "max_cap_len": 300.}));
    for layer in ["W", "A", "S"] {
        let row = &r["by_layer"][layer];
        assert_eq!(row["raw_count"], 1, "{layer}: {row}");
        assert_eq!(row["short_cap_count"], 0);
        assert_eq!(row["short_cap_bridged_count"], 0);
        assert_eq!(row["main_count"], 1);
        approx(row, "main_len", 1000. * PI);
        approx(row, "unique_len", 1000. * PI);
    }
    let cut = report(
        &doc,
        json!({
            "layer": "W", "bbox": [900., -1200., 1100., 100.], "max_cap_len": 300.
        }),
    );
    assert_eq!(cut["clip_short_count"], 1);
    assert_eq!(cut["short_cap_count"], 0);
    approx(&cut, "main_len", 2000. * 0.1_f64.asin());
    approx(&cut, "clipped_src_len", 1000. * PI);
}

#[test]
fn native_mixed_polyline_relates_straight_and_curved_portions() {
    let mut doc = CadDocument::new();
    add_path(&mut doc, "W", &[[0., 0.], [2000., 0.], [3000., 0.]], -1.);
    // Concentric reference face 100 inside the arc, plus the straight run 100 above.
    add_path(&mut doc, "REF", &[[100., 0.], [1900., 0.]], -1.);
    add_path(&mut doc, "REF", &[[2000., 100.], [3000., 100.]], 0.);
    let r = report(
        &doc,
        json!({
            "layer": "W", "against_layers": ["REF"], "against_max_gap": 120.,
            "max_cap_len": 300., "parallel_gap": [10., 150.]
        }),
    );
    assert_eq!(r["raw_count"], 2);
    assert_eq!(r["main_count"], 2);
    approx(&r, "raw_len", 1000. * (PI + 1.));
    approx(&r, "against_matched_len", 1000. * (PI + 1.));
    // The arc and the line of one path never face each other.
    approx(&r, "paired_face_len", 0.);
    assert!(r["by_layer"].get("REF").is_none());
}

#[test]
fn native_closed_classic_polyline_keeps_its_closing_bulge_once() {
    use acadrust::entities::{Polyline2D, Vertex2D};
    let mut doc = CadDocument::new();
    let mut path = Polyline2D::new();
    path.flags.set_closed(true);
    for (x, y, bulge) in [(0., 0., 0.), (1000., 500., 0.), (2000., 0., 1.)] {
        path.add_vertex(Vertex2D::from_point(Vector2::new(x, y)).with_bulge(bulge));
    }
    doc.add_entity(EntityType::Polyline2D(Box::new(path))).unwrap();
    let r = report(&doc, json!({"max_cap_len": 300.}));
    assert_eq!(r["raw_count"], 3);
    assert_eq!(r["short_cap_count"], 0);
    approx(&r, "main_len", 1000. * PI + 2. * 1000_f64.hypot(500.));
    approx(&r, "unique_len", f(&r, "main_len"));
}

#[test]
fn native_short_arc_has_only_two_topological_ends() {
    let mut doc = CadDocument::new();
    add_path(&mut doc, "W", &[[0., 0.], [100., 0.]], 1.);
    add_path(&mut doc, "W", &[[-500., 0.], [0., 0.]], 0.);
    add_path(&mut doc, "W", &[[100., 0.], [600., 0.]], 0.);
    let r = report(&doc, json!({"max_cap_len": 300.}));
    assert_eq!(r["short_cap_count"], 1);
    assert_eq!(r["short_cap_bridged_count"], 1);
    approx(&r, "short_cap_len", 50. * PI);
    approx(&r, "unique_len", 1000.);
}
