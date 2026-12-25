//! A DIMASSOC-driven angular dimension can itself bound a HATCH text island.
//! Only a rigid translation of the entire component preserves both constraints.
//! Never infer a new rectangle or re-layout the dimension's manual label.
use super::{
    display, near, raw_data, Batch, CadDocument, CadError, Dimension, DimensionOsnap, EntityType,
    Handle, Similarity, Vector3, EDGE,
};
use crate::drawing::entities::point;
use acadrust::entities::hatch::{BoundaryEdge, BoundaryPathFlags};
use std::collections::HashMap;

// DWG parameter-only snaps encode an absent osnap point with this Z.
pub(in crate::drawing) const NO_POINT_Z: f64 = 2.0e50;

#[derive(PartialEq, Eq, PartialOrd, Ord, Clone, Copy)]
pub(in crate::drawing) struct Link {
    pub id: Handle,
    pub hatch: Handle,
    pub dim: Handle,
    support: Handle,
}

// Resolve only topology here. The working copy can be midway through a batch.
pub(in crate::drawing) fn link(doc: &CadDocument, h: Handle) -> Option<Link> {
    let [a, b] = doc.get_entity(h)?.common().reactors.as_slice() else {
        return None;
    };
    let (id, hatch) = if matches!(doc.get_entity(*a), Some(EntityType::Hatch(_))) {
        (*b, *a)
    } else {
        (*a, *b)
    };
    let d = raw_data(doc, id)?;
    let dim = d.dimension;
    let EntityType::Dimension(entity) = doc.get_entity(dim)? else {
        return None;
    };
    let Dimension::Angular2Ln(angle) = entity.as_ref() else {
        return None;
    };
    let [x, y, start, end] = &d.references;
    let ([r], [s]) = (start.as_slice(), end.as_slice()) else {
        return None;
    };
    let [target] = r.xrefs.as_slice() else {
        return None;
    };
    let support = *target;
    let EntityType::LwPolyline(line) = doc.get_entity(support)? else {
        return None;
    };
    let EntityType::Hatch(fill) = doc.get_entity(hatch)? else {
        return None;
    };
    if ![dim, support].contains(&h)
        || !x.is_empty()
        || !y.is_empty()
        || d.associativity != (1 << 2 | 1 << 3)
        || angle.dimension_arc.z != 0.
        || angle.base.normal != Vector3::UNIT_Z
        || line.common.xdictionary_handle.is_some()
        || line.is_closed
        || line.elevation != 0.
        || line.normal != Vector3::UNIT_Z
        || line.vertices.len() != 2
        || line.vertices.iter().any(|v| v.bulge != 0.)
    {
        return None;
    }
    for c in [&line.common, &angle.base.common] {
        if c.reactors.len() != 2 || !c.reactors.contains(&id) || !c.reactors.contains(&hatch) {
            return None;
        }
    }
    for (snap, kind, t) in [(r, DimensionOsnap::Start, 0.), (s, DimensionOsnap::End, 1.)] {
        // acadrust associate_dimension_vertex stores the one-based segment
        // marker and the DWG no-point sentinel for parameter-only snaps.
        if snap.class_name != "AcDbOsnapPointRef"
            || snap.xrefs != [support]
            || snap.main_subent_type != EDGE
            || snap.main_gs_marker != 1
            || snap.osnap_type != kind.osnap_type()
            || snap.osnap_distance != t
            || snap.osnap_point != Vector3::new(0., 0., NO_POINT_Z)
            || snap.has_last_point_reference
            || !snap.xref_paths.is_empty()
            || !snap.intersection_objects.is_empty()
            || !snap.intersection_xref_paths.is_empty()
        {
            return None;
        }
    }
    let mut boxes = fill
        .paths
        .iter()
        .filter(|p| p.boundary_handles.contains(&dim));
    let island = boxes.next()?;
    if boxes.next().is_some()
        || island.boundary_handles != [dim]
        || island.flags.bits() & BoundaryPathFlags::TEXTBOX.bits() == 0
        || island.flags.is_not_closed()
        || island.edges.len() != 4
        || !island.edges.iter().zip(island.edges.iter().cycle().skip(1)).all(|(a,b)|
            matches!((a,b),(BoundaryEdge::Line(x),BoundaryEdge::Line(y)) if x.start != x.end && x.end == y.start))
        || !fill
            .paths
            .iter()
            .any(|p| p.boundary_handles.contains(&support))
    {
        return None;
    }
    Some(Link {
        id,
        hatch,
        dim,
        support,
    })
}

impl Link {
    fn graphics(self, doc: &CadDocument) -> Result<Vec<Handle>, CadError> {
        let invalid = || CadError::invalid_args(format!("stale DIMASSOC {}", self.id));
        let Some(EntityType::Dimension(dim)) = doc.get_entity(self.dim) else {
            return Err(invalid());
        };
        let Dimension::Angular2Ln(angle) = dim.as_ref() else {
            return Err(invalid());
        };
        let Some(EntityType::LwPolyline(line)) = doc.get_entity(self.support) else {
            return Err(invalid());
        };
        for (vertex, p) in line
            .vertices
            .iter()
            .zip([angle.angle_vertex, angle.definition_point])
        {
            if !near(p, Vector3::new(vertex.location.x, vertex.location.y, 0.)) {
                return Err(invalid());
            }
        }
        display::members(doc, dim, true).map_err(CadError::invalid_args)
    }

    pub(super) fn propagate(
        self,
        original: &CadDocument,
        doc: &mut CadDocument,
        batch: &mut Batch,
        uses: &HashMap<String, usize>,
    ) -> Result<(), CadError> {
        let invalid = || {
            CadError::invalid_args(format!(
                "DIMASSOC {} requires a rigid whole HATCH move and private graphics",
                self.id
            ))
        };
        let Some(&Similarity::Translate(delta)) = batch.similarities.get(&self.dim) else {
            return Err(invalid());
        };
        let Some(EntityType::Dimension(dim)) = doc.get_entity(self.dim) else {
            return Err(invalid());
        };
        if batch.similarities.get(&self.support) != batch.similarities.get(&self.dim)
            || uses.get(&dim.base().block_name.to_ascii_uppercase()) != Some(&1)
            || link(doc, self.dim) != Some(self)
        {
            return Err(invalid());
        }
        for id in self.graphics(original)? {
            if !batch.modified.insert(id) {
                return Err(invalid());
            }
            let part = doc.get_entity_mut(id).ok_or_else(invalid)?;
            part.translate(point(delta));
            part.common_mut().raw_record = None;
            if crate::text_decode::entity_has_invalid_coords(part) {
                return Err(invalid());
            }
        }
        batch
            .dimension_edges
            .extend([(self.id, self.dim), (self.id, self.support)]);
        Ok(())
    }

    pub(super) fn verify(
        self,
        original: &CadDocument,
        read: &CadDocument,
        batch: &Batch,
    ) -> Result<(), CadError> {
        let invalid =
            || CadError::lossy_write_refused(format!("changed DIMASSOC display {}", self.id));
        let Some(&Similarity::Translate(delta)) = batch.similarities.get(&self.dim) else {
            return Err(invalid());
        };
        let ids = self.graphics(original)?;
        if link(read, self.dim) != Some(self) || self.graphics(read).map_err(|_| invalid())? != ids
        {
            return Err(invalid());
        }
        for id in ids.into_iter().chain([self.dim, self.hatch]) {
            let mut expected = original.get_entity(id).ok_or_else(invalid)?.clone();
            expected.translate(point(delta));
            let saved = read.get_entity(id).ok_or_else(invalid)?;
            if let (EntityType::Hatch(a), EntityType::Hatch(b)) = (&expected, saved) {
                if a.seed_points != b.seed_points
                    || a.stored_pattern_origin() != b.stored_pattern_origin()
                {
                    return Err(invalid());
                }
            }
            if !crate::writeback::same_geometry_payload(&expected, saved)
                || !crate::writeback::same_common(expected.common(), saved.common())
            {
                return Err(invalid());
            }
        }
        Ok(())
    }
}
