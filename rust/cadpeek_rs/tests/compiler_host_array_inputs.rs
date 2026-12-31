#![cfg(all(feature = "cli", feature = "agent-compiler"))]

use _rust_core::compiler_host::{eval_cad_script, CompilerEvalOpts};
use acadrust::{DxfReader, EntityType};
use serde_json::json;

#[test]
fn array_inputs_are_validated_before_callbacks_or_operations() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join(".git")).unwrap();
    let opts = CompilerEvalOpts {
        workspace: Some(dir.path().to_owned()),
        ..CompilerEvalOpts::default()
    };
    let got = eval_cad_script(
        r#"
        const d = new cad.Drawing({ units: "mm" });
        d.block("PIN", b => b.circle(0, 0, 1));
        const seed = d.addInsert("PIN", 0, 0);
        let calls = 0;
        const count = () => { calls++; };
        const errors = [
            () => d.polarArray(3.75, 80, count),
            () => cad.polarPoints("4", 80),
            () => d.array(seed, 2.5, 3, [3,4]),
            () => d.array(seed, 2, "3", [3,4]),
            () => d.polarArray(4, 80, count, { stepDegrees: -90 }),
            () => d.polarArray(4, 80, count, { startDeg: "90" }),
            () => cad.polarPoints(4, 80, { stepDeg: Infinity }),
            () => cad.polarPoints(4, 80, { center: { snap: "center", of: "pin" } }),
            () => cad.polarPoints(4, 1e308, { center: [1e308, 0] })
        ].map(fn => {
            try { fn(); return "accepted"; }
            catch (e) { return e.code; }
        });
        const before = calls;
        const rotated = d.polarArray(4, 10, count, { center: [5, 6], startDeg: 90, stepDeg: -90 });
        d.array(seed, 2, 3, [3, 4]);
        d.save("pins.dxf");
        return { errors, before, calls, angles: rotated.map(p => p.angleDeg),
            second: [rotated[1].x, rotated[1].y], defaultStep: cad.polarPoints(8, 10)[1].angleDeg };
        "#,
        &opts,
    )
    .unwrap();
    assert_eq!(
        got["result"],
        json!({
            "errors": [
                "COACH_INVALID_COUNT", "COACH_INVALID_COUNT",
                "COACH_INVALID_COUNT", "COACH_INVALID_COUNT",
                "COACH_UNKNOWN_OPTION", "COACH_INVALID_ANGLE", "COACH_INVALID_ANGLE",
                "COACH_INVALID_POINT", "COACH_INVALID_POINT"
            ],
            "before": 0, "calls": 4, "angles": [90, 0, -90, -180], "second": [15, 6], "defaultStep": 45
        })
    );
    let doc = DxfReader::from_file(dir.path().join("pins.dxf"))
        .unwrap()
        .read()
        .unwrap();
    assert_eq!(
        doc.model_space_entities()
            .filter(|e| matches!(e, EntityType::Insert(_)))
            .count(),
        6
    );
}
