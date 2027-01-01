#![cfg(feature = "cli")]
use acadrust::{DwgReader, EntityType};
use serde_json::json;
use std::path::Path;

fn fixture(rel: &str) -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures").join(rel)
}

#[test]
fn new_dimension_formats_using_style_dimlunit_dimfrac_dimzin() {
    let src = fixture("public_dwgs/architectural_example-imperial.dwg");
    assert!(src.is_file(), "missing fixture: {}", src.display());
    let orig = DwgReader::from_file(&src).unwrap().read().unwrap();
    let arch = orig.dim_styles.get("Architectural").expect("Architectural style");
    assert_eq!(arch.dimlunit, 4, "expected Architectural DIMLUNIT=4");

    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("arch_dim.dwg");
    let ver = _rust_core::scene_ir::drawing_snapshot_version(&src).unwrap();
    let req = json!({
        "snapshot_version": ver,
        "operations": [{
            "op": "add",
            "layer": "0",
            "type": "dimension",
            "mode": "linear",
            "axis": "x",
            "from": [1008, 212.5],
            "to": [1128, 212.5],
            "dim_line_point": [1128, 188],
            "style": "Architectural"
        }]
    });
    let res = _rust_core::drawing::edit(src.to_str().unwrap(), &req, out.to_str().unwrap())
        .expect("add Architectural dimension");
    assert_eq!(res["readback_verified"], true, "{res}");

    let saved = DwgReader::from_file(&out).unwrap().read().unwrap();
    let dim_hex = res["impact"]["added"][0].as_str().expect("added handle");
    let dim_handle = acadrust::Handle::new(u64::from_str_radix(dim_hex, 16).unwrap());
    let EntityType::Dimension(dim) = saved.get_entity(dim_handle).unwrap() else {
        panic!("expected DIMENSION");
    };
    let block = saved.block_records.get(&dim.base().block_name).expect("dim block");
    let texts: Vec<String> = block
        .entity_handles
        .iter()
        .filter_map(|&h| match saved.get_entity(h) {
            Some(EntityType::MText(t)) => Some(t.value.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(texts.len(), 1, "expected 1 MText in dim block: {texts:?}");
    let expected = match arch.dimzin & 3 {
        0 | 2 => "10'",
        _ => "10'-0\"",
    };
    assert!(
        texts[0].ends_with(expected),
        "expected dimension text ending with {expected:?} (dimlunit={}, dimdec={}, dimzin={}, dimfrac={}), got {:?}",
        arch.dimlunit, arch.dimdec, arch.dimzin, arch.dimfrac, texts[0]
    );
}

#[test]
fn diameter_dimension_with_architectural_units_keeps_u00d8_prefix() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("dia_arch_src.dwg");
    let out = dir.path().join("dia_arch_out.dwg");
    let mut doc = acadrust::CadDocument::new();
    let mut style = acadrust::tables::DimStyle::new("ARCH_DIA");
    style.dimlunit = 4;
    style.dimdec = 4;
    style.dimzin = 1;
    style.dimfrac = 2;
    doc.dim_styles.add(style).unwrap();
    acadrust::DwgWriter::write_to_file(&src, &doc).unwrap();

    let ver = _rust_core::scene_ir::drawing_snapshot_version(&src).unwrap();
    let res = _rust_core::drawing::edit(
        src.to_str().unwrap(),
        &json!({
            "snapshot_version": ver,
            "operations": [{
                "op": "add",
                "type": "dimension",
                "mode": "diameter",
                "layer": "0",
                "style": "ARCH_DIA",
                "from": [0, 0],
                "to": [120, 0]
            }]
        }),
        out.to_str().unwrap(),
    )
    .expect("add diameter arch dim");
    assert_eq!(res["readback_verified"], true, "{res}");

    let saved = DwgReader::from_file(&out).unwrap().read().unwrap();
    let dim = saved
        .entities()
        .find_map(|e| match e {
            EntityType::Dimension(d) => Some(d),
            _ => None,
        })
        .expect("diameter dim");
    let block = saved.block_records.get(&dim.base().block_name).expect("dim block");
    let texts: Vec<String> = block
        .entity_handles
        .iter()
        .filter_map(|&h| match saved.get_entity(h) {
            Some(EntityType::MText(t)) => Some(t.value.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(texts.len(), 1, "{texts:?}");
    assert!(
        !texts[0].contains('\u{2205}') && !texts[0].contains("\\U+2205"),
        "must not leak U+2205: {:?}",
        texts[0]
    );
    assert!(
        texts[0].contains('\u{00d8}') || texts[0].contains("\\U+00D8"),
        "must contain U+00D8: {:?}",
        texts[0]
    );
    assert!(
        texts[0].ends_with("20'-0\""),
        "must format 240\" diameter as 20'-0\": {:?}",
        texts[0]
    );
}

#[test]
fn matches_real_autodesk_architectural_annotation_fixture_style() {
    let src = fixture("annotations/architectural_-_annotation_scaling_and_multileaders.dwg");
    if !src.is_file() {
        return;
    }
    let orig = DwgReader::from_file(&src).unwrap().read().unwrap();
    let sample: Vec<(f64, String, String)> = orig
        .entities()
        .filter_map(|e| {
            let EntityType::Dimension(d) = e else { return None };
            let block = orig.block_records.get(&d.base().block_name)?;
            let text = block.entity_handles.iter().find_map(|&h| match orig.get_entity(h) {
                Some(EntityType::MText(t)) => Some(t.value.clone()),
                _ => None,
            })?;
            Some((d.measurement(), d.base().style_name.clone(), text))
        })
        .take(5)
        .collect();
    assert!(!sample.is_empty(), "expected dimensions in fixture");
    let mut checked = 0usize;
    for (m, style_name, autocad_text) in sample {
        let style = orig.dim_styles.get(&style_name).expect("dim style");
        if style.dimlunit == 4 && style.dimfrac == 2 && style.dimzin == 1 {
            let feet = (m / 12.0).round() as i64;
            let expected = if (m - 4.0).abs() < 1e-6 {
                "0'-4\"".to_owned()
            } else {
                format!("{feet}'-0\"")
            };
            if (m - 4.0).abs() < 1e-6 || (m - 12.0).abs() < 1e-6 || (m - 108.0).abs() < 1e-6 {
                assert!(
                    autocad_text.contains(&expected),
                    "fixture text {autocad_text:?} missing {expected:?} for m={m}"
                );
                checked += 1;
            }
        }
    }
    assert!(checked >= 3, "expected >=3 checked Architectural fixture dimensions, got {checked}");
}

/// #776: a block-less feet-and-inches dimension must report the same text through `query`
/// as `render` draws from its resolved DimStyle, instead of the raw decimal measurement.
#[test]
fn blockless_feet_inches_dimension_query_text_matches_render() {
    use acadrust::entities::{Dimension, DimensionLinear};
    use acadrust::tables::DimStyle;
    use acadrust::types::Vector3;
    use acadrust::{CadDocument, DxfWriter};

    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join(".git")).unwrap();
    let src = dir.path().join("blockless_dim.dxf");
    let mut doc = CadDocument::new();
    let mut style = DimStyle::new("E4");
    style.dimlunit = 4;
    style.dimdec = 4;
    style.dimfrac = 0;
    doc.dim_styles.add(style).unwrap();
    let mut d = DimensionLinear::horizontal(
        Vector3::new(0.0, 0.0, 0.0),
        Vector3::new(102.53, 0.0, 0.0),
    );
    d.definition_point = Vector3::new(102.53, 10.0, 0.0);
    d.base.style_name = "E4".to_string();
    doc.add_entity(EntityType::Dimension(Box::new(Dimension::Linear(d))))
        .unwrap();
    DxfWriter::new(&doc).write_to_file(&src).unwrap();

    let run = |args: &[&str]| {
        let out = std::process::Command::new(env!("CARGO_BIN_EXE_maiyulao-cad"))
            .args(args)
            .output()
            .expect("spawn maiyulao-cad");
        assert!(
            out.status.success(),
            "maiyulao-cad {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        out
    };

    let out = run(&[
        "query",
        src.to_str().unwrap(),
        "--type",
        "DIMENSION",
        "--json",
    ]);
    let q: serde_json::Value = serde_json::from_slice(&out.stdout).expect("query json");
    let rows = q["entities"].as_array().expect("entities");
    assert_eq!(rows.len(), 1, "{q}");
    assert_eq!(rows[0]["text"], "8'-6 1/2\"", "query text: {q}");

    // The SVG renderer draws glyphs as paths, so the text itself cannot be grepped there;
    // assert the render succeeds on the same file to keep the render/query pair exercised.
    let svg = dir.path().join("dim.svg");
    run(&[
        "render",
        src.to_str().unwrap(),
        "-o",
        svg.to_str().unwrap(),
    ]);
    let svg_text = std::fs::read_to_string(&svg).expect("read svg");
    assert!(
        svg_text.contains("<path"),
        "render must produce vector geometry: {svg_text:.400}"
    );
}

/// #1146: block-less decimal dimensions (`DIMLUNIT` 2 and 6) must report through `query` the
/// text the renderer draws from the resolved DimStyle: DIMRND, DIMDEC, DIMZIN and DIMDSEP all
/// apply, instead of a fixed 4-decimal trimmed number.
#[test]
fn blockless_decimal_dimension_query_text_follows_dimstyle() {
    use acadrust::entities::{Dimension, DimensionLinear};
    use acadrust::tables::DimStyle;
    use acadrust::types::Vector3;
    use acadrust::{CadDocument, DxfWriter};

    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join(".git")).unwrap();
    let src = dir.path().join("blockless_decimal.dxf");
    let mut doc = CadDocument::new();
    // (style, DIMLUNIT, DIMDEC, DIMZIN, DIMRND, DIMDSEP, length, expected query text)
    let cases: [(&str, i16, i16, i16, f64, i16, f64, &str); 6] = [
        ("RND5", 2, 0, 8, 5.0, 46, 123.0, "125"),
        ("DEC0", 2, 0, 0, 0.0, 46, 12.6, "13"),
        ("DEC2", 2, 2, 0, 0.0, 46, 12.3456789, "12.35"),
        ("DEC3_Z0", 2, 3, 0, 0.0, 46, 100.0, "100.000"),
        ("COMMA", 2, 2, 0, 0.0, 44, 12.3456789, "12,35"),
        ("WINDOWS", 6, 1, 8, 0.0, 46, 7.26, "7.3"),
    ];
    for (i, &(name, lunit, dec, zin, rnd, dsep, len, _)) in cases.iter().enumerate() {
        let mut style = DimStyle::new(name);
        style.dimlunit = lunit;
        style.dimdec = dec;
        style.dimzin = zin;
        style.dimrnd = rnd;
        style.dimdsep = dsep;
        doc.dim_styles.add(style).unwrap();
        let y = i as f64 * 50.0;
        let mut d = DimensionLinear::horizontal(Vector3::new(0.0, y, 0.0), Vector3::new(len, y, 0.0));
        d.definition_point = Vector3::new(len, y + 10.0, 0.0);
        d.base.style_name = name.to_string();
        doc.add_entity(EntityType::Dimension(Box::new(Dimension::Linear(d))))
            .unwrap();
    }
    DxfWriter::new(&doc).write_to_file(&src).unwrap();

    let out = std::process::Command::new(env!("CARGO_BIN_EXE_maiyulao-cad"))
        .args(["query", src.to_str().unwrap(), "--type", "DIMENSION", "--json"])
        .output()
        .expect("spawn maiyulao-cad");
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let q: serde_json::Value = serde_json::from_slice(&out.stdout).expect("query json");
    let rows = q["entities"].as_array().expect("entities");
    assert_eq!(rows.len(), cases.len(), "{q}");
    let mut got: Vec<(f64, String)> = rows
        .iter()
        .map(|r| {
            (
                r["bbox"][1].as_f64().unwrap_or(0.0),
                r["text"].as_str().unwrap_or_default().to_string(),
            )
        })
        .collect();
    got.sort_by(|a, b| a.0.total_cmp(&b.0));
    let got: Vec<String> = got.into_iter().map(|(_, t)| t).collect();
    let expected: Vec<String> = cases.iter().map(|c| c.7.to_string()).collect();
    assert_eq!(got, expected, "query text must follow DIMRND/DIMDEC/DIMZIN/DIMDSEP: {q}");
}

#[test]
fn audit_dual_unit_dimensions_agree_with_model_space_calibration() {
    let src = fixture("annotations/architectural_-_annotation_scaling_and_multileaders.dwg");
    let report = |command: &str| {
        let out = std::process::Command::new(env!("CARGO_BIN_EXE_maiyulao-cad"))
            .arg(command)
            .arg(&src)
            .args(["--layout", "Model", "--json"])
            .output()
            .unwrap();
        assert!(out.status.success(), "{command}: {}", String::from_utf8_lossy(&out.stderr));
        serde_json::from_slice::<serde_json::Value>(&out.stdout).unwrap()
    };
    let audit = report("audit");
    let measure = report("measure");
    let calibrated = &measure["calibrated_scale"];
    assert_eq!(calibrated["value"], 1.0);
    assert!(calibrated["n_dims"].as_u64().is_some_and(|n| n > 0), "{calibrated:?}");
    // Every dimension, dual-unit ones included, lands in the calibrated cluster.
    let clusters = audit["scale_clusters"].as_array().unwrap();
    assert_eq!(clusters.len(), 1, "{clusters:?}");
    assert_eq!(clusters[0]["scale"], calibrated["value"]);
    assert_eq!(clusters[0]["count"], calibrated["n_dims"]);
    // No DIMALT text (`9'-0" [2743]`, `1-1/4"\P[33]`) is flagged for its
    // conversion: a chain total, a chain part or a single dimension alike.
    let dual_unit = |v: &serde_json::Value| v.as_str().is_some_and(|s| s.contains('['));
    for a in audit["dim_chain_anomalies"].as_array().unwrap() {
        assert!(!dual_unit(&a["total_shown"]), "{a:?}");
        assert!(!a["sub_shown"].as_array().into_iter().flatten().any(dual_unit), "{a:?}");
    }
    for a in audit["dim_anomalies"].as_array().unwrap() {
        assert!(!dual_unit(&a["shown"]), "{a:?}");
    }
    assert!(audit["health"]["findings"].as_array().unwrap().iter().all(|f| f["code"] != "OVERRIDDEN_DIMENSIONS"));
}
