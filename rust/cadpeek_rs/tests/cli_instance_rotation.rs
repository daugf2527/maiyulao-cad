#![cfg(feature = "cli")]

#[path = "support/bounded_cli.rs"]
mod bounded_cli;

use bounded_cli::{hermetic_tempdir, path_str, run_json};
use serde_json::json;

#[test]
fn signed_instance_scales_and_rotation_reproduce_both_local_axes() {
    let dir = hermetic_tempdir();
    let spec = dir.path().join("arms.json");
    let dwg = dir.path().join("arms.dwg");
    let cases = [
        (-2., 3., 0.),
        (2., -3., 30.),
        (-2., -3., 45.),
        (2., 3., 90.),
    ];
    let placements: Vec<_> = cases
        .iter()
        .enumerate()
        .map(|(i, (sx, sy, angle))| {
            json!({"type":"insert", "block":"ARM", "layer":"0", "at":[100 * (i + 1), 200],
            "scale_x":sx, "scale_y":sy, "rotation_deg":angle})
        })
        .collect();
    let drawing = json!({
        "units":"mm",
        "blocks":[{"name":"ARM", "base_point":[0,0], "entities":[
            {"type":"line", "layer":"0", "from":[0,0], "to":[10,2]}
        ]}],
        "entities": placements,
    });
    std::fs::write(&spec, drawing.to_string()).unwrap();
    run_json(
        &[
            "annotate",
            "--create",
            path_str(&spec),
            "-o",
            path_str(&dwg),
            "--json",
        ],
        dir.path(),
        "create",
    );

    for verb in ["query", "measure"] {
        let page = run_json(
            &[
                verb,
                path_str(&dwg),
                "--layout",
                "Model",
                "--no-rotate",
                "--instances",
                "--json",
            ],
            dir.path(),
            verb,
        );
        let rows = page["instances"].as_array().unwrap();
        assert_eq!(rows.len(), cases.len());
        for (i, &(sx, sy, angle)) in cases.iter().enumerate() {
            let x = 100. * (i + 1) as f64;
            let row = rows
                .iter()
                .find(|r| (r["x"].as_f64().unwrap() - x).abs() < 1e-9)
                .unwrap();
            let rotation = row["rotation_deg"].as_f64().unwrap();
            // Canonical (-180, 180]: never `-0.0` (mirrored, unrotated) nor `-180`.
            assert!(rotation > -180. && rotation <= 180., "{verb}: {row}");
            assert!(rotation != 0. || rotation.is_sign_positive(), "{verb}: {row}");
            let (sin, cos) = rotation.to_radians().sin_cos();
            let (a, b) = (
                row["scale_x"].as_f64().unwrap(),
                row["scale_y"].as_f64().unwrap(),
            );
            let (s, c) = f64::to_radians(angle).sin_cos();
            // Compare the reconstructed basis, allowing equivalent angle/scale choices.
            let actual = [a * cos, a * sin, -b * sin, b * cos];
            let expected = [sx * c, sx * s, -sy * s, sy * c];
            for (got, want) in actual.into_iter().zip(expected) {
                assert!((got - want).abs() < 1e-9, "{verb}: {row} {got} != {want}");
            }
        }
    }
}
