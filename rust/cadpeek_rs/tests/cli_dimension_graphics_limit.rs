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

/// One budget, one outcome: when the arrow array overruns the expansion budget, the
/// bounds and every renderer refuse the drawing instead of framing or drawing a prefix.
#[test]
fn dimension_expansion_budget_refuses_bounds_and_every_render_alike() {
    let dir = hermetic_tempdir();
    DxfWriter::new(&dimension_layers("ON", false))
        .write_to_file(dir.path().join("budget.dxf"))
        .expect("DXF");
    // The same dimension reached through an XREF: the renderer walks the XREF's own document.
    let mut host = CadDocument::new();
    let mut child = BlockRecord::new("CHILD");
    child.flags.is_xref = true;
    child.xref_path = "budget.dxf".into();
    host.block_records.add(child).expect("xref");
    host.add_entity(EntityType::Insert(Insert::new("CHILD", Vector3::new(20., 0., 0.))))
        .expect("xref insert");
    DxfWriter::new(&host)
        .write_to_file(dir.path().join("host.dxf"))
        .expect("host DXF");
    // The *D1 walk visits its LINE, the INSERT and two visible LINEs per array cell.
    for (cap, fits) in [("64", true), ("4", false)] {
        for dxf in ["budget.dxf", "host.dxf"] {
            let labels = dir.path().join(format!("labels-{cap}-{dxf}.json"));
            let labels_arg = labels.to_str().expect("labels path");
            for (case, extra) in [
                ("inspect", &[][..]),
                ("svg", &["-o", "out.svg"][..]),
                ("svg-window", &["-o", "window.svg", "--bbox", "-10,-10,2000,400"][..]),
                ("png", &["-o", "out.png"][..]),
                ("png-labels", &["-o", "labels.png", "--labels-json", labels_arg][..]),
                ("pdf", &["-o", "out.pdf"][..]),
            ] {
                let case = format!("{dxf} {case} cap {cap}");
                let verb = if case.contains("inspect") { "inspect" } else { "render" };
                let mut cmd = hermetic_cmd();
                cmd.current_dir(dir.path())
                    .env("MAIYULAO_CAD_MAX_EXPANDED", cap)
                    .arg(verb)
                    .arg(dir.path().join(dxf))
                    .args(extra)
                    .arg("--json");
                let output = cmd.output().expect(&case);
                if fits {
                    assert!(output.status.success(), "{case}: {output:?}");
                    continue;
                }
                assert!(!output.status.success(), "{case} drew or framed a prefix");
                let data: Value = serde_json::from_slice(&output.stdout).expect("error JSON");
                assert_eq!(data["error_code"], "RESOURCE_LIMIT", "{case}: {data}");
                let message = data["message"].as_str().unwrap_or_default();
                assert!(message.contains("DIMENSION"), "{case}: {message}");
            }
            if !fits {
                assert!(!labels.exists(), "{dxf} cap {cap}: labels of a refused drawing");
            }
        }
    }
}

fn tagged(in_dimension: bool, mode: i16) -> CadDocument {
    use acadrust::entities::AttributeEntity;
    let mut doc = drawing(1, false, true);
    doc.header.attribute_visibility = mode;
    let graphics = doc.block_records.get("*D1").expect("graphics").handle;
    let mut tag = BlockRecord::new("TAG");
    tag.handle = doc.allocate_handle();
    tag.block_entity_handle = doc.allocate_handle();
    tag.block_end_handle = doc.allocate_handle();
    let owner = tag.handle;
    doc.block_records.add(tag).expect("tag");
    let mut mark = Line::from_coords(0., 0., 0., 5., 5., 0.);
    mark.common.owner_handle = owner;
    doc.add_entity(EntityType::Line(mark)).expect("mark");
    let mut insert = Insert::new("TAG", Vector3::new(200., 0., 0.));
    insert.common.handle = doc.allocate_handle();
    if in_dimension {
        insert.common.owner_handle = graphics;
    }
    let mut note = AttributeEntity::new("NOTE".into(), "A LONG DIMENSION NOTE".into());
    note.common.handle = doc.allocate_handle();
    note.common.owner_handle = insert.common.handle;
    note.insertion_point = Vector3::new(200., 40., 0.);
    note.height = 20.;
    // Hidden by its flag: only `$ATTMODE` 2 shows it.
    note.flags.invisible = true;
    insert.attributes.push(note);
    insert.seqend_handle = Some(doc.allocate_handle());
    doc.add_entity(EntityType::Insert(insert)).expect("insert");
    doc
}

/// An ATTRIB inside dimension graphics is measured like the same ATTRIB on a placed
/// INSERT, and `$ATTMODE` decides in both places whether it frames the drawing.
#[test]
fn dimension_attributes_frame_like_placed_attributes_under_every_attmode() {
    let dir = hermetic_tempdir();
    for mode in 0..=2i16 {
        let mut extents = Vec::new();
        for in_dimension in [true, false] {
            let dxf = dir.path().join(format!("tag-{mode}-{in_dimension}.dxf"));
            DxfWriter::new(&tagged(in_dimension, mode))
                .write_to_file(&dxf)
                .expect("DXF");
            let inspect = hermetic_cmd()
                .arg("inspect")
                .arg(&dxf)
                .arg("--json")
                .output()
                .expect("inspect");
            assert!(inspect.status.success(), "{inspect:?}");
            let data: Value = serde_json::from_slice(&inspect.stdout).expect("inspect JSON");
            extents.push(data["inspect"]["extents_bbox"].clone());
        }
        assert_eq!(extents[0], extents[1], "ATTMODE {mode}");
        let xmax = extents[0]["xmax"].as_f64().expect("xmax");
        if mode == 2 {
            assert!(xmax > 300., "ATTMODE 2 must frame the note: {xmax}");
        } else {
            assert_eq!(xmax, 205., "ATTMODE {mode} framed a hidden note");
        }
    }
}
