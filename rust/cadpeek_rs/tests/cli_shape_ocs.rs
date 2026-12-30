#![cfg(feature = "cli")]
//! SHAPE bbox / query must follow the OCS arbitrary-axis basis (#1123).
use acadrust::{
    entities::Shape,
    types::Vector3,
    CadDocument, DxfWriter, EntityType,
};

#[path = "support/bounded_cli.rs"]
mod bounded_cli;
use bounded_cli::{hermetic_tempdir, path_str, run_json};

fn write_doc(dir: &std::path::Path, normal: Vector3, name: &str) -> std::path::PathBuf {
    let dxf = dir.join(format!("{name}.dxf"));
    let mut doc = CadDocument::new();
    let mut shape = Shape::new();
    shape.insertion_point = Vector3::new(100.0, 40.0, 0.0);
    shape.size = 10.0;
    shape.relative_x_scale = 1.0;
    shape.shape_name = "TEST".into();
    shape.normal = normal;
    doc.add_entity(EntityType::Shape(Box::new(shape))).unwrap();
    DxfWriter::new(&doc).write_to_file(&dxf).unwrap();
    dxf
}

#[test]
fn shape_query_and_inspect_bbox_follow_ocs_normal() {
    let tmp = hermetic_tempdir();
    let dir = tmp.path();
    let ocs = cad_kernel::transform::Mat4::from_ocs_arbitrary_axis(Vector3::new(0.6, 0.0, 0.8));
    let tilted_anchor = ocs.transform_point(Vector3::new(100.0, 40.0, 0.0));
    for (name, normal, expected) in [
        ("pos_z", Vector3::new(0.0, 0.0, 1.0), [100.0, 40.0]),
        ("neg_z", Vector3::new(0.0, 0.0, -1.0), [-100.0, 40.0]),
        ("tilt", Vector3::new(0.6, 0.0, 0.8), [tilted_anchor.x, tilted_anchor.y]),
    ] {
        let dxf = write_doc(dir, normal, name);
        let q = run_json(&["query", path_str(&dxf), "--json"], dir, &format!("q_{name}"));
        let e = &q["entities"][0];
        let bbox: [f64; 4] = std::array::from_fn(|i| e["bbox"][i].as_f64().unwrap());
        assert!(
            bbox[0] <= expected[0] && bbox[2] >= expected[0]
                && bbox[1] <= expected[1] && bbox[3] >= expected[1],
            "{name}: query bbox {bbox:?} must contain OCS anchor {expected:?}"
        );
        let ins = run_json(&["inspect", path_str(&dxf), "--json"], dir, &format!("i_{name}"));
        let ins = ins.get("inspect").unwrap_or(&ins);
        let b = &ins["bbox"];
        assert!(
            b["xmin"].as_f64().unwrap() <= expected[0] && b["xmax"].as_f64().unwrap() >= expected[0]
                && b["ymin"].as_f64().unwrap() <= expected[1] && b["ymax"].as_f64().unwrap() >= expected[1],
            "{name}: inspect bbox {b} must contain OCS anchor {expected:?}"
        );
    }
}
