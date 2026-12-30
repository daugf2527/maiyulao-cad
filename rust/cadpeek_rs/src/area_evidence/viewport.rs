//! Reproject native instances and repeat the final paper-space clip.
use super::{segment_key, RoomAreaEvidence, SegmentKey};
use crate::CadError;
use acadrust::types::Vector3;
use cad_kernel::transform::Mat4;
use serde::Deserialize;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

struct ProjectedInput {
    scene: Vec<[f64; 2]>,
    wall: Option<Vec<[f64; 2]>>,
    closed: bool,
}

fn projection(row: &Value) -> Option<ProjectedInput> {
    let vp = &row["viewport"];
    let model = &row["model"];
    let m = Mat4(<[f64; 16]>::deserialize(&vp["model_to_paper"]).ok()?)
        .mul(&Mat4(<[f64; 16]>::deserialize(&model["placement"]).ok()?));
    let native = &model["native_geometry"];
    match native["kind"].as_str()? {
        "line" => {
            let ends = <[[f64; 3]; 2]>::deserialize(&native["ends"]).ok()?;
            Some(ProjectedInput {
                scene: ends
                    .map(|[x, y, z]| m.apply_xyz_xy(x, y, z).into())
                    .to_vec(),
                closed: false,
                wall: None,
            })
        }
        "planar" => {
            let [a, b, c] = <[f64; 3]>::deserialize(&native["normal"]).ok()?;
            let plane = cad_kernel::entity_geom::polyline::ocs_plane_matrix(
                &m,
                Vector3::new(a, b, c),
                native["elevation"].as_f64()?,
            )?;
            let points = Vec::<[f64; 3]>::deserialize(&native["xy_bulge"]).ok()?;
            let raw: Vec<_> = points.iter().map(|&[x, y, b]| ((x, y), b)).collect();
            let closed = native["closed"].as_bool()?;
            let mat = crate::scene_ir::SceneMat2D::projected(plane);
            let projected = crate::scene_ir::tessellate_poly_world_with_curvatures(
                &raw,
                closed,
                Vector3::UNIT_Z,
                &mat,
            )
            .0;
            let wall = if let Some(width) = row.get("wall_sampling_width") {
                let parts = crate::scene_ir::build_poly_curve_segments(&raw, closed, &mat)?;
                let width = width.as_f64().filter(|w| *w > 0.)?;
                Some(super::curves::wall_points(&parts, closed, width))
            } else {
                None
            };
            Some(ProjectedInput {
                scene: projected,
                closed,
                wall,
            })
        }
        _ => None,
    }
}

fn checked_segments(row: &Value) -> Option<BTreeSet<SegmentKey>> {
    let vp = &row["viewport"];
    let ProjectedInput {
        scene,
        closed,
        wall,
    } = projection(row)?;
    let masks = Vec::<Vec<[f64; 2]>>::deserialize(&vp["masks"]).ok()?;
    let mut path = Vec::<[f64; 2]>::deserialize(&vp["visible_path"]).ok()?;
    if vp["closed"] != closed
        || !crate::scene_ir::source::viewport_path_matches(
            &scene,
            closed,
            &masks,
            vp["rectangular"].as_bool()?,
            &path,
        )
    {
        return None;
    }
    if let Some(sampled) = wall {
        // Clipping discards native curve slots. Only intact paths use wall sampling.
        if scene != path {
            return None;
        }
        path = sampled;
    }
    if closed {
        path.push(*path.first()?);
    }
    Some(path.windows(2).map(|p| segment_key([p[0], p[1]])).collect())
}

impl RoomAreaEvidence {
    /// Count checked viewport paths, including rows reused by several edges.
    pub fn verify_viewport_inputs(&self) -> Result<usize, CadError> {
        let mut checked = BTreeMap::new();
        for row in &self.instances {
            if row.get("viewport").is_none()
                || !matches!(
                    row["etype"].as_str(),
                    Some("LINE" | "LWPOLYLINE" | "POLYLINE2D")
                )
            {
                continue;
            }
            let id = usize::deserialize(&row["scene_row"])
                .map_err(|_| CadError::stale_source("missing viewport row"))?;
            let segments = checked_segments(row).ok_or_else(|| {
                CadError::stale_source(format!(
                    "viewport path differs from model at scene row {id}"
                ))
            })?;
            checked.insert(id, segments);
        }
        for ring in std::iter::once(&self.subject_sources)
            .chain(&self.child_sources)
            .chain(&self.wall_sources)
            .chain(&self.island_sources)
        {
            for edge in &ring.edges {
                if let Some(lines) = edge.scene_row.and_then(|id| checked.get(&id)) {
                    if !lines.contains(&segment_key(edge.input)) {
                        return Err(CadError::stale_source("area edge outside viewport path"));
                    }
                }
            }
        }
        Ok(checked.len())
    }
}
