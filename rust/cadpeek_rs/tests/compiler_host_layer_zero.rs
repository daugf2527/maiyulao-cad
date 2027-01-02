#![cfg(all(feature = "cli", feature = "agent-compiler"))]
//! #1731: layer zero can carry a custom stroke or plot flag even at opaque ACI 7.

use _rust_core::compiler_host::{eval_cad_script, CompilerEvalOpts};
use acadrust::entities::Line;
use acadrust::tables::{Layer, LineType, LineTypeElement};
use acadrust::types::LineWeight;
use acadrust::{CadDocument, Color, DxfReader, DxfWriter, EntityType};
use serde_json::Value;

pub mod support;

fn drawing(weight: LineWeight, plot: bool, dash_pairs: usize) -> CadDocument {
    let mut doc = CadDocument::new();
    let zero = doc.layers.get_mut("0").unwrap();
    zero.line_weight = weight;
    zero.is_plottable = plot;
    if dash_pairs > 0 {
        zero.line_type = "STRIPE".into();
        let mut lt = LineType::new("STRIPE");
        for length in [3., -1.].repeat(dash_pairs) {
            lt.add_element(LineTypeElement { length, complex: None });
        }
        doc.line_types.add(lt).unwrap();
    }
    let line = Line::from_coords(0., 0., 0., 100., 0., 0.);
    doc.add_entity(EntityType::Line(line)).unwrap();
    doc
}

fn replay(doc: &CadDocument) -> (Value, CadDocument) {
    let ws = support::hermetic_tempdir();
    DxfWriter::new(doc).write_to_file(ws.path().join("src.dxf")).unwrap();
    let opts = CompilerEvalOpts {
        workspace: Some(ws.path().to_owned()),
        ..CompilerEvalOpts::default()
    };
    let eval = |script: &str| eval_cad_script(script, &opts).unwrap()["result"].clone();
    let result = eval(r#"
        const src = cad.open("src.dxf");
        const full = src.decompile();
        const summary = src.decompile({include_code: false});
        return {code: full.code, report: full.loss_report, summary: summary.loss_report, summaryCode: summary.code};
    "#);
    assert_eq!(result["summary"], result["report"]);
    assert_eq!(result["summaryCode"], "");
    let code = result["code"].as_str().unwrap();
    assert_eq!(eval(&format!("{code}\nreturn d.save(\"copy.dxf\").ok;")), true);
    let copy = DxfReader::from_file(ws.path().join("copy.dxf")).unwrap().read().unwrap();
    (result, copy)
}

#[test]
fn layer_zero_replays_each_override_and_omits_the_default() {
    use LineWeight::{Default, Value};
    for (weight, plot, pairs) in [
        (Default, true, 0),
        (Value(0), true, 0),
        (Value(50), true, 0),
        (Default, false, 0),
        (Default, true, 1),
        (Value(50), false, 1),
    ] {
        let (result, copy) = replay(&drawing(weight, plot, pairs));
        assert_eq!(result["report"]["lossy"], false, "{result}");
        let code = result["code"].as_str().unwrap();
        let layer = code.find("d.layer(\"0\",");
        assert_eq!(layer.is_some(), weight != Default || !plot || pairs > 0, "{code}");
        let zero = copy.layers.get("0").unwrap();
        assert_eq!(zero.color, Color::Index(7));
        assert_eq!(zero.line_weight, weight, "{code}");
        assert_eq!(zero.is_plottable, plot, "{code}");
        if pairs > 0 {
            assert!(code.find("d.linetype(\"STRIPE\",").unwrap() < layer.unwrap());
            assert_eq!(zero.line_type, "STRIPE");
            let lt = copy.line_types.get("STRIPE").unwrap();
            assert_eq!(lt.elements.iter().map(|e| e.length).collect::<Vec<_>>(), [3., -1.]);
        }
    }
}

#[test]
fn unreplayable_pattern_counts_once_per_layer_including_zero() {
    // A valid fourteen-element pattern exceeds the drawing API's twelve-element limit.
    let mut doc = drawing(LineWeight::Default, true, 7);
    let mut other = Layer::new("OTHER");
    other.line_type = "STRIPE".into();
    doc.layers.add(other).unwrap();
    let (result, _) = replay(&doc);
    let report = &result["report"];
    assert_eq!(report["lossy"], true);
    assert_eq!(report["skipped_by_type"]["LAYER_LINETYPE"], 2);
    assert_eq!(report["skipped_count"], 2);
}
