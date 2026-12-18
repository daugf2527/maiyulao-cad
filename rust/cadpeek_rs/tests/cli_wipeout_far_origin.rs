#![cfg(feature = "cli")]

use acadrust::{DwgReader, DxfReader, EntityType};
use serde_json::{json, Value};
use std::process::Command;

#[test]
fn concave_wipeout_is_unchanged_by_large_coordinate_offset() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join(".git")).unwrap();
    let spec = dir.path().join("drawing.json");
    // This small L-shaped polygon has area 75 in drawing units. Summing
    // products of the absolute X and Y coordinates loses the entire area.
    let origin = 1_000_000_000.0_f64;
    let points = [
        [0., 0.],
        [10., 0.],
        [10., 5.],
        [5., 5.],
        [5., 10.],
        [0., 10.],
    ]
    .map(|[x, y]| [origin + x, origin + y]);
    std::fs::write(
        &spec,
        json!({
            "units": "mm",
            "entities": [{"type": "wipeout", "points": points}]
        })
        .to_string(),
    )
    .unwrap();

    for ext in ["dxf", "dwg"] {
        let path = dir.path().join(format!("drawing.{ext}"));
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_maiyulao-cad"));
        for (key, _) in std::env::vars_os() {
            let name = key.to_string_lossy();
            if name.starts_with("CADPEEK_") || name.starts_with("MAIYULAO_") {
                cmd.env_remove(key);
            }
        }
        let output = cmd
            .args(["annotate", "--create"])
            .arg(&spec)
            .arg("-o")
            .arg(&path)
            .arg("--json")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{ext}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let report: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(report["readback_verified"], true);
        let doc = if ext == "dwg" {
            DwgReader::from_file(&path).unwrap().read().unwrap()
        } else {
            DxfReader::from_file(&path).unwrap().read().unwrap()
        };
        let mut masks = doc.entities().filter_map(|entity| match entity {
            EntityType::Wipeout(w) => Some(w.world_boundary_vertices()),
            _ => None,
        });
        let mut polygon = masks.next().expect("native WIPEOUT");
        assert!(masks.next().is_none());
        if polygon.first() == polygon.last() {
            polygon.pop();
        }
        assert_eq!(polygon.len(), points.len());
        for (vertex, [x, y]) in polygon.iter().zip(points) {
            assert!((vertex.x - x).abs() <= 1e-6);
            assert!((vertex.y - y).abs() <= 1e-6);
        }
    }
}
