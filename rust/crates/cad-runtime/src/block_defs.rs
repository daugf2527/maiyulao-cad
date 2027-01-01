//! Strongly-typed referenced block definition extraction (`block_defs.rs`).
//!
//! Exports structured block definitions (`base_point`, `ATTDEF` templates, and
//! local-space entities) referenced by `query --instances --include-blocks` in
//! dependency post-order (child blocks before parent blocks) for lossless
//! block-level rebuild without exploding `INSERT`s into loose geometry.

use std::collections::{BTreeMap, HashSet};

use acadrust::{CadDocument, EntityType};
use serde::Serialize;

/// Strongly-typed `ATTDEF` template exported inside a [`BlockDefinitionOut`].
#[derive(Debug, Clone, Serialize)]
pub struct BlockAttdefOut {
    pub handle_hex: String,
    pub layer: String,
    pub tag: String,
    pub prompt: String,
    #[serde(rename = "default")]
    pub default_value: String,
    pub at: [f64; 2],
    pub height: f64,
    pub rotation_deg: f64,
    pub invisible: bool,
}

/// Strongly-typed local-space entity inside a [`BlockDefinitionOut`].
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum BlockEntityOut {
    Line {
        handle_hex: String,
        layer: String,
        from: [f64; 2],
        to: [f64; 2],
    },
    Polyline {
        handle_hex: String,
        layer: String,
        points: Vec<[f64; 2]>,
        closed: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        bulges: Option<Vec<f64>>,
    },
    Circle {
        handle_hex: String,
        layer: String,
        center: [f64; 2],
        radius: f64,
    },
    Arc {
        handle_hex: String,
        layer: String,
        center: [f64; 2],
        radius: f64,
        start_deg: f64,
        end_deg: f64,
    },
    Point {
        handle_hex: String,
        layer: String,
        at: [f64; 2],
    },
    Text {
        handle_hex: String,
        layer: String,
        at: [f64; 2],
        value: String,
        height: f64,
        rotation_deg: f64,
    },
    Mtext {
        handle_hex: String,
        layer: String,
        at: [f64; 2],
        value: String,
        height: f64,
        width: f64,
        rotation_deg: f64,
    },
    Ellipse {
        handle_hex: String,
        layer: String,
        center: [f64; 2],
        major_axis: [f64; 2],
        ratio: f64,
    },
    Spline {
        handle_hex: String,
        layer: String,
        degree: i32,
        control_points: Vec<[f64; 2]>,
    },
    Wipeout {
        handle_hex: String,
        layer: String,
        points: Vec<[f64; 2]>,
    },
    Insert {
        handle_hex: String,
        layer: String,
        block: String,
        at: [f64; 2],
        rotation_deg: f64,
        scale_x: f64,
        scale_y: f64,
        /// Tag to value; a repeated tag keeps its first ATTRIB ([`cad_kernel::fold_insert_attribs`]).
        attributes: BTreeMap<String, String>,
        /// Every ATTRIB in order with its handle, present only when a tag repeats.
        #[serde(skip_serializing_if = "Vec::is_empty")]
        attrib_entries: Vec<cad_kernel::AttribEntry>,
    },
}

/// Strongly-typed block definition exported alongside `query --instances --include-blocks`.
#[derive(Debug, Clone, Serialize)]
pub struct BlockDefinitionOut {
    pub name: String,
    pub handle: u64,
    pub handle_hex: String,
    pub base_point: [f64; 2],
    pub is_anonymous: bool,
    pub is_dynamic_block: bool,
    pub entity_count: usize,
    pub attdefs: Vec<BlockAttdefOut>,
    pub entities: Vec<BlockEntityOut>,
    pub skipped_entity_types: Vec<String>,
}

/// Export structured block definitions (`base_point`, `ATTDEF` templates, local-space entities)
/// referenced by `query --instances` in dependency post-order (child blocks before parents).
pub fn extract_referenced_block_definitions(
    doc: &CadDocument,
    referenced_names: &[String],
) -> Vec<BlockDefinitionOut> {
    extract_with_index(doc, referenced_names, &cad_kernel::DynamicBlockIndex::default())
}

/// [`extract_referenced_block_definitions`] deciding every record's
/// `is_dynamic_block` through the one `index` of `doc`: most records carry no
/// extension dictionary, and without a shared index each would walk every object.
fn extract_with_index(
    doc: &CadDocument,
    referenced_names: &[String],
    index: &cad_kernel::DynamicBlockIndex,
) -> Vec<BlockDefinitionOut> {
    let mut visited: HashSet<String> = HashSet::new();
    let mut stack: Vec<String> = Vec::with_capacity(cad_kernel::MAX_BLOCK_DEPTH + 1);
    let mut out: Vec<BlockDefinitionOut> = Vec::new();
    for raw_name in referenced_names {
        collect_block_def_postorder(doc, index, raw_name, 0, &mut visited, &mut stack, &mut out);
    }
    out
}

fn collect_block_def_postorder(
    doc: &CadDocument,
    index: &cad_kernel::DynamicBlockIndex,
    raw_name: &str,
    depth: usize,
    visited: &mut HashSet<String>,
    stack: &mut Vec<String>,
    out: &mut Vec<BlockDefinitionOut>,
) {
    if cad_kernel::check_block_expand(depth, raw_name, stack)
        != cad_kernel::BlockExpandGuard::Allow
    {
        return;
    }
    let Some(br) = cad_kernel::expander::resolve_block_record(doc, raw_name) else {
        return;
    };
    let upper = br.name.to_ascii_uppercase();
    if upper == "*MODEL_SPACE"
        || upper.starts_with("*PAPER_SPACE")
        || visited.contains(&upper)
    {
        return;
    }
    stack.push(br.name.clone());

    // Recurse into nested INSERTs first so child definitions precede parents in `blocks[]`.
    for &h in &br.entity_handles {
        if let Some(ent) = doc.get_entity(h) {
            if let Some(ins) = cad_kernel::expander::as_insert(ent) {
                collect_block_def_postorder(
                    doc,
                    index,
                    &ins.block_name,
                    depth + 1,
                    visited,
                    stack,
                    out,
                );
            }
        }
    }

    let mut attdefs: Vec<BlockAttdefOut> = Vec::new();
    let mut entities: Vec<BlockEntityOut> = Vec::new();
    let mut skipped_types: BTreeMap<String, usize> = BTreeMap::new();

    for &h in &br.entity_handles {
        let Some(ent) = doc.get_entity(h) else {
            continue;
        };
        let handle_hex = format!("{:X}", h.value());
        let layer = ent.common().layer.clone();
        match ent {
            EntityType::AttributeDefinition(a) => {
                attdefs.push(BlockAttdefOut {
                    handle_hex,
                    layer,
                    tag: a.tag.clone(),
                    prompt: a.prompt.clone(),
                    default_value: a.default_value.clone(),
                    at: [a.insertion_point.x, a.insertion_point.y],
                    height: a.height,
                    rotation_deg: a.rotation.to_degrees().rem_euclid(360.0),
                    invisible: a.common.invisible || a.flags.invisible,
                });
            }
            EntityType::Line(l) => {
                entities.push(BlockEntityOut::Line {
                    handle_hex,
                    layer,
                    from: [l.start.x, l.start.y],
                    to: [l.end.x, l.end.y],
                });
            }
            EntityType::LwPolyline(p) => {
                let points: Vec<[f64; 2]> = p
                    .vertices
                    .iter()
                    .map(|v| [v.location.x, v.location.y])
                    .collect();
                let bulges = p
                    .vertices
                    .iter()
                    .any(|v| v.bulge.abs() > 1e-12)
                    .then(|| p.vertices.iter().map(|v| v.bulge).collect());
                entities.push(BlockEntityOut::Polyline {
                    handle_hex,
                    layer,
                    points,
                    closed: p.is_closed,
                    bulges,
                });
            }
            EntityType::Polyline2D(p) => {
                let curve = cad_kernel::entity_geom::polyline::polyline2d_curve(p);
                let points: Vec<[f64; 2]> = curve
                    .iter()
                    .map(|v| [v.location.x, v.location.y])
                    .collect();
                let bulges = curve
                    .iter()
                    .any(|v| v.bulge.abs() > 1e-12)
                    .then(|| curve.iter().map(|v| v.bulge).collect());
                entities.push(BlockEntityOut::Polyline {
                    handle_hex,
                    layer,
                    points,
                    closed: p.flags.is_closed(),
                    bulges,
                });
            }
            EntityType::Circle(c) => {
                entities.push(BlockEntityOut::Circle {
                    handle_hex,
                    layer,
                    center: [c.center.x, c.center.y],
                    radius: c.radius,
                });
            }
            EntityType::Arc(a) => {
                entities.push(BlockEntityOut::Arc {
                    handle_hex,
                    layer,
                    center: [a.center.x, a.center.y],
                    radius: a.radius,
                    start_deg: a.start_angle.to_degrees().rem_euclid(360.0),
                    end_deg: a.end_angle.to_degrees().rem_euclid(360.0),
                });
            }
            EntityType::Point(p) => {
                entities.push(BlockEntityOut::Point {
                    handle_hex,
                    layer,
                    at: [p.location.x, p.location.y],
                });
            }
            EntityType::Text(t) => {
                entities.push(BlockEntityOut::Text {
                    handle_hex,
                    layer,
                    at: [t.insertion_point.x, t.insertion_point.y],
                    value: t.value.clone(),
                    height: t.height,
                    rotation_deg: t.rotation.to_degrees().rem_euclid(360.0),
                });
            }
            EntityType::MText(m) => {
                entities.push(BlockEntityOut::Mtext {
                    handle_hex,
                    layer,
                    at: [m.insertion_point.x, m.insertion_point.y],
                    value: m.value.clone(),
                    height: m.height,
                    width: m.rectangle_width,
                    rotation_deg: cad_kernel::mtext_rotation_deg(m),
                });
            }
            EntityType::Ellipse(el) => {
                entities.push(BlockEntityOut::Ellipse {
                    handle_hex,
                    layer,
                    center: [el.center.x, el.center.y],
                    major_axis: [el.major_axis.x, el.major_axis.y],
                    ratio: el.minor_axis_ratio,
                });
            }
            EntityType::Spline(sp) => {
                let control_points: Vec<[f64; 2]> =
                    sp.control_points.iter().map(|p| [p.x, p.y]).collect();
                entities.push(BlockEntityOut::Spline {
                    handle_hex,
                    layer,
                    degree: sp.degree,
                    control_points,
                });
            }
            EntityType::Wipeout(w) => {
                let mut points: Vec<[f64; 2]> = w
                    .world_boundary_vertices()
                    .into_iter()
                    .map(|v| [v.x, v.y])
                    .collect();
                if let &[first, .., last] = points.as_slice() {
                    if (first[0] - last[0]).abs() <= 1e-9 && (first[1] - last[1]).abs() <= 1e-9 {
                        points.pop();
                    }
                }
                entities.push(BlockEntityOut::Wipeout {
                    handle_hex,
                    layer,
                    points,
                });
            }
            other => {
                if let Some(ins) = cad_kernel::expander::as_insert(other) {
                    let cad_kernel::FoldedAttribs { map: attributes, entries: attrib_entries, .. } =
                        cad_kernel::fold_insert_attribs(ins.attributes.iter().map(|a| {
                            cad_kernel::AttribEntry::new(
                                a.tag.as_str(),
                                a.value.as_str(),
                                a.common.handle.value(),
                            )
                        }));
                    entities.push(BlockEntityOut::Insert {
                        handle_hex,
                        layer,
                        block: ins.block_name.clone(),
                        at: [ins.insert_point.x, ins.insert_point.y],
                        rotation_deg: ins.rotation.to_degrees().rem_euclid(360.0),
                        scale_x: ins.x_scale(),
                        scale_y: ins.y_scale(),
                        attributes,
                        attrib_entries,
                    });
                } else {
                    let name = other.as_entity().entity_type().to_string();
                    *skipped_types.entry(name).or_insert(0) += 1;
                }
            }
        }
    }

    let skipped_entity_types: Vec<String> = skipped_types.into_keys().collect();
    out.push(BlockDefinitionOut {
        name: br.name.clone(),
        handle: br.handle.value(),
        handle_hex: format!("{:X}", br.handle.value()),
        base_point: [br.base_point.x, br.base_point.y],
        is_anonymous: br.is_anonymous(),
        // The graph test (as scene, stats and inspect), not `is_dynamic_block`, which
        // misses a DWG dictionary found only by its owner; `index` keeps it O(1).
        is_dynamic_block: cad_kernel::dynamic_evaluation_graph(doc, br.handle, Some(index))
            .is_some(),
        entity_count: br.entity_handles.len(),
        attdefs,
        entities,
        skipped_entity_types,
    });

    stack.pop();
    visited.insert(upper);
}

#[cfg(test)]
mod tests {
    use super::*;
    use acadrust::entities::{Circle, Insert, Line};
    use acadrust::tables::BlockRecord;
    use acadrust::types::Vector3;

    #[test]
    fn extracts_nested_blocks_in_child_before_parent_postorder() {
        let mut doc = CadDocument::new();

        let mut child_br = BlockRecord::new("CHILD_BLK");
        child_br.handle = doc.allocate_handle();
        doc.block_records.add(child_br).expect("add child block");
        let child_circle = Circle::from_coords(1.0, 2.0, 0.0, 5.0);
        let child_ent_h = doc
            .add_entity(EntityType::Circle(child_circle))
            .expect("add child circle");
        if let Some(ms) = doc.block_records.get_mut("*Model_Space") {
            ms.entity_handles.retain(|&h| h != child_ent_h);
        }
        doc.block_records
            .get_mut("CHILD_BLK")
            .expect("child block")
            .entity_handles
            .push(child_ent_h);

        let mut parent_br = BlockRecord::new("PARENT_BLK");
        parent_br.handle = doc.allocate_handle();
        doc.block_records.add(parent_br).expect("add parent block");
        let parent_line = Line::from_coords(0.0, 0.0, 0.0, 10.0, 0.0, 0.0);
        let parent_line_h = doc
            .add_entity(EntityType::Line(parent_line))
            .expect("add parent line");
        let nested_ins = Insert::new("CHILD_BLK", Vector3::new(3.0, 4.0, 0.0));
        let nested_ins_h = doc
            .add_entity(EntityType::Insert(nested_ins))
            .expect("add nested insert");
        if let Some(ms) = doc.block_records.get_mut("*Model_Space") {
            ms.entity_handles
                .retain(|&h| h != parent_line_h && h != nested_ins_h);
        }
        let parent_rec = doc.block_records.get_mut("PARENT_BLK").expect("parent block");
        parent_rec.entity_handles.push(parent_line_h);
        parent_rec.entity_handles.push(nested_ins_h);

        let defs = extract_referenced_block_definitions(&doc, &["PARENT_BLK".to_string()]);
        let names: Vec<&str> = defs.iter().map(|d| d.name.as_str()).collect();
        assert_eq!(names, vec!["CHILD_BLK", "PARENT_BLK"]);
        assert_eq!(defs[0].entities.len(), 1);
        assert_eq!(defs[1].entities.len(), 2);

        let serialized = serde_json::to_value(&defs).expect("serialize typed block defs");
        assert_eq!(serialized[0]["entities"][0]["type"], "circle");
        assert_eq!(serialized[1]["entities"][0]["type"], "line");
        assert_eq!(serialized[1]["entities"][1]["type"], "insert");
    }

    fn nested_insert_json(attribs: &[(&str, &str)]) -> serde_json::Value {
        let mut doc = CadDocument::new();
        let mut child = BlockRecord::new("CHILD_BLK");
        child.handle = doc.allocate_handle();
        doc.block_records.add(child).expect("add child block");
        let mut parent = BlockRecord::new("PARENT_BLK");
        parent.handle = doc.allocate_handle();
        doc.block_records.add(parent).expect("add parent block");
        let mut ins = Insert::new("CHILD_BLK", Vector3::new(0.0, 0.0, 0.0));
        for &(tag, value) in attribs {
            let mut att = acadrust::entities::AttributeEntity::default();
            att.common.handle = doc.allocate_handle();
            att.tag = tag.into();
            att.value = value.into();
            ins.attributes.push(att);
        }
        let h = doc.add_entity(EntityType::Insert(ins)).expect("add nested insert");
        if let Some(ms) = doc.block_records.get_mut("*Model_Space") {
            ms.entity_handles.retain(|&id| id != h);
        }
        doc.block_records.get_mut("PARENT_BLK").expect("parent").entity_handles.push(h);
        let defs = extract_referenced_block_definitions(&doc, &["PARENT_BLK".to_string()]);
        let json = serde_json::to_value(&defs).expect("serialize block defs");
        let parent = json.as_array().expect("defs").iter().find(|d| d["name"] == "PARENT_BLK").expect("parent def");
        assert_eq!(parent["entities"][0]["type"], "insert");
        parent["entities"][0].clone()
    }

    #[test]
    fn nested_insert_with_repeated_attrib_tags_keeps_first_value_and_every_entry() {
        // #1360: same first-wins rule as `query --instances`, plus the full ordered list.
        let ins = nested_insert_json(&[(" NAME", "ALICE"), ("NAME", "BOB"), ("REV", "C")]);
        assert_eq!(ins["attributes"], serde_json::json!({"NAME": "ALICE", "REV": "C"}));
        let entries: Vec<_> = ins["attrib_entries"]
            .as_array()
            .expect("attrib_entries")
            .iter()
            .map(|e| (e["tag"].as_str().unwrap(), e["value"].as_str().unwrap()))
            .collect();
        assert_eq!(entries, [("NAME", "ALICE"), ("NAME", "BOB"), ("REV", "C")]);
    }

    #[test]
    fn nested_insert_with_distinct_attrib_tags_has_no_entry_list() {
        let ins = nested_insert_json(&[("NAME", "ALICE"), ("REV", "C")]);
        assert_eq!(ins["attributes"], serde_json::json!({"NAME": "ALICE", "REV": "C"}));
        assert!(ins.get("attrib_entries").is_none());
    }

    fn mtext_rotation_in_block(rotation_deg: f64, axis: Option<Vector3>) -> f64 {
        let mut doc = CadDocument::new();
        let mut br = BlockRecord::new("NOTE_BLK");
        br.handle = doc.allocate_handle();
        doc.block_records.add(br).expect("add block");
        let mut m = acadrust::entities::MText::new();
        m.value = "NOTE".into();
        m.height = 2.5;
        m.rotation = rotation_deg.to_radians();
        m.dwg_x_direction = axis;
        let h = doc.add_entity(EntityType::MText(Box::new(m))).expect("add mtext");
        if let Some(ms) = doc.block_records.get_mut("*Model_Space") {
            ms.entity_handles.retain(|&id| id != h);
        }
        doc.block_records.get_mut("NOTE_BLK").expect("block").entity_handles.push(h);
        let defs = extract_referenced_block_definitions(&doc, &["NOTE_BLK".to_string()]);
        let json = serde_json::to_value(&defs).expect("serialize block defs");
        assert_eq!(json[0]["entities"][0]["type"], "mtext");
        json[0]["entities"][0]["rotation_deg"].as_f64().expect("rotation_deg")
    }

    #[test]
    fn block_mtext_reports_the_loaded_dwg_direction() {
        // A DWG MTEXT stores its baseline only as the X axis; `rotation` stays 0.
        let (s, c) = 30_f64.to_radians().sin_cos();
        let got = mtext_rotation_in_block(0.0, Some(Vector3::new(c, s, 0.0)));
        assert!((got - 30.0).abs() < 1e-9, "{got}");
        // A negative axis angle is reported in [0, 360).
        let got = mtext_rotation_in_block(0.0, Some(Vector3::new(0.0, -1.0, 0.0)));
        assert!((got - 270.0).abs() < 1e-9, "{got}");
    }

    #[test]
    fn block_mtext_without_an_axis_keeps_the_angle() {
        let got = mtext_rotation_in_block(-30.0, None);
        assert!((got - 330.0).abs() < 1e-9, "{got}");
        let got = mtext_rotation_in_block(45.0, Some(Vector3::new(0.0, 0.0, 0.0)));
        assert!((got - 45.0).abs() < 1e-9, "{got}");
    }

    #[test]
    fn dynamic_flag_reads_the_one_shared_index() {
        // A DWG record whose `ACAD_ENHANCEDBLOCK` dictionary is reachable only
        // through its owner, beside a static record with no extension dictionary.
        use acadrust::objects::{
            BlockEvaluationGraph, Dictionary, DynamicBlockData, DynamicBlockObject, ObjectType,
        };
        let mut doc = CadDocument::new();
        doc.dwg_source_version = Some(acadrust::types::DxfVersion::AC1032);
        let mut handles = Vec::new();
        for name in ["Parent", "Bench"] {
            let mut record = BlockRecord::new(name);
            record.handle = doc.allocate_handle();
            handles.push(record.handle);
            doc.block_records.add(record).expect("add block");
        }
        let (root, node) = (doc.allocate_handle(), doc.allocate_handle());
        let mut dict = Dictionary::new();
        dict.handle = root;
        dict.owner = handles[0];
        dict.add_entry("ACAD_ENHANCEDBLOCK", node);
        doc.objects.insert(root, ObjectType::Dictionary(dict));
        doc.objects.insert(
            node,
            ObjectType::DynamicBlock(DynamicBlockObject {
                handle: node,
                owner: root,
                data: DynamicBlockData::EvaluationGraph(BlockEvaluationGraph::default()),
                ..Default::default()
            }),
        );
        let names = ["Parent".to_string(), "Bench".to_string()];
        let flags = |defs: Vec<BlockDefinitionOut>| -> Vec<(String, bool)> {
            defs.into_iter().map(|d| (d.name, d.is_dynamic_block)).collect()
        };
        let expected = vec![("Parent".to_owned(), true), ("Bench".to_owned(), false)];

        // Positive: the owner-only graph makes Parent dynamic, through the public
        // entry and through an index built from this document.
        assert!(!doc.is_dynamic_block(handles[0]));
        assert_eq!(flags(extract_referenced_block_definitions(&doc, &names)), expected);
        let full = cad_kernel::DynamicBlockIndex::with_owned_dictionaries(doc.owned_dictionaries());
        assert_eq!(flags(extract_with_index(&doc, &names, &full)), expected);

        // Negative: an index whose owner table lacks Parent proves every record is
        // decided by that index alone; a per-record walk over all objects (the
        // quadratic path) would still find the graph.
        let blind = cad_kernel::DynamicBlockIndex::with_owned_dictionaries(Default::default());
        assert_eq!(
            flags(extract_with_index(&doc, &names, &blind)),
            vec![("Parent".to_owned(), false), ("Bench".to_owned(), false)]
        );
    }
}
