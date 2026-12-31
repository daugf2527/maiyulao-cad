#![cfg(all(feature = "cli", feature = "agent-compiler"))]
//! A parameter constraint must not turn into a plotted dimension on a renamed layer.
use _rust_core::compiler_host::{eval_cad_script, CompilerEvalOpts};
use acadrust::{
    entities::{Dimension, DimensionLinear, Insert, Line},
    tables::{BlockRecord, Layer},
    CadDocument, DxfWriter, EntityType, Vector3,
};
use serde_json::{json, Value};

fn dimension(layer: &str) -> EntityType {
    let mut dim = DimensionLinear::new(Vector3::ZERO, Vector3::new(10., 0., 0.));
    dim.definition_point = Vector3::new(5., 3., 0.);
    dim.base.common.layer = layer.to_owned();
    EntityType::Dimension(Box::new(Dimension::Linear(dim)))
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
    // Measure the ordinary dimension separately. A style loss on that entity
    // is independent of the two skipped constraints.
    let ordinary = "ADSK_CONSTRAINTS";
    doc.layers.add(Layer::new(ordinary)).expect("layer");
    doc.add_entity(dimension(ordinary))
        .expect("ordinary dimension");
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
    assert_eq!(report["emitted_entity_count"], 1);
    assert_eq!(dec["entities"].as_array().expect("entities").len(), 1);
    assert_eq!(dec["entities"][0]["layer"], "ADSK_CONSTRAINTS");
    let replay = format!(
        r#"{}
        d.save("out.dxf");
        return cad.open("out.dxf").rawEntities({{type:"DIMENSION", limit:0}}).map(e => e.layer);
    "#,
        dec["code"].as_str().expect("code")
    );
    assert_eq!(
        eval_cad_script(&replay, &opts).expect("replay")["result"],
        json!(["ADSK_CONSTRAINTS"])
    );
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
