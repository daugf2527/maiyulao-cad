#![cfg(all(feature = "cli", feature = "agent-compiler"))]
//! Check which INSERT cells and attributes survive decompilation and replay.
use _rust_core::compiler_host::{eval_cad_script, CompilerEvalOpts};
use acadrust::{
    entities::{AttributeDefinition, AttributeEntity, Insert, Line},
    tables::BlockRecord,
    types::Vector3,
    CadDocument, DxfWriter, EntityType,
};
use serde_json::Value;
use std::path::Path;

fn fixture(insert: Insert) -> tempfile::TempDir {
    fixture_with_defs(insert, vec![])
}

fn fixture_with_defs(insert: Insert, defs: Vec<AttributeDefinition>) -> tempfile::TempDir {
    let ws = tempfile::tempdir().unwrap();
    std::fs::create_dir(ws.path().join(".git")).unwrap();
    let mut doc = CadDocument::new();
    let mut block = BlockRecord::new("UNIT");
    block.handle = doc.allocate_handle();
    block.block_entity_handle = doc.allocate_handle();
    block.block_end_handle = doc.allocate_handle();
    block.base_point = Vector3::new(5., 7., 0.);
    let mut line = Line::from_coords(5., 7., 0., 8., 11., 0.);
    line.common.owner_handle = block.handle;
    let owner = block.handle;
    doc.block_records.add(block).unwrap();
    for mut def in defs {
        def.common.owner_handle = owner;
        doc.add_entity(EntityType::AttributeDefinition(Box::new(def))).unwrap();
    }
    doc.add_entity(EntityType::Line(line)).unwrap();
    doc.add_entity(EntityType::Insert(Box::new(insert))).unwrap();
    DxfWriter::new(&doc)
        .write_to_file(ws.path().join("source.dxf"))
        .unwrap();
    ws
}

fn reference() -> Insert {
    Insert::new("UNIT", Vector3::new(10., 50., 0.))
        .with_rotation(std::f64::consts::FRAC_PI_2)
        .with_scale(2., 3., 1.)
}

fn eval(ws: &Path, code: &str) -> Value {
    let opts = CompilerEvalOpts {
        workspace: Some(ws.to_path_buf()),
        ..CompilerEvalOpts::default()
    };
    eval_cad_script(code, &opts).unwrap_or_else(|err| panic!("{err}\n{code}"))["result"].clone()
}

// Check original and replayed geometry independently against the expected
// bounds. The 3 x 4 line rotates 90 degrees after scaling to 6 x 12.
fn check_replay(ws: &Path, dec: &Value, expected: &[[f64; 4]]) {
    let script = format!(
        r#"{}
        d.save("copy.dxf");
        return ["source.dxf", "copy.dxf"].map(path =>
            cad.open(path, {{auto_rotate:false}}).entities({{type:"LINE"}}).map(e => e.bbox));
        "#,
        dec["code"].as_str().unwrap()
    );
    for boxes in eval(ws, &script).as_array().unwrap() {
        let actual: Vec<[f64; 4]> = serde_json::from_value(boxes.clone()).unwrap();
        assert_eq!(actual.len(), expected.len(), "{boxes}");
        for bound in expected {
            let scale = bound.iter().copied().map(f64::abs).fold(1., f64::max);
            assert!(
                actual.iter().any(|item| item
                    .iter()
                    .zip(bound)
                    .all(|(a, b)| (a - b).abs() <= scale * f64::EPSILON.sqrt())),
                "missing {bound:?} in {actual:?}"
            );
        }
    }
}

#[test]
fn planar_arrays_replay_all_cells_with_rotated_unscaled_spacing() {
    for sign in [1., -1.] {
        let mut ins = reference().with_normal(Vector3::new(0., 0., sign));
        ins.row_count = 2;
        ins.column_count = 3;
        ins.row_spacing = 15.;
        ins.column_spacing = 10.;
        let ws = fixture(ins);
        let dec = eval(ws.path(), r#"return cad.open("source.dxf").decompile();"#);
        let report = &dec["loss_report"];
        assert_eq!(report["emitted_entity_count"], 6);
        let summary = eval(
            ws.path(),
            r#"return cad.open("source.dxf").decompile({ include_code:false, include_entities:false });"#,
        );
        assert_eq!(&summary["loss_report"], report);
        assert_eq!(summary["code"], "");
        assert_eq!(report["lossy"], true);
        assert_eq!(report["skipped_by_type"]["Insert(array_flattened)"], 1);
        let record = &dec["entities"][0];
        assert_eq!(record["row_count"], 2);
        assert_eq!(record["column_count"], 3);
        assert_eq!(record["column_spacing"].as_f64(), Some(sign * 10.));
        assert_eq!(record["row_spacing"].as_f64(), Some(15.));
        let mut expected = Vec::new();
        for x in [10., -5.] {
            for y in [50., 60., 70.] {
                let (a, b) = (sign * x, sign * (x - 12.));
                expected.push([a.min(b), y, a.max(b), y + 6.]);
            }
        }
        check_replay(ws.path(), &dec, &expected);
    }
}

#[test]
fn mirrored_single_reference_has_no_array_loss() {
    let ws = fixture(reference().with_normal(Vector3::new(0., 0., -1.)));
    let dec = eval(ws.path(), r#"return cad.open("source.dxf").decompile();"#);
    assert_eq!(dec["loss_report"]["lossy"], false, "{dec}");
    let record = &dec["entities"][0];
    assert_eq!(record["at"][0].as_f64(), Some(-10.));
    assert_eq!(record["scale_x"].as_f64(), Some(-2.));
    assert_eq!(record["rotation_deg"].as_f64(), Some(270.));
    check_replay(ws.path(), &dec, &[[-10., 50., 2., 56.]]);
}

#[test]
fn an_out_of_range_later_cell_drops_the_whole_grid() {
    let mut ins = reference();
    ins.column_count = 3;
    ins.column_spacing = cad_kernel::MAX_SAFE_COORD * 0.75;
    let ws = fixture(ins);
    let dec = eval(ws.path(), r#"return cad.open("source.dxf").decompile();"#);
    let report = &dec["loss_report"];
    assert_eq!(report["emitted_entity_count"], 0);
    assert_eq!(report["skipped_by_type"]["Insert(invalid_transform)"], 1);
    assert_eq!(report["replayable"], false);
    assert!(!dec["code"].as_str().unwrap().contains("d.insert("));
    assert_eq!(dec["entities"][0]["column_count"], 3);
}

#[test]
fn tilted_and_oversized_grids_never_emit_one_misleading_insert() {
    let mut large = reference();
    large.row_count = cad_kernel::MAX_MINSERT_DIM + 1;
    large.row_spacing = 5.;
    for (ins, reason) in [
        (
            reference().with_normal(Vector3::new(0., 0.6, 0.8)),
            "Insert(tilted_ocs)",
        ),
        (large, "Insert(array_limit)"),
    ] {
        let ws = fixture(ins);
        let dec = eval(ws.path(), r#"return cad.open("source.dxf").decompile();"#);
        let report = &dec["loss_report"];
        assert_eq!(report["lossy"], true);
        assert_eq!(report["replayable"], false);
        assert_eq!(report["emitted_entity_count"], 0);
        assert_eq!(report["skipped_by_type"][reason], 1);
        assert!(!dec["code"].as_str().unwrap().contains("d.insert("));
        let record = &dec["entities"][0];
        if reason == "Insert(tilted_ocs)" {
            assert_eq!(record["normal"][1].as_f64(), Some(0.6));
        } else {
            assert_eq!(record["row_count"], cad_kernel::MAX_MINSERT_DIM + 1);
        }
    }
}

#[test]
fn replay_reports_defaults_added_for_missing_attributes() {
    for supplied in 0..=2 {
        let mut ins = Insert::new("UNIT", Vector3::ZERO);
        let defs: Vec<_> = ["A", "B"]
            .into_iter()
            .map(|tag| {
                AttributeDefinition::new(tag.into(), tag.into(), format!("default-{tag}"))
                    .with_position(Vector3::new(5., 7., 0.))
                    .with_height(2.5)
            })
            .collect();
        for def in defs.iter().take(supplied) {
            let mut attr =
                AttributeEntity::from_definition(def, Some(format!("given-{}", def.tag)));
            attr.tag = def.tag.to_ascii_lowercase();
            attr.insertion_point = Vector3::ZERO;
            ins.attributes.push(attr);
        }
        let ws = fixture_with_defs(ins, defs);
        let dec = eval(ws.path(), r#"return cad.open("source.dxf").decompile();"#);
        let script = format!(
            r#"{}
            d.save("copy.dxf");
            return ["source.dxf", "copy.dxf"].map(path => cad.open(path).texts()
                .filter(t => t.type === "ATTRIB").map(t => t.text).sort());"#,
            dec["code"].as_str().unwrap()
        );
        let before_after = eval(ws.path(), &script);
        let given = ["given-A", "given-B"];
        assert_eq!(before_after[0], serde_json::json!(&given[..supplied]));
        let expected = match supplied {
            0 => ["default-A", "default-B"],
            1 => ["default-B", "given-A"],
            _ => given,
        };
        assert_eq!(before_after[1], serde_json::json!(expected));
        let report = &dec["loss_report"];
        assert_eq!(report["lossy"], supplied < 2, "{report}");
        assert_eq!(
            report["skipped_count"],
            usize::from(supplied < 2),
            "{report}"
        );
        if supplied < 2 {
            assert_eq!(report["skipped_by_type"]["Insert(attribute_set)"], 1);
        }
    }
}

/// A misplaced ATTRIB still replays its value, so a default replay adds for a
/// missing tag is a second, separate loss; neither is reported for a grid
/// that is dropped before replay creates it (#1013, #1149).
#[test]
fn misplaced_attributes_and_added_defaults_are_reported_separately() {
    let defs = || -> Vec<AttributeDefinition> {
        ["A", "B"]
            .into_iter()
            .map(|tag| {
                AttributeDefinition::new(tag.into(), tag.into(), format!("default-{tag}"))
                    .with_position(Vector3::new(5., 7., 0.))
                    .with_height(2.5)
            })
            .collect()
    };
    let dropped = cad_kernel::MAX_SAFE_COORD * 0.75;
    // (A offset from where replay derives it, B supplied, column spacing,
    // expected reasons). The block base (5, 7) maps to the origin, so an
    // in-place ATTRIB sits at the insertion point.
    for (offset, with_b, spacing, reasons) in [
        (0., false, None, serde_json::json!({"Insert(attribute_set)": 1})),
        (
            3.,
            false,
            None,
            serde_json::json!({"Insert(attribute_placement)": 1, "Insert(attribute_set)": 1}),
        ),
        (3., true, None, serde_json::json!({"Insert(attribute_placement)": 1})),
        (0., true, None, serde_json::json!({})),
        (3., false, Some(dropped), serde_json::json!({"Insert(invalid_transform)": 1})),
    ] {
        let mut ins = Insert::new("UNIT", Vector3::ZERO);
        if let Some(spacing) = spacing {
            ins.column_count = 3;
            ins.column_spacing = spacing;
        }
        for def in defs().iter().take(if with_b { 2 } else { 1 }) {
            let mut attr = AttributeEntity::from_definition(def, Some(format!("given-{}", def.tag)));
            attr.insertion_point = if def.tag == "A" { Vector3::new(offset, 0., 0.) } else { Vector3::ZERO };
            ins.attributes.push(attr);
        }
        let ws = fixture_with_defs(ins, defs());
        let dec = eval(ws.path(), r#"return cad.open("source.dxf").decompile();"#);
        let report = &dec["loss_report"];
        assert_eq!(report["skipped_by_type"], reasons, "offset {offset} with_b {with_b}: {report}");
        let total: u64 = reasons.as_object().unwrap().values().filter_map(Value::as_u64).sum();
        assert_eq!(report["skipped_count"], total, "{report}");
        assert_eq!(report["lossy"], total > 0, "{report}");
        let code = dec["code"].as_str().unwrap();
        if spacing.is_none() {
            // A misplaced value still replays; only its placement is lost.
            assert!(code.contains("\"A\":\"given-A\""), "{code}");
        } else {
            assert!(!code.contains(".insert("), "{code}");
        }
    }
}

#[test]
fn attribute_loss_is_reported_only_for_an_emitted_grid() {
    let defs = || -> Vec<AttributeDefinition> {
        ["A", "B"]
            .into_iter()
            .map(|tag| {
                AttributeDefinition::new(tag.into(), tag.into(), format!("default-{tag}"))
                    .with_position(Vector3::new(5., 7., 0.))
                    .with_height(2.5)
            })
            .collect()
    };
    let unknown = AttributeDefinition::new("Z".into(), "Z".into(), String::new());
    let dropped = cad_kernel::MAX_SAFE_COORD * 0.75;
    for (spacing, unknown_tag, emitted, reasons) in [
        (10., false, 3, serde_json::json!({"Insert(array_flattened)": 1, "Insert(attribute_set)": 1})),
        (10., true, 3, serde_json::json!({"Insert(array_flattened)": 1, "Insert(attributes)": 1})),
        (dropped, false, 0, serde_json::json!({"Insert(invalid_transform)": 1})),
        (dropped, true, 0, serde_json::json!({"Insert(invalid_transform)": 1})),
    ] {
        let mut ins = reference();
        ins.column_count = 3;
        ins.column_spacing = spacing;
        if unknown_tag {
            ins.attributes
                .push(AttributeEntity::from_definition(&unknown, Some("x".into())));
        }
        let ws = fixture_with_defs(ins, defs());
        let dec = eval(ws.path(), r#"return cad.open("source.dxf").decompile();"#);
        let report = &dec["loss_report"];
        assert_eq!(report["emitted_entity_count"], emitted, "{report}");
        assert_eq!(report["skipped_by_type"], reasons, "{report}");
        let total: u64 = reasons.as_object().unwrap().values().filter_map(Value::as_u64).sum();
        assert_eq!(report["skipped_count"], total, "{report}");
        assert_eq!(report["lossy"], true, "{report}");
    }
}
