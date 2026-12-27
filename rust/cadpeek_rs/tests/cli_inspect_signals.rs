#![cfg(feature = "cli")]
//! Signals of `inspect` that a reader uses to judge whether a drawing was read in full.
mod support;

use serde_json::{json, Value};
use std::path::Path;
use support::{hermetic_cmd, hermetic_tempdir, path_str};

fn run(args: &[&str]) -> Value {
    let out = hermetic_cmd()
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
