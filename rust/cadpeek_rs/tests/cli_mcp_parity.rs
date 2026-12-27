#![cfg(feature = "cli")]
//! CLI measure unit-conflict and display-unit tests (legacy MCP parity tests were retired
//! alongside legacy MCP profiles).
use serde_json::{json, Value};
use std::path::Path;

pub mod support;
use support::{hermetic_cmd, hermetic_tempdir, path_str};

const DXF_HEAD: &str = "0\nSECTION\n2\nHEADER\n9\n$INSUNITS\n70\n4\n0\nENDSEC\n\
0\nSECTION\n2\nTABLES\n0\nTABLE\n2\nLAYER\n70\n1\n0\nLAYER\n2\n0\n70\n0\n62\n7\n6\nCONTINUOUS\n0\nENDTAB\n0\nENDSEC\n\
0\nSECTION\n2\nENTITIES\n";
const DXF_TAIL: &str = "0\nENDSEC\n0\nEOF\n";

fn mask_tmp(json_text: &str, tmp: &Path) -> String {
    let quoted = serde_json::to_string(path_str(tmp)).expect("serialize tmp path");
    json_text.replace(&quoted[1..quoted.len() - 1], "<tmp>")
}

fn cli_stdout(args: &[&str], tmp: &Path) -> String {
    let out = hermetic_cmd()
        .args(args)
        .output()
        .expect("spawn maiyulao-cad");
    assert!(
        out.status.success(),
        "maiyulao-cad {args:?} failed with {:?}: {}",
        out.status.code(),
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8(out.stdout)
        .unwrap_or_else(|e| panic!("stdout of {args:?} is not UTF-8: {e}"));
    mask_tmp(&text, tmp)
}

fn parse_json(tag: &str, text: &str) -> Value {
    serde_json::from_str(text).unwrap_or_else(|e| panic!("{tag}: output is not JSON: {e}"))
}

#[test]
fn cli_measure_lengths_report_unit_conflict() {
    let tmp = hermetic_tempdir();
    let head = DXF_HEAD
        .replacen("$INSUNITS\n70\n4\n", "$INSUNITS\n70\n6\n", 1)
        .replacen("2\nLAYER\n70\n1\n", "2\nLAYER\n70\n2\n", 1)
        .replacen(
            "0\nENDTAB\n",
            "0\nLAYER\n2\nNOTES\n70\n0\n62\n7\n6\nCONTINUOUS\n0\nENDTAB\n",
            1,
        );
    let line = "0\nLINE\n8\n0\n10\n0\n20\n0\n11\n2378277\n21\n0\n";
    let note = "0\nTEXT\n8\nNOTES\n10\n0\n20\n100\n40\n10\n1\nALL DIMENSIONS ARE IN MM\n";
    let path = tmp.path().join("length_units.dxf");
    std::fs::write(&path, format!("{head}{line}{note}{DXF_TAIL}")).expect("write length units DXF");
    let file = path_str(&path);

    for (flags, length, to_m) in [
        (&[][..], 2_378_277.0, None),
        (&["--scale", "2"][..], 4_756_554.0, None),
        (&["--scale", "2", "--unit", "mm"][..], 4_756_554.0, Some(0.001)),
    ] {
        let args = [
            &["measure", file, "--layout", "Model", "--layer", "0", "--only", "lengths", "--json"][..],
            flags,
        ]
        .concat();
        let cli = parse_json("length units CLI", &cli_stdout(&args, tmp.path()));
        assert_eq!(cli["total_linear_length"], json!(length));
        assert_eq!(cli["by_layer"][0]["total_length"], json!(length));
        assert_eq!(cli["units"]["insunits_code"], json!(6));
        assert_eq!(cli.get("meters_per_scaled_unit"), Some(&json!(to_m)));
        assert!(cli.get("total_net_area").is_none());
        if to_m.is_none() {
            assert_eq!(cli["degraded"], json!(true));
            let reason = "unit_note_conflicts_with_insunits";
            assert_eq!(cli["length_unit_unavailable_reason"], reason);
            assert!(cli["degraded_reasons"].as_array().unwrap().contains(&json!(reason)));
        } else {
            assert_eq!(cli["degraded"], json!(false));
            assert_eq!(cli["scale_source"], "explicit_override");
            assert!(cli.get("length_unit_unavailable_reason").is_none());
        }
    }

    let plain = tmp.path().join("header_only.dxf");
    std::fs::write(&plain, format!("{head}{line}{DXF_TAIL}")).expect("write header-only DXF");
    let args = ["measure", path_str(&plain), "--layout", "Model", "--only", "lengths", "--json"];
    let header_only = parse_json("header-only lengths", &cli_stdout(&args, tmp.path()));
    assert_eq!(header_only["degraded"], json!(false));
    assert_eq!(header_only["units_source"], "insunits");
    assert_eq!(header_only.get("meters_per_scaled_unit"), Some(&Value::Null));
    assert_eq!(header_only["length_unit_unavailable_reason"], "no_calibrating_dimensions");

    let args = ["measure", file, "--layout", "Model", "--only", "blocks", "--json"];
    let blocks = parse_json("blocks only", &cli_stdout(&args, tmp.path()));
    assert_eq!(blocks["degraded"], json!(false));
    assert!(blocks.get("meters_per_scaled_unit").is_none());
    assert!(blocks.get("length_unit_unavailable_reason").is_none());
}

#[test]
fn measure_lengths_distinguishes_display_units_from_physical_units() {
    use acadrust::entities::{Dimension, DimensionLinear, Line, Text};
    use acadrust::tables::DimStyle;
    use acadrust::types::Vector3;
    use acadrust::{CadDocument, DxfWriter, EntityType};

    let tmp = hermetic_tempdir();
    for (name, dimlfac, expected_meters) in [
        ("inconsistent.dxf", 1.0, None),
        ("display_mm.dxf", 1000.0, Some(1.0)),
    ] {
        let mut doc = CadDocument::new();
        doc.header.insertion_units = 6;
        let mut style = DimStyle::new("DisplayMm");
        style.dimlfac = dimlfac;
        style.dimpost = "<>mm".into();
        doc.dim_styles.add(style).unwrap();
        let line = Line::from_coords(0.0, 0.0, 0.0, 10.0, 0.0, 0.0);
        doc.add_entity(EntityType::Line(line)).unwrap();
        let text = Text::with_value("ALL DIMENSIONS ARE IN MM", Vector3::new(0.0, 5.0, 0.0));
        doc.add_entity(EntityType::Text(text)).unwrap();
        let mut dim = DimensionLinear::horizontal(Vector3::ZERO, Vector3::new(10.0, 0.0, 0.0));
        dim.definition_point = Vector3::new(10.0, 2.0, 0.0);
        dim.base.text_middle_point = Vector3::new(5.0, 2.0, 0.0);
        dim.base.style_name = "DisplayMm".into();
        doc.add_entity(EntityType::Dimension(Box::new(Dimension::Linear(dim)))).unwrap();
        let path = tmp.path().join(name);
        DxfWriter::new(&doc).write_to_file(&path).unwrap();

        let args = ["measure", path_str(&path), "--layout", "Model", "--only", "lengths", "--json"];
        let report = parse_json(name, &cli_stdout(&args, tmp.path()));
        assert_eq!(report["total_linear_length"], json!(10.0));
        assert_eq!(report.get("meters_per_scaled_unit"), Some(&json!(expected_meters)));
        assert_eq!(report["degraded"], json!(expected_meters.is_none()));
        if expected_meters.is_none() {
            assert_eq!(report["length_unit_unavailable_reason"], "dimpost_conflicts_with_insunits");
        } else {
            assert_eq!(report["scale_source"], "dimpost");
            assert!(report.get("length_unit_unavailable_reason").is_none());
        }
    }
}
