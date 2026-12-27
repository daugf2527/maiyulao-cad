//! Native dynamic block parameter evaluator for `set { dynamic_params: { ... } }`.
//! Evaluates `Visibility`, `Linear` (`MoveAction` + `StretchAction`), `Flip`, and
//! `Rotation` actions into a fresh anonymous `*U<N>` block tagged with
//! `AcDbBlockRepBTag` XDATA and writes the `ACAD_ENHANCEDBLOCKDATA` XRecord cache
//! so `CadDocument::dynamic_block_properties` reads back exact updated values.

use super::{batch::Batch, entities::block_record};
use crate::CadError;
use acadrust::{
    objects::{
        BlockEvalValue, BlockEvaluationGraph, Dictionary, DynamicBlockData, DynamicBlockObject,
        ObjectType, XRecord, XRecordEntry, XRecordValue,
    },
    tables::AppId,
    types::Transform,
    xdata::{ExtendedDataRecord, XDataValue},
    CadDocument, EntityType, Handle, Vector2, Vector3,
};
use serde_json::Value;
use std::collections::{BTreeMap, HashSet};

fn invalid(msg: impl Into<String>) -> CadError {
    CadError::invalid_args(msg.into())
}

fn find_block_graph(doc: &CadDocument, def_h: Handle) -> Option<BlockEvaluationGraph> {
    let xdic = doc.extension_dictionary_handle(def_h)?;
    let ObjectType::Dictionary(dict) = doc.objects.get(&xdic)? else {
        return None;
    };
    let graph_h = dict.get("ACAD_ENHANCEDBLOCK")?;
    match doc.objects.get(&graph_h)? {
        ObjectType::DynamicBlock(DynamicBlockObject {
            data: DynamicBlockData::EvaluationGraph(g),
            ..
        }) => Some(g.clone()),
        _ => None,
    }
}

fn next_anonymous_name(doc: &CadDocument) -> String {
    let mut n = 1usize;
    loop {
        let cand = format!("*U{n}");
        if !doc.block_records.contains(&cand) {
            return cand;
        }
        n += 1;
    }
}

fn ensure_subdict(doc: &mut CadDocument, parent_h: Handle, key: &str) -> Handle {
    if let Some(ObjectType::Dictionary(d)) = doc.objects.get(&parent_h) {
        if let Some(existing) = d.get(key) {
            return existing;
        }
    }
    let child_h = doc.allocate_handle();
    let mut child = Dictionary::new();
    child.handle = child_h;
    child.owner = parent_h;
    doc.objects.insert(child_h, ObjectType::Dictionary(child));
    if let Some(ObjectType::Dictionary(d)) = doc.objects.get_mut(&parent_h) {
        d.set(key.to_owned(), child_h);
    }
    child_h
}

fn write_param_xrecord(
    doc: &mut CadDocument,
    cache_dict_h: Handle,
    node_id: i32,
    entries: Vec<XRecordEntry>,
) {
    let key = node_id.to_string();
    let rec_h = match doc.objects.get(&cache_dict_h) {
        Some(ObjectType::Dictionary(d)) => d.get(&key).unwrap_or_else(|| doc.allocate_handle()),
        _ => doc.allocate_handle(),
    };
    let mut xr = XRecord::new();
    xr.handle = rec_h;
    xr.owner = cache_dict_h;
    xr.entries_complete = true;
    xr.entries = entries;
    doc.objects.insert(rec_h, ObjectType::XRecord(xr));
    if let Some(ObjectType::Dictionary(d)) = doc.objects.get_mut(&cache_dict_h) {
        d.set(key, rec_h);
    }
}

fn point_in_poly_2d(p: [f64; 2], poly: &[Vector2]) -> bool {
    if poly.len() < 3 {
        return false;
    }
    let mut inside = false;
    let mut j = poly.len() - 1;
    for i in 0..poly.len() {
        let (xi, yi) = (poly[i].x, poly[i].y);
        let (xj, yj) = (poly[j].x, poly[j].y);
        let crosses = (yi > p[1]) != (yj > p[1]);
        if crosses && p[0] < (xj - xi) * (p[1] - yi) / (yj - yi) + xi {
            inside = !inside;
        }
        j = i;
    }
    inside
}

fn stretch_entity_vertices(ent: &mut EntityType, poly: &[Vector2], delta: Vector3) {
    match ent {
        EntityType::Line(l) => {
            if point_in_poly_2d([l.start.x, l.start.y], poly) {
                l.start = l.start + delta;
            }
            if point_in_poly_2d([l.end.x, l.end.y], poly) {
                l.end = l.end + delta;
            }
        }
        EntityType::LwPolyline(pl) => {
            for v in &mut pl.vertices {
                if point_in_poly_2d([v.location.x, v.location.y], poly) {
                    v.location.x += delta.x;
                    v.location.y += delta.y;
                }
            }
        }
        EntityType::Point(pt) => {
            if point_in_poly_2d([pt.location.x, pt.location.y], poly) {
                pt.location = pt.location + delta;
            }
        }
        EntityType::Text(t) => {
            if point_in_poly_2d([t.insertion_point.x, t.insertion_point.y], poly) {
                t.insertion_point = t.insertion_point + delta;
            }
        }
        EntityType::MText(m) => {
            if point_in_poly_2d([m.insertion_point.x, m.insertion_point.y], poly) {
                m.insertion_point = m.insertion_point + delta;
            }
        }
        EntityType::Circle(c) => {
            if point_in_poly_2d([c.center.x, c.center.y], poly) {
                c.center = c.center + delta;
            }
        }
        _ => {}
    }
}

fn reflect_entity_across_line(ent: &mut EntityType, a: Vector3, b: Vector3) {
    let dir = b - a;
    let len2 = dir.x * dir.x + dir.y * dir.y;
    if len2 <= 1e-18 {
        return;
    }
    let ux = dir.x / len2.sqrt();
    let uy = dir.y / len2.sqrt();
    let reflect_pt = |p: Vector3| -> Vector3 {
        let vx = p.x - a.x;
        let vy = p.y - a.y;
        let dot = vx * ux + vy * uy;
        Vector3::new(a.x + 2.0 * dot * ux - vx, a.y + 2.0 * dot * uy - vy, p.z)
    };
    match ent {
        EntityType::Line(l) => {
            l.start = reflect_pt(l.start);
            l.end = reflect_pt(l.end);
        }
        EntityType::LwPolyline(pl) => {
            for v in &mut pl.vertices {
                let rp = reflect_pt(Vector3::new(v.location.x, v.location.y, 0.0));
                v.location.x = rp.x;
                v.location.y = rp.y;
                v.bulge = -v.bulge;
            }
        }
        EntityType::Circle(c) => c.center = reflect_pt(c.center),
        EntityType::Point(p) => p.location = reflect_pt(p.location),
        _ => {}
    }
}

fn eval_linear_param(
    doc: &CadDocument,
    graph: &BlockEvaluationGraph,
    cloned: &mut BTreeMap<Handle, EntityType>,
    param_h: Handle,
    target_dist: f64,
) -> Option<(i32, Vec<XRecordEntry>)> {
    let ObjectType::DynamicBlock(obj) = doc.objects.get(&param_h)? else {
        return None;
    };
    let DynamicBlockData::LinearParameter(p) = &obj.data else {
        return None;
    };
    let base = p.parameter.definition_base_point;
    let end = p.parameter.definition_end_point;
    let axis = end - base;
    let def_dist = axis.length();
    if def_dist <= 1e-12 || !target_dist.is_finite() || target_dist <= 0.0 {
        return None;
    }
    let unit = Vector3::new(axis.x / def_dist, axis.y / def_dist, axis.z / def_dist);
    let new_end = Vector3::new(
        base.x + unit.x * target_dist,
        base.y + unit.y * target_dist,
        base.z + unit.z * target_dist,
    );
    let delta_dist = target_dist - def_dist;
    let param_node_id = p.parameter.parameter.element.eval.node_id;
    for node in &graph.nodes {
        let Some(ObjectType::DynamicBlock(db)) = doc.objects.get(&node.expression) else {
            continue;
        };
        match &db.data {
            DynamicBlockData::MoveAction(mv)
                if mv.action.dependencies.contains(&param_h)
                    || mv.connections.iter().any(|c| c.code == param_node_id) =>
            {
                let (s, c) = mv.offsets.angle_offset.sin_cos();
                let mult = if mv.offsets.distance_multiplier == 0.0 {
                    1.0
                } else {
                    mv.offsets.distance_multiplier
                };
                let dvec = Vector3::new(
                    (unit.x * c - unit.y * s) * delta_dist * mult,
                    (unit.x * s + unit.y * c) * delta_dist * mult,
                    0.0,
                );
                let tf = Transform::from_translation(dvec);
                for &target_h in &mv.action.dependencies {
                    if let Some(ent) = cloned.get_mut(&target_h) {
                        ent.apply_transform(&tf);
                    }
                }
            }
            DynamicBlockData::StretchAction(st)
                if st.action.dependencies.contains(&param_h)
                    || st.connections.iter().any(|c| c.code == param_node_id) =>
            {
                let (s, c) = st.offsets.angle_offset.sin_cos();
                let mult = if st.offsets.distance_multiplier == 0.0 {
                    1.0
                } else {
                    st.offsets.distance_multiplier
                };
                let dvec = Vector3::new(
                    (unit.x * c - unit.y * s) * delta_dist * mult,
                    (unit.x * s + unit.y * c) * delta_dist * mult,
                    0.0,
                );
                for sh in &st.handles {
                    if let Some(ent) = cloned.get_mut(&sh.handle) {
                        stretch_entity_vertices(ent, &st.points, dvec);
                    }
                }
            }
            _ => {}
        }
    }
    Some((
        param_node_id,
        vec![
            XRecordEntry::new(10, XRecordValue::Point3D(base.x, base.y, base.z)),
            XRecordEntry::new(11, XRecordValue::Point3D(new_end.x, new_end.y, new_end.z)),
        ],
    ))
}

fn eval_flip_param(
    doc: &CadDocument,
    graph: &BlockEvaluationGraph,
    cloned: &mut BTreeMap<Handle, EntityType>,
    param_h: Handle,
    val: &Value,
) -> Result<(i32, Vec<XRecordEntry>), CadError> {
    let Some(ObjectType::DynamicBlock(obj)) = doc.objects.get(&param_h) else {
        return Err(invalid("missing flip parameter object"));
    };
    let DynamicBlockData::FlipParameter(fp) = &obj.data else {
        return Err(invalid("expected FlipParameter"));
    };
    let flipped: i16 = match val {
        Value::Bool(b) => i16::from(*b),
        Value::Number(n) => {
            if n.as_i64() == Some(1) {
                1
            } else if n.as_i64() == Some(0) {
                0
            } else {
                return Err(invalid("flip parameter must be 0, 1, boolean, or state label"));
            }
        }
        Value::String(s) => {
            if s.eq_ignore_ascii_case(&fp.flipped_state_label) || s == "1" {
                1
            } else if s.eq_ignore_ascii_case(&fp.base_state_label) || s == "0" {
                0
            } else {
                return Err(invalid(format!("unknown flip state '{s}'")));
            }
        }
        _ => return Err(invalid("invalid flip parameter value")),
    };
    let node_id = fp.parameter.parameter.element.eval.node_id;
    if flipped == 1 {
        let a = fp.parameter.definition_base_point;
        let b = fp.parameter.definition_end_point;
        for node in &graph.nodes {
            if let Some(ObjectType::DynamicBlock(DynamicBlockObject {
                data: DynamicBlockData::FlipAction(fa),
                ..
            })) = doc.objects.get(&node.expression)
            {
                if fa.action.dependencies.contains(&param_h)
                    || fa.connections.iter().any(|c| c.code == node_id)
                {
                    for &target_h in &fa.action.dependencies {
                        if let Some(ent) = cloned.get_mut(&target_h) {
                            reflect_entity_across_line(ent, a, b);
                        }
                    }
                }
            }
        }
    }
    let entries = vec![
        XRecordEntry::new(10, XRecordValue::Point3D(0.0, 0.0, 0.0)),
        XRecordEntry::new(11, XRecordValue::Point3D(0.0, 0.0, 0.0)),
        XRecordEntry::new(12, XRecordValue::Point3D(0.0, 0.0, 0.0)),
        XRecordEntry::new(13, XRecordValue::Point3D(0.0, 0.0, 0.0)),
        XRecordEntry::new(70, XRecordValue::Int16(flipped)),
    ];
    Ok((node_id, entries))
}

fn eval_rotation_param(
    doc: &CadDocument,
    graph: &BlockEvaluationGraph,
    cloned: &mut BTreeMap<Handle, EntityType>,
    param_h: Handle,
    target_rad: f64,
) -> Option<(i32, Vec<XRecordEntry>)> {
    let ObjectType::DynamicBlock(obj) = doc.objects.get(&param_h)? else {
        return None;
    };
    let DynamicBlockData::RotationParameter(rp) = &obj.data else {
        return None;
    };
    let a = rp.parameter.definition_base_point;
    let b = rp.parameter.definition_end_point;
    let base = rp.definition_base_angle_point;
    let len = (b - a).length();
    if len <= 1e-12 || !target_rad.is_finite() {
        return None;
    }
    let base_ang = (base.y - a.y).atan2(base.x - a.x);
    let def_ang = (b.y - a.y).atan2(b.x - a.x) - base_ang;
    let dtheta = target_rad - def_ang;
    let node_id = rp.parameter.parameter.element.eval.node_id;
    let tf = Transform::from_rotation_with_origin(Vector3::UNIT_Z, dtheta, a);
    for node in &graph.nodes {
        if let Some(ObjectType::DynamicBlock(DynamicBlockObject {
            data: DynamicBlockData::RotateAction(ra),
            ..
        })) = doc.objects.get(&node.expression)
        {
            if ra.action.action.dependencies.contains(&param_h)
                || ra.connections.iter().any(|c| c.code == node_id)
            {
                for &target_h in &ra.action.action.dependencies {
                    if let Some(ent) = cloned.get_mut(&target_h) {
                        ent.apply_transform(&tf);
                    }
                }
            }
        }
    }
    let (s, c) = (base_ang + target_rad).sin_cos();
    let new_end = Vector3::new(a.x + len * c, a.y + len * s, b.z);
    Some((
        node_id,
        vec![
            XRecordEntry::new(10, XRecordValue::Point3D(a.x, a.y, a.z)),
            XRecordEntry::new(11, XRecordValue::Point3D(new_end.x, new_end.y, new_end.z)),
            XRecordEntry::new(12, XRecordValue::Point3D(a.x, a.y, a.z)),
            XRecordEntry::new(13, XRecordValue::Point3D(base.x, base.y, base.z)),
        ],
    ))
}

fn check_allowed(allowed: &[BlockEvalValue], val: &Value, name: &str) -> Result<(), CadError> {
    if allowed.is_empty() {
        return Ok(());
    }
    let ok = allowed.iter().any(|a| match (a, val) {
        (BlockEvalValue::Text(s), Value::String(v)) => s == v,
        (BlockEvalValue::Real(r), Value::Number(n)) => {
            n.as_f64().is_some_and(|v| (v - r).abs() <= 1e-6 * r.abs().max(1.0))
        }
        (BlockEvalValue::Short(i), Value::Number(n)) => n.as_i64() == Some(i64::from(*i)),
        (BlockEvalValue::Long(i), Value::Number(n)) => n.as_i64() == Some(i64::from(*i)),
        _ => false,
    });
    if ok {
        Ok(())
    } else {
        Err(invalid(format!("dynamic parameter '{name}' value {val} is not in allowed_values")))
    }
}

fn clone_anon_block_with_tag(
    doc: &mut CadDocument,
    def_h: Handle,
    cloned: &BTreeMap<Handle, EntityType>,
    hidden: &HashSet<Handle>,
) -> Result<(String, usize), CadError> {
    let anon_name = next_anonymous_name(doc);
    let anon_h = block_record(doc, &anon_name, true).map_err(invalid)?;
    if !doc.app_ids.contains("AcDbBlockRepBTag") {
        let mut app = AppId::new("AcDbBlockRepBTag");
        app.handle = doc.allocate_handle();
        let _ = doc.app_ids.add(app);
    }
    doc.set_object_xdata_record(
        anon_h,
        ExtendedDataRecord {
            application_name: "AcDbBlockRepBTag".to_owned(),
            values: vec![XDataValue::Handle(def_h)],
        },
    );
    let mut member_count = 0usize;
    for (&src_h, ent) in cloned {
        if hidden.contains(&src_h) {
            continue;
        }
        let mut copy = ent.clone();
        let c = copy.common_mut();
        c.handle = Handle::NULL;
        c.owner_handle = anon_h;
        c.reactors.clear();
        c.xdictionary_handle = None;
        c.raw_record = None;
        doc.add_entity(copy).map_err(|e| invalid(e.to_string()))?;
        member_count += 1;
    }
    Ok((anon_name, member_count))
}

fn validate_dyn_target(doc: &CadDocument, insert_h: Handle) -> Result<(String, f64), CadError> {
    let ent = doc.get_entity(insert_h).ok_or_else(|| invalid("unknown edit target"))?;
    super::transforms::unlocked_on_layout(doc, ent).map_err(invalid)?;
    let ins = cad_kernel::as_insert(ent).ok_or_else(|| invalid("dynamic_params requires INSERT"))?;
    if ins.is_minsert() {
        return Err(invalid("dynamic_params does not support MINSERT arrays"));
    }
    let sx = ins.x_scale().abs();
    let sy = ins.y_scale().abs();
    if (sx - sy).abs() > 1e-10 * sx.max(1.0) {
        return Err(invalid("dynamic_params requires uniform INSERT scale"));
    }
    Ok((ins.block_name.clone(), sx))
}

pub(super) fn apply_dynamic_params(
    doc: &mut CadDocument,
    batch: &mut Batch,
    insert_h: Handle,
    params: &BTreeMap<String, Value>,
) -> Result<(), CadError> {
    if params.is_empty() {
        return Err(invalid("dynamic_params cannot be empty"));
    }
    let (blk_name, scale_x) = validate_dyn_target(doc, insert_h)?;
    let br = doc.block_records.get(&blk_name).ok_or_else(|| invalid("missing block definition"))?;
    if br.flags.is_external || crate::fidelity_ext::is_xref_block(br) {
        return Err(invalid("external reference blocks do not support dynamic_params"));
    }
    let def_h = doc
        .dynamic_block_definition(br.handle)
        .or_else(|| doc.is_dynamic_block(br.handle).then_some(br.handle))
        .ok_or_else(|| invalid(format!("block '{blk_name}' is not a dynamic block")))?;
    let def_record = doc
        .block_records
        .iter()
        .find(|r| r.handle == def_h)
        .cloned()
        .ok_or_else(|| invalid("missing canonical dynamic block definition"))?;
    let graph = find_block_graph(doc, def_h).ok_or_else(|| invalid("missing dynamic evaluation graph"))?;
    let props = doc
        .dynamic_block_properties(def_h, Some(insert_h))
        .map_err(|e| invalid(e.to_string()))?;

    let mut cloned: BTreeMap<Handle, EntityType> = def_record
        .entity_handles
        .iter()
        .filter_map(|&eh| doc.get_entity(eh).map(|e| (eh, e.clone())))
        .collect();
    let mut hidden_handles: HashSet<Handle> = HashSet::new();
    let mut pending_xrecords: Vec<(i32, Vec<XRecordEntry>)> = Vec::new();
    for (key, val) in params {
        let prop = props
            .iter()
            .find(|p| p.name.eq_ignore_ascii_case(key))
            .ok_or_else(|| invalid(format!("unknown dynamic parameter '{key}'")))?;
        if prop.read_only {
            return Err(invalid(format!("dynamic parameter '{key}' is read-only")));
        }
        check_allowed(&prop.allowed_values, val, &prop.name)?;
        let Some(obj) = doc.objects.get(&prop.parameter_handle) else {
            return Err(invalid(format!("missing object for dynamic parameter '{}'", prop.name)));
        };
        match obj {
            ObjectType::BlockVisibilityParameter(vp) => {
                let target_name = val
                    .as_str()
                    .ok_or_else(|| invalid(format!("visibility parameter '{}' expects string", prop.name)))?;
                let st = vp
                    .states
                    .iter()
                    .find(|s| s.name == target_name)
                    .ok_or_else(|| invalid(format!("unknown visibility state '{target_name}'")))?;
                for &bh in &vp.all_blocks {
                    if !st.visible_blocks.contains(&bh) {
                        hidden_handles.insert(bh);
                    }
                }
                pending_xrecords.push((
                    vp.eval_node_id,
                    vec![XRecordEntry::new(1, XRecordValue::String(target_name.to_owned()))],
                ));
            }
            ObjectType::DynamicBlock(db) => match &db.data {
                DynamicBlockData::LinearParameter(_) => {
                    let dist = val
                        .as_f64()
                        .ok_or_else(|| invalid(format!("linear parameter '{}' expects number", prop.name)))?;
                    if let Some(rec) = eval_linear_param(doc, &graph, &mut cloned, prop.parameter_handle, dist / scale_x.max(1e-12)) {
                        pending_xrecords.push(rec);
                    }
                }
                DynamicBlockData::FlipParameter(_) => {
                    pending_xrecords.push(eval_flip_param(doc, &graph, &mut cloned, prop.parameter_handle, val)?);
                }
                DynamicBlockData::RotationParameter(_) => {
                    let rad = val
                        .as_f64()
                        .ok_or_else(|| invalid(format!("rotation parameter '{}' expects radians", prop.name)))?;
                    if let Some(rec) = eval_rotation_param(doc, &graph, &mut cloned, prop.parameter_handle, rad) {
                        pending_xrecords.push(rec);
                    }
                }
                _ => return Err(invalid(format!("unsupported dynamic parameter type for '{}'", prop.name))),
            },
            _ => return Err(invalid(format!("unsupported object for dynamic parameter '{}'", prop.name))),
        }
    }

    let (anon_name, member_count) = clone_anon_block_with_tag(doc, def_h, &cloned, &hidden_handles)?;
    let xdic_h = doc.ensure_extension_dictionary(insert_h);
    let rep_h = ensure_subdict(doc, xdic_h, "AcDbBlockRepresentation");
    let app_h = ensure_subdict(doc, rep_h, "AppDataCache");
    let enh_h = ensure_subdict(doc, app_h, "ACAD_ENHANCEDBLOCKDATA");
    for (node_id, entries) in pending_xrecords {
        write_param_xrecord(doc, enh_h, node_id, entries);
    }
    if let Some(ins) = doc.get_entity_mut(insert_h).and_then(cad_kernel::expander::as_insert_mut) {
        ins.block_name = anon_name.clone();
        ins.common.raw_record = None;
    }
    let key = anon_name.to_lowercase();
    batch.added_blocks.insert(key.clone());
    batch.costs.insert(key, member_count);
    batch.modified.insert(insert_h);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use acadrust::{
        entities::{Insert, Line},
        objects::{BlockElement, BlockEvalExpression, BlockLinearParameter, BlockParameter, BlockTwoPointParameter, BlockVisibilityParameter, BlockVisibilityState},
        tables::BlockRecord,
    };

    #[test]
    fn visibility_and_linear_params_create_anonymous_block_and_roundtrip_cache() {
        let mut doc = CadDocument::new();
        let def_h = block_record(&mut doc, "DYN_DOOR", false).expect("block");
        let l1_h = doc
            .add_entity({
                let mut l = Line::from_coords(0.0, 0.0, 0.0, 800.0, 0.0, 0.0);
                l.common.owner_handle = def_h;
                EntityType::Line(l)
            })
            .expect("l1");
        let l2_h = doc
            .add_entity({
                let mut l = Line::from_coords(0.0, 0.0, 0.0, 0.0, 800.0, 0.0);
                l.common.owner_handle = def_h;
                EntityType::Line(l)
            })
            .expect("l2");

        let vis_h = doc.allocate_handle();
        let mut vp = BlockVisibilityParameter::default();
        vp.handle = vis_h;
        vp.eval_node_id = 1;
        vp.name = "Swing".to_owned();
        vp.all_blocks = vec![l1_h, l2_h];
        vp.states = vec![
            BlockVisibilityState { name: "Single".into(), visible_blocks: vec![l1_h], visible_params: vec![] },
            BlockVisibilityState { name: "Double".into(), visible_blocks: vec![l1_h, l2_h], visible_params: vec![] },
        ];
        doc.objects.insert(vis_h, ObjectType::BlockVisibilityParameter(Box::new(vp)));

        let lin_h = doc.allocate_handle();
        let mut lp = BlockLinearParameter::default();
        lp.distance_name = "Width".to_owned();
        lp.parameter = BlockTwoPointParameter {
            parameter: BlockParameter {
                element: BlockElement {
                    eval: BlockEvalExpression { node_id: 2, ..Default::default() },
                    ..Default::default()
                },
                show_properties: true,
                ..Default::default()
            },
            definition_base_point: Vector3::new(0.0, 0.0, 0.0),
            definition_end_point: Vector3::new(800.0, 0.0, 0.0),
            ..Default::default()
        };
        let mut lin_obj = DynamicBlockObject::new("BLOCKLINEARPARAMETER", "AcDbBlockLinearParameter");
        lin_obj.handle = lin_h;
        lin_obj.data = DynamicBlockData::LinearParameter(Box::new(lp));
        doc.objects.insert(lin_h, ObjectType::DynamicBlock(lin_obj));

        let graph_h = doc.allocate_handle();
        let mut graph = BlockEvaluationGraph::default();
        graph.nodes.push(acadrust::objects::BlockEvaluationNode { id: 1, expression: vis_h, ..Default::default() });
        graph.nodes.push(acadrust::objects::BlockEvaluationNode { id: 2, expression: lin_h, ..Default::default() });
        let mut gobj = DynamicBlockObject::new("ACAD_EVALUATION_GRAPH", "AcDbEvalGraph");
        gobj.handle = graph_h;
        gobj.data = DynamicBlockData::EvaluationGraph(graph);
        doc.objects.insert(graph_h, ObjectType::DynamicBlock(gobj));

        let xdic_h = doc.ensure_extension_dictionary(def_h);
        if let Some(ObjectType::Dictionary(d)) = doc.objects.get_mut(&xdic_h) {
            d.set("ACAD_ENHANCEDBLOCK".to_owned(), graph_h);
        }

        let model_h = doc.block_records.get("*Model_Space").expect("model").handle;
        let ins_h = doc
            .add_entity({
                let mut i = Insert::new("DYN_DOOR", Vector3::ZERO);
                i.common.owner_handle = model_h;
                EntityType::Insert(i)
            })
            .expect("insert");

        let mut batch = Batch::new();
        let mut params = BTreeMap::new();
        params.insert("Swing".to_owned(), Value::String("Single".to_owned()));
        params.insert("Width".to_owned(), serde_json::json!(1200.0));
        apply_dynamic_params(&mut doc, &mut batch, ins_h, &params).expect("apply dynamic params");

        let EntityType::Insert(after_ins) = doc.get_entity(ins_h).expect("after") else {
            panic!("expected insert");
        };
        assert!(after_ins.block_name.starts_with("*U"), "got {}", after_ins.block_name);
        let anon: &BlockRecord = doc.block_records.get(&after_ins.block_name).expect("anon br");
        assert!(anon.flags.anonymous);
        assert_eq!(anon.entity_handles.len(), 1);

        let props = doc.dynamic_block_properties(def_h, Some(ins_h)).expect("props");
        let swing = props.iter().find(|p| p.name == "Swing").expect("swing");
        assert_eq!(swing.value, BlockEvalValue::Text("Single".into()));
        let width = props.iter().find(|p| p.name == "Width").expect("width");
        match width.value {
            BlockEvalValue::Real(v) => assert!((v - 1200.0).abs() < 1e-6, "width={v}"),
            ref other => panic!("unexpected width {other:?}"),
        }
    }
}
