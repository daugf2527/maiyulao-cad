#![cfg(feature = "cli")]
use acadrust::{CadDocument, DwgReader, DwgWriter, EntityType, LwPolyline, Vector2};
use serde_json::json;

fn edit(poly: LwPolyline, axis: &str, edge: f64, destination: f64) -> Result<LwPolyline, String> {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source.dwg");
    let out = dir.path().join("output.dwg");
    let mut doc = CadDocument::new();
    let h = doc.add_entity(EntityType::LwPolyline(poly)).unwrap();
    DwgWriter::write_to_file(&source, &doc).unwrap();
    let key = format!("{:X}", h.value());
    let version = _rust_core::scene_ir::drawing_snapshot_version(&source).unwrap();
    let result = _rust_core::drawing::edit(
        source.to_str().unwrap(),
        &json!({"snapshot_version":version, "expected_changes":{"modified":[key]},
          "operations":[{"op":"stretch_rect_edge","handle_hex":key,"axis":axis,
          "edge":edge,"destination":destination}]}),
        out.to_str().unwrap(),
    );
    assert_eq!(result.is_ok(), out.exists());
    let receipt = result?;
    assert_eq!(receipt["readback_verified"], true);
    let read = DwgReader::from_file(&out).unwrap().read().unwrap();
    let Some(EntityType::LwPolyline(p)) = read.get_entity(h) else {
        panic!("rectangle identity lost");
    };
    Ok(p.clone())
}

fn rectangle() -> LwPolyline {
    let mut p = LwPolyline::from_points(vec![
        Vector2::new(1., 2.),
        Vector2::new(1., 7.),
        Vector2::new(9., 7.),
        Vector2::new(9., 2.),
    ]);
    p.close();
    p
}

#[test]
fn stretch_preserves_identity_winding_and_opposite_side() {
    let mut p = edit(rectangle(), "x", 1., -3.).unwrap();
    assert!(p.is_closed);
    assert_eq!(
        p.vertices.iter().map(|v| v.location.x).collect::<Vec<_>>(),
        [-3., -3., 9., 9.]
    );
    p.vertices.reverse();
    let p = edit(p, "y", 7., 4.).unwrap();
    assert_eq!(
        p.vertices.iter().map(|v| v.location.y).collect::<Vec<_>>(),
        [2., 4., 4., 2.]
    );
}

#[test]
fn malformed_or_stale_edges_never_publish() {
    for (edge, to) in [(1., 1.), (2., 3.), (9., 1.), (9., 0.)] {
        assert!(edit(rectangle(), "x", edge, to).is_err());
    }
    for i in 0..4 {
        let mut p = rectangle();
        match i {
            0 => p.is_closed = false,
            1 => p.vertices[1].bulge = 1.,
            2 => p.vertices.swap(1, 2),
            _ => p.vertices[1].location.x = 2.,
        }
        assert!(edit(p, "x", 1., 3.).is_err());
    }
}
