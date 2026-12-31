#![cfg(feature = "cli")]
//! The box of a `SHAPE` object is the box of the strokes that are drawn for it (#803).
mod support;

use acadrust::entities::{Insert, Shape};
use acadrust::tables::TextStyle;
use acadrust::{BlockRecord, CadDocument, DwgWriter, DxfWriter, EntityType, Vector3};
use serde_json::Value;
use std::path::Path;
use support::{hermetic_cmd, hermetic_tempdir, path_str};

/// The corners of the built-in shape BOX, 2 by 2 units with its origin on the left side.
const BOX: [[f64; 2]; 4] = [[0.0, -1.0], [2.0, -1.0], [2.0, 1.0], [0.0, 1.0]];
/// The corners of the shape in [`shape_file`].
const TALL: [[f64; 2]; 4] = [[0.0, 0.0], [3.0, 0.0], [3.0, 4.0], [0.0, 4.0]];

fn run(args: &[&str]) -> Value {
    run_in(Path::new("."), args)
}

fn run_in(folder: &Path, args: &[&str]) -> Value {
    let out = hermetic_cmd().current_dir(folder).args(args).output().expect("spawn maiyulao-cad");
    assert!(out.status.success(), "{args:?} failed: {}", String::from_utf8_lossy(&out.stderr));
    serde_json::from_slice(&out.stdout).expect("JSON stdout")
}

/// A shape file with number 1, `TALL`: 3 east, 4 north, 3 west and 4 south.
fn shape_file() -> Vec<u8> {
    shape_file_of(b"TALL\0\x30\x44\x38\x4c\0")
}

fn shape_file_of(glyph: &[u8]) -> Vec<u8> {
    let mut file = b"AutoCAD-86 shapes 1.1\r\n\x1a".to_vec();
    for word in [1, 1, 1, 1, glyph.len() as u16] {
        file.extend(word.to_le_bytes());
    }
    file.extend(glyph);
    file
}

fn turned([x, y]: [f64; 2], degrees: f64) -> [f64; 2] {
    let (sin, cos) = degrees.to_radians().sin_cos();
    [x * cos - y * sin, x * sin + y * cos]
}

/// A shape of size 5 and width factor 1.5 at (10, 10), turned by 30 degrees.
fn in_drawing([x, y]: [f64; 2]) -> [f64; 2] {
    let [x, y] = turned([x * 5.0 * 1.5, y * 5.0], 30.0);
    [x + 10.0, y + 10.0]
}

/// The block reference scales by 2 and 3, turns by 40 degrees and stands at (100, 50).
fn in_reference(point: [f64; 2]) -> [f64; 2] {
    let [x, y] = turned([point[0] * 2.0, point[1] * 3.0], 40.0);
    [x + 100.0, y + 50.0]
}

fn bounds(points: impl Iterator<Item = [f64; 2]>) -> [f64; 4] {
    points.fold([f64::MAX, f64::MAX, f64::MIN, f64::MIN], |b, [x, y]| {
        [b[0].min(x), b[1].min(y), b[2].max(x), b[3].max(y)]
    })
}

fn placed_shape(number: i32, name: &str) -> Shape {
    let mut shape = Shape::new();
    shape.shape_number = number;
    shape.shape_name = name.into();
    shape.insertion_point = Vector3::new(10.0, 10.0, 0.0);
    shape.size = 5.0;
    shape.relative_x_scale = 1.5;
    shape.rotation = 30f64.to_radians();
    shape
}

/// One shape of `font`, in model space or in a block reference.
fn save(path: &Path, font: &str, mut shape: Shape, reference: Option<Insert>) {
    let mut doc = CadDocument::new();
    let mut style = TextStyle::new("");
    style.handle = doc.allocate_handle();
    style.font_file = font.into();
    style.is_shape_file = true;
    shape.style_handle = Some(style.handle);
    doc.text_styles.add_allow_duplicate(style);
    if let Some(reference) = reference {
        let mut block = BlockRecord::new(&reference.block_name);
        block.handle = doc.allocate_handle();
        shape.common.owner_handle = block.handle;
        doc.block_records.add(block).unwrap();
        doc.add_entity(EntityType::Insert(reference)).unwrap();
    }
    doc.add_entity(EntityType::Shape(shape)).unwrap();
    if path.extension().is_some_and(|ext| ext == "dwg") {
        DwgWriter::write_to_file(path, &doc).unwrap();
    } else {
        DxfWriter::new(&doc).write_to_file(path).unwrap();
    }
}

fn reference() -> Insert {
    let mut insert = Insert::new("MARK", Vector3::new(100.0, 50.0, 0.0));
    insert.set_x_scale(2.0);
    insert.set_y_scale(3.0);
    insert.rotation = 40f64.to_radians();
    insert
}

fn array(value: &Value) -> [f64; 4] {
    std::array::from_fn(|i| value[i].as_f64().unwrap_or(f64::NAN))
}

fn rendered_box(path: &Path, more: &[&str]) -> [f64; 4] {
    let svg = path.with_extension("svg");
    let args = ["render", path_str(path), "-o", path_str(&svg), "--json"];
    array(&run(&[&args, more].concat())["bbox"])
}

/// The box in the summary of a script.
fn summary_box(path: &Path) -> [f64; 4] {
    let (folder, name) = (path.parent().unwrap(), Path::new(path.file_name().unwrap()));
    let code = format!("cad.open({:?}).summary().bbox", path_str(name));
    array(&run_in(folder, &["eval", "--json", "--code", &code])["result"])
}

/// The boxes that `inspect`, `render` and `query` report.
fn reported_boxes(path: &Path) -> [(&'static str, [f64; 4]); 3] {
    let inspected = &run(&["inspect", path_str(path), "--json"])["inspect"]["bbox"];
    let found = run(&["query", path_str(path), "--type", "SHAPE", "--json"]);
    [
        ("inspect", ["xmin", "ymin", "xmax", "ymax"].map(|k| inspected[k].as_f64().unwrap())),
        ("render", rendered_box(path, &[])),
        ("query", array(&found["entities"][0]["bbox"])),
    ]
}

/// `inspect` and `render` round a box outwards to hundredths.
fn near(got: [f64; 4], expected: [f64; 4]) -> bool {
    got.iter().zip(expected).all(|(a, b)| (a - b).abs() < 0.011)
}

#[test]
fn a_drawn_shape_is_bounded_by_its_strokes() {
    let ws = hermetic_tempdir();
    std::fs::write(ws.path().join("own_803.shx"), shape_file()).unwrap();
    let mut wrong = Vec::new();
    for (font, number, name, corners) in
        [("ltypeshp.shx", 132, "BOX", BOX), ("own_803.shx", 1, "TALL", TALL)]
    {
        for ext in ["dwg", "dxf"] {
            for in_block in [false, true] {
                let path = ws.path().join(format!("{name}_{in_block}.{ext}"));
                save(&path, font, placed_shape(number, name), in_block.then(reference));
                let expected = if in_block {
                    bounds(corners.map(|p| in_reference(in_drawing(p))).into_iter())
                } else {
                    bounds(corners.map(in_drawing).into_iter())
                };
                let summary = ("summary", summary_box(&path));
                for (source, got) in reported_boxes(&path).into_iter().chain([summary]) {
                    if !near(got, expected) {
                        wrong.push(format!("{name} {ext} in_block={in_block} {source}: {got:.3?} != {expected:.3?}"));
                    }
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// A drawing with a style of `font` and `child` attached at (100, 50).
fn host_of(child: &str, font: &str) -> CadDocument {
    let mut host = CadDocument::new();
    let mut style = TextStyle::new("");
    (style.font_file, style.is_shape_file) = (font.into(), true);
    host.text_styles.add_allow_duplicate(style);
    let mut block = BlockRecord::new("CHILD");
    block.flags.is_xref = true;
    block.xref_path = child.into();
    block.handle = host.allocate_handle();
    host.block_records.add(block).unwrap();
    let insert = Insert::new("CHILD", Vector3::new(100.0, 50.0, 0.0));
    host.add_entity(EntityType::Insert(insert)).unwrap();
    host
}

/// Every drawing finds its shapes in its own styles.
#[test]
fn a_shape_of_an_xref_is_bounded_with_the_styles_of_its_own_file() {
    let ws = hermetic_tempdir();
    std::fs::write(ws.path().join("own_803.shx"), shape_file()).unwrap();
    for (font, host_font, number, name, corners) in [
        ("ltypeshp.shx", "absent_803.shx", 132, "BOX", Some(BOX)),
        ("own_803.shx", "ltypeshp.shx", 1, "TALL", Some(TALL)),
        ("absent_803.shx", "ltypeshp.shx", 132, "BOX", None),
    ] {
        let child = format!("child_{name}_{}.dwg", corners.is_some());
        save(&ws.path().join(&child), font, placed_shape(number, name), None);
        let host = host_of(&child, host_font);
        let path = ws.path().join(format!("host_{name}_{}.dxf", corners.is_some()));
        DxfWriter::new(&host).write_to_file(&path).unwrap();
        let [x0, y0, x1, y1] = corners.map_or([7.5, 7.5, 12.5, 12.5], |c| bounds(c.map(in_drawing).into_iter()));
        for (source, got) in reported_boxes(&path) {
            assert!(near(got, [x0 + 100.0, y0 + 50.0, x1 + 100.0, y1 + 50.0]), "{font} {source}: {got:?}");
        }
    }
}

/// The shape file of an xref lies beside the xref or beside the host. Its own folder comes first.
#[test]
fn a_shape_of_an_xref_in_another_folder_has_one_box() {
    let unit = [[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]];
    let tall = Some(shape_file());
    let small = Some(shape_file_of(b"TALL\0\x10\x14\x18\x1c\0"));
    let mut wrong = Vec::new();
    for (case, beside_host, beside_child, in_option, corners) in [
        ("host", &tall, &None, &None, TALL),
        ("child", &None, &tall, &None, TALL),
        ("both", &small, &tall, &None, TALL),
        ("both, swapped", &tall, &small, &None, unit),
        ("option", &None, &None, &tall, TALL),
    ] {
        let ws = hermetic_tempdir();
        let fonts = hermetic_tempdir();
        let (host_dir, child_dir) = (ws.path().to_owned(), ws.path().join("refs"));
        std::fs::create_dir(&child_dir).unwrap();
        for (folder, file) in
            [(&host_dir, beside_host), (&child_dir, beside_child), (&fonts.path().to_owned(), in_option)]
        {
            if let Some(file) = file {
                std::fs::write(folder.join("own_803.shx"), file).unwrap();
            }
        }
        save(&child_dir.join("child.dwg"), "own_803.shx", placed_shape(1, "TALL"), None);
        let path = host_dir.join("host.dxf");
        DxfWriter::new(&host_of("refs/child.dwg", "ltypeshp.shx")).write_to_file(&path).unwrap();
        let [x0, y0, x1, y1] = bounds(corners.map(in_drawing).into_iter());
        let expected = [x0 + 100.0, y0 + 50.0, x1 + 100.0, y1 + 50.0];
        let extra = ["--shx-dir", path_str(fonts.path())];
        let mut boxes = vec![("render --shx-dir", rendered_box(&path, &extra))];
        if in_option.is_none() {
            boxes.extend(reported_boxes(&path));
        }
        for (source, got) in boxes {
            if !near(got, expected) {
                wrong.push(format!("{case} {source}: {got:.3?} != {expected:.3?}"));
            }
        }
        let svg = path.with_extension("svg");
        let render = ["render", path_str(&path), "-o", path_str(&svg), "--json"];
        let drawn = run(&[&render[..], &extra[..]].concat());
        if drawn["unsupported_kinds"] != serde_json::json!([]) {
            wrong.push(format!("{case}: drawn as a placeholder"));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// The file is only known to `render`, which must not cut what it draws or report the file as missing.
#[test]
fn the_fonts_of_a_request_count_for_the_rendered_box() {
    let ws = hermetic_tempdir();
    let fonts = hermetic_tempdir();
    std::fs::write(fonts.path().join("own_803.shx"), shape_file()).unwrap();
    let path = ws.path().join("drawing.dwg");
    save(&path, "own_803.shx", placed_shape(1, "TALL"), None);
    let expected = bounds(TALL.map(in_drawing).into_iter());
    for format in ["svg", "png", "pdf"] {
        let out = path.with_extension(format);
        let args = ["render", path_str(&path), "-o", path_str(&out), "--json"];
        let extra = ["--shx-dir", path_str(fonts.path())];
        let result = run(&[&args[..], &extra[..]].concat());
        assert!(near(array(&result["bbox"]), expected), "{format}: {result} != {expected:?}");
        assert!(!result.to_string().contains("missing_shx_fonts"), "{format}: {result}");
    }
    assert!(near(rendered_box(&path, &[]), [7.5, 7.5, 12.5, 12.5]), "placeholder without the file");
}

#[test]
fn a_placeholder_keeps_the_box_of_its_size() {
    let ws = hermetic_tempdir();
    let mut scaled = Insert::new("MARK", Vector3::new(100.0, 50.0, 0.0));
    scaled.set_x_scale(2.0);
    scaled.set_y_scale(2.0);
    for (case, reference, expected) in [
        ("model", None, [7.5, 7.5, 12.5, 12.5]),
        ("block", Some(scaled), [115.0, 65.0, 125.0, 75.0]),
    ] {
        let path = ws.path().join(format!("{case}.dwg"));
        save(&path, "absent_803.shx", placed_shape(132, "BOX"), reference);
        for (source, got) in reported_boxes(&path) {
            assert!(near(got, expected), "{case} {source}: {got:?}");
        }
    }
}

/// A window beside the insertion point, where only the strokes are.
#[test]
fn a_window_over_the_strokes_finds_the_shape() {
    let ws = hermetic_tempdir();
    let path = ws.path().join("drawing.dwg");
    let mut shape = placed_shape(132, "BOX");
    (shape.rotation, shape.relative_x_scale) = (0.0, 1.0);
    save(&path, "ltypeshp.shx", shape, None);
    let window = ["--bbox", "16,4,21,16"];
    let query = ["query", path_str(&path), "--type", "SHAPE", "--json"];
    assert_eq!(run(&[&query[..], &window[..]].concat())["total"], 1);
    let svg = ws.path().join("window.svg");
    let render = ["render", path_str(&path), "-o", path_str(&svg), "--json"];
    assert_eq!(run(&[&render[..], &window[..]].concat())["elements_written"], 1);
}
