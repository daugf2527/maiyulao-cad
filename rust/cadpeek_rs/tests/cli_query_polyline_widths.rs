#![cfg(feature = "cli")]

use acadrust::{
    entities::{polyline::Vertex2D, Polyline2D},
    types::Vector3,
    CadDocument, DwgReader, DwgWriter, EntityType,
};
use serde_json::{json, Value};
use std::process::Command;

#[test]
fn classic_dwg_widths_use_stored_segment_endpoints() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir(dir.path().join(".git")).expect("context discovery boundary");
    let path = dir.path().join("classic-widths.dwg");
    let mut doc = CadDocument::new();

    let cases = [
        // The last vertex of each open polyline has no outgoing segment.
        ([[0., 0.], [70., 70.], [90., 90.]], None),
        ([[0., 0.], [0., 0.], [90., 90.]], Some(0.)),
        ([[0., 70.], [70., 70.], [90., 90.]], None),
        ([[42., 42.], [42., 42.], [90., 90.]], Some(42.)),
    ];
    let handles: Vec<_> = cases
        .iter()
        .enumerate()
        .map(|(row, (widths, _))| {
            let mut polyline = Polyline2D::new();
            polyline.start_width = 70.;
            polyline.end_width = 70.;
            for (index, &[start, end]) in widths.iter().enumerate() {
                let mut vertex = Vertex2D::new(Vector3::new(10. * index as f64, row as f64, 0.));
                vertex.start_width = start;
                vertex.end_width = end;
                polyline.vertices.push(vertex);
            }
            doc.add_entity(EntityType::Polyline2D(Box::new(polyline)))
                .expect("insert classic polyline")
        })
        .collect();
    DwgWriter::write_to_file(&path, &doc).expect("write fixture");

    // Upstream acadrust (7d58b0df) clears parent default widths to 0 on read
    // whenever any vertex specifies its own width (matching the DXF reader),
    // while keeping each vertex's stored width endpoints verbatim.
    let decoded = DwgReader::from_file(&path)
        .expect("open fixture")
        .read_with_stats()
        .expect("decode fixture")
        .document;
    for (&handle, (widths, _)) in handles.iter().zip(&cases) {
        let Some(EntityType::Polyline2D(polyline)) = decoded.get_entity(handle) else {
            panic!("missing classic polyline {handle}");
        };
        assert_eq!([polyline.start_width, polyline.end_width], [0., 0.]);
        let decoded_widths: Vec<_> = polyline
            .vertices
            .iter()
            .map(|v| [v.start_width, v.end_width])
            .collect();
        assert_eq!(decoded_widths, widths);
    }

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
        .args(["--layout", "Model", "--layer", "0", "--no-rotate", "--json"])
        .output()
        .expect("run query");
    assert!(
        out.status.success(),
        "query failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let result: Value = serde_json::from_slice(&out.stdout).expect("query JSON");
    let rows = result["entities"].as_array().expect("query entities");
    assert_eq!(rows.len(), handles.len());
    for (&handle, (widths, width)) in handles.iter().zip(&cases) {
        let row = rows
            .iter()
            .find(|row| row["handle"].as_u64() == Some(handle.value()))
            .expect("query row for classic polyline");
        assert_eq!(row.get("const_width"), Some(&json!(width)), "{widths:?}");
        assert_eq!(row["has_varying_width"], width.is_none(), "{widths:?}");
        assert_eq!(row["width_space"], "source_entity");
        assert!(row.get("width_unavailable_reason").is_none());
    }
}
