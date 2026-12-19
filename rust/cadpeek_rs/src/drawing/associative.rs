//! Lossless associative HATCH boundary co-transformation and propagation.
//!
//! An associative Model-space HATCH (`is_associative == true`) stores explicit
//! `boundary_handles` on its boundary paths while each boundary entity carries a
//! reciprocal `{ACAD_REACTORS -> hatch_handle}` link.
//!
//! Safety & conservation rules:
//! 1. Never strip `is_associative`, `boundary_handles`, or `{ACAD_REACTORS}`.
//! 2. Require exact reciprocity (`ReactorsPointingTo(H) == BoundaryHandlesOf(H)`),
//!    unlocked layers, top-level `*Model_Space` ownership, planar XY geometry, and
//!    zero external parameter / `AssocDependency` drivers on `H` or its boundaries.
//! 3. Require coherent in-place similarity transforms (`move`, `rotate`, uniform
//!    positive `scale`): every boundary entity in `B(H)` must receive the exact
//!    same similarity transform in the transaction batch. Partial boundary edits,
//!    mismatched transforms, copies, deletions, trims, splits, or endpoint-only
//!    `set` edits are refused before publication.
//! 4. Automatically propagate that identical similarity transform once to `H`
//!    (or verify a matching explicit transform on `H` without double-applying),
//!    record `H` in `batch.modified` + `batch.propagated_hatches`, set
//!    `batch.associations_updated = true`, and verify reciprocal links + area
//!    scaling on fresh disk readback.

use super::{
    batch::{hex, Batch},
    entities::point,
    schema::Point,
};
use crate::writeback::references;
use acadrust::{
    entities::Entity,
    objects::ObjectType,
    types::Transform,
    CadDocument, EntityType, Handle, Vector3,
};
use std::collections::{BTreeSet, HashMap, HashSet};

fn norm_zero(v: f64) -> f64 {
    if v == 0. {
        0.
    } else {
        v
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Similarity {
    Translate(Point),
    Rotate { center: Point, angle_deg: f64 },
    Scale { center: Point, factor: f64 },
}

impl Similarity {
    pub fn translate(delta: Point) -> Self {
        Self::Translate([norm_zero(delta[0]), norm_zero(delta[1])])
    }

    pub fn rotate(center: Point, angle_deg: f64) -> Self {
        Self::Rotate {
            center: [norm_zero(center[0]), norm_zero(center[1])],
            angle_deg: norm_zero(angle_deg.rem_euclid(360.)),
        }
    }

    pub fn scale(center: Point, factor: f64) -> Self {
        Self::Scale {
            center: [norm_zero(center[0]), norm_zero(center[1])],
            factor,
        }
    }

    pub fn matrix(self) -> Transform {
        match self {
            Self::Translate(delta) => Transform::from_translation(point(delta)),
            Self::Rotate { center, angle_deg } => Transform::from_rotation_with_origin(
                Vector3::UNIT_Z,
                angle_deg.to_radians(),
                point(center),
            ),
            Self::Scale { center, factor } => Transform::from_scaling_with_origin(
                Vector3::new(factor, factor, factor),
                point(center),
            ),
        }
    }

    fn area_factor(self) -> f64 {
        match self {
            Self::Translate(_) | Self::Rotate { .. } => 1.,
            Self::Scale { factor, .. } => factor * factor,
        }
    }
}

pub(super) fn format_handles(handles: &BTreeSet<Handle>) -> String {
    handles.iter().copied().map(hex).collect::<Vec<_>>().join(", ")
}

fn is_planar_xy_boundary_entity(e: &EntityType) -> bool {
    match e {
        EntityType::Line(v) => v.normal == Vector3::UNIT_Z && v.start.z == 0. && v.end.z == 0.,
        EntityType::LwPolyline(v) => v.normal == Vector3::UNIT_Z && v.elevation == 0.,
        EntityType::Circle(v) => v.normal == Vector3::UNIT_Z && v.center.z == 0.,
        EntityType::Arc(v) => v.normal == Vector3::UNIT_Z && v.center.z == 0.,
        EntityType::Ellipse(v) => {
            v.normal == Vector3::UNIT_Z && v.center.z == 0. && v.major_axis.z == 0.
        }
        EntityType::Spline(v) => v
            .control_points
            .iter()
            .chain(&v.fit_points)
            .all(|p| p.z == 0.),
        EntityType::Text(v) => v.normal == Vector3::UNIT_Z && v.insertion_point.z == 0.,
        EntityType::MText(v) => v.normal == Vector3::UNIT_Z && v.insertion_point.z == 0.,
        _ => false,
    }
}

fn is_reciprocal_group(doc: &CadDocument, group_id: Handle, member: Handle) -> bool {
    doc.get_group_by_handle(group_id)
        .is_some_and(|g| g.entities.contains(&member))
}

/// Fast local (`O(|B(H)|)`) check that `hatch_id` is a planar XY Model associative
/// `HATCH` on an unlocked layer whose explicit boundary handles all exist in Model
/// space, are unlocked planar XY entities, and point back via `{ACAD_REACTORS}`.
pub(super) fn local_associative_hatch_boundaries(
    doc: &CadDocument,
    hatch_id: Handle,
) -> Option<BTreeSet<Handle>> {
    let model = doc.block_records.get("*Model_Space")?.handle;
    let EntityType::Hatch(hatch) = doc.get_entity(hatch_id)? else {
        return None;
    };
    let hc = &hatch.common;
    if hc.owner_handle != model
        || doc.layers.get(&hc.layer).is_none_or(|l| l.is_locked())
        || hatch.is_mpolygon
        || !hatch.is_associative
        || hatch.normal != Vector3::UNIT_Z
        || hatch.elevation != 0.
        || hc.xdictionary_handle.is_some()
        || hc
            .reactors
            .iter()
            .any(|&r| !is_reciprocal_group(doc, r, hatch_id))
        || hatch.paths.is_empty()
    {
        return None;
    }
    let mut boundaries = BTreeSet::new();
    for path in &hatch.paths {
        if path.boundary_handles.is_empty() {
            return None;
        }
        for &bh in &path.boundary_handles {
            if bh.is_null() || bh == hatch_id {
                return None;
            }
            let be = doc.get_entity(bh)?;
            let bc = be.common();
            if bc.owner_handle != model
                || doc.layers.get(&bc.layer).is_none_or(|l| l.is_locked())
                || bc.xdictionary_handle.is_some()
                || !bc.reactors.contains(&hatch_id)
                || !is_planar_xy_boundary_entity(be)
                || bc.reactors.iter().any(|&r| {
                    !is_reciprocal_group(doc, r, bh)
                        && !matches!(doc.get_entity(r), Some(EntityType::Hatch(_)))
                })
            {
                return None;
            }
            boundaries.insert(bh);
        }
    }
    (!boundaries.is_empty()).then_some(boundaries)
}

pub(super) fn allows_boundary_reactor_locally(
    doc: &CadDocument,
    entity_id: Handle,
    reactor_id: Handle,
) -> bool {
    local_associative_hatch_boundaries(doc, reactor_id).is_some_and(|b| b.contains(&entity_id))
}

/// Apply a translation or similarity transform to a `Hatch` while preserving
/// exact pattern angles on pure translations and avoiding spurious `pattern_scale`
/// / `pattern_angle` drift on solid hatches (which DWG/DXF omit on serialization).
pub(super) fn apply_hatch_transform(
    old: &EntityType,
    next: &mut EntityType,
    translation_delta: Option<Point>,
    matrix: &Transform,
) {
    let Some(EntityType::Hatch(old_h)) = Some(old) else {
        next.apply_transform(matrix);
        return;
    };
    let solid_defaults = (old_h.pattern_angle, old_h.pattern_scale);
    if let Some(delta) = translation_delta {
        *next = old.clone();
        if let EntityType::Hatch(h) = next {
            h.common.raw_record = None;
            Entity::translate(h.as_mut(), point(delta));
        }
    } else {
        next.apply_transform(matrix);
        if let EntityType::Hatch(h) = next {
            h.common.raw_record = None;
            if h.is_solid {
                h.pattern_angle = solid_defaults.0;
                h.pattern_scale = solid_defaults.1;
            }
        }
    }
}

/// Document-wide reciprocity and external-constraint index built in a single linear pass.
pub(super) struct AssociativeHatchIndex {
    reactor_sources_to_hatch: HashMap<Handle, BTreeSet<Handle>>,
    pub boundary_to_hatches: HashMap<Handle, BTreeSet<Handle>>,
    externally_blocked: HashSet<Handle>,
}

impl AssociativeHatchIndex {
    pub fn build(doc: &CadDocument) -> Result<Self, crate::CadError> {
        let mut reactor_sources_to_hatch: HashMap<Handle, BTreeSet<Handle>> = HashMap::new();
        let mut boundary_to_hatches: HashMap<Handle, BTreeSet<Handle>> = HashMap::new();
        let mut candidates: HashSet<Handle> = HashSet::new();

        for e in doc.entities() {
            let c = e.common();
            let id = c.handle;
            for &r in &c.reactors {
                if !r.is_null() && matches!(doc.get_entity(r), Some(EntityType::Hatch(_))) {
                    reactor_sources_to_hatch.entry(r).or_default().insert(id);
                    candidates.insert(r);
                    candidates.insert(id);
                }
            }
            if let EntityType::Hatch(h) = e {
                if h.is_associative || h.paths.iter().any(|p| !p.boundary_handles.is_empty()) {
                    candidates.insert(id);
                }
                for p in &h.paths {
                    for &bh in &p.boundary_handles {
                        if !bh.is_null() {
                            boundary_to_hatches.entry(bh).or_default().insert(id);
                            candidates.insert(bh);
                        }
                    }
                }
            }
        }

        let mut externally_blocked = HashSet::new();
        if !candidates.is_empty() {
            references::visit_typed(doc, &Default::default(), &candidates, |owner, target, kind| {
                if !candidates.contains(&target) {
                    return Ok(());
                }
                if kind == "parameter"
                    || matches!(doc.objects.get(&owner), Some(ObjectType::Associative(_)))
                    || (kind == "HATCH boundary"
                        && matches!(doc.get_entity(target), Some(EntityType::Hatch(_))))
                {
                    externally_blocked.insert(target);
                }
                Ok(())
            })?;
        }

        Ok(Self {
            reactor_sources_to_hatch,
            boundary_to_hatches,
            externally_blocked,
        })
    }

    pub fn verified_boundaries(&self, doc: &CadDocument, hatch_id: Handle) -> Option<BTreeSet<Handle>> {
        if self.externally_blocked.contains(&hatch_id) {
            return None;
        }
        let boundaries = local_associative_hatch_boundaries(doc, hatch_id)?;
        if boundaries.iter().any(|bh| self.externally_blocked.contains(bh)) {
            return None;
        }
        if self.reactor_sources_to_hatch.get(&hatch_id) != Some(&boundaries) {
            return None;
        }
        Some(boundaries)
    }
}

pub(super) fn touches_any_hatch(doc: &CadDocument, handles: impl IntoIterator<Item = Handle>) -> bool {
    for h in handles {
        let Some(e) = doc.get_entity(h) else {
            continue;
        };
        if matches!(e, EntityType::Hatch(_))
            || e.common()
                .reactors
                .iter()
                .any(|&r| matches!(doc.get_entity(r), Some(EntityType::Hatch(_))))
        {
            return true;
        }
    }
    false
}

pub(super) fn reconcile_and_propagate(
    original: &CadDocument,
    working: &mut CadDocument,
    batch: &mut Batch,
) -> Result<(), crate::CadError> {
    if !touches_any_hatch(
        original,
        batch.modified.iter().chain(&batch.deleted).copied(),
    ) {
        return Ok(());
    }
    let index = AssociativeHatchIndex::build(original)?;
    let mut affected_hatches = BTreeSet::new();
    for &h in batch.modified.iter().chain(&batch.deleted) {
        if let Some(EntityType::Hatch(hatch)) = original.get_entity(h) {
            if hatch.is_associative || hatch.paths.iter().any(|p| !p.boundary_handles.is_empty()) {
                affected_hatches.insert(h);
            }
        }
        if let Some(e) = original.get_entity(h) {
            for &r in &e.common().reactors {
                if matches!(original.get_entity(r), Some(EntityType::Hatch(_))) {
                    affected_hatches.insert(r);
                }
            }
        }
        if let Some(hatches) = index.boundary_to_hatches.get(&h) {
            affected_hatches.extend(hatches.iter().copied());
        }
    }

    for h_hatch in affected_hatches {
        let Some(boundaries) = index.verified_boundaries(original, h_hatch) else {
            return Err(crate::CadError::invalid_args(format!(
                "associative HATCH {:X} has non-reciprocal, locked or externally constrained boundary links",
                h_hatch.value()
            )));
        };
        if batch.deleted.contains(&h_hatch) || boundaries.iter().any(|bh| batch.deleted.contains(bh))
        {
            return Err(crate::CadError::invalid_args(format!(
                "cannot delete associative HATCH {:X} or its boundary entities",
                h_hatch.value()
            )));
        }
        let Some(&first_bh) = boundaries.iter().next() else {
            return Err(crate::CadError::invalid_args(format!(
                "associative HATCH {:X} has no boundary entities",
                h_hatch.value()
            )));
        };
        let Some(&sim) = batch
            .similarities
            .get(&first_bh)
            .filter(|_| batch.touch_count(first_bh) == 1)
        else {
            return Err(crate::CadError::invalid_args(format!(
                "associative HATCH {:X} requires co-transforming all {} boundary handles [{}]; missing in-place similarity transform on {:X}",
                h_hatch.value(),
                boundaries.len(),
                format_handles(&boundaries),
                first_bh.value(),
            )));
        };
        for &bh in &boundaries {
            match batch
                .similarities
                .get(&bh)
                .filter(|_| batch.touch_count(bh) == 1)
            {
                Some(&s) if s == sim => {}
                None => {
                    return Err(crate::CadError::invalid_args(format!(
                        "associative HATCH {:X} requires co-transforming all {} boundary handles [{}]; missing {:X}",
                        h_hatch.value(),
                        boundaries.len(),
                        format_handles(&boundaries),
                        bh.value(),
                    )));
                }
                Some(_) => {
                    return Err(crate::CadError::invalid_args(format!(
                        "associative HATCH {:X} boundary {:X} transform does not match sibling boundary transform",
                        h_hatch.value(),
                        bh.value(),
                    )));
                }
            }
        }

        if batch.modified.contains(&h_hatch) {
            if batch.touch_count(h_hatch) != 1 || batch.similarities.get(&h_hatch) != Some(&sim) {
                return Err(crate::CadError::invalid_args(format!(
                    "associative HATCH {:X} transform conflicts with its boundary transform",
                    h_hatch.value(),
                )));
            }
            batch.propagated_hatches.insert(h_hatch, sim);
            batch.associations_updated = true;
        } else {
            let old = original
                .get_entity(h_hatch)
                .ok_or_else(|| crate::CadError::runtime("missing associative HATCH"))?;
            let mut next = old.clone();
            let translation = match sim {
                Similarity::Translate(d) => Some(d),
                _ => None,
            };
            apply_hatch_transform(old, &mut next, translation, &sim.matrix());
            if crate::text_decode::entity_has_invalid_coords(&next)
                || crate::writeback::same_geometry_payload(old, &next)
            {
                return Err(crate::CadError::invalid_args(format!(
                    "associative HATCH {:X} geometry unchanged or beyond coordinate precision",
                    h_hatch.value(),
                )));
            }
            *working
                .get_entity_mut(h_hatch)
                .ok_or_else(|| crate::CadError::runtime("lost associative HATCH"))? = next;
            batch.modified.insert(h_hatch);
            batch.propagated_hatches.insert(h_hatch, sim);
            batch.associations_updated = true;
        }
    }
    Ok(())
}

/// Verify on freshly re-read document that every propagated associative HATCH
/// retained `is_associative`, exact `boundary_handles`, reciprocal `{ACAD_REACTORS}`,
/// and scaled/conserved loop area.
pub(super) fn verify_readback(
    original: &CadDocument,
    read: &CadDocument,
    batch: &Batch,
) -> Result<(), crate::CadError> {
    for (&h_hatch, &sim) in &batch.propagated_hatches {
        let Some(EntityType::Hatch(orig_h)) = original.get_entity(h_hatch) else {
            return Err(crate::CadError::lossy_write_refused(
                "missing original associative HATCH",
            ));
        };
        let Some(EntityType::Hatch(read_h)) = read.get_entity(h_hatch) else {
            return Err(crate::CadError::lossy_write_refused(format!(
                "missing associative HATCH {:X} on readback",
                h_hatch.value()
            )));
        };
        if !read_h.is_associative || orig_h.paths.len() != read_h.paths.len() {
            return Err(crate::CadError::lossy_write_refused(format!(
                "associative HATCH {:X} lost associativity on readback",
                h_hatch.value()
            )));
        }
        for (op, rp) in orig_h.paths.iter().zip(&read_h.paths) {
            if op.boundary_handles != rp.boundary_handles {
                return Err(crate::CadError::lossy_write_refused(format!(
                    "associative HATCH {:X} boundary handles changed on readback",
                    h_hatch.value()
                )));
            }
            for &bh in &rp.boundary_handles {
                let Some(be) = read.get_entity(bh) else {
                    return Err(crate::CadError::lossy_write_refused(format!(
                        "associative HATCH {:X} boundary {:X} missing on readback",
                        h_hatch.value(),
                        bh.value()
                    )));
                };
                if !be.common().reactors.contains(&h_hatch) {
                    return Err(crate::CadError::lossy_write_refused(format!(
                        "boundary {:X} lost reactor to HATCH {:X} on readback",
                        bh.value(),
                        h_hatch.value()
                    )));
                }
            }
        }
        if let (Some(a0), Some(a1)) = (orig_h.area(), read_h.area()) {
            let expected = a0 * sim.area_factor();
            if a0 > 0.
                && expected.is_finite()
                && a1.is_finite()
                && (a1 - expected).abs() > 1e-5 * expected.abs().max(1.)
            {
                return Err(crate::CadError::lossy_write_refused(format!(
                    "associative HATCH {:X} area mismatch on readback (expected {expected}, got {a1})",
                    h_hatch.value()
                )));
            }
        }
    }
    Ok(())
}
