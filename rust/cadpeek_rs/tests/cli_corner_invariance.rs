#![cfg(feature = "cli")]
//! Contracts of `fillet` between two objects (#488) that do not depend on one shape: the corner
//! is the same wherever the objects are turned or moved to, a half circle fillet stays a choice
//! of two with a LINE or between two ARCs, outside or inside each other, objects with the
//! extrusion (0,0,-1) give the same corner as the same objects seen from above, and a sharp corner
//! between two objects takes no `layer`.

use acadrust::{entities::Arc, CadDocument, DwgReader, DwgWriter, DxfReader, DxfWriter, EntityType, Handle, Vector3};
use serde_json::{json, Value};
use std::f64::consts::{PI, TAU};
use std::path::{Path, PathBuf};

pub mod support;
use support::{hermetic_cmd, hermetic_tempdir, path_str};

type P = [f64; 2];

fn run(args: &[&str]) -> Value {
    let out = hermetic_cmd().args(args).arg("--json").output().expect("run CLI");
    serde_json::from_slice(&out.stdout).unwrap_or_else(|_| {
        panic!("{args:?}: {}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr))
    })
}

fn read(path: &Path) -> CadDocument {
    if path.extension().is_some_and(|e| e == "dwg") {
        DwgReader::from_file(path).unwrap().read().unwrap()
    } else {
        DxfReader::from_file(path).unwrap().read().unwrap()
    }
}

fn write(path: &Path, doc: &CadDocument) {
    if path.extension().is_some_and(|e| e == "dwg") {
        DwgWriter::write_to_file(path, doc).unwrap();
    } else {
        DxfWriter::new(doc).write_to_file(path).unwrap();
    }
}

fn create(dir: &Path, ext: &str, entities: Value) -> (PathBuf, Vec<String>) {
    let (input, out) = (dir.join("create.json"), dir.join("source").with_extension(ext));
    let layers = json!([{"name": "EDGE", "color": 2}]);
    std::fs::write(&input, json!({"units": "mm", "layers": layers, "entities": entities}).to_string()).unwrap();
    let created = run(&["annotate", "--create", path_str(&input), "-o", path_str(&out)]);
    assert_eq!(created["ok"], true, "{created}");
    let rows = created["entities"].as_array().unwrap();
    let ids = rows.iter().map(|e| e["handle_hex"].as_str().unwrap().to_owned()).collect();
    (out, ids)
}

fn try_edit(src: &Path, op: &Value) -> (PathBuf, Value) {
    let query = run(&["query", path_str(src), "--instances", "--limit", "1"]);
    let request = json!({"snapshot_version": query["snapshot_version"], "operations": [op]});
    let spec = src.with_file_name("edit.json");
    std::fs::write(&spec, request.to_string()).unwrap();
    let out = src.with_file_name("out").with_extension(src.extension().unwrap());
    let _ = std::fs::remove_file(&out);
    let result = run(&["annotate", path_str(src), "--edit", path_str(&spec), "-o", path_str(&out)]);
    (out, result)
}

#[track_caller]
fn assert_refused(src: &Path, op: &Value, reason: &str) {
    let (out, result) = try_edit(src, op);
    let message = result["message"].as_str().unwrap_or_default();
    assert!(message.contains(reason), "expected {reason:?}: {op} {result}");
    assert!(!out.exists());
}

fn handle(hex: &str) -> Handle {
    Handle::new(u64::from_str_radix(hex, 16).unwrap())
}

fn entity<'a>(doc: &'a CadDocument, hex: &str) -> &'a EntityType {
    doc.get_entity(handle(hex)).unwrap_or_else(|| panic!("no object {hex}"))
}

fn line(from: P, to: P) -> Value {
    json!({"type": "line", "from": from, "to": to})
}

fn arc(center: P, radius: f64, start: f64, end: f64) -> Value {
    json!({"type": "arc", "center": center, "radius": radius, "start_deg": start, "end_deg": end})
}

fn distance(a: P, b: P) -> f64 {
    (a[0] - b[0]).hypot(a[1] - b[1])
}

fn polar(center: P, radius: f64, degrees: f64) -> P {
    [center[0] + radius * degrees.to_radians().cos(), center[1] + radius * degrees.to_radians().sin()]
}

/// The same ARC with its X axis reversed: what the extrusion (0,0,-1) does to the object
/// coordinates. Applied twice, it gives the ARC back.
fn turned(a: &Arc) -> Arc {
    let mut a = a.clone();
    a.center.x = -a.center.x;
    (a.start_angle, a.end_angle) = ((PI - a.end_angle).rem_euclid(TAU), (PI - a.start_angle).rem_euclid(TAU));
    a.normal = Vector3::new(-a.normal.x, -a.normal.y, -a.normal.z);
    a
}

/// A LINE or an ARC in coordinates of the drawing, seen from above.
fn from_above(e: &EntityType) -> EntityType {
    match e {
        EntityType::Arc(a) if a.normal == -Vector3::UNIT_Z => EntityType::Arc(turned(a)),
        other => other.clone(),
    }
}

/// Both ends of a LINE or ARC seen from above, each with the unit direction that leads into it.
fn ends(e: &EntityType) -> [(P, P); 2] {
    match from_above(e) {
        EntityType::Line(l) => {
            let (a, b) = ([l.start.x, l.start.y], [l.end.x, l.end.y]);
            let d = distance(a, b);
            let u = [(b[0] - a[0]) / d, (b[1] - a[1]) / d];
            [(a, u), (b, [-u[0], -u[1]])]
        }
        EntityType::Arc(a) => {
            assert_eq!(a.normal, Vector3::UNIT_Z, "{a:?}");
            let at = |t: f64| [a.center.x + a.radius * t.cos(), a.center.y + a.radius * t.sin()];
            let (s, e) = (a.start_angle, a.end_angle);
            [(at(s), [-s.sin(), s.cos()]), (at(e), [e.sin(), -e.cos()])]
        }
        other => panic!("expected LINE or ARC: {other:?}"),
    }
}

/// The fillet meets the source in one end, without a bend.
#[track_caller]
fn assert_smooth(source: &EntityType, fillet: &EntityType, what: &str) {
    let mut contacts = 0;
    for (p, into_source) in ends(source) {
        for (q, into_fillet) in ends(fillet) {
            if distance(p, q) <= 1e-9 {
                let dot = into_source[0] * into_fillet[0] + into_source[1] * into_fillet[1];
                assert!((dot + 1.).abs() < 1e-6, "{what}: a bend at {p:?}: {dot}");
                contacts += 1;
            }
        }
    }
    assert_eq!(contacts, 1, "{what}: {source:?} {fillet:?}");
}

#[track_caller]
fn assert_has_end(e: &EntityType, point: P, what: &str) {
    assert!(ends(e).iter().any(|(p, _)| distance(*p, point) < 1e-9), "{what}: {point:?} is no end of {e:?}");
}

/// The LINE y=0 and the ARC around (0,9) with radius 5 are 4 apart at x=0. Moved by the radius 2,
/// the LINE only touches the circle around (0,9) with radius 7, so the fillet is the half circle
/// around (0,2) from (0,0) to (0,4), and both ways round it are corners. Turned by any angle or
/// moved anywhere, the picks choose the same way, and without picks it stays a choice.
#[test]
fn a_half_circle_fillet_does_not_depend_on_turn_or_place() {
    let places: [(f64, P); 8] = [
        (0., [0., 0.]),
        (30., [0., 0.]),
        (57.295_779_513_082_32, [0., 0.]),
        (135., [0., 0.]),
        (200., [0., 0.]),
        (333.3, [0., 0.]),
        (0., [1e5, -3e4]),
        (0., [-777., 4096.]),
    ];
    for (degrees, shift) in places {
        let (sin, cos) = degrees.to_radians().sin_cos();
        let place = |[x, y]: P| [cos * x - sin * y + shift[0], sin * x + cos * y + shift[1]];
        let turn = |a: f64| (a + degrees).rem_euclid(360.);
        let dir = hermetic_tempdir();
        let items = [line(place([-20., 0.]), place([20., 0.])), arc(place([0., 9.]), 5., turn(200.), turn(340.))];
        let (src, ids) = create(dir.path(), "dwg", json!(items));
        let what = format!("{degrees} {shift:?}");
        assert_refused(&src, &json!({"op": "fillet", "radius": 2, "handles": ids}), "AMBIGUOUS_CORNER");
        for side in [-1., 1.] {
            let picks = [place([10. * side, 0.]), place(polar([0., 9.], 5., 270. + 45. * side))];
            let op = json!({"op": "fillet", "radius": 2, "handles": ids, "picks": picks});
            let (out, result) = try_edit(&src, &op);
            assert_eq!(result["ok"], true, "{what} {side}: {result}");
            let doc = read(&out);
            let new = entity(&doc, result["changes"][0]["new_handle_hex"].as_str().unwrap()).clone();
            let EntityType::Arc(fillet) = &new else { panic!("{what}: {new:?}") };
            assert!(distance([fillet.center.x, fillet.center.y], place([0., 2.])) < 1e-9, "{what}: {fillet:?}");
            assert!((fillet.radius - 2.).abs() < 1e-12, "{what}: {fillet:?}");
            let sweep = (fillet.end_angle - fillet.start_angle).rem_euclid(TAU);
            assert!((sweep - PI).abs() < 1e-9, "{what}: {fillet:?}");
            // The far ends stay, and each source now ends in its tangent point, on the picked side.
            let kept = [
                (&ids[0], place([20. * side, 0.]), place([0., 0.])),
                (&ids[1], place(polar([0., 9.], 5., 270. + 70. * side)), place([0., 4.])),
            ];
            for (h, far, touch) in kept {
                let source = entity(&doc, h);
                assert_has_end(source, far, &what);
                assert_has_end(source, touch, &what);
                assert_smooth(source, &new, &what);
            }
        }
    }
}

/// The ARCs around (0,0) and (0,14) with radius 5 are 4 apart. Moved by the radius 2, both circles
/// only touch in (0,7), so the fillet is the half circle around (0,7) from (0,5) to (0,9), and both
/// ways round it are corners. As with a LINE, its center is where the circles touch and not one of
/// two roots that part by the rounding, wherever the ARCs are turned or moved to.
#[test]
fn a_half_circle_fillet_between_two_arcs_does_not_depend_on_turn_or_place() {
    let places: [(f64, P); 6] = [
        (0., [0., 0.]),
        (30., [0., 0.]),
        (57.295_779_513_082_32, [0., 0.]),
        (200., [0., 0.]),
        (333.3, [0., 0.]),
        (0., [1e5, -3e4]),
    ];
    for (degrees, shift) in places {
        let (sin, cos) = degrees.to_radians().sin_cos();
        let place = |[x, y]: P| [cos * x - sin * y + shift[0], sin * x + cos * y + shift[1]];
        let turn = |a: f64| (a + degrees).rem_euclid(360.);
        let dir = hermetic_tempdir();
        let items = [arc(place([0., 0.]), 5., turn(20.), turn(160.)), arc(place([0., 14.]), 5., turn(200.), turn(340.))];
        let (src, ids) = create(dir.path(), "dwg", json!(items));
        let what = format!("{degrees} {shift:?}");
        assert_refused(&src, &json!({"op": "fillet", "radius": 2, "handles": ids}), "AMBIGUOUS_CORNER");
        for side in [-1., 1.] {
            let picks = [place(polar([0., 0.], 5., 90. + 45. * side)), place(polar([0., 14.], 5., 270. - 45. * side))];
            let op = json!({"op": "fillet", "radius": 2, "handles": ids, "picks": picks});
            let (out, result) = try_edit(&src, &op);
            assert_eq!(result["ok"], true, "{what} {side}: {result}");
            let doc = read(&out);
            let new = entity(&doc, result["changes"][0]["new_handle_hex"].as_str().unwrap()).clone();
            let EntityType::Arc(fillet) = &new else { panic!("{what}: {new:?}") };
            assert!(distance([fillet.center.x, fillet.center.y], place([0., 7.])) < 1e-9, "{what}: {fillet:?}");
            assert!((fillet.radius - 2.).abs() < 1e-12, "{what}: {fillet:?}");
            let sweep = (fillet.end_angle - fillet.start_angle).rem_euclid(TAU);
            assert!((sweep - PI).abs() < 1e-9, "{what}: {fillet:?}");
            let kept = [
                (&ids[0], place(polar([0., 0.], 5., 90. + 70. * side)), place([0., 5.])),
                (&ids[1], place(polar([0., 14.], 5., 270. - 70. * side)), place([0., 9.])),
            ];
            for (h, far, touch) in kept {
                let source = entity(&doc, h);
                assert_has_end(source, far, &what);
                assert_has_end(source, touch, &what);
                assert_smooth(source, &new, &what);
            }
        }
    }
}

/// The ARC around (0,0) with radius 5 lies inside the circle around (0,4) with radius 13. Moved
/// by the radius 2, the inner circle grows to 7 and the outer one shrinks to 11, so they only touch
/// inside in (0,-7): the fillet is the half circle around (0,-7) from (0,-5) to (0,-9), and both
/// ways round it are corners. Its center is the same with either ARC first, so with the smaller or
/// the larger moved circle as the one the touch point is taken on, and with either or both ARCs
/// drawn with the extrusion (0,0,-1).
#[test]
fn a_half_circle_fillet_inside_an_arc_does_not_depend_on_turn_order_or_extrusion() {
    // Test arbitrary rotation and large translation separately so both pairs remain genuinely
    // tangent in IEEE-754 f64 (combining 200° with [1e5, -3e4] quantizes |d - 4| to 1.633e-12 >
    // EPS * local_max; the solver intentionally refuses to widen tolerance by world origin).
    let places: [(f64, P); 4] = [
        (0., [0., 0.]),
        (57.295_779_513_082_32, [0., 0.]),
        (200., [0., 0.]),
        (90., [1e5, -3e4]),
    ];
    for (degrees, shift) in places {
        let (sin, cos) = degrees.to_radians().sin_cos();
        let place = |[x, y]: P| [cos * x - sin * y + shift[0], sin * x + cos * y + shift[1]];
        let turn = |a: f64| (a + degrees).rem_euclid(360.);
        for which in [vec![], vec![0], vec![1], vec![0, 1]] {
            let dir = hermetic_tempdir();
            let inner = arc(place([0., 0.]), 5., turn(200.), turn(340.));
            let items = [inner, arc(place([0., 4.]), 13., turn(200.), turn(340.))];
            let (src, ids) = create(dir.path(), "dwg", json!(items));
            seen_from_below(&src, &ids, &which);
            let what = format!("{degrees} {shift:?} {which:?}");
            assert_refused(&src, &json!({"op": "fillet", "radius": 2, "handles": ids}), "AMBIGUOUS_CORNER");
            for side in [-1., 1.] {
                // Each ARC with its pick and its far end, on the picked side, and its tangent point. The
                // far ends stay, and each source now ends in its tangent point.
                let on = |center: P, radius: f64, off: f64| place(polar(center, radius, 270. + off * side));
                let kept = [
                    (&ids[0], on([0., 0.], 5., 45.), on([0., 0.], 5., 70.), place([0., -5.])),
                    (&ids[1], on([0., 4.], 13., 45.), on([0., 4.], 13., 70.), place([0., -9.])),
                ];
                for order in [[0, 1], [1, 0]] {
                    let handles = order.map(|i| kept[i].0);
                    let picks = order.map(|i| kept[i].1);
                    let op = json!({"op": "fillet", "radius": 2, "handles": handles, "picks": picks});
                    let what = format!("{what} {side} {order:?}");
                    let (out, result) = try_edit(&src, &op);
                    assert_eq!(result["ok"], true, "{what}: {result}");
                    let doc = read(&out);
                    let new = entity(&doc, result["changes"][0]["new_handle_hex"].as_str().unwrap()).clone();
                    let EntityType::Arc(fillet) = from_above(&new) else { panic!("{what}: {new:?}") };
                    let center = [fillet.center.x, fillet.center.y];
                    assert!(distance(center, place([0., -7.])) < 1e-9, "{what}: {fillet:?}");
                    assert!((fillet.radius - 2.).abs() < 1e-12, "{what}: {fillet:?}");
                    let sweep = (fillet.end_angle - fillet.start_angle).rem_euclid(TAU);
                    assert!((sweep - PI).abs() < 1e-9, "{what}: {fillet:?}");
                    for (i, (h, _, far, touch)) in kept.iter().enumerate() {
                        let source = entity(&doc, h);
                        let EntityType::Arc(a) = source else { panic!("{what}: {source:?}") };
                        let normal = if which.contains(&i) { -Vector3::UNIT_Z } else { Vector3::UNIT_Z };
                        assert_eq!(a.normal, normal, "{what}");
                        assert_has_end(source, *far, &what);
                        assert_has_end(source, *touch, &what);
                        assert_smooth(source, &new, &what);
                    }
                }
            }
        }
    }
}

/// Makes the given objects use the extrusion (0,0,-1), without moving them in the drawing.
fn seen_from_below(src: &Path, ids: &[String], which: &[usize]) {
    let mut doc = read(src);
    for &i in which {
        let e = doc.get_entity_mut(handle(&ids[i])).unwrap();
        e.common_mut().raw_record = None;
        match e {
            EntityType::Line(l) => l.normal = -Vector3::UNIT_Z,
            EntityType::Arc(a) => *a = turned(a),
            other => panic!("{other:?}"),
        }
    }
    write(src, &doc);
}

/// Objects with the extrusion (0,0,-1) are filleted as they are seen in the drawing. They keep
/// their extrusion, the far ends stay where they are, and the new ARC is the same.
#[test]
fn objects_seen_from_below_get_the_same_corner() {
    let pairs = [
        (json!([line([0., 0.], [10., 0.]), arc([0., 0.], 10., 0., 90.)]), json!({"op": "fillet", "radius": 2, "picks": [[5, 0], [7, 7]]})),
        (json!([arc([0., 0.], 10., 10., 160.), arc([14., 3.], 8., 40., 200.)]), json!({"op": "fillet", "radius": 1.5, "picks": [[2., 9.8], [13., 10.9]]})),
        (json!([line([0., 0.], [10., 0.]), line([12., 2.], [12., 8.])]), json!({"op": "fillet", "radius": 1})),
        (json!([line([0., 0.], [7., 0.]), arc([0., 0.], 10., -30., 90.)]), json!({"op": "fillet", "radius": 0, "picks": [[5, 0], [7, 7]]})),
    ];
    for (items, op) in pairs {
        for ext in ["dxf", "dwg"] {
            let mut first: Option<Vec<P>> = None;
            for which in [vec![], vec![0], vec![1], vec![0, 1]] {
                let dir = hermetic_tempdir();
                let (src, ids) = create(dir.path(), ext, items.clone());
                seen_from_below(&src, &ids, &which);
                let mut op = op.clone();
                op["handles"] = json!(ids);
                let (out, result) = try_edit(&src, &op);
                let what = format!("{ext} {which:?} {op}");
                assert_eq!(result["ok"], true, "{what}: {result}");
                let doc = read(&out);
                let mut points = vec![];
                let new = result["changes"][0]["new_handle_hex"].as_str();
                for (i, h) in ids.iter().enumerate() {
                    let source = entity(&doc, h);
                    let normal = match source {
                        EntityType::Line(l) => l.normal,
                        EntityType::Arc(a) => a.normal,
                        other => panic!("{other:?}"),
                    };
                    let expected = if which.contains(&i) { -Vector3::UNIT_Z } else { Vector3::UNIT_Z };
                    assert_eq!(normal, expected, "{what}");
                    points.extend(ends(source).map(|(p, _)| p));
                    if let Some(new) = new {
                        assert_smooth(source, entity(&doc, new), &what);
                    }
                }
                if let Some(new) = new {
                    let EntityType::Arc(a) = entity(&doc, new) else { panic!("{what}") };
                    points.extend(ends(entity(&doc, new)).map(|(p, _)| p));
                    points.push([a.center.x, a.center.y]);
                }
                let reference = first.get_or_insert_with(|| points.clone());
                assert_eq!(reference.len(), points.len(), "{what}");
                for (p, q) in reference.iter().zip(&points) {
                    assert!(distance(*p, *q) < 1e-9, "{what}: {points:?} instead of {reference:?}");
                }
            }
        }
    }
}

/// A tilted ARC is not in the XY plane, from above or from below.
#[test]
fn a_tilted_arc_is_still_refused() {
    let dir = hermetic_tempdir();
    let (src, ids) = create(dir.path(), "dwg", json!([line([0., 0.], [10., 0.]), arc([0., 0.], 10., 0., 90.)]));
    let mut doc = read(&src);
    let e = doc.get_entity_mut(handle(&ids[1])).unwrap();
    e.common_mut().raw_record = None;
    let EntityType::Arc(a) = e else { panic!("expected the ARC") };
    a.normal = Vector3::new(0., 0.6, -0.8);
    write(&src, &doc);
    let op = json!({"op": "fillet", "radius": 2, "handles": ids, "picks": [[5, 0], [7, 7]]});
    assert_refused(&src, &op, "XY");
}

/// `layer` names the layer of the new ARC. A sharp corner between a LINE and an ARC, or two ARCs,
/// adds none, so the request is refused instead of ignoring it. Without `layer` the same corner is
/// made.
#[test]
fn a_sharp_corner_with_an_arc_takes_no_layer() {
    let cases = [
        (json!([line([0., 0.], [7., 0.]), arc([0., 0.], 10., -30., 90.)]), json!([[5, 0], [7, 7]])),
        (json!([arc([0., 0.], 10., -30., 90.), line([0., 0.], [7., 0.])]), json!([[7, 7], [5, 0]])),
    ];
    for (items, picks) in cases {
        let dir = hermetic_tempdir();
        let (src, ids) = create(dir.path(), "dxf", items);
        let mut op = json!({"op": "fillet", "radius": 0, "handles": ids, "picks": picks, "layer": "EDGE"});
        assert_refused(&src, &op, "a sharp corner (radius 0) adds none");
        op.as_object_mut().unwrap().remove("layer");
        let (out, result) = try_edit(&src, &op);
        assert_eq!(result["ok"], true, "{op}: {result}");
        let doc = read(&out);
        assert!(ids.iter().all(|h| entity(&doc, h).common().layer == "0"), "{op}");
        assert_eq!(result["impact"]["added"], json!([]), "{result}");
    }
}

/// Two LINEs have always taken a sharp corner (radius 0) with `layer`, which names nothing there
/// and is not checked, not even for an unknown name. Such requests keep working: the corner is
/// the one made without `layer`, both LINEs keep their layer and nothing is added.
#[test]
fn a_sharp_corner_of_two_lines_still_ignores_layer() {
    let items = json!([line([0., 0.], [7., 0.]), line([10., 3.], [10., 9.])]);
    for ext in ["dxf", "dwg"] {
        let dir = hermetic_tempdir();
        let (src, ids) = create(dir.path(), ext, items.clone());
        let plain = json!({"op": "fillet", "radius": 0, "handles": ids, "picks": [[5, 0], [10, 7]]});
        let (out, result) = try_edit(&src, &plain);
        assert_eq!(result["ok"], true, "{ext} {plain}: {result}");
        let reference = read(&out);
        let corner = |doc: &CadDocument| -> Vec<P> {
            ids.iter().flat_map(|h| ends(entity(doc, h)).map(|(p, _)| p)).collect()
        };
        let expected = corner(&reference);
        assert!(expected.iter().any(|p| distance(*p, [10., 0.]) < 1e-9), "{ext}: {expected:?}");
        for layer in ["EDGE", "NO_SUCH_LAYER"] {
            let mut op = plain.clone();
            op["layer"] = json!(layer);
            let what = format!("{ext} {op}");
            let (out, result) = try_edit(&src, &op);
            assert_eq!(result["ok"], true, "{what}: {result}");
            assert_eq!(result["impact"]["added"], json!([]), "{what}: {result}");
            assert!(result["changes"][0]["new_handle_hex"].is_null(), "{what}: {result}");
            let doc = read(&out);
            assert!(ids.iter().all(|h| entity(&doc, h).common().layer == "0"), "{what}");
            for (p, q) in expected.iter().zip(&corner(&doc)) {
                assert!(distance(*p, *q) < 1e-9, "{what}: {p:?} instead of {q:?}");
            }
        }
    }
}

/// Two LINEs have always put their fillet ARC or chamfer LINE on the layer `layer` names when it
/// exists, locked or not, as on main. Such requests keep working; an unknown layer is still refused.
#[test]
fn the_connector_of_two_lines_still_goes_on_a_locked_layer() {
    let items = json!([line([0., 0.], [10., 0.]), line([12., 2.], [12., 8.])]);
    for op in [json!({"op": "fillet", "radius": 1}), json!({"op": "chamfer", "distance": 1})] {
        for ext in ["dxf", "dwg"] {
            let dir = hermetic_tempdir();
            let (src, ids) = create(dir.path(), ext, items.clone());
            let mut doc = read(&src);
            doc.layers.get_mut("EDGE").unwrap().lock();
            write(&src, &doc);
            let mut op = op.clone();
            op["handles"] = json!(ids);
            op["layer"] = json!("EDGE");
            let what = format!("{ext} {op}");
            let (out, result) = try_edit(&src, &op);
            assert_eq!(result["ok"], true, "{what}: {result}");
            let doc = read(&out);
            let new = entity(&doc, result["changes"][0]["new_handle_hex"].as_str().unwrap()).common();
            assert_eq!(new.layer, "EDGE", "{what}");
            assert!(doc.layers.get("EDGE").unwrap().is_locked(), "{what}");
            assert!(ids.iter().all(|h| entity(&doc, h).common().layer == "0"), "{what}");

            op["layer"] = json!("NO_SUCH_LAYER");
            assert_refused(&src, &op, "unknown layer NO_SUCH_LAYER");
        }
    }
}

/// The ARC a corner with an ARC adds goes on the layer `layer` names only when that layer is
/// unlocked, as the objects themselves must be. Corners with an ARC are new and have no requests
/// to keep.
#[test]
fn the_new_arc_of_a_corner_with_an_arc_never_goes_on_a_locked_layer() {
    let cases = [
        (json!([line([0., 0.], [10., 0.]), arc([0., 0.], 10., 0., 90.)]), json!({"op": "fillet", "radius": 2, "picks": [[5, 0], [7, 7]]})),
        (json!([arc([0., 0.], 10., 0., 90.), line([0., 0.], [10., 0.])]), json!({"op": "fillet", "radius": 2, "picks": [[7, 7], [5, 0]]})),
        (json!([arc([0., 0.], 10., 10., 160.), arc([14., 3.], 8., 40., 200.)]), json!({"op": "fillet", "radius": 1.5, "picks": [[2., 9.8], [13., 10.9]]})),
    ];
    for (items, op) in cases {
        for ext in ["dxf", "dwg"] {
            let dir = hermetic_tempdir();
            let (src, ids) = create(dir.path(), ext, items.clone());
            let mut op = op.clone();
            op["handles"] = json!(ids);
            op["layer"] = json!("EDGE");
            let what = format!("{ext} {op}");
            let (out, result) = try_edit(&src, &op);
            assert_eq!(result["ok"], true, "{what}: {result}");
            let doc = read(&out);
            let new = entity(&doc, result["changes"][0]["new_handle_hex"].as_str().unwrap()).common();
            assert_eq!(new.layer, "EDGE", "{what}");
            assert!(ids.iter().all(|h| entity(&doc, h).common().layer == "0"), "{what}");

            let mut doc = read(&src);
            doc.layers.get_mut("EDGE").unwrap().lock();
            write(&src, &doc);
            assert_refused(&src, &op, "locked layer EDGE");
            op.as_object_mut().unwrap().remove("layer");
            let (_, result) = try_edit(&src, &op);
            assert_eq!(result["ok"], true, "{what} without layer: {result}");
        }
    }
}
