#![cfg(feature = "cli")]
//! INSERT length follows the local measurement axis of each dimension (#1075, #1080).
#[path = "support/bounded_cli.rs"]
mod bounded_cli;

use acadrust::{
    entities::{
        Dimension, DimensionAligned, DimensionDiameter, DimensionLinear, DimensionOrdinate,
        DimensionRadius, Insert,
    },
    tables::BlockRecord,
    CadDocument, DxfWriter, EntityType, Vector3,
};
use bounded_cli::{hermetic_tempdir, path_str, run_json};

#[test]
fn inspect_and_query_measure_dimensions_along_their_inserted_axes() {
    let ws = hermetic_tempdir();
    for (case, sx, sy) in [
        ("wide", 2., 1.),
        ("tall", 1., 3.),
        ("uniform", 2., 2.),
        ("mirror", -2., 1.),
        ("turn", -2., 2.),
    ] {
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
        let mut radius = DimensionRadius::new(Vector3::new(5., 7., 0.), Vector3::new(105., 7., 0.));
        radius.base.definition_point = radius.definition_point;
        let diameter = DimensionDiameter::new(Vector3::new(5., 7., 0.), Vector3::new(35., 47., 0.));
        let feature = Vector3::new(60., 45., 0.);
        let x = DimensionOrdinate::x_ordinate(feature, Vector3::new(75., 90., 0.));
        let y = DimensionOrdinate::y_ordinate(feature, Vector3::new(10., 35., 0.));
        for dim in [
            Dimension::Linear(horizontal),
            Dimension::Linear(vertical),
            Dimension::Aligned(diagonal),
            Dimension::Radius(radius),
            Dimension::Diameter(diameter),
            Dimension::Ordinate(x),
            Dimension::Ordinate(y),
        ] {
            let mut entity = EntityType::Dimension(Box::new(dim));
            entity.common_mut().owner_handle = owner;
            doc.add_entity(entity).unwrap();
        }
        let mut insert = Insert::new("PART", Vector3::new(10., 20., 0.)).with_scale(sx, sy, 1.);
        if case == "turn" {
            insert.rotation = std::f64::consts::PI;
        }
        doc.add_entity(EntityType::Insert(Box::new(insert))).unwrap();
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
        assert_eq!(dims.len(), 7);
        assert_eq!(rows.len(), 7);
        for dim in dims {
            let row = rows
                .iter()
                .find(|r| r["handle_hex"] == dim["handle"])
                .unwrap();
            let expected = match dim["dim_type"].as_str().unwrap() {
                "ordinate_x" => 60. * sx.abs(),
                "ordinate_y" => 45. * sy,
                "aligned" | "diameter" => (30. * sx).hypot(40. * sy),
                "radius" => 100. * sx.abs(),
                _ if dim["direction"][0] == 0.0 => 80. * sy,
                _ => 100. * sx.abs(),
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
