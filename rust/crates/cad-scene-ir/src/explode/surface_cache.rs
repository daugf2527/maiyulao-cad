//! Request-local, post-placement wire geometry. No document or camera is retained.
use super::{
    expand_shared, project_exploded_entity_2d, project_vec3, EntityType, Expansion, OrthoCamera3D,
    Vector3,
};
use std::{collections::HashMap, rc::Rc, sync::Arc};

type Wire3 = (Box<[Vector3]>, bool);
pub type Wire2 = (Vec<[f64; 2]>, bool);

pub enum LocalGeometry {
    Original(Arc<Expansion>),
    Wires(Rc<[Wire3]>),
}

impl LocalGeometry {
    pub fn sub_id(&self, part: usize, fragment: usize) -> String {
        if let Self::Original(expansion) = self {
            if let Some(record) = expansion.records.get(part) {
                return format!("sat/{record}/{fragment}");
            }
        }
        format!("part/{part}/{fragment}")
    }

    pub fn conics(&self) -> impl Iterator<Item = (usize, &acadrust::entities::Ellipse)> {
        let parts: &[EntityType] = match self {
            Self::Original(expansion) => &expansion.items,
            Self::Wires(_) => &[],
        };
        parts.iter().enumerate().filter_map(|(i, e)| match e {
            EntityType::Ellipse(el) => Some((i, el.as_ref())),
            _ => None,
        })
    }

    pub fn projected<'a>(
        &'a self,
        cam: &'a OrthoCamera3D,
        separate_conics: bool,
    ) -> Box<dyn Iterator<Item = (usize, usize, Wire2)> + 'a> {
        match self {
            Self::Original(expansion) => Box::new(
                expansion
                    .items
                    .iter()
                    .enumerate()
                    .filter(move |(_, e)| !separate_conics || !matches!(e, EntityType::Ellipse(_)))
                    .flat_map(move |(part, e)| {
                        project_exploded_entity_2d(e, cam)
                            .into_iter()
                            .enumerate()
                            .map(move |(fragment, wire)| (part, fragment, wire))
                    }),
            ),
            Self::Wires(items) => Box::new(items.iter().enumerate().filter_map(
                |(part, (wire, closed))| {
                    let points: Vec<_> =
                        wire.iter().filter_map(|v| project_vec3(cam, *v)).collect();
                    (points.len() >= 2).then_some((part, 0, (points, *closed)))
                },
            )),
        }
    }
}

/// The document and all its entities are borrowed immutably throughout BuildCtx.
/// Pointer identity distinguishes zero/repeated handles; entries never outlive that build.
pub struct SurfaceCache {
    wires: HashMap<*const EntityType, Rc<[Wire3]>>,
    /// Kept so that the rings of a REGION are checked once for all its instances.
    regions: HashMap<*const EntityType, Arc<Expansion>>,
    remaining: usize,
}

impl SurfaceCache {
    pub fn new() -> Self {
        let remaining =
            cad_runtime::runtime_config::RuntimeConfig::from_env().surface_cache_bytes();
        Self {
            wires: HashMap::new(),
            regions: HashMap::new(),
            remaining,
        }
    }

    fn expand_region(&mut self, e: &EntityType) -> Arc<Expansion> {
        let key = std::ptr::from_ref(e);
        if let Some(known) = self.regions.get(&key) {
            return Arc::clone(known);
        }
        let expansion = expand_shared(e);
        if let Some(remaining) = self.remaining.checked_sub(expansion.estimated_bytes()) {
            self.remaining = remaining;
            self.regions.insert(key, Arc::clone(&expansion));
        }
        expansion
    }

    pub fn expand(&mut self, e: &EntityType) -> (LocalGeometry, bool) {
        if !matches!(e, EntityType::Surface(_)) {
            let region = matches!(e, EntityType::Region(_));
            let expansion = if region { self.expand_region(e) } else { expand_shared(e) };
            let complete = expansion.complete;
            return (LocalGeometry::Original(expansion), complete);
        }
        let key = std::ptr::from_ref(e);
        if let Some(wires) = self.wires.get(&key) {
            crate::cad_trace!("surface.reuse", "parts" => wires.len());
            return (LocalGeometry::Wires(Rc::clone(wires)), true);
        }
        let start = std::time::Instant::now();
        let expansion = expand_shared(e);
        let complete = expansion.complete;
        let packed = if complete && !cad_kernel::request_ctx::request_cancelled() {
            self.pack(&expansion.items)
        } else {
            None
        };
        crate::cad_trace!("surface.expand", "parts" => expansion.items.len(), "complete" => complete,
            "us" => start.elapsed().as_micros(), "cached" => packed.is_some(), "remaining" => self.remaining);
        if let Some(wires) = packed {
            self.wires.insert(key, Rc::clone(&wires));
            (LocalGeometry::Wires(wires), true)
        } else {
            (LocalGeometry::Original(expansion), complete)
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
    use crate::explode::region::fixture::{body, rect};
    use acadrust::entities::{Polyline3D, Region};

    #[test]
    fn a_region_is_expanded_once_while_the_budget_lasts() {
        let sat = body(&[vec![rect(0.0, 0.0, 4.0, 3.0)]]).to_sat_string();
        let region = EntityType::Region(Box::new(Region::from_sat(&sat)));
        for (remaining, kept) in [(4096, true), (1, false)] {
            let mut cache = SurfaceCache { wires: HashMap::new(), regions: HashMap::new(), remaining };
            let [a, b] = [(); 2].map(|()| match cache.expand(&region).0 {
                LocalGeometry::Original(expansion) => expansion,
                LocalGeometry::Wires(_) => panic!("a region keeps its faces"),
            });
            assert_eq!((a.faces.len(), Arc::ptr_eq(&a, &b)), (1, kept));
        }
    }

    #[test]
    fn packed_wire_reprojects_without_losing_depth_or_closure() {
        let mut line =
            Polyline3D::from_points(vec![Vector3::UNIT_X, Vector3::UNIT_Y, Vector3::UNIT_Z]);
        line.flags.closed = true;
        let parts = vec![EntityType::Polyline3D(Box::new(line))];
        let mut cache = SurfaceCache {
            wires: HashMap::new(),
            regions: HashMap::new(),
            remaining: 1,
        };
        assert!(cache.pack(&parts).is_none());
        cache.remaining = 4096;
        let packed = LocalGeometry::Wires(cache.pack(&parts).unwrap());
        let original = LocalGeometry::Original(Arc::new(Expansion {
            items: parts,
            ..Default::default()
        }));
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
                packed.projected(&cam, false).collect::<Vec<_>>(),
                original.projected(&cam, false).collect::<Vec<_>>()
            );
        }
    }
}
