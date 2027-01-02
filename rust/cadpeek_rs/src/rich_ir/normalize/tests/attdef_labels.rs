//! #1286: `text_only` (labels-json) must keep the same ATTDEF labels as a full render.
use super::*;
use acadrust::entities::{AttributeDefinition, Insert, Line};
use acadrust::tables::BlockRecord;

fn attdef(tag: &str, value: &str, at: (f64, f64), constant: bool, invisible: bool) -> AttributeDefinition {
    let mut def = AttributeDefinition::new(tag.into(), tag.into(), value.into())
        .with_position(Vector3::new(at.0, at.1, 0.0))
        .with_height(2.5);
    def.flags.constant = constant;
    def.flags.invisible = invisible;
    def
}

/// Block `EQ` holds a line, a constant ATTDEF, a variable ATTDEF and an invisible constant
/// ATTDEF; model space holds an INSERT of it, a visible and an invisible ATTDEF, and a line.
fn drawing() -> CadDocument {
    let mut doc = CadDocument::new();
    let mut block = BlockRecord::new("EQ");
    block.handle = doc.allocate_handle();
    let owner = block.handle;
    doc.block_records.add(block).expect("block");
    let mut inner_line = Line::from_coords(0.0, 0.0, 0.0, 20.0, 0.0, 0.0);
    inner_line.common.owner_handle = owner;
    doc.add_entity(EntityType::Line(inner_line)).expect("add entity");
    for def in [
        attdef("NAME", "P-101", (1.0, 1.0), true, false),
        attdef("VAR", "VARDEF", (1.0, 5.0), false, false),
        attdef("HID", "HIDDEN", (1.0, 9.0), true, true),
    ] {
        let mut def = def;
        def.common.owner_handle = owner;
        doc.add_entity(EntityType::AttributeDefinition(Box::new(def))).expect("add entity");
    }
    doc.add_entity(EntityType::Insert(Box::new(Insert::new("EQ", Vector3::new(100.0, 50.0, 0.0)))))
        .expect("add entity");
    doc.add_entity(EntityType::AttributeDefinition(Box::new(attdef("TOPTAG", "TOPVAL", (0.0, 30.0), false, false))))
        .expect("add entity");
    doc.add_entity(EntityType::AttributeDefinition(Box::new(attdef("TOPHID", "TOPHIDDEN", (0.0, 40.0), false, true))))
        .expect("add entity");
    doc.add_entity(EntityType::Line(Line::from_coords(0.0, 0.0, 0.0, 150.0, 80.0, 0.0)))
        .expect("add entity");
    doc
}

fn build(doc: &CadDocument, text_only: bool) -> RichSceneIR {
    let path = Path::new("attdef_1286.dxf");
    let prepared = PreparedLayout::prepare(doc, path, "Model", false, true).expect("prepare");
    let opts = RichBuildOptions { px_per_unit: 10.0, text_only, ..RichBuildOptions::default() };
    build_rich_scene_ir_prepared(doc, path, &prepared, &opts)
}

fn labels(ir: &RichSceneIR) -> Vec<(&'static str, String, [f64; 2])> {
    let mut out: Vec<_> = ir
        .primitives
        .iter()
        .filter_map(|p| match p {
            RichPrimitive::PositionedText(t) if t.is_label => Some((t.etype, t.text.clone(), t.anchor_world)),
            _ => None,
        })
        .collect();
    out.sort_by(|a, b| a.1.cmp(&b.1));
    out
}

fn strokes(ir: &RichSceneIR) -> usize {
    ir.primitives.iter().filter(|p| matches!(p, RichPrimitive::StrokePolyline { .. })).count()
}

#[test]
fn text_only_keeps_constant_block_attdef_and_visible_top_level_attdef_1286() {
    let doc = drawing();
    let full = build(&doc, false);
    let text = build(&doc, true);

    // Same label set, same anchors, whether or not geometry is built.
    assert_eq!(labels(&text), labels(&full));

    let got = labels(&text);
    let find = |s: &str| got.iter().find(|(_, t, _)| t == s);
    let (etype, _, anchor) = find("P-101").expect("constant ATTDEF inside the INSERT is a label");
    assert_eq!(*etype, "ATTDEF");
    assert!((anchor[0] - 101.0).abs() < 1e-9 && (anchor[1] - 51.0).abs() < 1e-9, "{anchor:?}");
    let (etype, _, anchor) = find("TOPVAL").expect("visible top-level ATTDEF is a label");
    assert_eq!(*etype, "ATTDEF");
    assert!((anchor[0]).abs() < 1e-9 && (anchor[1] - 30.0).abs() < 1e-9, "{anchor:?}");

    // A variable ATTDEF inside a block is a template (AutoCAD draws its ATTRIB instead),
    // and invisible ATTDEFs never draw, in either mode.
    for absent in ["VARDEF", "VAR", "HIDDEN", "HID", "TOPHIDDEN", "TOPHID"] {
        assert!(find(absent).is_none(), "{absent} must not be a label: {got:?}");
    }

    // Lines are still skipped in text-only mode, and drawn otherwise.
    assert!(strokes(&full) > 0);
    assert_eq!(strokes(&text), 0);
}

#[test]
fn every_entity_routed_to_the_text_emitter_passes_the_text_only_filter_1286() {
    let def = AttributeDefinition::new("T".into(), "T".into(), "V".into());
    let att = AttributeEntity::from_definition(&def, Some("V".into()));
    for e in [
        EntityType::Text(Box::new(acadrust::entities::Text::new())),
        EntityType::AttributeEntity(Box::new(att)),
        EntityType::AttributeDefinition(Box::new(def)),
    ] {
        assert!(can_emit_text(&e), "{}", crate::dxftype_name(&e));
    }
    assert!(!can_emit_text(&EntityType::Line(Line::from_coords(0.0, 0.0, 0.0, 1.0, 0.0, 0.0))));
}
