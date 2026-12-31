#![cfg(feature = "cli")]
//! Signals of `inspect` that a reader uses to judge whether a drawing was read in full.
mod support;

use acadrust::entities::hatch::{BoundaryEdge, BoundaryPath, PolylineEdge};
use acadrust::entities::{Hatch, Line, Shape, Text};
use acadrust::tables::linetype::LineTypeComplexContent;
use acadrust::tables::{LineType, LineTypeElement, TextStyle};
use acadrust::{CadDocument, DwgWriter, DxfWriter, EntityType, Vector2, Vector3};
use serde_json::{json, Value};
use std::path::Path;
use support::{hermetic_cmd, hermetic_tempdir, path_str};

fn run(args: &[&str]) -> Value {
    run_with_shx(args, None)
}

fn run_with_shx(args: &[&str], fonts: Option<(&str, &Path)>) -> Value {
    let mut cmd = hermetic_cmd();
    if let Some((key, dir)) = fonts {
        cmd.env(key, dir);
    }
    let out = cmd
        .args(args)
        .output()
        .expect("spawn maiyulao-cad");
    assert!(
        out.status.success(),
        "{args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).expect("JSON stdout")
}

fn inspect(path: &Path) -> Value {
    run(&["inspect", path_str(path), "--json"])["inspect"].take()
}

fn missing_font_reasons(output: &Value) -> Vec<&str> {
    output["degraded_reasons"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter(|r| r.starts_with("missing_shx_fonts("))
        .collect()
}

/// An AcGi stream with a rectangle (record 6) and one Unicode text (record 36).
fn proxy_graphics(text: &str) -> Vec<u8> {
    let corners = [
        [0.0, 0.0],
        [240.0, 0.0],
        [240.0, 5000.0],
        [0.0, 5000.0],
        [0.0, 0.0],
    ];
    let mut outline = (corners.len() as u32).to_le_bytes().to_vec();
    for [x, y] in corners {
        outline.extend([x, y, 0.0_f64].iter().flat_map(|v| v.to_le_bytes()));
    }
    let mut label: Vec<u8> = [120.0_f64, 2500.0, 0.0]
        .iter()
        .flat_map(|v| v.to_le_bytes())
        .collect();
    label.extend([0; 48]); // normal and direction
    label.extend(100.0_f64.to_le_bytes()); // height
    label.extend([0; 16]); // width factor and oblique angle
    label.extend(text.encode_utf16().chain([0]).flat_map(u16::to_le_bytes));
    label.resize(label.len().next_multiple_of(4), 0);

    let mut records = Vec::new();
    for (kind, data) in [(6_u32, outline), (36, label)] {
        records.extend((8 + data.len() as u32).to_le_bytes());
        records.extend(kind.to_le_bytes());
        records.extend(data);
    }
    let mut stream = (8 + records.len() as u32).to_le_bytes().to_vec();
    stream.extend(2_u32.to_le_bytes());
    stream.extend(records);
    stream
}

/// The group codes 92 and 310 of saved proxy graphics.
fn graphics_codes(text: &str) -> String {
    let graphics = proxy_graphics(text);
    let hex: String = graphics.iter().map(|b| format!("{b:02X}")).collect();
    let chunks: String = hex
        .as_bytes()
        .chunks(254)
        .map(|c| format!("310\n{}\n", std::str::from_utf8(c).unwrap()))
        .collect();
    format!("92\n{}\n{chunks}", graphics.len())
}

fn write_wall_proxy(path: &Path, text: &str) {
    let graphics = graphics_codes(text);
    let dxf = format!(
        "0\nSECTION\n2\nHEADER\n9\n$ACADVER\n1\nAC1021\n0\nENDSEC\n\
         0\nSECTION\n2\nCLASSES\n0\nCLASS\n1\nAEC_WALL\n2\nAecDbWall\n3\nAecArchBase70\n\
         90\n0\n91\n1\n280\n1\n281\n1\n0\nENDSEC\n\
         0\nSECTION\n2\nENTITIES\n\
         0\nACAD_PROXY_ENTITY\n5\n101\n100\nAcDbEntity\n8\n0\n100\nAcDbProxyEntity\n\
         90\n498\n91\n500\n95\n25\n70\n0\n{graphics}93\n0\n94\n0\n\
         0\nENDSEC\n0\nEOF\n"
    );
    std::fs::write(path, dxf).expect("write dxf");
}

#[test]
fn proxy_labels_match_inspect_and_exclude_class_banners() {
    let ws = hermetic_tempdir();
    for (name, raw, expected) in [
        ("annotation", r"{\C1;W1}", 1),
        ("banner", "AecDbWall (AecArchBase70)", 0),
    ] {
        let input = ws.path().join(format!("{name}.dxf"));
        let output = input.with_extension("png");
        let labels = input.with_extension("json");
        write_wall_proxy(&input, raw);
        let info = inspect(&input);
        let texts = info["texts"].as_array().unwrap();
        assert_eq!(texts.len(), expected, "{info}");
        run(&[
            "render",
            path_str(&input),
            "-o",
            path_str(&output),
            "--labels-json",
            path_str(&labels),
            "--max-px",
            "512",
            "--json",
        ]);
        let data: Value = serde_json::from_slice(&std::fs::read(labels).unwrap()).unwrap();
        let items = data["labels"].as_array().unwrap();
        assert_eq!(items.len(), texts.len(), "{data}");
        if expected == 1 {
            assert_eq!(items[0]["text"], "W1");
            assert_eq!(items[0]["text"], texts[0]["text"]);
            assert_eq!(items[0]["handle"], "101");
            assert_eq!(items[0]["handle"], texts[0]["handle"]);
            assert_eq!(items[0]["etype"], texts[0]["type"]);
        }
    }
}

/// A custom object that no enabler decodes, saved with its plain DXF group codes.
fn write_custom_proxy(path: &Path, class: &str, codes: &str) {
    let dxf = format!(
        "0\nSECTION\n2\nHEADER\n9\n$ACADVER\n1\nAC1021\n0\nENDSEC\n\
         0\nSECTION\n2\nENTITIES\n0\n{class}\n5\n1A0\n8\n0\n{codes}\
         0\nLINE\n5\n1A1\n8\n0\n10\n0\n20\n0\n11\n100\n21\n200\n\
         0\nENDSEC\n0\nEOF\n"
    );
    std::fs::write(path, dxf).expect("write dxf");
}

/// Inspect and the label export admit the same proxy texts, even on extreme input.
#[test]
fn proxy_labels_and_inspect_drop_the_same_unusable_texts() {
    let ws = hermetic_tempdir();
    for (class, codes, expected) in [
        // No height and a single anchor: nothing to draw.
        ("ZERO_NOTE", "10\n5\n20\n5\n1\nZ1\n", None),
        // An application stub label beside real proxy strokes.
        ("STUB_NOTE", "10\n0\n20\n0\n10\n40\n20\n0\n40\n2.5\n1\nAcDbStubLabel\n", None),
        // 20 tall inside an 8 tall proxy: inspect keeps the stream height.
        ("REAL_NOTE", "10\n0\n20\n100\n10\n40\n20\n108\n40\n20\n1\nW1\n", Some(("W1", 20.0))),
    ] {
        let input = ws.path().join(format!("{class}.dxf"));
        let output = input.with_extension("png");
        let labels = input.with_extension("json");
        write_custom_proxy(&input, class, codes);
        let info = inspect(&input);
        let texts = info["texts"].as_array().unwrap();
        run(&[
            "render",
            path_str(&input),
            "-o",
            path_str(&output),
            "--labels-json",
            path_str(&labels),
            "--max-px",
            "512",
            "--json",
        ]);
        let data: Value = serde_json::from_slice(&std::fs::read(labels).unwrap()).unwrap();
        let items = data["labels"].as_array().unwrap();
        assert_eq!(items.len(), texts.len(), "{class}: {data} vs {info}");
        let Some((text, height)) = expected else {
            assert!(texts.is_empty(), "{class}: {info}");
            continue;
        };
        assert_eq!(texts.len(), 1, "{class}: {info}");
        let (label, row) = (&items[0], &texts[0]);
        assert_eq!(row["text"], text);
        assert_eq!(label["text"], row["text"]);
        assert_eq!(label["handle"], "1A0");
        assert_eq!(label["handle"], row["handle"]);
        assert_eq!(label["etype"], row["type"]);
        assert!((row["height"].as_f64().unwrap() - height).abs() < 1e-9, "{info}");
        assert_eq!(label["world_xy"], json!([row["x"], row["y"]]), "{data} vs {info}");
    }
}

/// The class banner means that the application drew a box in place of its object (#741).
#[test]
fn proxy_drawn_as_a_class_banner_needs_the_oda_fallback() {
    let ws = hermetic_tempdir();
    let stand_in = ws.path().join("stand_in.dxf");
    write_wall_proxy(&stand_in, "AecDbWall (AecArchBase70)");
    let out = inspect(&stand_in);
    assert_eq!(
        out["entity_types"],
        json!({"ACAD_PROXY_ENTITY": 1}),
        "{out}"
    );
    assert_eq!(out["needs_oda_fallback"], true, "{out}");
    assert_eq!(
        out["oda_fallback_reason"], "proxy_class_banners_filtered(1)",
        "{out}"
    );

    // Saved graphics with their own annotation are complete, and stay without the flag.
    let drawn = ws.path().join("drawn.dxf");
    write_wall_proxy(&drawn, "Wall W1");
    let out = inspect(&drawn);
    assert_eq!(out["texts"][0]["text"], "Wall W1", "{out}");
    assert_eq!(out["warning_counts"]["ACAD_PROXY_FALLBACK"], 1, "{out}");
    assert_eq!(out["needs_oda_fallback"], false, "{out}");
}

/// A banner on an object that a decoder reads does not hide its geometry (#741).
#[test]
fn decoded_object_with_a_class_banner_needs_no_oda_fallback() {
    let ws = hermetic_tempdir();
    let path = ws.path().join("tch_wall.dxf");
    let graphics = graphics_codes("TCH_WALL");
    let dxf = format!(
        "0\nSECTION\n2\nHEADER\n9\n$ACADVER\n1\nAC1021\n0\nENDSEC\n\
         0\nSECTION\n2\nCLASSES\n0\nCLASS\n1\nTCH_WALL\n2\nTDbWall\n3\nTArch\n\
         90\n0\n91\n1\n280\n1\n281\n1\n0\nENDSEC\n\
         0\nSECTION\n2\nENTITIES\n\
         0\nTCH_WALL\n5\n101\n100\nAcDbEntity\n8\nWALL\n{graphics}\
         10\n0.0\n20\n0.0\n11\n1000.0\n21\n0.0\n40\n200.0\n\
         0\nENDSEC\n0\nEOF\n"
    );
    std::fs::write(&path, dxf).expect("write dxf");
    let out = inspect(&path);
    assert_eq!(
        out["warning_counts"]["proxy_class_banners_filtered"], 1,
        "{out}"
    );
    assert_eq!(out["needs_oda_fallback"], false, "{out}");
}

const TWO_FONTS_DXF: &str = "0\nSECTION\n2\nHEADER\n9\n$ACADVER\n1\nAC1021\n0\nENDSEC\n\
    0\nSECTION\n2\nTABLES\n\
    0\nTABLE\n2\nSTYLE\n5\n3\n70\n2\n\
    0\nSTYLE\n5\n51\n2\nNOTE\n70\n0\n40\n0\n41\n1\n50\n0\n71\n0\n42\n3\n3\nabsent_note_741.shx\n4\n\n\
    0\nSTYLE\n5\n52\n2\nDIMTXT\n70\n0\n40\n0\n41\n1\n50\n0\n71\n0\n42\n3\n3\nabsent_dim_741.shx\n4\n\n\
    0\nENDTAB\n\
    0\nTABLE\n2\nDIMSTYLE\n5\nA\n70\n1\n\
    0\nDIMSTYLE\n105\n53\n2\nD1\n70\n0\n140\n3\n340\n52\n\
    0\nENDTAB\n0\nENDSEC\n\
    0\nSECTION\n2\nENTITIES\n\
    0\nTEXT\n5\n61\n8\n0\n7\nNOTE\n10\n0\n20\n20\n30\n0\n40\n3\n1\nA\n";
const DIMENSION_DXF: &str = "0\nDIMENSION\n5\n62\n100\nAcDbEntity\n8\n0\n100\nAcDbDimension\n\
    10\n100\n20\n10\n30\n0\n11\n50\n21\n10\n31\n0\n70\n32\n3\nD1\n\
    100\nAcDbAlignedDimension\n13\n0\n23\n0\n33\n0\n14\n100\n24\n0\n34\n0\n50\n0\n\
    100\nAcDbRotatedDimension\n";

/// `inspect` and `render` count the missing fonts by one rule (#741).
#[test]
fn inspect_and_render_agree_on_missing_shx_fonts() {
    let ws = hermetic_tempdir();
    for (name, dimension, fonts) in [
        ("text_only", "", json!(["absent_note_741.shx"])),
        (
            "with_dimension",
            DIMENSION_DXF,
            json!(["absent_dim_741.shx", "absent_note_741.shx"]),
        ),
    ] {
        let dxf = ws.path().join(format!("{name}.dxf"));
        std::fs::write(
            &dxf,
            format!("{TWO_FONTS_DXF}{dimension}0\nENDSEC\n0\nEOF\n"),
        )
        .unwrap();
        let png = ws.path().join(format!("{name}.png"));
        let inspected = inspect(&dxf);
        let rendered = run(&["render", path_str(&dxf), "-o", path_str(&png), "--json"]);
        assert_eq!(inspected["missing_shx_fonts"], fonts, "{name}");
        let expected = format!("missing_shx_fonts({})", fonts.as_array().unwrap().len());
        assert_eq!(missing_font_reasons(&inspected), [&expected], "{name}");
        assert_eq!(missing_font_reasons(&rendered), [&expected], "{name}");
    }
}

const SYMBOL_FONT: &str = "absent_symbols_811.shx";

/// A hatch, or the control line, and at most one object that draws with `SYMBOL_FONT`.
fn drawing_with_symbol_style(case: &str) -> CadDocument {
    let square = |min: f64, max: f64| {
        let corners = [[min, min], [max, min], [max, max], [min, max]];
        let corners = corners.map(|[x, y]| Vector2::new(x, y)).to_vec();
        let mut path = BoundaryPath::new();
        path.add_edge(BoundaryEdge::Polyline(PolylineEdge::new(corners, true)));
        path
    };
    let mut doc = CadDocument::new();
    let mut style = TextStyle::new("SYMBOLS");
    style.handle = doc.allocate_handle();
    style.font_file = SYMBOL_FONT.into();
    style.is_shape_file = case == "shape";
    let mut line = Line::from_coords(0.0, 0.0, 0.0, 100.0, 0.0, 0.0);
    let mut hatch = Hatch::solid();
    hatch.add_path(square(0.0, 100.0));
    match case {
        "hatch_with_hole" => hatch.add_path(square(40.0, 60.0)),
        "text" => {
            let mut text = Text::with_value("A", Vector3::ZERO).with_height(5.0);
            text.style = "SYMBOLS".into();
            doc.add_entity(EntityType::Text(text)).unwrap();
        }
        "shape" => {
            let mut shape = Shape::new();
            shape.shape_number = 65;
            shape.style_name = "SYMBOLS".into();
            shape.style_handle = Some(style.handle);
            doc.add_entity(EntityType::Shape(shape)).unwrap();
        }
        "linetype_on_line" | "linetype_on_hatch" => {
            let mut letter = LineTypeElement::dash(5.0);
            let complex = letter.complex_mut();
            complex.style_handle = style.handle;
            complex.content = LineTypeComplexContent::Text { text: "A".into() };
            let mut linetype = LineType::new("LETTERS");
            linetype.add_element(letter);
            linetype.add_element(LineTypeElement::space(-5.0));
            doc.line_types.add(linetype).unwrap();
            if case == "linetype_on_line" {
                line.common.linetype = "LETTERS".into();
            } else {
                hatch.common.linetype = "LETTERS".into();
            }
        }
        _ => {}
    }
    doc.text_styles.add(style).unwrap();
    if matches!(case, "line" | "linetype_on_line") {
        doc.add_entity(EntityType::Line(line)).unwrap();
    }
    if case != "line" {
        doc.add_entity(EntityType::Hatch(Box::new(hatch))).unwrap();
    }
    doc
}

/// A fill draws without fonts. It does not hide the font that other content needs (#811).
#[test]
fn only_content_that_draws_with_fonts_is_degraded_by_a_missing_font() {
    let ws = hermetic_tempdir();
    let mut wrong = Vec::new();
    for (case, needs_font) in [
        ("line", false),
        ("hatch", false),
        ("hatch_with_hole", false),
        ("text", true),
        ("shape", true),
        ("linetype_on_line", true),
        // The fill does not draw this linetype. Any complex linetype keeps the full font check.
        ("linetype_on_hatch", true),
    ] {
        let doc = drawing_with_symbol_style(case);
        // The inventory API still includes unused styles. Query reports scene dependencies.
        let inventory = cad_shx::find_missing_shx_fonts_with_registry(
            &doc, &cad_shx::ShxFontRegistry::default(),
        );
        assert!(inventory.iter().any(|name| name == SYMBOL_FONT), "{case}: {inventory:?}");
        for ext in ["dwg", "dxf"] {
            let dir = ws.path().join(format!("{case}_{ext}"));
            std::fs::create_dir(&dir).unwrap();
            let path = dir.join(format!("drawing.{ext}"));
            if ext == "dwg" {
                DwgWriter::write_to_file(&path, &doc).unwrap();
            } else {
                DxfWriter::new(&doc).write_to_file(&path).unwrap();
            }
            let png = dir.join("out.png");
            for font_present in [false, true] {
                if font_present {
                    let font = acadrust::render::acadrust_shx();
                    std::fs::write(dir.join(SYMBOL_FONT), font).unwrap();
                }
                let expected = if needs_font && !font_present {
                    vec!["missing_shx_fonts(1)"]
                } else {
                    vec![]
                };
                let rendered = run(&["render", path_str(&path), "-o", path_str(&png), "--json"]);
                let inspected = inspect(&path);
                let queried = run(&["query", path_str(&path), "--json"]);
                assert_eq!(
                    queried["missing_shx_fonts"], inspected["missing_shx_fonts"],
                    "{case}.{ext}, font present: {font_present}"
                );
                for (command, out) in [("inspect", inspected), ("render", rendered)] {
                    let clean = needs_font || out["degraded"] == false;
                    if missing_font_reasons(&out) != expected || !clean {
                        let reasons = &out["degraded_reasons"];
                        wrong.push(format!(
                            "{command} {case}.{ext}, font present: {font_present}: {reasons}"
                        ));
                    }
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[test]
fn query_and_inspect_resolve_configured_and_bundled_shx_fonts() {
    let ws = hermetic_tempdir();
    let path = ws.path().join("text.dxf");
    let doc = drawing_with_symbol_style("text");
    DxfWriter::new(&doc).write_to_file(&path).unwrap();

    let check = |fonts: Option<(&str, &Path)>, expected: Value| {
        let inspect = run_with_shx(&["inspect", path_str(&path), "--json"], fonts);
        let query = run_with_shx(&["query", path_str(&path), "--json"], fonts);
        assert_eq!(inspect["inspect"]["missing_shx_fonts"], expected, "{fonts:?}");
        assert_eq!(query["missing_shx_fonts"], expected, "{fonts:?}");
    };
    let external = hermetic_tempdir();
    let font = acadrust::render::acadrust_shx();
    std::fs::write(external.path().join(SYMBOL_FONT), font).unwrap();
    check(None, json!([SYMBOL_FONT]));
    for key in ["MAIYULAO_SHX_DIR", "CADPEEK_SHX_DIR"] {
        check(Some((key, external.path())), json!([]));
    }
    let local = ws.path().join("shx");
    std::fs::create_dir(&local).unwrap();
    std::fs::write(local.join(SYMBOL_FONT), font).unwrap();
    check(None, json!([]));
}

/// A line and one shape: in a complex linetype, or as a SHAPE object.
fn drawing_with_shape(font: &str, number: i16, name: &str, user: &str) -> CadDocument {
    let mut doc = CadDocument::new();
    let mut style = TextStyle::new("");
    style.handle = doc.allocate_handle();
    style.font_file = font.into();
    style.is_shape_file = true;
    let mut gap = LineTypeElement::space(10.0);
    let mark = gap.complex_mut();
    mark.style_handle = style.handle;
    mark.content = LineTypeComplexContent::Shape { shape_number: number };
    let mut linetype = LineType::new("FENCE");
    linetype.add_element(LineTypeElement::dash(10.0));
    linetype.add_element(gap);
    doc.line_types.add(linetype).unwrap();
    let mut line = Line::from_coords(0.0, 0.0, 0.0, 100.0, 0.0, 0.0);
    if user == "linetype" {
        line.common.linetype = "FENCE".into();
    }
    doc.add_entity(EntityType::Line(line)).unwrap();
    if user == "object" {
        let mut shape = Shape::new();
        shape.shape_number = number.into();
        shape.shape_name = name.into();
        shape.style_handle = Some(style.handle);
        doc.add_entity(EntityType::Shape(shape)).unwrap();
    }
    doc.text_styles.add_allow_duplicate(style);
    doc
}

/// A shape is complete only with its own file or an exact built-in outline (#803).
#[test]
fn every_placeholder_shape_is_reported_and_built_in_shapes_are_not() {
    let ws = hermetic_tempdir();
    let mut wrong = Vec::new();
    for (font, number, name, user, placeholder) in [
        ("ltypeshp.shx", 200, "", "nothing", false),
        ("absent_803.shx", 132, "BOX", "nothing", false),
        ("ltypeshp.shx", 132, "BOX", "linetype", false),
        ("ltypeshp.shx", 200, "S200", "linetype", true),
        ("absent_803.shx", 132, "BOX", "linetype", true),
        ("ltypeshp.shx", 134, "BAT", "object", false),
        ("ltypeshp.shx", 135, "S135", "object", true),
        ("absent_803.shx", 132, "BOX", "object", true),
    ] {
        let doc = drawing_with_shape(font, number, name, user);
        for ext in ["dwg", "dxf"] {
            let case = format!("{user}_{font}_{number}.{ext}");
            let path = ws.path().join(&case);
            if ext == "dwg" {
                DwgWriter::write_to_file(&path, &doc).unwrap();
            } else {
                DxfWriter::new(&doc).write_to_file(&path).unwrap();
            }
            let svg = ws.path().join("out.svg");
            let inspected = inspect(&path);
            let queried = run(&["query", path_str(&path), "--json"]);
            let rendered = run(&["render", path_str(&path), "-o", path_str(&svg), "--json"]);
            let fonts = if placeholder { json!([font]) } else { json!([]) };
            let reasons = if placeholder { vec!["missing_shx_fonts(1)"] } else { vec![] };
            let kinds = if placeholder { json!(["SHAPE"]) } else { json!([]) };
            if inspected["missing_shx_fonts"] != fonts
                || queried["missing_shx_fonts"] != fonts
                || missing_font_reasons(&inspected) != reasons
                || missing_font_reasons(&rendered) != reasons
                || rendered["degraded"] != placeholder
                || rendered["unsupported_kinds"] != kinds
            {
                wrong.push(format!(
                    "{case}: {} {} {} {} {}",
                    inspected["missing_shx_fonts"],
                    queried["missing_shx_fonts"],
                    inspected["degraded_reasons"],
                    rendered["degraded_reasons"],
                    rendered["unsupported_kinds"]
                ));
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// `linetype_counts` shows what each object is drawn with, like `aci_counts` for color (#741).
#[test]
fn inspect_counts_effective_linetypes() {
    let ws = hermetic_tempdir();
    let spec = ws.path().join("lines.json");
    let line = |y: f64, props: Value| {
        let mut item = json!({"type": "line", "from": [0, y], "to": [100, y]});
        item.as_object_mut()
            .unwrap()
            .extend(props.as_object().unwrap().clone());
        item
    };
    let drawing = json!({
        "units": "mm",
        "linetypes": [
            {"name": "DASHED", "pattern": [6, -3]},
            {"name": "CENTER", "pattern": [12, -3, 3, -3]},
            {"name": "UNUSED", "pattern": [1, -1]},
        ],
        "layers": [{"name": "AXIS", "linetype": "CENTER"}],
        "entities": [
            line(0., json!({"layer": "AXIS"})),
            line(10., json!({"layer": "AXIS"})),
            line(20., json!({"layer": "AXIS", "linetype": "DASHED"})),
            line(30., json!({})),
            line(40., json!({"linetype": "ByBlock"})),
        ],
    });
    std::fs::write(&spec, drawing.to_string()).unwrap();
    for format in ["dxf", "dwg"] {
        let out = ws.path().join(format!("lines.{format}"));
        run(&[
            "annotate",
            "--create",
            path_str(&spec),
            "-o",
            path_str(&out),
            "--json",
        ]);
        let expected = json!({"CENTER": 2, "Continuous": 2, "DASHED": 1});
        assert_eq!(inspect(&out)["linetype_counts"], expected, "{format}");
        let only = run(&[
            "inspect",
            path_str(&out),
            "--fields",
            "linetype_counts",
            "--json",
        ]);
        assert_eq!(only["inspect"]["linetype_counts"], expected, "{format}");
        assert!(only["inspect"].get("layers_counts").is_none(), "{only}");
    }

    // The table of this R14 drawing has CONTINUOUS. ByLayer and ByBlock use that name too.
    let public = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/public_dwgs/sample_AC1014.dwg");
    let counts = inspect(&public)["linetype_counts"].take();
    assert_eq!(counts["CONTINUOUS"], 148, "{counts}");
    assert!(counts.get("Continuous").is_none(), "{counts}");
}
