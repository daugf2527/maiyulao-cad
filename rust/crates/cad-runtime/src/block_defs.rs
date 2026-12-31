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
        attributes: BTreeMap<String, String>,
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
    /// Source entity count; a nested MINSERT may yield several replay INSERTs.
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
    let mut export = BlockExport::default();
    for raw_name in referenced_names {
        collect_block_def_postorder(doc, raw_name, &mut export);
    }
    export.definitions
}

#[derive(Default)]
struct BlockExport {
    visited: HashSet<String>,
    stack: Vec<String>,
    definitions: Vec<BlockDefinitionOut>,
    grid_bytes_left: Option<usize>,
}

/// The replay schema has ordinary INSERTs only. Keep the source handle on
/// each placement, and either export the whole grid or report one loss.
fn append_grid(
    ins: &acadrust::entities::Insert,
    template: &BlockEntityOut,
    entities: &mut Vec<BlockEntityOut>,
    budget: &mut Option<usize>,
) -> Option<()> {
    use acadrust::types::Vector3;
    use cad_kernel::transform::{is_ocs_normal_standard_z, ocs_normal_is_defined};

    let n = ins.normal;
    if !ocs_normal_is_defined(&n)
        || !ins.rotation.to_degrees().is_finite()
        || !ins.x_scale().is_finite()
        || !ins.y_scale().is_finite()
    {
        return None;
    }
    let mirrored = !is_ocs_normal_standard_z(n);
    if mirrored && !is_ocs_normal_standard_z(Vector3::new(-n.x, -n.y, -n.z)) {
        return None;
    }

    // The exported child block already owns its base point. Applying it
    // here too would shift every instance during reconstruction.
    let cells = cad_kernel::expander::grid_cells(ins, Vector3::ZERO)?;
    // Bound copied strings and attributes across all definitions, not just
    // one array. Leave headroom for the scene, source and serialized result.
    let left = budget.get_or_insert_with(|| crate::memory_budget::effective_limit() / 8);
    let mut bytes = size_of::<BlockEntityOut>() + ins.block_name.len() + ins.common.layer.len()
        + size_of::<u64>() * 2; // hexadecimal source handle
    for attr in &ins.attributes {
        bytes = bytes.checked_add(size_of_val(attr) + attr.tag.len() + attr.value.len())?;
    }
    let remaining = left.checked_sub(bytes.checked_mul(cells.len())?)?;
    let start = entities.len();
    for cell in cells {
        if !cell.cell_origin.into_iter().all(cad_kernel::coord_is_valid) {
            entities.truncate(start);
            return None;
        }
        let mut row = template.clone();
        if let BlockEntityOut::Insert {
            at, rotation_deg, scale_x, ..
        } = &mut row
        {
            *at = cell.cell_origin;
            if mirrored {
                *scale_x = -*scale_x;
                *rotation_deg = (-*rotation_deg).rem_euclid(360.0);
            }
        }
        entities.push(row);
    }
    *left = remaining;
    Some(())
}

fn collect_block_def_postorder(doc: &CadDocument, raw_name: &str, export: &mut BlockExport) {
    if cad_kernel::check_block_expand(export.stack.len(), raw_name, &export.stack)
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
        || export.visited.contains(&upper)
    {
        return;
    }
    export.stack.push(br.name.clone());

    // Recurse into nested INSERTs first so child definitions precede parents in `blocks[]`.
    for &h in &br.entity_handles {
        if let Some(ent) = doc.get_entity(h) {
            if let Some(ins) = cad_kernel::expander::as_insert(ent) {
                collect_block_def_postorder(doc, &ins.block_name, export);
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
                    let mut attributes = BTreeMap::new();
                    for a in &ins.attributes {
                        attributes.insert(a.tag.clone(), a.value.clone());
                    }
                    let row = BlockEntityOut::Insert {
                        handle_hex,
                        layer,
                        block: ins.block_name.clone(),
                        at: [ins.insert_point.x, ins.insert_point.y],
                        rotation_deg: ins.rotation.to_degrees().rem_euclid(360.0),
                        scale_x: ins.x_scale(),
                        scale_y: ins.y_scale(),
                        attributes,
                    };
                    if cad_kernel::expander::minsert_raw_cell_count(ins) == 1 {
                        entities.push(row);
                    } else if append_grid(ins, &row, &mut entities, &mut export.grid_bytes_left)
                        .is_none()
                    {
                        skipped_types.insert("MINSERT".to_owned(), 1);
                    }
                } else {
                    let name = other.as_entity().entity_type().to_string();
                    *skipped_types.entry(name).or_insert(0) += 1;
                }
            }
        }
    }

    let skipped_entity_types: Vec<String> = skipped_types.into_keys().collect();
    export.definitions.push(BlockDefinitionOut {
        name: br.name.clone(),
        handle: br.handle.value(),
        handle_hex: format!("{:X}", br.handle.value()),
        base_point: [br.base_point.x, br.base_point.y],
        is_anonymous: br.is_anonymous(),
        is_dynamic_block: doc.is_dynamic_block(br.handle),
        entity_count: br.entity_handles.len(),
        attdefs,
        entities,
        skipped_entity_types,
    });

    export.stack.pop();
    export.visited.insert(upper);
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

    fn nested_grid(ins: Insert) -> BlockDefinitionOut {
        let mut doc = CadDocument::new();
        let mut child = BlockRecord::new("ARM");
        child.base_point = Vector3::new(7.0, -8.0, 0.0);
        child.handle = doc.allocate_handle();
        doc.block_records.add(child).unwrap();
        let handle = doc.add_entity(EntityType::Insert(ins)).unwrap();
        let mut parent = BlockRecord::new("PAIR");
        parent.handle = doc.allocate_handle();
        parent.entity_handles.push(handle);
        doc.block_records.add(parent).unwrap();
        extract_referenced_block_definitions(&doc, &["PAIR".into()])
            .pop()
            .unwrap()
    }

    fn array_insert() -> Insert {
        let mut ins = Insert::new("ARM", Vector3::new(50.0, 60.0, 0.0));
        ins.row_count = 2;
        ins.column_count = 3;
        ins.row_spacing = -40.0;
        ins.column_spacing = 50.0;
        ins.set_x_scale(-2.0);
        ins.set_y_scale(3.0);
        ins.rotation = std::f64::consts::FRAC_PI_2;
        ins
    }

    #[test]
    fn nested_grid_preserves_all_local_insertions_in_row_major_order() {
        for sign in [1.0, -1.0] {
            let mut ins = array_insert();
            ins.normal = Vector3::new(0.0, 0.0, sign);
            let def = nested_grid(ins);
            assert_eq!(def.entity_count, 1);
            assert!(def.skipped_entity_types.is_empty());
            let expected = [
                (50., 60.), (50., 110.), (50., 160.),
                (90., 60.), (90., 110.), (90., 160.),
            ];
            assert_eq!(def.entities.len(), expected.len());
            for (row, (x, y)) in def.entities.iter().zip(expected) {
                let BlockEntityOut::Insert {
                    block, at, scale_x, scale_y, rotation_deg, ..
                } = row else {
                    panic!("expected an INSERT");
                };
                assert_eq!(block, "ARM");
                assert!((at[0] - sign * x).abs() < 1e-9 && (at[1] - y).abs() < 1e-9);
                assert_eq!((*scale_x, *scale_y), (-2.0 * sign, 3.0));
                assert_eq!(*rotation_deg, (90.0 * sign).rem_euclid(360.0));
            }
        }
    }

    #[test]
    fn nested_grid_does_not_pass_off_a_prefix_as_the_whole_array() {
        let mut oversized = array_insert();
        oversized.row_count = cad_kernel::MAX_MINSERT_DIM + 1;
        let mut invalid = array_insert();
        invalid.column_spacing = cad_kernel::geom2d::MAX_SAFE_COORD;
        let mut tilted = array_insert();
        tilted.normal = Vector3::new(0.0, 0.8, 0.6);
        let mut overflow = array_insert();
        overflow.rotation = f64::MAX;
        for ins in [oversized, invalid, tilted, overflow] {
            let def = nested_grid(ins);
            assert!(def.entities.is_empty());
            assert_eq!(def.skipped_entity_types, ["MINSERT"]);
        }
    }

    #[test]
    fn nested_grid_respects_tight_expansion_budget() {
        let def = crate::memory_budget::with_test_limit(1, || nested_grid(array_insert()));
        assert!(def.entities.is_empty());
        assert_eq!(def.skipped_entity_types, ["MINSERT"]);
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
}
