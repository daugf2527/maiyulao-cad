#![cfg(feature = "cli")]
//! `set` with only a layer, color, linetype or lineweight changes objects that are linked to
//! others, and dimensions (#486). Their geometry and their links stay as they are.

use acadrust::{objects::ObjectType, CadDocument, Color, DwgReader, DxfReader, EntityType, Handle};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

pub mod support;
use support::{hermetic_cmd, hermetic_tempdir, path_str};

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

fn try_edit(dir: &Path, src: &Path, mut request: Value) -> (PathBuf, Value) {
    let query = run(&["query", path_str(src), "--instances", "--limit", "1"]);
    request["snapshot_version"] = query["snapshot_version"].clone();
    let spec = dir.join("edit.json");
    std::fs::write(&spec, request.to_string()).unwrap();
    let out = dir.join("out").with_extension(src.extension().unwrap());
    let _ = std::fs::remove_file(&out);
    let result = run(&["annotate", path_str(src), "--edit", path_str(&spec), "-o", path_str(&out)]);
    (out, result)
}

#[track_caller]
fn edit(dir: &Path, src: &Path, operations: Value) -> (CadDocument, Value) {
    let (out, result) = try_edit(dir, src, json!({ "operations": operations }));
    assert_eq!(result["ok"], true, "{result}");
    (read(&out), result)
}

#[track_caller]
fn assert_refused(dir: &Path, src: &Path, operation: Value, reason: &str) {
    let (out, result) = try_edit(dir, src, json!({ "operations": [operation] }));
    let message = result["message"].as_str().unwrap_or_default();
    assert!(message.contains(reason), "expected {reason:?}: {result}");
    assert!(!out.exists());
}

fn public(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/public_dwgs").join(name)
}

fn hex(h: Handle) -> String {
    format!("{:X}", h.value())
}

fn get<'a>(doc: &'a CadDocument, id: &str) -> &'a EntityType {
    doc.get_entity(Handle::new(u64::from_str_radix(id, 16).unwrap())).expect(id)
}

/// The first LINE in Model that has a reactor for which `wanted` is true.
fn linked_line(doc: &CadDocument, wanted: impl Fn(Option<&ObjectType>) -> bool) -> String {
    let model = doc.block_records.get("*Model_Space").unwrap().handle;
    let line = doc.entities().find(|e| {
        let c = e.common();
        matches!(e, EntityType::Line(_))
            && c.owner_handle == model
            && c.reactors.iter().any(|r| wanted(doc.objects.get(r)))
    });
    hex(line.expect("linked LINE").common().handle)
}

/// Two outlines, a hatch linked to both, and a linear dimension.
fn drawing(dir: &Path, ext: &str) -> (PathBuf, Vec<String>) {
    let spec = json!({"units": "mm",
        "layers": [{"name": "WALL"}, {"name": "NOTES", "color": 3}],
        "dimension_styles": [{"name": "D", "text_height": 3}],
        "entities": [
            {"type": "rect", "id": "outer", "from": [0, 0], "to": [100, 100]},
            {"type": "rect", "id": "hole", "from": [40, 40], "to": [60, 60]},
            {"type": "hatch", "id": "fill", "refs": ["outer"], "hole_refs": ["hole"], "associative": true,
             "pattern": "ANSI31", "pattern_scale": 5},
            {"type": "dimension", "id": "width", "layer": "WALL", "style": "D", "from": [0, 0], "to": [100, 0],
             "axis": "x", "offset": -20}]});
    let (input, out) = (dir.join("create.json"), dir.join(format!("source.{ext}")));
    std::fs::write(&input, spec.to_string()).unwrap();
    let created = run(&["annotate", "--create", path_str(&input), "-o", path_str(&out)]);
    assert_eq!(created["ok"], true, "{created}");
    let rows = created["entities"].as_array().unwrap();
    (out, rows.iter().map(|r| r["handle_hex"].as_str().unwrap().to_owned()).collect())
}

fn graphics<'a>(doc: &'a CadDocument, id: &str) -> Vec<&'a EntityType> {
    let EntityType::Dimension(dim) = get(doc, id) else { panic!("DIMENSION {id}") };
    let block = doc.block_records.get(&dim.base().block_name).expect("display block");
    block.entity_handles.iter().filter_map(|&h| doc.get_entity(h)).collect()
}

fn hatch_x(doc: &CadDocument, id: &str) -> f64 {
    let EntityType::Hatch(hatch) = get(doc, id) else { panic!("HATCH {id}") };
    let edges = hatch.paths.iter().flat_map(|p| &p.edges);
    let xs = edges.flat_map(|e| match e {
        acadrust::entities::BoundaryEdge::Polyline(p) => p.vertices.iter().map(|v| v.x).collect(),
        acadrust::entities::BoundaryEdge::Line(l) => vec![l.start.x, l.end.x],
        _ => vec![],
    });
    xs.fold(f64::INFINITY, f64::min)
}

#[test]
fn a_constrained_object_changes_color_but_not_geometry() {
    let tmp = hermetic_tempdir();
    let src = public("architectural_example-imperial.dwg");
    let before = read(&src);
    let id = linked_line(&before, |o| matches!(o, Some(ObjectType::Associative(_))));
    let set = json!({"op": "set", "handle_hex": id, "color": 1, "lineweight": 50});
    let (after, result) = edit(tmp.path(), &src, json!([set]));
    assert_eq!(result["impact"]["modified"], json!([id]));
    assert_eq!(get(&after, &id).common().color, Color::Index(1));
    assert_eq!(get(&after, &id).common().reactors, get(&before, &id).common().reactors);

    // The same object still cannot move, not even together with a new color.
    let with_geometry = json!({"op": "set", "handle_hex": id, "color": 1, "from": [0, 0]});
    assert_refused(tmp.path(), &src, with_geometry, "protected reactor");
    let moved = json!({"op": "move", "handle_hex": id, "etype": "LINE", "delta": [1, 0]});
    assert_refused(tmp.path(), &src, moved, "protected reactor");
}

/// The dynamic blocks in this drawing have an extension dictionary; one block has attributes.
#[test]
fn a_block_reference_changes_layer_and_keeps_its_data() {
    let tmp = hermetic_tempdir();
    for (name, wanted) in [("architectural_example-imperial.dwg", 12), ("title_block-iso.dwg", 1)] {
        let src = public(name);
        let before = read(&src);
        let model = before.block_records.get("*Model_Space").unwrap().handle;
        let inserts: Vec<_> = before
            .entities()
            .filter(|e| matches!(e, EntityType::Insert(_)) && e.common().owner_handle == model)
            .map(|e| hex(e.common().handle))
            .collect();
        assert_eq!(inserts.len(), wanted, "{name}");
        let set = |id: &String| json!({"op": "set", "handle_hex": id, "color": 1});
        let (after, _) = edit(tmp.path(), &src, inserts.iter().map(set).collect());
        for id in &inserts {
            let (EntityType::Insert(old), EntityType::Insert(new)) = (get(&before, id), get(&after, id)) else {
                panic!("INSERT {id}")
            };
            assert_eq!(new.common.color, Color::Index(1));
            assert_eq!(new.common.xdictionary_handle, old.common.xdictionary_handle);
            assert_eq!(new.block_name, old.block_name);
            let values = |i: &acadrust::entities::Insert| i.attributes.iter().map(|a| a.value.clone()).collect::<Vec<_>>();
            assert_eq!(values(new), values(old));
        }
    }
}

#[test]
fn a_hatch_and_its_outline_change_apart_and_stay_linked() {
    let tmp = hermetic_tempdir();
    for ext in ["dxf", "dwg"] {
        let (src, ids) = drawing(tmp.path(), ext);
        let (outer, hatch) = (&ids[0], &ids[2]);
        let (doc, result) = edit(tmp.path(), &src, json!([
            {"op": "set", "handle_hex": outer, "layer": "WALL"},
            {"op": "set", "handle_hex": hatch, "color": 5}]));
        assert_eq!(result["impact"]["modified"].as_array().unwrap().len(), 2, "{result}");
        assert_eq!(get(&doc, outer).common().layer, "WALL");
        assert_eq!(get(&doc, hatch).common().color, Color::Index(5));
        let saved = read(&src);
        let paths = |doc: &CadDocument| match get(doc, hatch) {
            EntityType::Hatch(h) => {
                (h.is_associative, h.paths.iter().map(|p| p.boundary_handles.clone()).collect::<Vec<_>>())
            }
            _ => panic!("HATCH"),
        };
        assert_eq!(paths(&doc), paths(&saved));
        assert!(paths(&doc).0);
    }
}

#[test]
fn a_new_color_and_a_move_in_one_edit_both_reach_the_hatch() {
    let tmp = hermetic_tempdir();
    let (src, ids) = drawing(tmp.path(), "dwg");
    let shift = |id: &str| json!({"op": "move", "handle_hex": id, "etype": "LWPOLYLINE", "delta": [500, 0]});
    let color = |id: &str| json!({"op": "set", "handle_hex": id, "color": 5});
    let (outer, hole, hatch) = (&ids[0], &ids[1], &ids[2]);
    for ops in [
        json!([color(outer), color(hatch), shift(outer), shift(hole)]),
        json!([shift(outer), shift(hole), color(hatch), color(outer)]),
    ] {
        let (doc, _) = edit(tmp.path(), &src, ops);
        assert_eq!(hatch_x(&doc, hatch), 500.);
        for id in [outer, hatch] {
            assert_eq!(get(&doc, id).common().color, Color::Index(5));
        }
    }
    // Strict mode still refuses partial moves; default non-strict mode detaches and succeeds.
    let half_strict = json!({"strict": true, "operations": [color(hole), shift(outer)]});
    let (_, strict_result) = try_edit(tmp.path(), &src, half_strict);
    assert!(strict_result["message"].as_str().unwrap().contains("requires co-transforming"), "{strict_result}");
    let half = json!({"operations": [color(hole), shift(outer)]});
    let (_, result) = try_edit(tmp.path(), &src, half);
    assert_eq!(result["ok"], true, "{result}");
    assert_eq!(result["degraded"], true, "{result}");
}

#[test]
fn the_graphics_of_a_dimension_change_layer_with_it() {
    let tmp = hermetic_tempdir();
    for ext in ["dxf", "dwg"] {
        let (src, ids) = drawing(tmp.path(), ext);
        let dim = &ids[3];
        let set = json!({"op": "set", "handle_hex": dim, "layer": "NOTES", "text_override": "W = <>"});
        let (doc, result) = edit(tmp.path(), &src, json!([set]));
        assert_eq!(result["impact"]["modified"], json!([dim]));
        assert_eq!(get(&doc, dim).common().layer, "NOTES");
        let parts = graphics(&doc, dim);
        assert!(parts.iter().any(|p| matches!(p, EntityType::MText(t) if t.value.contains("W = "))), "{parts:?}");
        assert!(parts.iter().all(|p| p.common().layer != "WALL"), "{parts:?}");
    }
}

/// Every kind of dimension, some with DIMASSOC links and an extension dictionary.
#[test]
fn dimensions_of_other_software_accept_all_four_properties() {
    let tmp = hermetic_tempdir();
    let src = public("sample_AC1018.dwg");
    let before = read(&src);
    let model = before.block_records.get("*Model_Space").unwrap().handle;
    let dims: Vec<_> = before
        .entities()
        .filter(|e| matches!(e, EntityType::Dimension(_)) && e.common().owner_handle == model)
        .map(|e| hex(e.common().handle))
        .collect();
    let layer = &before.layers.iter().find(|l| l.name != "0" && l.name != "Layer1" && !l.is_locked()).unwrap().name;
    let set = |id: &String| {
        json!({"op": "set", "handle_hex": id, "layer": layer, "color": 1, "linetype": "ByBlock", "lineweight": 30})
    };
    let (after, result) = edit(tmp.path(), &src, dims.iter().map(set).collect());
    assert_eq!(result["impact"]["modified"].as_array().unwrap().len(), dims.len());
    assert_eq!(dims.len(), 11);
    for id in &dims {
        let old_layer = &get(&before, id).common().layer;
        assert_eq!(&get(&after, id).common().layer, layer);
        for (old, new) in graphics(&before, id).into_iter().zip(graphics(&after, id)) {
            let follows = &old.common().layer == old_layer && !matches!(old, EntityType::Point(_));
            let expected = if follows { layer } else { &old.common().layer };
            assert_eq!(&new.common().layer, expected);
            assert_eq!(new.common().color, old.common().color);
        }
    }
}

#[test]
fn an_edit_that_changes_nothing_or_a_locked_layer_is_refused() {
    let tmp = hermetic_tempdir();
    let (src, ids) = drawing(tmp.path(), "dxf");
    let set = |id: &str, key: &str, value: Value| json!({"op": "set", "handle_hex": id, key: value});
    assert_refused(tmp.path(), &src, set(&ids[3], "color", json!("ByLayer")), "set requires a change");
    assert_refused(tmp.path(), &src, set(&ids[3], "layer", json!("NONE")), "unknown or locked layer");
    assert_refused(tmp.path(), &src, set(&ids[3], "value", json!("x")), "value requires TEXT or MTEXT");
    assert_refused(tmp.path(), &src, set(&ids[0], "offset", json!(5)), "expected DIMENSION");

    let mut doc = read(&src);
    doc.layers.get_mut("WALL").unwrap().flags.locked = true;
    let locked = tmp.path().join("locked.dxf");
    acadrust::DxfWriter::new(&doc).write_to_file(&locked).unwrap();
    assert_refused(tmp.path(), &locked, set(&ids[3], "color", json!(1)), "locked or missing layer WALL");
    assert_refused(tmp.path(), &locked, set(&ids[0], "layer", json!("WALL")), "unknown or locked layer");
}

#[test]
fn a_declared_change_lists_the_object_and_not_its_links() {
    let tmp = hermetic_tempdir();
    let (src, ids) = drawing(tmp.path(), "dwg");
    let request = json!({
        "operations": [{"op": "set", "handle_hex": ids[0], "color": 1},
                       {"op": "set", "handle_hex": ids[3], "layer": "NOTES"}],
        "expected_changes": {"modified": [ids[0], ids[3]]}});
    let (_, result) = try_edit(tmp.path(), &src, request);
    assert_eq!(result["ok"], true, "{result}");
    let request = json!({
        "operations": [{"op": "set", "handle_hex": ids[0], "color": 1}],
        "expected_changes": {"modified": []}});
    let (out, result) = try_edit(tmp.path(), &src, request);
    assert_eq!(result["ok"], false, "{result}");
    assert!(!out.exists());
}

/// One part of the dimension is on NOTES from the start, so it never follows the dimension.
#[test]
fn a_second_layer_change_moves_the_same_graphics() {
    let tmp = hermetic_tempdir();
    let (plain, ids) = drawing(tmp.path(), "dxf");
    let dim = &ids[3];
    let mut doc = read(&plain);
    let part = graphics(&doc, dim).into_iter().find(|p| matches!(p, EntityType::Line(_))).unwrap().common().handle;
    let common = doc.get_entity_mut(part).unwrap().common_mut();
    common.layer = "NOTES".into();
    common.layer_handle = None;
    let src = tmp.path().join("mixed.dxf");
    acadrust::DxfWriter::new(&doc).write_to_file(&src).unwrap();
    let layers = |doc: &CadDocument| graphics(doc, dim).iter().map(|p| p.common().layer.clone()).collect::<Vec<_>>();
    let to = |name: &str| json!({"op": "set", "handle_hex": dim, "layer": name});

    let (back, _) = edit(tmp.path(), &src, json!([to("NOTES"), to("WALL")]));
    assert_eq!(layers(&back), layers(&doc));
    let (away, _) = edit(tmp.path(), &src, json!([to("NOTES"), to("0")]));
    assert_eq!(get(&away, &hex(part)).common().layer, "NOTES");
    assert!(!layers(&away).contains(&"WALL".to_owned()));
}

#[test]
fn a_dimension_that_shares_its_graphics_keeps_its_layer() {
    let tmp = hermetic_tempdir();
    let (plain, ids) = drawing(tmp.path(), "dxf");
    let mut doc = read(&plain);
    let mut twin = get(&doc, &ids[3]).clone();
    twin.common_mut().handle = Handle::NULL;
    doc.add_entity(twin).unwrap();
    let src = tmp.path().join("shared.dxf");
    acadrust::DxfWriter::new(&doc).write_to_file(&src).unwrap();
    let set = |key: &str, value: Value| json!({"op": "set", "handle_hex": ids[3], key: value});
    assert_refused(tmp.path(), &src, set("layer", json!("NOTES")), "shared dimension block");
    edit(tmp.path(), &src, json!([set("color", json!(1))]));
}
