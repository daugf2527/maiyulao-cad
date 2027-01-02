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
fn area_scale_preserves_unit_conflicts_in_summary_and_loops() {
    use acadrust::entities::{LwPolyline, Text};
    use acadrust::{CadDocument, DxfWriter, EntityType, Vector2, Vector3};

    let tmp = hermetic_tempdir();
    let path = tmp.path().join("area_units.dxf");
    let mut doc = CadDocument::new();
    doc.header.insertion_units = 5; // centimetres
    let mut square = LwPolyline::new();
    for (x, y) in [(0., 0.), (1000., 0.), (1000., 1000.), (0., 1000.)] {
        square.add_point(Vector2::new(x, y));
    }
    square.close();
    doc.add_entity(EntityType::LwPolyline(square)).unwrap();
    let note = Text::with_value("ALL DIMENSIONS ARE IN MM", Vector3::new(0., 1200., 0.));
    doc.add_entity(EntityType::Text(Box::new(note.with_height(10.)))).unwrap();
    DxfWriter::new(&doc).write_to_file(&path).unwrap();

    for mode in [&[][..], &["--loops"][..]] {
        let run = |flags: &[&str]| {
            let base = ["measure", path_str(&path), "--layout", "Model", "--json"];
            let args = [&base[..], mode, flags].concat();
            parse_json("area", &cli_stdout(&args, tmp.path()))
        };
        let plain = run(&[]);
        assert_eq!(plain["area_m2_confidence"], "unavailable");
        for factor in ["1", "2"] {
            let scaled = run(&["--scale", factor]);
            assert_eq!(scaled["scale_source"], plain["scale_source"]);
            assert_eq!(scaled["area_m2_confidence"], "unavailable");
            assert!(scaled["total_net_area_m2"].is_null());
            assert!(scaled["header_insunits_area_m2"].is_null());
            if !mode.is_empty() {
                assert_eq!(scaled["loops"].as_array().unwrap().len(), 1);
                assert!(scaled["loops"][0]["area_m2"].is_null());
            }
        }
        let explicit = run(&["--scale", "2", "--unit", "mm"]);
        assert_eq!(explicit["scale_source"], "explicit_override");
        assert_eq!(explicit["total_net_area_m2"].as_f64(), Some(4.));
    }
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
fn lengths_only_shares_the_manual_scale_rule_with_full_measure() {
    use acadrust::entities::{Dimension, DimensionLinear, Line};
    use acadrust::tables::DimStyle;
    use acadrust::types::Vector3;
    use acadrust::{CadDocument, DxfWriter, EntityType};

    let tmp = hermetic_tempdir();
    let write = |name: &str, dimlfac: Option<f64>| {
        let mut doc = CadDocument::new();
        doc.header.insertion_units = 6;
        let line = Line::from_coords(0., 0., 0., 10., 0., 0.);
        doc.add_entity(EntityType::Line(line)).unwrap();
        if let Some(factor) = dimlfac {
            let mut style = DimStyle::new("Local");
            style.dimlfac = factor;
            doc.dim_styles.add(style).unwrap();
            for (x, y) in [(10., -2.), (8., -4.), (6., -6.)] {
                let mut dim = DimensionLinear::horizontal(Vector3::ZERO, Vector3::new(x, 0., 0.));
                dim.definition_point = Vector3::new(x, y, 0.);
                dim.base.text_middle_point = Vector3::new(x / 2., y, 0.);
                dim.base.style_name = "Local".into();
                doc.add_entity(EntityType::Dimension(Box::new(Dimension::Linear(dim)))).unwrap();
            }
        }
        let path = tmp.path().join(name);
        DxfWriter::new(&doc).write_to_file(&path).unwrap();
        path
    };
    let run = |path: &Path, flags: &[&str]| {
        let args = [&["measure", path_str(path), "--layout", "Model", "--json"][..], flags].concat();
        parse_json("measure", &cli_stdout(&args, tmp.path()))
    };
    let lengths = |path: &Path, flags: &[&str]| run(path, &[&["--only", "lengths"][..], flags].concat());

    // DIMLFAC=50 calibrates the unit. An identity factor scales nothing, so it keeps
    // the calibrated unit and its source instead of demanding `--unit`.
    let dim = write("dim.dxf", Some(50.));
    let calibrated = lengths(&dim, &[]);
    assert_eq!(calibrated["meters_per_scaled_unit"], 50.0, "{calibrated}");
    for flags in [&["--scale", "1"][..], &["--scale", "1.0"]] {
        let (narrow, full) = (lengths(&dim, flags), run(&dim, flags));
        assert_eq!(narrow["total_linear_length"], 10.0);
        assert_eq!(narrow["measure_scale"], 1.0);
        assert_eq!(narrow["meters_per_scaled_unit"], 50.0, "{flags:?} {narrow}");
        assert_eq!(narrow["scale_source"], calibrated["scale_source"]);
        assert!(narrow.get("length_unit_unavailable_reason").is_none(), "{narrow}");
        assert_eq!(narrow["meters_per_scaled_unit"], full["meters_per_scaled_unit"]);
        assert_eq!(narrow["scale_source"], full["scale_source"]);
    }
    // A real factor would stack on DIMLFAC, so both outputs still refuse it.
    for factor in ["2", "0.5"] {
        let (narrow, full) = (lengths(&dim, &["--scale", factor]), run(&dim, &["--scale", factor]));
        assert!(narrow["meters_per_scaled_unit"].is_null(), "{narrow}");
        assert!(full["meters_per_scaled_unit"].is_null(), "{full}");
        assert_eq!(narrow["length_unit_unavailable_reason"], "manual_scale_requires_explicit_unit");
    }
    let explicit = lengths(&dim, &["--scale", "2", "--unit", "m"]);
    assert_eq!(explicit["total_linear_length"], 20.0);
    assert_eq!(explicit["meters_per_scaled_unit"], 1.0);
    assert_eq!(explicit["scale_source"], "explicit_override");

    // Without dimensions an unscaled lengths report stays uncalibrated. An identity
    // factor (`--scale 1`) adds no unit evidence, so it matches the unscaled result;
    // a non-identity factor scales against the declared header while keeping
    // confidence `header_declared_unverified` (not `explicit_override` / `verified`).
    let plain = write("plain.dxf", None);
    let unscaled = lengths(&plain, &[]);
    assert!(unscaled["meters_per_scaled_unit"].is_null());
    assert_eq!(unscaled["length_unit_unavailable_reason"], "no_calibrating_dimensions");
    let unscaled_full = run(&plain, &[]);
    let (id_narrow, id_full) = (lengths(&plain, &["--scale", "1"]), run(&plain, &["--scale", "1"]));
    assert_eq!(id_narrow["total_linear_length"], 10.0);
    assert!(id_narrow["meters_per_scaled_unit"].is_null(), "{id_narrow}");
    assert_eq!(id_narrow["scale_source"], "uncalibrated");
    assert_eq!(id_narrow["length_unit_unavailable_reason"], "no_calibrating_dimensions");
    assert_eq!(id_full["scale_source"], "uncalibrated");
    assert_eq!(id_full["area_m2_confidence"], unscaled_full["area_m2_confidence"]);
    let (narrow, full) = (lengths(&plain, &["--scale", "2"]), run(&plain, &["--scale", "2"]));
    assert_eq!(narrow["total_linear_length"], 20.0);
    assert_eq!(narrow["meters_per_scaled_unit"], 1.0, "{narrow}");
    assert_eq!(narrow["scale_source"], "manual_scale_header_unverified");
    assert!(narrow.get("length_unit_unavailable_reason").is_none(), "{narrow}");
    assert_eq!(narrow["degraded"], json!(false));
    assert_eq!(narrow["meters_per_scaled_unit"], full["meters_per_scaled_unit"]);
    assert_eq!(narrow["scale_source"], full["scale_source"]);
    assert_eq!(full["area_m2_confidence"], "header_declared_unverified");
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
        doc.add_entity(EntityType::Text(Box::new(text))).unwrap();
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

#[test]
fn xref_dimensions_remain_queryable_without_calibrating_the_host() {
    use acadrust::{
        entities::{Dimension, DimensionLinear, Insert, LwPolyline},
        tables::{BlockRecord, DimStyle},
        CadDocument, DxfWriter, EntityType, Vector2, Vector3,
    };

    fn add_dimensions(doc: &mut CadDocument, factor: f64) {
        let mut style = DimStyle::new("LocalScale");
        style.dimlfac = factor;
        doc.dim_styles.add(style).unwrap();
        for (x, y) in [(10., -2.), (8., -4.), (6., -6.)] {
            let mut dim = DimensionLinear::horizontal(Vector3::ZERO, Vector3::new(x, 0., 0.));
            dim.definition_point = Vector3::new(x, y, 0.);
            dim.base.text_middle_point = Vector3::new(x / 2., y, 0.);
            dim.base.style_name = "LocalScale".into();
            doc.add_entity(EntityType::Dimension(Box::new(Dimension::Linear(dim))))
                .unwrap();
        }
    }

    let dir = hermetic_tempdir();
    let mut child = CadDocument::new();
    child.header.insertion_units = 6;
    add_dimensions(&mut child, 50.);
    let child_path = dir.path().join("child.dxf");
    DxfWriter::new(&child).write_to_file(&child_path).unwrap();
    let run = |verb: &str, path: &Path, flags: &[&str]| {
        let args = [&[verb, path_str(path), "--json"][..], flags].concat();
        parse_json(verb, &cli_stdout(&args, dir.path()))
    };
    let mut host = CadDocument::new();
    host.header.insertion_units = 6;
    let mut square = LwPolyline::new();
    for (x, y) in [(0., 0.), (10., 0.), (10., 10.), (0., 10.)] {
        square.add_point(Vector2::new(x, y));
    }
    square.close();
    host.add_entity(EntityType::LwPolyline(square)).unwrap();
    let mut block = BlockRecord::new("CHILD");
    block.flags.is_xref = true;
    block.xref_path = "child.dxf".into();
    host.block_records.add(block).unwrap();
    let insert = Insert::new("CHILD", Vector3::new(20., 20., 0.));
    host.add_entity(EntityType::Insert(Box::new(insert))).unwrap();

    for calibrated in [false, true] {
        if calibrated {
            add_dimensions(&mut host, 1.);
        }
        let path = dir.path().join(format!("host-{calibrated}.dxf"));
        DxfWriter::new(&host).write_to_file(&path).unwrap();
        let dims = run("query", &path, &["--type", "DIMENSION"]);
        assert_eq!(
            dims["entities"].as_array().unwrap().len(),
            if calibrated { 6 } else { 3 }
        );
        for flags in [&[][..], &["--loops"], &["--only", "lengths"]] {
            let r = run("measure", &path, flags);
            assert_eq!(
                r["meters_per_scaled_unit"],
                json!(calibrated.then_some(1.0)),
                "{flags:?}"
            );
            if !flags.contains(&"lengths") {
                if calibrated {
                    assert_eq!(r["total_net_area_m2"], 100.);
                } else {
                    assert!(r["total_net_area_m2"].is_null());
                    assert_eq!(r["header_insunits_area_m2"], 100.);
                    assert_eq!(r["area_m2_confidence"], "header_declared_unverified");
                }
            }
        }
        assert_eq!(
            run("measure", &path, &["--unit", "m"])["total_net_area_m2"],
            100.
        );
    }
    assert_eq!(
        run("measure", &child_path, &["--only", "lengths"])["meters_per_scaled_unit"],
        50.
    );
}

#[test]
fn a_masked_unit_note_cannot_rescale_model_or_viewport_areas() {
    let tmp = hermetic_tempdir();
    let mut spec = json!({
        "units": "m",
        "entities": [
            {"type":"rect", "from":[0,0], "to":[10,10]},
            {"type":"dimension", "axis":"x", "from":[0,0], "to":[10,0], "offset":-2},
            {"type":"dimension", "axis":"x", "from":[0,0], "to":[8,0], "offset":-4},
            {"type":"dimension", "axis":"x", "from":[0,0], "to":[6,0], "offset":-6},
            {"type":"text", "at":[20,20], "height":1, "value":"ALL DIMENSIONS ARE IN MM"}
        ],
        "layouts": [{
            "name":"Sheet", "paper_mm":[210,148],
            "viewports":[{"center":[105,74], "size":[110,110], "view_center":[5,5], "view_height":16}]
        }]
    });
    let run = |verb: &str, path: &Path, flags: &[&str]| {
        let args = [&[verb, path_str(path), "--json"][..], flags].concat();
        parse_json(verb, &cli_stdout(&args, tmp.path()))
    };

    // An ordinary, visible global note must still be considered, even outside the viewport.
    let visible = tmp.path().join("visible.dxf");
    _rust_core::drawing::create(&spec, path_str(&visible)).unwrap();
    let visible_report = run("measure", &visible, &[]);
    assert_eq!(visible_report["scale_source"], "note");
    assert_eq!(visible_report["total_net_area_m2"], 0.0001);

    // Mask only the old note. The square and its three calibration dimensions stay visible.
    spec["entities"].as_array_mut().unwrap().push(json!({
        "type":"wipeout", "points":[[15,15],[200,15],[200,30],[15,30]]
    }));
    let masked = tmp.path().join("masked.dxf");
    _rust_core::drawing::create(&spec, path_str(&masked)).unwrap();
    for (flags, source, meters, area) in [
        (&[][..], "insunits", 1.0, 100.0),
        (&["--include-occluded"][..], "note", 0.001, 0.0001),
    ] {
        let lengths = run(
            "measure",
            &masked,
            &[&["--only", "lengths"][..], flags].concat(),
        );
        assert_eq!(lengths["meters_per_scaled_unit"], meters, "{lengths}");
        let full = run("measure", &masked, flags);
        let loops = run("measure", &masked, &[&["--loops"][..], flags].concat());
        let sheet = run(
            "measure",
            &masked,
            &[&["--layout", "Sheet"][..], flags].concat(),
        );
        for report in [&full, &loops, &sheet["model_visible_union"]] {
            assert_eq!(report["total_net_area"], 100.0, "{report}");
            assert_eq!(report["scale_source"], source, "{report}");
            assert_eq!(report["total_net_area_m2"], area, "{report}");
        }
        assert_eq!(loops["loops"][0]["area_m2"], area);
    }
    let audit = run("audit", &masked, &["--layout", "Model"]);
    assert_eq!(audit["top_loops"][0]["area_m2"], 100.0, "{audit}");
    let manual = run("measure", &masked, &["--include-occluded", "--unit", "m"]);
    assert_eq!(manual["scale_source"], "explicit_override");
    assert_eq!(manual["total_net_area_m2"], 100.0);
}

#[test]
fn an_attached_unit_note_cannot_rescale_host_geometry() {
    use acadrust::{
        entities::{Insert, Text},
        tables::BlockRecord,
        CadDocument, DxfReader, DxfWriter, EntityType, Vector3,
    };

    let tmp = hermetic_tempdir();
    let path = tmp.path().join("plain.dxf");
    let spec = json!({
        "units": "m",
        "entities": [
            {"type":"rect", "from":[0,0], "to":[10,10]},
            {"type":"dimension", "axis":"x", "from":[0,0], "to":[10,0], "offset":-2},
            {"type":"dimension", "axis":"x", "from":[0,0], "to":[8,0], "offset":-4},
            {"type":"dimension", "axis":"x", "from":[0,0], "to":[6,0], "offset":-6}
        ]
    });
    _rust_core::drawing::create(&spec, path_str(&path)).unwrap();
    let mut host = DxfReader::from_file(&path).unwrap().read().unwrap();
    let mut child = CadDocument::new();
    child.header.insertion_units = 4;
    let note = "ALL DIMENSIONS ARE IN MM";
    let text = Text::with_value(note.to_owned(), Vector3::ZERO).with_height(1.);
    child.add_entity(EntityType::Text(Box::new(text))).unwrap();
    DxfWriter::new(&child)
        .write_to_file(tmp.path().join("child.dxf"))
        .unwrap();
    let mut block = BlockRecord::new("NOTE");
    block.flags.is_xref = true;
    block.xref_path = "child.dxf".into();
    host.block_records.add(block).unwrap();
    let insert = Insert::new("NOTE", Vector3::new(20., 20., 0.));
    host.add_entity(EntityType::Insert(Box::new(insert))).unwrap();
    let attached = tmp.path().join("attached.dxf");
    DxfWriter::new(&host).write_to_file(&attached).unwrap();
    let run = |verb: &str, flags: &[&str]| {
        let args = [&[verb, path_str(&attached), "--json"][..], flags].concat();
        parse_json(verb, &cli_stdout(&args, tmp.path()))
    };
    // Prove the child was actually loaded. It remains available for queries.
    let texts = run("query", &["--type", "TEXT"]);
    assert!(texts["entities"]
        .as_array()
        .unwrap()
        .iter()
        .any(|r| r["text"] == note));
    for flags in [
        &[][..],
        &["--loops"],
        &["--include-occluded"],
        &["--only", "lengths"],
    ] {
        let report = run("measure", flags);
        assert_eq!(report["meters_per_scaled_unit"], 1.0, "{flags:?}");
        assert_eq!(report["scale_source"], "insunits");
        if !flags.contains(&"lengths") {
            assert_eq!(report["total_net_area_m2"], 100.0);
        }
    }
    assert_eq!(
        run("audit", &["--layout", "Model"])["top_loops"][0]["area_m2"],
        100.0
    );
}
