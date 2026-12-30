#![cfg(feature = "cli")]
//! Charge actual tessellation vertices, including integer rounding, before
//! starting any parallel union. All three area consumers share that choice.
mod support;
use acadrust::{entities::Circle, CadDocument, DxfWriter, EntityType, Vector3};
use serde_json::Value;
use support::{hermetic_cmd, hermetic_tempdir, path_str};

#[test]
fn unequal_disks_share_one_area_allowance_across_workers_and_consumers() {
    let dir = hermetic_tempdir();
    let file = dir.path().join("disks.dxf");
    let mut doc = CadDocument::new();
    doc.header.insertion_units = 4;
    // The two circles meet orthogonally (3-4-5 triangle).
    let (r, s, d) = (4_f64, 3_f64, 5_f64);
    for (x, radius) in [(0., r), (d, s)] {
        doc.add_entity(EntityType::Circle(Circle::from_center_radius(
            Vector3::new(x, 0., 0.),
            radius,
        )))
        .unwrap();
    }
    DxfWriter::new(&doc).write_to_file(&file).unwrap();
    let expected =
        std::f64::consts::PI * (r * r + s * s) - r * r * (r / d).acos() - s * s * (s / d).acos()
            + r * s;
    let mut baseline = None;
    for (action, threads, loops_mode) in [
        ("measure", "1", false),
        ("measure", "2", true),
        ("audit", "4", false),
        ("measure", "8", false),
    ] {
        let trace = dir.path().join(format!("{action}-{threads}.trace"));
        let mut command = hermetic_cmd();
        command.args([action, path_str(&file), "--layout", "Model"]);
        if loops_mode {
            command.arg("--loops");
        }
        let output = command
            .arg("--json")
            .env("MAIYULAO_TRACE_JSONL", &trace)
            .env("RAYON_NUM_THREADS", threads)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "action={action} threads={threads} stdout={} stderr={}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        let result: Value = serde_json::from_slice(&output.stdout).unwrap();
        let events: Vec<Value> = std::fs::read_to_string(trace)
            .unwrap()
            .lines()
            .map(|s| serde_json::from_str(s).unwrap())
            .collect();
        let event = |name| events.iter().find(|e| e["node"] == name).unwrap()["data"].clone();
        let plan = event("area.adaptive_sampling");
        let sampled = event("area.union_sampling");
        assert_eq!(sampled["weighted"], true);
        assert_eq!(plan["weighted_points"], sampled["points"]);
        assert!(
            plan["weighted_points"].as_u64().unwrap() < plan["uniform_points"].as_u64().unwrap()
        );
        let bound = sampled["area_bound"].as_f64().unwrap();
        assert!(bound <= plan["conic_allowance"].as_f64().unwrap());
        let error = &result["net_area_error"];
        let area = error["before_output_rounding"].as_f64().unwrap();
        assert!((area - expected).abs() <= bound);
        assert_eq!(
            error["same_depth_union"]["sampling_area_bound_before_quantization"],
            sampled["area_bound"]
        );
        let check = (error.clone(), plan, sampled);
        assert_eq!(baseline.get_or_insert_with(|| check.clone()), &check);
    }
}
