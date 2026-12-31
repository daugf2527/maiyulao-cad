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
        doc.add_entity(EntityType::Insert(Insert::new("PARENT", Vector3::ZERO)))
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

fn dimension_layers(layer: &str, flattened: bool) -> CadDocument {
    use acadrust::tables::Layer;
    let mut doc = drawing(1, false, true);
    for name in ["ON", "OFF", "FROZEN"] {
        let mut entry = Layer::new(name);
        entry.flags.off = name == "OFF";
        entry.flags.frozen = name == "FROZEN";
        doc.layers.add(entry).expect("layer");
    }
    let graphics = doc.block_records.get("*D1").expect("graphics").handle;
    let mut symbols = BlockRecord::new("ARROW");
    symbols.handle = doc.allocate_handle();
    symbols.block_entity_handle = doc.allocate_handle();
    symbols.block_end_handle = doc.allocate_handle();
    let owner = symbols.handle;
    doc.block_records.add(symbols).expect("symbol");
    for (name, x, y) in [("ON", 300., 50.), ("0", 950., 100.), ("OFF", 2000., 200.)] {
        if flattened && !(name == "ON" && layer != "FROZEN" || name == "0" && layer == "ON") {
            continue;
        }
        let offsets: &[f64] = if flattened { &[10., 410.] } else { &[0.] };
        for &offset in offsets {
            let mut line = Line::from_coords(offset, 0., 0., x + offset, y, 0.);
            line.common.owner_handle = if flattened { graphics } else { owner };
            line.common.layer = name.to_owned();
            doc.add_entity(EntityType::Line(line)).expect("line");
        }
    }
    if !flattened {
        let mut insert = Insert::new("ARROW", Vector3::new(10., 0., 0.));
        insert.column_count = 2;
        insert.column_spacing = 400.;
        insert.common.owner_handle = graphics;
        insert.common.layer = layer.to_owned();
        doc.add_entity(EntityType::Insert(insert)).expect("insert");
    }
    doc
}

fn rendered_dimension(dir: &std::path::Path, layer: &str, flat: bool) -> (Value, Vec<String>) {
    let dxf = dir.join(format!("{layer}-{flat}.dxf"));
    let svg = dxf.with_extension("svg");
    DxfWriter::new(&dimension_layers(layer, flat))
        .write_to_file(&dxf)
        .expect("DXF");
    let inspect = hermetic_cmd()
        .arg("inspect")
        .arg(&dxf)
        .arg("--json")
        .output()
        .expect("inspect");
    assert!(inspect.status.success(), "{:?}", inspect);
    let data: Value = serde_json::from_slice(&inspect.stdout).expect("inspect JSON");
    let render = hermetic_cmd()
        .arg("render")
        .arg(&dxf)
        .arg("-o")
        .arg(&svg)
        .arg("--json")
        .output()
        .expect("SVG render");
    assert!(render.status.success(), "{:?}", render);
    let report: Value = serde_json::from_slice(&render.stdout).expect("render JSON");
    let bbox = &data["inspect"]["bbox"];
    let frame = ["xmin", "ymin", "xmax", "ymax"].map(|field| &bbox[field]);
    assert_eq!(report["bbox"], serde_json::json!(frame));
    let svg_text = std::fs::read_to_string(svg).expect("SVG");
    let mut strokes: Vec<_> = svg_text
        .split(" d=\"")
        .skip(1)
        .filter_map(|attr| attr.split('"').next())
        .flat_map(|d| {
            d.split('M')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        })
        .collect();
    strokes.sort();
    assert!(!strokes.is_empty());
    (data["inspect"]["extents_bbox"].clone(), strokes)
}

#[test]
fn dimension_symbols_follow_insert_layer_rules_in_both_bounds_and_strokes() {
    let dir = hermetic_tempdir();
    for (layer, expected_end) in [("OFF", 710.), ("FROZEN", 130.), ("ON", 1360.)] {
        let expected = rendered_dimension(dir.path(), layer, true);
        assert_eq!(expected.0["xmax"], expected_end, "{layer} control");
        let actual = rendered_dimension(dir.path(), layer, false);
        assert_eq!(actual, expected, "{layer}");
    }
}
