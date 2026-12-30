#![cfg(feature = "cli")]
//! Never publish the partial extent of an MTEXT that exceeds the run budget.

use acadrust::{entities::MText, CadDocument, DxfWriter, EntityType, Vector3};
use serde_json::Value;

pub mod support;
use support::{hermetic_cmd, hermetic_tempdir};

#[test]
fn incomplete_mtext_is_rejected_before_spatial_filtering() {
    let ws = hermetic_tempdir();
    for runs in [8192, 8193, 12000] {
        let mut doc = CadDocument::new();
        let value = (0..runs)
            .map(|i| if i % 2 == 0 { r"{\C1;A}" } else { r"{\C2;A}" })
            .collect::<String>();
        let m = MText::with_value(value, Vector3::ZERO).with_height(1.);
        doc.add_entity(EntityType::MText(Box::new(m))).unwrap();
        let path = ws.path().join(format!("runs-{runs}.dxf"));
        DxfWriter::new(&doc).write_to_file(&path).unwrap();
        for (verb, tail) in [("query", false), ("query", true), ("inspect", false)] {
            let mut cmd = hermetic_cmd();
            cmd.arg(verb).arg(&path).arg("--json");
            if tail {
                cmd.args(["--bbox", "5200,-2,6200,2"]);
            }
            let out = cmd.output().unwrap();
            let data: Value = serde_json::from_slice(&out.stdout).unwrap();
            if runs == 8192 {
                assert!(out.status.success(), "{verb} at limit");
                if verb == "query" && !tail {
                    assert_eq!(data["entities"][0]["text"].as_str().unwrap().len(), runs);
                }
            } else {
                assert!(
                    !out.status.success(),
                    "{verb} with {runs} runs (tail = {tail})"
                );
                let message = data["message"].as_str().unwrap_or_default();
                assert!(
                    message.contains("ResourceLimit") && message.contains("MTEXT"),
                    "{message}"
                );
            }
        }
    }
}
