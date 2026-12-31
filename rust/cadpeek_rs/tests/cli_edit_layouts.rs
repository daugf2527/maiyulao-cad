#![cfg(feature = "cli")]
//! `annotate --edit` changes objects on the sheets (paper space), not only in Model (#494).

use acadrust::{
    objects::{Layout, ObjectType},
    CadDocument, DwgReader, DxfReader, EntityType, Handle,
};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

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

fn try_edit(src: &Path, name: &str, mut request: Value) -> (PathBuf, Value) {
    let query = run(&["query", path_str(src), "--instances"]);
    request["snapshot_version"] = query["snapshot_version"].clone();
    let spec = src.with_file_name(format!("{name}.json"));
    std::fs::write(&spec, request.to_string()).unwrap();
    let out = src.with_file_name(name).with_extension(src.extension().unwrap());
    let result = run(&["annotate", path_str(src), "--edit", path_str(&spec), "-o", path_str(&out)]);
    (out, result)
}

#[track_caller]
fn edit(src: &Path, name: &str, operations: Value) -> (PathBuf, Value) {
    let (out, result) = try_edit(src, name, json!({ "operations": operations }));
    assert_eq!(result["ok"], true, "{result}");
    (out, result)
}

#[track_caller]
fn assert_refused(src: &Path, request: Value, reason: &str) {
    let (out, result) = try_edit(src, "refused", request);
    let message = result["message"].as_str().unwrap_or_default();
    assert!(message.contains(reason), "expected {reason:?}: {result}");
    assert!(!out.exists());
}

/// Two sheets, a block with an attribute, and one line in Model.
fn drawing(dir: &Path, ext: &str) -> PathBuf {
    let sheet = |name: &str| {
        json!({"name": name, "paper_mm": [420, 297],
            "viewports": [{"center": [200, 150], "size": [100, 100], "view_center": [0, 0], "scale": 1}]})
    };
    let spec = json!({"units": "mm", "layouts": [sheet("A-101"), sheet("A-102")],
        "blocks": [{"name": "TITLE", "entities": [
            {"type": "rect", "from": [0, 0], "to": [180, 40]},
            {"type": "attdef", "tag": "DATE", "at": [5, 5], "height": 3}]}],
        "entities": [{"type": "line", "from": [0, 0], "to": [1000, 0]}]});
    let (input, out) = (dir.join("create.json"), dir.join(format!("source.{ext}")));
    std::fs::write(&input, spec.to_string()).unwrap();
    let created = run(&["annotate", "--create", path_str(&input), "-o", path_str(&out)]);
    assert_eq!(created["ok"], true, "{created}");
    out
}

fn layout<'a>(doc: &'a CadDocument, name: &str) -> &'a Layout {
    let found = doc.objects.values().find_map(|o| match o {
        ObjectType::Layout(l) if l.name == name => Some(l.as_ref()),
        _ => None,
    });
    found.expect(name)
}

/// The objects on a layout. The list of the layout and the owner of each object must agree.
fn on<'a>(doc: &'a CadDocument, name: &str) -> Vec<&'a EntityType> {
    let space = layout(doc, name).block_record;
    let listed = &doc.block_records.iter().find(|b| b.handle == space).unwrap().entity_handles;
    let owned: Vec<_> = doc.entities().filter(|e| e.common().owner_handle == space).collect();
    assert_eq!(listed.len(), owned.len(), "{name}");
    assert!(owned.iter().all(|e| listed.contains(&e.common().handle)), "{name}");
    owned.into_iter().filter(|e| !matches!(e, EntityType::Viewport(_))).collect()
}

fn kinds(doc: &CadDocument, name: &str) -> BTreeMap<&'static str, usize> {
    let mut out = BTreeMap::new();
    for e in on(doc, name) {
        *out.entry(e.as_entity().entity_type()).or_default() += 1;
    }
    out
}

fn hex(h: Handle) -> String {
    format!("{:X}", h.value())
}

fn one(doc: &CadDocument, name: &str, kind: &str) -> String {
    let mut hits = on(doc, name).into_iter().filter(|e| e.as_entity().entity_type() == kind);
    let found = hits.next().expect(kind).common().handle;
    assert!(hits.next().is_none(), "one {kind}");
    hex(found)
}

fn entity<'a>(doc: &'a CadDocument, handle: &str) -> &'a EntityType {
    doc.get_entity(Handle::new(u64::from_str_radix(handle, 16).unwrap())).unwrap()
}

fn line(from: [f64; 2], to: [f64; 2], sheet: &str) -> Value {
    json!({"op": "add", "type": "line", "from": from, "to": to, "layout": sheet})
}

fn line_ends(e: &EntityType) -> [f64; 4] {
    let EntityType::Line(l) = e else {
        panic!("expected a LINE");
    };
    [l.start.x, l.start.y, l.end.x, l.end.y]
}

/// Everything except the listed objects is byte for byte the same value as before.
#[track_caller]
fn assert_rest_unchanged(before: &CadDocument, after: &CadDocument, changed: &[&str]) {
    for e in before.entities() {
        let handle = hex(e.common().handle);
        if !changed.contains(&handle.as_str()) {
            assert_eq!(after.get_entity(e.common().handle), Some(e), "{handle}");
        }
    }
}

#[test]
fn text_attributes_and_color_change_on_public_sheets() {
    let public = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/public_dwgs");
    for (file, sheet, kind) in [
        ("plot_screening_and_fill_patterns.dwg", "Screening 100%", "TEXT"),
        ("plot_screening_and_fill_patterns.dwg", "Grayscales", "TEXT"),
        ("blocks_and_tables_-_metric.dwg", "ISO A1", "MTEXT"),
    ] {
        let dir = hermetic_tempdir();
        let src = dir.path().join(file);
        std::fs::copy(public.join(file), &src).unwrap();
        let before = read(&src);
        let target = one(&before, sheet, kind);
        let set = json!([{"op": "set", "handle_hex": target, "value": "REV 7", "color": 3}]);
        let (out, result) = edit(&src, "set", set);
        let after = read(&out);
        let value = match entity(&after, &target) {
            EntityType::Text(t) => &t.value,
            EntityType::MText(t) => &t.value,
            other => panic!("{other:?}"),
        };
        assert_eq!(value, "REV 7", "{file} {sheet}");
        assert_rest_unchanged(&before, &after, &[&target]);
        assert_eq!(result["scope"], "layout_entities");
        assert_eq!(result["impact"]["scope"], "top_level_layouts");
        assert_eq!(result["impact"]["modified"], json!([target]));
        assert_eq!(result["impact"]["details"][0]["layout"], sheet);
    }
}

#[test]
fn new_objects_go_to_the_named_sheet_and_other_edits_stay_there() {
    for ext in ["dxf", "dwg"] {
        let dir = hermetic_tempdir();
        let src = drawing(dir.path(), ext);
        let on_sheet = |mut op: Value| {
            op["op"] = json!("add");
            // Layout names ignore case.
            op["layout"] = json!("a-102");
            op
        };
        let (first, result) = edit(&src, "added", json!([
            on_sheet(json!({"type": "text", "at": [10, 10], "height": 5, "value": "DATE"})),
            on_sheet(json!({"type": "insert", "block": "TITLE", "at": [200, 10], "attributes": {"DATE": "2026-01-01"}})),
            on_sheet(json!({"type": "circle", "id": "c", "center": [50, 200], "radius": 10})),
            on_sheet(json!({"type": "dimension", "mode": "radius", "of": "c", "offset": 5})),
            on_sheet(json!({"type": "polyline", "id": "p", "points": [[300, 200], [340, 200], [340, 240], [300, 240]], "closed": true})),
            on_sheet(json!({"type": "hatch", "refs": ["p"], "pattern": "ANSI31"})),
            line([0., 0.], [5., 5.], "A-101"),
            {"op": "add", "type": "line", "from": [0, 0], "to": [0, 500]},
        ]));
        let added = read(&first);
        let expected = [("CIRCLE", 1), ("DIMENSION_RADIUS", 1), ("HATCH", 1), ("INSERT", 1), ("LWPOLYLINE", 1), ("TEXT", 1)];
        assert_eq!(kinds(&added, "A-102"), expected.into(), "{ext}");
        assert_eq!(kinds(&added, "A-101"), [("LINE", 1)].into(), "{ext}");
        assert_eq!(kinds(&added, "Model"), [("LINE", 2)].into(), "{ext}");
        assert_eq!(result["impact"]["added"].as_array().unwrap().len(), 8);

        let at = |kind: &str| one(&added, "A-102", kind);
        let (text, title, circle) = (at("TEXT"), at("INSERT"), at("CIRCLE"));
        let (outline, hatch) = (at("LWPOLYLINE"), at("HATCH"));
        let (second, _) = edit(&first, "changed", json!([
            {"op": "set", "handle_hex": title, "attributes": {"DATE": "2026-12-24"}},
            {"op": "move", "handle_hex": outline, "etype": "LWPOLYLINE", "delta": [0, -50]},
            {"op": "scale", "handle_hex": circle, "etype": "CIRCLE", "center": [50, 200], "factor": 2},
            {"op": "copy", "handle_hex": text, "etype": "TEXT", "delta": [0, 20]},
        ]));
        let changed = read(&second);
        let EntityType::Insert(insert) = entity(&changed, &title) else {
            panic!("expected an INSERT");
        };
        assert_eq!(insert.attributes[0].value, "2026-12-24");
        assert!(matches!(entity(&changed, &circle), EntityType::Circle(c) if c.radius == 20.));
        // The linked hatch follows its outline, as in Model.
        let EntityType::Hatch(fill) = entity(&changed, &hatch) else {
            panic!("expected a HATCH");
        };
        let [acadrust::entities::hatch::BoundaryEdge::Polyline(edge)] = fill.paths[0].edges.as_slice() else {
            panic!("expected a polyline edge");
        };
        assert_eq!(edge.vertices.iter().map(|v| v.y).fold(f64::INFINITY, f64::min), 150.);
        assert_eq!(kinds(&changed, "A-102")["TEXT"], 2, "{ext}");
        assert_rest_unchanged(&added, &changed, &[&title, &outline, &hatch, &circle]);

        let (third, result) = edit(&second, "deleted", json!([
            {"op": "delete", "handle_hex": text, "etype": "TEXT"},
        ]));
        assert_eq!(result["impact"]["removed"], json!([text]));
        assert_eq!(result["impact"]["details"][0]["layout"], "A-102");
        let deleted = read(&third);
        assert_eq!(kinds(&deleted, "A-102")["TEXT"], 1);
        assert_rest_unchanged(&changed, &deleted, &[&text]);
    }
}

#[test]
fn drafting_commands_work_on_a_sheet() {
    for ext in ["dxf", "dwg"] {
        let dir = hermetic_tempdir();
        let src = drawing(dir.path(), ext);
        let add = |id: &str, from, to| {
            let mut op = line(from, to, "A-102");
            op["id"] = json!(id);
            op
        };
        let (out, _) = edit(&src, "commands", json!([
            add("long", [0., 0.], [100., 0.]),
            add("edge", [60., -10.], [60., 10.]),
            {"op": "trim", "ref": "long", "against": ["edge"], "pick": [90, 0]},
            {"op": "offset", "ref": "long", "distance": 30, "side": "left"},
            {"op": "array", "ref": "edge", "rows": 1, "cols": 3, "spacing": [20, 0]},
            {"op": "mirror", "refs": ["long"], "axis": [[0, 100], [10, 100]]},
            add("a", [0., 300.], [50., 300.]),
            add("b", [50., 300.], [50., 350.]),
            {"op": "join", "refs": ["a", "b"]},
        ]));
        let doc = read(&out);
        assert_eq!(kinds(&doc, "A-102"), [("LINE", 6), ("LWPOLYLINE", 1)].into(), "{ext}");
        let ends: Vec<_> = on(&doc, "A-102").into_iter().filter(|e| matches!(e, EntityType::Line(_))).map(line_ends).collect();
        for expected in [[0., 0., 60., 0.], [0., 30., 60., 30.], [0., 200., 60., 200.], [100., -10., 100., 10.]] {
            assert!(ends.contains(&expected), "{ext}: {expected:?} in {ends:?}");
        }
        assert_eq!(kinds(&doc, "Model"), [("LINE", 1)].into(), "{ext}");
        assert!(on(&doc, "A-101").is_empty());
    }
}

#[test]
fn one_operation_cannot_use_two_layouts() {
    let dir = hermetic_tempdir();
    let source = drawing(dir.path(), "dwg");
    let (src, _) = edit(&source, "sheets", json!([
        line([0., 0.], [100., 0.], "A-101"),
        line([50., -10.], [50., 10.], "A-102"),
        {"op": "add", "type": "circle", "center": [0, 0], "radius": 5, "layout": "A-102"},
    ]));
    let doc = read(&src);
    let (model, a, b) = (one(&doc, "Model", "LINE"), one(&doc, "A-101", "LINE"), one(&doc, "A-102", "LINE"));
    let circle = one(&doc, "A-102", "CIRCLE");
    let both = "objects of two layouts: A-101 and A-102";
    let axis = json!([[0, 0], [1, 1]]);
    for (op, reason) in [
        (json!({"op": "trim", "handle_hex": a, "against": [b], "pick": [90, 0]}), both),
        (json!({"op": "extend", "handle_hex": a, "to": b}), both),
        (json!({"op": "join", "handles": [a, b]}), both),
        (json!({"op": "fillet", "handles": [a, b], "radius": 1}), both),
        (json!({"op": "chamfer", "handles": [a, b], "distance": 1}), both),
        (json!({"op": "mirror", "handles": [a, b], "axis": axis}), both),
        (json!({"op": "mirror", "handles": [model, a], "axis": axis}), "two layouts: Model and A-101"),
        (json!({"op": "set", "handle_hex": a, "to": {"snap": "midpoint", "of": b}}), both),
        (json!({"op": "add", "type": "line", "from": {"snap": "midpoint", "of": b}, "to": [9, 9]}), "two layouts: Model and A-102"),
        (json!({"op": "add", "type": "dimension", "mode": "radius", "of": circle, "offset": 1, "layout": "A-101"}), both),
        (json!({"op": "add", "type": "hatch", "refs": [circle], "layout": "A-101"}), both),
    ] {
        assert_refused(&src, json!({"operations": [op]}), reason);
    }
    let dimension = |sheet: &str| {
        json!({"op": "add", "type": "dimension", "axis": "x", "from": [0, 0], "to": [10, 0], "offset": 5, "layout": sheet})
    };
    let chained = json!({"op": "add", "type": "dimension", "axis": "x", "to": [20, 0], "chain": true, "layout": "A-102"});
    let on_another = "the preceding dimension is on another layout";
    assert_refused(&src, json!({"operations": [dimension("A-101"), chained]}), on_another);
    edit(&src, "chained", json!([dimension("A-102"), chained]));
}

#[test]
fn viewports_unknown_layouts_and_new_drawings_are_refused() {
    let dir = hermetic_tempdir();
    let src = drawing(dir.path(), "dxf");
    let doc = read(&src);
    let sheet = layout(&doc, "A-101").block_record;
    for e in doc.entities().filter(|e| e.common().owner_handle == sheet) {
        let handle = hex(e.common().handle);
        for op in [
            json!({"op": "set", "handle_hex": handle, "color": 1}),
            json!({"op": "move", "handle_hex": handle, "etype": "VIEWPORT", "delta": [1, 0]}),
            json!({"op": "copy", "handle_hex": handle, "etype": "VIEWPORT", "delta": [1, 0]}),
            json!({"op": "delete", "handle_hex": handle, "etype": "VIEWPORT"}),
        ] {
            assert_refused(&src, json!({"operations": [op]}), "VIEWPORT is protected");
        }
    }
    let unknown = json!({"operations": [line([0., 0.], [1., 1.], "A-999")]});
    assert_refused(&src, unknown, "unknown layout A-999");
    // A part of a block is on no layout.
    let block = doc.block_records.get("TITLE").unwrap();
    let part = json!({"op": "set", "handle_hex": hex(block.entity_handles[0]), "color": 1});
    assert_refused(&src, json!({"operations": [part]}), "top-level entity of Model or a sheet");

    let (spec, out) = (dir.path().join("new.json"), dir.path().join("new.dxf"));
    let create = json!({"units": "mm", "operations": [line([0., 0.], [1., 1.], "Layout1")]});
    std::fs::write(&spec, create.to_string()).unwrap();
    let result = run(&["annotate", "--create", path_str(&spec), "-o", path_str(&out)]);
    let message = result["message"].as_str().unwrap_or_default();
    assert!(message.contains("layout needs an existing drawing"), "{result}");
}

#[test]
fn expected_changes_and_assertions_cover_the_sheets() {
    for ext in ["dxf", "dwg"] {
        let dir = hermetic_tempdir();
        let source = drawing(dir.path(), ext);
        let (src, _) = edit(&source, "lines", json!([
            line([0., 0.], [100., 0.], "A-101"),
            line([0., 0.], [100., 0.], "A-102"),
        ]));
        let doc = read(&src);
        let (model, a, b) = (one(&doc, "Model", "LINE"), one(&doc, "A-101", "LINE"), one(&doc, "A-102", "LINE"));
        let to = |handle: &str, x: f64| json!({"op": "set", "handle_hex": handle, "to": [x, 0]});
        let operations = json!([to(&a, 150.), to(&b, 250.), to(&model, 2000.)]);
        let expect = |modified: Value| json!({"operations": operations, "expected_changes": {"modified": modified}});

        let mut request = expect(json!([a, b, model]));
        request["assertions"] = json!([
            {"type": "changed_handles", "handles": [a, b, model]},
            {"type": "length", "handle_hex": b, "expected": 250, "tolerance": 1e-9},
        ]);
        let (_, result) = try_edit(&src, "confirmed", request);
        assert_eq!(result["ok"], true, "{result}");
        assert_eq!(result["closed_world"]["modified"].as_array().unwrap().len(), 3);

        // An edit on a sheet that the list leaves out is not saved.
        for missing in [json!([a, model]), json!([b, model]), json!([a, b])] {
            assert_refused(&src, expect(missing), "ExpectedChangesMismatch");
        }
        let request = json!({"operations": operations, "assertions": [{"type": "changed_handles", "handles": [model]}]});
        assert_refused(&src, request, "changed_handles mismatch");
    }
}

#[test]
fn bounds_grow_only_on_the_changed_sheet() {
    for ext in ["dxf", "dwg"] {
        let dir = hermetic_tempdir();
        let src = drawing(dir.path(), ext);
        let before = read(&src);
        let (out, _) = edit(&src, "wide", json!([line([-30., 0.], [900., 20.], "A-102")]));
        let after = read(&out);
        let bounds = |doc: &CadDocument, name: &str| {
            let l = layout(doc, name);
            [l.min_extents.0, l.min_extents.1, l.max_extents.0, l.max_extents.1]
        };
        assert_eq!(bounds(&after, "A-102"), [-30., 0., 900., 297.], "{ext}");
        assert_eq!(bounds(&after, "A-101"), bounds(&before, "A-101"), "{ext}");
        let model = |doc: &CadDocument| (doc.header.model_space_extents_min, doc.header.model_space_extents_max);
        assert_eq!(model(&after), model(&before), "{ext}");
    }
}

#[test]
fn a_dimension_on_a_sheet_changes_and_reports_its_links() {
    for ext in ["dxf", "dwg"] {
        let dir = hermetic_tempdir();
        let source = drawing(dir.path(), ext);
        let (src, _) = edit(&source, "dimension", json!([
            {"op": "add", "type": "dimension", "axis": "x", "from": [0, 0], "to": [10, 0], "offset": 5, "layout": "A-101"},
        ]));
        let handle = one(&read(&src), "A-101", "DIMENSION_LINEAR");
        let set = json!([{"op": "set", "handle_hex": handle, "to": [25, 0], "text_override": "<> REF"}]);
        let (out, _) = edit(&src, "changed", set);
        let doc = read(&out);
        let EntityType::Dimension(d) = entity(&doc, &handle) else {
            panic!("expected a DIMENSION");
        };
        assert_eq!((d.measurement(), d.base().text_override()), (25., Some("<> REF")), "{ext}");

        let links = |layout: &str| run(&["query", path_str(&src), "--dependencies", &handle, "--layout", layout]);
        assert_eq!(links("A-101")["ok"], true, "{}", links("A-101"));
        assert!(links("A-102")["message"].as_str().unwrap().contains("is on layout A-101"));
    }
}

/// `cad_eval` uses the other edit path, which also accepts `allow_lossy`.
#[test]
fn scripts_edit_a_sheet() {
    for ext in ["dxf", "dwg"] {
        let dir = hermetic_tempdir();
        drawing(dir.path(), ext);
        for (name, lossy) in [("strict", false), ("lossy", true)] {
            let code = format!(
                r#"const add = cad.open("source.{ext}", {{ layout: "A-102" }}).beginEdit();
                   add.add({{ type: "text", at: [10, 10], height: 5, value: "OLD", layout: "A-102" }});
                   add.commit("{name}-1.{ext}", {{ allow_lossy: {lossy} }});
                   const doc = cad.open("{name}-1.{ext}", {{ layout: "A-102" }});
                   const [text] = doc.texts().filter((t) => t.text === "OLD");
                   return doc.beginEdit().set(text, {{ text: "NEW" }}).move(text, 5, 0)
                     .commit("{name}-2.{ext}", {{ allow_lossy: {lossy} }});"#
            );
            let result = run(&["eval", "--workspace", path_str(dir.path()), "--code", &code]);
            assert_eq!(result["ok"], true, "{result}");
            assert_eq!(result["result"]["scope"], "layout_entities");
            let doc = read(&dir.path().join(format!("{name}-2.{ext}")));
            let EntityType::Text(text) = entity(&doc, &one(&doc, "A-102", "TEXT")) else {
                panic!("expected a TEXT");
            };
            assert_eq!((text.value.as_str(), text.insertion_point.x), ("NEW", 15.));
            assert_eq!(kinds(&doc, "Model"), [("LINE", 1)].into());
        }
    }
}

/// R12 marks a paper space object with a flag and has no named layouts.
#[test]
fn r12_objects_stay_in_paper_space() {
    for ext in ["dxf", "dwg"] {
        let dir = hermetic_tempdir();
        let src = dir.path().join(format!("r12.{ext}"));
        let mut doc = CadDocument::with_version(acadrust::DxfVersion::AC1009);
        let line = |x: f64| EntityType::Line(acadrust::entities::Line::from_coords(x, 0., 0., x, 10., 0.));
        doc.add_entity(line(1.)).unwrap();
        doc.add_paper_space_entity(line(2.)).unwrap();
        if ext == "dwg" {
            acadrust::DwgWriter::write_to_file(&src, &doc).unwrap();
        } else {
            acadrust::DxfWriter::new(&doc).write_to_file(&src).unwrap();
        }
        let paper = |doc: &CadDocument| -> Vec<[f64; 4]> {
            let space = doc.block_records.get("*Paper_Space").unwrap().handle;
            let on_paper = doc.entities().filter(|e| e.common().owner_handle == space);
            on_paper.filter(|e| matches!(e, EntityType::Line(_))).map(line_ends).collect()
        };
        let before = read(&src);
        assert_eq!(paper(&before), [[2., 0., 2., 10.]], "{ext}");
        let space = before.block_records.get("*Paper_Space").unwrap().handle;
        let on_paper = |e: &&EntityType| e.common().owner_handle == space && matches!(e, EntityType::Line(_));
        let handle = hex(before.entities().find(on_paper).unwrap().common().handle);
        let (out, _) = edit(&src, "copied", json!([
            {"op": "copy", "handle_hex": handle, "etype": "LINE", "delta": [5, 0]},
            {"op": "set", "handle_hex": handle, "to": [2, 20]},
        ]));
        assert_eq!(paper(&read(&out)), [[2., 0., 2., 20.], [7., 0., 7., 10.]], "{ext}");
    }
}

/// An ATTDEF belongs to a block. A layout is stored as a block, but it is not one.
#[test]
fn an_attribute_definition_is_refused_on_every_layout() {
    let dir = hermetic_tempdir();
    let src = drawing(dir.path(), "dxf");
    for name in ["Model", "A-101"] {
        let attdef = json!({"op": "add", "type": "attdef", "tag": "X", "at": [1, 1], "height": 3, "layout": name});
        assert_refused(&src, json!({"operations": [attdef]}), "attdef requires a block");
    }
}

/// The outline of a clipped viewport. AutoCAD also adds a reactor to it, other programs may not.
#[test]
fn the_outline_that_clips_a_viewport_is_protected() {
    let dir = hermetic_tempdir();
    let source = drawing(dir.path(), "dxf");
    let circle = json!({"op": "add", "type": "circle", "center": [200, 150], "radius": 30, "layout": "A-101"});
    let (plain, _) = edit(&source, "plain", json!([circle]));
    let mut doc = read(&plain);
    let clip = one(&doc, "A-101", "CIRCLE");
    let sheet = layout(&doc, "A-101").block_record;
    let viewport = doc.entities().filter(|e| e.common().owner_handle == sheet);
    let viewport = viewport.filter(|e| matches!(e, EntityType::Viewport(_))).last().unwrap().common().handle;
    let Some(EntityType::Viewport(v)) = doc.get_entity_mut(viewport) else { panic!("VIEWPORT") };
    v.clip_boundary_handle = Handle::new(u64::from_str_radix(&clip, 16).unwrap());
    let src = dir.path().join("clipped.dxf");
    acadrust::DxfWriter::new(&doc).write_to_file(&src).unwrap();
    for op in [
        json!({"op": "delete", "handle_hex": clip, "etype": "CIRCLE"}),
        json!({"op": "move", "handle_hex": clip, "etype": "CIRCLE", "delta": [5, 0]}),
    ] {
        assert_refused(&src, json!({"operations": [op]}), "VIEWPORT clip boundary");
    }
}

/// `handle_hex` is a handle, even when the `id` of another object looks the same.
#[test]
fn an_id_that_looks_like_a_handle_does_not_hide_a_second_layout() {
    let dir = hermetic_tempdir();
    let src = drawing(dir.path(), "dxf");
    let two = |id: &str| {
        let mut first = line([80., -50.], [80., 50.], "A-101");
        first["id"] = json!(id);
        vec![first, line([0., 0.], [10., 0.], "A-102")]
    };
    let (_, result) = edit(&src, "probe", json!(two("edge")));
    let next = result["changes"][1]["handle_hex"].as_str().unwrap().to_owned();
    let mut operations = two(&next);
    operations.push(json!({"op": "extend", "handle_hex": next, "to": next, "end": "end"}));
    assert_refused(&src, json!({ "operations": operations }), "objects of two layouts: A-102 and A-101");
}

#[test]
fn a_missing_target_is_not_reported_as_a_second_layout() {
    let dir = hermetic_tempdir();
    let source = drawing(dir.path(), "dxf");
    let (src, _) = edit(&source, "line", json!([line([0., 0.], [100., 0.], "A-101")]));
    let edge = one(&read(&src), "A-101", "LINE");
    let set = json!({"op": "set", "ref": "nothing", "from": {"snap": "endpoint", "of": edge, "near": [0, 0]}});
    assert_refused(&src, json!({"operations": [set]}), "unknown or forward ref");

    let links = run(&["query", path_str(&src), "--dependencies", &edge, "--layout", "a-101"]);
    assert_eq!(links["scope"], "direct_decoded_layout_references", "{links}");
}
