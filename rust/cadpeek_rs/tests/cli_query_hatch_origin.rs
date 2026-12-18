#![cfg(feature = "cli")]

use acadrust::{
    entities::hatch::{BoundaryEdge, BoundaryPath, Hatch, HatchPattern, HatchPatternLine, PolylineEdge},
    xdata::{ExtendedDataRecord, XDataValue},
    CadDocument, DwgWriter, DxfWriter, EntityType, Vector2, Vector3,
};
use serde_json::{json, Value};
use std::path::Path;
use std::process::Command;

fn query(path: &Path, args: &[&str]) -> Value {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_maiyulao-cad"));
    for (key, _) in std::env::vars_os() {
        let name = key.to_string_lossy();
        if name.starts_with("CADPEEK_") || name.starts_with("MAIYULAO_") {
            cmd.env_remove(key);
        }
    }
    let out = cmd
        .arg("query")
        .arg(path)
        .args(["--layout", "Model", "--no-rotate", "--json"])
        .args(args)
        .output()
        .expect("run query");
    assert!(
        out.status.success(),
        "query {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).expect("query JSON")
}

#[test]
fn exact_hatch_source_reports_only_stored_pattern_origin() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir(dir.path().join(".git")).expect("context discovery boundary");

    let mut doc = CadDocument::new();
    let cases = [Some([12.25, -3.5]), Some([0., 0.]), None, None];
    let mut handles = Vec::new();
    for (i, origin) in cases.into_iter().enumerate() {
        let mut pattern = HatchPattern::new("ANSI31");
        pattern.add_line(HatchPatternLine {
            angle: std::f64::consts::FRAC_PI_4,
            base_point: Vector2::new(7., 8.),
            offset: Vector2::new(-2., 2.),
            dash_lengths: vec![],
        });
        let mut hatch = Hatch::with_pattern(pattern);
        let x = 20. * i as f64;
        let mut boundary = BoundaryPath::external();
        boundary.add_edge(BoundaryEdge::Polyline(PolylineEdge::new(
            [[x, 0.], [x + 10., 0.], [x + 10., 10.], [x, 10.]]
                .map(|[x, y]| Vector2::new(x, y))
                .to_vec(),
            true,
        )));
        hatch.add_path(boundary);
        if let Some([x, y]) = origin {
            assert!(hatch.record_pattern_origin(Vector2::new(x, y)));
        } else if i == 3 {
            // An unrelated nested ACAD point is not a pattern origin.
            let mut record = ExtendedDataRecord::new("ACAD");
            record.values.extend([
                XDataValue::ControlString("{".into()),
                XDataValue::Point3D(Vector3::new(100., 200., 0.)),
                XDataValue::ControlString("}".into()),
            ]);
            hatch.common.extended_data.upsert_record(record);
        }
        let handle = doc.add_entity(EntityType::Hatch(Box::new(hatch))).expect("add HATCH");
        handles.push(format!("{:X}", handle.value()));
    }

    let dxf = dir.path().join("origins.dxf");
    let dwg = dir.path().join("origins.dwg");
    DxfWriter::new(&doc).write_to_file(&dxf).expect("write fixture DXF");
    DwgWriter::write_to_file(&dwg, &doc).expect("write fixture DWG");
    for path in [&dxf, &dwg] {
        let ordinary = query(path, &["--type", "HATCH", "--include-points"]);
        let rows = ordinary["entities"].as_array().expect("query entities");
        assert_eq!(rows.len(), cases.len());
        assert!(rows.iter().all(|row| row.get("pattern_origin_ocs").is_none()));

        for (handle, expected) in handles.iter().zip(cases) {
            let hits = query(path, &["--source", handle]);
            let rows = hits["entities"].as_array().expect("lookup entities");
            assert_eq!(rows.len(), 1);
            let source = rows[0]["source_ref"].as_str().expect("exact source ref");
            let report = query(path, &["--source", source]);
            let definition = &report["definition"];
            assert_eq!(definition["scope"], "decoded_entity_before_placement");
            assert_eq!(definition["presentation"]["pattern_name"], "ANSI31");
            assert_eq!(definition["pattern_lines"][0]["base_point"], json!([7., 8.]));
            assert_eq!(
                definition.get("pattern_origin_ocs"),
                Some(&json!(expected)),
                "{path:?}, HATCH {handle}: {definition}"
            );
        }
    }
}
