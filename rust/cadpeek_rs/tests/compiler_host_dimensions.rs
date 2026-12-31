#![cfg(all(feature = "cli", feature = "agent-compiler"))]
//! `doc.dimensions()` is the documented way to find dimensions whose number was typed over, so a
//! dimension that still shows its measured value must not be reported as overridden.

use _rust_core::compiler_host::{eval_cad_script, CompilerEvalOpts};
use acadrust::entities::{Dimension, DimensionAligned};
use acadrust::{CadDocument, DxfWriter, EntityType, Vector3};
use serde_json::{json, Value};

/// `[is_overridden, numeric_text, mismatch_delta]` of a 1000 long dimension for each text.
fn dimensions(dimlfac: f64, texts: &[&str]) -> Value {
    let ws = tempfile::TempDir::new().expect("tempdir");
    std::fs::create_dir(ws.path().join(".git")).expect("create .git boundary");
    let mut doc = CadDocument::new();
    doc.dim_styles.get_mut("Standard").expect("default style").dimlfac = dimlfac;
    for (i, text) in texts.iter().enumerate() {
        let y = i as f64 * 500.0;
        let mut dim = DimensionAligned::default();
        dim.first_point = Vector3::new(0.0, y, 0.0);
        dim.second_point = Vector3::new(1000.0, y, 0.0);
        dim.base.definition_point = Vector3::new(1000.0, y - 100.0, 0.0);
        dim.base.actual_measurement = 1000.0;
        dim.base.text = (*text).to_owned();
        doc.add_entity(EntityType::Dimension(Box::new(Dimension::Aligned(dim))))
            .expect("add dimension");
    }
    DxfWriter::new(&doc)
        .write_to_file(ws.path().join("dims.dxf"))
        .expect("write fixture dxf");
    let opts = CompilerEvalOpts {
        workspace: Some(ws.path().to_path_buf()),
        filename: "dimensions.js".to_owned(),
        ..CompilerEvalOpts::default()
    };
    let script = r#"
return cad.open("dims.dxf").dimensions()
  .map((d) => [d.is_overridden, Math.round(d.numeric_text), Math.round(d.mismatch_delta)]);
"#;
    match eval_cad_script(script, &opts) {
        Ok(out) => out["result"].clone(),
        Err(err) => panic!("script failed: {err}"),
    }
}

#[test]
fn text_that_contains_the_measured_value_is_not_an_override() {
    assert_eq!(
        dimensions(1.0, &["", "<>", "<>mm", "\\A1;<>", "1500", "\\A1;1500"]),
        json!([
            [false, 1000, 0],
            [false, 1000, 0],
            [false, 1000, 0],
            [false, 1000, 0],
            [true, 1500, 500],
            [true, 1500, 500],
        ])
    );
}

#[test]
fn a_typed_number_is_compared_with_the_scaled_measurement() {
    assert_eq!(
        dimensions(2.0, &["", "2000", "2500"]),
        json!([[false, 2000, 0], [true, 2000, 0], [true, 2500, 500]])
    );
}
