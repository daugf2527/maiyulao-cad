//! Lossless associative HATCH boundary co-transformation and propagation.
//!
//! An associative HATCH (`is_associative == true`) stores explicit
//! `boundary_handles` on its boundary paths while each boundary entity carries a
//! reciprocal `{ACAD_REACTORS -> hatch_handle}` link.
//!
//! Safety & conservation rules:
//! 1. Propagation never strips `is_associative`, `boundary_handles`, or `{ACAD_REACTORS}`.
//! 2. Require exact reciprocity (`ReactorsPointingTo(H) == BoundaryHandlesOf(H)`),
//!    unlocked layers, ownership by one layout, planar XY geometry, and
//!    zero external parameter / `AssocDependency` drivers on `H` or its boundaries.
//! 3. Require coherent in-place similarity transforms (`move`, `rotate`, uniform
//!    positive `scale`): every boundary entity in `B(H)` must receive the exact
//!    same similarity transform, except for partial boundary translations that
//!    preserve verified loop topology in hatch_loop. Other partial edits,
//!    mismatched transforms, copies, ordinary deletions, trims, splits, or endpoint-only
//!    `set` edits are refused before publication.
//!    Exact subdivision and inverse joins use relink. Single-support
//!    detachment is verified separately in erase.
//! 4. Automatically propagate that identical similarity transform once to `H`
//!    (or verify a matching explicit transform on `H` without double-applying),
//!    record `H` in `batch.modified` + `batch.propagated_hatches`, set
//!    `batch.associations_updated = true`, and verify reciprocal links + area
//!    scaling on fresh disk readback.

mod created;
pub(super) use created::Created;
mod dispatch;
pub(super) use dispatch::{check_references, reconcile_and_propagate, verify_readback};

use super::{
    batch::{hex, Batch},
    entities::point,
    schema::Point,
};
use crate::writeback::references;
use acadrust::{
    entities::hatch::Hatch,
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

#[derive(Clone)]
pub(super) enum HatchUpdate {
    Whole(Similarity),
    Loops {
        paths: Vec<acadrust::entities::hatch::BoundaryPath>,
        seeds: Vec<acadrust::Vector2>,
    },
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

/// Fast local (`O(|B(H)|)`) check that `hatch_id` is a planar XY associative `HATCH`
/// on an unlocked layer whose explicit boundary handles all exist on the same layout,
/// are unlocked planar XY entities, and point back via `{ACAD_REACTORS}`.
pub(super) fn local_associative_hatch_boundaries(
    doc: &CadDocument,
    hatch_id: Handle,
) -> Option<BTreeSet<Handle>> {
    checked_boundaries(doc, hatch_id, &HashSet::new(), 0.)
}

fn checked_boundaries(
    doc: &CadDocument,
    hatch_id: Handle,
    endpoints: &HashSet<(Handle, Handle)>,
    elevation: f64,
) -> Option<BTreeSet<Handle>> {
    let entity = doc.get_entity(hatch_id)?;
    let EntityType::Hatch(hatch) = entity else {
        return None;
    };
    let space = super::layout_space::of(doc, entity)?;
    let hc = &hatch.common;
    if doc.layers.get(&hc.layer).is_none_or(|l| l.is_locked())
        || hatch.is_mpolygon
        || !hatch.is_associative
        || hatch.normal != Vector3::UNIT_Z
        || !elevation.is_finite()
        || hatch.elevation != elevation
        || hc.xdictionary_handle.is_some()
        || hc
            .reactors
            .iter()
            .any(|&r| !is_reciprocal_group(doc, r, hatch_id))
        || hatch.paths.is_empty()
    {
        return None;
    }
    // Projected picks can still refer to XY geometry. A reconnect on an
    // elevated plane must instead keep *all* sources at the exact same Z.
    let mut plane = None;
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
            let joint = super::dim_links::joint::link(doc, bh).filter(|l| l.hatch == hatch_id);
            let z = match be {
                EntityType::Line(l) if l.normal == Vector3::UNIT_Z && l.start.z == l.end.z => l.start.z,
                EntityType::LwPolyline(p) if p.normal == Vector3::UNIT_Z => p.elevation,
                _ if joint.is_some() || is_planar_xy_boundary_entity(be) => 0.,
                _ => return None,
            };
            if (z != 0. && z != elevation) || plane.replace(z).is_some_and(|old| old != z) {
                return None;
            }
            if bc.owner_handle != space
                || doc.layers.get(&bc.layer).is_none_or(|l| l.is_locked())
                || bc.reactors.iter().filter(|&&r| r == hatch_id).count() != 1
                || joint.is_none() && bc.xdictionary_handle.is_some()
                || bc.reactors.iter().any(|&r| {
                    !is_reciprocal_group(doc, r, bh)
                        && !joint.is_some_and(|link| link.id == r)
                        && !endpoints.contains(&(r, bh))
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
        // The entity dispatcher translates the pattern and the world-space
        // XDATA positions (1011). Translating the inner Hatch skips XDATA.
        next.translate(point(delta));
        next.common_mut().raw_record = None;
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

/// The hatch `old` after `sim`, refused when that is not a representable change.
fn transformed_hatch(old: &EntityType, sim: Similarity) -> Result<EntityType, String> {
    let mut next = old.clone();
    let translation = match sim {
        Similarity::Translate(d) => Some(d),
        _ => None,
    };
    apply_hatch_transform(old, &mut next, translation, &sim.matrix());
    if crate::text_decode::entity_has_invalid_coords(&next)
        || crate::writeback::same_geometry_payload(old, &next)
    {
        return Err(format!(
            "associative HATCH {:X} geometry unchanged or beyond coordinate precision",
            old.common().handle.value(),
        ));
    }
    Ok(next)
}

/// An associative HATCH created by the batch, with the touch count each
/// boundary had at that moment.
#[derive(Clone)]
pub(super) struct NewHatch {
    hatch: Handle,
    boundaries: Vec<(Handle, usize)>,
}

/// Pattern values that were set after a boundary had already changed. They are final, so a hatch
/// that follows its boundary must not turn or scale them again.
#[derive(Clone, Copy, Default)]
pub(super) struct LateFill {
    pub(super) angle: bool,
    pub(super) scale: bool,
}

impl Batch {
    pub(super) fn is_new_linked(&self, id: Handle) -> bool {
        self.pending_hatches.iter().any(|new| new.hatch == id)
    }

    /// Whether the hatch has yet to follow an edit of one of its boundaries.
    pub(super) fn boundary_edited(&self, id: Handle, hatch: &Hatch) -> bool {
        let new = self.pending_hatches.iter().find(|new| new.hatch == id);
        let seen = |b: Handle| {
            new.and_then(|n| n.boundaries.iter().find(|(h, _)| *h == b))
                .map_or(0, |&(_, count)| count)
        };
        self.touch_count(id) == 0
            && hatch.paths.iter().flat_map(|p| &p.boundary_handles).any(|&b| self.touch_count(b) > seen(b))
    }

    /// `old`, about to follow `sim`, with its late values turned and scaled back first.
    fn before_following(&self, id: Handle, old: &EntityType, sim: Similarity) -> EntityType {
        let mut old = old.clone();
        let (Some(late), EntityType::Hatch(h)) = (self.late_fills.get(&id), &mut old) else {
            return old;
        };
        // A solid fill has no lines to turn or scale.
        if h.is_solid {
            return old;
        }
        match sim {
            Similarity::Rotate { angle_deg, .. } if late.angle => {
                h.rotate_pattern_about_origin(-angle_deg.to_radians());
                h.pattern_angle -= angle_deg.to_radians();
            }
            Similarity::Scale { factor, .. } if late.scale => {
                let (back, scale) = (factor.recip(), h.pattern_scale / factor);
                // Out of range: leave the hatch for the coordinate check to refuse.
                if back.is_finite() && back > 0.0 && scale.is_finite() && scale > 0.0 {
                    h.scale_pattern_about_origin(back);
                    h.pattern_scale = scale;
                }
            }
            _ => {}
        }
        old
    }
}

/// Move the hatches created by this batch with boundaries that moved after them.
/// `reconcile_and_propagate` compares with the source document, so it only
/// covers hatches that were saved before. The rule is the same: every boundary
/// needs the same similarity transform.
pub(super) fn follow_new_hatches(doc: &mut CadDocument, batch: &mut Batch) -> Result<(), String> {
    for NewHatch { hatch, boundaries } in std::mem::take(&mut batch.pending_hatches) {
        let hatch_moved = batch.touch_count(hatch) > 0;
        if !hatch_moved && boundaries.iter().all(|&(h, n)| batch.touch_count(h) == n) {
            continue;
        }
        let mut transforms = boundaries.iter().map(|&(h, n)| {
            let once = batch.touch_count(h) == n + 1;
            batch.similarities.get(&h).copied().filter(|_| once)
        });
        let sim = transforms
            .next()
            .flatten()
            .filter(|&first| transforms.all(|other| other == Some(first)))
            .ok_or_else(|| {
                format!(
                    "associative HATCH {:X} requires the same transform on all {} boundary handles [{}]",
                    hatch.value(),
                    boundaries.len(),
                    format_handles(&boundaries.iter().map(|&(h, _)| h).collect()),
                )
            })?;
        if !hatch_moved {
            let old = doc.get_entity(hatch).ok_or("missing associative HATCH")?;
            let next = transformed_hatch(&batch.before_following(hatch, old, sim), sim)?;
            *doc.get_entity_mut(hatch).ok_or("lost associative HATCH")? = next;
        } else if batch.touch_count(hatch) != 1 || batch.similarities.get(&hatch) != Some(&sim) {
            return Err(format!(
                "associative HATCH {:X} transform conflicts with its boundary transform",
                hatch.value(),
            ));
        }
        batch.associations_updated = true;
    }
    Ok(())
}

/// Document-wide reciprocity and external-constraint index built in a single linear pass.
pub(super) struct AssociativeHatchIndex {
    reactor_sources_to_hatch: HashMap<Handle, BTreeSet<Handle>>,
    pub boundary_to_hatches: HashMap<Handle, BTreeSet<Handle>>,
    externally_blocked: HashMap<Handle, Handle>,
    endpoints: HashSet<(Handle, Handle)>,
}

impl AssociativeHatchIndex {
    pub fn build(doc: &CadDocument) -> Result<Self, crate::CadError> {
        Self::with_endpoints(doc, HashSet::new())
    }

    // Only a subdivision transaction can prove that a direct endpoint snap
    // remains fixed while responsibility moves between two LINE handles.
    pub(super) fn with_endpoints(
        doc: &CadDocument,
        endpoints: HashSet<(Handle, Handle)>,
    ) -> Result<Self, crate::CadError> {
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

        let mut externally_blocked = HashMap::<Handle, Handle>::new();
        if !candidates.is_empty() {
            references::visit_typed(doc, &Default::default(), &candidates, |owner, target, kind| {
                if !candidates.contains(&target) {
                    return Ok(());
                }
                if kind == "parameter"
                    || (matches!(doc.objects.get(&owner), Some(ObjectType::Associative(_)))
                        && !(kind == "DIMASSOC" && endpoints.contains(&(owner, target)))
                        && !super::dim_links::joint::link(doc, target).is_some_and(|link| link.id == owner))
                    || (kind == "HATCH boundary"
                        && matches!(doc.get_entity(target), Some(EntityType::Hatch(_))))
                {
                    // Keep a deterministic witness for rejected reconnects.
                    externally_blocked.entry(target)
                        .and_modify(|previous| *previous = (*previous).min(owner))
                        .or_insert(owner);
                }
                Ok(())
            })?;
        }

        Ok(Self {
            reactor_sources_to_hatch,
            boundary_to_hatches,
            externally_blocked,
            endpoints,
        })
    }

    pub(super) fn rejection(&self, doc: &CadDocument, id: Handle) -> String {
        let reason = format!("invalid HATCH links for {id}");
        let Some(EntityType::Hatch(fill)) = doc.get_entity(id) else {
            return reason;
        };
        let bounds = fill.paths.iter().flat_map(|p| &p.boundary_handles);
        for target in std::iter::once(&id).chain(bounds) {
            if let Some(&owner) = self.externally_blocked.get(target) {
                if super::dim_links::references(doc, owner, *target) {
                    return format!("{reason}: unverified DIMASSOC {owner} references {target}");
                }
                return format!("{reason}: external reference from {owner} to {target}");
            }
        }
        reason
    }

    pub fn verified_boundaries(&self, doc: &CadDocument, hatch_id: Handle) -> Option<BTreeSet<Handle>> {
        self.boundaries_at(doc, hatch_id, 0.)
    }

    pub(super) fn boundaries_at(
        &self,
        doc: &CadDocument,
        hatch_id: Handle,
        elevation: f64,
    ) -> Option<BTreeSet<Handle>> {
        if self.externally_blocked.contains_key(&hatch_id) {
            return None;
        }
        let boundaries = checked_boundaries(doc, hatch_id, &self.endpoints, elevation)?;
        if boundaries.iter().any(|bh| self.externally_blocked.contains_key(bh)) {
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

/// MOVE on a circle drives only the clipped outline. Moving the HATCH
/// itself also moves the pattern base points, ACAD origin and seed points.
fn implicit_transform(
    old: &EntityType,
    sim: Similarity,
    circle_only: bool,
) -> Result<(EntityType, HatchUpdate), crate::CadError> {
    let mut next = old.clone();
    let delta = match sim {
        Similarity::Translate(d) => Some(d),
        _ => None,
    };
    apply_hatch_transform(old, &mut next, delta, &sim.matrix());
    let update = if circle_only && delta.is_some() {
        let (EntityType::Hatch(a), EntityType::Hatch(b)) = (old, &mut next) else {
            return Err(crate::CadError::runtime("lost associative HATCH"));
        };
        b.common.clone_from(&a.common);
        b.common.raw_record = None;
        b.pattern.clone_from(&a.pattern);
        b.seed_points.clone_from(&a.seed_points);
        HatchUpdate::Loops {
            paths: b.paths.clone(),
            seeds: b.seed_points.clone(),
        }
    } else {
        HatchUpdate::Whole(sim)
    };
    Ok((next, update))
}

pub(super) fn affected_handles(
    original: &CadDocument,
    deleted: &HashSet<Handle>,
    modified: &HashSet<Handle>,
    index: &AssociativeHatchIndex,
) -> BTreeSet<Handle> {
    let mut affected_hatches = BTreeSet::new();
    for &h in modified.iter().chain(deleted) {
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
    affected_hatches
}

fn affected(
    original: &CadDocument,
    batch: &Batch,
    index: &AssociativeHatchIndex,
) -> BTreeSet<Handle> {
    affected_handles(original, &batch.deleted, &batch.modified, index)
}

fn uniform_boundary_similarity(
    batch: &Batch,
    boundaries: &BTreeSet<Handle>,
) -> Option<Similarity> {
    let &first_bh = boundaries.iter().next()?;
    let &sim = batch
        .similarities
        .get(&first_bh)
        .filter(|_| batch.touch_count(first_bh) == 1)?;
    boundaries
        .iter()
        .all(|&bh| {
            batch.modified.contains(&bh)
                && batch.touch_count(bh) == 1
                && batch.similarities.get(&bh) == Some(&sim)
        })
        .then_some(sim)
}

/// Names the root cause when *every* boundary of an associative HATCH was edited
/// but not by one shared in-place similarity transform.
///
/// Such batches are first offered to the partial recompute (`hatch_loop::rebuild`),
/// which can prove some non-uniform edits (e.g. independent closed loops). When that
/// proof fails, the refusal must still report the user-facing cause, namely the
/// missing or mismatched sibling transform, rather than only the internal reason
/// of whichever loop rebuilder was tried. Returns `None` when some boundary is
/// untouched (a genuine partial edit) or when the transforms are uniform.
fn non_uniform_boundary_reason(
    batch: &Batch,
    h_hatch: Handle,
    boundaries: &BTreeSet<Handle>,
) -> Option<String> {
    if !boundaries.iter().all(|h| batch.modified.contains(h)) {
        return None;
    }
    let single = |bh: Handle| {
        batch
            .similarities
            .get(&bh)
            .copied()
            .filter(|_| batch.touch_count(bh) == 1)
    };
    let &first_bh = boundaries.iter().next()?;
    let Some(sim) = single(first_bh) else {
        return Some(format!(
            "associative HATCH {:X} requires co-transforming all {} boundary handles [{}]; missing in-place similarity transform on {:X}",
            h_hatch.value(),
            boundaries.len(),
            format_handles(boundaries),
            first_bh.value(),
        ));
    };
    for &bh in boundaries {
        match single(bh) {
            Some(s) if s == sim => {}
            None => {
                return Some(format!(
                    "associative HATCH {:X} requires co-transforming all {} boundary handles [{}]; missing in-place similarity transform on {:X}",
                    h_hatch.value(),
                    boundaries.len(),
                    format_handles(boundaries),
                    bh.value(),
                ));
            }
            Some(_) => {
                return Some(format!(
                    "associative HATCH {:X} boundary {:X} transform does not match sibling boundary transform",
                    h_hatch.value(),
                    bh.value(),
                ));
            }
        }
    }
    None
}

fn propagate_hatches(
    original: &CadDocument,
    working: &mut CadDocument,
    batch: &mut Batch,
    hatches: std::collections::BTreeMap<Handle, BTreeSet<Handle>>,
) -> Result<(), crate::CadError> {
    for (h_hatch, boundaries) in hatches {
        crate::cache_version::check_cancelled()?;
        let uniform = uniform_boundary_similarity(batch, &boundaries);
        if uniform.is_none() && boundaries.iter().any(|h| batch.modified.contains(h)) {
            if boundaries.iter().any(|&h| matches!(original.get_entity(h), Some(EntityType::Dimension(_)))) {
                return Err(crate::CadError::invalid_args("DIMENSION text island requires a whole HATCH move"));
            }
            let update = super::hatch_loop::rebuild(original, working, batch, h_hatch, &boundaries)
                .map_err(|err| match err {
                    crate::CadError::InvalidArgs(why) => {
                        match non_uniform_boundary_reason(batch, h_hatch, &boundaries) {
                            Some(cause) => crate::CadError::invalid_args(format!(
                                "{cause}; partial recompute of all {} boundary handles [{}] refused: {why}",
                                boundaries.len(),
                                format_handles(&boundaries),
                            )),
                            None => crate::CadError::invalid_args(format!(
                                "associative HATCH {:X} requires co-transforming all {} boundary handles [{}]: {why}",
                                h_hatch.value(),
                                boundaries.len(),
                                format_handles(&boundaries),
                            )),
                        }
                    }
                    other => other,
                })?;
            if original.get_entity(h_hatch) != working.get_entity(h_hatch) {
                batch.modified.insert(h_hatch);
            }
            batch.propagated_hatches.insert(h_hatch, update);
            batch.associations_updated = true;
            continue;
        }
        super::hatch_loop::verify_supports(original, h_hatch)?;
        let Some(&first_bh) = boundaries.iter().next() else {
            return Err(crate::CadError::invalid_args(format!(
                "associative HATCH {:X} has no boundary entities",
                h_hatch.value()
            )));
        };
        let Some(sim) = uniform else {
            return Err(crate::CadError::invalid_args(format!(
                "associative HATCH {:X} requires co-transforming all {} boundary handles [{}]; missing in-place similarity transform on {:X}",
                h_hatch.value(),
                boundaries.len(),
                format_handles(&boundaries),
                first_bh.value(),
            )));
        };

        if batch.modified.contains(&h_hatch) {
            if batch.touch_count(h_hatch) != 1 || batch.similarities.get(&h_hatch) != Some(&sim) {
                return Err(crate::CadError::invalid_args(format!(
                    "associative HATCH {:X} transform conflicts with its boundary transform",
                    h_hatch.value(),
                )));
            }
            batch.propagated_hatches.insert(h_hatch, HatchUpdate::Whole(sim));
            batch.associations_updated = true;
        } else {
            // Not the source: this edit may have changed the color or layer of the hatch.
            let old = working
                .get_entity(h_hatch)
                .ok_or_else(|| crate::CadError::runtime("missing associative HATCH"))?;
            let circle_only = boundaries.len() == 1
                && matches!(original.get_entity(first_bh), Some(EntityType::Circle(_)));
            let old = &batch.before_following(h_hatch, old, sim);
            let (next, update) = implicit_transform(old, sim, circle_only)?;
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
            batch.propagated_hatches.insert(h_hatch, update);
            batch.associations_updated = true;
        }
    }
    Ok(())
}

/// The pattern values that the line comparison of `writeback_differences` does
/// not cover. A solid fill stores no scale or angle.
fn same_fill(working: &Hatch, read: &Hatch) -> bool {
    use crate::writeback::close;
    working.pattern.name == read.pattern.name
        && (working.is_solid
            || close(working.pattern_scale, read.pattern_scale)
                && close(working.pattern_angle, read.pattern_angle))
}

/// Verify on freshly re-read document that every propagated associative HATCH
/// retained `is_associative`, exact `boundary_handles`, reciprocal `{ACAD_REACTORS}`,
/// and scaled/conserved loop area.
fn verify_hatches(
    original: &CadDocument,
    working: &CadDocument,
    read: &CadDocument,
    batch: &Batch,
) -> Result<(), crate::CadError> {
    for (&h_hatch, update) in &batch.propagated_hatches {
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
        super::hatch_loop::verify_supports(read, h_hatch)
            .map_err(|e| crate::CadError::lossy_write_refused(format!("HATCH {h_hatch} on readback: {e}")))?;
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
                if be.common().reactors.iter().filter(|&&r| r == h_hatch).count() != 1 {
                    return Err(crate::CadError::lossy_write_refused(format!(
                        "boundary {:X} lost reactor to HATCH {:X} on readback",
                        bh.value(),
                        h_hatch.value()
                    )));
                }
            }
        }
        let sim = match update {
            HatchUpdate::Whole(sim) => sim,
            HatchUpdate::Loops { paths, seeds } => {
                // A pattern edit in the same batch is checked against the working copy.
                let filled = if batch.geometry_kept.contains(&h_hatch) {
                    matches!(working.get_entity(h_hatch), Some(EntityType::Hatch(w)) if same_fill(w, read_h))
                } else {
                    read_h.pattern == orig_h.pattern
                };
                if read_h.paths != *paths
                    || read_h.seed_points != *seeds
                    || !filled
                    || read_h.stored_pattern_origin() != orig_h.stored_pattern_origin()
                {
                    return Err(crate::CadError::lossy_write_refused(format!("HATCH {h_hatch} loop changed on readback")));
                }
                continue;
            }
        };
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

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct AssocHatchPayload {
    #[allow(dead_code)]
    #[serde(rename = "type")]
    kind: String,
    refs: Vec<String>,
    #[serde(default)]
    hole_refs: Vec<String>,
    #[serde(default = "default_true_flag")]
    associative: bool,
    layer: Option<String>,
    color: Option<super::properties::EntityColor>,
    linetype: Option<String>,
    lineweight: Option<super::properties::Weight>,
    transparency: Option<super::properties::EntityTransparency>,
    linetype_scale: Option<f64>,
    pattern: Option<String>,
    pattern_scale: Option<f64>,
    pattern_angle: Option<f64>,
    origin: Option<Point>,
    style: Option<String>,
    double: Option<bool>,
    pattern_lines: Option<Vec<super::schema::HatchLineSpec>>,
    gradient: Option<super::schema::HatchGradientSpec>,
}

const fn default_true_flag() -> bool {
    true
}

pub(super) fn boundary_path_from_entity(
    ent: &EntityType,
    is_external: bool,
) -> Result<acadrust::entities::hatch::BoundaryPath, String> {
    use acadrust::entities::hatch::{
        BoundaryEdge, BoundaryPath, BoundaryPathFlags, CircularArcEdge, EllipticArcEdge,
        PolylineEdge, SplineEdge,
    };
    use acadrust::Vector2;
    let tau = std::f64::consts::TAU;
    match ent {
        EntityType::LwPolyline(lp) if lp.is_closed && lp.vertices.len() >= 2 => {
            let mut flags = BoundaryPathFlags::POLYLINE;
            flags.set_external(is_external);
            let mut path = BoundaryPath::with_flags(flags);
            let vertices = lp
                .vertices
                .iter()
                .map(|v| Vector3::new(v.location.x, v.location.y, v.bulge))
                .collect();
            path.add_edge(BoundaryEdge::Polyline(PolylineEdge {
                vertices,
                is_closed: true,
            }));
            Ok(path)
        }
        EntityType::Circle(c) if c.radius > 0.0 && c.radius.is_finite() => {
            let mut flags = BoundaryPathFlags::DEFAULT;
            flags.set_external(is_external);
            let mut path = BoundaryPath::with_flags(flags);
            path.add_edge(BoundaryEdge::CircularArc(CircularArcEdge {
                center: Vector2::new(c.center.x, c.center.y),
                radius: c.radius,
                start_angle: 0.0,
                end_angle: tau,
                counter_clockwise: true,
            }));
            Ok(path)
        }
        EntityType::Ellipse(el)
            if (el.end_parameter - el.start_parameter).abs() >= tau - 1e-9 =>
        {
            let mut flags = BoundaryPathFlags::DEFAULT;
            flags.set_external(is_external);
            let mut path = BoundaryPath::with_flags(flags);
            path.add_edge(BoundaryEdge::EllipticArc(EllipticArcEdge {
                center: Vector2::new(el.center.x, el.center.y),
                major_axis_endpoint: Vector2::new(el.major_axis.x, el.major_axis.y),
                minor_axis_ratio: el.minor_axis_ratio,
                start_angle: el.start_parameter,
                end_angle: el.end_parameter,
                counter_clockwise: true,
            }));
            Ok(path)
        }
        EntityType::Spline(sp)
            if sp.flags.closed && !sp.control_points.is_empty() && !sp.knots.is_empty() =>
        {
            let mut flags = BoundaryPathFlags::DEFAULT;
            flags.set_external(is_external);
            let mut path = BoundaryPath::with_flags(flags);
            let cps = sp
                .control_points
                .iter()
                .enumerate()
                .map(|(i, p)| Vector3::new(p.x, p.y, sp.weights.get(i).copied().unwrap_or(1.0)))
                .collect();
            path.add_edge(BoundaryEdge::Spline(SplineEdge {
                degree: sp.degree,
                rational: sp.flags.rational,
                periodic: sp.flags.periodic,
                knots: sp.knots.clone(),
                control_points: cps,
                fit_points: Vec::new(),
                start_tangent: Vector2::ZERO,
                end_tangent: Vector2::ZERO,
            }));
            Ok(path)
        }
        _ => Err("associative hatch ref must be a closed planar entity (circle, closed polyline, full ellipse, or closed spline)".into()),
    }
}

fn resolve_ref_boundary(
    doc: &CadDocument,
    batch: &Batch,
    key: &str,
    is_external: bool,
    seen: &mut BTreeSet<Handle>,
) -> Result<(Handle, acadrust::entities::hatch::BoundaryPath), String> {
    let h = batch.reference(key)?;
    if !seen.insert(h) {
        return Err(format!("duplicate associative hatch boundary ref {key}"));
    }
    let ent = batch.source(doc, key)?;
    let bc = ent.common();
    if doc.layers.get(&bc.layer).is_none_or(|l| l.is_locked()) {
        return Err(format!("associative hatch boundary {key} is on a locked layer"));
    }
    if bc.xdictionary_handle.is_some() {
        return Err(format!("associative hatch boundary {key} has an external extension dictionary"));
    }
    if !is_planar_xy_boundary_entity(ent) {
        return Err(format!("associative hatch boundary {key} must be planar XY"));
    }
    let mut path = boundary_path_from_entity(ent, is_external)?;
    path.boundary_handles.push(h);
    Ok((h, path))
}

/// Create an associative `HATCH` bound to existing closed boundary
/// entities via `boundary_handles` (DXF 330) and reciprocal `{ACAD_REACTORS}`.
pub(super) fn create_from_refs(
    doc: &mut CadDocument,
    batch: &mut Batch,
    raw: serde_json::Value,
) -> Result<Handle, String> {
    let payload: AssocHatchPayload = serde_json::from_value(raw).map_err(|e| e.to_string())?;
    if !payload.associative {
        return Err("associative hatch creation requires associative != false".into());
    }
    if payload.refs.len() != 1 || payload.hole_refs.len() > 256 {
        return Err(
            "pass exactly one closed outer entity in refs (and up to 256 holes in hole_refs)"
                .into(),
        );
    }
    let layer_name = payload.layer.unwrap_or_else(|| "0".into());
    let layer_ref = doc
        .layers
        .get(&layer_name)
        .ok_or_else(|| format!("unknown layer {layer_name}"))?;
    if layer_ref.is_locked() {
        return Err(format!("locked layer {}", layer_ref.name));
    }
    let layer = layer_ref.name.clone();

    let mut seen = BTreeSet::new();
    let mut bound_handles = Vec::with_capacity(1 + payload.hole_refs.len());
    let mut hatch = acadrust::entities::Hatch::solid();
    let (outer_h, outer_path) =
        resolve_ref_boundary(doc, batch, &payload.refs[0], true, &mut seen)?;
    bound_handles.push(outer_h);
    hatch.add_path(outer_path);
    for hole_key in &payload.hole_refs {
        let (hole_h, hole_path) = resolve_ref_boundary(doc, batch, hole_key, false, &mut seen)?;
        bound_handles.push(hole_h);
        hatch.add_path(hole_path);
    }
    hatch.is_associative = true;
    super::properties::pattern_in(
        doc,
        &mut hatch,
        super::properties::HatchStyleOpts {
            name: payload.pattern.as_deref(),
            scale: payload.pattern_scale,
            angle: payload.pattern_angle,
            origin: payload.origin,
            style: payload.style.as_deref(),
            double: payload.double,
            custom_lines: payload.pattern_lines.as_deref(),
            gradient: payload.gradient.as_ref(),
        },
    )
    .map_err(|e| e.message().to_owned())?;
    let mut entity = EntityType::Hatch(Box::new(hatch));
    super::properties::apply(
        doc,
        &mut entity,
        super::properties::EntityProps {
            lineweight: payload.lineweight,
            color: payload.color,
            linetype: payload.linetype,
            transparency: payload.transparency,
            linetype_scale: payload.linetype_scale,
        },
    )?;
    entity.common_mut().layer = layer;
    if let Some(space) = batch.space() {
        entity.common_mut().owner_handle = space;
    }
    if crate::text_decode::entity_has_invalid_coords(&entity) {
        return Err("entity coordinates exceed safe bounds (MAX_SAFE_COORD)".into());
    }
    batch.reserve(1, 1)?;
    let hatch_handle = doc.add_entity(entity).map_err(|e| e.to_string())?;
    for bh in &bound_handles {
        let be = doc
            .get_entity_mut(*bh)
            .ok_or("missing associative boundary entity")?;
        be.common_mut().raw_record = None;
        let reactors = &mut be.common_mut().reactors;
        if !reactors.contains(&hatch_handle) {
            reactors.push(hatch_handle);
        }
    }
    if local_associative_hatch_boundaries(doc, hatch_handle).is_none() {
        return Err("associative hatch failed reciprocal boundary verification".into());
    }
    let boundaries = bound_handles.iter().map(|&h| (h, batch.touch_count(h))).collect();
    batch.pending_hatches.push(NewHatch { hatch: hatch_handle, boundaries });
    batch.new_hatches.register(hatch_handle, bound_handles);
    Ok(hatch_handle)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::drawing::edit_lossy::{edit_extended, ProtectSpec};
    use serde_json::{json, Value};
    use std::path::{Path, PathBuf};

    fn no_protect() -> ProtectSpec {
        ProtectSpec { layers: Vec::new(), handles: Vec::new() }
    }

    fn square(id: &str, min: f64, max: f64) -> Value {
        json!({"id": id, "type": "polyline", "layer": "0", "closed": true,
            "points": [[min, min], [max, min], [max, max], [min, max]]})
    }

    fn hatch(outline: Handle, holes: &[Handle]) -> Value {
        json!({"op": "add", "type": "hatch", "layer": "0", "associative": true,
            "pattern": "SOLID", "refs": [hex(outline)],
            "hole_refs": holes.iter().copied().map(hex).collect::<Vec<_>>()})
    }

    fn shift(h: Handle) -> Value {
        json!({"op": "move", "handle_hex": hex(h), "etype": "LWPOLYLINE", "delta": [50, 0]})
    }

    fn read(path: &Path) -> CadDocument {
        if path.extension().unwrap() == "dwg" {
            acadrust::DwgReader::from_file(path).unwrap().read().unwrap()
        } else {
            acadrust::DxfReader::from_file(path).unwrap().read().unwrap()
        }
    }

    /// A saved drawing holding an outline and a smaller outline inside it.
    fn saved_outlines(dir: &Path, ext: &str) -> (PathBuf, Handle, Handle) {
        let path = dir.join(format!("outlines.{ext}"));
        let spec = json!({"units": "mm", "entities": [square("a", 0., 100.), square("b", 30., 70.)]});
        crate::drawing::create(&spec, path.to_str().unwrap()).unwrap();
        let handles: Vec<_> = read(&path).entities().map(|e| e.common().handle).collect();
        (path, handles[0], handles[1])
    }

    fn request(src: &Path, ops: Value) -> Value {
        let version = crate::cache_version::FileVersion::read(src, None).unwrap();
        json!({"snapshot_version": version.token(), "operations": ops})
    }

    fn edit(src: &Path, name: &str, ops: Value) -> Result<(PathBuf, Value), String> {
        let out = src.with_file_name(name).with_extension(src.extension().unwrap());
        let res = crate::drawing::edit(
            src.to_str().unwrap(),
            &request(src, ops),
            out.to_str().unwrap(),
        )?;
        Ok((out, res["impact"].clone()))
    }

    fn added(impact: &Value) -> Handle {
        let [one] = impact["added"].as_array().unwrap().as_slice() else {
            panic!("expected one new entity: {impact}");
        };
        super::super::batch::handle(one.as_str().unwrap()).unwrap()
    }

    /// Smallest x of each boundary path, after checking the links of the hatch
    /// in both directions.
    fn linked_paths(doc: &CadDocument, id: Handle, outlines: &[Handle]) -> Vec<f64> {
        let Some(EntityType::Hatch(h)) = doc.get_entity(id) else {
            panic!("missing hatch");
        };
        assert!(h.is_associative);
        let targets: Vec<_> = h.paths.iter().flat_map(|p| p.boundary_handles.clone()).collect();
        assert_eq!(targets, outlines);
        for &o in outlines {
            assert!(doc.get_entity(o).unwrap().common().reactors.contains(&id));
        }
        h.paths
            .iter()
            .map(|p| {
                let [acadrust::entities::hatch::BoundaryEdge::Polyline(e)] = p.edges.as_slice()
                else {
                    panic!("expected one polyline edge");
                };
                e.vertices.iter().map(|v| v.x).fold(f64::INFINITY, f64::min)
            })
            .collect()
    }

    #[test]
    fn hatch_on_saved_outline_and_hole_links_both_ways_and_follows() {
        for ext in ["dxf", "dwg"] {
            let dir = tempfile::tempdir().unwrap();
            let (src, outline, hole) = saved_outlines(dir.path(), ext);
            let (hatched, impact) =
                edit(&src, "hatched", json!([hatch(outline, &[hole])])).unwrap();
            let id = added(&impact);
            assert_eq!(impact["modified"], json!([hex(outline), hex(hole)]));
            assert_eq!(linked_paths(&read(&hatched), id, &[outline, hole]), [0., 30.]);

            let (moved, _) =
                edit(&hatched, "moved", json!([shift(outline), shift(hole)])).unwrap();
            assert_eq!(linked_paths(&read(&moved), id, &[outline, hole]), [50., 80.]);
        }
    }

    #[test]
    fn second_hatch_leaves_the_first_alone_and_both_follow() {
        let dir = tempfile::tempdir().unwrap();
        let (src, outline, _) = saved_outlines(dir.path(), "dwg");
        let (one, impact) = edit(&src, "one", json!([hatch(outline, &[])])).unwrap();
        let first = added(&impact);
        let (two, impact) = edit(&one, "two", json!([hatch(outline, &[])])).unwrap();
        let second = added(&impact);
        assert_eq!(impact["modified"], json!([hex(outline)]));
        assert_eq!(read(&one).get_entity(first), read(&two).get_entity(first));

        let (moved, _) = edit(&two, "moved", json!([shift(outline)])).unwrap();
        let doc = read(&moved);
        assert_eq!(linked_paths(&doc, first, &[outline]), [50.]);
        assert_eq!(linked_paths(&doc, second, &[outline]), [50.]);
    }

    #[test]
    fn a_new_link_does_not_excuse_a_move_in_the_same_edit() {
        let dir = tempfile::tempdir().unwrap();
        let (src, outline, hole) = saved_outlines(dir.path(), "dwg");
        let (one, impact) = edit(&src, "one", json!([hatch(outline, &[hole])])).unwrap();
        let first = added(&impact);

        // The first hatch needs its hole to move too, new link or not.
        for ops in [
            json!([shift(outline), hatch(outline, &[])]),
            json!([hatch(outline, &[]), shift(outline)]),
        ] {
            let err = edit(&one, "refused", ops).unwrap_err();
            assert!(err.contains("requires co-transforming"), "{err}");
        }
        let ops = json!([shift(outline), shift(hole), hatch(outline, &[])]);
        let (both, impact) = edit(&one, "both", ops).unwrap();
        let doc = read(&both);
        assert_eq!(linked_paths(&doc, first, &[outline, hole]), [50., 80.]);
        assert_eq!(linked_paths(&doc, added(&impact), &[outline]), [50.]);
    }

    #[test]
    fn new_outline_is_reported_as_added_only() {
        let dir = tempfile::tempdir().unwrap();
        let (src, _, _) = saved_outlines(dir.path(), "dwg");
        let mut outline = square("new", 200., 300.);
        outline["op"] = json!("add");
        let fill = json!({"op": "add", "type": "hatch", "layer": "0", "refs": ["new"]});
        let (_, impact) = edit(&src, "same", json!([outline, fill])).unwrap();
        assert_eq!(impact["added"].as_array().unwrap().len(), 2);
        assert_eq!(impact["modified"], json!([]));
    }

    #[test]
    fn protected_or_locked_outline_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let (src, outline, _) = saved_outlines(dir.path(), "dwg");
        let run = |name: &str, protect: &ProtectSpec| {
            let out = dir.path().join(name);
            let spec = request(&src, json!([hatch(outline, &[])]));
            edit_extended(src.to_str().unwrap(), &spec, out.to_str().unwrap(), protect)
        };
        let res = run("extended.dwg", &no_protect()).unwrap();
        assert_eq!(res["impact_summary"]["modified_count"], 1);
        let protect = ProtectSpec { layers: Vec::new(), handles: vec![hex(outline)] };
        let err = run("protected.dwg", &protect).unwrap_err();
        assert!(err.contains("COACH_PROTECTED_GEOMETRY_MODIFIED"), "{err}");

        let mut doc = read(&src);
        doc.layers.get_mut("0").unwrap().lock();
        let ops = vec![hatch(outline, &[])];
        let err = Batch::new().run(&mut doc, ops, true).unwrap_err();
        assert!(err.contains("locked layer"), "{err}");
    }

    /// The loops of a partly moved hatch are rebuilt while the same batch sets
    /// its pattern: readback must still check what the pattern edit wrote.
    #[test]
    fn readback_checks_the_fill_of_a_rebuilt_hatch() {
        let dir = tempfile::tempdir().unwrap();
        let (src, outline, hole) = saved_outlines(dir.path(), "dwg");
        let mut linked = hatch(outline, &[hole]);
        linked["pattern"] = json!("ANSI31");
        let (hatched, impact) = edit(&src, "hatched", json!([linked])).unwrap();
        let id = added(&impact);
        let original = read(&hatched);
        let mut working = original.clone();
        let mut batch = Batch::new();
        let ops = vec![
            json!({"op": "set", "handle_hex": hex(id), "pattern_scale": 2}),
            json!({"op": "move", "handle_hex": hex(hole), "etype": "LWPOLYLINE", "delta": [5, 0]}),
        ];
        batch.run(&mut working, ops, true).unwrap();
        dispatch::reconcile_and_propagate(&original, &mut working, &mut batch, true).unwrap();
        assert!(batch.geometry_kept.contains(&id), "fixture");
        assert!(matches!(batch.propagated_hatches.get(&id), Some(HatchUpdate::Loops { .. })));
        let check = |read: &CadDocument| dispatch::verify_readback(&original, &working, read, &batch);
        check(&working).unwrap();
        let changes: [(&str, fn(&mut acadrust::entities::Hatch)); 4] = [
            ("name", |h| h.pattern.name = "ANSI37".into()),
            ("scale", |h| h.pattern_scale = 3.),
            ("angle", |h| h.pattern_angle = 1.),
            ("seeds", |h| h.seed_points.push(acadrust::Vector2::new(1., 1.))),
        ];
        for (field, change) in changes {
            let mut read = working.clone();
            let Some(EntityType::Hatch(h)) = read.get_entity_mut(id) else {
                panic!("missing hatch");
            };
            change(h);
            assert!(check(&read).is_err(), "a changed {field} passed readback");
        }
    }
}
