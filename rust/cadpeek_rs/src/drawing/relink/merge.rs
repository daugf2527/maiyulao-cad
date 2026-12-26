//! Delete a nominated common wall and absorb exactly one adjacent solid fill.
//! Keep original LINEs and their precision. The Boolean union is a witness,
//! never the source of new vertices or guessed support identities.
use super::{dim_links, endpoints, handle, hatch_loop, hex, source, Batch, Links};
use crate::CadError;
use acadrust::{entities::Hatch, CadDocument, EntityType, Handle};
use geo::{Polygon, Relate};
use kurbo::Line;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::BTreeSet;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    op: String,
    etype: String,
    handle_hex: String,
    on_association: String,
    keep_hatch: String,
    remove_hatch: String,
}

#[derive(Clone, Copy)]
pub(super) struct Regions {
    wall: Handle,
    keep: Handle,
    remove: Handle,
}

impl Links {
    pub(in crate::drawing) fn merged_hatch(&self) -> Option<Handle> {
        self.merged.map(|r| r.keep)
    }
}

struct Face {
    fill: Box<Hatch>,
    polygon: Polygon,
    edges: Vec<Line>,
    handles: Vec<Handle>,
}

impl Face {
    fn load(doc: &CadDocument, id: Handle, wall: Handle) -> Result<Self, String> {
        let Some(EntityType::Hatch(fill)) = doc.get_entity(id) else {
            return Err("missing HATCH".into());
        };
        let [path] = fill.paths.as_slice() else {
            return Err("merge requires one loop per HATCH".into());
        };
        let c = &fill.common;
        if !fill.is_solid
            || fill.gradient_color.enabled
            || !c.reactors.is_empty()
            || !c.extended_data.is_empty()
            || c.has_ds_data
            || c.graphic_data.is_some()
        {
            return Err("merge requires independent solid HATCHes".into());
        }
        hatch_loop::validate_path(path).map_err(String::from)?;
        let polygon = hatch_loop::verify_line_paths(doc, id, wall).map_err(String::from)?;
        let mut edges = hatch_loop::segments(path).map_err(String::from)?;
        let mut handles = hatch_loop::ordered(doc, path, &edges, None).map_err(String::from)?;
        let i = handles
            .iter()
            .position(|&h| h == wall)
            .ok_or("missing common wall")?;
        edges.rotate_left(i + 1);
        handles.rotate_left(i + 1);
        edges.pop();
        handles.pop();
        Ok(Self {
            fill: fill.clone(),
            polygon,
            edges,
            handles,
        })
    }

    fn absorb(mut self, mut other: Self, wall: Line) -> Result<Box<Hatch>, String> {
        let mut style = other.fill.clone();
        style.common.handle = self.fill.common.handle;
        style.common.raw_record = None;
        self.fill.common.raw_record = None;
        style.paths.clone_from(&self.fill.paths);
        style.seed_points.clone_from(&self.fill.seed_points);
        if style != self.fill || !self.polygon.relate(&other.polygon).is_touches() {
            return Err("expected adjacent HATCHes with matching properties".into());
        }
        // The interiors are disjoint. Reuse the kernel's i64 overlay for
        // this union, then prove equivalence against the original LINEs.
        let rings = [&self, &other].map(|face| {
            face.polygon.exterior().coords().map(|p| [p.x, p.y]).collect()
        });
        let union = crate::scene_ir::union_polygons_i64(&rings);
        let [shape] = union.as_slice() else {
            return Err("expected one merged region".into());
        };
        let [ring] = shape.as_slice() else {
            return Err("merge would introduce holes".into());
        };
        let merged = Polygon::new(geo::LineString::from(ring.clone()), Vec::new());
        for face in [&self, &other] {
            hatch_loop::validate_seeds(Some(&face.polygon), &merged, &face.fill.seed_points, true)
                .map_err(String::from)?;
        }
        if self.edges.last().map(|l| l.p1) != other.edges.first().map(|l| l.p0) {
            other.edges.reverse();
            other.handles.reverse();
            for edge in &mut other.edges {
                *edge = edge.reversed();
            }
        }
        self.edges.extend(other.edges);
        self.handles.extend(other.handles);
        if self
            .edges
            .iter()
            .zip(self.edges.iter().cycle().skip(1))
            .any(|(a, b)| a.p1 != b.p0)
        {
            return Err("unmatched shared wall junction".into());
        }
        let [path] = self.fill.paths.as_mut_slice() else {
            return Err("missing outer loop".into());
        };
        path.boundary_handles = self.handles;
        hatch_loop::store_region(path, self.edges, merged, wall).map_err(String::from)?;
        self.fill.seed_points.extend(other.fill.seed_points);
        Ok(self.fill)
    }
}

impl Regions {
    fn build(self, doc: &CadDocument) -> Result<(Box<Hatch>, Vec<Handle>), String> {
        let (_, wall) = source(doc, self.wall)?;
        let keep = Face::load(doc, self.keep, self.wall)?;
        let other = Face::load(doc, self.remove, self.wall)?;
        let moved = other.handles.clone();
        let fill = keep.absorb(other, wall)?;
        Ok((fill, moved))
    }

    pub(super) fn verify(
        self,
        original: &CadDocument,
        read: &CadDocument,
        lines: &[Handle],
    ) -> Result<(), CadError> {
        let bad = || CadError::lossy_write_refused("unexpected merged HATCH readback");
        let (expected, moved) = self.build(original).map_err(|_| bad())?;
        if moved != lines
            || read.get_entity(self.keep) != Some(&EntityType::Hatch(expected))
            || read.get_entity(self.remove).is_some()
            || read.get_entity(self.wall).is_some()
        {
            return Err(bad());
        }
        let first = *lines.first().ok_or_else(bad)?;
        hatch_loop::verify_line_paths(read, self.keep, first).map_err(|_| bad())?;
        for &h in lines {
            let mut expected = original.get_entity(h).ok_or_else(bad)?.clone();
            for id in &mut expected.common_mut().reactors {
                if *id == self.remove {
                    *id = self.keep;
                }
            }
            if read.get_entity(h) != Some(&expected) {
                return Err(bad());
            }
        }
        Ok(())
    }
}

pub(super) fn apply(
    doc: &mut CadDocument,
    batch: &mut Batch,
    raw: Value,
) -> Result<(Value, Vec<Handle>, usize), String> {
    let req: Request = serde_json::from_value(raw).map_err(|e| e.to_string())?;
    if req.op != "delete" || req.etype != "LINE" || req.on_association != "merge_hatches" {
        return Err("merge_hatches requires explicit LINE deletion".into());
    }
    let wall = handle(&req.handle_hex)?;
    let keep = handle(&req.keep_hatch)?;
    let remove = handle(&req.remove_hatch)?;
    let regions = Regions { wall, keep, remove };
    let mut links = Links::collect(doc, &[wall])?;
    if keep == remove
        || links.hatches != BTreeSet::from([keep, remove])
        || !links.dimensions.is_empty()
    {
        return Err("expected exactly two named HATCHes and no wall dimensions".into());
    }
    let (merged, moved) = regions.build(doc)?;
    for &h in &moved {
        source(doc, h)?;
        for &id in &doc
            .get_entity(h)
            .ok_or("missing boundary")?
            .common()
            .reactors
        {
            if id != remove {
                if !dim_links::references(doc, id, h) {
                    return Err("additional boundary dependency".into());
                }
                endpoints::validate(doc, id)?;
                batch.dimension_edges.insert((id, h));
            }
        }
        let c = doc
            .get_entity_mut(h)
            .ok_or("missing boundary")?
            .common_mut();
        let slot = c
            .reactors
            .iter_mut()
            .find(|id| **id == remove)
            .ok_or("missing HATCH reactor")?;
        *slot = keep;
        c.raw_record = None;
        batch.retired_links.insert((h, remove), "reactor");
        batch.modified.insert(h);
    }
    *doc.get_entity_mut(keep).ok_or("missing HATCH")? = EntityType::Hatch(merged);
    doc.remove_entity(remove).ok_or("lost HATCH")?;
    doc.remove_entity(wall).ok_or("lost wall")?;
    batch.retired_links.insert((keep, wall), "HATCH boundary");
    batch.deleted.extend([wall, remove]);
    batch.modified.extend([keep, wall, remove]);
    links.hatches.remove(&remove);
    links.merged = Some(regions);
    links.lines = moved;
    let receipt = json!({"op":"delete","etype":"LINE","on_association":"merge_hatches",
        "handle_hex":hex(wall),"keep_hatch":hex(keep),"remove_hatch":hex(remove),
        "removed_handles":[hex(wall),hex(remove)],"transferred_handles":links.lines.iter().copied().map(hex).collect::<Vec<_>>()});
    batch.relink = Some(links);
    batch.associations_updated = true;
    batch.record_lineage(super::Op::MergeHatches, &[keep, remove], &[keep]);
    batch.record_lineage(super::Op::Delete, &[wall], &[]);
    Ok((receipt, vec![], 0))
}
