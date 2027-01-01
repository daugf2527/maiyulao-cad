#![cfg(all(feature = "cli", feature = "agent-compiler"))]
//! A parameter constraint must not turn into a plotted dimension on a renamed layer.
use _rust_core::compiler_host::{eval_cad_script, CompilerEvalOpts};
use acadrust::{
    entities::{Dimension, DimensionLinear, Insert, Line},
    tables::{BlockRecord, DimStyle, Layer},
    CadDocument, DxfWriter, EntityType, Vector3,
};
use serde_json::{json, Value};

fn dimension(layer: &str) -> EntityType {
    let mut dim = DimensionLinear::new(Vector3::ZERO, Vector3::new(10., 0., 0.));
    dim.definition_point = Vector3::new(5., 3., 0.);
    dim.base.common.layer = layer.to_owned();
    EntityType::Dimension(Box::new(Dimension::Linear(dim)))
}

/// A dimension whose own graphics block exists and is populated.
fn dimension_with_block(doc: &mut CadDocument, layer: &str, block_name: &str) -> EntityType {
    let mut block = BlockRecord::new(block_name);
    block.handle = doc.allocate_handle();
    let owner = block.handle;
    doc.block_records.add(block).expect("dimension block");
    let mut line = EntityType::Line(Line::from_coords(0., 0., 0., 10., 0., 0.));
    line.common_mut().owner_handle = owner;
    doc.add_entity(line).expect("dimension graphics");
    let mut dim = dimension(layer);
    if let EntityType::Dimension(d) = &mut dim {
        if let Dimension::Linear(linear) = d.as_mut() {
            linear.base.block_name = block_name.to_owned();
        }
    }
    dim
}

fn decompile(doc: &CadDocument, ws: &tempfile::TempDir) -> (CompilerEvalOpts, Value) {
    std::fs::create_dir(ws.path().join(".git")).expect("workspace root");
    DxfWriter::new(doc)
        .write_to_file(ws.path().join("input.dxf"))
        .expect("fixture");
    let opts = CompilerEvalOpts {
        workspace: Some(ws.path().to_path_buf()),
        ..Default::default()
    };
    let script = r#"
        const doc = cad.open("input.dxf", {layout:"Model"});
        const dec = doc.decompile();
        const brief = doc.decompile({include_code:false, include_entities:false});
        return {dec, brief:brief.loss_report};
    "#;
    let result = eval_cad_script(script, &opts).expect("decompile");
    let dec = &result["result"]["dec"];
    assert_eq!(dec["loss_report"], result["result"]["brief"]);
    (opts, dec.clone())
}

#[test]
fn replay_drops_constraints_before_sanitizing_their_layer_names() {
    let mut doc = CadDocument::new();
    // Measure the ordinary dimensions separately. A style loss on those entities
    // is independent of the two skipped constraints. The look-alike layers are
    // ordinary: no leading '*', a different suffix, or no constraint name at all.
    let ordinary = [
        ("ADSK_CONSTRAINTS", "ADSK_CONSTRAINTS"),
        ("*ADSK_CONSTRAINT", "_ADSK_CONSTRAINT"),
        ("LayerNameForDynamicConstraint", "LayerNameForDynamicConstraint"),
        ("0", "0"),
    ];
    for (layer, _) in ordinary {
        if layer != "0" {
            doc.layers.add(Layer::new(layer)).expect("layer");
        }
        doc.add_entity(dimension(layer)).expect("ordinary dimension");
    }
    let mut replayed: Vec<&str> = ordinary.iter().map(|(_, safe)| *safe).collect();
    replayed.sort_unstable();
    let control = tempfile::tempdir().expect("control workspace");
    let (_, baseline) = decompile(&doc, &control);
    let mut expected = baseline["loss_report"]["skipped_by_type"].clone();
    expected["Dimension(dynamic_constraint)"] = json!(2);

    for layer in ["*LayerNameForDynamicConstraint", "*aDsK_Constraints_1"] {
        doc.layers.add(Layer::new(layer)).expect("layer");
        doc.add_entity(dimension(layer)).expect("dimension");
    }
    let ws = tempfile::tempdir().expect("workspace");
    let (opts, dec) = decompile(&doc, &ws);
    let report = &dec["loss_report"];
    assert_eq!(report["skipped_by_type"], expected);
    assert_eq!(report["lossy"], true);
    assert_eq!(report["emitted_entity_count"], ordinary.len());
    assert_eq!(report["emitted_entity_count"], baseline["loss_report"]["emitted_entity_count"]);
    let mut layers: Vec<&str> = dec["entities"]
        .as_array()
        .expect("entities")
        .iter()
        .map(|e| e["layer"].as_str().expect("layer"))
        .collect();
    layers.sort_unstable();
    assert_eq!(layers, replayed);
    let replay = format!(
        r#"{}
        d.save("out.dxf");
        return cad.open("out.dxf").rawEntities({{type:"DIMENSION", limit:0}}).map(e => e.layer).sort();
    "#,
        dec["code"].as_str().expect("code")
    );
    assert_eq!(
        eval_cad_script(&replay, &opts).expect("replay")["result"],
        json!(replayed)
    );
}

#[test]
fn a_constraint_is_skipped_even_with_its_own_graphics_block() {
    // The control is an ordinary dimension that also owns a populated block.
    let mut doc = CadDocument::new();
    let ordinary = dimension_with_block(&mut doc, "0", "*D1");
    doc.add_entity(ordinary).expect("ordinary dimension");
    let control = tempfile::tempdir().expect("control workspace");
    let (_, baseline) = decompile(&doc, &control);
    let base_report = &baseline["loss_report"];
    assert_eq!(base_report["emitted_entity_count"], 1);
    assert!(base_report["skipped_by_type"].get("Dimension(dynamic_constraint)").is_none());

    doc.layers.add(Layer::new("*ADSK_CONSTRAINTS")).expect("layer");
    let constraint = dimension_with_block(&mut doc, "*ADSK_CONSTRAINTS", "*D2");
    doc.add_entity(constraint).expect("constraint");
    let ws = tempfile::tempdir().expect("workspace");
    let (opts, dec) = decompile(&doc, &ws);
    let report = &dec["loss_report"];
    let mut expected = base_report["skipped_by_type"].clone();
    expected["Dimension(dynamic_constraint)"] = json!(1);
    assert_eq!(report["skipped_by_type"], expected);
    assert_eq!(report["lossy"], true);
    assert_eq!(report["emitted_entity_count"], base_report["emitted_entity_count"]);
    assert_eq!(report["emitted_block_count"], base_report["emitted_block_count"]);
    let entities = dec["entities"].as_array().expect("entities");
    assert_eq!(entities.len(), 1);
    assert_eq!(entities[0]["layer"], "0");
    let replay = format!(
        r#"{}
        d.save("out.dxf");
        return cad.open("out.dxf").rawEntities({{type:"DIMENSION", limit:0}}).map(e => e.layer);
    "#,
        dec["code"].as_str().expect("code")
    );
    assert_eq!(eval_cad_script(&replay, &opts).expect("replay")["result"], json!(["0"]));
}

#[test]
fn a_constraint_in_a_reused_block_is_counted_once_per_definition() {
    let mut doc = CadDocument::new();
    let mut block = BlockRecord::new("MIXED");
    block.handle = doc.allocate_handle();
    let owner = block.handle;
    doc.block_records.add(block).expect("block");
    for mut item in [
        EntityType::Line(Line::from_coords(0., 0., 0., 10., 0., 0.)),
        dimension("*ADSK_CONSTRAINTS"),
        dimension("0"),
    ] {
        item.common_mut().owner_handle = owner;
        doc.add_entity(item).expect("block member");
    }
    for x in [0., 30.] {
        let insert = Insert::new("MIXED", Vector3::new(x, 0., 0.));
        doc.add_entity(EntityType::Insert(insert)).expect("insert");
    }
    let ws = tempfile::tempdir().expect("workspace");
    let (_, dec) = decompile(&doc, &ws);
    let report = &dec["loss_report"];
    // The block writer already skips ordinary dimensions. Keep their separate count.
    assert_eq!(
        report["skipped_by_type"],
        json!({"Dimension(dynamic_constraint)": 1, "Dimension": 1})
    );
    assert_eq!(report["emitted_entity_count"], 2);
    assert_eq!(report["emitted_block_count"], 1);
}

/// A linear dimension with a shown-text override placed by hand on a style
/// replay does not rebuild: each detail `decompile` reports for a replayed
/// dimension (#1260).
fn dimension_with_text_and_style(layer: &str) -> EntityType {
    let mut dim = dimension(layer);
    if let EntityType::Dimension(d) = &mut dim {
        if let Dimension::Linear(linear) = d.as_mut() {
            linear.base.text = "BHtopLeft=BOLTHOLE".to_owned();
            linear.base.text_middle_point = Vector3::new(5., 4., 0.);
            linear.base.text_user_positioned = true;
            linear.base.style_name = "PARAM_STYLE".to_owned();
        }
    }
    dim
}

#[test]
fn a_skipped_constraint_reports_no_text_or_style_loss_of_a_replayed_dimension() {
    // The text and style losses belong to dimensions replay writes. A skipped
    // constraint is counted once as itself, never also as DIMENSION_STYLE.
    let base_doc = || {
        let mut doc = CadDocument::new();
        doc.dim_styles.add(DimStyle::new("PARAM_STYLE")).expect("dimension style");
        doc
    };
    let doc = base_doc();
    let control = tempfile::tempdir().expect("control workspace");
    let (_, baseline) = decompile(&doc, &control);
    let base_report = &baseline["loss_report"];
    assert!(base_report["skipped_by_type"].get("DIMENSION_STYLE").is_none());

    // Positive control: the same dimension on an ordinary layer is replayed and
    // loses its style.
    let mut ordinary = base_doc();
    ordinary.add_entity(dimension_with_text_and_style("0")).expect("ordinary dimension");
    let ws = tempfile::tempdir().expect("ordinary workspace");
    let (_, dec) = decompile(&ordinary, &ws);
    let report = &dec["loss_report"];
    assert_eq!(report["skipped_by_type"]["DIMENSION_STYLE"], 1, "{report}");
    assert!(report["skipped_by_type"].get("Dimension(dynamic_constraint)").is_none());
    assert_eq!(report["emitted_entity_count"], 1);
    assert!(dec["code"].as_str().expect("code").contains("BHtopLeft=BOLTHOLE"));

    for layer in ["*LayerNameForDynamicConstraint", "*ADSK_CONSTRAINTS_2"] {
        let mut doc = base_doc();
        doc.layers.add(Layer::new(layer)).expect("layer");
        doc.add_entity(dimension_with_text_and_style(layer)).expect("constraint");
        let ws = tempfile::tempdir().expect("workspace");
        let (_, dec) = decompile(&doc, &ws);
        let report = &dec["loss_report"];
        let mut expected = base_report["skipped_by_type"].clone();
        expected["Dimension(dynamic_constraint)"] = json!(1);
        assert_eq!(report["skipped_by_type"], expected, "{layer:?}");
        assert_eq!(
            report["emitted_entity_count"],
            base_report["emitted_entity_count"],
            "{layer:?}"
        );
        let code = dec["code"].as_str().expect("code");
        assert!(!code.contains("BHtopLeft=BOLTHOLE"), "{layer:?}: {code}");
        // Only an emitted dimension on Standard asks replay to rebuild Standard.
        assert!(
            !code.lines().next().unwrap_or("").contains("dimension_height"),
            "{layer:?}: {code}"
        );
    }
}
