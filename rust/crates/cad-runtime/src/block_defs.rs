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
    extract_with_index(doc, referenced_names, cad_kernel::DynamicBlockIndex::default())
}

/// [`extract_referenced_block_definitions`] deciding every record's
/// `is_dynamic_block` through the one `index` of `doc`: most records carry no
/// extension dictionary, and without a shared index each would walk every object.
fn extract_with_index(
    doc: &CadDocument,
    referenced_names: &[String],
    index: cad_kernel::DynamicBlockIndex,
) -> Vec<BlockDefinitionOut> {
    let mut export = BlockExport { index, ..BlockExport::default() };
    for raw_name in referenced_names {
        collect_block_def_postorder(doc, raw_name, &mut export);
    }
    export.definitions
}

#[derive(Default)]
struct BlockExport {
    /// The one index of the exported document every record's dynamic test asks.
    index: cad_kernel::DynamicBlockIndex,
    visited: HashSet<String>,
    stack: Vec<String>,
    definitions: Vec<BlockDefinitionOut>,
    grid_bytes_left: Option<usize>,
}

/// The replay schema has planar INSERTs only, with no OCS normal. Every nested
/// INSERT, a single cell included, takes its pose here: a -Z extrusion becomes
/// the WCS mirror, and a tilted one cannot be replayed, so it is reported rather
/// than exported at its raw OCS pose. Keep the source handle on each placement,
/// and either export the whole grid or report one loss.
fn append_placements(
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
    // A repeated tag also copies the ordered ATTRIB list into every cell.
    if let BlockEntityOut::Insert { attrib_entries, .. } = template {
        for e in attrib_entries {
            bytes = bytes.checked_add(
                size_of::<cad_kernel::AttribEntry>() + e.tag.len() + e.value.len() + e.handle_hex.len(),
            )?;
        }
    }
    // A plain INSERT stays one row as before; only a grid's copies are charged.
    let copies = if cells.len() > 1 { cells.len() } else { 0 };
    let remaining = left.checked_sub(bytes.checked_mul(copies)?)?;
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
                // `rem_euclid` alone turns 0 into -0.0 and DWG noise such as
                // 1e-14° into exactly 360.0; the row must stay in [0, 360).
                *rotation_deg = cad_kernel::wrap_deg(-*rotation_deg);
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
                    rotation_deg: cad_kernel::wrap_deg(a.rotation.to_degrees()),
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
                    start_deg: cad_kernel::wrap_deg(a.start_angle.to_degrees()),
                    end_deg: cad_kernel::wrap_deg(a.end_angle.to_degrees()),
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
                    rotation_deg: cad_kernel::wrap_deg(t.rotation.to_degrees()),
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
                    let row = BlockEntityOut::Insert {
                        handle_hex,
                        layer,
                        block: ins.block_name.clone(),
                        at: [ins.insert_point.x, ins.insert_point.y],
                        rotation_deg: cad_kernel::wrap_deg(ins.rotation.to_degrees()),
                        scale_x: ins.x_scale(),
                        scale_y: ins.y_scale(),
                        attributes,
                        attrib_entries,
                    };
                    // Every cell is the same INSERT, so each one carries the same folded
                    // map and the full repeated-tag list (#1360).
                    // A single cell takes the same OCS pose as a grid cell: the replay
                    // row has no normal, so the raw OCS point would be wrong for -Z.
                    if append_placements(ins, &row, &mut entities, &mut export.grid_bytes_left)
                        .is_none()
                    {
                        let kind = if cad_kernel::expander::minsert_raw_cell_count(ins) == 1 {
                            "INSERT"
                        } else {
                            "MINSERT"
                        };
                        *skipped_types.entry(kind.to_owned()).or_insert(0) += 1;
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
        // Only "is this record itself a definition": the owner-aware graph test, not
        // `is_dynamic_block` (misses an owner-only DWG dictionary) nor the gates'
        // `block_record_dynamic_definition` (also counts a tagged `*U`, exported as
        // false here). `index` keeps it O(1).
        is_dynamic_block: cad_kernel::dynamic_evaluation_graph(doc, br.handle, Some(&export.index))
            .is_some(),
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
            .add_entity(EntityType::Insert(Box::new(nested_ins)))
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
        nested_grid_with(ins, &[])
    }

    fn nested_grid_with(mut ins: Insert, attribs: &[(&str, &str)]) -> BlockDefinitionOut {
        let mut doc = CadDocument::new();
        let mut child = BlockRecord::new("ARM");
        child.base_point = Vector3::new(7.0, -8.0, 0.0);
        child.handle = doc.allocate_handle();
        doc.block_records.add(child).unwrap();
        for &(tag, value) in attribs {
            let mut att = acadrust::entities::AttributeEntity::default();
            att.common.handle = doc.allocate_handle();
            att.tag = tag.into();
            att.value = value.into();
            ins.attributes.push(att);
        }
        let handle = doc.add_entity(EntityType::Insert(Box::new(ins))).unwrap();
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

    fn insert_pose(row: &BlockEntityOut) -> ([f64; 2], f64, f64, f64) {
        let BlockEntityOut::Insert { at, rotation_deg, scale_x, scale_y, .. } = row else {
            panic!("expected an INSERT");
        };
        (*at, *rotation_deg, *scale_x, *scale_y)
    }

    /// A single nested INSERT takes the same WCS pose as the first cell of a grid with the
    /// same extrusion: -Z mirrors X, flips `scale_x` and negates the rotation.
    #[test]
    fn single_nested_insert_takes_the_grid_cell_pose_for_each_extrusion() {
        for sign in [1.0, -1.0] {
            let cells = |columns| {
                let mut ins = array_insert();
                ins.row_count = 1;
                ins.column_count = columns;
                ins.normal = Vector3::new(0.0, 0.0, sign);
                nested_grid(ins)
            };
            let (one, two) = (cells(1), cells(2));
            assert!(one.skipped_entity_types.is_empty() && two.skipped_entity_types.is_empty());
            assert_eq!((one.entities.len(), two.entities.len()), (1, 2));
            let (at, rotation_deg, scale_x, scale_y) = insert_pose(&one.entities[0]);
            assert!((at[0] - sign * 50.0).abs() < 1e-9 && (at[1] - 60.0).abs() < 1e-9, "{at:?}");
            assert_eq!((scale_x, scale_y), (-2.0 * sign, 3.0));
            assert_eq!(rotation_deg, (90.0 * sign).rem_euclid(360.0));
            assert_eq!(insert_pose(&one.entities[0]), insert_pose(&two.entities[0]));
        }
    }

    #[test]
    fn single_nested_insert_with_a_standard_normal_keeps_its_raw_pose() {
        let mut ins = Insert::new("ARM", Vector3::new(3.25, -4.5, 0.0));
        ins.rotation = 30_f64.to_radians();
        ins.set_x_scale(1.5);
        let def = nested_grid(ins);
        assert!(def.skipped_entity_types.is_empty());
        let (at, rotation_deg, scale_x, scale_y) = insert_pose(&def.entities[0]);
        assert!((at[0] - 3.25).abs() < 1e-12 && (at[1] + 4.5).abs() < 1e-12, "{at:?}");
        assert!((rotation_deg - 30.0).abs() < 1e-9);
        assert_eq!((scale_x, scale_y), (1.5, 1.0));
    }

    /// The mirrored pose stays in `[0, 360)` with a positive zero: a -Z single INSERT at
    /// rotation 0 (the usual mirrored copy) must not report `-0.0`, and DWG angle noise on
    /// either side of 0 must not round up to a full turn of `360.0`.
    #[test]
    fn single_nested_insert_rotation_stays_in_one_half_open_turn() {
        for sign in [1.0, -1.0] {
            for rad in [0.0, -0.0, 1e-14_f64.to_radians(), -1e-17, -f64::MIN_POSITIVE] {
                let mut ins = Insert::new("ARM", Vector3::new(3.0, 4.0, 0.0));
                ins.normal = Vector3::new(0.0, 0.0, sign);
                ins.rotation = rad;
                let def = nested_grid(ins);
                assert!(def.skipped_entity_types.is_empty());
                let (at, rotation_deg, scale_x, _) = insert_pose(&def.entities[0]);
                let what = format!("sign {sign}, {rad:e} rad -> {rotation_deg:e}");
                assert!((0.0..360.0).contains(&rotation_deg) && rotation_deg.is_sign_positive(), "{what}");
                if sign > 0.0 && rad > 0.0 {
                    // A genuine positive hair on +Z is kept as is.
                    assert!(rotation_deg > 0.0 && rotation_deg < 1e-12, "{what}");
                } else {
                    assert_eq!(rotation_deg.to_bits(), 0f64.to_bits(), "{what}");
                }
                assert_eq!(scale_x, sign);
                assert!((at[0] - 3.0 * sign).abs() < 1e-9 && (at[1] - 4.0).abs() < 1e-9, "{at:?}");
            }
            // A real angle still mirrors to its WCS value.
            let mut ins = Insert::new("ARM", Vector3::ZERO);
            ins.normal = Vector3::new(0.0, 0.0, sign);
            ins.rotation = 30_f64.to_radians();
            let (_, rotation_deg, ..) = insert_pose(&nested_grid(ins).entities[0]);
            let want = if sign > 0.0 { 30.0 } else { 330.0 };
            assert!((rotation_deg - want).abs() < 1e-9, "sign {sign}: {rotation_deg}");
        }
    }

    /// The other angles a block def exports share the same range: a tiny negative TEXT,
    /// ATTDEF or ARC angle reads 0, never 360.
    #[test]
    fn block_def_angles_never_report_a_full_turn() {
        let mut doc = CadDocument::new();
        let mut br = BlockRecord::new("NOISY");
        br.handle = doc.allocate_handle();
        doc.block_records.add(br).unwrap();
        let mut text = acadrust::Text::with_value("A".to_string(), Vector3::ZERO).with_height(2.0);
        text.rotation = -1e-17;
        let mut attdef = acadrust::entities::AttributeDefinition::new("TAG".into(), "TAG".into(), "A".into());
        attdef.rotation = -1e-17;
        let mut arc = acadrust::entities::Arc::new();
        arc.radius = 5.0;
        arc.start_angle = -1e-17;
        arc.end_angle = std::f64::consts::FRAC_PI_2;
        let mut handles = Vec::new();
        for ent in [EntityType::Text(Box::new(text)), EntityType::AttributeDefinition(Box::new(attdef)), EntityType::Arc(arc)] {
            handles.push(doc.add_entity(ent).unwrap());
        }
        if let Some(ms) = doc.block_records.get_mut("*Model_Space") {
            ms.entity_handles.retain(|h| !handles.contains(h));
        }
        doc.block_records.get_mut("NOISY").unwrap().entity_handles.extend(handles);
        let def = extract_referenced_block_definitions(&doc, &["NOISY".into()]).pop().unwrap();
        let zero = |deg: f64| deg.to_bits() == 0f64.to_bits();
        assert!(zero(def.attdefs[0].rotation_deg), "{}", def.attdefs[0].rotation_deg);
        let mut seen = 0;
        for e in &def.entities {
            match e {
                BlockEntityOut::Text { rotation_deg, .. } => {
                    assert!(zero(*rotation_deg), "text {rotation_deg}");
                    seen += 1;
                }
                BlockEntityOut::Arc { start_deg, end_deg, .. } => {
                    assert!(zero(*start_deg), "arc start {start_deg}");
                    assert!((end_deg - 90.0).abs() < 1e-9, "arc end {end_deg}");
                    seen += 1;
                }
                _ => {}
            }
        }
        assert_eq!(seen, 2);
    }

    /// A pose the planar replay cannot express is reported, not exported at the raw OCS
    /// point; it is labelled INSERT so it is not mistaken for a dropped array.
    #[test]
    fn single_nested_insert_with_an_unreplayable_pose_is_reported() {
        let single = || {
            let mut ins = array_insert();
            ins.row_count = 1;
            ins.column_count = 1;
            ins
        };
        let mut tilted = single();
        tilted.normal = Vector3::new(0.0, 0.8, 0.6);
        let mut overflow = single();
        overflow.rotation = f64::MAX;
        let mut far = single();
        far.insert_point = Vector3::new(cad_kernel::geom2d::MAX_SAFE_COORD * 2.0, 0.0, 0.0);
        for ins in [tilted, overflow, far] {
            let def = nested_grid(ins);
            assert!(def.entities.is_empty());
            assert_eq!(def.skipped_entity_types, ["INSERT"]);
        }
    }

    /// The grid budget charges array copies only; a plain INSERT still exports at any limit.
    #[test]
    fn single_nested_insert_is_not_charged_against_the_grid_budget() {
        let mut ins = array_insert();
        ins.row_count = 1;
        ins.column_count = 1;
        let def = crate::memory_budget::with_test_limit(1, || nested_grid(ins));
        assert!(def.skipped_entity_types.is_empty());
        assert_eq!(def.entities.len(), 1);
    }

    /// #1360 x MINSERT: each replayed cell is the same INSERT, so it keeps the first-wins
    /// map and the whole ordered ATTRIB list instead of a last-wins overwrite.
    #[test]
    fn nested_grid_keeps_every_repeated_attrib_on_each_cell() {
        let rows = [("NAME", "ALICE"), ("NAME", "BOB"), ("REV", "C")];
        let def = nested_grid_with(array_insert(), &rows);
        assert!(def.skipped_entity_types.is_empty());
        assert_eq!(def.entities.len(), 6);
        let first_wins: BTreeMap<String, String> =
            [("NAME", "ALICE"), ("REV", "C")].map(|(t, v)| (t.to_owned(), v.to_owned())).into();
        let mut first_handles: Option<Vec<String>> = None;
        for row in &def.entities {
            let BlockEntityOut::Insert { attributes, attrib_entries, .. } = row else {
                panic!("expected an INSERT");
            };
            assert_eq!(attributes, &first_wins);
            let got: Vec<_> =
                attrib_entries.iter().map(|e| (e.tag.as_str(), e.value.as_str())).collect();
            assert_eq!(got, rows);
            let handles: Vec<String> = attrib_entries.iter().map(|e| e.handle_hex.clone()).collect();
            assert_eq!(handles.iter().collect::<std::collections::HashSet<_>>().len(), rows.len());
            assert_eq!(first_handles.get_or_insert_with(|| handles.clone()), &handles);
        }
        let json = serde_json::to_value(&def).expect("serialize block def");
        for e in json["entities"].as_array().expect("entities") {
            assert_eq!(e["attributes"], serde_json::json!({"NAME": "ALICE", "REV": "C"}));
            let values: Vec<_> = e["attrib_entries"]
                .as_array()
                .expect("attrib_entries on every cell")
                .iter()
                .map(|v| v["value"].as_str().unwrap())
                .collect();
            assert_eq!(values, ["ALICE", "BOB", "C"]);
        }
    }

    #[test]
    fn nested_grid_with_distinct_attrib_tags_keeps_a_plain_map_on_each_cell() {
        let def = nested_grid_with(array_insert(), &[("NAME", "ALICE"), ("REV", "C")]);
        assert!(def.skipped_entity_types.is_empty());
        assert_eq!(def.entities.len(), 6);
        let json = serde_json::to_value(&def).expect("serialize block def");
        for e in json["entities"].as_array().expect("entities") {
            assert_eq!(e["attributes"], serde_json::json!({"NAME": "ALICE", "REV": "C"}));
            assert!(e.get("attrib_entries").is_none(), "{e}");
        }
    }

    /// The per-cell copy of the repeated-tag list counts against the grid budget: at the
    /// smallest limit that fits a same-sized distinct-tag grid, the repeated one is refused
    /// whole instead of being exported as a prefix.
    #[test]
    fn nested_grid_budget_charges_the_repeated_attrib_list() {
        let distinct = [("NAME", "ALICE"), ("NAMX", "BOB")];
        let repeated = [("NAME", "ALICE"), ("NAME", "BOB")];
        let fits = |limit: usize, attribs: &[(&str, &str)]| {
            crate::memory_budget::with_test_limit(limit, || nested_grid_with(array_insert(), attribs))
        };
        let (mut lo, mut hi) = (1usize, 1usize << 24);
        assert_eq!(fits(hi, &distinct).entities.len(), 6);
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            if fits(mid, &distinct).entities.len() == 6 { hi = mid } else { lo = mid + 1 }
        }
        let def = fits(lo, &repeated);
        assert!(def.entities.is_empty());
        assert_eq!(def.skipped_entity_types, ["MINSERT"]);
        assert_eq!(fits(1usize << 24, &repeated).entities.len(), 6);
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
        let h = doc.add_entity(EntityType::Insert(Box::new(ins))).expect("add nested insert");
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
        assert_eq!(flags(extract_with_index(&doc, &names, full)), expected);

        // Negative: an index whose owner table lacks Parent proves every record is
        // decided by that index alone; a per-record walk over all objects (the
        // quadratic path) would still find the graph.
        let blind = cad_kernel::DynamicBlockIndex::with_owned_dictionaries(Default::default());
        assert_eq!(
            flags(extract_with_index(&doc, &names, blind)),
            vec![("Parent".to_owned(), false), ("Bench".to_owned(), false)]
        );
    }
}
