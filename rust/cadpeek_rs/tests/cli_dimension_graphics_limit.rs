#![cfg(feature = "cli")]
//! A truncated dimension must not pass spatial filtering as a complete one.

use acadrust::{
    entities::{Dimension, DimensionLinear, Insert, Line},
    tables::BlockRecord,
    CadDocument, DxfWriter, EntityType, Vector3,
};
use serde_json::Value;

pub mod support;
use support::{hermetic_cmd, hermetic_tempdir};

fn drawing(children: usize, nested: bool, referenced: bool) -> CadDocument {
    let mut doc = CadDocument::new();
    let mut block = |name: &str| {
        let mut br = BlockRecord::new(name);
        br.handle = doc.allocate_handle();
        br.block_entity_handle = doc.allocate_handle();
        br.block_end_handle = doc.allocate_handle();
        br.flags.anonymous = name.starts_with('*');
        let owner = br.handle;
        doc.block_records.add(br).unwrap();
        owner
    };
    let graphics = block("*D1");
    let parent = nested.then(|| block("PARENT"));
    for i in 0..children {
        let y = i as f64 / 100.;
        let mut line = if i + 1 == children {
            Line::from_coords(120., 25., 0., 130., 25., 0.)
        } else {
            Line::from_coords(0., y, 0., 10., y, 0.)
        };
        line.common.owner_handle = graphics;
        doc.add_entity(EntityType::Line(line)).unwrap();
    }
    let mut dim = DimensionLinear::horizontal(Vector3::ZERO, Vector3::new(10., 0., 0.));
    dim.base.block_name = "*D1".into();
    let mut entity = EntityType::Dimension(Box::new(Dimension::Linear(dim)));
    if let Some(owner) = parent {
        entity.common_mut().owner_handle = owner;
    }
    doc.add_entity(entity).unwrap();
    if nested && referenced {
        doc.add_entity(EntityType::Insert(Box::new(Insert::new("PARENT", Vector3::ZERO))))
            .unwrap();
    }
    doc.add_entity(EntityType::Line(Line::from_coords(0., 0., 0., 1., 1., 0.)))
        .unwrap();
    doc
}

#[test]
fn dimension_child_budget_precedes_the_window_filter_and_inspect_extents() {
    let dir = hermetic_tempdir();
    for (children, nested, referenced) in [
        (256, false, true),
        (257, true, false),
        (257, false, true),
        (257, true, true),
    ] {
        let case = format!("children-{children}-nested-{nested}-used-{referenced}");
        let path = dir.path().join(format!("{case}.dxf"));
        DxfWriter::new(&drawing(children, nested, referenced))
            .write_to_file(&path)
            .unwrap();
        for verb in ["query", "inspect"] {
            let mut cmd = hermetic_cmd();
            cmd.arg(verb).arg(&path).arg("--json");
            if verb == "query" {
                cmd.args([
                    "--no-rotate",
                    "--type",
                    "DIMENSION",
                    "--include-points",
                    "--bbox",
                    "124,24,126,26",
                ]);
            }
            let output = cmd.output().unwrap();
            let data: Value = serde_json::from_slice(&output.stdout).unwrap();
            if referenced && children > 256 {
                assert!(
                    !output.status.success(),
                    "{verb} {case} returned partial results"
                );
                assert_eq!(data["error_code"], "RESOURCE_LIMIT", "{verb} {case}");
                assert!(data["message"].as_str().unwrap().contains("DIMENSION"));
                continue;
            }
            assert!(output.status.success(), "{verb} {case}");
            if verb == "query" {
                let rows = data["entities"].as_array().unwrap();
                assert_eq!(rows.len(), usize::from(referenced), "{case}");
                if referenced {
                    assert_eq!(
                        rows[0]["dimension"]["graphics"]["lines"]
                            .as_array()
                            .unwrap()
                            .len(),
                        children
                    );
                }
            } else {
                assert_eq!(
                    data["inspect"]["extents_bbox"]["xmax"],
                    if referenced { 130.0 } else { 1.0 }
                );
            }
        }
    }
}
