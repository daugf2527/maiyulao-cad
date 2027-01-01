#![cfg(feature = "cli")]
//! `query --include-properties` reports the color, linetype and lineweight stored on an object (#452).

use acadrust::{
    entities::EntityCommon, types::LineWeight, CadDocument, Color, DwgReader, DwgWriter, DxfReader,
    DxfWriter, EntityType, Handle,
};
use _rust_core::command_dispatch::{pyo3_query_json, Pyo3QueryOpts};
use _rust_core::scene_ir::{PageCursor, QueryPage, SceneQueryFilter};
use _rust_core::CadErrorCode;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

pub mod support;
use support::{hermetic_cmd, hermetic_tempdir, path_str};

/// The JSON the command prints, and whether it succeeded.
fn run(args: &[&str]) -> (bool, Value) {
    let out = hermetic_cmd().args(args).output().expect("run CLI");
    let body = serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
        panic!("{args:?}: {e}: {}", String::from_utf8_lossy(&out.stderr));
    });
    (out.status.success(), body)
}

fn query(file: &Path, flags: &[&str]) -> Value {
    let base = ["query", path_str(file), "--no-rotate", "--limit", "0", "--json"];
    let (ok, body) = run(&[&base[..], flags].concat());
    assert!(ok, "{flags:?}: {body}");
    body
}

fn rows<'a>(body: &'a Value, list: &str) -> &'a [Value] {
    let rows = body[list].as_array().unwrap_or_else(|| panic!("no {list}: {body}"));
    assert!(!rows.is_empty(), "{body}");
    rows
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

fn fixture(dir: &Path, name: &str) -> PathBuf {
    let from = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/public_dwgs");
    let to = dir.join(name);
    std::fs::copy(from.join(name), &to).unwrap();
    to
}

fn create(dir: &Path, name: &str, spec: &Value) -> PathBuf {
    let (file, out) = (dir.join(name), dir.join("create.json"));
    std::fs::write(&out, spec.to_string()).unwrap();
    let (ok, body) = run(&["annotate", "--create", path_str(&out), "-o", path_str(&file), "--json"]);
    assert!(ok, "{name}: {body}");
    file
}

/// Four horizontal lines at y = 0, 10, 20 and 30 on a red layer.
fn plan(dir: &Path, ext: &str) -> PathBuf {
    let line = |y: i32, own: Value| {
        let mut line = json!({"type": "line", "layer": "RED", "from": [0, y], "to": [100, y]});
        line.as_object_mut().unwrap().extend(own.as_object().unwrap().clone());
        line
    };
    let spec = json!({
        "units": "mm",
        "linetypes": [{"name": "DASHED", "pattern": [12.7, -6.35]}],
        "layers": [{"name": "RED", "color": 1, "lineweight": 70}],
        "entities": [
            line(0, json!({})),
            line(10, json!({"color": 1, "linetype": "DASHED", "lineweight": 50})),
            line(20, json!({"color": "ByBlock", "lineweight": "ByBlock"})),
            line(30, json!({"color": 5, "lineweight": "Default"})),
        ],
    });
    create(dir, &format!("plan.{ext}"), &spec)
}

/// The rows of `plan`, from the lowest line up.
fn lines(body: &Value) -> Vec<&Value> {
    let mut lines: Vec<_> = rows(body, "entities").iter().collect();
    lines.sort_by_key(|row| row["bbox"][1].as_f64().unwrap().round() as i64);
    assert_eq!(lines.len(), 4, "{body}");
    lines
}

fn own(color: impl Into<Value>, linetype: &str, lineweight: impl Into<Value>) -> Value {
    json!({"color": color.into(), "linetype": linetype, "lineweight": lineweight.into()})
}

/// What a row of this object has to report, read from the file without the CLI.
fn stored(doc: &CadDocument, common: &EntityCommon) -> Value {
    let color = match common.color {
        Color::Index(n) => json!(n),
        Color::Rgb { r, g, b } => json!([r, g, b]),
        other => json!(format!("{other:?}")),
    };
    let linetype = match common.linetype.as_str() {
        "" => "ByLayer",
        name => doc.line_types.get(name).map_or(name, |l| l.name.as_str()),
    };
    let lineweight = match common.line_weight {
        LineWeight::Value(n) => json!(n),
        named => json!(named.to_string()),
    };
    let mut own = json!({"color": color, "linetype": linetype, "lineweight": lineweight});
    if let Some(name) = &common.color_name {
        own["color_name"] = json!(name);
    }
    own
}

/// Give the lowest line of `plan` this color.
fn paint(file: &Path, color: Color, color_name: Option<&str>) {
    let first = lines(&query(file, &[]))[0]["handle"].as_u64().unwrap();
    let mut doc = read(file);
    let common = doc.get_entity_mut(Handle::new(first)).unwrap().common_mut();
    common.color = color;
    common.color_name = color_name.map(str::to_owned);
    write(file, &doc);
}

#[test]
fn rows_report_the_stored_values_and_nothing_else_changes() {
    let dir = hermetic_tempdir();
    for ext in ["dxf", "dwg"] {
        let file = plan(dir.path(), ext);
        let mut body = query(&file, &["--include-properties"]);
        let expected = [
            own("ByLayer", "ByLayer", "ByLayer"),
            own(1, "DASHED", 50),
            own("ByBlock", "ByLayer", "ByBlock"),
            own(5, "ByLayer", "Default"),
        ];
        for (row, own) in lines(&body).into_iter().zip(&expected) {
            assert_eq!(&row["own"], own, "{ext}: {row}");
        }
        // A red object and a ByLayer object on a red layer have the same resolved color.
        assert_eq!((&lines(&body)[0]["aci"], &lines(&body)[1]["aci"]), (&json!(1), &json!(1)));

        let facts = body.as_object_mut().unwrap().remove("drawing_properties").expect("facts");
        let names = facts["linetypes"].as_array().unwrap();
        for name in ["ByLayer", "ByBlock", "DASHED"] {
            assert!(names.contains(&json!(name)), "{ext}: {facts}");
        }
        for row in body["entities"].as_array_mut().unwrap() {
            row.as_object_mut().unwrap().remove("own");
        }
        assert_eq!(body, query(&file, &[]), "{ext}");
    }
}

#[test]
fn an_rgb_color_and_the_lineweight_switch_are_read_from_the_drawing() {
    let dir = hermetic_tempdir();
    for ext in ["dxf", "dwg"] {
        let file = plan(dir.path(), ext);
        for shown in [true, false] {
            let mut doc = read(&file);
            doc.header.lineweight_display = shown;
            let first = lines(&query(&file, &[]))[0]["handle"].as_u64().unwrap();
            doc.get_entity_mut(Handle::new(first)).unwrap().common_mut().color =
                Color::Rgb { r: 12, g: 34, b: 56 };
            write(&file, &doc);
            let body = query(&file, &["--include-properties"]);
            assert_eq!(lines(&body)[0]["own"]["color"], json!([12, 34, 56]), "{ext}");
            assert_eq!(body["drawing_properties"]["lineweight_display"], json!(shown), "{ext}");
        }
    }
}

#[test]
fn a_color_book_color_reports_its_entry() {
    let dir = hermetic_tempdir();
    let file = plan(dir.path(), "dxf");
    paint(&file, Color::Rgb { r: 175, g: 43, b: 30 }, Some("RAL CLASSIC$RAL 3000"));
    let body = query(&file, &["--include-properties"]);
    let rows = lines(&body);
    assert_eq!(rows[0]["own"]["color"], json!([175, 43, 30]), "{body}");
    assert_eq!(rows[0]["own"]["color_name"], "RAL CLASSIC$RAL 3000", "{body}");
    assert!(rows[1]["own"].get("color_name").is_none(), "{body}");
}

/// Another program can save the drawing between reading its rows and reading the stored values.
#[test]
fn the_values_are_never_taken_from_another_version_of_the_drawing() {
    let dir = hermetic_tempdir();
    let file = plan(dir.path(), "dxf");
    let path = path_str(&file);
    let filter = SceneQueryFilter::default();
    let load = || {
        QueryPage::load_with_opts(path, "auto", false, &filter, PageCursor::new(0, 0), false).unwrap()
    };
    assert!(load().with_properties(path, "auto", true).is_ok());
    let page = load();
    paint(&file, Color::Rgb { r: 12, g: 34, b: 56 }, None);
    let error = page.with_properties(path, "auto", true).err().expect("the drawing has changed");
    assert_eq!(error.code(), CadErrorCode::InputChanged, "{error}");
    assert!(error.to_string().starts_with("InputChanged: "), "{error}");
}

#[test]
fn the_values_can_be_sent_back_to_an_edit() {
    let dir = hermetic_tempdir();
    for ext in ["dxf", "dwg"] {
        let file = plan(dir.path(), ext);
        let before = query(&file, &["--include-properties"]);
        let before = lines(&before);
        // Give each line the values of the next one.
        let handle = |row: &Value| row["handle_hex"].as_str().unwrap().to_owned();
        let operations: Vec<_> = (0..4)
            .map(|i| {
                let mut op = before[(i + 1) % 4]["own"].clone();
                op["op"] = json!("set");
                op["handle_hex"] = json!(handle(before[i]));
                op
            })
            .collect();
        let first = handle(before[0]);
        let (_, links) = run(&["query", path_str(&file), "--dependencies", &first, "--json"]);
        let edit = dir.path().join("edit.json");
        let spec = json!({"snapshot_version": links["snapshot_version"], "operations": operations});
        std::fs::write(&edit, spec.to_string()).unwrap();
        let out = dir.path().join(format!("moved.{ext}"));
        let (ok, body) =
            run(&["annotate", path_str(&file), "--edit", path_str(&edit), "-o", path_str(&out), "--json"]);
        assert!(ok, "{ext}: {body}");
        let after = query(&out, &["--include-properties"]);
        for (i, row) in lines(&after).into_iter().enumerate() {
            assert_eq!(row["own"], before[(i + 1) % 4]["own"], "{ext} line {i}");
        }
    }
}

#[test]
fn inserts_and_their_attributes_report_their_own_values() {
    let dir = hermetic_tempdir();
    let door = json!({"name": "DOOR", "entities": [
        {"type": "line", "from": [0, 0], "to": [90, 0], "color": "ByBlock"},
        {"type": "attdef", "tag": "NUMBER", "at": [10, 10], "height": 5, "default": "D-01"},
    ]});
    let insert = json!({"type": "insert", "block": "DOOR", "at": [0, 0],
        "attributes": {"NUMBER": "D-07"}});
    let spec = json!({"units": "mm", "blocks": [door], "entities": [insert]});
    for (ext, columns) in [("dxf", 1), ("dwg", 1), ("dxf", 3), ("dwg", 3)] {
        let file = create(dir.path(), &format!("door-{columns}.{ext}"), &spec);
        let mut doc = read(&file);
        let is_insert = |e: &&EntityType| matches!(e, EntityType::Insert(_));
        let handle = doc.entities().find(is_insert).expect("insert").common().handle;
        let Some(EntityType::Insert(door)) = doc.get_entity_mut(handle) else {
            panic!("no insert");
        };
        (door.column_count, door.column_spacing) = (columns, 200.);
        door.common.color = Color::Index(5);
        door.common.line_weight = LineWeight::Value(35);
        door.attributes[0].common.color = Color::Index(3);
        write(&file, &doc);

        let tag = format!("{ext}, {columns} columns");
        let body = query(&file, &["--instances", "--include-properties"]);
        assert_eq!(rows(&body, "instances").len(), usize::from(columns), "{tag}");
        for row in rows(&body, "instances") {
            assert_eq!(row["own"], own(5, "ByLayer", 35), "{tag}: {row}");
        }
        assert!(body["drawing_properties"]["linetypes"].is_array(), "{tag}: {body}");
        let plain = query(&file, &["--instances"]);
        assert!(plain["instances"][0].get("own").is_none(), "{tag}: {plain}");

        for (kind, color) in [("ATTRIB", json!(3)), ("LINE", json!("ByBlock"))] {
            let body = query(&file, &["--type", kind, "--include-properties"]);
            for row in rows(&body, "entities") {
                assert_eq!(row["own"]["color"], color, "{tag} {kind}: {row}");
            }
        }
    }
}

#[test]
fn real_drawings_report_what_the_file_stores() {
    let dir = hermetic_tempdir();
    let file = fixture(dir.path(), "lineweights.dwg");
    let doc = read(&file);
    let body = query(&file, &["--include-properties"]);
    let mut weights = std::collections::BTreeSet::new();
    for row in rows(&body, "entities") {
        let Some(entity) = doc.get_entity(Handle::new(row["handle"].as_u64().unwrap())) else {
            continue;
        };
        assert_eq!(row["own"], stored(&doc, entity.common()), "{row}");
        weights.insert(row["own"]["lineweight"].to_string());
    }
    assert!(weights.len() > 2, "{weights:?}");
    assert_eq!(body["drawing_properties"]["lineweight_display"], doc.header.lineweight_display);

    // R14 has no lineweights, so its objects follow the layer.
    let body = query(&fixture(dir.path(), "sample_AC1014.dwg"), &["--include-properties"]);
    let stored: Vec<_> = rows(&body, "entities").iter().filter_map(|row| row.get("own")).collect();
    assert!(!stored.is_empty(), "{body}");
    assert!(stored.iter().all(|own| own["lineweight"] == "ByLayer"), "{stored:?}");
}

/// Lineweights came with AutoCAD 2000. A weight in an older file has no meaning.
#[test]
fn an_r12_drawing_has_no_lineweights() {
    let dir = hermetic_tempdir();
    let file = dir.path().join("r12.dxf");
    let pairs = [
        "0", "SECTION", "2", "HEADER", "9", "$ACADVER", "1", "AC1009", "0", "ENDSEC", "0", "SECTION", "2",
        "ENTITIES", "0", "LINE", "8", "0", "62", "2", "370", "50", "10", "0", "20", "0", "11", "9", "21",
        "9", "0", "ENDSEC", "0", "EOF", "",
    ];
    std::fs::write(&file, pairs.join("\n")).unwrap();
    let body = query(&file, &["--include-properties"]);
    assert_eq!(rows(&body, "entities")[0]["own"], own(2, "ByLayer", "ByLayer"), "{body}");
}

/// Handles repeat between a drawing and its external references.
#[test]
fn objects_of_an_external_reference_have_no_own_values() {
    let dir = hermetic_tempdir();
    let dxf = |pairs: &[&str]| pairs.iter().map(|p| format!("{p}\n")).collect::<String>();
    let head = dxf(&["0", "SECTION", "2", "HEADER", "9", "$ACADVER", "1", "AC1009", "0", "ENDSEC"]);
    let line = |color: &str| {
        dxf(&["0", "LINE", "8", "0", "62", color, "10", "0", "20", "0", "11", "9", "21", "9"])
    };
    let entities = dxf(&["0", "SECTION", "2", "ENTITIES"]);
    let end = dxf(&["0", "ENDSEC", "0", "EOF"]);
    let part = format!("{head}{entities}{}{end}", line("3"));
    std::fs::write(dir.path().join("part.dxf"), part).unwrap();
    let block = dxf(&[
        "0", "SECTION", "2", "BLOCKS", "0", "BLOCK", "8", "0", "2", "PART", "70", "4", "10", "0", "20",
        "0", "3", "PART", "1", "part.dxf", "0", "ENDBLK", "8", "0", "0", "ENDSEC",
    ]);
    let insert = dxf(&["0", "INSERT", "8", "0", "2", "PART", "10", "50", "20", "0"]);
    let host = dir.path().join("host.dxf");
    std::fs::write(&host, format!("{head}{block}{entities}{insert}{}{end}", line("2"))).unwrap();

    let body = query(&host, &["--type", "LINE", "--include-properties"]);
    let own_of = |external: bool| {
        let rows = rows(&body, "entities").iter();
        rows.filter(|r| (r["source_document_id"] != 0) == external).map(|r| r.get("own")).collect()
    };
    let (host_rows, part_rows): (Vec<_>, Vec<_>) = (own_of(false), own_of(true));
    assert_eq!(host_rows, [Some(&own(2, "ByLayer", "ByLayer"))], "{body}");
    assert_eq!(part_rows, [None::<&Value>], "{body}");
}

#[test]
fn requests_without_rows_of_one_layout_are_refused() {
    let dir = hermetic_tempdir();
    let file = plan(dir.path(), "dxf");
    for flags in [&["--count-only"][..], &["--group-by", "layer"], &["--layout", "all"]] {
        let args = [&["query", path_str(&file), "--include-properties", "--json"][..], flags].concat();
        let (ok, body) = run(&args);
        assert!(!ok, "{flags:?}: {body}");
        let message = body["message"].as_str().unwrap();
        assert!(message.contains("include_properties"), "{flags:?}: {body}");
    }

    let base = Pyo3QueryOpts {
        path: path_str(&file),
        layout: "auto",
        bbox: None,
        layers: &[],
        types: &[],
        block_name: None,
        include_points: false,
        limit: 200,
        auto_rotate: true,
        offset: 0,
        include_occluded: false,
        source: None,
        count_only: false,
        group_by: None,
        suggest_links: None,
        dependencies: None,
        include_blocks: false,
        include_properties: true,
    };
    assert!(pyo3_query_json(&base).is_ok());
    let grouped = Pyo3QueryOpts { group_by: Some(" Block_Name "), include_properties: false, ..base };
    let counts: Value = serde_json::from_str(&pyo3_query_json(&grouped).unwrap()).unwrap();
    assert_eq!(counts["scope"], "instances");
    let points = Pyo3QueryOpts { include_points: true, ..grouped };
    let error = String::from(pyo3_query_json(&points).expect_err("instance groups have no points"));
    assert!(error.contains("include_points"), "{error}");
    for counts in [
        Pyo3QueryOpts { count_only: true, include_points: true, include_properties: false, ..base },
        Pyo3QueryOpts { group_by: Some("layer"), include_points: true, include_properties: false, ..base },
    ] {
        let error = String::from(pyo3_query_json(&counts).expect_err("counts have no points"));
        assert!(error.contains("counts carry no point data"), "{error}");
    }
    for opts in [
        Pyo3QueryOpts { count_only: true, ..base },
        Pyo3QueryOpts { group_by: Some("layer"), ..base },
        Pyo3QueryOpts { layout: "all", ..base },
        Pyo3QueryOpts { path: path_str(dir.path()), ..base },
    ] {
        let error = String::from(pyo3_query_json(&opts).expect_err("needs the rows of one layout"));
        assert!(error.contains("`include_properties` needs the rows of one layout"), "{error}");
    }
}

#[cfg(feature = "agent-compiler")]
#[test]
fn a_script_can_ask_for_the_values() {
    let dir = hermetic_tempdir();
    plan(dir.path(), "dxf");
    let code = "return cad.open('plan.dxf').query({ include_properties: true })\
                .entities.map(e => e.own.color);";
    let (ok, body) = run(&["eval", "--code", code, "--workspace", path_str(dir.path()), "--json"]);
    assert!(ok, "{body}");
    let mut colors: Vec<_> = body["result"].as_array().unwrap().iter().map(Value::to_string).collect();
    colors.sort_unstable();
    assert_eq!(colors, ["\"ByBlock\"", "\"ByLayer\"", "1", "5"], "{body}");

    std::fs::create_dir(dir.path().join("parts")).unwrap();
    let code = "return cad.query('parts', { include_properties: true });";
    let (ok, body) = run(&["eval", "--code", code, "--workspace", path_str(dir.path()), "--json"]);
    assert!(!ok, "{body}");
    assert!(body.to_string().contains("needs the rows of one layout"), "{body}");
}
