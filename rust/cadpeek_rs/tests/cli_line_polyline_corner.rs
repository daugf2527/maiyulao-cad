#![cfg(feature = "cli")]
//! `fillet` and `chamfer` of a LINE with the end segment of an open LWPOLYLINE (#488).
//! The polyline takes the LINE in and keeps its handle.

use acadrust::{
    entities::{Dimension, DimensionAligned},
    objects::{DimensionOsnap, Group, ObjectType},
    tables::AppId,
    xdata::{ExtendedDataRecord, XDataValue},
    CadDocument, Color, DwgReader, DwgWriter, DxfReader, DxfWriter, EntityType, Handle, Vector3,
};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

pub mod support;
use support::{hermetic_cmd, hermetic_tempdir, path_str};

/// x, y and bulge of a vertex.
type V = [f64; 3];
const ROUND: f64 = 0.414_213_562_373_095_03;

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

/// The new drawing and the handles of its entities in the given order.
fn create(dir: &Path, ext: &str, entities: Value) -> (PathBuf, Vec<String>) {
    let (input, out) = (dir.join("create.json"), dir.join("source").with_extension(ext));
    let layers = json!([{"name": "WALL", "color": 1}, {"name": "EDGE", "color": 2}]);
    std::fs::write(&input, json!({"units": "mm", "layers": layers, "entities": entities}).to_string()).unwrap();
    let created = run(&["annotate", "--create", path_str(&input), "-o", path_str(&out)]);
    assert_eq!(created["ok"], true, "{created}");
    let rows = created["entities"].as_array().unwrap();
    let ids = rows.iter().map(|e| e["handle_hex"].as_str().unwrap().to_owned()).collect();
    (out, ids)
}

fn try_edit(src: &Path, mut request: Value) -> (PathBuf, Value) {
    let query = run(&["query", path_str(src), "--instances", "--limit", "1"]);
    request["snapshot_version"] = query["snapshot_version"].clone();
    let spec = src.with_file_name("edit.json");
    std::fs::write(&spec, request.to_string()).unwrap();
    let out = src.with_file_name("out").with_extension(src.extension().unwrap());
    let _ = std::fs::remove_file(&out);
    let result = run(&["annotate", path_str(src), "--edit", path_str(&spec), "-o", path_str(&out)]);
    (out, result)
}

#[track_caller]
fn assert_refused(src: &Path, op: Value, reason: &str) {
    let (out, result) = try_edit(src, json!({"operations": [op]}));
    let message = result["message"].as_str().unwrap_or_default();
    assert!(message.contains(reason), "expected {reason:?}: {op} {result}");
    assert!(!out.exists());
}

fn entity<'a>(doc: &'a CadDocument, hex: &str) -> Option<&'a EntityType> {
    doc.get_entity(Handle::new(u64::from_str_radix(hex, 16).unwrap()))
}

fn entity_mut<'a>(doc: &'a mut CadDocument, hex: &str) -> &'a mut EntityType {
    let e = doc.get_entity_mut(Handle::new(u64::from_str_radix(hex, 16).unwrap())).unwrap();
    e.common_mut().raw_record = None;
    e
}

fn vertices(doc: &CadDocument, hex: &str) -> Vec<V> {
    let Some(EntityType::LwPolyline(p)) = entity(doc, hex) else { panic!("no LWPOLYLINE {hex}") };
    assert!(!p.is_closed);
    p.vertices.iter().map(|v| [v.location.x, v.location.y, v.bulge]).collect()
}

#[track_caller]
fn assert_vertices(actual: &[V], expected: &[V], what: &str) {
    let near = |a: &V, b: &V| a.iter().zip(b).all(|(a, b)| (a - b).abs() < 1e-9);
    let same = actual.len() == expected.len() && actual.iter().zip(expected).all(|(a, b)| near(a, b));
    assert!(same, "{what}: {actual:?} instead of {expected:?}");
}

fn line(from: [f64; 2], to: [f64; 2]) -> Value {
    json!({"type": "line", "from": from, "to": to})
}

/// (0,0) - (60,0) - (60,40): the last segment goes up and the first one goes left.
fn path() -> Value {
    json!({"type": "polyline", "points": [[0, 0], [60, 0], [60, 40]]})
}

/// Edits the pair in both orders. The picks belong to the polyline and to the LINE.
#[track_caller]
fn both_orders(poly: Value, line: Value, mut op: Value, picks: Option<[[f64; 2]; 2]>, expected: &[V]) {
    for ext in ["dxf", "dwg"] {
        for swapped in [false, true] {
            let dir = hermetic_tempdir();
            let (src, ids) = create(dir.path(), ext, json!([poly, line]));
            let mut order = [0, 1];
            if swapped {
                order.reverse();
            }
            op["handles"] = json!(order.map(|i| &ids[i]));
            if let Some(picks) = picks {
                op["picks"] = json!(order.map(|i| picks[i]));
            }
            let changes = json!({"modified": [ids[0]], "removed": [ids[1]]});
            let (out, result) = try_edit(&src, json!({"operations": [op], "expected_changes": changes}));
            let what = format!("{ext} {op}");
            assert_eq!(result["ok"], true, "{what}: {result}");
            let after = read(&out);
            assert_vertices(&vertices(&after, &ids[0]), expected, &what);
            assert!(entity(&after, &ids[1]).is_none(), "{what}");
            let change = &result["changes"][0];
            assert_eq!(change["handle_hex"], json!(ids[0]), "{change}");
            assert_eq!(change["source_handles"], op["handles"], "{change}");
            assert_eq!(change["removed_handles"], json!([ids[1]]), "{change}");
            assert_eq!(change["result_handles"], json!([ids[0]]), "{change}");
            assert!(change.get("new_handle_hex").is_none(), "{change}");
            assert_eq!(result["impact"]["added"], json!([]), "{result}");
        }
    }
}

#[test]
fn a_fillet_adds_the_line_to_either_end_of_the_polyline() {
    let op = json!({"op": "fillet", "radius": 10});
    // The LINE meets the last segment in (60,40), from both sides and in both directions.
    let left = [[0., 0., 0.], [60., 0., 0.], [60., 30., ROUND], [50., 40., 0.], [20., 40., 0.]];
    for ends in [([60., 40.], [20., 40.]), ([20., 40.], [60., 40.]), ([20., 40.], [90., 40.])] {
        both_orders(path(), line(ends.0, ends.1), op.clone(), Some([[60., 20.], [30., 40.]]), &left);
    }
    let right = [[0., 0., 0.], [60., 0., 0.], [60., 30., -ROUND], [70., 40., 0.], [95., 40., 0.]];
    both_orders(path(), line([60., 40.], [95., 40.]), op.clone(), Some([[60., 20.], [80., 40.]]), &right);
    // The first segment: the new vertices come first, in the direction of the polyline.
    let first = [[0., 70., 0.], [0., 10., ROUND], [10., 0., 0.], [60., 0., 0.], [60., 40., 0.]];
    both_orders(path(), line([0., 0.], [0., 70.]), op.clone(), Some([[30., 0.], [0., 50.]]), &first);
    // Both objects are extended to the corner (60,50).
    let longer = [[0., 0., 0.], [60., 0., 0.], [60., 40., ROUND], [50., 50., 0.], [20., 50., 0.]];
    both_orders(path(), line([55., 50.], [20., 50.]), op, Some([[60., 20.], [30., 50.]]), &longer);
}

#[test]
fn bulges_away_from_the_corner_stay() {
    let poly = json!({"type": "polyline", "points": [[0, 0], [20, 0], [60, 0], [60, 40]], "bulges": [0.25, 0, 0, 0]});
    let expected = [[0., 0., 0.25], [20., 0., 0.], [60., 0., 0.], [60., 30., ROUND], [50., 40., 0.], [20., 40., 0.]];
    let op = json!({"op": "fillet", "radius": 10});
    both_orders(poly, line([60., 40.], [20., 40.]), op, Some([[60., 20.], [30., 40.]]), &expected);
}

/// `distance` is for the first object named and `distance2` for the second.
#[test]
fn a_chamfer_takes_its_distances_in_the_order_of_the_objects() {
    for ext in ["dxf", "dwg"] {
        for (order, a, b) in [([0, 1], [60., 36.], [52., 40.]), ([1, 0], [60., 32.], [56., 40.])] {
            let dir = hermetic_tempdir();
            let (src, ids) = create(dir.path(), ext, json!([path(), line([60., 40.], [20., 40.])]));
            let picks = [[60., 20.], [30., 40.]];
            let op = json!({"op": "chamfer", "distance": 4, "distance2": 8,
                "handles": order.map(|i: usize| &ids[i]), "picks": order.map(|i: usize| picks[i])});
            let (out, result) = try_edit(&src, json!({"operations": [op]}));
            assert_eq!(result["ok"], true, "{result}");
            let expected = [[0., 0., 0.], [60., 0., 0.], [a[0], a[1], 0.], [b[0], b[1], 0.], [20., 40., 0.]];
            assert_vertices(&vertices(&read(&out), &ids[0]), &expected, &format!("{ext} {order:?}"));
        }
    }
    let expected = [[0., 70., 0.], [0., 5., 0.], [5., 0., 0.], [60., 0., 0.], [60., 40., 0.]];
    let op = json!({"op": "chamfer", "distance": 5});
    both_orders(path(), line([0., 0.], [0., 70.]), op, Some([[30., 0.], [0., 50.]]), &expected);
}

#[test]
fn radius_zero_joins_at_the_sharp_corner() {
    let expected = [[0., 0., 0.], [60., 0., 0.], [60., 50., 0.], [20., 50., 0.]];
    let op = json!({"op": "fillet", "radius": 0});
    both_orders(path(), line([20., 50.], [55., 50.]), op, Some([[60., 20.], [30., 50.]]), &expected);
}

/// A sharp corner is checked like a cut one: a LINE almost parallel to the end segment would put
/// the corner far outside the drawing.
#[test]
fn radius_zero_refuses_a_line_almost_parallel_to_the_end_segment() {
    // About 1e-14 and 1e-15 rad from the first segment (0,0)-(60,0).
    for to in [[100., 10.000_000_000_001], [100., 10.000_000_000_000_1]] {
        for ext in ["dxf", "dwg"] {
            let dir = hermetic_tempdir();
            let (src, ids) = create(dir.path(), ext, json!([path(), line([0., 10.], to)]));
            for (order, picks) in [([0, 1], [[30., 0.], [50., 10.]]), ([1, 0], [[50., 10.], [30., 0.]])] {
                for op in [json!({"op": "fillet", "radius": 0}), json!({"op": "fillet", "radius": 2})] {
                    let mut op = op;
                    op["handles"] = json!(order.map(|i: usize| &ids[i]));
                    op["picks"] = json!(picks);
                    assert_refused(&src, op, "collinear");
                }
            }
        }
    }
}

/// A pick past the corner, on the side where a source has nothing, would turn that source around
/// instead of keeping the picked side.
#[test]
fn a_pick_where_a_source_has_nothing_is_refused() {
    let single = json!({"type": "polyline", "points": [[0, 0], [60, 0]]});
    // The LINE crosses the extension of the only segment at (80,0).
    let up = line([80., -40.], [80., 40.]);
    // The LINE ends at (30,50) and meets the last segment's extension at (60,50).
    let short = line([0., 50.], [30., 50.]);
    let refused = [
        (single.clone(), up.clone(), [[90., 0.], [80., 20.]], "polyline has nothing"),
        (path(), short.clone(), [[60., 20.], [70., 50.]], "LINE has nothing"),
        // (95,40) is past the corner (80,40) of the last segment (60,40)-(100,40).
        (
            json!({"type": "polyline", "points": [[0, 0], [60, 0], [60, 40], [100, 40]]}),
            line([80., 0.], [80., 90.]),
            [[95., 40.], [80., 70.]],
            "corner pick",
        ),
    ];
    let ops = [
        json!({"op": "fillet", "radius": 0}),
        json!({"op": "fillet", "radius": 5}),
        json!({"op": "chamfer", "distance": 5}),
    ];
    for (poly, added, picks, reason) in refused {
        for ext in ["dxf", "dwg"] {
            let dir = hermetic_tempdir();
            let (src, ids) = create(dir.path(), ext, json!([poly, added]));
            for op in &ops {
                for order in [[0, 1], [1, 0]] {
                    let mut op = op.clone();
                    op["handles"] = json!(order.map(|i: usize| &ids[i]));
                    op["picks"] = json!(order.map(|i: usize| picks[i]));
                    assert_refused(&src, op, reason);
                }
            }
        }
    }
    // The same shapes with picks on the sides that the sources have.
    let sharp = json!({"op": "fillet", "radius": 0});
    let left = [[0., 0., 0.], [80., 0., 0.], [80., 40., 0.]];
    both_orders(single, up, sharp.clone(), Some([[30., 0.], [80., 20.]]), &left);
    let extended = [[0., 0., 0.], [60., 0., 0.], [60., 50., 0.], [0., 50., 0.]];
    both_orders(path(), short, sharp, Some([[60., 20.], [20., 50.]]), &extended);
}

#[test]
fn without_picks_only_one_solution_is_used() {
    // The LINE is parallel to the first segment, so only the last one can meet it.
    let left = [[0., 0., 0.], [60., 0., 0.], [60., 30., ROUND], [50., 40., 0.], [20., 40., 0.]];
    let op = json!({"op": "fillet", "radius": 10});
    both_orders(path(), line([60., 40.], [20., 40.]), op, None, &left);
    let sharp = [[0., 0., 0.], [60., 0., 0.], [60., 40., 0.], [20., 40., 0.]];
    both_orders(path(), line([20., 40.], [60., 40.]), json!({"op": "fillet", "radius": 0}), None, &sharp);

    let single = json!({"type": "polyline", "points": [[0, 0], [60, 0]]});
    let crossing = line([30., -20.], [30., 20.]);
    let ambiguous = [
        // Both sides of the LINE are left.
        (path(), line([20., 40.], [90., 40.])),
        // The LINE meets both end segments.
        (path(), line([60., 40.], [90., 60.])),
        (single.clone(), line([30., 0.], [30., 20.])),
        (single, crossing),
    ];
    for (poly, line) in ambiguous {
        for order in [[0, 1], [1, 0]] {
            let dir = hermetic_tempdir();
            let (src, ids) = create(dir.path(), "dxf", json!([poly, line]));
            let op = json!({"op": "fillet", "radius": 2, "handles": order.map(|i: usize| &ids[i])});
            assert_refused(&src, op, "AMBIGUOUS_CORNER");
        }
    }
}

#[test]
fn picks_choose_the_side_of_a_polyline_with_one_segment() {
    let poly = json!({"type": "polyline", "points": [[0, 0], [60, 0]]});
    let up = line([30., -40.], [30., 40.]);
    let op = json!({"op": "fillet", "radius": 5});
    let left_up = [[0., 0., 0.], [25., 0., ROUND], [30., 5., 0.], [30., 40., 0.]];
    both_orders(poly.clone(), up.clone(), op.clone(), Some([[10., 0.], [30., 20.]]), &left_up);
    let left_down = [[0., 0., 0.], [25., 0., -ROUND], [30., -5., 0.], [30., -40., 0.]];
    both_orders(poly.clone(), up.clone(), op.clone(), Some([[10., 0.], [30., -20.]]), &left_down);
    let right_up = [[30., 40., 0.], [30., 5., ROUND], [35., 0., 0.], [60., 0., 0.]];
    both_orders(poly.clone(), up.clone(), op.clone(), Some([[50., 0.], [30., 20.]]), &right_up);
    let right_down = [[30., -40., 0.], [30., -5., -ROUND], [35., 0., 0.], [60., 0., 0.]];
    both_orders(poly, up, op, Some([[50., 0.], [30., -20.]]), &right_down);
}

#[test]
fn a_pick_must_be_on_the_kept_part_of_an_end_segment() {
    let poly = json!({"type": "polyline", "points": [[0, 0], [60, 0], [60, 40], [100, 40]]});
    let dir = hermetic_tempdir();
    let (src, ids) = create(dir.path(), "dwg", json!([poly, line([80., 0.], [80., 90.])]));
    let op = |pick: [f64; 2]| json!({"op": "fillet", "radius": 5, "handles": ids, "picks": [pick, [80, 70]]});
    assert_refused(&src, op([60., 20.]), "first or last segment");
    // (60,40) belongs to an interior segment as well.
    assert_refused(&src, op([60., 40.]), "first or last segment");
    // The rest of the polyline is on the other side of the corner (80,40).
    assert_refused(&src, op([95., 40.]), "corner pick");
    let (out, result) = try_edit(&src, json!({"operations": [op([70., 40.])]}));
    assert_eq!(result["ok"], true, "{result}");
    let expected = [[0., 0., 0.], [60., 0., 0.], [60., 40., 0.], [75., 40., ROUND], [80., 45., 0.], [80., 90., 0.]];
    assert_vertices(&vertices(&read(&out), &ids[0]), &expected, "last segment");
}

/// The kept side is measured from the sharp corner, so a pick on the part that the corner cuts off
/// still means this corner.
#[test]
fn a_pick_between_the_corner_and_the_cut_means_this_corner() {
    let left = [[0., 0., 0.], [60., 0., 0.], [60., 30., ROUND], [50., 40., 0.], [20., 40., 0.]];
    let bevel = [[0., 0., 0.], [60., 0., 0.], [60., 30., 0.], [50., 40., 0.], [20., 40., 0.]];
    let single = json!({"type": "polyline", "points": [[60, 0], [60, 40]]});
    for picks in [[[60., 39.], [30., 40.]], [[60., 20.], [59., 40.]], [[60., 35.], [55., 40.]], [[60., 39.9], [59.9, 40.]]] {
        for (op, expected) in [(json!({"op": "fillet", "radius": 10}), &left), (json!({"op": "chamfer", "distance": 10}), &bevel)] {
            // The LINE ends in the corner, or crosses the segment there.
            for start in [[60., 40.], [90., 40.]] {
                both_orders(path(), line(start, [20., 40.]), op.clone(), Some(picks), expected);
            }
            both_orders(single.clone(), line([60., 40.], [20., 40.]), op, Some(picks), &expected[1..]);
        }
    }
    let dir = hermetic_tempdir();
    let (src, ids) = create(dir.path(), "dxf", json!([path(), line([60., 40.], [20., 40.])]));
    for picks in [[[60., 40.], [30., 40.]], [[60., 20.], [60., 40.]]] {
        let op = json!({"op": "fillet", "radius": 10, "handles": ids, "picks": picks});
        assert_refused(&src, op, "corner pick");
    }
}

/// The LINE runs from one end of the polyline to the other. Only the named corner is made, and the
/// polyline is not closed where the two other ends meet.
#[test]
fn a_line_between_both_ends_leaves_the_polyline_open() {
    let picks = Some([[60., 20.], [45., 30.]]);
    // The LINE has the length 72.11 and the direction (3,2)/sqrt(13).
    let u = [3. / 13_f64.sqrt(), 2. / 13_f64.sqrt()];
    let bevel = [[0., 0., 0.], [60., 0., 0.], [60., 35., 0.], [60. - 5. * u[0], 40. - 5. * u[1], 0.], [0., 0., 0.]];
    both_orders(path(), line([0., 0.], [60., 40.]), json!({"op": "chamfer", "distance": 5}), picks, &bevel);
    // Half of the corner angle has the tangent t, so a fillet of radius 3 starts 3/t before it.
    let t = (u[0].atan2(u[1]) / 2.).tan();
    let d = 3. / t;
    let bulge = ((std::f64::consts::PI - 2. * t.atan()) / 4.).tan();
    let round = [[0., 0., 0.], [60., 0., 0.], [60., 40. - d, bulge], [60. - d * u[0], 40. - d * u[1], 0.], [0., 0., 0.]];
    both_orders(path(), line([60., 40.], [0., 0.]), json!({"op": "fillet", "radius": 3}), picks, &round);
}

/// The far end of the LINE and the old vertices are the same numbers as before, so an object that
/// starts there still joins without a tolerance.
#[test]
fn the_ends_that_stay_are_not_rounded() {
    let bits = |v: &V| v.map(f64::to_bits);
    for ext in ["dxf", "dwg"] {
        for k in 0..12 {
            let part = |n: i32, m: i32, d: f64| f64::from(k * n % m) / d;
            let far = [-part(71, 89, 13.) - 1. / 3., part(29, 83, 3.) + 9.1];
            let near = [part(37, 101, 7.) + 10.3, part(53, 97, 55.) - 0.05];
            let mut points = vec![[-20.1, -part(17, 23, 7.) - 7.7], [0.1, 1e-3 / 7.], [10.1, 0.2]];
            let mut bulges = vec![1. / 3., 0., 0.];
            let first = k % 2 == 1;
            if first {
                points.reverse();
                bulges = vec![0., -1. / 3., 0.];
            }
            for (from, to) in [(near, far), (far, near)] {
                let dir = hermetic_tempdir();
                let next = line(far, [far[0] - 15., far[1]]);
                let poly = json!({"type": "polyline", "points": points, "bulges": bulges});
                let (src, ids) = create(dir.path(), ext, json!([poly, line(from, to), next]));
                let before = read(&src);
                let Some(EntityType::Line(drawn)) = entity(&before, &ids[1]) else { panic!() };
                let end = if from == far { drawn.start } else { drawn.end };
                for op in [json!({"op": "fillet", "radius": 0.1}), json!({"op": "fillet", "radius": 0}),
                    json!({"op": "chamfer", "distance": 0.1, "distance2": 0.2})] {
                    let mut op = op;
                    op["handles"] = json!([ids[0], ids[1]]);
                    op["picks"] = json!([[5.1, 0.1], far]);
                    let (out, result) = try_edit(&src, json!({"operations": [op]}));
                    let what = format!("{ext} {k} {op}");
                    assert_eq!(result["ok"], true, "{what}: {result}");
                    let (old, mut new) = (vertices(&before, &ids[0]), vertices(&read(&out), &ids[0]));
                    let mut kept: Vec<_> = old.iter().collect();
                    if first {
                        kept.remove(0);
                        new.reverse();
                        kept.reverse();
                    } else {
                        kept.pop();
                    }
                    assert_eq!(new.last().map(bits), Some(bits(&[end.x, end.y, 0.])), "{what}");
                    for (new, old) in new.iter().zip(kept) {
                        assert_eq!(bits(new), bits(old), "{what}");
                    }
                    let order = if first { [&ids[2], &ids[0]] } else { [&ids[0], &ids[2]] };
                    let join = json!({"op": "join", "handles": order});
                    let (_, joined) = try_edit(&src, json!({"operations": [op, join]}));
                    assert_eq!(joined["ok"], true, "{what}: {joined}");
                }
            }
        }
    }
}

#[test]
fn a_property_of_the_line_is_never_lost() {
    let with = |mut item: Value, key: &str, value: Value| {
        item[key] = value;
        item
    };
    let base = || line([60., 40.], [20., 40.]);
    for ext in ["dxf", "dwg"] {
        let dir = hermetic_tempdir();
        let poly = with(path(), "layer", json!("WALL"));
        let (src, ids) = create(dir.path(), ext, json!([poly, with(base(), "layer", json!("EDGE"))]));
        for order in [[0, 1], [1, 0]] {
            let mut op = json!({"op": "fillet", "radius": 5, "handles": order.map(|i: usize| &ids[i])});
            assert_refused(&src, op.clone(), "same layer");
            op["layer"] = json!("MISSING");
            assert_refused(&src, op.clone(), "unknown layer MISSING");
            for name in ["WALL", "EDGE", "0"] {
                op["layer"] = json!(name);
                let (out, result) = try_edit(&src, json!({"operations": [op]}));
                assert_eq!(result["ok"], true, "{result}");
                let after = read(&out);
                assert_eq!(entity(&after, &ids[0]).unwrap().common().layer, name);
                assert!(entity(&after, &ids[1]).is_none());
            }
        }
        for (key, value) in [("color", json!(3)), ("lineweight", json!(50))] {
            let dir = hermetic_tempdir();
            let (src, ids) = create(dir.path(), ext, json!([path(), with(base(), key, value)]));
            for layer in [Value::Null, json!("WALL")] {
                let op = json!({"op": "chamfer", "distance": 5, "handles": ids, "layer": layer});
                assert_refused(&src, op, "compatible");
            }
        }
    }
    // The kind of color matters as well: its name in a color book is not in the ACI number.
    let dir = hermetic_tempdir();
    let (src, ids) = create(dir.path(), "dxf", json!([path(), base()]));
    let mut doc = read(&src);
    for id in &ids {
        entity_mut(&mut doc, id).common_mut().color = Color::from_rgb(1, 2, 3);
    }
    entity_mut(&mut doc, &ids[1]).common_mut().color_name = Some("BOOK$ONE".into());
    write(&src, &doc);
    assert_refused(&src, json!({"op": "fillet", "radius": 5, "handles": ids}), "compatible");
}

#[test]
fn the_polyline_keeps_its_data_and_the_line_must_have_none() {
    for ext in ["dxf", "dwg"] {
        for owner in [0, 1] {
            let dir = hermetic_tempdir();
            let (src, ids) = create(dir.path(), ext, json!([path(), line([60., 40.], [20., 40.])]));
            let mut doc = read(&src);
            let mut app = AppId::new("MYAPP");
            app.handle = doc.allocate_handle();
            doc.app_ids.add(app).unwrap();
            let mut record = ExtendedDataRecord::new("MYAPP");
            record.values = vec![XDataValue::String("wall 12".into())];
            entity_mut(&mut doc, &ids[owner]).common_mut().extended_data.add_record(record);
            write(&src, &doc);
            let op = json!({"op": "fillet", "radius": 5, "handles": ids});
            if owner == 1 {
                assert_refused(&src, op, "XDATA");
                continue;
            }
            let (out, result) = try_edit(&src, json!({"operations": [op]}));
            assert_eq!(result["ok"], true, "{result}");
            let after = read(&out);
            let data = &entity(&after, &ids[0]).unwrap().common().extended_data;
            assert_eq!(data.get_record("MYAPP").unwrap().values, [XDataValue::String("wall 12".into())]);
        }
    }
}

#[test]
fn unsupported_shapes_are_refused() {
    let top = line([60., 40.], [20., 40.]);
    let poly = |extra: Value| {
        let mut p = path();
        for (key, value) in extra.as_object().unwrap() {
            p[key] = value.clone();
        }
        p
    };
    let picks = json!([[60, 20], [30, 40]]);
    let cases = [
        (poly(json!({"closed": true})), top.clone(), json!(5), picks.clone(), "open LWPOLYLINE"),
        (poly(json!({"bulges": [0, 0.5, 0]})), top.clone(), json!(5), Value::Null, "is an arc"),
        (poly(json!({"bulges": [0, 0.5, 0]})), top.clone(), json!(5), json!([[68, 20], [30, 40]]), "is an arc"),
        (poly(json!({"width": 2})), top.clone(), json!(5), picks.clone(), "width"),
        (poly(json!({"widths": [[1, 1], [0, 0], [0, 0]]})), top.clone(), json!(5), picks.clone(), "width"),
        (path(), line([80., 0.], [80., 40.]), json!(5), json!([[60, 20], [80, 20]]), "parallel"),
        (path(), line([60., 45.], [60., 90.]), json!(5), json!([[60, 20], [60, 80]]), "parallel"),
        (path(), top.clone(), json!(-1), picks.clone(), "radius"),
        // 40 of the LINE and 40 of the last segment are left.
        (path(), top.clone(), json!(40), picks.clone(), "exceeds available"),
        (path(), line([60., 40.], [50., 40.]), json!(12), json!([[60, 20], [52, 40]]), "exceeds available line"),
        (path(), line([60., 40.], [-20., 40.]), json!(41), json!([[60, 20], [0, 40]]), "exceeds available polyline"),
        // The corner is on the extension of the last segment, below its inner vertex.
        (path(), line([60., -20.], [20., -20.]), json!(5), json!([[60, 20], [30, -20]]), "inner vertex"),
    ];
    for (poly, line, radius, picks, reason) in cases {
        for order in [[0, 1], [1, 0]] {
            let dir = hermetic_tempdir();
            let (src, ids) = create(dir.path(), "dxf", json!([poly, line]));
            let mut op = json!({"op": "fillet", "radius": radius, "handles": order.map(|i: usize| &ids[i])});
            if !picks.is_null() {
                op["picks"] = json!(order.map(|i: usize| &picks[i]));
            }
            assert_refused(&src, op, reason);
        }
    }
    let dir = hermetic_tempdir();
    let (src, ids) = create(dir.path(), "dxf", json!([path(), top]));
    // 40 of each object are available.
    for (distance, distance2, reason) in [(40, 5, "exceeds available polyline"), (5, 40, "exceeds available line")] {
        let op = json!({"op": "chamfer", "distance": distance, "distance2": distance2, "handles": ids, "picks": picks});
        assert_refused(&src, op, reason);
    }
    assert_refused(&src, json!({"op": "chamfer", "distance": 0, "handles": ids, "picks": picks}), "distance");
    assert_refused(&src, json!({"op": "fillet", "radius": 5, "handles": ids, "all": true}), "all=true");
}

#[test]
fn shapes_that_only_other_programs_write_are_refused() {
    let set: [(&str, usize, fn(&mut EntityType)); 7] = [
        ("vertex identifiers", 0, |e| if let EntityType::LwPolyline(p) = e { p.vertices[1].vertex_id = 7 }),
        ("XY entity", 0, |e| if let EntityType::LwPolyline(p) = e { p.elevation = 3. }),
        ("thickness", 0, |e| if let EntityType::LwPolyline(p) = e { p.thickness = 3. }),
        ("XY entity", 0, |e| if let EntityType::LwPolyline(p) = e { p.normal = Vector3::new(0., 0.6, -0.8) }),
        ("thickness", 1, |e| if let EntityType::Line(l) = e { l.thickness = 3. }),
        ("XY entity", 1, |e| if let EntityType::Line(l) = e { l.end.z = 3. }),
        ("XY entity", 1, |e| if let EntityType::Line(l) = e { l.normal = Vector3::new(0.6, 0., 0.8) }),
    ];
    for (reason, owner, change) in set {
        let dir = hermetic_tempdir();
        let (src, ids) = create(dir.path(), "dwg", json!([path(), line([60., 40.], [20., 40.])]));
        let mut doc = read(&src);
        change(entity_mut(&mut doc, &ids[owner]));
        write(&src, &doc);
        assert_refused(&src, json!({"op": "fillet", "radius": 5, "handles": ids}), reason);
    }
}

/// With the extrusion (0,0,-1), the point (x, y) of a polyline is (-x, y) in the drawing and its
/// bulges turn the other way; a LINE is stored in drawing coordinates either way. Such objects
/// join as they are seen in the drawing, and the polyline keeps its extrusion.
#[test]
fn objects_seen_from_below_join_as_they_are_seen() {
    let left = [[0., 0., 0.], [60., 0., 0.], [60., 30., ROUND], [50., 40., 0.], [20., 40., 0.]];
    for ext in ["dxf", "dwg"] {
        for which in [vec![0], vec![1], vec![0, 1]] {
            let dir = hermetic_tempdir();
            let (src, ids) = create(dir.path(), ext, json!([path(), line([60., 40.], [20., 40.])]));
            let mut doc = read(&src);
            for &i in &which {
                match entity_mut(&mut doc, &ids[i]) {
                    EntityType::LwPolyline(p) => {
                        for v in &mut p.vertices {
                            (v.location.x, v.bulge) = (-v.location.x, -v.bulge);
                        }
                        p.normal = -Vector3::UNIT_Z;
                    }
                    EntityType::Line(l) => l.normal = -Vector3::UNIT_Z,
                    other => panic!("{other:?}"),
                }
            }
            write(&src, &doc);
            let what = format!("{ext} {which:?}");
            let op = json!({"op": "fillet", "radius": 10, "handles": ids, "picks": [[60., 20.], [30., 40.]]});
            let (out, result) = try_edit(&src, json!({"operations": [op]}));
            assert_eq!(result["ok"], true, "{what}: {result}");
            let after = read(&out);
            let below = which.contains(&0);
            let Some(EntityType::LwPolyline(p)) = entity(&after, &ids[0]) else { panic!("{what}") };
            assert_eq!(p.normal, if below { -Vector3::UNIT_Z } else { Vector3::UNIT_Z }, "{what}");
            let mirror = if below { -1. } else { 1. };
            let seen: Vec<V> = vertices(&after, &ids[0]).iter().map(|v| [mirror * v[0], v[1], mirror * v[2]]).collect();
            assert_vertices(&seen, &left, &what);
            assert!(entity(&after, &ids[1]).is_none(), "{what}");
        }
    }
}

#[test]
fn the_line_is_deleted_only_when_nothing_needs_it() {
    let pair = || json!([path(), line([60., 40.], [20., 40.])]);
    let fillet = |ids: &[String]| json!({"op": "fillet", "radius": 5, "handles": ids[..2]});
    // A group, with and without the reactor on its members.
    for owner in [0, 1] {
        for linked in [false, true] {
            let dir = hermetic_tempdir();
            let (src, ids) = create(dir.path(), "dwg", pair());
            let mut doc = read(&src);
            let member = Handle::new(u64::from_str_radix(&ids[owner], 16).unwrap());
            let group = doc.allocate_handle();
            let mut g = Group::new("PAIR");
            (g.handle, g.owner) = (group, doc.header.acad_group_dict_handle);
            g.entities.push(member);
            doc.objects.insert(group, ObjectType::Group(g));
            let dict = doc.header.acad_group_dict_handle;
            if let Some(ObjectType::Dictionary(d)) = doc.objects.get_mut(&dict) {
                d.add_entry("PAIR", group);
            }
            if linked {
                entity_mut(&mut doc, &ids[owner]).common_mut().reactors.push(group);
            }
            write(&src, &doc);
            let (out, result) = try_edit(&src, json!({"operations": [fillet(&ids)]}));
            // Only the removal of a member changes a group. An unlinked group still lists the polyline.
            let allowed = owner == 0 && !linked;
            assert_eq!(result["ok"], json!(allowed), "{owner} {linked}: {result}");
            assert_eq!(out.exists(), allowed);
        }
    }
    // The boundary of an associative hatch, with and without the reactor.
    for owner in [0, 1] {
        for linked in [false, true] {
            let dir = hermetic_tempdir();
            let mut items = pair();
            let fill = json!({"type": "hatch", "pattern": "SOLID", "points": [[0, 0], [60, 0], [60, 40], [20, 40]]});
            items.as_array_mut().unwrap().push(fill);
            let (src, ids) = create(dir.path(), "dwg", items);
            let mut doc = read(&src);
            let [edge, hatch] = [owner, 2].map(|i| Handle::new(u64::from_str_radix(&ids[i], 16).unwrap()));
            let EntityType::Hatch(h) = entity_mut(&mut doc, &ids[2]) else { panic!("no hatch") };
            h.is_associative = true;
            h.paths[0].boundary_handles = vec![edge];
            if linked {
                entity_mut(&mut doc, &ids[owner]).common_mut().reactors.push(hatch);
            }
            write(&src, &doc);
            let (out, result) = try_edit(&src, json!({"operations": [fillet(&ids)]}));
            // As in every edit, only the default mode may drop the link, and it says so.
            assert_eq!(result["ok"], true, "{owner} {linked}: {result}");
            assert_eq!(result["degraded_reasons"], json!(["association_detached_fallback(1)"]));
            std::fs::remove_file(&out).unwrap();
            let spec = src.with_file_name("edit.json");
            let strict = run(&["annotate", path_str(&src), "--edit", path_str(&spec), "-o", path_str(&out), "--strict-lossless"]);
            assert_eq!(strict["ok"], false, "{owner} {linked}: {strict}");
            assert!(!out.exists());
        }
    }
    // A dimension measures the LINE.
    let dir = hermetic_tempdir();
    let (src, ids) = create(dir.path(), "dwg", pair());
    let mut doc = read(&src);
    let measured = Handle::new(u64::from_str_radix(&ids[1], 16).unwrap());
    let (a, b) = (Vector3::new(60., 40., 0.), Vector3::new(20., 40., 0.));
    let mut dim = DimensionAligned::new(a, b);
    dim.set_offset(10.);
    dim.base.definition_point = dim.definition_point;
    let id = doc.add_entity(EntityType::Dimension(Box::new(Dimension::Aligned(dim)))).unwrap();
    doc.build_dimension_block(id).unwrap();
    doc.associate_dimension_point(id, 0, measured, DimensionOsnap::Start).unwrap();
    doc.associate_dimension_point(id, 1, measured, DimensionOsnap::End).unwrap();
    write(&src, &doc);
    try_edit(&src, json!({"operations": [fillet(&ids)]}));
    let (spec, out) = (src.with_file_name("edit.json"), src.with_file_name("strict.dwg"));
    let strict = run(&["annotate", path_str(&src), "--edit", path_str(&spec), "-o", path_str(&out), "--strict-lossless"]);
    assert!(strict["message"].as_str().unwrap().contains("protected reactor"), "{strict}");
    assert!(!out.exists());
    // A locked layer.
    for owner in [0, 1] {
        let dir = hermetic_tempdir();
        let mut items = pair();
        items[owner]["layer"] = json!("WALL");
        let (src, ids) = create(dir.path(), "dwg", items);
        let mut doc = read(&src);
        doc.layers.get_mut("WALL").unwrap().lock();
        write(&src, &doc);
        let mut op = fillet(&ids);
        assert_refused(&src, op.clone(), "locked");
        op["layer"] = json!("0");
        assert_refused(&src, op, "locked");
    }
    let dir = hermetic_tempdir();
    let (src, ids) = create(dir.path(), "dwg", pair());
    let mut doc = read(&src);
    doc.layers.get_mut("WALL").unwrap().lock();
    write(&src, &doc);
    let mut op = fillet(&ids);
    op["layer"] = json!("WALL");
    assert_refused(&src, op.clone(), "locked");
    op.as_object_mut().unwrap().remove("layer");
    op["on_association"] = json!("preserve");
    let (out, result) = try_edit(&src, json!({"operations": [op]}));
    assert_eq!(result["ok"], false, "{result}");
    assert!(!out.exists());
}

/// Later operations use the polyline by its old name or by the `id` of the corner.
#[test]
fn draw_order_names_and_history_follow_the_merge() {
    for ext in ["dxf", "dwg"] {
        let dir = hermetic_tempdir();
        let circle = json!({"type": "circle", "center": [30, 20], "radius": 5});
        let (src, ids) = create(dir.path(), ext, json!([path(), line([60., 40.], [20., 40.]), circle]));
        let ops = json!([
            {"op": "draw_order", "handles": [ids[1], ids[0]], "to": "front"},
            {"op": "fillet", "id": "all", "handles": [ids[1], ids[0]], "radius": 10},
            {"op": "offset", "id": "inside", "ref": "all", "distance": 1, "side": "left"},
            {"op": "extend", "handle_hex": ids[0], "to": "edge", "end": "end"}
        ]);
        let mut all = vec![json!({"op": "add", "id": "edge", "type": "line", "from": [10, 0], "to": [10, 90]})];
        all.extend(ops.as_array().unwrap().iter().cloned());
        let (out, result) = try_edit(&src, json!({"operations": all}));
        assert_eq!(result["ok"], true, "{result}");
        let expected = [[0., 0., 0.], [60., 0., 0.], [60., 30., ROUND], [50., 40., 0.], [10., 40., 0.]];
        assert_vertices(&vertices(&read(&out), &ids[0]), &expected, ext);
        assert_eq!(result["changes"][2]["id"], "all");

        let script = format!("return cad.open({:?}).rawEntities({{lineage: true}});", path_str(&out));
        let rows = run(&["eval", "--workspace", path_str(dir.path()), "--code", &script]);
        let rows = rows["result"].as_array().unwrap();
        let poly = rows.iter().find(|r| r["handle"] == json!(ids[0])).unwrap();
        assert_eq!(poly["lineage"]["parents"].as_array().unwrap().len(), 2, "{poly}");
        assert!(rows.iter().all(|r| r["handle"] != json!(ids[1])));

        // The name of the LINE has no object any more.
        let gone = json!({"operations": [
            {"op": "fillet", "handles": ids[..2], "radius": 10},
            {"op": "set", "handle_hex": ids[1], "color": 1}]});
        let (out, result) = try_edit(&src, gone);
        assert_eq!(result["ok"], false, "{result}");
        assert!(!out.exists());
    }
}

#[test]
fn size_and_place_do_not_matter() {
    for (size, [ox, oy]) in [(1e-6, [0., 0.]), (1e9, [0., 0.]), (1., [4.5e5, 4.2e6]), (0.01, [1e7, -1e7])] {
        let at = |x: f64, y: f64| [ox + size * x, oy + size * y];
        let dir = hermetic_tempdir();
        let poly = json!({"type": "polyline", "points": [at(0., 0.), at(60., 0.), at(60., 40.)]});
        let (src, ids) = create(dir.path(), "dwg", json!([poly, line(at(60., 40.), at(20., 40.))]));
        let op = json!({"op": "fillet", "radius": 10. * size, "handles": ids});
        let (out, result) = try_edit(&src, json!({"operations": [op]}));
        assert_eq!(result["ok"], true, "{size} {ox}: {result}");
        let actual = vertices(&read(&out), &ids[0]);
        let tolerance = 1e-12 * (size * 60. + ox.abs().max(oy.abs()));
        for (v, [x, y, bulge]) in actual.iter().zip([[0., 0., 0.], [60., 0., 0.], [60., 30., ROUND], [50., 40., 0.], [20., 40., 0.]]) {
            let p = at(x, y);
            assert!((v[0] - p[0]).hypot(v[1] - p[1]) <= tolerance, "{size} {ox}: {actual:?}");
            assert!((v[2] - bulge).abs() < 1e-6, "{size} {ox}: {actual:?}");
        }
        assert_eq!(actual.len(), 5);
        let op = json!({"op": "fillet", "radius": 41. * size, "handles": ids});
        assert_refused(&src, op, "exceeds available");
    }
}

#[test]
fn a_script_draws_and_edits_the_same_corner() {
    let dir = hermetic_tempdir();
    let script = r#"
const d = new cad.Drawing({ units: "mm" });
d.polyline([[0, 0], [60, 0], [60, 40]], { id: "p" });
d.line([60, 40], [20, 40], { id: "l" });
d.fillet("l", "p", 10, { id: "round", picks: [[30, 40], [60, 20]] });
d.line([20, 40], [20, 90], { id: "m" });
d.chamfer("round", "m", 5, { distance2: 8, picks: [[30, 40], [20, 80]] });
d.save("new.dxf");
d.save("new.dwg");
const row = cad.open("new.dwg").rawEntities()[0];
const tx = cad.open("new.dwg").beginEdit();
tx.line([0, 0], [0, 50], { id: "n" });
tx.fillet(row.handle, "n", 5, { picks: [[30, 0], [0, 30]] });
tx.commit("edited.dwg");
const spec = cad.open("edited.dwg").rawEntities().length;
return [row.handle, spec];
"#;
    let result = run(&["eval", "--workspace", path_str(dir.path()), "--code", script]);
    assert_eq!(result["result"][1], 1, "{result}");
    let h = result["result"][0].as_str().unwrap();
    let mut expected = vec![
        [0., 0., 0.], [60., 0., 0.], [60., 30., ROUND], [50., 40., 0.], [25., 40., 0.], [20., 48., 0.], [20., 90., 0.],
    ];
    for name in ["new.dxf", "new.dwg"] {
        assert_vertices(&vertices(&read(&dir.path().join(name)), h), &expected, name);
    }
    expected.splice(0..1, [[0., 50., 0.], [0., 5., ROUND], [5., 0., 0.]]);
    assert_vertices(&vertices(&read(&dir.path().join("edited.dwg")), h), &expected, "edited.dwg");

    let png = dir.path().join("out.png");
    let drawn = run(&["render", path_str(&dir.path().join("edited.dwg")), "-o", path_str(&png)]);
    assert!(png.exists(), "{drawn}");
    let rows = run(&["query", path_str(&dir.path().join("edited.dwg")), "--type", "LWPOLYLINE"]);
    assert!(rows.to_string().contains(h), "{rows}");
}
