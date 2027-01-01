#![cfg(feature = "cli")]
//! Regression test for enlargement `inferred_scale` precision (#1610) and for
//! order-independent grouping of neighboring enlargement votes (#1626, carried from #1629).
#[path = "support/bounded_cli.rs"]
mod bounded_cli;

use _rust_core::scale_consensus::{
    cluster_scale_ratios, snap_dimension_scale_ratio, DIMENSION_SCALE_CLUSTER_TOL,
};
use acadrust::{
    entities::{Dimension, DimensionLinear, LwPolyline},
    types::{Vector2, Vector3},
    CadDocument, DxfWriter, EntityType,
};
use bounded_cli::{hermetic_tempdir, path_str, run_json};
use serde_json::Value;

/// Every fixture dimension spans 500 CAD units, so a label's raw scale vote is `label / 500`.
const SPAN: f64 = 500.0;

/// The #1626 fixtures below pin literal expectations, so their premises are checked here against
/// main's shared `scale_consensus` (no local clusterer, no local tolerance): none of the labels
/// snaps to a standard scale, `60`/`61.22` falls inside `DIMENSION_SCALE_CLUSTER_TOL` and
/// `60`/`61.5` outside it. If the shared snap table or tolerance moves, this fails first and
/// names the premise instead of leaving a silently mis-aimed CLI case.
#[test]
fn enlarged_1626_fixture_premises_follow_shared_scale_consensus() {
    for label in [60.0_f64, 61.22, 61.5] {
        let raw = label / SPAN;
        let snapped = snap_dimension_scale_ratio(raw).expect("finite positive ratio");
        assert!(
            (snapped - raw).abs() <= 1e-12,
            "{label}/{SPAN} = {raw} must stay unsnapped, got {snapped}"
        );
    }
    let (a, near, far) = (60.0 / SPAN, 61.22 / SPAN, 61.5 / SPAN);
    assert!((near - a) / near < DIMENSION_SCALE_CLUSTER_TOL);
    assert!((far - a) / far > DIMENSION_SCALE_CLUSTER_TOL);
    let grouped = cluster_scale_ratios(&[near, a]);
    assert_eq!(grouped.len(), 1, "60/61.22 must group: {grouped:?}");
    assert_eq!(grouped[0].1, 2);
    assert!((grouped[0].0 - a).abs() <= 1e-12, "{grouped:?}");
    let split = cluster_scale_ratios(&[far, a]);
    assert_eq!(split.len(), 2, "60/61.5 must stay apart: {split:?}");
    assert!((split[0].0 - a).abs() <= 1e-12, "tie goes to the smaller scale: {split:?}");
}

/// One closed frame with one 500-unit horizontal dimension per label, stacked so the
/// first label is the topmost dimension. All spans stay at 500 so each label's ratio is
/// `label / 500`.
fn write_enlarged_dxf(path: &std::path::Path, shown: &[&str]) {
    let mut doc = CadDocument::new();
    doc.header.insertion_units = 4; // millimeters
    let mut frame = LwPolyline::from_points(vec![
        Vector2::new(0.0, 0.0),
        Vector2::new(1000.0, 0.0),
        Vector2::new(1000.0, 700.0),
        Vector2::new(0.0, 700.0),
    ]);
    frame.close();
    doc.add_entity(EntityType::LwPolyline(frame)).unwrap();

    for (index, label) in shown.iter().enumerate() {
        let y = 100.0 + 120.0 * (shown.len() - 1 - index) as f64;
        let mut dim =
            DimensionLinear::horizontal(Vector3::new(100.0, y, 0.0), Vector3::new(600.0, y, 0.0));
        dim.definition_point = Vector3::new(100.0, y + 150.0, 0.0);
        dim.base.actual_measurement = SPAN;
        dim.base.text = (*label).to_string();
        doc.add_entity(EntityType::Dimension(Box::new(Dimension::Linear(dim))))
            .unwrap();
    }
    DxfWriter::new(&doc).write_to_file(path).unwrap();
}

#[test]
fn inspect_and_split_frames_preserve_enlarged_inferred_scale() {
    let ws = hermetic_tempdir();
    let cases: &[(&str, &[&str], f64)] = &[
        ("s05", &["0.5"], 0.001),
        ("s1", &["1"], 0.002),
        ("s15", &["1.5"], 0.003),
        ("s2", &["2"], 0.004),
        ("s25", &["2.5"], 0.005),
        ("s5", &["5"], 0.01),
        // With span 500, these labels bracket the inclusive 2.5% snap band around 0.01.
        ("below", &["4.874999"], 0.009749998),
        ("lower_edge", &["4.875"], 0.01),
        ("upper_edge", &["5.125"], 0.01),
        ("above", &["5.125001"], 0.010250002),
        // #1626 through the CLI, each in both dimension orders. The shared `cluster_scale_ratios`
        // sorts snapped votes ascending, groups with the symmetric `max(|a|, |b|)` denominator
        // and breaks vote ties by the smaller scale, so the order never changes the answer.
        // Premises checked in `enlarged_1626_fixture_premises_follow_shared_scale_consensus`.
        // 0.12 vs 0.12244: 0.00244 / 0.12244 = 0.0199 <= DIMENSION_SCALE_CLUSTER_TOL, grouped,
        // so 2 votes beat one 1:1.
        ("near", &["500", "60", "61.22"], 0.12),
        ("near_rev", &["500", "61.22", "60"], 0.12),
        // Grouped pair ties two 1:1 votes; the tie goes to the smaller scale.
        ("near_tie", &["500", "500", "60", "61.22"], 0.12),
        ("near_tie_rev", &["500", "500", "61.22", "60"], 0.12),
        // 0.12 vs 0.123: 0.003 / 0.123 = 0.0244 > DIMENSION_SCALE_CLUSTER_TOL, split, so two
        // 1:1 votes win.
        ("split", &["500", "500", "60", "61.5"], 1.0),
        ("split_rev", &["500", "500", "61.5", "60"], 1.0),
        // Three single votes tie; the smallest scale wins in either order.
        ("split_tie", &["500", "60", "61.5"], 0.12),
        ("split_tie_rev", &["500", "61.5", "60"], 0.12),
    ];
    for &(name, shown, expected) in cases {
        let dxf = ws.path().join(format!("{name}.dxf"));
        write_enlarged_dxf(&dxf, shown);
        let input = path_str(&dxf);
        let inspect = run_json(
            &["inspect", input, "--layout", "Model", "--json"],
            ws.path(),
            "inspect",
        )["inspect"]
            .clone();
        let got_inspect = inspect["frames"]["frames"][0]["inferred_scale"]
            .as_f64()
            .unwrap_or_else(|| panic!("{name} inspect missing inferred_scale: {}", inspect["frames"]));
        assert!(
            (got_inspect - expected).abs() <= 1e-12,
            "{name} inspect: expected {expected}, got {got_inspect}"
        );

        let sheets = ws.path().join(format!("sheets_{name}"));
        let _render = run_json(
            &[
                "render",
                input,
                "--layout",
                "Model",
                "--split-frames",
                "--max-px",
                "450",
                "-o",
                path_str(&sheets),
                "--json",
            ],
            ws.path(),
            "render split-frames",
        );
        let manifest: Value =
            serde_json::from_slice(&std::fs::read(sheets.join("frames.json")).expect("frames.json"))
                .expect("parse frames.json");
        let got_manifest = manifest["items"][0]["frame"]["inferred_scale"]
            .as_f64()
            .unwrap_or_else(|| panic!("{name} frames.json missing inferred_scale: {manifest}"));
        assert!(
            (got_manifest - expected).abs() <= 1e-12,
            "{name} frames.json: expected {expected}, got {got_manifest}"
        );
    }
}
