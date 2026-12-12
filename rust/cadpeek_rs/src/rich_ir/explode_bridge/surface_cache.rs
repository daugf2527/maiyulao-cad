//! Request-local, post-placement wire geometry. No document or camera is retained.
use super::{
    expand_checked, project_exploded_entity_2d, project_vec3, EntityType, OrthoCamera3D, Vector3,
};
use std::{collections::HashMap, rc::Rc};

type Wire3 = (Box<[Vector3]>, bool);
type Wire2 = (Vec<[f64; 2]>, bool);

pub(crate) enum LocalGeometry {
    Original(Vec<EntityType>),
    Wires(Rc<[Wire3]>),
}

impl LocalGeometry {
    pub(crate) fn projected<'a>(
        &'a self,
        cam: &'a OrthoCamera3D,
    ) -> Box<dyn Iterator<Item = Wire2> + 'a> {
        match self {
            Self::Original(items) => Box::new(
                items
                    .iter()
                    .flat_map(|e| project_exploded_entity_2d(e, cam)),
            ),
            Self::Wires(items) => Box::new(items.iter().filter_map(|(wire, closed)| {
                let points: Vec<_> = wire.iter().filter_map(|v| project_vec3(cam, *v)).collect();
                (points.len() >= 2).then_some((points, *closed))
            })),
        }
    }
}

/// The document and all its entities are borrowed immutably throughout BuildCtx.
/// Pointer identity distinguishes zero/repeated handles; entries never outlive that build.
pub(crate) struct SurfaceCache {
    wires: HashMap<*const EntityType, Rc<[Wire3]>>,
    remaining: usize,
}

impl SurfaceCache {
    pub(crate) fn new() -> Self {
        let remaining = crate::parse_cache_budget_bytes("CADPEEK_SURFACE_CACHE_MB", 16);
        Self {
            wires: HashMap::new(),
            remaining,
        }
    }

    pub(crate) fn expand(&mut self, e: &EntityType) -> LocalGeometry {
        if !matches!(e, EntityType::Surface(_)) {
            return LocalGeometry::Original(super::explode_acis_or_mline(e));
        }
        let key = std::ptr::from_ref(e);
        if let Some(wires) = self.wires.get(&key) {
            crate::cad_trace!("surface.reuse", "parts" => wires.len());
            return LocalGeometry::Wires(Rc::clone(wires));
        }
        let start = std::time::Instant::now();
        let (items, complete) = expand_checked(None, e);
        let packed = if complete && !crate::mcp_stdio::request_cancelled() {
            self.pack(&items)
        } else {
            None
        };
        crate::cad_trace!("surface.expand", "parts" => items.len(), "complete" => complete,
            "us" => start.elapsed().as_micros(), "cached" => packed.is_some(), "remaining" => self.remaining);
        if let Some(wires) = packed {
            self.wires.insert(key, Rc::clone(&wires));
            LocalGeometry::Wires(wires)
        } else {
            LocalGeometry::Original(items)
        }
    }

    /// Only losslessly representable strokes are admitted. Count first, allocate second.
    fn pack(&mut self, parts: &[EntityType]) -> Option<Rc<[Wire3]>> {
        if self.remaining == 0 || parts.is_empty() {
            return None;
        }
        let mut charge = 128usize;
        for part in parts {
            let count = match part {
                EntityType::Line(_) => 2,
                EntityType::Polyline3D(p) if p.vertices.len() >= 2 => p.vertices.len(),
                _ => return None,
            };
            charge = charge
                .checked_add(std::mem::size_of::<Wire3>() + 16)?
                .checked_add(count.checked_mul(std::mem::size_of::<Vector3>())?)?;
            if charge > self.remaining {
                return None;
            }
        }
        let wires: Rc<[Wire3]> = parts
            .iter()
            .map(|part| match part {
                EntityType::Line(l) => (Box::<[Vector3]>::from([l.start, l.end]), false),
                EntityType::Polyline3D(p) => (
                    p.vertices.iter().map(|v| v.position).collect(),
                    p.flags.closed,
                ),
                _ => unreachable!(),
            })
            .collect();
        self.remaining -= charge;
        Some(wires)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use acadrust::entities::Polyline3D;

    #[test]
    fn packed_wire_reprojects_without_losing_depth_or_closure() {
        let mut line =
            Polyline3D::from_points(vec![Vector3::UNIT_X, Vector3::UNIT_Y, Vector3::UNIT_Z]);
        line.flags.closed = true;
        let parts = vec![EntityType::Polyline3D(line)];
        let mut cache = SurfaceCache {
            wires: HashMap::new(),
            remaining: 1,
        };
        assert!(cache.pack(&parts).is_none());
        cache.remaining = 4096;
        let packed = LocalGeometry::Wires(cache.pack(&parts).unwrap());
        let original = LocalGeometry::Original(parts);
        for cam in [
            OrthoCamera3D::top_down(),
            OrthoCamera3D {
                right: [1., 0., 0.],
                up: [0., 0., 1.],
                view_dir: [0., -1., 0.],
                is_top_down: false,
            },
        ] {
            assert_eq!(
                packed.projected(&cam).collect::<Vec<_>>(),
                original.projected(&cam).collect::<Vec<_>>()
            );
        }
    }
}
