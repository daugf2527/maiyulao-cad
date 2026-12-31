//! Native operations never write flattened geometry back to the document.
use super::{entities::point, schema::Point};
use crate::expander::{as_insert_mut, resolve_insert_block};
use crate::geometry_core::extrusion_thickness;
use acadrust::objects::{Dictionary, ObjectType};
use acadrust::{types::Transform, EntityType};
use acadrust::{CadDocument, Handle, Vector3};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashSet;

#[derive(Clone, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Operation {
    MoveInsert {
        handle_hex: String,
        block: String,
        delta: Point,
    },
    Move {
        #[serde(default)]
        on_association: super::erase::Policy,
        handle_hex: String,
        etype: String,
        block: Option<String>,
        delta: Point,
    },
    Copy {
        handle_hex: String,
        etype: String,
        block: Option<String>,
        delta: Point,
    },
    Rotate {
        handle_hex: String,
        etype: String,
        block: Option<String>,
        center: Point,
        angle_deg: f64,
    },
    Scale {
        handle_hex: String,
        etype: String,
        block: Option<String>,
        center: Point,
        factor: f64,
    },
    Delete {
        #[serde(default)]
        on_association: super::erase::Policy,
        handle_hex: String,
        etype: String,
        block: Option<String>,
    },
}

#[derive(Clone)]
pub(super) struct Change {
    handle: Handle,
    action: Operation,
    before: std::sync::Arc<EntityType>,
}

/// Actual native handles produced by the edit, independent of receipt formatting.
pub(super) enum Outcome {
    InPlace(Handle),
    Copied { source: Handle, new: Handle },
    Deleted(Handle),
}

impl Operation {
    fn detach(&self) -> bool {
        use super::erase::Policy::Detach;
        matches!(
            self,
            Self::Delete { on_association: Detach, .. }
                | Self::Move { on_association: Detach, .. }
        )
    }

    fn takes_leaders(&self) -> bool {
        matches!(self, Self::Delete { .. } | Self::Move { .. } | Self::Copy { .. })
    }

    fn target(&self) -> (&str, &str, Option<&str>) {
        use Operation::*;
        match self {
            MoveInsert {
                handle_hex, block, ..
            } => (handle_hex, "INSERT", Some(block)),
            Move {
                handle_hex,
                etype,
                block,
                ..
            }
            | Copy {
                handle_hex,
                etype,
                block,
                ..
            }
            | Rotate {
                handle_hex,
                etype,
                block,
                ..
            }
            | Scale {
                handle_hex,
                etype,
                block,
                ..
            }
            | Delete {
                on_association: _,
                handle_hex,
                etype,
                block,
            } => (handle_hex, etype, block.as_deref()),
        }
    }
    fn similarity(&self) -> Option<super::associative::Similarity> {
        use Operation::*;
        match *self {
            MoveInsert { delta, .. } | Move { delta, .. } if delta != [0., 0.] => {
                Some(super::associative::Similarity::translate(delta))
            }
            Rotate {
                angle_deg, center, ..
            } if angle_deg % 360. != 0. => {
                Some(super::associative::Similarity::rotate(center, angle_deg))
            }
            Scale { factor, center, .. } if factor > 0. && factor != 1. => {
                Some(super::associative::Similarity::scale(center, factor))
            }
            _ => None,
        }
    }
    fn matrix(&self) -> Result<Option<Transform>, String> {
        use Operation::*;
        Ok(Some(match *self {
            MoveInsert { delta, .. } | Move { delta, .. } | Copy { delta, .. }
                if delta != [0., 0.] =>
            {
                Transform::from_translation(point(delta))
            }
            Rotate {
                angle_deg, center, ..
            } if angle_deg % 360. != 0. => Transform::from_rotation_with_origin(
                Vector3::UNIT_Z,
                (angle_deg % 360.).to_radians(),
                point(center),
            ),
            Scale { factor, center, .. } if factor > 0. && factor != 1. => {
                Transform::from_scaling_with_origin(
                    Vector3::new(factor, factor, factor),
                    point(center),
                )
            }
            Delete { .. } => return Ok(None),
            _ => {
                return Err(
                    "expected nonzero displacement, rotation or positive non-unit scale".into(),
                )
            }
        }))
    }
}
pub(super) fn validate(
    doc: &CadDocument,
    e: &EntityType,
    etype: &str,
    block: Option<&str>,
) -> Result<(), String> {
    validate_action(doc, e, etype, block, false)
}
fn validate_action(
    doc: &CadDocument,
    e: &EntityType,
    etype: &str,
    block: Option<&str>,
    in_place: bool,
) -> Result<(), String> {
    if cad_kernel::as_insert(e).is_some_and(|ins| ins.has_attributes()) {
        return Err(
            "expected a static XY INSERT with exact block name and no attributes or array".into(),
        );
    }
    placement(doc, e, etype, block, in_place)
}
pub(super) fn validate_placement(
    doc: &CadDocument,
    e: &EntityType,
    etype: &str,
    block: Option<&str>,
) -> Result<(), String> {
    placement(doc, e, etype, block, false)
}

fn level_line(e: &EntityType) -> bool {
    matches!(e, EntityType::Line(line)
        if line.normal == Vector3::UNIT_Z
            && line.start.z.is_finite()
            && line.start.z == line.end.z)
}

pub(super) fn validate_transform(doc: &CadDocument, e: &EntityType) -> Result<(), String> {
    if level_line(e) {
        return validate_owner(doc, e, true);
    }
    if super::leaders::is_leader(e) {
        super::leaders::scale_blocker(e).map_or(Ok(()), Err)?;
        validate_owner(doc, e, true)?;
        return super::leaders::move_blocker(doc, e).map_or(Ok(()), Err);
    }
    let ins = cad_kernel::as_insert(e);
    validate_action(
        doc,
        e,
        e.as_entity().entity_type(),
        ins.map(|i| i.block_name.as_str()),
        true,
    )
}

/// Checks for an edit that only changes the layer, color, linetype or lineweight. The object
/// stays where it is, so its links, its plane and its block do not matter. The readback still
/// compares all of them with the source.
pub(super) fn validate_appearance(doc: &CadDocument, e: &EntityType) -> Result<(), String> {
    unlocked_on_layout(doc, e)?;
    match e {
        EntityType::Hatch(hatch) if !hatch.is_mpolygon => Ok(()),
        EntityType::Dimension(_)
        | EntityType::Point(_)
        | EntityType::Wipeout(_)
        | EntityType::Line(_)
        | EntityType::LwPolyline(_)
        | EntityType::Circle(_)
        | EntityType::Arc(_)
        | EntityType::Ellipse(_)
        | EntityType::Spline(_)
        | EntityType::Text(_)
        | EntityType::MText(_)
        | EntityType::Leader(_) => Ok(()),
        EntityType::MultiLeader(_) => super::leaders::scale_blocker(e).map_or(Ok(()), Err),
        _ if cad_kernel::is_insert(e) => Ok(()),
        _ => Err(format!("unsupported entity {} for set", e.as_entity().entity_type())),
    }
}

pub(super) fn unlocked_on_layout(doc: &CadDocument, e: &EntityType) -> Result<(), String> {
    let c = e.common();
    if super::layout_space::of(doc, e).is_none() {
        return Err("expected a top-level entity of Model or a sheet".into());
    }
    if matches!(e, EntityType::Viewport(_)) {
        return Err("unsupported XY entity: VIEWPORT is protected".into());
    }
    if doc.layers.get(&c.layer).is_none_or(|l| l.is_locked()) {
        return Err(format!("locked or missing layer {}", c.layer));
    }
    Ok(())
}

fn placement(
    doc: &CadDocument,
    e: &EntityType,
    etype: &str,
    block: Option<&str>,
    in_place: bool,
) -> Result<(), String> {
    validate_owner(doc, e, in_place)?;
    validate_shape(doc, e, etype, block, in_place)
}

// Empty extension dictionaries carry ownership but no geometry-dependent data.
// Preserve them on in-place static INSERT transforms only. Never duplicate or
// orphan an existing dictionary through COPY, DELETE or replacement.
fn empty_insert_dictionary<'a>(doc: &'a CadDocument, e: &EntityType) -> Option<&'a Dictionary> {
    let insert = cad_kernel::as_insert(e)?;
    let block = resolve_insert_block(doc, insert)?;
    let c = e.common();
    let id = c.xdictionary_handle?;
    let ObjectType::Dictionary(dict) = doc.objects.get(&id)? else {
        return None;
    };
    (!id.is_null()
        && id != c.handle
        && !block.flags.is_external
        && !crate::fidelity_ext::is_xref_block(block)
        && dict.handle == id
        && dict.owner == c.handle
        && dict.hard_owner
        && dict.entries.is_empty()
        && dict.hard_owner_entries.is_empty()
        && dict.reactors.is_empty()
        && dict.xdictionary_handle.is_none()
        && doc.extension_dictionary_handle(id).is_none()
        && doc.object_xdata(id).is_none()
        && doc.object_reactors(id).is_empty())
        .then_some(dict)
}

pub(super) fn verify_actions(
    actions: &[Change],
    original: &CadDocument,
    read: &CadDocument,
) -> Result<(), crate::CadError> {
    let mut owned = std::collections::HashMap::new();
    for op in actions {
        op.verify(read).map_err(crate::CadError::lossy_write_refused)?;
        let Some(id) = op.before.common().xdictionary_handle else { continue };
        if matches!(op.before.as_ref(), EntityType::Dimension(_)) {
            if original.objects.get(&id) != read.objects.get(&id)
                || read.get_entity(op.handle).and_then(|e| e.common().xdictionary_handle) != Some(id)
            {
                return Err(crate::CadError::lossy_write_refused(format!(
                    "extension dictionary {id} changed on moved dimension"
                )));
            }
            owned.insert(id, op.handle);
            continue;
        }
        let before = empty_insert_dictionary(original, &op.before);
        let saved = read.get_entity(op.handle).and_then(|e| empty_insert_dictionary(read, e));
        if before.is_none() || before != saved {
            return Err(crate::CadError::lossy_write_refused(format!(
                "extension dictionary {id} changed on transformed insert"
            )));
        }
        owned.insert(id, op.handle);
    }
    if !owned.is_empty() {
        for doc in [original, read] {
            for e in doc.entities() {
                let c = e.common();
                if let Some(id) = c.xdictionary_handle {
                    if owned.get(&id).is_some_and(|owner| *owner != c.handle) {
                        return Err(crate::CadError::lossy_write_refused(format!(
                            "shared extension dictionary {id}"
                        )));
                    }
                }
            }
        }
    }
    Ok(())
}

pub(super) fn validate_owner(
    doc: &CadDocument,
    e: &EntityType,
    in_place: bool,
) -> Result<(), String> {
    check_owner(doc, e, in_place, false)
}

fn check_owner(doc: &CadDocument, e: &EntityType, in_place: bool, move_line: bool) -> Result<(), String> {
    let c = e.common();
    unlocked_on_layout(doc, e)?;
    if let Some(id) = c.xdictionary_handle {
        if !in_place || empty_insert_dictionary(doc, e).is_none() {
            return Err(format!("protected extension dictionary {id}"));
        }
    }
    for &id in &c.reactors {
        // A GROUP stores membership, not geometry. Copies and replacements
        // must never inherit its reactor without updating the reverse link.
        if in_place
            && (doc
                .get_group_by_handle(id)
                .is_some_and(|g| g.entities.contains(&c.handle))
                || super::associative::allows_boundary_reactor_locally(doc, c.handle, id)
                || move_line && super::dim_links::references(doc, id, c.handle))
        {
            continue;
        }
        return Err(format!(
            "protected reactor {:X} ({}) on {:X}; query --dependencies {:X}",
            id.value(),
            super::dependencies::reactor_kind(doc, id),
            c.handle.value(),
            c.handle.value()
        ));
    }
    Ok(())
}

fn validate_shape(
    doc: &CadDocument,
    e: &EntityType,
    etype: &str,
    block: Option<&str>,
    in_place: bool,
) -> Result<(), String> {
    let c = e.common();
    if let Some(ins) = cad_kernel::as_insert(e) {
        let br = resolve_insert_block(doc, ins).ok_or("missing block definition")?;
        if etype != "INSERT"
            || block != Some(ins.block_name.as_str())
            || br.is_anonymous()
            || crate::fidelity_ext::is_xref_block(br)
            || doc.is_dynamic_block(br.handle)
            || ins.is_minsert()
            || ins.normal != Vector3::UNIT_Z
        {
            return Err(
                "expected a static XY INSERT with exact block name and no attributes or array"
                    .into(),
            );
        }
        return Ok(());
    }
    let valid = match e {
        EntityType::Point(v) => v.location.z == 0.,
        EntityType::Wipeout(v) => {
            v.insertion_point.z == 0. && v.u_vector.z == 0. && v.v_vector.z == 0.
        }
        EntityType::Line(v) => v.normal == Vector3::UNIT_Z && v.start.z == 0. && v.end.z == 0.,
        EntityType::LwPolyline(v) => v.normal == Vector3::UNIT_Z && v.elevation == 0.,
        EntityType::Circle(v) => v.normal == Vector3::UNIT_Z && v.center.z == 0.,
        EntityType::Arc(v) => v.normal == Vector3::UNIT_Z && v.center.z == 0.,
        EntityType::Text(v) => v.normal == Vector3::UNIT_Z && v.insertion_point.z == 0.,
        EntityType::Ellipse(v) => {
            v.normal == Vector3::UNIT_Z && v.center.z == 0. && v.major_axis.z == 0.
        }
        EntityType::MText(v) => v.normal == Vector3::UNIT_Z && v.insertion_point.z == 0.,
        EntityType::Spline(v) => v
            .control_points
            .iter()
            .chain(&v.fit_points)
            .all(|p| p.z == 0.),
        EntityType::Hatch(v) => {
            !v.is_mpolygon
                && v.normal == Vector3::UNIT_Z
                && v.elevation == 0.
                && ((!v.is_associative && v.paths.iter().all(|p| p.boundary_handles.is_empty()))
                    || (in_place
                        && super::associative::local_associative_hatch_boundaries(doc, c.handle)
                            .is_some()))
        }
        _ => false,
    };
    if !valid || block.is_some() || e.as_entity().entity_type() != etype {
        return Err("unsupported XY entity or incorrect etype".into());
    }
    Ok(())
}
// An anonymous hatch block can consist solely of private linework. Move
// its reference without expanding it or editing the shared definition.
fn static_hatch_reference(doc: &CadDocument, e: &EntityType, block: Option<&str>) -> bool {
    let Some(ins) = cad_kernel::as_insert(e) else {
        return false;
    };
    let Some(br) = resolve_insert_block(doc, ins) else {
        return false;
    };
    let c = &ins.common;
    br.is_anonymous()
        && br.name.starts_with("*X")
        && block == Some(ins.block_name.as_str())
        && ins.block_name == br.name
        && !br.flags.is_external
        && !crate::fidelity_ext::is_xref_block(br)
        && !ins.has_attributes()
        && !ins.is_minsert()
        && ins.normal == Vector3::UNIT_Z
        && c.xdictionary_handle.is_none()
        && c.reactors.is_empty()
        && doc.dynamic_definition_for_insert(c.handle) == Some(br.handle)
        && cad_kernel::expander::resolve_dynamic_block_definition(doc, br.handle).is_none()
        && doc.extension_dictionary_handle(br.handle).is_none()
        && doc.object_xdata(br.handle).is_none()
        && !br.entity_handles.is_empty()
        && br.entity_handles.iter().all(|&id| {
            matches!(doc.get_entity(id), Some(EntityType::Line(l))
                if l.common.owner_handle == br.handle && l.common.reactors.is_empty()
                    && l.common.xdictionary_handle.is_none())
        })
}

// Only an in-place translation keeps the existing ATTRIB sequence and
// both text alignment points without having to rebuild the block definition.
fn validate_attributes(doc: &CadDocument, e: &EntityType) -> Result<(), String> {
    let ins = cad_kernel::as_insert(e).ok_or("expected INSERT")?;
    super::attributes::placement(doc, ins.common.handle)?;
    let mut seen = HashSet::new();
    for attr in &ins.attributes {
        let c = &attr.common;
        if c.owner_handle != ins.common.handle
            || c.handle.is_null()
            || !seen.insert(c.handle)
            || attr.normal != Vector3::UNIT_Z
            || attr.value.contains("%<")
        {
            return Err("unsupported or protected attribute".into());
        }
    }
    Ok(())
}

// Translation in the +Z plane does not require a zero elevation. Other
// operations keep their own placement restrictions.
fn planar_move(e: &EntityType) -> bool {
    match e {
        EntityType::Arc(a) => a.normal == Vector3::UNIT_Z && a.center.z.is_finite(),
        EntityType::Text(t) => {
            t.normal == Vector3::UNIT_Z
                && t.insertion_point.z.is_finite()
                && t.alignment_point.is_none_or(|p| p.z.is_finite())
        }
        EntityType::MText(t) => t.normal == Vector3::UNIT_Z && t.insertion_point.z.is_finite(),
        _ => false,
    }
}

fn preserved_move(source: &EntityType, saved: &EntityType, delta: Point) -> bool {
    let moved = |p: Vector3, q: Vector3| {
        p.z == q.z
            && (delta[0] == 0. || p.x != q.x)
            && (delta[1] == 0. || p.y != q.y)
            && crate::writeback::near(p + point(delta), q)
    };
    let valid = match (source, saved) {
        (EntityType::Arc(a), EntityType::Arc(b)) => moved(a.center, b.center),
        (EntityType::Text(a), EntityType::Text(b)) => {
            moved(a.insertion_point, b.insertion_point)
                && a.alignment_point.is_none_or(|p| b.alignment_point.is_some_and(|q| moved(p, q)))
        }
        (EntityType::MText(a), EntityType::MText(b)) => moved(a.insertion_point, b.insertion_point),
        _ => false,
    };
    let mut expected = source.clone();
    expected.translate(point(delta));
    valid && crate::writeback::same_geometry_payload(&expected, saved)
}

impl Change {
    pub(super) fn detach_target(&self) -> Option<Handle> {
        self.action.detach().then_some(self.handle)
    }

    pub(super) fn deletion(&self) -> Option<Handle> {
        matches!(self.action, Operation::Delete { .. }).then_some(self.handle)
    }

    pub(super) fn modifies_original(&self) -> Option<Handle> {
        (!matches!(self.action, Operation::Copy { .. })).then_some(self.handle)
    }

    pub(super) fn similarity(&self) -> Option<super::associative::Similarity> {
        self.action.similarity()
    }

    pub(super) fn legacy(&self) -> bool {
        matches!(self.action, Operation::MoveInsert { .. })
    }
    pub(super) fn move_entity(
        doc: &mut CadDocument,
        target_handle: Handle,
        delta: Point,
    ) -> Result<(), crate::CadError> {
        let etype = doc
            .get_entity(target_handle)
            .ok_or_else(|| crate::CadError::invalid_args("unknown entity"))?
            .as_entity()
            .entity_type()
            .to_owned();
        let op = Operation::Move {
            on_association: super::erase::Policy::Reject,
            handle_hex: format!("{:X}", target_handle.value()),
            etype,
            block: None,
            delta,
        };
        let mut seen = HashSet::new();
        let change = Self::resolve(doc, op, &mut seen).map_err(crate::CadError::invalid_args)?;
        change.apply(doc).map(|_| ()).map_err(crate::CadError::invalid_args)
    }

    pub(super) fn check_move_target(
        doc: &CadDocument,
        target_handle: Handle,
        delta: Point,
    ) -> Result<(), crate::CadError> {
        let etype = doc
            .get_entity(target_handle)
            .ok_or_else(|| crate::CadError::invalid_args("unknown entity"))?
            .as_entity()
            .entity_type()
            .to_owned();
        let op = Operation::Move {
            on_association: super::erase::Policy::Reject,
            handle_hex: format!("{:X}", target_handle.value()),
            etype,
            block: None,
            delta,
        };
        let mut seen = HashSet::new();
        Self::resolve(doc, op, &mut seen)
            .map(|_| ())
            .map_err(crate::CadError::invalid_args)
    }

    pub(super) fn resolve_readonly(doc: &CadDocument, raw: Value) -> Result<Handle, crate::CadError> {
        let op: Operation = serde_json::from_value(raw).map_err(|e| crate::CadError::invalid_args(e.to_string()))?;
        let mut seen = HashSet::new();
        Self::resolve(doc, op, &mut seen)
            .map(|c| c.handle)
            .map_err(crate::CadError::invalid_args)
    }

    pub(super) fn resolve(
        doc: &CadDocument,
        action: Operation,
        seen: &mut HashSet<Handle>,
    ) -> Result<Self, String> {
        let (hex, etype, block) = action.target();
        if hex.is_empty() || hex.len() > 16 || !hex.bytes().all(|c| c.is_ascii_hexdigit()) {
            return Err("invalid hexadecimal handle".into());
        }
        let handle = Handle::new(u64::from_str_radix(hex, 16).map_err(|_| "invalid handle")?);
        if handle.is_null() || !seen.insert(handle) {
            return Err("null or repeated handle".into());
        }
        let before = doc.get_entity_arc(handle).ok_or("unknown entity")?;
        let in_place = !matches!(action, Operation::Copy { .. } | Operation::Delete { .. });
        let translation = matches!(
            action,
            Operation::Move { .. } | Operation::MoveInsert { .. }
        );
        let joint = super::dim_links::joint::link(doc, handle).filter(|_| {
            translation && block.is_none() && etype == before.as_entity().entity_type()
        });
        let direct = match before.as_ref() {
            EntityType::Line(l) if etype == "LINE" => {
                l.start.z.is_finite() && l.end.z.is_finite() && l.normal == Vector3::UNIT_Z
            }
            EntityType::Circle(c) if etype == "CIRCLE" => {
                c.center.z.is_finite() && c.normal == Vector3::UNIT_Z
            }
            _ => translation && etype == before.as_entity().entity_type() && planar_move(&before),
        };
        if action.detach() {
            // Only release one verified reciprocal link. Retain the usual
            // owner, shape, dictionary and layer checks.
            let id = super::erase::reactor(doc, handle)?;
            if translation && (etype != "LINE" || !matches!(doc.get_entity(id), Some(EntityType::Hatch(_)))) {
                return Err("move with detach requires one LINE supporting a HATCH".into());
            }
            let mut independent = (*before).clone();
            independent.common_mut().reactors.clear();
            validate(doc, &independent, etype, block)?;
        } else if let Some(link) = joint {
            // The boundary check covers owner, layers, dictionary and both
            // reactors. The whole batch must still move as a rigid component.
            if !super::associative::allows_boundary_reactor_locally(doc, handle, link.hatch) {
                return Err("protected DIMASSOC or HATCH component".into());
            }
        } else if super::leaders::is_leader(&before) && action.takes_leaders() {
            if block.is_some() || etype != before.as_entity().entity_type() {
                return Err("unsupported XY entity or incorrect etype".into());
            }
            super::leaders::scale_blocker(&before).map_or(Ok(()), Err)?;
            validate_owner(doc, &before, in_place)?;
            let blocker = if matches!(action, Operation::Delete { .. }) {
                super::leaders::delete_blocker(doc, &before)
            } else {
                super::leaders::move_blocker(doc, &before)
            };
            if let Some(reason) = blocker {
                return Err(reason);
            }
        } else if ((translation || matches!(action, Operation::Delete { .. }))
            && block.is_none()
            && direct)
            || translation && etype == "INSERT" && static_hatch_reference(doc, &before, block)
        {
            check_owner(doc, &before, in_place, translation && etype == "LINE")?;
        } else if translation && cad_kernel::as_insert(&before).is_some_and(|i| i.has_attributes())
        {
            placement(doc, &before, etype, block, true)?;
            validate_attributes(doc, &before)?;
        } else {
            validate_action(doc, &before, etype, block, in_place)?;
        }
        action.matrix()?;
        Ok(Self {
            handle,
            action,
            before,
        })
    }
    pub(super) fn apply(&self, doc: &mut CadDocument) -> Result<(Value, Outcome), String> {
        use Operation::*;
        let (_, etype, _) = self.action.target();
        let hex = format!("{:X}", self.handle.value());
        let Some(matrix) = self.action.matrix()? else {
            doc.remove_entity(self.handle)
                .ok_or("missing delete target")?;
            return Ok((json!({"op":"delete","handle_hex":hex,"etype":etype}), Outcome::Deleted(self.handle)));
        };
        let old = doc.get_entity(self.handle).ok_or("missing source")?;
        let mut next = old.clone();
        // Native translation leaves the original arc angles and text axes intact.
        if let (
            EntityType::Dimension(_) | EntityType::Arc(_) | EntityType::Text(_) | EntityType::MText(_),
            Move { delta, .. },
        ) = (old, &self.action)
        {
            next.translate(point(*delta));
            next.common_mut().raw_record = None;
        } else if matches!(old, EntityType::Hatch(_)) {
            let translation = match self.action {
                MoveInsert { delta, .. } | Move { delta, .. } | Copy { delta, .. } => Some(delta),
                _ => None,
            };
            super::associative::apply_hatch_transform(old, &mut next, translation, &matrix);
        } else if let (true, Move { delta, .. } | Copy { delta, .. }) =
            (super::leaders::is_leader(old), &self.action)
        {
            next = super::leaders::translated(old, *delta).ok_or("unrepresentable displacement")?;
        } else {
            next.apply_transform(&matrix);
        }
        // Neither branch above moves the jog AutoCAD keeps as a plain point.
        if let EntityType::Dimension(dim) = &mut next {
            super::dim_jog::transform(dim, &matrix).map_err(|e| e.message().to_owned())?;
        }
        if let (EntityType::Spline(a), EntityType::Spline(b)) = (old, &next) {
            if !crate::writeback::same_spline_shape(a, b, |p| matrix.apply(p)) {
                return Err("LOSSY_WRITE_REFUSED: transformed spline control net mismatch".into());
            }
        }
        if let Scale { factor, .. } = self.action {
            // The pinned reader's transform updates the planar geometry only.
            // Derive from the source so a future upstream fix cannot double-scale.
            let thickness = extrusion_thickness(old) * factor;
            if !thickness.is_finite() || (thickness == 0. && extrusion_thickness(old) != 0.) {
                return Err("unrepresentable extrusion thickness".into());
            }
            match &mut next {
                EntityType::Line(v) => v.thickness = thickness,
                EntityType::LwPolyline(v) => v.thickness = thickness,
                EntityType::Circle(v) => v.thickness = thickness,
                EntityType::Arc(v) => v.thickness = thickness,
                EntityType::Text(v) => v.thickness = thickness,
                _ => {}
            }
        }
        if crate::text_decode::entity_has_invalid_coords(&next)
            || crate::writeback::same_geometry_payload(old, &next)
        {
            return Err("geometry unchanged or beyond coordinate precision".into());
        }
        let mut result = match self.action {
            Copy { delta, .. } => json!({"op":"copy","delta":delta}),
            Move { delta, .. } | MoveInsert { delta, .. } => json!({"op":"move","delta":delta}),
            Rotate {
                center, angle_deg, ..
            } => json!({"op":"rotate","center":center,"angle_deg":angle_deg}),
            Scale { center, factor, .. } => json!({"op":"scale","center":center,"factor":factor}),
            Delete { .. } => unreachable!(),
        };
        result["handle_hex"] = json!(hex);
        result["etype"] = json!(etype);
        if let Some(ins) = cad_kernel::as_insert(old) {
            let p = ins.insert_point;
            let q = as_insert_mut(&mut next).ok_or("lost INSERT")?.insert_point;
            if !q.x.is_finite() || !q.y.is_finite() || !q.z.is_finite() {
                return Err("invalid coordinates".into());
            }
            if let MoveInsert { delta, .. } | Move { delta, .. } | Copy { delta, .. } = self.action
            {
                if (delta[0] != 0. && p.x == q.x) || (delta[1] != 0. && p.y == q.y) {
                    return Err("unrepresentable displacement".into());
                }
                // Translation preserves signed scales and the original angle representation.
                let moved = as_insert_mut(&mut next).ok_or("missing reference")?;
                let common = moved.common.clone();
                *moved = ins.clone();
                moved.common = common;
                moved.insert_point = q;
                for attr in &mut moved.attributes {
                    use acadrust::entities::Entity;
                    // Left/baseline ATTRIB has no second alignment point in DWG.
                    let alignment = attr.alignment_point;
                    attr.translate(point(delta));
                    if attr.horizontal_alignment.to_value() == 0
                        && attr.vertical_alignment.to_value() == 0
                    {
                        attr.alignment_point = alignment;
                    }
                    attr.common.raw_record = None;
                }
            }
            if self.legacy() {
                result = json!({"op":"move_insert","handle_hex":hex,"block":ins.block_name,"from":[p.x,p.y],"to":[q.x,q.y]})
            }
        }
        if matches!(self.action, Copy { .. }) {
            next.common_mut().handle = Handle::NULL;
            let h = doc.add_entity(next).map_err(|e| e.to_string())?;
            result["new_handle_hex"] = json!(format!("{:X}", h.value()));
            Ok((result, Outcome::Copied { source: self.handle, new: h }))
        } else {
            *doc.get_entity_mut(self.handle).ok_or("lost target")? = next;
            Ok((result, Outcome::InPlace(self.handle)))
        }
    }
    pub(super) fn verify(&self, read: &CadDocument) -> Result<(), String> {
        if let Operation::Scale { factor, .. } = self.action {
            let before = self.before.as_ref();
            let after = read.get_entity(self.handle).ok_or("missing scale target")?;
            let scaled = |a: f64, b: f64| {
                let expected = a * factor;
                expected.is_finite()
                    && b.is_finite()
                    && (expected - b).abs() <= 64. * f64::EPSILON * expected.abs()
            };
            let planar = match (before, after) {
                (EntityType::Circle(a), EntityType::Circle(b)) => scaled(a.radius, b.radius),
                (EntityType::Arc(a), EntityType::Arc(b)) => scaled(a.radius, b.radius),
                (EntityType::Text(a), EntityType::Text(b)) => scaled(a.height, b.height),
                (EntityType::MText(a), EntityType::MText(b)) => scaled(a.height, b.height),
                (EntityType::LwPolyline(a), EntityType::LwPolyline(b)) => {
                    scaled(a.constant_width, b.constant_width)
                }
                _ => true,
            };
            if !planar || !scaled(extrusion_thickness(before), extrusion_thickness(after)) {
                return Err("LOSSY_WRITE_REFUSED: output dimensions do not match scale".into());
            }
        }
        // The readback compares the common data without extended data, so check
        // the jog AutoCAD keeps as a plain point on its own.
        if let (EntityType::Dimension(before), Some(matrix), Some(_)) =
            (self.before.as_ref(), self.action.matrix()?, self.modifies_original())
        {
            if let Some(at) = super::dim_jog::position(before) {
                let saved = match read.get_entity(self.handle) {
                    Some(EntityType::Dimension(d)) => super::dim_jog::position(d),
                    _ => None,
                };
                if !saved.is_some_and(|q| crate::writeback::near(matrix.apply(at), q)) {
                    return Err("LOSSY_WRITE_REFUSED: dimension jog did not follow its dimension".into());
                }
            }
        }
        if matches!(self.action, Operation::Delete { .. }) && read.get_entity(self.handle).is_some()
        {
            return Err("LOSSY_WRITE_REFUSED: delete lost".into());
        }
        if let Operation::MoveInsert { delta, .. } | Operation::Move { delta, .. } = self.action {
            if planar_move(&self.before)
                && !read
                    .get_entity(self.handle)
                    .is_some_and(|saved| preserved_move(&self.before, saved, delta))
            {
                return Err("LOSSY_WRITE_REFUSED: planar displacement or shape changed".into());
            }
            if let EntityType::Line(line) = self.before.as_ref() {
                let Some(EntityType::Line(saved)) = read.get_entity(self.handle) else {
                    return Err("missing moved line".into());
                };
                if saved.start.z != line.start.z || saved.end.z != line.end.z {
                    return Err("LOSSY_WRITE_REFUSED: line elevation changed".into());
                }
            }
            if let Some(i) = cad_kernel::as_insert(&self.before) {
                let p = i.insert_point;
                let q = read
                    .get_entity(self.handle)
                    .and_then(cad_kernel::as_insert)
                    .ok_or("missing insert")?
                    .insert_point;
                if (delta[0] != 0. && p.x == q.x) || (delta[1] != 0. && p.y == q.y) {
                    return Err("LOSSY_WRITE_REFUSED: move lost at output precision".into());
                }
            }
        }
        Ok(())
    }
}
