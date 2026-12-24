#![cfg(feature = "cli")]

use acadrust::{
    entities::hatch::{BoundaryEdge, BoundaryPath, Hatch, HatchPattern, HatchPatternLine, PolylineEdge},
    xdata::{ExtendedDataRecord, XDataValue},
    CadDocument, DwgReader, DwgWriter, DxfReader, DxfWriter, EntityType, Vector2, Vector3,
};
use serde_json::{json, Value};
use std::path::Path;
use std::process::Command;

fn run_json(args: &[&str]) -> Value {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_maiyulao-cad"));
    for (key, _) in std::env::vars_os() {
        let name = key.to_string_lossy();
        if name.starts_with("CADPEEK_") || name.starts_with("MAIYULAO_") {
            cmd.env_remove(key);
        }
    }
    let out = cmd.args(args).output().expect("run CLI");
    assert!(
        out.status.success(),
        "CLI {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).expect("CLI JSON")
}

fn path_str(path: &Path) -> &str {
    path.to_str().expect("UTF-8 path")
}

#[test]
fn authored_pattern_lines_apply_scale_and_rotation_once() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join(".git")).unwrap();
    let drawing = dir.path().join("drawing.json");
    for (units, spacing) in [("mm", 79.375), ("in", 3.125)] {
        let spec = json!({"units":units, "entities":[
            {"type":"hatch", "points":[[0,0],[370,0],[370,370],[0,370]],
             "pattern":"ANSI31", "pattern_scale":25},
            {"type":"hatch", "points":[[400,0],[770,0],[770,370],[400,370]],
             "pattern":"USER", "pattern_scale":2, "pattern_angle":90,
             "pattern_lines":[{"angle_deg":0,"base":[2,3],"offset":[0,4],"dashes":[2,-1]}]}
        ]});
        std::fs::write(&drawing, spec.to_string()).unwrap();
        for ext in ["dwg", "dxf"] {
            let path = dir.path().join(format!("{units}.{ext}"));
            let result = run_json(&[
                "annotate", "--create", path_str(&drawing), "-o", path_str(&path), "--json",
            ]);
            assert_eq!(result["readback_verified"], true);
            let doc = if ext == "dwg" {
                DwgReader::from_file(&path).unwrap().read().unwrap()
            } else {
                DxfReader::from_file(&path).unwrap().read().unwrap()
            };
            let mut names = Vec::new();
            for entity in doc.entities() {
                let EntityType::Hatch(hatch) = entity else { continue };
                let line = &hatch.pattern.lines[0];
                names.push(hatch.pattern.name.as_str());
                let near = |a: f64, b: f64| {
                    assert!((a - b).abs() <= 64.0 * f64::EPSILON * b.abs().max(1.0),
                            "{path:?}: {a} != {b}");
                };
                if hatch.pattern.name == "ANSI31" {
                    near(hatch.pattern_scale, 25.0);
                    near(line.offset.x.hypot(line.offset.y), spacing);
                    near(line.angle, std::f64::consts::FRAC_PI_4);
                } else {
                    near(hatch.pattern_scale, 2.0);
                    near(line.angle, std::f64::consts::FRAC_PI_2);
                    near(line.base_point.x, -6.0);
                    near(line.base_point.y, 4.0);
                    near(line.offset.x, -8.0);
                    near(line.offset.y, 0.0);
                    assert_eq!(line.dash_lengths, [4.0, -2.0]);
                }
            }
            names.sort_unstable();
            assert_eq!(names, ["ANSI31", "USER"]);
        }
    }
}

fn query(path: &Path, args: &[&str]) -> Value {
    let mut command = vec![
        "query",
        path_str(path),
        "--layout",
        "Model",
        "--no-rotate",
        "--json",
    ];
    command.extend_from_slice(args);
    run_json(&command)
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

#[test]
fn authored_hatch_preserves_explicit_pattern_origin() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir(dir.path().join(".git")).expect("context discovery boundary");
    let hatch = |x: i32, origin: Option<[f64; 2]>| {
        let mut item = json!({
            "type": "hatch",
            "points": [[x, 0], [x + 35, 0], [x + 35, 30], [x, 30]],
            "pattern": "ANSI31",
            "pattern_scale": 2,
            "pattern_angle": 17
        });
        if let Some(origin) = origin {
            item["origin"] = json!(origin);
        }
        item
    };
    let origins = [Some([12.25, -3.5]), Some([0., 0.]), None];
    let entities: Vec<_> = origins
        .into_iter()
        .enumerate()
        .map(|(i, origin)| hatch(40 * i as i32, origin))
        .collect();
    let drawing = dir.path().join("drawing.json");
    std::fs::write(
        &drawing,
        json!({"units":"mm", "entities":entities}).to_string(),
    )
    .unwrap();
    for ext in ["dxf", "dwg"] {
        let output = dir.path().join(format!("created.{ext}"));
        let created = run_json(&[
            "annotate",
            "--create",
            path_str(&drawing),
            "-o",
            path_str(&output),
            "--json",
        ]);
        assert_eq!(created["readback_verified"], true);
        let check = |path: &Path, handle: &str, origin: Option<[f64; 2]>| {
            let matches = query(path, &["--source", handle]);
            let exact = matches["entities"][0]["source_ref"]
                .as_str()
                .expect("exact source");
            let result = query(path, &["--source", exact]);
            let definition = &result["definition"];
            assert_eq!(definition["presentation"]["pattern_name"], "ANSI31");
            assert_eq!(definition["presentation"]["pattern_scale"], json!(2.0));
            assert_eq!(
                definition["pattern_lines"][0]["base_point"],
                json!(origin.unwrap_or_default())
            );
            assert_eq!(
                definition.get("pattern_origin_ocs"),
                Some(&json!(origin)),
                "{path:?} HATCH {handle}"
            );
        };
        for (entity, origin) in created["entities"].as_array().unwrap().iter().zip(origins) {
            check(&output, entity["handle_hex"].as_str().unwrap(), origin);
        }

        let mut added = hatch(120, Some([9., 3.5]));
        added["op"] = json!("add");
        let edit = dir.path().join("edit.json");
        std::fs::write(
            &edit,
            json!({
                "snapshot_version":created["snapshot_version"], "operations":[added]
            })
            .to_string(),
        )
        .unwrap();
        let edited = dir.path().join(format!("edited.{ext}"));
        let result = run_json(&[
            "annotate",
            path_str(&output),
            "--edit",
            path_str(&edit),
            "-o",
            path_str(&edited),
            "--json",
        ]);
        assert_eq!(result["readback_verified"], true);
        let handle = result["changes"][0]["handle_hex"].as_str().unwrap();
        check(&edited, handle, Some([9., 3.5]));
    }
}

#[test]
fn edited_hatch_uses_measurement_independently_of_insertion_units() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::create_dir(root.join(".git")).unwrap();
    for (units, measurement, expected) in [(0, 0, 0.125), (1, 1, 3.175)] {
        let mut doc = CadDocument::with_version(acadrust::DxfVersion::AC1027);
        doc.header.insertion_units = units;
        doc.header.measurement = measurement;
        DwgWriter::write_to_file(root.join("base.dwg"), &doc).unwrap();
        let out = format!("saved-{measurement}.dwg");
        let script = format!(r#"const d=cad.open("base.dwg").beginEdit();
            d.hatch([[0,0],[10,0],[10,10],[0,10]],{{pattern:"ANSI31",scale:1}});
            return d.commit("{out}",{{allow_lossy:false}});"#);
        std::fs::write(root.join("edit.js"), script).unwrap();
        let result = run_json(&[
            "eval", "--workspace", path_str(root), "--file", path_str(&root.join("edit.js")), "--json",
        ]);
        assert_eq!(result["result"]["readback_verified"], true);
        let saved = DwgReader::from_file(root.join(out)).unwrap().read().unwrap();
        let offsets: Vec<_> = saved.entities().filter_map(|e| match e {
            EntityType::Hatch(h) => Some(h.pattern.lines[0].offset),
            _ => None,
        }).collect();
        assert_eq!(offsets.len(), 1);
        assert!((offsets[0].x.hypot(offsets[0].y) - expected).abs() <= 64.0 * f64::EPSILON);
    }
}
