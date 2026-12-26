#![cfg(feature = "cli")]
//! `join` with `"result": "line"` (#610): LINEs of one straight line become the first LINE.
//! Without `result` a join still gives an LWPOLYLINE.

use acadrust::{CadDocument, Color, DwgReader, DwgWriter, DxfReader, DxfWriter, EntityType, Handle, Vector3};
use serde_json::{json, Value};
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

fn create(dir: &Path, ext: &str, entities: &Value) -> PathBuf {
    let (input, out) = (dir.join("create.json"), dir.join("source").with_extension(ext));
    std::fs::write(&input, json!({"units": "mm", "entities": entities}).to_string()).unwrap();
    let created = run(&["annotate", "--create", path_str(&input), "-o", path_str(&out)]);
    assert_eq!(created["ok"], true, "{created}");
    out
}

fn line(from: P, to: P) -> Value {
    json!({"type": "line", "from": from, "to": to})
}

fn lines(points: &[(P, P)]) -> Value {
    points.iter().map(|&(a, b)| line(a, b)).collect()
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
fn assert_refused(src: &Path, request: Value, reason: &str) {
    let (out, result) = try_edit(src, request.clone());
    let message = result["message"].as_str().unwrap_or_default();
    assert!(message.contains(reason), "expected {reason:?}: {request} {result}");
    assert!(!out.exists());
}

fn hex(h: Handle) -> String {
    format!("{:X}", h.value())
}

/// Handles in the order in which the entities were created.
fn handles(doc: &CadDocument) -> Vec<String> {
    let mut all: Vec<_> = doc.entities().filter(|e| !matches!(e, EntityType::Viewport(_))).map(|e| e.common().handle).collect();
    all.sort();
    all.into_iter().map(hex).collect()
}

fn ends(doc: &CadDocument, h: &str) -> (P, P) {
    match doc.get_entity(Handle::new(u64::from_str_radix(h, 16).unwrap())) {
        Some(EntityType::Line(l)) => ([l.start.x, l.start.y], [l.end.x, l.end.y]),
        other => panic!("expected LINE {h}: {other:?}"),
    }
}

fn join(ids: &[String]) -> Value {
    json!({"op": "join", "handles": ids, "result": "line"})
}

/// Joins all `points` in this order and returns the ends of the one LINE left.
#[track_caller]
fn joined(ext: &str, points: &[(P, P)]) -> (P, P) {
    let dir = hermetic_tempdir();
    let src = create(dir.path(), ext, &lines(points));
    let ids = handles(&read(&src));
    let (out, result) = try_edit(&src, json!({"operations": [join(&ids)]}));
    assert_eq!(result["ok"], true, "{points:?}: {result}");
    let after = read(&out);
    assert_eq!(handles(&after), ids[..1]);
    ends(&after, &ids[0])
}

#[test]
fn the_first_line_grows_and_the_others_go() {
    for ext in ["dwg", "dxf"] {
        let dir = hermetic_tempdir();
        let mut parts = [line([0., 0.], [50., 0.]), line([50., 0.], [100., 0.]), line([0., 9.], [9., 9.])];
        for part in &mut parts[..2] {
            part["color"] = json!(3);
            part["lineweight"] = json!(50);
        }
        let src = create(dir.path(), ext, &json!(parts));
        let before = read(&src);
        let ids = handles(&before);
        let request = |expected: Value| json!({"operations": [join(&ids[..2])], "expected_changes": expected});
        let (out, result) = try_edit(&src, request(json!({"modified": [ids[0]], "removed": [ids[1]]})));
        assert_eq!(result["ok"], true, "{result}");
        let after = read(&out);

        // Only the end point differs.
        let first = Handle::new(u64::from_str_radix(&ids[0], 16).unwrap());
        let mut expected = before.get_entity(first).unwrap().clone();
        let EntityType::Line(l) = &mut expected else { panic!("{expected:?}") };
        l.end = Vector3::new(100., 0., 0.);
        let mut actual = after.get_entity(first).unwrap().clone();
        expected.common_mut().raw_record = None;
        actual.common_mut().raw_record = None;
        assert_eq!(actual, expected);
        assert_eq!(handles(&after), [ids[0].clone(), ids[2].clone()]);
        assert_eq!(ends(&after, &ids[2]), ([0., 9.], [9., 9.]));

        let impact = &result["impact"];
        assert_eq!(impact["modified"], json!([ids[0]]));
        assert_eq!(impact["removed"], json!([ids[1]]));
        assert_eq!(impact["added"], json!([]));
        assert_eq!(result["changes"][0]["handle_hex"], json!(ids[0]));
        assert_eq!(result["changes"][0]["removed_handles"], json!([ids[1]]));
        assert!(result["changes"][0].get("new_handle_hex").is_none());
        for wrong in [json!({"modified": [ids[0]]}), json!({"removed": [ids[0], ids[1]], "added": ["x"]})] {
            let (_, result) = try_edit(&src, request(wrong));
            assert_eq!(result["ok"], false, "{result}");
        }
    }
}

/// The result keeps the direction in which the first LINE was drawn.
#[test]
fn sources_may_be_drawn_in_any_direction() {
    let (a, b, c, d) = ([0., 0.], [3., 1.], [6., 2.], [12., 4.]);
    let turn = |(p, q): (P, P), yes: bool| if yes { (q, p) } else { (p, q) };
    for bits in 0..8 {
        let [r0, r1, r2] = [0, 1, 2].map(|i| bits >> i & 1 == 1);
        let expected = turn((a, d), r0);
        assert_eq!(joined("dwg", &[turn((a, b), r0), turn((b, c), r1), turn((c, d), r2)]), expected, "{bits}");
        // The same chain, named from its other end.
        let from_end = turn((d, a), !r2);
        assert_eq!(joined("dxf", &[turn((c, d), r2), turn((b, c), r1), turn((a, b), r0)]), from_end, "{bits}");
    }
}

#[test]
fn without_result_a_join_is_still_a_polyline() {
    let dir = hermetic_tempdir();
    let src = create(dir.path(), "dwg", &lines(&[([0., 0.], [50., 0.]), ([50., 0.], [100., 0.])]));
    let ids = handles(&read(&src));
    let (out, result) = try_edit(&src, json!({"operations": [{"op": "join", "handles": ids}]}));
    assert_eq!(result["ok"], true, "{result}");
    let after = read(&out);
    let new = result["changes"][0]["new_handle_hex"].as_str().unwrap();
    assert_eq!(handles(&after), [new]);
    assert!(!ids.contains(&new.to_owned()));
    let poly = after.entities().find_map(|e| match e {
        EntityType::LwPolyline(p) => Some(p.vertices.len()),
        _ => None,
    });
    assert_eq!(poly, Some(3));
    assert_eq!(result["changes"][0]["removed_handles"], json!(ids));

    for (value, reason) in [
        (json!("polyline"), "unknown variant `polyline`"),
        (json!("LINE"), "unknown variant `LINE`"),
        (json!(""), "unknown variant"),
        (json!(1), "invalid type"),
        (json!(true), "invalid type"),
        (Value::Null, "invalid type"),
    ] {
        let mut op = join(&ids);
        op["result"] = value;
        assert_refused(&src, json!({"operations": [op]}), reason);
    }
}

#[test]
fn anything_but_one_straight_chain_is_refused() {
    let first = ([0., 0.], [50., 0.]);
    let (chain, straight, back) = ("unique matching endpoints", "one straight line", "fold back");
    let cases: [(&[(P, P)], &str); 10] = [
        (&[first, ([50.001, 0.], [100., 0.])], chain),
        (&[first, ([49.999, 0.], [100., 0.])], chain),
        (&[first, ([10., 0.], [20., 0.])], chain),
        (&[first, ([50., 0.], [20., 0.])], back),
        (&[first, ([50., 0.], [-20., 0.])], back),
        (&[first, first], "fold back"),
        (&[first, ([100., 0.], [150., 0.]), ([50., 0.], [100., 0.])], chain),
        (&[first, ([50., 0.], [100., 1.])], straight),
        (&[first, ([50., 0.], [50., 50.])], straight),
        (&[first, ([50., 0.], [25., 40.]), ([25., 40.], [0., 0.])], "close"),
    ];
    for (points, reason) in cases {
        let dir = hermetic_tempdir();
        let src = create(dir.path(), "dwg", &lines(points));
        let ids = handles(&read(&src));
        assert_refused(&src, json!({"operations": [join(&ids)]}), reason);
    }

    let next = line([50., 0.], [100., 0.]);
    let mut colored = next.clone();
    colored["color"] = json!(1);
    let mut heavy = next.clone();
    heavy["lineweight"] = json!(50);
    let polyline = json!({"type": "polyline", "points": [[50, 0], [100, 0]]});
    let arc = json!({"type": "arc", "center": [60, 0], "radius": 10, "start_deg": 180, "end_deg": 270});
    let (only, same) = ("only LINE", "compatible");
    for (item, reason) in [(colored, same), (heavy, same), (polyline, only), (arc, only)] {
        let dir = hermetic_tempdir();
        let src = create(dir.path(), "dwg", &json!([line(first.0, first.1), item]));
        let ids = handles(&read(&src));
        assert_refused(&src, json!({"operations": [join(&ids)]}), reason);
        let reversed: Vec<_> = ids.iter().rev().cloned().collect();
        assert_refused(&src, json!({"operations": [join(&reversed)]}), reason);
    }
}

#[test]
fn a_line_off_the_xy_plane_is_refused() {
    for ext in ["dwg", "dxf"] {
        for heights in [[0., 5.], [5., 5.]] {
            let dir = hermetic_tempdir();
            let src = create(dir.path(), ext, &lines(&[([0., 0.], [50., 0.]), ([50., 0.], [100., 0.])]));
            let mut doc = read(&src);
            for (e, z) in doc.entities_mut().filter(|e| matches!(e, EntityType::Line(_))).zip(heights) {
                if let EntityType::Line(l) = e {
                    (l.start.z, l.end.z) = (z, z);
                }
                e.common_mut().raw_record = None;
            }
            if ext == "dwg" {
                DwgWriter::write_to_file(&src, &doc).unwrap();
            } else {
                DxfWriter::new(&doc).write_to_file(&src).unwrap();
            }
            let ids = handles(&read(&src));
            assert_refused(&src, json!({"operations": [join(&ids)]}), "XY");
        }
    }
}

/// Thirds are rounded, so the corners are not exactly on the line. A bend of one part in a
/// million is no rounding at any size.
#[test]
fn straight_is_relative_to_the_size() {
    for (size, [ox, oy]) in
        [(1e-6, [0., 0.]), (1e-3, [0., 0.]), (1., [0., 0.]), (1e9, [0., 0.]), (100., [4.5e5, 4.2e6]), (1., [1e7, -1e7])]
    {
        let at = |t: f64, bend: f64| [ox + size * (0.7 * t - 0.3 * bend), oy + size * (0.3 * t + 0.7 * bend)];
        let points = |bend| {
            let (a, b, c, d) = (at(0., 0.), at(1. / 3., bend), at(2. / 3., 0.), at(1., 0.));
            [(a, b), (c, b), (c, d)]
        };
        for ext in ["dwg", "dxf"] {
            assert_eq!(joined(ext, &points(0.)), (at(0., 0.), at(1., 0.)), "{size} {ox}");
            let dir = hermetic_tempdir();
            let src = create(dir.path(), ext, &lines(&points(1e-6)));
            let ids = handles(&read(&src));
            assert_refused(&src, json!({"operations": [join(&ids)]}), "one straight line");
        }
    }
}

/// A short piece stays close to a long line at any angle.
#[test]
fn a_short_piece_must_have_the_same_direction() {
    for (at, end) in [(1e3, [1e3 + 1e-6, 1e-6]), (1e6, [1e6 + 1e-5, 9.9e-4]), (1e3, [1e3 + 1., 1e-6])] {
        for turned in [false, true] {
            let dir = hermetic_tempdir();
            let mut points = [([0., 0.], [at, 0.]), ([at, 0.], end)];
            if turned {
                points.reverse();
            }
            let src = create(dir.path(), "dwg", &lines(&points));
            let ids = handles(&read(&src));
            assert_refused(&src, json!({"operations": [join(&ids)]}), "one straight line");
        }
    }
    assert_eq!(joined("dwg", &[([0., 0.], [1e6, 0.]), ([1e6, 0.], [1e6 + 1e-3, 0.])]).1, [1e6 + 1e-3, 0.]);
}

#[test]
fn color_names_have_to_match() {
    let dir = hermetic_tempdir();
    let src = create(dir.path(), "dxf", &lines(&[([0., 0.], [50., 0.]), ([50., 0.], [100., 0.])]));
    let mut doc = read(&src);
    let named = doc.entities_mut().find(|e| matches!(e, EntityType::Line(_))).unwrap();
    named.common_mut().color = Color::from_rgb(1, 2, 3);
    named.common_mut().color_name = Some("BOOK$ONE".into());
    let color = named.common().color;
    for e in doc.entities_mut().filter(|e| matches!(e, EntityType::Line(_))) {
        e.common_mut().color = color;
        e.common_mut().raw_record = None;
    }
    DxfWriter::new(&doc).write_to_file(&src).unwrap();
    let ids = handles(&read(&src));
    assert_refused(&src, json!({"operations": [join(&ids)]}), "compatible");
}

#[test]
fn the_script_helper_passes_the_result_on() {
    let dir = hermetic_tempdir();
    let src = create(dir.path(), "dwg", &lines(&[([0., 0.], [50., 0.]), ([50., 0.], [100., 0.])]));
    let ids = handles(&read(&src));
    let out = dir.path().join("out.dwg");
    let eval = |result: &str| {
        let script = format!(
            "return cad.open({:?}).beginEdit().join({:?}, {{ result: {result:?} }}).commit({:?});",
            path_str(&src), ids, path_str(&out)
        );
        run(&["eval", "--workspace", path_str(dir.path()), "--code", &script])
    };
    let refused = eval("polyline");
    assert!(!out.exists() && refused.to_string().contains("unknown variant"), "{refused}");
    let done = eval("line");
    assert_eq!(ends(&read(&out), &ids[0]), ([0., 0.], [100., 0.]), "{done}");
}

/// `tolerance` allows a gap as in any join, but no bend.
#[test]
fn tolerance_is_only_for_the_ends() {
    let dir = hermetic_tempdir();
    let src = create(dir.path(), "dwg", &lines(&[([0., 0.], [50., 0.]), ([50.5, 0.], [100., 0.]), ([100., 0.5], [150., 0.5])]));
    let ids = handles(&read(&src));
    let request = |ids: &[String]| {
        let mut op = join(ids);
        op["tolerance"] = json!(1);
        json!({"operations": [op]})
    };
    let (out, result) = try_edit(&src, request(&ids[..2]));
    assert_eq!(result["ok"], true, "{result}");
    assert_eq!(ends(&read(&out), &ids[0]), ([0., 0.], [100., 0.]));
    assert_refused(&src, request(&ids[1..]), "one straight line");
}

#[test]
fn preserve_and_result_do_not_mix() {
    let dir = hermetic_tempdir();
    let src = create(dir.path(), "dwg", &lines(&[([0., 0.], [50., 0.]), ([50., 0.], [100., 0.])]));
    let ids = handles(&read(&src));
    let mut op = join(&ids);
    op["on_association"] = json!("preserve");
    assert_refused(&src, json!({"operations": [op.clone()]}), "result cannot be used with");
    op.as_object_mut().unwrap().remove("result");
    // The preserve path itself is as before: it only takes associated objects.
    assert_refused(&src, json!({"operations": [op]}), "preserve requires associated supports");
}

#[test]
fn break_and_join_restore_a_line_of_a_public_drawing() {
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/public_dwgs/sample_AC1018.dwg");
    let dir = hermetic_tempdir();
    let src = dir.path().join("source.dwg");
    std::fs::copy(fixture, &src).unwrap();
    let before = read(&src);
    let model = before.block_records.get("*Model_Space").unwrap().handle;
    let mut tried = 0;
    for e in before.entities().filter(|e| e.common().owner_handle == model) {
        let EntityType::Line(l) = e else { continue };
        // break does not take a line of a group.
        if !l.common.reactors.is_empty() {
            continue;
        }
        let h = hex(l.common.handle);
        let at = [l.start.x + (l.end.x - l.start.x) * 0.37, l.start.y + (l.end.y - l.start.y) * 0.37];
        let operations = json!([
            {"op": "break", "id": "part", "handle_hex": h, "at": at},
            {"op": "join", "refs": ["part.0", "part.1"], "result": "line"}
        ]);
        let (out, result) = try_edit(&src, json!({"operations": operations}));
        assert_eq!(result["ok"], true, "{h}: {result}");
        let after = read(&out);
        assert_eq!(ends(&after, &h), ends(&before, &h));
        assert_eq!(after.entities().count(), before.entities().count());
        tried += 1;
    }
    assert!(tried > 0);
}

#[test]
fn a_sheet_and_a_locked_layer() {
    let dir = hermetic_tempdir();
    let sheet = json!({"name": "A-101", "paper_mm": [420, 297],
        "viewports": [{"center": [200, 150], "size": [100, 100], "view_center": [0, 0], "scale": 1}]});
    let input = dir.path().join("create.json");
    let src = dir.path().join("source.dwg");
    let model = lines(&[([0., 0.], [50., 0.])]);
    std::fs::write(&input, json!({"units": "mm", "layouts": [sheet], "entities": model}).to_string()).unwrap();
    assert_eq!(run(&["annotate", "--create", path_str(&input), "-o", path_str(&src)])["ok"], true);
    let first = handles(&read(&src)).remove(0);
    let add = |id: &str, from: P, to: P| json!({"op": "add", "type": "line", "id": id, "layout": "A-101", "from": from, "to": to});
    let parts = [add("a", [0., 0.], [50., 0.]), add("b", [50., 0.], [100., 0.])];
    let both = json!({"op": "join", "id": "all", "refs": ["a", "b"], "result": "line"});
    let moved = json!({"op": "move", "ref": "all", "etype": "LINE", "delta": [1, 0]});
    let (out, result) = try_edit(&src, json!({"operations": [parts[0], parts[1], both, moved]}));
    assert_eq!(result["ok"], true, "{result}");
    let id = result["changes"][2]["handle_hex"].as_str().unwrap();
    assert_eq!(ends(&read(&out), id), ([1., 0.], [101., 0.]));
    assert_eq!(result["impact"]["added"], json!([id]));

    let mixed = json!({"op": "join", "handles": [first, "b"], "result": "line"});
    assert_refused(&src, json!({"operations": [parts[1], mixed]}), "layout");

    let dir = hermetic_tempdir();
    let locked = create(dir.path(), "dwg", &lines(&[([0., 0.], [50., 0.]), ([50., 0.], [100., 0.])]));
    let mut doc = read(&locked);
    doc.layers.get_mut("0").unwrap().lock();
    DwgWriter::write_to_file(&locked, &doc).unwrap();
    assert_refused(&locked, json!({"operations": [join(&handles(&doc))]}), "locked");
}
