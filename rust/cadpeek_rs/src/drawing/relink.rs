//! Explicit support steps merge their validated links for final readback.
use super::{
    associative::AssociativeHatchIndex,
    batch::{handle, hex, Batch},
    derive, dim_links, hatch_loop, geometry, lineage::Op, transforms,
};
use crate::{writeback, CadError};
use acadrust::{CadDocument, EntityType, Handle};
use geo::Contains;
use kurbo::{Line, Point};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::{BTreeSet, HashSet};
pub(super) mod endpoints;
mod adjust;
mod plane;
mod curves;
pub(super) mod frozen;
mod frozen_polyline;
mod rebind;
mod merge;
mod repair;
mod notices;
pub(super) use adjust::{apply as adjust, move_support};

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum Edit {
    Break { handle_hex: String, at: [f64; 2] },
    Join { handles: [String; 2] },
}

#[derive(Clone)]
pub(super) struct Links {
    lines: Vec<Handle>,
    replacement: Option<Handle>,
    merged: Option<merge::Regions>,
    hatches: BTreeSet<Handle>,
    dimensions: BTreeSet<Handle>,
    // A reconnect in a later step cannot relax validation of a partition.
    nearest: BTreeSet<Handle>,
    stationary: BTreeSet<(Handle, Handle)>,
    notices: BTreeSet<(Handle, Handle)>,
    chains: BTreeSet<Handle>,
    driven_chains: BTreeSet<Handle>,
}

#[derive(Clone, Copy)]
pub(super) struct Partition {
    pub first: Handle,
    pub second: Handle,
    pub whole: Line,
    pub cut: Point,
    pub split: bool,
}

pub(super) fn source(doc: &CadDocument, h: Handle) -> Result<(EntityType, Line), String> {
    let e = clean_support(doc, h)?;
    let line = geometry::line(&e)?;
    Ok((e, line))
}

fn clean_support(doc: &CadDocument, h: Handle) -> Result<EntityType, String> {
    let mut e = doc.get_entity(h).ok_or("missing support")?.clone();
    let c = e.common_mut();
    if !c.extended_data.is_empty()
        || c.has_ds_data
        || c.graphic_data.is_some()
        || crate::geometry_core::extrusion_thickness(&e) != 0.
    {
        return Err("cannot repartition support with attached data or thickness".into());
    }
    // Validate ownership, layer and dictionary as for an independent entity.
    // The original reactors are verified separately before any link is retired.
    e.common_mut().reactors.clear();
    e.common_mut().raw_record = None;
    transforms::validate(doc, &e, e.as_entity().entity_type(), None)?;
    Ok(e)
}

fn interior(line: Line, p: Point) -> Result<(), String> {
    let segment = geo::Line::new(geometry::coords(line.p0), geometry::coords(line.p1));
    if !p.is_finite() || !segment.contains(&geo::Point::new(p.x, p.y)) {
        return Err("expected exact interior point on LINE".into());
    }
    Ok(())
}

impl Links {
    pub(super) fn verifies_dimension(&self, id: Handle) -> bool {
        self.dimensions.contains(&id)
    }

    pub(super) fn drives_chain(&self, id: Handle) -> bool {
        self.driven_chains.contains(&id)
    }

    pub(super) fn merge_supports(&mut self, step: Self) {
        self.lines.extend(step.lines);
        self.hatches.extend(step.hatches);
        self.dimensions.extend(step.dimensions);
        self.nearest.extend(step.nearest);
        self.stationary.extend(step.stationary);
        self.notices.extend(step.notices);
        self.chains.extend(step.chains);
        self.driven_chains.extend(step.driven_chains);
    }

    pub(super) fn retain_live_lines(&mut self, deleted: &HashSet<Handle>) {
        self.lines.retain(|h| !deleted.contains(h));
        self.lines.sort_unstable();
        self.lines.dedup();
    }

    fn index(&self, doc: &CadDocument) -> Result<AssociativeHatchIndex, CadError> {
        let mut snaps: HashSet<_> = self.stationary.iter().copied().collect();
        snaps.extend(self.notices.iter().copied());
        frozen::add_snaps(doc, &self.chains, &mut snaps).map_err(CadError::invalid_args)?;
        for &id in &self.dimensions {
            if self.drives_chain(id) {
                let sources = dim_links::chain::validate(doc, id).map_err(CadError::invalid_args)?;
                snaps.extend(sources.map(|h| (id, h)));
                continue;
            }
            endpoints::validate_snaps(doc, id, self.nearest.contains(&id))
                .map_err(CadError::invalid_args)?;
            let d = dim_links::data(doc, id)
                .ok_or_else(|| CadError::invalid_args("missing DIMASSOC"))?;
            for r in d.references.iter().flatten() {
                snaps.extend(r.xrefs.iter().map(|&h| (id, h)));
            }
        }
        // The index checks every boundary, including stationary neighbours.
        // Prove their own reciprocal snaps locally, without granting migration
        // or readback exceptions to any additional DIMASSOC.
        for &id in &self.hatches {
            let Some(EntityType::Hatch(fill)) = doc.get_entity(id) else {
                return Err(CadError::invalid_args("missing HATCH"));
            };
            for &h in fill.paths.iter().flat_map(|path| &path.boundary_handles) {
                let edge = doc.get_entity(h)
                    .ok_or_else(|| CadError::invalid_args("missing HATCH support"))?;
                for &r in &edge.common().reactors {
                    if !snaps.contains(&(r, h))
                        && dim_links::references(doc, r, h)
                        && endpoints::validate(doc, r).is_ok()
                    {
                        snaps.insert((r, h));
                    }
                }
            }
        }
        AssociativeHatchIndex::with_endpoints(doc, snaps)
    }

    // A legacy DIMASSOC reactor may remain on a LINE which is no longer
    // a snap source. Never migrate it or infer a new snap. The exemption
    // applies only to that stationary boundary and that specific reactor.
    fn record_stationary(&mut self, doc: &CadDocument, inputs: &[Handle]) -> Result<(), String> {
        let moving: HashSet<_> = inputs.iter().copied().collect();
        for &id in &self.hatches {
            let Some(EntityType::Hatch(fill)) = doc.get_entity(id) else {
                return Err("missing HATCH".into());
            };
            for &h in fill.paths.iter().flat_map(|path| &path.boundary_handles) {
                if moving.contains(&h) {
                    continue;
                }
                let edge = doc.get_entity(h).ok_or("missing HATCH support")?;
                let mut seen = HashSet::new();
                for &r in &edge.common().reactors {
                    if !seen.insert(r) {
                        return Err("duplicate support reactor".into());
                    }
                    if let Some(d) = dim_links::data(doc, r) {
                        if (d.references.iter().any(|slot| slot.len() > 1)
                            || (!self.dimensions.contains(&r)
                                && (endpoints::cached(doc, r) || frozen::radial(doc, r) == Some(h)
                                    || frozen_polyline::support(doc, r) == Some(h))))
                            && dim_links::references(doc, r, h)
                            && !self.drives_chain(r)
                        {
                            if self.dimensions.contains(&r)
                                || d.references.iter().flatten().flat_map(dim_links::supports)
                                    .any(|source| moving.contains(&source))
                            {
                                return Err("cannot move a chained DIMASSOC source".into());
                            }
                            self.chains.insert(r);
                        }
                        if !self.dimensions.contains(&r)
                            && !dim_links::references(doc, r, h)
                            && !d.references.iter().flatten().flat_map(dim_links::supports)
                                .any(|source| moving.contains(&source))
                        {
                            self.stationary.insert((r, h));
                        }
                    }
                }
            }
        }
        Ok(())
    }

    fn verify_stationary(
        &self,
        original: &CadDocument,
        work: &CadDocument,
        read: &CadDocument,
    ) -> Result<(), CadError> {
        let bad = || CadError::lossy_write_refused("stationary DIMASSOC context changed");
        let mut frozen = BTreeSet::new();
        for &(id, edge) in &self.stationary {
            let d = dim_links::data(original, id).ok_or_else(bad)?;
            if dim_links::references(original, id, edge)
                || self.dimensions.contains(&id)
                || [work, read].iter().any(|doc| {
                    doc.objects.get(&id) != original.objects.get(&id)
                        || dim_links::data(doc, id) != Some(d)
                })
            {
                return Err(bad());
            }
            frozen.extend([edge, d.dimension]);
            frozen.extend(d.references.iter().flatten().flat_map(dim_links::supports));
        }
        for h in frozen {
            let e = original.get_entity(h).ok_or_else(bad)?;
            if work.get_entity(h) != Some(e) || read.get_entity(h) != Some(e) {
                return Err(bad());
            }
        }
        Ok(())
    }

    fn collect(doc: &CadDocument, inputs: &[Handle]) -> Result<Self, String> {
        let links = Self::collect_incident(doc, inputs, false)?;
        for &id in &links.hatches {
            let Some(EntityType::Hatch(fill)) = doc.get_entity(id) else {
                return Err("missing HATCH".into());
            };
            if !inputs.iter().all(|h| fill.paths.iter().any(|p| p.boundary_handles.contains(h))) {
                return Err("joined LINEs must support the same hatches".into());
            }
        }
        Ok(links)
    }

    fn collect_incident(doc: &CadDocument, inputs: &[Handle], reconnect: bool) -> Result<Self, String> {
        let mut links = Self {
            lines: Vec::new(),
            replacement: None,
            merged: None,
            hatches: BTreeSet::new(),
            dimensions: BTreeSet::new(),
            nearest: BTreeSet::new(),
            stationary: BTreeSet::new(),
            notices: BTreeSet::new(),
            chains: BTreeSet::new(),
            driven_chains: BTreeSet::new(),
        };
        for &h in inputs {
            let c = doc.get_entity(h).ok_or("missing support")?.common();
            let mut unique = HashSet::new();
            for &id in &c.reactors {
                if !unique.insert(id) {
                    return Err("duplicate support reactor".into());
                }
                if matches!(doc.get_entity(id), Some(EntityType::Hatch(_))) {
                    links.hatches.insert(id);
                } else if dim_links::references(doc, id, h) {
                    links.dimensions.insert(id);
                    if reconnect && dim_links::data(doc, id).is_some_and(|d| {
                        d.references.iter().any(|slot| slot.len() > 1)
                    }) {
                        links.driven_chains.insert(id);
                    }
                    if reconnect && dim_links::data(doc, id).is_some_and(|d| {
                        d.references.iter().flatten().any(|r| r.osnap_type == dim_links::NEAREST)
                    }) {
                        links.nearest.insert(id);
                    }
                } else if reconnect && notices::sources(doc, id)
                    .is_some_and(|sources| sources.iter().all(|s| !inputs.contains(s)))
                {
                    links.notices.insert((id, h));
                } else {
                    return Err(format!("unsupported reactor {id} on {h}"));
                }
            }
        }
        if links.hatches.is_empty() && links.dimensions.is_empty() {
            return Err("preserve requires associated supports".into());
        }
        if !links.hatches.is_empty() {
            if reconnect {
                links.record_stationary(doc, inputs)?;
            }
            let index = links.index(doc).map_err(|e| e.to_string())?;
            for &id in &links.hatches {
                // With a +Z normal the HATCH stores XY picks in its own
                // parallel plane. Explicit reconnect changes XY only. Keep
                // the original elevation exactly, even for tiny offsets.
                let elevation = match doc.get_entity(id) {
                    Some(EntityType::Hatch(fill)) if reconnect => fill.elevation,
                    _ => 0.,
                };
                index
                    .boundaries_at(doc, id, elevation)
                    .ok_or_else(|| index.rejection(doc, id))?;
            }
        }
        Ok(links)
    }

    pub(super) fn verify(
        &self,
        original: &CadDocument,
        work: &CadDocument,
        read: &CadDocument,
    ) -> Result<(), CadError> {
        let bad = || CadError::lossy_write_refused("support partition changed on readback");
        self.verify_stationary(original, work, read)?;
        notices::verify(self, original, work, read)?;
        frozen::verify(self, original, work, read)?;
        if let Some(regions) = self.merged {
            regions.verify(original, read, &self.lines)?;
        }
        for &h in &self.lines {
            let a = work.get_entity(h).ok_or_else(bad)?;
            let b = read.get_entity(h).ok_or_else(bad)?;
            if !writeback::same_common(a.common(), b.common())
                || !curves::same_geometry(a, b)
            {
                return Err(bad());
            }
        }
        if !self.hatches.is_empty() {
            let index = self.index(read)?;
            for &id in &self.hatches {
                let (Some(EntityType::Hatch(a)), Some(EntityType::Hatch(b))) =
                    (work.get_entity(id), read.get_entity(id))
                else {
                    return Err(bad());
                };
                for path in &a.paths {
                    if path.flags.bits() & acadrust::entities::hatch::BoundaryPathFlags::TEXTBOX.bits() != 0 {
                        for &h in &path.boundary_handles {
                            let source = original.get_entity(h).ok_or_else(bad)?;
                            if work.get_entity(h) != Some(source) || read.get_entity(h) != Some(source) {
                                return Err(bad());
                            }
                        }
                    }
                }
                let elevation = match original.get_entity(id) {
                    Some(EntityType::Hatch(fill)) => fill.elevation,
                    _ => 0.,
                };
                if a.elevation != elevation
                    || index.boundaries_at(read, id, elevation).is_none()
                    || !writeback::same_common(&a.common, &b.common)
                    || a.paths != b.paths
                    || a.seed_points != b.seed_points
                    || a.pattern != b.pattern
                    || a.stored_pattern_origin() != b.stored_pattern_origin()
                {
                    return Err(bad());
                }
            }
        }
        for &id in &self.dimensions {
            if work.objects.get(&id) != read.objects.get(&id)
                || (self.hatches.is_empty() && endpoints::validate(read, id).is_err())
            {
                return Err(bad());
            }
        }
        Ok(())
    }
}

pub(super) fn apply(
    doc: &mut CadDocument,
    batch: &mut Batch,
    mut raw: Value,
) -> Result<(Value, Vec<Handle>, usize), String> {
    raw.as_object_mut()
        .ok_or("expected operation")?
        .remove("on_association");
    let cmd: Edit = serde_json::from_value(raw).map_err(|e| e.to_string())?;
    let (first, other, at) = match cmd {
        Edit::Break { handle_hex, at } => (handle(&handle_hex)?, None, Point::new(at[0], at[1])),
        Edit::Join { handles: [a, b] } => (batch.reference(&a)?, Some(batch.reference(&b)?), Point::ORIGIN),
    };
    let inputs: Vec<_> = std::iter::once(first).chain(other).collect();
    let mut links = Links::collect(doc, &inputs)?;
    if links.hatches.is_empty() {
        for &id in &links.dimensions {
            endpoints::validate(doc, id)?;
        }
    }
    let split = other.is_none();
    let (second, partition, vertex_offset) = if matches!(
        doc.get_entity(first), Some(EntityType::Arc(_) | EntityType::LwPolyline(_))
    ) {
        if !links.hatches.is_empty() {
            return Err("cannot repartition a curved HATCH support".into());
        }
        let (second, offset) = curves::partition(doc, batch, first, other, at)?;
        (second, None, offset)
    } else {
        let p = partition_line(doc, batch, first, other, at)?;
        (p.second, Some(p), None)
    };
    batch.modified.insert(first);
    links.lines.push(first);
    if split {
        links.lines.push(second);
    }
    for &id in &links.hatches {
        hatch_loop::repartition(doc, id, partition.ok_or("missing linear partition")?).map_err(|e| e.to_string())?;
        batch.modified.insert(id);
        for &h in &inputs {
            batch.retired_links.insert((id, h), "HATCH boundary");
        }
        for &h in &links.lines {
            doc.get_entity_mut(h)
                .ok_or("missing support")?
                .common_mut()
                .reactors
                .push(id);
        }
    }
    let transfer = endpoints::Transfer { first, second, split, vertex_offset };
    for &id in &links.dimensions {
        endpoints::remap(doc, id, &transfer, batch)?;
    }
    if let Some(h) = other {
        doc.remove_entity(h).ok_or("missing joined support")?;
        batch.modified.insert(h);
        batch.deleted.insert(h);
    }
    let mut receipt = json!({"op":if split {"break"}else{"join"},"on_association":"preserve",
        "source_handles":inputs.iter().copied().map(hex).collect::<Vec<_>>(),
        "result_handles":links.lines.iter().copied().map(hex).collect::<Vec<_>>(),
        "associations":links.hatches.iter().chain(&links.dimensions).copied().map(hex).collect::<Vec<_>>()});
    if split {
        receipt["new_handle_hex"] = json!(hex(second));
    } else {
        receipt["removed_handles"] = json!([hex(second)]);
    }
    let out = links.lines.clone();
    batch.record_lineage(if split { Op::Break } else { Op::Join }, &inputs, &out);
    batch.relink = Some(links);
    batch.associations_updated = true;
    Ok((receipt, out, 1))
}


fn partition_line(
    doc: &mut CadDocument,
    batch: &mut Batch,
    first: Handle,
    other: Option<Handle>,
    at: Point,
) -> Result<Partition, String> {
    let (e, line) = source(doc, first)?;
    let part = if let Some(second) = other {
        let (mut f, b) = source(doc, second)?;
        f.common_mut().handle = first;
        if first == second || line.p1 != b.p0 || e.common() != f.common() {
            return Err("join requires compatible LINEs ordered end to start".into());
        }
        let whole = Line::new(line.p0, b.p1);
        interior(whole, line.p1)?;
        Partition {
            first,
            second,
            whole,
            cut: line.p1,
            split: false,
        }
    } else {
        interior(line, at)?;
        batch.reserve(1, 1)?;
        let second = derive::insert(doc, derive::segment(&e, Line::new(at, line.p1))?)?;
        Partition {
            first,
            second,
            whole: line,
            cut: at,
            split: true,
        }
    };
    let next = if part.split {
        Line::new(line.p0, at)
    } else {
        part.whole
    };
    derive::replace(doc, first, derive::segment(&e, next)?)?;
    Ok(part)
}
