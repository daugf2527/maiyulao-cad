#![cfg(feature = "cli")]
//! A successful readback can still report a detached hatch association.

use serde_json::{json, Value};
use std::fs;

pub mod support;
use support::{hermetic_cmd, hermetic_tempdir, path_str};

#[test]
fn published_edits_warn_about_degradation_only_in_human_output() {
    for ext in ["dwg", "dxf"] {
        let tmp = hermetic_tempdir();
        let source = format!("source.{ext}");
        let drawing = json!({
            "units": "mm",
            "entities": [
                {"type": "rect", "id": "outer", "from": [0, 0], "to": [200, 200]},
                {"type": "hatch", "refs": ["outer"], "associative": true, "pattern": "SOLID"}
            ]
        });
        let created = _rust_core::drawing::create(&drawing, path_str(&tmp.path().join(&source)))
            .expect("create associative hatch");
        let boundary = &created["entities"][0]["handle_hex"];
        let edit = |name: &str, request: &Value, as_json: bool| {
            fs::write(tmp.path().join("edit.json"), request.to_string()).unwrap();
            let mut cmd = hermetic_cmd();
            cmd.current_dir(tmp.path())
                .args(["annotate", &source, "--edit", "edit.json", "-o"])
                .arg(format!("{name}.{ext}"));
            if as_json {
                cmd.arg("--json");
            }
            let output = cmd.output().expect("run annotate --edit");
            assert!(output.status.success(), "{output:?}");
            output
        };

        // Deleting the boundary detaches the hatch even when lossy_entities_count is zero.
        let mut delete = json!({
            "snapshot_version": created["snapshot_version"],
            "operations": [{"op": "delete", "etype": "LWPOLYLINE", "handle_hex": boundary}]
        });
        let machine = edit("machine", &delete, true);
        assert!(machine.stderr.is_empty(), "{machine:?}");
        let receipt: Value = serde_json::from_slice(&machine.stdout).unwrap();
        assert_eq!(receipt["published"], true);
        assert_eq!(receipt["readback_verified"], true);
        assert_eq!(receipt["degraded"], true);
        assert_eq!(receipt["lossy_entities_count"], 0);
        let reason = "association_detached_fallback(1)";
        assert!(receipt["degraded_reasons"]
            .as_array()
            .unwrap()
            .contains(&json!(reason)));

        let human = edit("human", &delete, false);
        let summary = String::from_utf8(human.stdout).unwrap();
        let warning = String::from_utf8(human.stderr).unwrap();
        assert!(tmp.path().join(format!("human.{ext}")).is_file());
        assert!(
            summary.contains("degraded") && !summary.contains("verified"),
            "{summary}"
        );
        assert!(
            warning.contains(reason) && warning.contains("--strict-lossless"),
            "{warning}"
        );

        delete["dry_run"] = json!(true);
        let preview = edit("preview", &delete, false);
        assert!(preview.stderr.is_empty(), "{preview:?}");
        let receipt: Value = serde_json::from_slice(&preview.stdout).unwrap();
        assert_eq!(receipt["published"], false);
        assert_eq!(receipt["degraded"], true);
        assert!(!tmp.path().join(format!("preview.{ext}")).exists());

        // Moving the boundary keeps the hatch association intact.
        let movement = json!({
            "snapshot_version": created["snapshot_version"],
            "operations": [{"op": "move", "etype": "LWPOLYLINE", "handle_hex": boundary, "delta": [30, 0]}]
        });
        let clean = edit("clean", &movement, false);
        assert!(clean.stderr.is_empty(), "{clean:?}");
        assert_eq!(
            String::from_utf8(clean.stdout).unwrap().trim(),
            format!("Saved verified Model edits to clean.{ext}")
        );
    }
}
