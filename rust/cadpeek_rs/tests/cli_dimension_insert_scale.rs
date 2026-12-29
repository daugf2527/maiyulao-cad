#![cfg(feature = "cli")]
//! INSERT length follows the local measurement axis of each dimension (#1075).
#[path = "support/bounded_cli.rs"]
mod bounded_cli;

use acadrust::{
    entities::{Dimension, DimensionAligned, DimensionLinear, Insert},
    tables::BlockRecord,
    CadDocument, DxfWriter, EntityType, Vector3,
};
use bounded_cli::{hermetic_tempdir, path_str, run_json};

#[test]
fn inspect_and_query_measure_dimensions_along_their_inserted_axes() {
    let ws = hermetic_tempdir();
    for (case, sx, sy) in [("wide", 2., 1.), ("tall", 1., 3.), ("uniform", 2., 2.)] {
        let mut doc = CadDocument::new();
        let mut block = BlockRecord::new("PART");
        block.handle = doc.allocate_handle();
        let owner = block.handle;
        doc.block_records.add(block).unwrap();

        let mut horizontal = DimensionLinear::horizontal(Vector3::ZERO, Vector3::new(100., 0., 0.));
        horizontal.definition_point = Vector3::new(100., 10., 0.);
        let mut vertical = DimensionLinear::vertical(Vector3::ZERO, Vector3::new(0., 80., 0.));
        vertical.definition_point = Vector3::new(-10., 80., 0.);
        let mut diagonal = DimensionAligned::new(Vector3::ZERO, Vector3::new(30., 40., 0.));
        diagonal.set_offset(5.);
        for dim in [
            Dimension::Linear(horizontal),
            Dimension::Linear(vertical),
            Dimension::Aligned(diagonal),
        ] {
            let mut entity = EntityType::Dimension(Box::new(dim));
            entity.common_mut().owner_handle = owner;
            doc.add_entity(entity).unwrap();
        }
        let insert = Insert::new("PART", Vector3::new(10., 20., 0.)).with_scale(sx, sy, 1.);
        doc.add_entity(EntityType::Insert(insert)).unwrap();
        let path = ws.path().join(format!("{case}.dxf"));
        DxfWriter::new(&doc).write_to_file(&path).unwrap();
        let input = path_str(&path);
        let inspect = run_json(&["inspect", input, "--json"], ws.path(), "inspect");
        let query = run_json(
            &["query", input, "--type", "DIMENSION", "--json"],
            ws.path(),
            "query",
        );

        let dims = inspect["inspect"]["dims"].as_array().unwrap();
        let rows = query["entities"].as_array().unwrap();
        assert_eq!(dims.len(), 3);
        assert_eq!(rows.len(), 3);
        for dim in dims {
            let row = rows
                .iter()
                .find(|r| r["handle_hex"] == dim["handle"])
                .unwrap();
            let expected = if dim["dim_type"] == "aligned" {
                (30. * sx).hypot(40. * sy)
            } else if dim["direction"][0] == 0.0 {
                80. * sy
            } else {
                100. * sx
            };
            for actual in [
                dim["measured_cad"].as_f64().unwrap(),
                row["length"].as_f64().unwrap(),
                dim["shown"].as_str().unwrap().parse::<f64>().unwrap(),
                row["text"].as_str().unwrap().parse::<f64>().unwrap(),
            ] {
                assert!(
                    (actual - expected).abs() < 1e-3,
                    "{case}: {actual} vs {expected}, {dim}"
                );
            }
        }
    }
}
