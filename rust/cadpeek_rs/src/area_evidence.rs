//! Snapshot-bound inputs for replaying a planar difference independently of extraction.
use crate::scene_ir::{polygon_difference_components, BooleanPolygonsResult, OverlayPolygon};
use cad_kernel::canonical_scene::{CanonicalGeometry, CanonicalPolygon};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
pub(crate) mod curves;
mod viewport;

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GeneratedBoundary {
    WallPair,
    VirtualBridge,
}

/// Axis projections used to construct a wall or a virtual closure.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StripGeometry {
    pub u: [f64; 2],
    pub n: [f64; 2],
    pub t_min: f64,
    pub t_max: f64,
    pub n_min: f64,
    pub n_max: f64,
}

impl StripGeometry {
    pub(crate) fn to_ccw_poly(&self) -> Vec<[f64; 2]> {
        let p = |t: f64, nv: f64| -> [f64; 2] {
            [
                t * self.u[0] + nv * self.n[0],
                t * self.u[1] + nv * self.n[1],
            ]
        };
        let mut pts = vec![
            p(self.t_min, self.n_min),
            p(self.t_max, self.n_min),
            p(self.t_max, self.n_max),
            p(self.t_min, self.n_max),
        ];
        if crate::scene_ir::contour_signed_area(&pts) < 0.0 {
            pts.reverse();
        }
        pts
    }
}

/// Inputs in normalized scene XY. Subtract the union of the three clip
/// groups once. Shared or overlapping boundaries are not independent holes.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RoomAreaEvidence {
    pub subject: Vec<[f64; 2]>,
    pub children: Vec<Vec<[f64; 2]>>,
    pub wall_strips: Vec<Vec<[f64; 2]>>,
    pub islands: Vec<Vec<[f64; 2]>>,
    pub origin: [f64; 2],
    pub layout: String,
    pub ucs_deg: f64,
    pub unit_to_mm: Option<f64>,
    pub doc_id: Option<String>,
    /// Each list is aligned with the corresponding input rings above.
    pub subject_sources: RingSources,
    pub child_sources: Vec<RingSources>,
    pub wall_sources: Vec<RingSources>,
    pub island_sources: Vec<RingSources>,
    pub instances: Vec<serde_json::Value>,
    /// The single resolved areal result consumed by measurement, rendering, and writeback.
    /// An empty value is accepted only for decoding legacy records and is rejected before
    /// publication by the lineage verifier.
    #[serde(default = "empty_canonical_geometry")]
    pub canonical_geometry: CanonicalGeometry,
}

fn empty_canonical_geometry() -> CanonicalGeometry {
    CanonicalGeometry::Polygons { polygons: Vec::new() }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct RingSources {
    pub scene_rows: BTreeSet<usize>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub edges: Vec<RoomEdgeSource>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub generated: Option<GeneratedBoundary>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub strip: Option<Box<StripGeometry>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub decoded_handle: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RoomEdgeSource {
    pub edge: usize,
    pub scene_row: Option<usize>,
    pub input: [[f64; 2]; 2],
    pub interval: [f64; 2],
    pub virtual_bridge: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub decoded: Option<(String, String)>,
}

type SegmentKey = [[u64; 2]; 2];

fn segment_key(segment: [[f64; 2]; 2]) -> SegmentKey {
    segment.map(|p| p.map(|x| if x == 0. { 0 } else { x.to_bits() }))
}

enum PlanarInput {
    LegacyCurve,
    Points(Vec<[f64; 2]>),
}

fn planar_points(row: &serde_json::Value) -> Option<PlanarInput> {
    use acadrust::types::Vector3;
    use cad_kernel::transform::Mat4;
    let native = &row["native_geometry"];
    let matrix = Mat4(<[f64; 16]>::deserialize(&row["placement"]).ok()?);
    let [a, b, c] = <[f64; 3]>::deserialize(&native["normal"]).ok()?;
    let normal = Vector3::new(a, b, c);
    let elevation = native["elevation"].as_f64()?;
    let vertices = Vec::<[f64; 3]>::deserialize(&native["xy_bulge"]).ok()?;
    if row.get("wall_sampling_width").is_some() || row.get("scene_sampling").is_some() {
        return curves::planar_curve(row, &vertices, matrix, normal, elevation).map(PlanarInput::Points);
    }
    if vertices.iter().any(|v| v[2] != 0.) {
        return Some(PlanarInput::LegacyCurve);
    }
    let points: Vec<[f64; 2]> = vertices.into_iter().map(|[x, y, _]| {
        matrix.apply_ocs_xy(normal, x, y, elevation).into()
    }).collect();
    Some(PlanarInput::Points(points))
}

fn planar_segments(row: &serde_json::Value) -> Option<Option<BTreeSet<SegmentKey>>> {
    let PlanarInput::Points(mut points) = planar_points(row)? else { return Some(None) };
    if row["native_geometry"]["closed"].as_bool()? {
        points.push(*points.first()?);
    }
    Some(Some(points.windows(2).map(|w| segment_key([w[0], w[1]])).collect()))
}

fn hatch_segments(row: &serde_json::Value) -> Option<Option<BTreeSet<SegmentKey>>> {
    use acadrust::types::Vector3;
    use cad_kernel::transform::Mat4;
    let boundary = &row["hatch_boundary"];
    if boundary["is_mpolygon"].as_bool()? {
        return Some(None);
    }
    let matrix = Mat4(<[f64; 16]>::deserialize(&row["placement"]).ok()?);
    let [a, b, c] = <[f64; 3]>::deserialize(&boundary["normal"]).ok()?;
    let z = boundary["elevation"].as_f64()?;
    let project = |[x, y]: [f64; 2]| -> [f64; 2] {
        matrix.apply_ocs_xy(Vector3::new(a, b, c), x, y, z).into()
    };
    let mut lines = BTreeSet::new();
    for path in boundary["paths"].as_array()? {
        for edge in path["edges"].as_array()? {
            let mut points = match edge["kind"].as_str()? {
                "line" => vec![
                    project(<[f64; 2]>::deserialize(&edge["start"]).ok()?),
                    project(<[f64; 2]>::deserialize(&edge["end"]).ok()?),
                ],
                "polyline" => {
                    let vertices = Vec::<[f64; 3]>::deserialize(&edge["vertices_xy_bulge"]).ok()?;
                    if vertices.iter().any(|v| v[2] != 0.) {
                        return Some(None);
                    }
                    vertices.into_iter().map(|[x, y, _]| project([x, y])).collect()
                }
                "circle" | "ellipse" | "spline" => return Some(None),
                _ => return None,
            };
            if edge["closed"] == true {
                points.push(*points.first()?);
            }
            for w in points.windows(2) {
                lines.insert(segment_key([w[0], w[1]]));
                lines.insert(segment_key([w[1], w[0]]));
            }
        }
    }
    Some(Some(lines))
}

pub(crate) fn canonicalize_island(points: &mut [[f64; 2]]) -> (usize, bool) {
    let key = |p: [f64; 2]| p.map(|v| if v == 0. { 0 } else { v.to_bits() });
    let n = points.len();
    let (offset, reverse) = cad_kernel::sort_order::canonical_start(
        n, true, |i| key(points[i]), |i| key(points[n - 1 - i]),
    );
    if reverse {
        points.reverse();
    }
    points.rotate_left(offset);
    (offset, reverse)
}

impl RoomAreaEvidence {
    pub(crate) fn canonical_geometry_from_polygons(polygons: &[OverlayPolygon]) -> CanonicalGeometry {
        CanonicalGeometry::Polygons {
            polygons: polygons
                .iter()
                .map(|polygon| CanonicalPolygon {
                    exterior: polygon.exterior.clone(),
                    holes: polygon.holes.clone(),
                })
                .collect(),
        }
    }

    /// Recompute the immutable inputs for verification only.
    pub fn replay_canonical(&self) -> CanonicalGeometry {
        let result = self.replay();
        Self::canonical_geometry_from_polygons(&result.polygons)
    }

    /// Return the stored canonical geometry. This is the only geometry used for publication.
    #[inline]
    pub fn canonical(&self) -> &CanonicalGeometry {
        &self.canonical_geometry
    }

    /// Return the canonical replay metrics for verification only.
    pub fn replay_metrics(&self) -> (f64, f64) {
        cad_kernel::canonical_geometry_metrics(&self.replay_canonical())
    }

    /// Check every coincident owner of a directly captured closed planar island.
    pub fn verify_island_inputs(&self) -> Result<usize, crate::CadError> {
        let mut owners = 0;
        if self.islands.len() != self.island_sources.len() {
            return Err(crate::CadError::stale_source("island input count changed"));
        }
        for (ring, source) in self.islands.iter().zip(&self.island_sources) {
            if !source.edges.is_empty() {
                continue;
            }
            for &id in &source.scene_rows {
                let invalid = || crate::CadError::stale_source(format!(
                    "closed island differs from scene row {id}"
                ));
                let index = self.instances.binary_search_by_key(&Some(id as u64), |row| {
                    row["scene_row"].as_u64()
                }).map_err(|_| invalid())?;
                let row = &self.instances[index];
                if row.get("viewport").is_some() || row["native_geometry"]["kind"] != "planar" {
                    continue;
                }
                let PlanarInput::Points(mut points) = planar_points(row).ok_or_else(invalid)? else {
                    continue;
                };
                if points.first() == points.last() {
                    points.pop();
                }
                if row["native_geometry"]["closed"] != true || points.len() < 3 {
                    return Err(invalid());
                }
                canonicalize_island(&mut points);
                if points != *ring {
                    return Err(invalid());
                }
                owners += 1;
            }
        }
        Ok(owners)
    }

    pub fn verify_strip_inputs(&self) -> Result<usize, crate::CadError> {
        if self.wall_strips.len() != self.wall_sources.len() {
            return Err(crate::CadError::stale_source("wall strip input count changed"));
        }
        for (i, (ring, source)) in self.wall_strips.iter().zip(&self.wall_sources).enumerate() {
            if source.generated.is_none()
                || !source.strip.as_ref().is_some_and(|strip| strip.to_ccw_poly() == *ring)
            {
                return Err(crate::CadError::stale_source(format!("wall strip {i} changed")));
            }
        }
        Ok(self.wall_strips.len())
    }

    /// Compare original line endpoints before noding, snapping and clipping.
    /// Viewport paths may be cropped, so their uncut endpoints are not comparable here.
    pub fn verify_line_inputs(&self) -> Result<usize, crate::CadError> {
        self.verify_edges().map(|(lines, _)| lines)
    }

    pub fn verify_edges(&self) -> Result<(usize, usize), crate::CadError> {
        use acadrust::types::Vector3;
        use cad_kernel::transform::Mat4;
        let mut verified = 0;
        let mut sampled = 0;
        let mut planar = std::collections::BTreeMap::new();
        let rings = std::iter::once(&self.subject_sources)
            .chain(&self.child_sources)
            .chain(&self.wall_sources)
            .chain(&self.island_sources);
        for ring in rings {
            for edge in &ring.edges {
                let Some(id) = edge.scene_row else { continue };
                let invalid = || crate::CadError::stale_source(format!(
                    "area edge {} has inconsistent input at scene row {id}", edge.edge
                ));
                if !ring.scene_rows.contains(&id) {
                    return Err(invalid());
                }
                let index = self.instances.binary_search_by_key(&Some(id as u64), |row| {
                    row["scene_row"].as_u64()
                }).map_err(|_| invalid())?;
                let row = &self.instances[index];
                if row.get("viewport").is_some() {
                    continue;
                }
                let native = &row["native_geometry"];
                let hatch = row.get("hatch_boundary").is_some();
                let arc = native["kind"] == "circular" && row.get("wall_sampling_width").is_some();
                if native["kind"] == "planar" || hatch || arc {
                    let segments = planar.entry(id).or_insert_with(|| {
                        if arc {
                            let points = curves::arc_points(row)?;
                            Some(Some(points.windows(2).map(|w| segment_key([w[0], w[1]])).collect()))
                        } else if hatch { hatch_segments(row) } else { planar_segments(row) }
                    });
                    if let Some(lines) = segments.as_ref().ok_or_else(invalid)? {
                        if !lines.contains(&segment_key(edge.input)) {
                            return Err(invalid());
                        }
                        if row.get("wall_sampling_width").is_some() || row.get("scene_sampling").is_some() {
                            sampled += 1;
                        } else {
                            verified += 1;
                        }
                    }
                    continue;
                }
                if row["etype"] != "LINE" {
                    continue;
                }
                if native["kind"] != "line" {
                    return Err(invalid());
                }
                let ends = <[[f64; 3]; 2]>::deserialize(&native["ends"]).map_err(|_| invalid())?;
                let matrix = Mat4(<[f64; 16]>::deserialize(&row["placement"]).map_err(|_| invalid())?);
                let projected = ends.map(|[x, y, z]| {
                    let p = matrix.transform_point(Vector3::new(x, y, z));
                    [p.x, p.y]
                });
                if projected != edge.input {
                    return Err(invalid());
                }
                verified += 1;
            }
        }
        Ok((verified, sampled))
    }

    fn source_rows(&self) -> BTreeSet<usize> {
        std::iter::once(&self.subject_sources)
            .chain(&self.child_sources)
            .chain(&self.wall_sources)
            .chain(&self.island_sources)
            .flat_map(|r| r.scene_rows.iter().copied())
            .collect()
    }

    /// Projected rows must carry both transforms. Generated boundaries
    /// without a scene row require no fabricated entity or placement.
    pub(crate) fn instances_complete(&self) -> bool {
        let rows = self.source_rows();
        let matrix = |m: &serde_json::Value| {
            m.as_array().is_some_and(|values| {
                values.len() == 16 && values.iter().all(serde_json::Value::is_number)
            })
        };
        rows.len() == self.instances.len()
            && rows.into_iter().zip(&self.instances).all(|(id, row)| {
                row["scene_row"] == id
                    && row["insert_handle_path"].is_array()
                    && row["source_ref"].as_str().is_some_and(|s| !s.is_empty())
                    && match row.get("viewport") {
                        Some(v) => {
                            matrix(&v["model_to_paper"])
                                && matrix(&row["model"]["placement"])
                                && row["model"]["source_ref"].is_string()
                        }
                        None => matrix(&row["placement"]),
                    }
            })
    }

    #[cfg(feature = "domain-packs")]
    pub(crate) fn bind_instances(
        &mut self,
        scene: &crate::scene_ir::NormalizedScene,
        doc: &acadrust::CadDocument,
        wall_curves: &std::collections::BTreeMap<usize, f64>,
    ) -> Result<(), crate::CadError> {
        let rows = self.source_rows();
        self.instances.clear();
        for index in rows {
            let Some(mut row) = crate::scene_ir::source::instance_evidence(scene, index) else {
                continue;
            };
            let entity = &scene.entities[index];
            if let Some(width) = wall_curves.get(&index) {
                row["wall_sampling_width"] = serde_json::json!(width);
            } else if entity.curve_segments.is_some() {
                row["scene_sampling"] = true.into();
            }
            if entity.source_document_id == 0 && entity.etype == "HATCH" {
                if let Some(original @ acadrust::EntityType::Hatch(_)) =
                    doc.get_entity(acadrust::Handle::new(entity.handle))
                {
                    row["hatch_boundary"] = crate::scene_ir::source::hatch_boundary(original)
                        .map_err(crate::CadError::from)?;
                }
            }
            self.instances.push(row);
        }
        Ok(())
    }

    pub fn replay(&self) -> BooleanPolygonsResult {
        let clips: Vec<_> = self
            .children
            .iter()
            .chain(&self.wall_strips)
            .chain(&self.islands)
            .map(Vec::as_slice)
            .collect();
        polygon_difference_components(&self.subject, &clips, self.origin)
    }

    pub(crate) fn overlay_polygons_from_canonical(
        geometry: &CanonicalGeometry,
    ) -> Vec<OverlayPolygon> {
        geometry
            .polygon_components()
            .unwrap_or(&[])
            .iter()
            .map(|polygon| OverlayPolygon {
                exterior: polygon.exterior.clone(),
                holes: polygon.holes.clone(),
            })
            .collect()
    }
}

/// Use the same component order for the wire report and persisted identities.
pub(crate) fn hatch_entities(
    id: usize,
    polygons: &[OverlayPolygon],
    layer: &str,
    scale: f64,
) -> Vec<serde_json::Value> {
    let map = |ring: &Vec<[f64; 2]>| {
        ring.iter()
            .map(|[x, y]| [x * scale, y * scale])
            .collect::<Vec<_>>()
    };
    polygons
        .iter()
        .enumerate()
        .map(|(index, p)| {
            serde_json::json!({
                "type": "hatch", "pattern": "SOLID", "layer": layer,
                "id": format!("room_{id}_part_{index}"),
                "points": map(&p.exterior), "holes": p.holes.iter().map(map).collect::<Vec<_>>(),
            })
        })
        .collect()
}

pub(crate) fn canonical_hatch_entities(
    id: usize,
    geometry: &CanonicalGeometry,
    layer: &str,
    scale: f64,
) -> Vec<serde_json::Value> {
    let Some(polygons) = geometry.polygon_components() else {
        return Vec::new();
    };
    let map = |ring: &Vec<[f64; 2]>| {
        ring.iter()
            .map(|[x, y]| [x * scale, y * scale])
            .collect::<Vec<_>>()
    };
    polygons
        .iter()
        .enumerate()
        .map(|(index, polygon)| {
            serde_json::json!({
                "type": "hatch", "pattern": "SOLID", "layer": layer,
                "id": format!("room_{id}_part_{index}"),
                "points": map(&polygon.exterior),
                "holes": polygon.holes.iter().map(map).collect::<Vec<_>>(),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replay_canonical_preserves_holes_and_metrics() {
        let evidence = RoomAreaEvidence {
            subject: vec![[0., 0.], [10., 0.], [10., 10.], [0., 10.]],
            children: vec![vec![[2., 2.], [8., 2.], [8., 8.], [2., 8.]]],
            wall_strips: Vec::new(),
            islands: Vec::new(),
            origin: [0., 0.],
            layout: "Model".to_string(),
            ucs_deg: 0.,
            unit_to_mm: Some(1.),
            doc_id: Some("test".to_string()),
            subject_sources: RingSources::default(),
            child_sources: vec![RingSources::default()],
            wall_sources: Vec::new(),
            island_sources: Vec::new(),
            instances: Vec::new(),
            canonical_geometry: empty_canonical_geometry(),
        };
        let geometry = evidence.replay_canonical();
        let (perimeter, area) = cad_kernel::canonical_geometry_metrics(&geometry);
        assert!((area - 64.).abs() < 1e-9);
        assert!((perimeter - 64.).abs() < 1e-9);
        assert_eq!(geometry.polygon_components().unwrap()[0].holes.len(), 1);
        assert_eq!(canonical_hatch_entities(1, &geometry, "0", 1.).len(), 1);
    }
}
