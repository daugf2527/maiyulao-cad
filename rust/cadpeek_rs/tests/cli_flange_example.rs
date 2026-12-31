#![cfg(all(feature = "cli", feature = "agent-compiler"))]

use _rust_core::compiler_host::{eval_cad_script, CompilerEvalOpts};
use acadrust::{DxfReader, EntityType};
use std::path::Path;

fn check_flange(file: &Path, count: usize) {
    let doc = DxfReader::from_file(file).unwrap().read().unwrap();
    let circles: Vec<_> = doc
        .entities()
        .filter_map(|e| match e {
            EntityType::Circle(c) => Some(c),
            _ => None,
        })
        .collect();
    // Count every circle, including any construction seed on a different layer.
    assert_eq!(circles.len(), count + 2, "{}", file.display());
    let mut rims = Vec::new();
    let mut seen = vec![false; count];
    for circle in circles {
        let (x, y) = (circle.center.x, circle.center.y);
        if circle.common.layer == "OUTER" {
            assert_eq!((x, y), (0.0, 0.0));
            rims.push(circle.radius);
            continue;
        }
        assert_eq!(circle.common.layer, "HOLES");
        assert_eq!(circle.radius, 9.0);
        let step = std::f64::consts::TAU / count as f64;
        let slot = (y.atan2(x).rem_euclid(std::f64::consts::TAU) / step).round() as usize % count;
        let angle = slot as f64 * step;
        let pitch_radius = 80.0;
        let error = (x - pitch_radius * angle.cos()).hypot(y - pitch_radius * angle.sin());
        assert!(
            error <= pitch_radius * f64::EPSILON.sqrt(),
            "unexpected center ({x}, {y})"
        );
        assert!(!seen[slot], "duplicate hole at slot {slot}");
        seen[slot] = true;
    }
    rims.sort_by(f64::total_cmp);
    assert_eq!(rims, [35.0, 100.0]);
    assert!(seen.iter().all(|present| *present));
}

#[test]
fn shipped_flange_example_keeps_a_single_concentric_bolt_circle() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join(".git")).unwrap();
    let opts = CompilerEvalOpts {
        workspace: Some(dir.path().to_owned()),
        ..CompilerEvalOpts::default()
    };
    let example = include_str!("../../../examples/flange-sketch-ir.js");
    eval_cad_script(example, &opts).expect("run the distributed example");
    check_flange(&dir.path().join("flange-js.dxf"), 8);
    check_flange(&dir.path().join("flange-ir.dxf"), 12);
}
